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

pub const ALL_BRIDGE_SCOPES: &[&str] = &[
    SCOPE_BOTS_READ,
    SCOPE_ROUTINES_READ,
    SCOPE_STORAGE_READ,
    SCOPE_STORAGE_WRITE,
    SCOPE_WORKSPACE_READ,
    SCOPE_WORKSPACE_WRITE,
    SCOPE_PLUGIN_RPC,
    SCOPE_CHAT_SEND,
];

static KV_KEY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z0-9._-]{1,64}$").expect("valid kv key regex"));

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
    pub issued_at: i64,
    pub expires_at: i64,
}

#[derive(Clone, Debug)]
struct BridgeTokenRecord {
    plugin_id: String,
    granted_scopes: Vec<String>,
    ui_bundle_hash: Option<String>,
    caller_kind: String,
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
    pub issued_at: i64,
    pub expires_at: i64,
    pub canon_plugin_dir: PathBuf,
}

#[derive(Default)]
pub(crate) struct BridgeRegistry {
    tokens: Mutex<HashMap<[u8; 32], BridgeTokenRecord>>,
    kv_lock: Mutex<()>,
    workspace_lock: Mutex<()>,
}

impl BridgeRegistry {
    pub fn issue(
        &self,
        entry: &PluginEntry,
        caller_kind: &str,
        caller_allowed_scopes: &[&str],
    ) -> Result<IssuedBridgeToken, BridgeError> {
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
            issued_at,
            expires_at,
        })
    }

    pub fn revoke_plugin(&self, plugin_id: &str) {
        let mut tokens = self.tokens.locked();
        tokens.retain(|_, rec| rec.plugin_id != plugin_id);
    }

    pub fn revoke_all(&self) {
        self.tokens.locked().clear();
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
            issued_at: record.issued_at,
            expires_at: record.expires_at,
            canon_plugin_dir,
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
    let raw_project = if row.config.is_room() {
        crate::chat::group::thread::group_of(&hub.store, &row.config).and_then(|g| g.projects.into_iter().next())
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

fn is_sensitive_name(name: &str) -> bool {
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

pub fn validate_kv_key(key: &str) -> Result<(), BridgeError> {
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
}
