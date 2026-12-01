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
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

pub const BRIDGE_TOKEN_TTL_MS: i64 = 15 * 60 * 1000;
pub const MAX_KV_VALUE_BYTES: usize = 64 * 1024;
pub const MAX_KV_TOTAL_BYTES: usize = 2 * 1024 * 1024;

pub const SCOPE_BOTS_READ: &str = "bots:read";
pub const SCOPE_ROUTINES_READ: &str = "routines:read";
pub const SCOPE_STORAGE_READ: &str = "plugin:storage:read";
pub const SCOPE_STORAGE_WRITE: &str = "plugin:storage:write";

pub const ALL_BRIDGE_SCOPES: &[&str] = &[SCOPE_BOTS_READ, SCOPE_ROUTINES_READ, SCOPE_STORAGE_READ, SCOPE_STORAGE_WRITE];

static KV_KEY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z0-9._-]{1,64}$").expect("valid kv key regex"));

#[derive(Debug)]
pub enum BridgeError {
    Unauthorized(String),
    Forbidden(String),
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
}
