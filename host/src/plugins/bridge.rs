//! Scoped short-lived plugin Bridge authentication and restricted Host/KV APIs.
//!
//! Security model:
//! - Plugins never receive `hub.token`.
//! - Host issues 256-bit CSPRNG opaque Bridge Tokens (`BRIDGE_TOKEN_TTL_MS = 15 min`),
//!   bound to `(plugin_id, granted_scopes, ui_bundle_hash, caller_kind, issued_at, expires_at)`.
//! - `granted_scopes = caller_allowed_scopes ∩ manifest.scopes`.
//! - Any plugin lifecycle transition that stops/replaces/degrades the plugin (`disable`, `reload`,
//!   `uninstall`, `Degraded`, `shutdown_all`, or unexpected exit) immediately revokes all active
//!   Bridge Tokens for that plugin.
//! - `bots:read` and `routines:read` return strictly sanitized projections (no API keys, login
//!   profile secrets, `command` strings, or webhook keys).
//! - `plugin:storage:{read,write}` is strictly confined to `<plugin_dir>/data/kv/<key>.json` with
//!   key validation (`^[a-zA-Z0-9._-]{1,64}$`), symlink/canonicalization checks, 64 KiB per-key
//!   value cap, and 2 MiB per-plugin total quota.

use super::{PluginEntry, PluginManager, PluginState};
use crate::LockExt as _;
use crate::chat::files::{self, SharedFile};
use crate::chat::uploads;
use crate::hub::Hub;
use crate::remote::crypto;
use crate::store::{BotRow, now_ms};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::UNIX_EPOCH;

pub const BRIDGE_TOKEN_TTL_MS: i64 = 15 * 60 * 1000;
pub const MAX_KV_VALUE_BYTES: usize = 64 * 1024;
pub const MAX_KV_TOTAL_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_WORKSPACE_TEXT_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_WORKSPACE_BINARY_BYTES: usize = 16 * 1024 * 1024;
const MAX_WORKSPACE_LIST_ENTRIES: usize = 500;
const DEFAULT_WORKSPACE_LIST_DEPTH: usize = 3;
const MAX_WORKSPACE_LIST_DEPTH: usize = 6;

pub const SCOPE_BOTS_READ: &str = "bots:read";
pub const SCOPE_ROUTINES_READ: &str = "routines:read";
pub const SCOPE_STORAGE_READ: &str = "plugin:storage:read";
pub const SCOPE_STORAGE_WRITE: &str = "plugin:storage:write";
pub const SCOPE_WORKSPACE_READ: &str = "workspace:read";
pub const SCOPE_WORKSPACE_WRITE: &str = "workspace:write";
pub const SCOPE_PLUGIN_RPC: &str = "plugin:rpc";
pub const SCOPE_CHAT_SEND: &str = "chat:send";
pub const SCOPE_CHAT_CONTEXT_READ: &str = "chat:context:read";
pub const SCOPE_CHAT_DRAFT_WRITE: &str = "chat:draft:write";
pub const SCOPE_CHAT_ATTACHMENTS_READ: &str = "chat:attachments:read";
pub const SCOPE_CHAT_ANNOTATIONS_READ: &str = "chat:annotations:read";
pub const SCOPE_CHAT_ANNOTATIONS_WRITE: &str = "chat:annotations:write";
pub const SCOPE_GROUP_READ: &str = "group:read";
pub const SCOPE_UI_PREVIEW: &str = "ui:preview";
pub const SCOPE_UI_CONTEXT_MENU: &str = "ui:context-menu";
pub const SCOPE_CLIPBOARD_WRITE: &str = "clipboard:write";
pub const SCOPE_CHAT_ATTACHMENTS_EXPORT: &str = "chat:attachments:export";

/// Largest attachment a plugin bridge may read: protects memory and keeps responses bounded.
pub const MAX_ATTACHMENT_BYTES: u64 = 32 * 1024 * 1024;
/// Base64 of one 384 KiB chunk plus a JSON envelope stays below `MAX_WS_MESSAGE` (1 MiB).
pub const ATTACHMENT_CHUNK_BYTES: usize = 384 * 1024;
pub const SETTINGS_KV_KEY: &str = "_settings";

pub const ANNOTATIONS_KV_PREFIX: &str = "annotations.v1:";
pub const MAX_ANNOTATIONS_PER_FILE: usize = 200;
pub const MAX_ANNOTATION_BYTES: usize = 16 * 1024;
pub const MAX_ANNOTATION_BODY_BYTES: usize = 4 * 1024;
pub const MAX_ANNOTATION_QUOTE_BYTES: usize = 2 * 1024;
pub const MAX_ANNOTATION_NEARBY_BYTES: usize = 512;
pub const MAX_ANNOTATIONS_TOTAL_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_SEARCH_QUERY_CHARS: usize = 256;
pub const MAX_WORKSPACE_WATCHES_PER_PLUGIN: usize = 4;
pub const MIN_WORKSPACE_WATCH_INTERVAL_MS: u64 = 250;
pub const MAX_WORKSPACE_WATCH_BATCH: usize = 32;

pub const ALL_BRIDGE_SCOPES: &[&str] = &[
    SCOPE_BOTS_READ,
    SCOPE_ROUTINES_READ,
    SCOPE_STORAGE_READ,
    SCOPE_STORAGE_WRITE,
    SCOPE_WORKSPACE_READ,
    SCOPE_WORKSPACE_WRITE,
    SCOPE_PLUGIN_RPC,
    SCOPE_CHAT_SEND,
    SCOPE_CHAT_CONTEXT_READ,
    SCOPE_CHAT_DRAFT_WRITE,
    SCOPE_CHAT_ATTACHMENTS_READ,
    SCOPE_CHAT_ANNOTATIONS_READ,
    SCOPE_CHAT_ANNOTATIONS_WRITE,
    SCOPE_GROUP_READ,
    SCOPE_UI_PREVIEW,
    SCOPE_UI_CONTEXT_MENU,
    SCOPE_CLIPBOARD_WRITE,
    SCOPE_CHAT_ATTACHMENTS_EXPORT,
];

static KV_KEY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z0-9._-]{1,64}$").expect("valid kv key regex"));
static ANNOTATION_FILE_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9._:/-]{1,256}$").expect("valid annotation fileId regex"));
static ANNOTATION_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9._-]{1,128}$").expect("valid annotation id regex"));

#[derive(Debug)]
pub enum BridgeError {
    Unauthorized(String),
    Forbidden(String),
    NotFound(String),
    BadRequest(String),
    PayloadTooLarge(String),
    Conflict(String),
    Internal(anyhow::Error),
}

impl std::fmt::Display for BridgeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unauthorized(m)
            | Self::Forbidden(m)
            | Self::NotFound(m)
            | Self::BadRequest(m)
            | Self::PayloadTooLarge(m)
            | Self::Conflict(m) => f.write_str(m),
            Self::Internal(err) => write!(f, "{err:#}"),
        }
    }
}

impl std::error::Error for BridgeError {}

impl From<anyhow::Error> for BridgeError {
    fn from(err: anyhow::Error) -> Self {
        Self::Internal(err)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssuedBridgeToken {
    pub token: String,
    pub plugin_id: String,
    pub scopes: Vec<String>,
    pub ui_bundle_hash: Option<String>,
    pub caller_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_bot_id: Option<String>,
    pub issued_at: i64,
    pub expires_at: i64,
}

#[derive(Clone, Debug)]
struct BridgeTokenRecord {
    plugin_id: String,
    granted_scopes: Vec<String>,
    ui_bundle_hash: Option<String>,
    caller_kind: String,
    bound_bot_id: Option<String>,
    issued_at: i64,
    expires_at: i64,
}

#[allow(dead_code, reason = "diagnostic metadata kept on authenticated bridge session")]
#[derive(Clone, Debug)]
pub struct BridgeAuth {
    pub plugin_id: String,
    pub granted_scopes: Vec<String>,
    pub ui_bundle_hash: Option<String>,
    pub caller_kind: String,
    pub bound_bot_id: Option<String>,
    pub issued_at: i64,
    pub expires_at: i64,
    pub canon_plugin_dir: PathBuf,
    pub token_hash: [u8; 32],
}

pub(crate) struct WorkspaceWatchHandle {
    plugin_id: String,
    cancel_tx: tokio::sync::watch::Sender<bool>,
}

#[derive(Default)]
pub(crate) struct BridgeRegistry {
    tokens: Mutex<HashMap<[u8; 32], BridgeTokenRecord>>,
    kv_lock: Mutex<()>,
    workspace_lock: Mutex<()>,
    annotations_lock: Mutex<()>,
    watchers: Mutex<HashMap<String, WorkspaceWatchHandle>>,
}

impl BridgeRegistry {
    pub fn issue(
        &self,
        entry: &PluginEntry,
        caller_kind: &str,
        caller_allowed_scopes: &[&str],
        bound_bot_id: Option<String>,
    ) -> Result<IssuedBridgeToken, BridgeError> {
        if let Some(bot_id) = bound_bot_id.as_deref()
            && bot_id.trim().is_empty()
        {
            return Err(BridgeError::BadRequest("`botId` must not be empty".into()));
        }
        let (plugin_id, manifest_scopes, ui_bundle_hash) = {
            let rt = entry.runtime.locked();
            if rt.state != PluginState::Running {
                return Err(BridgeError::Conflict(format!("plugin `{}` is not running", entry.id)));
            }
            let verified = rt
                .verified
                .as_ref()
                .ok_or_else(|| BridgeError::Conflict(format!("plugin `{}` has no verified manifest", entry.id)))?;
            (verified.manifest.id.clone(), verified.manifest.scopes.clone(), rt.ui_bundle_hash.clone())
        };

        let mut granted = Vec::new();
        for scope in manifest_scopes {
            if ALL_BRIDGE_SCOPES.contains(&scope.as_str())
                && caller_allowed_scopes.contains(&scope.as_str())
                && !granted.contains(&scope)
            {
                granted.push(scope);
            }
        }

        let raw_bytes = crypto::random::<32>();
        let token = crypto::b64(&raw_bytes);
        let token_hash = crypto::sha256(&[token.as_bytes()]);
        let issued_at = now_ms();
        let expires_at = issued_at + BRIDGE_TOKEN_TTL_MS;

        let record = BridgeTokenRecord {
            plugin_id: plugin_id.clone(),
            granted_scopes: granted.clone(),
            ui_bundle_hash: ui_bundle_hash.clone(),
            caller_kind: caller_kind.to_owned(),
            bound_bot_id: bound_bot_id.clone(),
            issued_at,
            expires_at,
        };

        {
            let mut tokens = self.tokens.locked();
            tokens.retain(|_, rec| rec.expires_at > issued_at);
            tokens.insert(token_hash, record);
        }

        Ok(IssuedBridgeToken {
            token,
            plugin_id,
            scopes: granted,
            ui_bundle_hash,
            caller_kind: caller_kind.to_owned(),
            bound_bot_id,
            issued_at,
            expires_at,
        })
    }

    pub fn revoke_plugin(&self, plugin_id: &str) {
        {
            let mut tokens = self.tokens.locked();
            tokens.retain(|_, rec| rec.plugin_id != plugin_id);
        }
        let mut watchers = self.watchers.locked();
        let removed_ids: Vec<String> = watchers
            .iter()
            .filter_map(|(id, h)| (h.plugin_id == plugin_id).then(|| id.clone()))
            .collect();
        for id in removed_ids {
            if let Some(handle) = watchers.remove(&id) {
                let _ = handle.cancel_tx.send(true);
            }
        }
    }

    pub fn revoke_all(&self) {
        self.tokens.locked().clear();
        let mut watchers = self.watchers.locked();
        for (_, handle) in watchers.drain() {
            let _ = handle.cancel_tx.send(true);
        }
    }

    pub(crate) fn is_token_live(&self, manager: &PluginManager, plugin_id: &str, token_hash: &[u8; 32]) -> bool {
        let now = now_ms();
        let valid_token = {
            let mut tokens = self.tokens.locked();
            match tokens.get(token_hash) {
                Some(rec) if rec.plugin_id == plugin_id && rec.expires_at > now => true,
                Some(_) => {
                    tokens.remove(token_hash);
                    false
                }
                None => false,
            }
        };
        if !valid_token {
            return false;
        }
        let entries = manager.entries.locked();
        entries
            .get(plugin_id)
            .is_some_and(|entry| entry.runtime.locked().state == PluginState::Running)
    }

    #[cfg(test)]
    pub(crate) fn active_watcher_count(&self, plugin_id: &str) -> usize {
        self.watchers.locked().values().filter(|h| h.plugin_id == plugin_id).count()
    }

    #[cfg(test)]
    pub(crate) fn force_expire_for_test(&self, token: &str) {
        let token_hash = crypto::sha256(&[token.as_bytes()]);
        if let Some(rec) = self.tokens.locked().get_mut(&token_hash) {
            rec.expires_at = now_ms() - 1;
        }
    }

    pub fn authenticate(
        &self,
        manager: &PluginManager,
        raw_token: &str,
        required_scope: &str,
    ) -> Result<BridgeAuth, BridgeError> {
        if raw_token.is_empty() {
            return Err(BridgeError::Unauthorized("missing bridge token".into()));
        }
        let token_hash = crypto::sha256(&[raw_token.as_bytes()]);
        let now = now_ms();
        let record = {
            let mut tokens = self.tokens.locked();
            let Some(rec) = tokens.get(&token_hash).cloned() else {
                return Err(BridgeError::Unauthorized("invalid or revoked bridge token".into()));
            };
            if rec.expires_at <= now {
                tokens.remove(&token_hash);
                return Err(BridgeError::Unauthorized("bridge token expired".into()));
            }
            rec
        };

        let entry = {
            let entries = manager.entries.locked();
            entries.get(&record.plugin_id).cloned()
        }
        .ok_or_else(|| BridgeError::Unauthorized("plugin is no longer installed".into()))?;

        let canon_plugin_dir = {
            let rt = entry.runtime.locked();
            if rt.state != PluginState::Running {
                return Err(BridgeError::Unauthorized("plugin is not running".into()));
            }
            if rt.ui_bundle_hash != record.ui_bundle_hash {
                return Err(BridgeError::Unauthorized("plugin bundle changed; bridge token invalidated".into()));
            }
            rt.verified
                .as_ref()
                .map(|v| v.canon_plugin_dir.clone())
                .ok_or_else(|| BridgeError::Unauthorized("plugin manifest unavailable".into()))?
        };

        if !record.granted_scopes.iter().any(|s| s == required_scope) {
            return Err(BridgeError::Forbidden(format!("bridge token lacks required scope `{required_scope}`")));
        }

        Ok(BridgeAuth {
            plugin_id: record.plugin_id,
            granted_scopes: record.granted_scopes,
            ui_bundle_hash: record.ui_bundle_hash,
            caller_kind: record.caller_kind,
            bound_bot_id: record.bound_bot_id,
            issued_at: record.issued_at,
            expires_at: record.expires_at,
            canon_plugin_dir,
            token_hash,
        })
    }

    pub fn read_bots(hub: &Hub) -> Result<Value, BridgeError> {
        let rows = hub.store.bots()?;
        let bots: Vec<Value> = rows
            .into_iter()
            .filter(|row| !row.deleted && !row.config.is_thread() && !row.config.plain)
            .map(|row| sanitized_bot(hub, &row))
            .collect();
        Ok(json!({ "bots": bots }))
    }

    pub fn read_routines(hub: &Hub, bot_id: Option<&str>) -> Value {
        hub.routines.list_public(bot_id)
    }

    pub fn kv_get(&self, canon_plugin_dir: &Path, key: &str) -> Result<Value, BridgeError> {
        validate_kv_key(key)?;
        let _guard = self.kv_lock.locked();
        let kv_dir = ensure_kv_dir(canon_plugin_dir, false)?;
        let Some(kv_dir) = kv_dir else {
            return Ok(json!({ "key": key, "found": false, "value": Value::Null }));
        };
        let target = resolve_kv_file(&kv_dir, key)?;
        if !target.exists() {
            return Ok(json!({ "key": key, "found": false, "value": Value::Null }));
        }
        let canon_target = ensure_safe_kv_target(&kv_dir, &target)?;
        let raw = std::fs::read_to_string(&canon_target).map_err(|e| BridgeError::Internal(e.into()))?;
        let value: Value = serde_json::from_str(&raw).map_err(|e| BridgeError::Internal(e.into()))?;
        Ok(json!({ "key": key, "found": true, "value": value }))
    }

    pub fn kv_list(&self, canon_plugin_dir: &Path) -> Result<Value, BridgeError> {
        let _guard = self.kv_lock.locked();
        let Some(kv_dir) = ensure_kv_dir(canon_plugin_dir, false)? else {
            return Ok(json!({ "keys": [], "totalBytes": 0 }));
        };
        let mut keys = Vec::new();
        let mut total_bytes = 0usize;
        let entries = std::fs::read_dir(&kv_dir).map_err(|e| BridgeError::Internal(e.into()))?;
        for item in entries.flatten() {
            let path = item.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
            if meta.file_type().is_symlink() || !meta.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else { continue };
            if name.starts_with('.') {
                continue;
            }
            if let Some(key) = name.strip_suffix(".json")
                && validate_kv_key(key).is_ok()
            {
                // Hide host-managed settings keys from storage.list (use settings.get instead).
                if key == SETTINGS_KV_KEY || key.starts_with("_settings.") {
                    continue;
                }
                total_bytes = total_bytes.saturating_add(usize::try_from(meta.len()).unwrap_or(usize::MAX));
                keys.push(key.to_owned());
            }
        }
        keys.sort();
        Ok(json!({ "keys": keys, "totalBytes": total_bytes }))
    }

    pub fn kv_set(&self, canon_plugin_dir: &Path, key: &str, value: &Value) -> Result<Value, BridgeError> {
        validate_kv_key(key)?;
        let bytes =
            serde_json::to_vec(value).map_err(|e| BridgeError::BadRequest(format!("invalid JSON value: {e}")))?;
        if bytes.len() > MAX_KV_VALUE_BYTES {
            return Err(BridgeError::PayloadTooLarge(format!(
                "key `{key}` exceeds per-key limit of {MAX_KV_VALUE_BYTES} bytes"
            )));
        }

        let _guard = self.kv_lock.locked();
        let kv_dir = ensure_kv_dir(canon_plugin_dir, true)?.expect("create=true always yields directory");
        let target = resolve_kv_file(&kv_dir, key)?;
        if std::fs::symlink_metadata(&target).is_ok() {
            let _ = ensure_safe_kv_target(&kv_dir, &target)?;
        }

        let existing_other_bytes = total_kv_bytes_excluding(&kv_dir, target.file_name())?;
        if existing_other_bytes.saturating_add(bytes.len()) > MAX_KV_TOTAL_BYTES {
            return Err(BridgeError::PayloadTooLarge(format!(
                "plugin storage exceeds {MAX_KV_TOTAL_BYTES} byte total quota"
            )));
        }

        let tmp_path = kv_dir.join(format!(".tmp-{}", uuid::Uuid::new_v4()));
        std::fs::write(&tmp_path, &bytes).map_err(|e| BridgeError::Internal(e.into()))?;
        if let Err(err) = std::fs::rename(&tmp_path, &target) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(BridgeError::Internal(err.into()));
        }
        Ok(json!({ "key": key, "bytes": bytes.len(), "ok": true }))
    }

    pub fn kv_remove(&self, canon_plugin_dir: &Path, key: &str) -> Result<Value, BridgeError> {
        validate_kv_key(key)?;
        let _guard = self.kv_lock.locked();
        let Some(kv_dir) = ensure_kv_dir(canon_plugin_dir, false)? else {
            return Ok(json!({ "key": key, "removed": false }));
        };
        let target = resolve_kv_file(&kv_dir, key)?;
        if std::fs::symlink_metadata(&target).is_err() {
            return Ok(json!({ "key": key, "removed": false }));
        }
        let canon_target = ensure_safe_kv_target(&kv_dir, &target)?;
        std::fs::remove_file(&canon_target).map_err(|e| BridgeError::Internal(e.into()))?;
        Ok(json!({ "key": key, "removed": true }))
    }

    /// Lists uploads and shared files belonging to `bot_id`, newest first.
    ///
    /// Only entries attached to the bound bot's own conversation are visible; each entry's
    /// `botId` is rechecked before it is returned so guessing another bot's UUID cannot enumerate it.
    pub fn attachments_list(hub: &Hub, bot_id: &str) -> Result<Value, BridgeError> {
        let row = hub
            .store
            .bot(bot_id)
            .map_err(BridgeError::Internal)?
            .filter(|row| !row.deleted)
            .ok_or_else(|| BridgeError::NotFound(format!("unknown bot `{bot_id}`")))?;
        let uploads_root = uploads::root(&row.config);
        let shared_root = files::root(bot_id);
        let messages = hub.store.file_messages(bot_id, 500).map_err(BridgeError::Internal)?;
        let mut items = Vec::new();
        let mut seen = std::collections::HashSet::new();

        for entry in &messages {
            if entry.bot_id != bot_id {
                continue;
            }
            for (source, value) in entry.data["attachments"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|value| ("uploads", value))
                .chain(entry.data["files"].as_array().into_iter().flatten().map(|value| ("shared-files", value)))
            {
                let Some(id) = value["id"].as_str() else { continue };
                if !seen.insert((source, id.to_owned())) {
                    continue;
                }
                let Some(name) = value["name"].as_str() else { continue };
                let size = value["size"].as_u64().unwrap_or(0);
                let path = if source == "uploads" {
                    uploads::path_of(&uploads_root, value)
                } else {
                    uuid::Uuid::parse_str(id).ok().map(|file_id| shared_root.join(file_id.to_string()))
                };
                let Some(path) = path else { continue };
                let Ok(canon_root) =
                    std::fs::canonicalize(if source == "uploads" { &uploads_root } else { &shared_root })
                else {
                    continue;
                };
                let Ok(canon_path) = std::fs::canonicalize(&path) else { continue };
                if !canon_path.starts_with(&canon_root) {
                    continue;
                }
                let Ok(meta) = std::fs::metadata(&canon_path) else { continue };
                if !meta.is_file() || meta.len() > MAX_ATTACHMENT_BYTES {
                    continue;
                }
                items.push(json!({
                    "source": source,
                    "id": id,
                    "entryId": entry.id,
                    "botId": entry.bot_id,
                    "name": name,
                    "size": size.min(meta.len()),
                    "mimeType": attachment_mime(name),
                }));
            }
        }
        items.sort_by(|a, b| {
            b["entryId"].as_str().cmp(&a["entryId"].as_str()).then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
        });
        Ok(json!({ "attachments": items }))
    }

    /// Reads one bounded chunk of an attachment that belongs to `bot_id`.
    pub fn attachment_read_chunk(
        hub: &Hub,
        bot_id: &str,
        source: &str,
        id: &str,
        entry_id: &str,
        offset: u64,
        length: usize,
    ) -> Result<Value, BridgeError> {
        let row = hub
            .store
            .bot(bot_id)
            .map_err(BridgeError::Internal)?
            .filter(|row| !row.deleted)
            .ok_or_else(|| BridgeError::NotFound(format!("unknown bot `{bot_id}`")))?;
        let Some(entry) = find_attachment_entry(hub, bot_id, source, id, entry_id)? else {
            return Err(BridgeError::Forbidden("cross-conversation access denied".into()));
        };
        let name = entry["name"].as_str().unwrap_or_default().to_owned();
        let (uploads_root, shared_root) = (uploads::root(&row.config), files::root(bot_id));
        let mut chunk =
            read_attachment_chunk_with_roots(&uploads_root, &shared_root, source, id, &name, offset, length)?;
        chunk["entryId"] = json!(entry_id);
        Ok(chunk)
    }

    pub fn list_workspaces(hub: &Hub) -> Result<Value, BridgeError> {
        let rows = hub.store.bots()?;
        let workspaces: Vec<Value> = rows
            .into_iter()
            .filter(|row| !row.deleted && !row.config.is_thread() && !row.config.plain)
            .map(|row| sanitized_workspace(&row))
            .collect();
        Ok(json!({ "workspaces": workspaces }))
    }

    pub fn workspace_list_files(&self, hub: &Hub, params: &Value) -> Result<Value, BridgeError> {
        let bot_id = required_bot_id(params)?;
        let canon_root = resolve_bot_workspace_root(hub, bot_id)?;
        let raw_prefix = params["prefix"].as_str().or_else(|| params["relativePath"].as_str()).unwrap_or("");
        let prefix_parts = parse_workspace_rel_parts(raw_prefix, true)?;
        let start_dir = resolve_existing_workspace_path(&canon_root, &prefix_parts)?;
        let start_meta = std::fs::symlink_metadata(&start_dir).map_err(|e| BridgeError::Internal(e.into()))?;
        if !start_meta.is_dir() {
            return Err(BridgeError::BadRequest("workspace prefix is not a directory".into()));
        }

        let max_depth = params["maxDepth"]
            .as_u64()
            .and_then(|d| usize::try_from(d).ok())
            .unwrap_or(DEFAULT_WORKSPACE_LIST_DEPTH)
            .clamp(1, MAX_WORKSPACE_LIST_DEPTH);
        let include_hidden = params["includeHidden"].as_bool().unwrap_or(false);
        let extensions: Vec<String> = params["extensions"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(|ext| {
                        let trimmed = ext.trim().to_ascii_lowercase();
                        if trimmed.starts_with('.') { trimmed } else { format!(".{trimmed}") }
                    })
                    .filter(|s| s.len() > 1)
                    .collect()
            })
            .unwrap_or_default();

        let _ = self;
        let (files, truncated) =
            walk_workspace_files(&start_dir, &prefix_parts, max_depth, include_hidden, &extensions)?;
        Ok(json!({
            "botId": bot_id,
            "prefix": prefix_parts.join("/"),
            "files": files,
            "truncated": truncated,
        }))
    }

    pub fn workspace_read_text(&self, hub: &Hub, params: &Value) -> Result<Value, BridgeError> {
        let _ = self;
        let bot_id = required_bot_id(params)?;
        let raw_rel = params["relativePath"]
            .as_str()
            .ok_or_else(|| BridgeError::BadRequest("`relativePath` is required".into()))?;
        let parts = parse_workspace_rel_parts(raw_rel, false)?;
        let canon_root = resolve_bot_workspace_root(hub, bot_id)?;
        let canon_target = resolve_existing_workspace_path(&canon_root, &parts)?;
        let meta = std::fs::symlink_metadata(&canon_target).map_err(|e| BridgeError::Internal(e.into()))?;
        if !meta.is_file() {
            return Err(BridgeError::BadRequest("target is not a regular file".into()));
        }
        if meta.len() > u64::try_from(MAX_WORKSPACE_TEXT_BYTES).unwrap_or(u64::MAX) {
            return Err(BridgeError::PayloadTooLarge(format!(
                "file exceeds {MAX_WORKSPACE_TEXT_BYTES} byte text read limit"
            )));
        }
        let bytes = std::fs::read(&canon_target).map_err(|e| BridgeError::Internal(e.into()))?;
        let content =
            String::from_utf8(bytes).map_err(|_| BridgeError::BadRequest("file is not valid UTF-8 text".into()))?;
        let byte_len = content.len();
        Ok(json!({
            "botId": bot_id,
            "relativePath": parts.join("/"),
            "content": content,
            "bytes": byte_len,
        }))
    }

    pub fn workspace_read_binary(&self, hub: &Hub, params: &Value) -> Result<Value, BridgeError> {
        let _ = self;
        let bot_id = required_bot_id(params)?;
        let raw_rel = params["relativePath"]
            .as_str()
            .ok_or_else(|| BridgeError::BadRequest("`relativePath` is required".into()))?;
        let parts = parse_workspace_rel_parts(raw_rel, false)?;
        let canon_root = resolve_bot_workspace_root(hub, bot_id)?;
        let canon_target = resolve_existing_workspace_path(&canon_root, &parts)?;
        let meta = std::fs::symlink_metadata(&canon_target).map_err(|e| BridgeError::Internal(e.into()))?;
        if !meta.is_file() {
            return Err(BridgeError::BadRequest("target is not a regular file".into()));
        }
        if meta.len() > u64::try_from(MAX_WORKSPACE_BINARY_BYTES).unwrap_or(u64::MAX) {
            return Err(BridgeError::PayloadTooLarge(format!(
                "file exceeds {MAX_WORKSPACE_BINARY_BYTES} byte binary read limit"
            )));
        }
        let bytes = std::fs::read(&canon_target).map_err(|e| BridgeError::Internal(e.into()))?;
        let encoded = STANDARD.encode(&bytes);
        Ok(json!({
            "botId": bot_id,
            "relativePath": parts.join("/"),
            "encoding": "base64",
            "data": encoded,
            "bytes": bytes.len(),
        }))
    }

    pub fn workspace_write_text(&self, hub: &Hub, params: &Value) -> Result<Value, BridgeError> {
        let bot_id = required_bot_id(params)?;
        let raw_rel = params["relativePath"]
            .as_str()
            .ok_or_else(|| BridgeError::BadRequest("`relativePath` is required".into()))?;
        let content =
            params["content"].as_str().ok_or_else(|| BridgeError::BadRequest("`content` must be a string".into()))?;
        if content.len() > MAX_WORKSPACE_TEXT_BYTES {
            return Err(BridgeError::PayloadTooLarge(format!(
                "content exceeds {MAX_WORKSPACE_TEXT_BYTES} byte text write limit"
            )));
        }
        let parts = parse_workspace_rel_parts(raw_rel, false)?;
        let canon_root = resolve_bot_workspace_root(hub, bot_id)?;

        let _guard = self.workspace_lock.locked();
        let target = resolve_write_workspace_target(&canon_root, &parts)?;
        let parent = target.parent().ok_or_else(|| BridgeError::Forbidden("invalid workspace parent".into()))?;
        let tmp_path = parent.join(format!(".codync-tmp-{}", uuid::Uuid::new_v4()));
        {
            let mut f = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&tmp_path)
                .map_err(|e| BridgeError::Internal(e.into()))?;
            if let Err(err) = f.write_all(content.as_bytes()).and_then(|()| f.sync_all()) {
                drop(f);
                let _ = std::fs::remove_file(&tmp_path);
                return Err(BridgeError::Internal(err.into()));
            }
        }
        if let Err(err) = std::fs::rename(&tmp_path, &target) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(BridgeError::Internal(err.into()));
        }
        Ok(json!({
            "botId": bot_id,
            "relativePath": parts.join("/"),
            "bytes": content.len(),
            "ok": true,
        }))
    }

    pub fn annotations_list(&self, hub: &Hub, bot_id: &str, params: &Value) -> Result<Value, BridgeError> {
        ensure_live_bot(hub, bot_id)?;
        let file_id = validate_annotation_file_id(params)?;
        let _guard = self.annotations_lock.locked();
        let shard_key = annotations_shard_key(bot_id, file_id);
        let items = read_annotation_shard(hub, &shard_key, bot_id, file_id)?;
        Ok(json!({
            "botId": bot_id,
            "fileId": file_id,
            "annotations": items,
        }))
    }

    pub fn annotations_save(
        &self,
        hub: &Hub,
        plugin_id: &str,
        bot_id: &str,
        params: &Value,
    ) -> Result<Value, BridgeError> {
        ensure_live_bot(hub, bot_id)?;
        let payload = params.get("annotation").filter(|v| v.is_object()).unwrap_or(params);
        let file_id = validate_annotation_file_id(payload).or_else(|_| validate_annotation_file_id(params))?;
        let body = payload["body"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| BridgeError::BadRequest("`body` is required".into()))?;
        if body.len() > MAX_ANNOTATION_BODY_BYTES {
            return Err(BridgeError::PayloadTooLarge(format!(
                "annotation `body` exceeds {MAX_ANNOTATION_BODY_BYTES} byte limit"
            )));
        }
        let file_name = match payload.get("fileName").and_then(Value::as_str) {
            Some(raw) => {
                let clean = sanitize_plain_text(raw);
                if clean.is_empty() || clean.chars().count() > 256 {
                    return Err(BridgeError::BadRequest("invalid `fileName`".into()));
                }
                clean
            }
            None => file_id.rsplit('/').next().unwrap_or(file_id).chars().take(256).collect(),
        };
        let relative_path = match payload.get("relativePath") {
            Some(Value::Null) | None => None,
            Some(Value::String(raw)) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    None
                } else if trimmed.len() > 512 || trimmed.contains('\0') || trimmed.contains("..") {
                    return Err(BridgeError::BadRequest("invalid `relativePath`".into()));
                } else {
                    Some(trimmed.to_owned())
                }
            }
            Some(_) => return Err(BridgeError::BadRequest("`relativePath` must be a string".into())),
        };
        let anchor = validate_annotation_anchor(payload.get("anchor"))?;

        let requested_id = payload
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(id) = requested_id
            && !ANNOTATION_ID_RE.is_match(id)
        {
            return Err(BridgeError::BadRequest("invalid annotation `id`".into()));
        }

        let _guard = self.annotations_lock.locked();
        let shard_key = annotations_shard_key(bot_id, file_id);
        let mut items = read_annotation_shard(hub, &shard_key, bot_id, file_id)?;
        let now = now_ms();
        let existing_idx = requested_id.and_then(|id| items.iter().position(|item| item["id"].as_str() == Some(id)));
        if existing_idx.is_none() && items.len() >= MAX_ANNOTATIONS_PER_FILE {
            return Err(BridgeError::PayloadTooLarge(format!(
                "file `{file_id}` reached the {MAX_ANNOTATIONS_PER_FILE} annotation limit"
            )));
        }

        let created_at = existing_idx
            .and_then(|idx| items[idx]["createdAt"].as_i64())
            .unwrap_or(now);
        let id = requested_id
            .map(str::to_owned)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let mut record = json!({
            "id": id,
            "botId": bot_id,
            "fileId": file_id,
            "fileName": file_name,
            "anchor": anchor,
            "body": body,
            "pluginId": plugin_id,
            "createdAt": created_at,
            "updatedAt": now,
        });
        if let Some(rel) = relative_path {
            record["relativePath"] = Value::String(rel);
        }
        let item_bytes =
            serde_json::to_vec(&record).map_err(|e| BridgeError::BadRequest(format!("invalid annotation: {e}")))?;
        if item_bytes.len() > MAX_ANNOTATION_BYTES {
            return Err(BridgeError::PayloadTooLarge(format!(
                "annotation exceeds {MAX_ANNOTATION_BYTES} byte limit"
            )));
        }

        if let Some(idx) = existing_idx {
            items[idx] = record.clone();
        } else {
            items.push(record.clone());
        }

        let serialized = serde_json::to_string(&items).map_err(|e| BridgeError::Internal(e.into()))?;
        let mut total_bytes = serialized.len();
        for key in hub.store.kv_prefix(ANNOTATIONS_KV_PREFIX) {
            if key == shard_key {
                continue;
            }
            if let Ok(Some(v)) = hub.store.kv_read(&key) {
                total_bytes = total_bytes.saturating_add(v.len());
            }
        }
        if total_bytes > MAX_ANNOTATIONS_TOTAL_BYTES {
            return Err(BridgeError::PayloadTooLarge(format!(
                "annotations store exceeds {MAX_ANNOTATIONS_TOTAL_BYTES} byte total quota"
            )));
        }
        hub.store.kv_set(&shard_key, &serialized).map_err(BridgeError::Internal)?;
        Ok(json!({
            "ok": true,
            "botId": bot_id,
            "fileId": file_id,
            "annotation": record,
        }))
    }

    pub fn annotations_delete(&self, hub: &Hub, bot_id: &str, params: &Value) -> Result<Value, BridgeError> {
        ensure_live_bot(hub, bot_id)?;
        let file_id = validate_annotation_file_id(params)?;
        let id = params["id"]
            .as_str()
            .or_else(|| params["annotationId"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| BridgeError::BadRequest("`id` is required".into()))?;
        if !ANNOTATION_ID_RE.is_match(id) {
            return Err(BridgeError::BadRequest("invalid annotation `id`".into()));
        }
        let _guard = self.annotations_lock.locked();
        let shard_key = annotations_shard_key(bot_id, file_id);
        let mut items = read_annotation_shard(hub, &shard_key, bot_id, file_id)?;
        let before = items.len();
        items.retain(|item| item["id"].as_str() != Some(id));
        let deleted = items.len() != before;
        if deleted {
            if items.is_empty() {
                hub.store.kv_delete(&shard_key).map_err(BridgeError::Internal)?;
            } else {
                let serialized = serde_json::to_string(&items).map_err(|e| BridgeError::Internal(e.into()))?;
                hub.store.kv_set(&shard_key, &serialized).map_err(BridgeError::Internal)?;
            }
        }
        Ok(json!({
            "ok": true,
            "botId": bot_id,
            "fileId": file_id,
            "id": id,
            "deleted": deleted,
        }))
    }

    pub fn chat_search_messages(hub: &Hub, bot_id: &str, params: &Value) -> Result<Value, BridgeError> {
        ensure_live_bot(hub, bot_id)?;
        let raw_query = params["query"]
            .as_str()
            .ok_or_else(|| BridgeError::BadRequest("`query` is required".into()))?;
        let query = raw_query.trim();
        if query.is_empty() {
            return Err(BridgeError::BadRequest("`query` must not be empty".into()));
        }
        if query.chars().count() > MAX_SEARCH_QUERY_CHARS {
            return Err(BridgeError::BadRequest(format!(
                "`query` exceeds {MAX_SEARCH_QUERY_CHARS} character limit"
            )));
        }
        let limit = params["limit"].as_i64().unwrap_or(20).clamp(1, 50);
        let rows = hub.store.search_bot_entries(bot_id, query, limit).map_err(BridgeError::Internal)?;
        let matches: Vec<Value> = rows
            .into_iter()
            .map(|entry| {
                let text = entry.data["text"].as_str().unwrap_or_default();
                let has_attachments = entry.data["attachments"].as_array().is_some_and(|a| !a.is_empty())
                    || entry.data["files"].as_array().is_some_and(|a| !a.is_empty());
                json!({
                    "messageId": entry.id,
                    "role": entry.kind,
                    "snippet": build_search_snippet(text, query),
                    "createdAt": entry.created_at,
                    "hasAttachments": has_attachments,
                })
            })
            .collect();
        Ok(json!({
            "botId": bot_id,
            "query": query,
            "matches": matches,
        }))
    }

    pub fn chat_verify_message(hub: &Hub, bot_id: &str, params: &Value) -> Result<Value, BridgeError> {
        ensure_live_bot(hub, bot_id)?;
        let message_id = params["messageId"]
            .as_str()
            .or_else(|| params["id"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| BridgeError::BadRequest("`messageId` is required".into()))?;
        let Some(entry) = hub.store.entry(message_id) else {
            return Err(BridgeError::NotFound("message not found".into()));
        };
        if entry.bot_id != bot_id {
            return Err(BridgeError::Forbidden("cross-conversation access denied".into()));
        }
        let removed = entry.data["removed"].as_bool().unwrap_or(false);
        let side = entry.data["side"].as_bool().unwrap_or(false);
        if removed || side || !matches!(entry.kind.as_str(), "user" | "agent") {
            return Err(BridgeError::NotFound("message not found".into()));
        }
        Ok(json!({
            "ok": true,
            "botId": bot_id,
            "messageId": message_id,
        }))
    }

    pub fn group_get_context(hub: &Hub, bot_id: &str) -> Result<Value, BridgeError> {
        let row = require_group_row(hub, bot_id)?;
        let cfg = &row.config;
        let project_path = cfg.projects.first().map(|s| s.trim()).filter(|s| !s.is_empty());
        let workspace_label = project_path
            .and_then(|p| Path::new(p).file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty());
        let member_count = cfg
            .members
            .iter()
            .filter(|id| {
                crate::network::is_remote_address(id)
                    || hub.store.bot(id).ok().flatten().is_some_and(|m| !m.deleted)
            })
            .count();
        Ok(json!({
            "groupId": cfg.id,
            "name": cfg.name,
            "topic": cfg.description,
            "description": cfg.description,
            "memberCount": member_count,
            "hasWorkspace": project_path.is_some(),
            "workspaceLabel": workspace_label,
        }))
    }

    pub fn group_list_members(hub: &Hub, bot_id: &str) -> Result<Value, BridgeError> {
        let row = require_group_row(hub, bot_id)?;
        let mut members = Vec::new();
        for member_id in &row.config.members {
            if crate::network::is_remote_address(member_id) {
                let (agent, _) = crate::network::split_address(member_id);
                let name = hub
                    .network
                    .remote_member_info(member_id)
                    .map(|info| info.name)
                    .unwrap_or_else(|| agent.to_owned());
                members.push(json!({
                    "botId": member_id,
                    "name": name,
                    "role": Value::Null,
                    "backend": "remote",
                    "state": "remote",
                }));
                continue;
            }
            if let Ok(Some(member_row)) = hub.store.bot(member_id)
                && !member_row.deleted
            {
                let cfg = &member_row.config;
                let rt = hub.runtime(&cfg.id);
                members.push(json!({
                    "botId": cfg.id,
                    "name": cfg.name,
                    "role": if cfg.lead { Value::String("lead".to_owned()) } else { Value::Null },
                    "backend": cfg.backend,
                    "state": rt.status,
                }));
            }
        }
        Ok(json!({
            "groupId": row.config.id,
            "members": members,
        }))
    }

    pub fn group_list_shared_files(hub: &Hub, bot_id: &str) -> Result<Value, BridgeError> {
        let row = require_group_row(hub, bot_id)?;
        let listed = Self::attachments_list(hub, &row.config.id)?;
        Ok(json!({
            "groupId": row.config.id,
            "files": listed["attachments"],
        }))
    }

    pub fn workspace_stat(&self, hub: &Hub, bot_id: &str, params: &Value) -> Result<Value, BridgeError> {
        let _ = self;
        let raw_rel = params["relativePath"]
            .as_str()
            .ok_or_else(|| BridgeError::BadRequest("`relativePath` is required".into()))?;
        let parts = parse_workspace_rel_parts(raw_rel, true)?;
        let canon_root = resolve_bot_workspace_root(hub, bot_id)?;
        let rel_str = parts.join("/");

        let mut cur = canon_root.clone();
        for part in &parts {
            cur.push(part);
            match std::fs::symlink_metadata(&cur) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        return Err(BridgeError::Forbidden("symlinks are not permitted in workspace access".into()));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(json!({
                        "botId": bot_id,
                        "relativePath": rel_str,
                        "exists": false,
                    }));
                }
                Err(e) => return Err(BridgeError::Internal(e.into())),
            }
        }
        let canon = match std::fs::canonicalize(&cur) {
            Ok(p) => p,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(json!({
                    "botId": bot_id,
                    "relativePath": rel_str,
                    "exists": false,
                }));
            }
            Err(e) => return Err(BridgeError::Internal(e.into())),
        };
        if !canon.starts_with(&canon_root) {
            return Err(BridgeError::Forbidden("workspace path escaped project root".into()));
        }
        let meta = std::fs::symlink_metadata(&canon).map_err(|e| BridgeError::Internal(e.into()))?;
        let kind = if meta.is_dir() {
            "dir"
        } else if meta.is_file() {
            "file"
        } else {
            return Err(BridgeError::Forbidden("unsupported workspace entry type".into()));
        };
        let modified_at = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .and_then(|d| u64::try_from(d.as_millis()).ok());
        Ok(json!({
            "botId": bot_id,
            "relativePath": rel_str,
            "exists": true,
            "kind": kind,
            "size": if meta.is_file() { meta.len() } else { 0 },
            "modifiedAtMs": modified_at,
        }))
    }

    pub fn workspace_watch(
        &self,
        manager: &std::sync::Arc<PluginManager>,
        hub: &Hub,
        auth: &BridgeAuth,
        bot_id: &str,
        params: &Value,
    ) -> Result<Value, BridgeError> {
        let raw_prefix = params["prefix"].as_str().or_else(|| params["relativePath"].as_str()).unwrap_or("");
        let prefix_parts = parse_workspace_rel_parts(raw_prefix, true)?;
        let canon_root = resolve_bot_workspace_root(hub, bot_id)?;
        let start_dir = resolve_existing_workspace_path(&canon_root, &prefix_parts)?;
        let start_meta = std::fs::symlink_metadata(&start_dir).map_err(|e| BridgeError::Internal(e.into()))?;
        if !start_meta.is_dir() {
            return Err(BridgeError::BadRequest("workspace watch prefix is not a directory".into()));
        }

        let max_depth = params["maxDepth"]
            .as_u64()
            .and_then(|d| usize::try_from(d).ok())
            .unwrap_or(DEFAULT_WORKSPACE_LIST_DEPTH)
            .clamp(1, MAX_WORKSPACE_LIST_DEPTH);
        let debounce_ms = params["debounceMs"]
            .as_u64()
            .unwrap_or(350)
            .clamp(MIN_WORKSPACE_WATCH_INTERVAL_MS, 5_000);
        let extensions: Vec<String> = params["extensions"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(|ext| {
                        let trimmed = ext.trim().to_ascii_lowercase();
                        if trimmed.starts_with('.') { trimmed } else { format!(".{trimmed}") }
                    })
                    .filter(|s| s.len() > 1)
                    .collect()
            })
            .unwrap_or_default();

        let watch_id = uuid::Uuid::new_v4().to_string();
        let (cancel_tx, mut cancel_rx) = tokio::sync::watch::channel(false);
        {
            let mut watchers = self.watchers.locked();
            let count = watchers.values().filter(|h| h.plugin_id == auth.plugin_id).count();
            if count >= MAX_WORKSPACE_WATCHES_PER_PLUGIN {
                return Err(BridgeError::Conflict(format!(
                    "plugin `{}` reached maximum of {MAX_WORKSPACE_WATCHES_PER_PLUGIN} workspace watchers",
                    auth.plugin_id
                )));
            }
            watchers.insert(
                watch_id.clone(),
                WorkspaceWatchHandle { plugin_id: auth.plugin_id.clone(), cancel_tx },
            );
        }

        let prefix_joined = prefix_parts.join("/");
        let initial = snapshot_watch_tree(&start_dir, &prefix_parts, max_depth, &extensions);
        let weak_mgr = std::sync::Arc::downgrade(manager);
        let plugin_id = auth.plugin_id.clone();
        let token_hash = auth.token_hash;
        let bot_id_owned = bot_id.to_owned();
        let watch_id_task = watch_id.clone();
        let events_tx = manager.events.clone();

        tokio::spawn(async move {
            let mut prev = initial;
            loop {
                tokio::select! {
                    () = tokio::time::sleep(std::time::Duration::from_millis(debounce_ms)) => {},
                    changed = cancel_rx.changed() => {
                        if changed.is_err() || *cancel_rx.borrow() {
                            break;
                        }
                    }
                }
                if *cancel_rx.borrow() {
                    break;
                }
                let Some(mgr) = weak_mgr.upgrade() else {
                    break;
                };
                if !mgr.bridge.is_token_live(&mgr, &plugin_id, &token_hash) {
                    mgr.bridge.watchers.locked().remove(&watch_id_task);
                    break;
                }
                let next = match tokio::task::spawn_blocking({
                    let start_dir = start_dir.clone();
                    let prefix_parts = prefix_parts.clone();
                    let extensions = extensions.clone();
                    move || snapshot_watch_tree(&start_dir, &prefix_parts, max_depth, &extensions)
                })
                .await
                {
                    Ok(snap) => snap,
                    Err(_) => break,
                };
                let (batch, overflow) = diff_watch_trees(&prev, &next);
                prev = next;
                if !batch.is_empty() {
                    let _ = events_tx.send(json!({
                        "type": "plugins.workspaceChanged",
                        "pluginId": plugin_id,
                        "botId": bot_id_owned,
                        "watchId": watch_id_task,
                        "events": batch,
                        "overflow": overflow,
                    }));
                }
            }
        });

        Ok(json!({
            "watchId": watch_id,
            "botId": bot_id,
            "prefix": prefix_joined,
            "maxDepth": max_depth,
            "debounceMs": debounce_ms,
        }))
    }

    pub fn workspace_unwatch(&self, plugin_id: &str, watch_id: &str) -> Result<Value, BridgeError> {
        let trimmed = watch_id.trim();
        if trimmed.is_empty() {
            return Err(BridgeError::BadRequest("`watchId` is required".into()));
        }
        let mut watchers = self.watchers.locked();
        let removed = match watchers.get(trimmed) {
            Some(handle) if handle.plugin_id == plugin_id => {
                if let Some(h) = watchers.remove(trimmed) {
                    let _ = h.cancel_tx.send(true);
                }
                true
            }
            Some(_) => return Err(BridgeError::Forbidden("cannot unwatch another plugin watcher".into())),
            None => false,
        };
        Ok(json!({ "ok": true, "watchId": trimmed, "removed": removed }))
    }
}

fn ensure_live_bot(hub: &Hub, bot_id: &str) -> Result<BotRow, BridgeError> {
    hub.store
        .bot(bot_id)
        .map_err(BridgeError::Internal)?
        .filter(|r| !r.deleted)
        .ok_or_else(|| BridgeError::NotFound(format!("unknown bot `{bot_id}`")))
}

fn require_group_row(hub: &Hub, bot_id: &str) -> Result<BotRow, BridgeError> {
    let row = ensure_live_bot(hub, bot_id)?;
    if !row.config.is_group() {
        return Err(BridgeError::Forbidden("current conversation is not a group".into()));
    }
    Ok(row)
}

fn validate_annotation_file_id(params: &Value) -> Result<&str, BridgeError> {
    let file_id = params["fileId"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| BridgeError::BadRequest("`fileId` is required".into()))?;
    if !ANNOTATION_FILE_ID_RE.is_match(file_id) {
        return Err(BridgeError::BadRequest("invalid `fileId`".into()));
    }
    Ok(file_id)
}

fn annotations_shard_key(bot_id: &str, file_id: &str) -> String {
    let digest = crypto::sha256(&[bot_id.as_bytes(), b"\0", file_id.as_bytes()]);
    let mut hex = String::with_capacity(32);
    for b in &digest[..16] {
        use std::fmt::Write as _;
        let _ = write!(hex, "{b:02x}");
    }
    format!("{ANNOTATIONS_KV_PREFIX}{hex}")
}

fn read_annotation_shard(hub: &Hub, shard_key: &str, bot_id: &str, file_id: &str) -> Result<Vec<Value>, BridgeError> {
    let Some(raw) = hub.store.kv_read(shard_key).map_err(BridgeError::Internal)? else {
        return Ok(Vec::new());
    };
    let arr: Vec<Value> = serde_json::from_str(&raw).map_err(|e| BridgeError::Internal(e.into()))?;
    Ok(arr
        .into_iter()
        .filter(|item| item["botId"].as_str() == Some(bot_id) && item["fileId"].as_str() == Some(file_id))
        .collect())
}

fn sanitize_plain_text(raw: &str) -> String {
    raw.chars().filter(|ch| !ch.is_control()).collect::<String>().trim().to_owned()
}

fn validate_annotation_anchor(raw: Option<&Value>) -> Result<Value, BridgeError> {
    let Some(val) = raw else {
        return Ok(json!({}));
    };
    let obj = val.as_object().ok_or_else(|| BridgeError::BadRequest("`anchor` must be an object".into()))?;
    let mut out = serde_json::Map::new();
    for key in ["page", "line", "row", "column"] {
        if let Some(v) = obj.get(key)
            && !v.is_null()
        {
            let num = v.as_u64().ok_or_else(|| BridgeError::BadRequest(format!("`anchor.{key}` must be a number")))?;
            out.insert(key.to_owned(), json!(num));
        }
    }
    for axis in ["pageWidthPt", "pageHeightPt"] {
        if let Some(v) = obj.get(axis)
            && !v.is_null()
        {
            let num = v
                .as_f64()
                .filter(|n| n.is_finite() && *n > 0.0)
                .ok_or_else(|| BridgeError::BadRequest(format!("`anchor.{axis}` must be a positive number")))?;
            out.insert(axis.to_owned(), json!(num));
        }
    }
    if let Some(sheet) = obj.get("sheet").and_then(Value::as_str) {
        let clean = sanitize_plain_text(sheet);
        if clean.chars().count() > 128 {
            return Err(BridgeError::BadRequest("`anchor.sheet` exceeds 128 chars".into()));
        }
        out.insert("sheet".to_owned(), json!(clean));
    }
    for text_key in ["quote", "excerpt", "selectedText", "header", "value"] {
        if let Some(val_str) = obj.get(text_key).and_then(Value::as_str) {
            if val_str.len() > MAX_ANNOTATION_QUOTE_BYTES {
                return Err(BridgeError::PayloadTooLarge(format!(
                    "`anchor.{text_key}` exceeds {MAX_ANNOTATION_QUOTE_BYTES} byte limit"
                )));
            }
            out.insert(text_key.to_owned(), json!(val_str));
        }
    }
    if let Some(nearby) = obj.get("nearbyText").and_then(Value::as_str) {
        if nearby.len() > MAX_ANNOTATION_NEARBY_BYTES {
            return Err(BridgeError::PayloadTooLarge(format!(
                "`anchor.nearbyText` exceeds {MAX_ANNOTATION_NEARBY_BYTES} byte limit"
            )));
        }
        out.insert("nearbyText".to_owned(), json!(nearby));
    }
    if let Some(rect) = obj.get("pageRect")
        && !rect.is_null()
    {
        out.insert("pageRect".to_owned(), validate_rect_obj(rect, "anchor.pageRect")?);
    }
    if let Some(rects) = obj.get("selectionRectsPt")
        && !rects.is_null()
    {
        let arr = rects
            .as_array()
            .ok_or_else(|| BridgeError::BadRequest("`anchor.selectionRectsPt` must be an array".into()))?;
        if arr.len() > 64 {
            return Err(BridgeError::PayloadTooLarge("`anchor.selectionRectsPt` exceeds 64 rect limit".into()));
        }
        let mut clean_rects = Vec::with_capacity(arr.len());
        for rect in arr {
            clean_rects.push(validate_rect_obj(rect, "anchor.selectionRectsPt[]")?);
        }
        out.insert("selectionRectsPt".to_owned(), Value::Array(clean_rects));
    }
    Ok(Value::Object(out))
}

fn validate_rect_obj(rect: &Value, label: &str) -> Result<Value, BridgeError> {
    let obj = rect.as_object().ok_or_else(|| BridgeError::BadRequest(format!("`{label}` must be an object")))?;
    let mut out = serde_json::Map::new();
    for axis in ["x", "y"] {
        let num = obj
            .get(axis)
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite())
            .ok_or_else(|| BridgeError::BadRequest(format!("`{label}.{axis}` must be a finite number")))?;
        out.insert(axis.to_owned(), json!(num));
    }
    for (short_key, long_key) in [("w", "width"), ("h", "height")] {
        let (used_key, val) = if let Some(v) = obj.get(short_key) {
            (short_key, v)
        } else if let Some(v) = obj.get(long_key) {
            (long_key, v)
        } else {
            return Err(BridgeError::BadRequest(format!(
                "`{label}.{short_key}` (or `{long_key}`) must be a finite number"
            )));
        };
        let num = val
            .as_f64()
            .filter(|v| v.is_finite())
            .ok_or_else(|| BridgeError::BadRequest(format!("`{label}.{used_key}` must be a finite number")))?;
        out.insert(used_key.to_owned(), json!(num));
    }
    Ok(Value::Object(out))
}

fn build_search_snippet(text: &str, query: &str) -> String {
    let clean = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let lower_clean = clean.to_lowercase();
    let lower_q = query.to_lowercase();
    let match_pos = lower_clean.find(&lower_q);
    let chars: Vec<char> = clean.chars().collect();
    if chars.len() <= 200 {
        return clean;
    }
    let start_char = match_pos
        .map(|byte_idx| clean[..byte_idx].chars().count().saturating_sub(40))
        .unwrap_or(0);
    let end_char = (start_char + 200).min(chars.len());
    let mut snippet: String = chars[start_char..end_char].iter().collect();
    if start_char > 0 {
        snippet = format!("…{snippet}");
    }
    if end_char < chars.len() {
        snippet.push('…');
    }
    snippet
}

type WatchSnapshot = std::collections::BTreeMap<String, (bool, u64, u64)>;

fn snapshot_watch_tree(
    start_dir: &Path,
    prefix_parts: &[String],
    max_depth: usize,
    extensions: &[String],
) -> WatchSnapshot {
    let mut out = WatchSnapshot::new();
    let mut queue: VecDeque<(PathBuf, Vec<String>, usize)> = VecDeque::new();
    queue.push_back((start_dir.to_path_buf(), prefix_parts.to_vec(), 0));
    while let Some((dir, rel_parts, depth)) = queue.pop_front() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for item in entries.flatten() {
            let Some(name) = item.file_name().to_str().map(str::to_owned) else { continue };
            if name == ".git" || name == "node_modules" || name == "target" || name.starts_with('.') || is_sensitive_name(&name) {
                continue;
            }
            let path = item.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
            if meta.file_type().is_symlink() {
                continue;
            }
            let mut next_parts = rel_parts.clone();
            next_parts.push(name.clone());
            let rel_str = next_parts.join("/");
            let modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .and_then(|d| u64::try_from(d.as_millis()).ok())
                .unwrap_or(0);
            if meta.is_dir() {
                if extensions.is_empty() {
                    out.insert(rel_str, (true, 0, modified));
                }
                if depth + 1 < max_depth {
                    queue.push_back((path, next_parts, depth + 1));
                }
            } else if meta.is_file() {
                if !extensions.is_empty() {
                    let lower = name.to_ascii_lowercase();
                    if !extensions.iter().any(|ext| lower.ends_with(ext)) {
                        continue;
                    }
                }
                out.insert(rel_str, (false, meta.len(), modified));
            }
        }
    }
    out
}

fn diff_watch_trees(prev: &WatchSnapshot, next: &WatchSnapshot) -> (Vec<Value>, bool) {
    let mut events = Vec::new();
    for (path, (is_dir, size, mtime)) in next {
        match prev.get(path) {
            None => events.push(json!({ "relativePath": path, "kind": if *is_dir { "dir" } else { "file" }, "change": "created", "size": size, "modifiedAtMs": mtime })),
            Some((was_dir, old_size, old_mtime)) if was_dir != is_dir || old_size != size || old_mtime != mtime => {
                events.push(json!({ "relativePath": path, "kind": if *is_dir { "dir" } else { "file" }, "change": "modified", "size": size, "modifiedAtMs": mtime }));
            }
            Some(_) => {}
        }
    }
    for (path, (is_dir, _, _)) in prev {
        if !next.contains_key(path) {
            events.push(json!({ "relativePath": path, "kind": if *is_dir { "dir" } else { "file" }, "change": "removed" }));
        }
    }
    let overflow = events.len() > MAX_WORKSPACE_WATCH_BATCH;
    if overflow {
        events.truncate(MAX_WORKSPACE_WATCH_BATCH);
    }
    (events, overflow)
}

fn sanitized_workspace(row: &BotRow) -> Value {
    let cfg = &row.config;
    let project_path = cfg.projects.first().map(|s| s.trim()).filter(|s| !s.is_empty());
    let has_project = project_path.is_some();
    let project_label = project_path
        .and_then(|p| Path::new(p).file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty());
    json!({
        "botId": cfg.id,
        "name": cfg.name,
        "kind": cfg.kind,
        "hasProject": has_project,
        "projectLabel": project_label,
    })
}

fn required_bot_id(params: &Value) -> Result<&str, BridgeError> {
    params["botId"]
        .as_str()
        .or_else(|| params["bot_id"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| BridgeError::BadRequest("`botId` is required".into()))
}

pub(crate) fn resolve_bot_workspace_root(hub: &Hub, bot_id: &str) -> Result<PathBuf, BridgeError> {
    let row = hub
        .store
        .bot(bot_id)?
        .filter(|r| !r.deleted)
        .ok_or_else(|| BridgeError::NotFound(format!("unknown bot `{bot_id}`")))?;
    let raw_project = if row.config.is_group_chat() {
        crate::chat::group::chats::owner_group(&hub.store, &row.config).and_then(|g| g.projects.into_iter().next())
    } else {
        row.config.projects.into_iter().next()
    };
    let raw_project = raw_project
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| BridgeError::BadRequest(format!("bot `{bot_id}` has no bound project workspace")))?;
    crate::network::workspace_proxy::validate_group_workspace_dir(Path::new(&raw_project))
        .map_err(|err| BridgeError::Forbidden(format!("{err:#}")))
}

pub(crate) fn is_sensitive_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == ".env"
        || lower.starts_with(".env.")
        || lower == ".ssh"
        || lower == ".gnupg"
        || lower == ".aws"
        || lower.starts_with("id_rsa")
        || lower.starts_with("id_ed25519")
        || Path::new(&lower)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| matches!(ext, "pem" | "key" | "p12" | "pfx"))
}

pub(crate) fn parse_workspace_rel_parts(raw: &str, allow_empty: bool) -> Result<Vec<String>, BridgeError> {
    if raw.contains('\0') {
        return Err(BridgeError::BadRequest("workspace path contains NUL".into()));
    }
    if raw.contains('\\') {
        return Err(BridgeError::BadRequest("workspace path must use '/' separators".into()));
    }
    if raw.starts_with('/') {
        return Err(BridgeError::Forbidden("workspace path must be relative".into()));
    }
    let bytes = raw.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        return Err(BridgeError::Forbidden("workspace path must not use a drive prefix".into()));
    }
    let mut parts = Vec::new();
    for component in Path::new(raw).components() {
        match component {
            Component::Normal(os) => {
                let s =
                    os.to_str().ok_or_else(|| BridgeError::BadRequest("workspace path must be valid UTF-8".into()))?;
                if s == ".git" {
                    return Err(BridgeError::Forbidden("access to `.git` is forbidden".into()));
                }
                if is_sensitive_name(s) {
                    return Err(BridgeError::Forbidden(format!("access to sensitive path `{s}` is forbidden")));
                }
                parts.push(s.to_owned());
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(BridgeError::Forbidden("workspace path escapes project root".into()));
            }
        }
    }
    if !allow_empty && parts.is_empty() {
        return Err(BridgeError::BadRequest("`relativePath` is required".into()));
    }
    Ok(parts)
}

pub(crate) fn resolve_existing_workspace_path(canon_root: &Path, parts: &[String]) -> Result<PathBuf, BridgeError> {
    let mut cur = canon_root.to_path_buf();
    for part in parts {
        cur.push(part);
        let meta = std::fs::symlink_metadata(&cur).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                BridgeError::NotFound("workspace path not found".into())
            } else {
                BridgeError::Internal(e.into())
            }
        })?;
        if meta.file_type().is_symlink() {
            return Err(BridgeError::Forbidden("symlinks are not permitted in workspace access".into()));
        }
    }
    let canon = std::fs::canonicalize(&cur).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            BridgeError::NotFound("workspace path not found".into())
        } else {
            BridgeError::Internal(e.into())
        }
    })?;
    if !canon.starts_with(canon_root) {
        return Err(BridgeError::Forbidden("workspace path escaped project root".into()));
    }
    Ok(canon)
}

fn resolve_write_workspace_target(canon_root: &Path, parts: &[String]) -> Result<PathBuf, BridgeError> {
    let (parents, leaf) = parts.split_at(parts.len() - 1);
    let mut cur = canon_root.to_path_buf();
    for part in parents {
        cur.push(part);
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(BridgeError::Forbidden("symlinks are not permitted in workspace access".into()));
                }
                if !meta.is_dir() {
                    return Err(BridgeError::Forbidden("workspace parent is not a directory".into()));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir(&cur).map_err(|err| BridgeError::Internal(err.into()))?;
            }
            Err(e) => return Err(BridgeError::Internal(e.into())),
        }
        let canon_dir = std::fs::canonicalize(&cur).map_err(|e| BridgeError::Internal(e.into()))?;
        if !canon_dir.starts_with(canon_root) {
            return Err(BridgeError::Forbidden("workspace directory escaped project root".into()));
        }
    }
    cur.push(&leaf[0]);
    match std::fs::symlink_metadata(&cur) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(BridgeError::Forbidden("symlinks are not permitted in workspace access".into()));
            }
            if !meta.is_file() {
                return Err(BridgeError::Forbidden("workspace target is not a regular file".into()));
            }
            let canon_file = std::fs::canonicalize(&cur).map_err(|e| BridgeError::Internal(e.into()))?;
            if !canon_file.starts_with(canon_root) {
                return Err(BridgeError::Forbidden("workspace target escaped project root".into()));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(BridgeError::Internal(e.into())),
    }
    Ok(cur)
}

fn walk_workspace_files(
    start_dir: &Path,
    prefix_parts: &[String],
    max_depth: usize,
    include_hidden: bool,
    extensions: &[String],
) -> Result<(Vec<Value>, bool), BridgeError> {
    let mut out = Vec::new();
    let mut truncated = false;
    let mut queue: VecDeque<(PathBuf, Vec<String>, usize)> = VecDeque::new();
    queue.push_back((start_dir.to_path_buf(), prefix_parts.to_vec(), 0));

    while let Some((dir, rel_parts, depth)) = queue.pop_front() {
        let mut entries: Vec<_> =
            std::fs::read_dir(&dir).map_err(|e| BridgeError::Internal(e.into()))?.flatten().collect();
        entries.sort_by_key(std::fs::DirEntry::file_name);

        for item in entries {
            let Some(name) = item.file_name().to_str().map(str::to_owned) else { continue };
            if name == ".git" || name == "node_modules" || name == "target" || is_sensitive_name(&name) {
                continue;
            }
            if !include_hidden && name.starts_with('.') {
                continue;
            }
            let path = item.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
            if meta.file_type().is_symlink() {
                continue;
            }
            let mut next_parts = rel_parts.clone();
            next_parts.push(name.clone());
            let rel_str = next_parts.join("/");
            let modified_at = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .and_then(|d| u64::try_from(d.as_millis()).ok());

            if meta.is_dir() {
                if extensions.is_empty() {
                    if out.len() >= MAX_WORKSPACE_LIST_ENTRIES {
                        truncated = true;
                        return Ok((out, truncated));
                    }
                    out.push(json!({
                        "relativePath": rel_str,
                        "kind": "dir",
                        "size": 0,
                        "modifiedAt": modified_at,
                    }));
                }
                if depth + 1 < max_depth {
                    queue.push_back((path, next_parts, depth + 1));
                }
            } else if meta.is_file() {
                if !extensions.is_empty() {
                    let lower = name.to_ascii_lowercase();
                    if !extensions.iter().any(|ext| lower.ends_with(ext)) {
                        continue;
                    }
                }
                if out.len() >= MAX_WORKSPACE_LIST_ENTRIES {
                    truncated = true;
                    return Ok((out, truncated));
                }
                out.push(json!({
                    "relativePath": rel_str,
                    "kind": "file",
                    "size": meta.len(),
                    "modifiedAt": modified_at,
                }));
            }
        }
    }
    Ok((out, truncated))
}

/// Sanitized bot projection for `bots:read`: NEVER exposes API keys, login profiles, `command`,
/// local filesystem `cwd`/`projects`/`sharedFolders`, or environment variables.
fn sanitized_bot(hub: &Hub, row: &BotRow) -> Value {
    let cfg = &row.config;
    let rt = if cfg.is_group() { hub.group_runtime(cfg) } else { hub.runtime(&cfg.id) };
    let last = hub.store.last_message(&cfg.id);
    json!({
        "id": cfg.id,
        "kind": cfg.kind,
        "members": cfg.members,
        "name": cfg.name,
        "description": cfg.description,
        "avatarColor": cfg.avatar_color,
        "avatarShape": cfg.avatar_shape,
        "backend": cfg.backend,
        "model": cfg.model,
        "lead": cfg.lead,
        "pinned": cfg.pinned,
        "hidden": cfg.hidden,
        "section": cfg.section,
        "createdBy": cfg.created_by,
        "createdAt": cfg.created_at,
        "rev": row.rev,
        "status": rt.status,
        "activity": rt.activity,
        "startedAt": rt.started_at,
        "lastAt": last.map_or(cfg.created_at, |l| l.at),
    })
}

fn read_attachment_chunk_with_roots(
    uploads_root: &Path,
    shared_root: &Path,
    source: &str,
    id: &str,
    name: &str,
    offset: u64,
    length: usize,
) -> Result<Value, BridgeError> {
    let length = length.clamp(1, ATTACHMENT_CHUNK_BYTES);
    let (root, total_size, bytes) = match source {
        "uploads" => {
            let (_, meta) = uploads::resolve(uploads_root, id)
                .map_err(|_| BridgeError::NotFound(format!("upload `{id}` is unavailable")))?;
            let size = meta["size"].as_u64().unwrap_or(0);
            if size > MAX_ATTACHMENT_BYTES {
                return Err(BridgeError::PayloadTooLarge(format!(
                    "attachment exceeds the {MAX_ATTACHMENT_BYTES} byte limit"
                )));
            }
            let (bytes, actual) = uploads::read(uploads_root, id, offset, length)
                .map_err(|e| BridgeError::BadRequest(format!("{e:#}")))?;
            (uploads_root.to_path_buf(), actual, bytes)
        }
        "shared-files" => {
            let meta = SharedFile {
                id: id.to_owned(),
                name: name.to_owned(),
                size: std::fs::metadata(shared_root.join(id))
                    .map_err(|_| BridgeError::NotFound("shared file missing".into()))?
                    .len(),
                sha256: String::new(),
                plays_in_chat: false,
                video_in_chat: false,
                preview: None,
            };
            if meta.size > MAX_ATTACHMENT_BYTES {
                return Err(BridgeError::PayloadTooLarge(format!(
                    "attachment exceeds the {MAX_ATTACHMENT_BYTES} byte limit"
                )));
            }
            let mut bytes =
                files::read(shared_root, &meta, offset).map_err(|e| BridgeError::BadRequest(format!("{e:#}")))?;
            bytes.truncate(length);
            (shared_root.to_path_buf(), meta.size, bytes)
        }
        _ => return Err(BridgeError::BadRequest("`source` must be uploads or shared-files".into())),
    };
    let canon_root = std::fs::canonicalize(&root).map_err(|e| BridgeError::Internal(e.into()))?;
    let candidate = canonical_attachment_path(&root, source, id, name)?;
    if !candidate.starts_with(&canon_root) {
        return Err(BridgeError::Forbidden("attachment path escapes the bot directory".into()));
    }
    let next_offset = offset.saturating_add(bytes.len() as u64);
    Ok(json!({
        "source": source,
        "id": id,
        "name": name,
        "offset": offset,
        "length": bytes.len(),
        "totalSize": total_size,
        "nextOffset": next_offset,
        "eof": next_offset >= total_size,
        "mimeType": attachment_mime(name),
        "dataBase64": STANDARD.encode(bytes),
    }))
}

fn find_attachment_entry(
    hub: &Hub,
    bot_id: &str,
    source: &str,
    id: &str,
    entry_id: &str,
) -> Result<Option<Value>, BridgeError> {
    let messages = hub.store.file_messages(bot_id, 500).map_err(BridgeError::Internal)?;
    for entry in &messages {
        if entry.bot_id != bot_id || entry.id != entry_id {
            continue;
        }
        let key = if source == "uploads" { "attachments" } else { "files" };
        for value in entry.data[key].as_array().into_iter().flatten() {
            if value["id"].as_str() == Some(id) {
                return Ok(Some(value.clone()));
            }
        }
    }
    Ok(None)
}

fn canonical_attachment_path(root: &Path, source: &str, id: &str, name: &str) -> Result<PathBuf, BridgeError> {
    if name.contains(['/', '\\', '\0']) || name == "." || name == ".." {
        return Err(BridgeError::Forbidden("invalid attachment name".into()));
    }
    let path = if source == "uploads" {
        let dir = uuid::Uuid::parse_str(id).map_err(|_| BridgeError::BadRequest("invalid attachment id".into()))?;
        root.join(dir.to_string().to_ascii_lowercase()).join(name)
    } else {
        let file_id = uuid::Uuid::parse_str(id).map_err(|_| BridgeError::BadRequest("invalid attachment id".into()))?;
        root.join(file_id.to_string())
    };
    std::fs::canonicalize(&path).map_err(|_| BridgeError::NotFound("attachment path is unavailable".into()))
}

fn attachment_mime(name: &str) -> &'static str {
    let extension = name.rsplit_once('.').map(|(_, ext)| ext.to_ascii_lowercase()).unwrap_or_default();
    match extension.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "tsv" => "text/tab-separated-values; charset=utf-8",
        "txt" | "md" => "text/plain; charset=utf-8",
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "xls" => "application/vnd.ms-excel",
        _ => "application/octet-stream",
    }
}

/// User-facing KV keys must not touch the reserved internal settings namespace.
pub fn validate_user_kv_key(key: &str) -> Result<(), BridgeError> {
    validate_kv_key(key)?;
    if key == "_settings" || key.starts_with("_settings.") {
        return Err(BridgeError::BadRequest("`_settings` is reserved; use settings.get/settings.set".into()));
    }
    Ok(())
}

fn validate_kv_key(key: &str) -> Result<(), BridgeError> {
    if !KV_KEY_RE.is_match(key) || key == "." || key == ".." {
        return Err(BridgeError::BadRequest(format!("invalid storage key `{key}`")));
    }
    Ok(())
}

fn ensure_kv_dir(canon_plugin_dir: &Path, create: bool) -> Result<Option<PathBuf>, BridgeError> {
    let data_dir = canon_plugin_dir.join("data");
    if let Ok(meta) = std::fs::symlink_metadata(&data_dir) {
        if meta.file_type().is_symlink() {
            return Err(BridgeError::Forbidden("plugin data directory cannot be a symlink".into()));
        }
        if !meta.is_dir() {
            return Err(BridgeError::Forbidden("plugin data path is not a directory".into()));
        }
    } else if create {
        std::fs::create_dir_all(&data_dir).map_err(|e| BridgeError::Internal(e.into()))?;
    } else {
        return Ok(None);
    }

    let canon_data = std::fs::canonicalize(&data_dir).map_err(|e| BridgeError::Internal(e.into()))?;
    if !canon_data.starts_with(canon_plugin_dir) {
        return Err(BridgeError::Forbidden("plugin data directory escapes plugin root".into()));
    }

    let kv_dir = canon_data.join("kv");
    if let Ok(meta) = std::fs::symlink_metadata(&kv_dir) {
        if meta.file_type().is_symlink() {
            return Err(BridgeError::Forbidden("plugin kv directory cannot be a symlink".into()));
        }
        if !meta.is_dir() {
            return Err(BridgeError::Forbidden("plugin kv path is not a directory".into()));
        }
    } else if create {
        std::fs::create_dir_all(&kv_dir).map_err(|e| BridgeError::Internal(e.into()))?;
    } else {
        return Ok(None);
    }

    let canon_kv = std::fs::canonicalize(&kv_dir).map_err(|e| BridgeError::Internal(e.into()))?;
    if !canon_kv.starts_with(canon_plugin_dir) {
        return Err(BridgeError::Forbidden("plugin kv directory escapes plugin root".into()));
    }
    Ok(Some(canon_kv))
}

fn resolve_kv_file(canon_kv: &Path, key: &str) -> Result<PathBuf, BridgeError> {
    let file_name = format!("{key}.json");
    let candidate = canon_kv.join(&file_name);
    if candidate.parent() != Some(canon_kv) {
        return Err(BridgeError::Forbidden("storage path escaped plugin kv directory".into()));
    }
    Ok(candidate)
}

fn ensure_safe_kv_target(canon_kv: &Path, target: &Path) -> Result<PathBuf, BridgeError> {
    let meta = std::fs::symlink_metadata(target).map_err(|e| BridgeError::Internal(e.into()))?;
    if meta.file_type().is_symlink() {
        return Err(BridgeError::Forbidden("storage file cannot be a symlink".into()));
    }
    let canon = std::fs::canonicalize(target).map_err(|e| BridgeError::Internal(e.into()))?;
    if canon.parent() != Some(canon_kv) || !meta.is_file() {
        return Err(BridgeError::Forbidden("storage file escaped plugin kv directory".into()));
    }
    Ok(canon)
}

fn total_kv_bytes_excluding(canon_kv: &Path, exclude_name: Option<&std::ffi::OsStr>) -> Result<usize, BridgeError> {
    let mut total = 0usize;
    let entries = std::fs::read_dir(canon_kv).map_err(|e| BridgeError::Internal(e.into()))?;
    for item in entries.flatten() {
        let path = item.path();
        if exclude_name.is_some_and(|ex| path.file_name() == Some(ex)) {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        if path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with('.')) {
            continue;
        }
        total = total.saturating_add(usize::try_from(meta.len()).unwrap_or(usize::MAX));
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hub::Hub;
    use crate::store::{EntryKind, Lane, Store};

    #[test]
    fn validates_kv_keys() {
        assert!(validate_kv_key("layout.v1").is_ok());
        assert!(validate_kv_key("a_b-c.0").is_ok());
        assert!(validate_kv_key("").is_err());
        assert!(validate_kv_key(".").is_err());
        assert!(validate_kv_key("..").is_err());
        assert!(validate_kv_key("../secret").is_err());
        assert!(validate_kv_key("a/b").is_err());
        assert!(validate_kv_key("a\\b").is_err());
        assert!(validate_kv_key(&"x".repeat(65)).is_err());
    }

    #[test]
    fn workspace_rel_path_security_blocks_escapes_and_secrets_but_allows_codync() {
        assert_eq!(
            parse_workspace_rel_parts(".codync/blackboard.json", false).unwrap(),
            vec![".codync", "blackboard.json"]
        );
        assert_eq!(parse_workspace_rel_parts("docs/report.md", false).unwrap(), vec!["docs", "report.md"]);
        assert!(parse_workspace_rel_parts("", false).is_err());
        assert_eq!(parse_workspace_rel_parts("", true).unwrap(), Vec::<String>::new());
        assert!(matches!(parse_workspace_rel_parts("../secret", false), Err(BridgeError::Forbidden(_))));
        assert!(matches!(parse_workspace_rel_parts("a/../b", false), Err(BridgeError::Forbidden(_))));
        assert!(matches!(parse_workspace_rel_parts("/etc/passwd", false), Err(BridgeError::Forbidden(_))));
        assert!(matches!(parse_workspace_rel_parts("a\\b", false), Err(BridgeError::BadRequest(_))));
        assert!(matches!(parse_workspace_rel_parts(".git/config", false), Err(BridgeError::Forbidden(_))));
        assert!(matches!(parse_workspace_rel_parts(".git/hooks/pre-commit", false), Err(BridgeError::Forbidden(_))));
        assert!(matches!(parse_workspace_rel_parts(".env", false), Err(BridgeError::Forbidden(_))));
        assert!(matches!(parse_workspace_rel_parts("sub/.env.local", false), Err(BridgeError::Forbidden(_))));
        assert!(matches!(parse_workspace_rel_parts("certs/server.key", false), Err(BridgeError::Forbidden(_))));
        assert!(matches!(parse_workspace_rel_parts("certs/ca.pem", false), Err(BridgeError::Forbidden(_))));
    }

    #[cfg(unix)]
    #[test]
    fn workspace_resolve_blocks_symlink_file_and_dir_escapes() {
        let root = std::env::temp_dir().join(format!("codync-ws-bridge-{}", uuid::Uuid::new_v4()));
        let ws = root.join("proj");
        let outside = root.join("outside");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), "top-secret").unwrap();
        std::os::unix::fs::symlink(&outside, ws.join("symdir")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret.txt"), ws.join("symfile.txt")).unwrap();
        let canon = std::fs::canonicalize(&ws).unwrap();

        assert!(matches!(
            resolve_existing_workspace_path(&canon, &["symdir".into(), "secret.txt".into()]),
            Err(BridgeError::Forbidden(_))
        ));
        assert!(matches!(
            resolve_existing_workspace_path(&canon, &["symfile.txt".into()]),
            Err(BridgeError::Forbidden(_))
        ));
        assert!(matches!(
            resolve_write_workspace_target(&canon, &["symdir".into(), "pwn.txt".into()]),
            Err(BridgeError::Forbidden(_))
        ));
        assert!(matches!(
            resolve_write_workspace_target(&canon, &["symfile.txt".into()]),
            Err(BridgeError::Forbidden(_))
        ));
        assert!(resolve_write_workspace_target(&canon, &[".codync".into(), "blackboard.json".into()]).is_ok());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn attachment_chunk_reads_are_bounded_and_reassemble() {
        let root = std::env::temp_dir().join(format!("codync-attach-{}", uuid::Uuid::new_v4()));
        let uploads_root = root.join("uploads");
        let shared_root = root.join("files");
        let upload = uuid::Uuid::new_v4().to_string();
        let payload: Vec<u8> = (0..900 * 1024_u32).map(|i| (i % 251) as u8).collect();
        uploads::append(&uploads_root, &upload, "data.bin", 0, &payload, true).unwrap();
        std::fs::create_dir_all(&shared_root).unwrap();

        let mut rebuilt = Vec::new();
        let mut offset = 0u64;
        loop {
            let chunk = read_attachment_chunk_with_roots(
                &uploads_root,
                &shared_root,
                "uploads",
                &upload,
                "data.bin",
                offset,
                ATTACHMENT_CHUNK_BYTES,
            )
            .unwrap();
            let bytes = STANDARD.decode(chunk["dataBase64"].as_str().unwrap()).unwrap();
            assert!(bytes.len() <= ATTACHMENT_CHUNK_BYTES);
            rebuilt.extend_from_slice(&bytes);
            offset = chunk["nextOffset"].as_u64().unwrap();
            if chunk["eof"].as_bool().unwrap() {
                break;
            }
        }
        assert_eq!(rebuilt, payload);

        // A requested length above the cap is clamped to 384 KiB.
        let capped = read_attachment_chunk_with_roots(
            &uploads_root,
            &shared_root,
            "uploads",
            &upload,
            "data.bin",
            0,
            2 * ATTACHMENT_CHUNK_BYTES,
        )
        .unwrap();
        assert_eq!(capped["length"], ATTACHMENT_CHUNK_BYTES);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn attachment_listing_and_reading_are_scoped_to_one_bot() {
        let root = std::env::temp_dir().join(format!("codync-attach-scope-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let store = Store::open(Path::new(":memory:")).unwrap();
        for bot in ["bot_a", "bot_b"] {
            let cfg: crate::store::BotConfig = serde_json::from_value(json!({
                "id": bot, "name": bot, "backend": "claude", "cwd": root.to_string_lossy()
            }))
            .unwrap();
            store.save_bot(&cfg).unwrap();
        }
        let identity = crate::remote::identity::Identity::load_or_create(&root).unwrap();
        let hub = Hub::new(store, "h".into(), identity, "t".into(), 0);
        let upload_a = uuid::Uuid::new_v4().to_string();
        let upload_b = uuid::Uuid::new_v4().to_string();
        let root_a = uploads::root(&hub.store.bot("bot_a").unwrap().unwrap().config);
        let root_b = uploads::root(&hub.store.bot("bot_b").unwrap().unwrap().config);
        uploads::append(&root_a, &upload_a, "secret.txt", 0, b"alpha", true).unwrap();
        uploads::append(&root_b, &upload_b, "secret.txt", 0, b"beta", true).unwrap();
        let lane_a = Lane::main("bot_a");
        let lane_b = Lane::main("bot_b");
        let entry_a = hub
            .store
            .insert_entry(
                &lane_a,
                EntryKind::User,
                1,
                &json!({"attachments": [{"id": upload_a, "name": "secret.txt", "size": 5}]}),
            )
            .unwrap();
        let entry_b = hub
            .store
            .insert_entry(
                &lane_b,
                EntryKind::User,
                1,
                &json!({"attachments": [{"id": upload_b, "name": "secret.txt", "size": 5}]}),
            )
            .unwrap();

        let listed = BridgeRegistry::attachments_list(&hub, "bot_a").unwrap();
        let items = listed["attachments"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["id"], upload_a);
        assert_eq!(items[0]["botId"], "bot_a");
        assert!(!BridgeRegistry::attachments_list(&hub, "bot_b").unwrap().to_string().contains(&upload_a));

        // bot_a cannot read bot_b's upload even if it guesses both UUIDs.
        let err =
            BridgeRegistry::attachment_read_chunk(&hub, "bot_a", "uploads", &upload_b, &entry_b.id, 0, 16).unwrap_err();
        assert!(matches!(err, BridgeError::Forbidden(_)), "{err:?}");
        let chunk =
            BridgeRegistry::attachment_read_chunk(&hub, "bot_a", "uploads", &upload_a, &entry_a.id, 0, 16).unwrap();
        assert_eq!(STANDARD.decode(chunk["dataBase64"].as_str().unwrap()).unwrap(), b"alpha");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn attachment_over_32_mib_is_rejected_and_symlink_escapes_are_blocked() {
        let root = std::env::temp_dir().join(format!("codync-attach-{}", uuid::Uuid::new_v4()));
        let uploads_root = root.join("uploads");
        let shared_root = root.join("files");
        let upload = uuid::Uuid::new_v4().to_string();
        let file = uploads_root.join(upload.to_ascii_lowercase()).join("big.bin");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::File::create(&file).unwrap().set_len(MAX_ATTACHMENT_BYTES + 1).unwrap();

        let err = read_attachment_chunk_with_roots(
            &uploads_root,
            &shared_root,
            "uploads",
            &upload,
            "big.bin",
            0,
            ATTACHMENT_CHUNK_BYTES,
        )
        .unwrap_err();
        assert!(matches!(err, BridgeError::PayloadTooLarge(_)), "{err:?}");

        #[cfg(unix)]
        {
            let outside = root.join("outside.txt");
            std::fs::write(&outside, "secret").unwrap();
            let link_upload = uuid::Uuid::new_v4().to_string();
            let link_dir = uploads_root.join(&link_upload);
            std::fs::create_dir_all(&link_dir).unwrap();
            std::os::unix::fs::symlink(&outside, link_dir.join("link.txt")).unwrap();
            let err = read_attachment_chunk_with_roots(
                &uploads_root,
                &shared_root,
                "uploads",
                &link_upload,
                "link.txt",
                0,
                ATTACHMENT_CHUNK_BYTES,
            )
            .unwrap_err();
            assert!(matches!(err, BridgeError::Forbidden(_) | BridgeError::NotFound(_)), "{err:?}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
