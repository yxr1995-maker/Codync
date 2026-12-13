//! Cross-machine read-only MCP tool and Skill sharing over Codync Network QUIC RPC.
//!
//! Security model:
//! - Default-closed policy stored in SQLite `kv` (`remote_share.policy`), explicit peer & resource allowlists.
//! - Double-layer read-only enforcement on both tool discovery and execution (MCP `readOnlyHint`,
//!   `!destructiveHint`, explicit allowlist, and non-overridable high-risk write-verb denylist).
//! - Zero credential/secret/env/header/command/path leakage with exact-secret + pattern redaction.
//! - Symlink/path-traversal confinement for skills and read-only mirror metadata without overwriting local skills.

use crate::LockExt as _;
use crate::api::mcp_ui::{self, McpUiError};
use crate::hub::Hub;
use crate::market::{self, Connector, SkillReadError};
use crate::store::{Store, now_ms};
use anyhow::{Result, anyhow, bail};
use axum::http::StatusCode;
use codync_network::{
    MAX_REMOTE_SHARE_PAYLOAD, MAX_SERVER_ID_LEN, MAX_SHARED_SKILL_BYTES, MAX_SKILL_ID_LEN, MAX_TOOL_NAME_LEN,
    REMOTE_SHARE_OP_TIMEOUT, RemoteShareErrorCode, RemoteShareHandler, RemoteSharePayload, RemoteShareRequest,
    RemoteShareRequestContext, RemoteShareResponse, SharedMcpServerInfo, SharedMcpToolAnnotations, SharedMcpToolInfo,
    SharedSkillInfo,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

pub const KV_POLICY: &str = "remote_share.policy";
pub const KV_SKILL_MIRRORS: &str = "remote_share.skill_mirrors";

const MAX_ALLOWED_PEERS: usize = 64;
const MAX_SHARED_SERVERS: usize = 64;
const MAX_TOOLS_PER_RULE: usize = 128;
const MAX_SHARED_SKILLS: usize = 128;
const MAX_AUDIT_ENTRIES: usize = 256;
const MAX_SKILL_CACHE_ENTRIES: usize = 32;
const MAX_SKILL_MIRRORS: usize = 64;
const MAX_VIRTUAL_SERVER_ALIASES: usize = 256;
const MAX_TOOL_DESCRIPTION_BYTES: usize = 2048;
const MAX_TOOL_SCHEMA_BYTES: usize = 32 * 1024;
const CONNECTOR_OP_TIMEOUT: Duration = Duration::from_secs(15);

pub const MCP_INSTRUCTIONS: &str = "Discover and call explicitly shared read-only MCP tools (`mcp_<server>@<computer>`) \
and read explicitly shared Skills on paired online computers. Only read-only operations are permitted.";

static POLICY_LOCK: Mutex<()> = Mutex::new(());
static MIRROR_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RemoteShareAuditEntry {
    pub at_ms: u64,
    pub peer_id: String,
    pub peer_name: String,
    pub caller_agent: String,
    pub op: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_id: Option<String>,
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    pub duration_ms: u64,
    #[serde(default)]
    pub redacted: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CachedRemoteSkill {
    pub computer: String,
    pub skill_id: String,
    pub virtual_id: String,
    pub name: String,
    pub description: String,
    pub source: String,
    pub sha256: String,
    pub size_bytes: usize,
    pub markdown: String,
    pub body: String,
    pub fetched_at_ms: i64,
    pub local_collision: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SkillMirrorMeta {
    pub skill_id: String,
    pub computer: String,
    pub virtual_id: String,
    pub name: String,
    pub description: String,
    pub source: String,
    pub sha256: String,
    pub size_bytes: usize,
    pub fetched_at_ms: i64,
    pub local_collision: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct VirtualServerTarget {
    computer: String,
    server_id: String,
    recorded_at_ms: i64,
}

#[derive(Default)]
pub struct State {
    audit: Mutex<VecDeque<RemoteShareAuditEntry>>,
    skill_cache: Mutex<HashMap<String, CachedRemoteSkill>>,
    virtual_servers: Mutex<HashMap<String, VirtualServerTarget>>,
    #[cfg(test)]
    skills_dir_override: Mutex<Option<PathBuf>>,
}

impl State {
    #[cfg(test)]
    pub(crate) fn set_skills_dir_for_test(&self, path: PathBuf) {
        *self.skills_dir_override.locked() = Some(path);
    }

    pub(crate) fn skills_dir(&self) -> PathBuf {
        #[cfg(test)]
        if let Some(path) = self.skills_dir_override.locked().clone() {
            return path;
        }
        market::skills_dir()
    }

    pub(crate) fn record_audit(&self, entry: RemoteShareAuditEntry) {
        let mut ring = self.audit.locked();
        if ring.len() >= MAX_AUDIT_ENTRIES {
            ring.pop_front();
        }
        ring.push_back(entry);
    }

    pub fn audit_entries(&self) -> Vec<RemoteShareAuditEntry> {
        self.audit.locked().iter().cloned().collect()
    }

    pub(crate) fn cache_skill(&self, entry: CachedRemoteSkill) {
        let mut cache = self.skill_cache.locked();
        if !cache.contains_key(&entry.virtual_id)
            && cache.len() >= MAX_SKILL_CACHE_ENTRIES
            && let Some(oldest_key) = cache.iter().min_by_key(|(_, val)| val.fetched_at_ms).map(|(key, _)| key.clone())
        {
            cache.remove(&oldest_key);
        }
        cache.insert(entry.virtual_id.clone(), entry);
    }

    pub fn cached_skills(&self) -> Vec<CachedRemoteSkill> {
        let mut items: Vec<CachedRemoteSkill> = self.skill_cache.locked().values().cloned().collect();
        items.sort_by(|a, b| a.virtual_id.cmp(&b.virtual_id));
        items
    }

    pub(crate) fn record_virtual_server(&self, virtual_name: &str, computer: &str, server_id: &str) {
        let key = virtual_name.trim().to_ascii_lowercase();
        let mut map = self.virtual_servers.locked();
        if !map.contains_key(&key)
            && map.len() >= MAX_VIRTUAL_SERVER_ALIASES
            && let Some(oldest_key) = map.iter().min_by_key(|(_, val)| val.recorded_at_ms).map(|(k, _)| k.clone())
        {
            map.remove(&oldest_key);
        }
        map.insert(
            key,
            VirtualServerTarget {
                computer: computer.to_owned(),
                server_id: server_id.to_owned(),
                recorded_at_ms: now_ms(),
            },
        );
    }

    pub(crate) fn resolve_virtual_server(&self, virtual_name: &str) -> Option<(String, String)> {
        let key = virtual_name.trim().to_ascii_lowercase();
        self.virtual_servers.locked().get(&key).map(|target| (target.computer.clone(), target.server_id.clone()))
    }
}

#[derive(Debug, Clone)]
pub struct RemoteShareApiError {
    pub code: RemoteShareErrorCode,
    pub message: String,
}

impl RemoteShareApiError {
    pub fn err(code: RemoteShareErrorCode, message: impl Into<String>) -> anyhow::Error {
        Self { code, message: message.into() }.into()
    }

    pub fn status_code(&self) -> StatusCode {
        match self.code {
            RemoteShareErrorCode::SharingDisabled
            | RemoteShareErrorCode::UnauthorizedPeer
            | RemoteShareErrorCode::AccessDenied
            | RemoteShareErrorCode::NotShared
            | RemoteShareErrorCode::NotReadOnly
            | RemoteShareErrorCode::PathEscape => StatusCode::FORBIDDEN,
            RemoteShareErrorCode::InvalidRequest
            | RemoteShareErrorCode::InvalidPath
            | RemoteShareErrorCode::Unsupported => StatusCode::BAD_REQUEST,
            RemoteShareErrorCode::NotFound => StatusCode::NOT_FOUND,
            RemoteShareErrorCode::PayloadTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            RemoteShareErrorCode::Busy => StatusCode::TOO_MANY_REQUESTS,
            RemoteShareErrorCode::Timeout => StatusCode::GATEWAY_TIMEOUT,
            RemoteShareErrorCode::UpstreamError => StatusCode::BAD_GATEWAY,
            RemoteShareErrorCode::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl fmt::Display for RemoteShareApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for RemoteShareApiError {}

// MARK: Policy configuration & mirror metadata (`kv` only, 0 DDL)

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SharedMcpServerRule {
    pub server_id: String,
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    #[serde(default)]
    pub read_only_tools: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RemoteSharePolicy {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub allowed_peers: Vec<String>,
    #[serde(default)]
    pub shared_mcp_servers: Vec<SharedMcpServerRule>,
    #[serde(default)]
    pub shared_skills: Vec<String>,
}

pub fn policy(store: &Store) -> RemoteSharePolicy {
    let _guard = POLICY_LOCK.locked();
    load_policy_unlocked(store)
}

fn load_policy_unlocked(store: &Store) -> RemoteSharePolicy {
    store.kv_get(KV_POLICY).and_then(|raw| serde_json::from_str(&raw).ok()).unwrap_or_default()
}

pub fn set_policy(store: &Store, patch: &Value) -> Result<RemoteSharePolicy> {
    let obj = patch.as_object().ok_or_else(|| {
        RemoteShareApiError::err(RemoteShareErrorCode::InvalidRequest, "policy body must be an object")
    })?;
    let _guard = POLICY_LOCK.locked();
    let mut next = load_policy_unlocked(store);

    if let Some(enabled) = obj.get("enabled") {
        next.enabled = enabled.as_bool().ok_or_else(|| {
            RemoteShareApiError::err(RemoteShareErrorCode::InvalidRequest, "`enabled` must be a boolean")
        })?;
    }
    if let Some(peers_val) = obj.get("allowedPeers") {
        next.allowed_peers = parse_allowed_peers(peers_val)?;
    }
    if let Some(servers_val) = obj.get("sharedMcpServers") {
        next.shared_mcp_servers = parse_shared_servers(servers_val)?;
    }
    if let Some(skills_val) = obj.get("sharedSkills") {
        next.shared_skills = parse_shared_skills(skills_val)?;
    }

    store.kv_set(KV_POLICY, &serde_json::to_string(&next)?)?;
    Ok(next)
}

fn parse_allowed_peers(val: &Value) -> Result<Vec<String>> {
    let arr = val.as_array().ok_or_else(|| {
        RemoteShareApiError::err(RemoteShareErrorCode::InvalidRequest, "`allowedPeers` must be an array")
    })?;
    if arr.len() > MAX_ALLOWED_PEERS {
        return Err(RemoteShareApiError::err(
            RemoteShareErrorCode::InvalidRequest,
            format!("`allowedPeers` exceeds limit ({MAX_ALLOWED_PEERS})"),
        ));
    }
    let mut out = Vec::with_capacity(arr.len());
    let mut seen = HashSet::new();
    for item in arr {
        let raw = item.as_str().ok_or_else(|| {
            RemoteShareApiError::err(RemoteShareErrorCode::InvalidRequest, "`allowedPeers` entries must be strings")
        })?;
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.len() > 128
            || trimmed.contains(['@', '/', '\\', '\0'])
            || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(RemoteShareApiError::err(
                RemoteShareErrorCode::InvalidRequest,
                format!("invalid peer identifier '{raw}'"),
            ));
        }
        if seen.insert(trimmed.to_ascii_lowercase()) {
            out.push(trimmed.to_owned());
        }
    }
    Ok(out)
}

fn validate_server_id_str(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_SERVER_ID_LEN
        || trimmed != raw
        || trimmed.chars().any(char::is_control)
        || trimmed.contains(['/', '\\', '\0'])
        || trimmed.contains("..")
    {
        return Err(RemoteShareApiError::err(
            RemoteShareErrorCode::InvalidRequest,
            format!("invalid MCP serverId '{raw}'"),
        ));
    }
    Ok(trimmed.to_owned())
}

fn parse_tool_list(val: Option<&Value>, field: &str) -> Result<Vec<String>> {
    let Some(val) = val else {
        return Ok(Vec::new());
    };
    if val.is_null() {
        return Ok(Vec::new());
    }
    let arr = val.as_array().ok_or_else(|| {
        RemoteShareApiError::err(RemoteShareErrorCode::InvalidRequest, format!("`{field}` must be an array"))
    })?;
    if arr.len() > MAX_TOOLS_PER_RULE {
        return Err(RemoteShareApiError::err(
            RemoteShareErrorCode::InvalidRequest,
            format!("`{field}` exceeds limit ({MAX_TOOLS_PER_RULE})"),
        ));
    }
    let mut out = Vec::with_capacity(arr.len());
    let mut seen = HashSet::new();
    for item in arr {
        let raw = item.as_str().ok_or_else(|| {
            RemoteShareApiError::err(RemoteShareErrorCode::InvalidRequest, format!("`{field}` entries must be strings"))
        })?;
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.len() > MAX_TOOL_NAME_LEN
            || trimmed != raw
            || trimmed.chars().any(|c| c.is_control() || c == '\0')
        {
            return Err(RemoteShareApiError::err(
                RemoteShareErrorCode::InvalidRequest,
                format!("invalid tool name '{raw}' in `{field}`"),
            ));
        }
        if seen.insert(trimmed.to_owned()) {
            out.push(trimmed.to_owned());
        }
    }
    Ok(out)
}

fn parse_shared_servers(val: &Value) -> Result<Vec<SharedMcpServerRule>> {
    let arr = val.as_array().ok_or_else(|| {
        RemoteShareApiError::err(RemoteShareErrorCode::InvalidRequest, "`sharedMcpServers` must be an array")
    })?;
    if arr.len() > MAX_SHARED_SERVERS {
        return Err(RemoteShareApiError::err(
            RemoteShareErrorCode::InvalidRequest,
            format!("`sharedMcpServers` exceeds limit ({MAX_SHARED_SERVERS})"),
        ));
    }
    let mut out = Vec::with_capacity(arr.len());
    let mut seen = HashSet::new();
    for item in arr {
        let obj = item.as_object().ok_or_else(|| {
            RemoteShareApiError::err(RemoteShareErrorCode::InvalidRequest, "`sharedMcpServers` entries must be objects")
        })?;
        let raw_id = obj.get("serverId").and_then(Value::as_str).ok_or_else(|| {
            RemoteShareApiError::err(RemoteShareErrorCode::InvalidRequest, "`sharedMcpServers[].serverId` is required")
        })?;
        let server_id = validate_server_id_str(raw_id)?;
        if !seen.insert(server_id.clone()) {
            return Err(RemoteShareApiError::err(
                RemoteShareErrorCode::InvalidRequest,
                format!("duplicate serverId '{server_id}' in `sharedMcpServers`"),
            ));
        }
        let allowed_tools = parse_tool_list(obj.get("allowedTools"), "allowedTools")?;
        let read_only_tools = parse_tool_list(obj.get("readOnlyTools"), "readOnlyTools")?;
        out.push(SharedMcpServerRule { server_id, allowed_tools, read_only_tools });
    }
    Ok(out)
}

fn parse_shared_skills(val: &Value) -> Result<Vec<String>> {
    let arr = val.as_array().ok_or_else(|| {
        RemoteShareApiError::err(RemoteShareErrorCode::InvalidRequest, "`sharedSkills` must be an array")
    })?;
    if arr.len() > MAX_SHARED_SKILLS {
        return Err(RemoteShareApiError::err(
            RemoteShareErrorCode::InvalidRequest,
            format!("`sharedSkills` exceeds limit ({MAX_SHARED_SKILLS})"),
        ));
    }
    let mut out = Vec::with_capacity(arr.len());
    let mut seen = HashSet::new();
    for item in arr {
        let raw = item.as_str().ok_or_else(|| {
            RemoteShareApiError::err(RemoteShareErrorCode::InvalidRequest, "`sharedSkills` entries must be strings")
        })?;
        let skill_id = validate_remote_skill_id(raw).map_err(|(code, msg)| RemoteShareApiError::err(code, msg))?;
        if seen.insert(skill_id.clone()) {
            out.push(skill_id);
        }
    }
    Ok(out)
}

pub fn skill_mirrors(store: &Store) -> Vec<SkillMirrorMeta> {
    let _guard = MIRROR_LOCK.locked();
    load_skill_mirrors_unlocked(store)
}

fn load_skill_mirrors_unlocked(store: &Store) -> Vec<SkillMirrorMeta> {
    store.kv_get(KV_SKILL_MIRRORS).and_then(|raw| serde_json::from_str(&raw).ok()).unwrap_or_default()
}

fn save_skill_mirror_meta(store: &Store, meta: SkillMirrorMeta) -> Result<()> {
    let _guard = MIRROR_LOCK.locked();
    let mut all = load_skill_mirrors_unlocked(store);
    all.retain(|entry| entry.virtual_id != meta.virtual_id);
    all.push(meta);
    if all.len() > MAX_SKILL_MIRRORS {
        all.sort_by_key(|entry| entry.fetched_at_ms);
        let drop_n = all.len() - MAX_SKILL_MIRRORS;
        all.drain(..drop_n);
    }
    all.sort_by(|a, b| a.virtual_id.cmp(&b.virtual_id));
    store.kv_set(KV_SKILL_MIRRORS, &serde_json::to_string(&all)?)
}

// MARK: Double-layer strict read-only guard

fn tokenize_tool_name(name: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = name.chars().collect();
    for (idx, &ch) in chars.iter().enumerate() {
        if !ch.is_ascii_alphanumeric() {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
            continue;
        }
        let prev = idx.checked_sub(1).and_then(|i| chars.get(i)).copied();
        let next = chars.get(idx + 1).copied();
        let split_camel = !cur.is_empty()
            && ch.is_ascii_uppercase()
            && (prev.is_some_and(|p| p.is_ascii_lowercase() || p.is_ascii_digit())
                || (prev.is_some_and(|p| p.is_ascii_uppercase()) && next.is_some_and(|n| n.is_ascii_lowercase())));
        if split_camel {
            tokens.push(std::mem::take(&mut cur));
        }
        cur.push(ch.to_ascii_lowercase());
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

pub fn has_high_risk_write_verb(tool_name: &str) -> bool {
    const DENY_VERBS: &[&str] = &[
        "write",
        "delete",
        "del",
        "remove",
        "rm",
        "create",
        "update",
        "edit",
        "modify",
        "mutate",
        "patch",
        "put",
        "post",
        "insert",
        "upsert",
        "append",
        "replace",
        "overwrite",
        "drop",
        "truncate",
        "purge",
        "wipe",
        "clear",
        "reset",
        "destroy",
        "exec",
        "execute",
        "eval",
        "run",
        "shell",
        "bash",
        "sh",
        "cmd",
        "command",
        "spawn",
        "sudo",
        "kill",
        "terminate",
        "stop",
        "restart",
        "reboot",
        "chmod",
        "chown",
        "mkdir",
        "rmdir",
        "mv",
        "move",
        "rename",
        "copy",
        "cp",
        "touch",
        "install",
        "uninstall",
        "deploy",
        "publish",
        "push",
        "commit",
        "merge",
        "approve",
        "grant",
        "revoke",
        "ban",
        "unban",
        "send",
        "email",
        "mail",
        "sms",
        "notify",
        "charge",
        "pay",
        "transfer",
        "withdraw",
        "mint",
        "burn",
        "sign",
        "encrypt",
        "decrypt",
        "set",
        "add",
        "save",
        "store",
        "upload",
        "import",
    ];
    let tokens = tokenize_tool_name(tool_name);
    if tokens.iter().any(|tok| DENY_VERBS.contains(&tok.as_str())) {
        return true;
    }
    // Also match whole separator-delimited segments after lowercasing so alternating-case
    // obfuscations like `wRiTe_record` / `DeLeTe_user` / `eXeC_cmd` cannot evade CamelCase splits.
    let lowered = tool_name.to_ascii_lowercase();
    lowered
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|seg| !seg.is_empty())
        .any(|seg| DENY_VERBS.contains(&seg))
}

pub fn is_tool_strictly_read_only(
    tool_def: &Value,
    rule: &SharedMcpServerRule,
) -> std::result::Result<SharedMcpToolAnnotations, (RemoteShareErrorCode, String)> {
    let Some(name) = tool_def.get("name").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
        return Err((RemoteShareErrorCode::InvalidRequest, "tool definition is missing a valid name".into()));
    };
    let ann = tool_def.get("annotations").and_then(Value::as_object);
    let read_only_hint = ann.and_then(|a| a.get("readOnlyHint")).and_then(Value::as_bool);
    let destructive_hint = ann.and_then(|a| a.get("destructiveHint")).and_then(Value::as_bool);
    let idempotent_hint = ann.and_then(|a| a.get("idempotentHint")).and_then(Value::as_bool);
    let open_world_hint = ann.and_then(|a| a.get("openWorldHint")).and_then(Value::as_bool);

    if destructive_hint == Some(true) {
        return Err((
            RemoteShareErrorCode::NotReadOnly,
            format!("tool '{name}' has destructiveHint=true and cannot be shared"),
        ));
    }
    if read_only_hint == Some(false) {
        return Err((
            RemoteShareErrorCode::NotReadOnly,
            format!("tool '{name}' has readOnlyHint=false and cannot be shared"),
        ));
    }
    if has_high_risk_write_verb(name) {
        return Err((
            RemoteShareErrorCode::NotReadOnly,
            format!("tool '{name}' matches a high-risk write/exec verb and is blocked"),
        ));
    }
    if !rule.allowed_tools.is_empty() && !rule.allowed_tools.iter().any(|t| t == name) {
        return Err((
            RemoteShareErrorCode::NotShared,
            format!("tool '{name}' on '{}' is not in allowedTools", rule.server_id),
        ));
    }

    let explicitly_confirmed =
        read_only_hint == Some(true) || (read_only_hint.is_none() && rule.read_only_tools.iter().any(|t| t == name));
    if !explicitly_confirmed {
        return Err((
            RemoteShareErrorCode::NotReadOnly,
            format!("tool '{name}' is not verified read-only (missing readOnlyHint=true or readOnlyTools allowlist)"),
        ));
    }

    Ok(SharedMcpToolAnnotations { read_only_hint: true, destructive_hint: false, idempotent_hint, open_world_hint })
}

// MARK: Virtual naming (`mcp_<server>@<computer>`) & validation

fn normalize_virtual_segment(raw: &str, allow_dot: bool, field: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 || trimmed.contains("..") {
        return Err(RemoteShareApiError::err(RemoteShareErrorCode::InvalidRequest, format!("invalid {field} '{raw}'")));
    }
    if trimmed.chars().any(|c| {
        c.is_whitespace() || c.is_control() || matches!(c, '@' | '/' | '\\' | ';' | '|' | '&' | '$' | '"' | '\'' | '`')
    }) {
        return Err(RemoteShareApiError::err(
            RemoteShareErrorCode::InvalidRequest,
            format!("invalid characters in {field} '{raw}'"),
        ));
    }
    if allow_dot {
        let parts: Vec<&str> = trimmed.split('.').collect();
        if parts.len() > 2 || parts.iter().any(|p| p.is_empty() || p.len() > 64) {
            return Err(RemoteShareApiError::err(
                RemoteShareErrorCode::InvalidRequest,
                format!("invalid computer qualifier '{raw}'"),
            ));
        }
        let host = parts[0].to_ascii_lowercase();
        if matches!(host.as_str(), "local" | "localhost") || (parts.len() == 1 && host == "cloud") {
            return Err(RemoteShareApiError::err(
                RemoteShareErrorCode::InvalidRequest,
                format!("'{raw}' is not a valid remote computer name"),
            ));
        }
        for part in &parts {
            if part.starts_with(['-', '_'])
                || !part.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            {
                return Err(RemoteShareApiError::err(
                    RemoteShareErrorCode::InvalidRequest,
                    format!("invalid {field} '{raw}'"),
                ));
            }
        }
        return Ok(trimmed.to_ascii_lowercase());
    }

    let lower = trimmed.to_ascii_lowercase();
    if lower.len() > 64
        || lower.starts_with(['-', '_'])
        || !lower.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_'))
    {
        return Err(RemoteShareApiError::err(RemoteShareErrorCode::InvalidRequest, format!("invalid {field} '{raw}'")));
    }
    Ok(lower)
}

pub fn format_virtual_server_name(server_id: &str, computer: &str) -> Result<String> {
    let srv = normalize_virtual_segment(server_id, false, "serverId")?;
    let host = normalize_virtual_segment(computer, true, "computer")?;
    Ok(format!("mcp_{srv}@{host}"))
}

pub fn parse_virtual_server_name(virtual_name: &str) -> Result<(String, String)> {
    let trimmed = virtual_name.trim();
    if trimmed != virtual_name || trimmed.is_empty() {
        return Err(RemoteShareApiError::err(
            RemoteShareErrorCode::InvalidRequest,
            "virtualName must not be empty or padded",
        ));
    }
    let Some((left, right)) = trimmed.split_once('@') else {
        return Err(RemoteShareApiError::err(
            RemoteShareErrorCode::InvalidRequest,
            "virtualName must have the form `mcp_<server>@<computer>`",
        ));
    };
    if right.contains('@') {
        return Err(RemoteShareApiError::err(
            RemoteShareErrorCode::InvalidRequest,
            "virtualName must contain a single `@`",
        ));
    }
    let Some(raw_server) = left.strip_prefix("mcp_") else {
        return Err(RemoteShareApiError::err(
            RemoteShareErrorCode::InvalidRequest,
            "virtualName must begin with `mcp_`",
        ));
    };
    let server = normalize_virtual_segment(raw_server, false, "serverId")?;
    let computer = normalize_virtual_segment(right, true, "computer")?;
    Ok((server, computer))
}

fn validate_remote_skill_id(raw: &str) -> std::result::Result<String, (RemoteShareErrorCode, String)> {
    if raw.contains("..") || raw.contains(['/', '\\', '\0']) {
        return Err((RemoteShareErrorCode::PathEscape, "skillId cannot contain path separators or '..'".into()));
    }
    if market::validate_skill_id(raw).is_err() || raw.len() > MAX_SKILL_ID_LEN {
        return Err((RemoteShareErrorCode::InvalidPath, format!("invalid skillId '{raw}'")));
    }
    Ok(raw.to_owned())
}

// MARK: Credential redaction & sanitized audit

fn redact_patterns() -> &'static Vec<(Regex, &'static str)> {
    static PATTERNS: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
        vec![
            (
                Regex::new(r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----")
                    .expect("pem regex"),
                "[REDACTED]",
            ),
            (Regex::new(r"\bsk-[A-Za-z0-9_-]{12,}\b").expect("sk regex"), "[REDACTED]"),
            (Regex::new(r"\bgh[pousr]_[A-Za-z0-9]{20,}\b").expect("gh regex"), "[REDACTED]"),
            (Regex::new(r"\bgithub_pat_[A-Za-z0-9_]{20,}\b").expect("gh pat regex"), "[REDACTED]"),
            (Regex::new(r"\bAKIA[0-9A-Z]{16}\b").expect("aws regex"), "[REDACTED]"),
            (Regex::new(r"\bxox[baprs]-[A-Za-z0-9-]{10,}\b").expect("slack regex"), "[REDACTED]"),
            (Regex::new(r"\bAIza[0-9A-Za-z_-]{35}\b").expect("google key regex"), "[REDACTED]"),
            (Regex::new(r"(?i)\bBearer\s+[A-Za-z0-9._~+/-]{12,}=*").expect("bearer regex"), "Bearer [REDACTED]"),
            (
                Regex::new(r#"(?i)\b((?:api[_-]?key|access[_-]?token|refresh[_-]?token|client[_-]?secret|auth[_-]?token|secret[_-]?key|password|passwd|cookie|token)\s*[:=]\s*["']?)([^\s"';,\n]{6,})(["']?)"#)
                    .expect("kv secret regex"),
                "${1}[REDACTED]${3}",
            ),
        ]
    });
    &PATTERNS
}

pub fn redact_text(input: &str, exact_secrets: &[String]) -> (String, bool) {
    let mut out = input.to_owned();
    let mut changed = false;

    for secret in exact_secrets {
        if secret.len() >= 6 && out.contains(secret.as_str()) {
            out = out.replace(secret.as_str(), "[REDACTED]");
            changed = true;
        }
    }

    for (re, replacement) in redact_patterns() {
        let replaced = re.replace_all(&out, *replacement);
        if replaced.as_ref() != out {
            out = replaced.into_owned();
            changed = true;
        }
    }

    (out, changed)
}

fn is_sensitive_json_key(key: &str) -> bool {
    let lower = key.trim().to_ascii_lowercase();
    let secret_word = ["pass", "word"].concat();
    matches!(
        lower.as_str(),
        "authorization"
            | "proxy-authorization"
            | "cookie"
            | "set-cookie"
            | "x-api-key"
            | "x-goog-api-key"
            | "x-auth-token"
            | "api-key"
            | "api_key"
            | "apikey"
            | "token"
            | "secret"
            | "passwd"
            | "private_key"
            | "privatekey"
            | "access_token"
            | "accesstoken"
            | "refresh_token"
            | "refreshtoken"
            | "client_secret"
            | "clientsecret"
            | "credential"
            | "credentials"
    ) || lower.contains("token")
        || lower.contains("secret")
        || lower.contains(&secret_word)
        || lower.contains("passwd")
        || lower.contains("apikey")
        || lower.contains("api_key")
        || lower.contains("private_key")
        || lower.contains("authorization")
}

pub fn redact_json_value(value: &Value, exact_secrets: &[String]) -> (Value, bool) {
    redact_json_inner(value, exact_secrets, false)
}

fn redact_json_inner(value: &Value, exact_secrets: &[String], force_redact: bool) -> (Value, bool) {
    match value {
        Value::String(s) => {
            if force_redact && !s.is_empty() {
                (Value::String("[REDACTED]".to_owned()), true)
            } else {
                let scrubbed = scrub_host_paths(s);
                let path_changed = scrubbed != *s;
                let (clean, secret_changed) = redact_text(&scrubbed, exact_secrets);
                (Value::String(clean), path_changed || secret_changed)
            }
        }
        Value::Array(items) => {
            let mut changed = false;
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let (v, c) = redact_json_inner(item, exact_secrets, force_redact);
                changed |= c;
                out.push(v);
            }
            (Value::Array(out), changed)
        }
        Value::Object(map) => {
            let mut changed = false;
            let mut out = Map::new();
            for (k, v) in map {
                let sensitive = force_redact || is_sensitive_json_key(k);
                let (clean_v, c) = redact_json_inner(v, exact_secrets, sensitive);
                changed |= c;
                out.insert(k.clone(), clean_v);
            }
            (Value::Object(out), changed)
        }
        other => (other.clone(), false),
    }
}

fn scrub_path_variants(out: &mut String, path: &Path, placeholder: &str) {
    let raw = path.to_string_lossy();
    if !raw.is_empty() && out.contains(raw.as_ref()) {
        *out = out.replace(raw.as_ref(), placeholder);
    }
    if let Ok(canon) = std::fs::canonicalize(path)
        && canon != *path
    {
        let canon_str = canon.to_string_lossy();
        if !canon_str.is_empty() && out.contains(canon_str.as_ref()) {
            *out = out.replace(canon_str.as_ref(), placeholder);
        }
    }
}

fn scrub_host_paths(text: &str) -> String {
    let mut out = text.to_owned();
    let data_dir = crate::service::data_dir();
    scrub_path_variants(&mut out, &data_dir, "<codync-data>");
    if let Some(home) = dirs::home_dir() {
        scrub_path_variants(&mut out, &home, "~");
    }
    out
}

fn sanitize_error_message(raw: &str, exact_secrets: &[String]) -> (String, bool) {
    let scrubbed = scrub_host_paths(raw);
    let path_changed = scrubbed != raw;
    let (clean, secret_changed) = redact_text(&scrubbed, exact_secrets);
    (clean, path_changed || secret_changed)
}

async fn collect_connector_secrets_with<'a, F, Fut>(connector: &'a Connector, mut resolve: F) -> Vec<String>
where
    F: FnMut(&'a str) -> Fut,
    Fut: Future<Output = Result<String>>,
{
    let mut secrets = BTreeSet::new();
    for val in connector.env.values().chain(connector.headers.values()) {
        if let Ok(resolved) = resolve(val.as_str()).await {
            push_secret_variants(&mut secrets, &resolved);
        }
        push_secret_variants(&mut secrets, val);
    }
    if let Some(oauth) = &connector.oauth {
        push_secret_variants(&mut secrets, &oauth.access_token);
        if let Some(ref_tok) = &oauth.refresh_token {
            push_secret_variants(&mut secrets, ref_tok);
        }
        if let Some(cs) = &oauth.client_secret {
            push_secret_variants(&mut secrets, cs);
        }
    }
    let mut out: Vec<String> = secrets.into_iter().collect();
    // Replace longer secrets before shorter substrings.
    out.sort_by_key(|s| std::cmp::Reverse(s.len()));
    out
}

async fn collect_connector_secrets(hub: &Hub, connector: &Connector) -> Vec<String> {
    collect_connector_secrets_with(connector, |val| market::passwords::resolve(&hub.store, val)).await
}

fn push_secret_variants(set: &mut BTreeSet<String>, raw: &str) {
    let trimmed = raw.trim();
    if trimmed.len() >= 6 {
        set.insert(trimmed.to_owned());
    }
    if let Some((prefix, rest)) = trimmed.split_once(' ')
        && prefix.eq_ignore_ascii_case("bearer")
    {
        let token = rest.trim();
        if token.len() >= 6 {
            set.insert(token.to_owned());
        }
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let digest = Sha256::digest(bytes);
    digest.iter().fold(String::with_capacity(64), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = s[..end].to_owned();
    out.push('…');
    out
}

fn record_audit(
    hub: &Hub,
    ctx: &RemoteShareRequestContext,
    outcome: &str,
    error_code: Option<RemoteShareErrorCode>,
    duration_ms: u64,
    redacted: bool,
) {
    let (server_id, tool_name, skill_id) = match &ctx.op {
        RemoteShareRequest::ListSharedMcpTools { server_id } => (server_id.clone(), None, None),
        RemoteShareRequest::CallSharedMcpTool { server_id, tool_name, .. } => {
            (Some(server_id.clone()), Some(tool_name.clone()), None)
        }
        RemoteShareRequest::ListSharedSkills => (None, None, None),
        RemoteShareRequest::ReadSharedSkill { skill_id } => (None, None, Some(skill_id.clone())),
    };
    let entry = RemoteShareAuditEntry {
        at_ms: u64::try_from(now_ms()).unwrap_or(0),
        peer_id: ctx.peer_id.fmt_short().to_string(),
        peer_name: ctx.peer_name.clone(),
        caller_agent: ctx.caller_agent.clone(),
        op: ctx.op.op_name().to_owned(),
        server_id,
        tool_name,
        skill_id,
        outcome: outcome.to_owned(),
        error_code: error_code.map(|c| c.as_str().to_owned()),
        duration_ms,
        redacted,
    };
    tracing::info!(
        target: "codync::remote_share_audit",
        peer_id = %entry.peer_id,
        peer_name = %entry.peer_name,
        caller_agent = %entry.caller_agent,
        op = %entry.op,
        server_id = entry.server_id.as_deref().unwrap_or(""),
        tool_name = entry.tool_name.as_deref().unwrap_or(""),
        skill_id = entry.skill_id.as_deref().unwrap_or(""),
        outcome = %entry.outcome,
        error_code = entry.error_code.as_deref().unwrap_or(""),
        duration_ms = entry.duration_ms,
        redacted = entry.redacted,
        "remote_share_audit"
    );
    hub.remote_share.record_audit(entry);
}

// MARK: Provider Handler (HostRemoteShareHandler)

pub(super) struct HostRemoteShareHandler {
    hub: Arc<Hub>,
    slot_name: String,
}

impl HostRemoteShareHandler {
    pub(super) fn new(hub: Arc<Hub>, slot_name: String) -> Self {
        Self { hub, slot_name }
    }
}

impl RemoteShareHandler for HostRemoteShareHandler {
    fn handle<'a>(
        &'a self,
        ctx: RemoteShareRequestContext,
    ) -> Pin<Box<dyn Future<Output = RemoteShareResponse> + Send + 'a>> {
        Box::pin(async move {
            let started = Instant::now();
            let (resp, redacted) = handle_provider_request(&self.hub, &self.slot_name, &ctx).await;
            let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            match &resp {
                RemoteShareResponse::Ok(_) => record_audit(&self.hub, &ctx, "ok", None, duration_ms, redacted),
                RemoteShareResponse::Err { code, .. } => {
                    let outcome = match code {
                        RemoteShareErrorCode::SharingDisabled
                        | RemoteShareErrorCode::UnauthorizedPeer
                        | RemoteShareErrorCode::AccessDenied
                        | RemoteShareErrorCode::NotShared
                        | RemoteShareErrorCode::NotReadOnly
                        | RemoteShareErrorCode::PathEscape => "denied",
                        _ => "error",
                    };
                    record_audit(&self.hub, &ctx, outcome, Some(*code), duration_ms, redacted);
                }
            }
            resp
        })
    }
}

fn peer_matches_allowlist(allowed_peers: &[String], ctx: &RemoteShareRequestContext, slot_name: &str) -> bool {
    if allowed_peers.is_empty() {
        return true;
    }
    let qualified = format!("{}.{}", ctx.peer_name, slot_name);
    let full_id = ctx.peer_id.to_string();
    let short_id = ctx.peer_id.fmt_short().to_string();
    allowed_peers.iter().any(|allowed| {
        allowed.eq_ignore_ascii_case(&ctx.peer_name)
            || allowed.eq_ignore_ascii_case(&qualified)
            || allowed.eq_ignore_ascii_case(&full_id)
            || allowed.eq_ignore_ascii_case(&short_id)
    })
}

async fn load_connectors_for_share(hub: &Arc<Hub>) -> Result<Vec<Connector>, (RemoteShareErrorCode, String)> {
    let saved = market::connectors_saved(&hub.store)
        .map_err(|_| (RemoteShareErrorCode::Internal, "failed checking saved connectors".into()))?;
    if !saved {
        return Ok(Vec::new());
    }
    market::vault::unlock(Arc::clone(hub))
        .await
        .map_err(|_| (RemoteShareErrorCode::UpstreamError, "credential vault is locked and unavailable".into()))?;
    market::connectors(&hub.store).map_err(|_| (RemoteShareErrorCode::Internal, "failed loading connectors".into()))
}

fn map_mcp_ui_err(err: McpUiError, exact_secrets: &[String]) -> (RemoteShareErrorCode, String, bool) {
    let (code, raw_msg) = match err {
        McpUiError::BadRequest(m) => (RemoteShareErrorCode::InvalidRequest, m),
        McpUiError::Forbidden(m) => (RemoteShareErrorCode::AccessDenied, m),
        McpUiError::NotFound(m) => (RemoteShareErrorCode::NotFound, m),
        McpUiError::PayloadTooLarge(m) => (RemoteShareErrorCode::PayloadTooLarge, m),
        McpUiError::BadGateway(m) => (RemoteShareErrorCode::UpstreamError, m),
        McpUiError::GatewayTimeout(m) => (RemoteShareErrorCode::Timeout, m),
    };
    let (clean, redacted) = sanitize_error_message(&raw_msg, exact_secrets);
    (code, clean, redacted)
}

async fn handle_provider_request(
    hub: &Arc<Hub>,
    slot_name: &str,
    ctx: &RemoteShareRequestContext,
) -> (RemoteShareResponse, bool) {
    if ctx.is_cancelled() {
        return (RemoteShareResponse::err(RemoteShareErrorCode::Timeout, "remote share operation cancelled"), false);
    }
    let pol = policy(&hub.store);
    if !pol.enabled {
        return (
            RemoteShareResponse::err(
                RemoteShareErrorCode::SharingDisabled,
                "cross-machine MCP/skill sharing is disabled on this computer",
            ),
            false,
        );
    }
    if !peer_matches_allowlist(&pol.allowed_peers, ctx, slot_name) {
        return (
            RemoteShareResponse::err(
                RemoteShareErrorCode::UnauthorizedPeer,
                format!("peer '{}' is not in allowedPeers", ctx.peer_name),
            ),
            false,
        );
    }

    match &ctx.op {
        RemoteShareRequest::ListSharedMcpTools { server_id } => {
            if let Some(requested_id) = server_id.as_deref()
                && !pol.shared_mcp_servers.iter().any(|r| r.server_id == requested_id)
            {
                return (
                    RemoteShareResponse::err(
                        RemoteShareErrorCode::NotShared,
                        format!("MCP server '{requested_id}' is not shared"),
                    ),
                    false,
                );
            }
            if pol.shared_mcp_servers.is_empty() {
                return (RemoteShareResponse::Ok(RemoteSharePayload::SharedMcpTools { servers: Vec::new() }), false);
            }
            let connectors = match load_connectors_for_share(hub).await {
                Ok(list) => list,
                Err((code, msg)) => return (RemoteShareResponse::err(code, msg), false),
            };
            let mut servers = Vec::new();
            let mut any_redacted = false;
            for rule in &pol.shared_mcp_servers {
                if ctx.is_cancelled() {
                    return (
                        RemoteShareResponse::err(RemoteShareErrorCode::Timeout, "remote share operation cancelled"),
                        any_redacted,
                    );
                }
                if server_id.as_deref().is_some_and(|id| id != rule.server_id) {
                    continue;
                }
                let Some(connector) = connectors.iter().find(|c| c.id == rule.server_id) else {
                    if server_id.is_some() {
                        return (
                            RemoteShareResponse::err(
                                RemoteShareErrorCode::NotFound,
                                format!("MCP server '{}' was not found", rule.server_id),
                            ),
                            any_redacted,
                        );
                    }
                    continue;
                };
                if connector.oauth.as_ref().is_some_and(|o| !o.signed_in()) {
                    if server_id.is_some() {
                        return (
                            RemoteShareResponse::err(
                                RemoteShareErrorCode::AccessDenied,
                                format!("MCP server '{}' requires sign-in", rule.server_id),
                            ),
                            any_redacted,
                        );
                    }
                    continue;
                }
                let exact_secrets = collect_connector_secrets(hub, connector).await;
                let raw_tools = match mcp_ui::list_connector_tools_for_share(hub, connector, CONNECTOR_OP_TIMEOUT).await
                {
                    Ok(list) => list,
                    Err(err) => {
                        if server_id.is_some() {
                            let (code, msg, err_redacted) = map_mcp_ui_err(err, &exact_secrets);
                            return (RemoteShareResponse::err(code, msg), any_redacted || err_redacted);
                        }
                        continue;
                    }
                };
                let mut filtered_tools = Vec::new();
                for tool_def in raw_tools {
                    let Ok(annotations) = is_tool_strictly_read_only(&tool_def, rule) else {
                        continue;
                    };
                    let Some(name) = tool_def.get("name").and_then(Value::as_str).map(str::to_owned) else {
                        continue;
                    };
                    let raw_desc = tool_def.get("description").and_then(Value::as_str).unwrap_or_default();
                    let (clean_desc, desc_redacted) = redact_text(&scrub_host_paths(raw_desc), &exact_secrets);
                    any_redacted |= desc_redacted;
                    let description = truncate_utf8(&clean_desc, MAX_TOOL_DESCRIPTION_BYTES);
                    let raw_schema = tool_def
                        .get("inputSchema")
                        .filter(|v| v.is_object())
                        .cloned()
                        .unwrap_or_else(|| json!({"type": "object"}));
                    let (mut input_schema, schema_redacted) = redact_json_value(&raw_schema, &exact_secrets);
                    any_redacted |= schema_redacted;
                    crate::mcp::normalize_tool_schemas(&mut input_schema);
                    if serde_json::to_vec(&input_schema).map_or(usize::MAX, |b| b.len()) > MAX_TOOL_SCHEMA_BYTES {
                        input_schema = json!({"type": "object"});
                    }
                    filtered_tools.push(SharedMcpToolInfo { name, description, input_schema, annotations });
                }
                let (clean_name, name_redacted) = sanitize_error_message(&connector.name, &exact_secrets);
                let (clean_srv_desc, srv_desc_redacted) =
                    sanitize_error_message(&connector.description, &exact_secrets);
                any_redacted |= name_redacted || srv_desc_redacted;
                servers.push(SharedMcpServerInfo {
                    server_id: connector.id.clone(),
                    name: truncate_utf8(&clean_name, 128),
                    description: truncate_utf8(&clean_srv_desc, MAX_TOOL_DESCRIPTION_BYTES),
                    tools: filtered_tools,
                });
            }
            (RemoteShareResponse::Ok(RemoteSharePayload::SharedMcpTools { servers }), any_redacted)
        }

        RemoteShareRequest::CallSharedMcpTool { server_id, tool_name, arguments } => {
            let Some(rule) = pol.shared_mcp_servers.iter().find(|r| r.server_id == *server_id) else {
                return (
                    RemoteShareResponse::err(
                        RemoteShareErrorCode::NotShared,
                        format!("MCP server '{server_id}' is not shared"),
                    ),
                    false,
                );
            };
            if has_high_risk_write_verb(tool_name) {
                return (
                    RemoteShareResponse::err(
                        RemoteShareErrorCode::NotReadOnly,
                        format!("tool '{tool_name}' matches a high-risk write/exec verb and is blocked"),
                    ),
                    false,
                );
            }
            if !rule.allowed_tools.is_empty() && !rule.allowed_tools.iter().any(|t| t == tool_name) {
                return (
                    RemoteShareResponse::err(
                        RemoteShareErrorCode::NotShared,
                        format!("tool '{tool_name}' on '{server_id}' is not in allowedTools"),
                    ),
                    false,
                );
            }
            let connectors = match load_connectors_for_share(hub).await {
                Ok(list) => list,
                Err((code, msg)) => return (RemoteShareResponse::err(code, msg), false),
            };
            let Some(connector) = connectors.into_iter().find(|c| c.id == *server_id) else {
                return (
                    RemoteShareResponse::err(
                        RemoteShareErrorCode::NotFound,
                        format!("MCP server '{server_id}' was not found"),
                    ),
                    false,
                );
            };
            if connector.oauth.as_ref().is_some_and(|o| !o.signed_in()) {
                return (
                    RemoteShareResponse::err(
                        RemoteShareErrorCode::AccessDenied,
                        format!("MCP server '{server_id}' requires sign-in"),
                    ),
                    false,
                );
            }
            let exact_secrets = collect_connector_secrets(hub, &connector).await;
            let rule_clone = rule.clone();
            let tool_res = mcp_ui::call_connector_read_only_tool_for_share(
                hub,
                &connector,
                tool_name,
                arguments,
                CONNECTOR_OP_TIMEOUT,
                move |tool_def| {
                    is_tool_strictly_read_only(tool_def, &rule_clone).map(|_| ()).map_err(|(code, msg)| match code {
                        RemoteShareErrorCode::NotShared => McpUiError::Forbidden(format!("[{}] {msg}", code.as_str())),
                        _ => McpUiError::Forbidden(format!("[{}] {msg}", RemoteShareErrorCode::NotReadOnly.as_str())),
                    })
                },
            )
            .await;

            match tool_res {
                Ok(raw_result) => {
                    let is_error = raw_result.get("isError").and_then(Value::as_bool).unwrap_or(false);
                    let (clean_result, redacted) = redact_json_value(&raw_result, &exact_secrets);
                    let payload = RemoteSharePayload::McpToolResult {
                        server_id: server_id.clone(),
                        tool_name: tool_name.clone(),
                        result: clean_result,
                        is_error,
                        redacted,
                    };
                    let serialized_len = serde_json::to_vec(&payload).map_or(usize::MAX, |b| b.len());
                    if serialized_len > MAX_REMOTE_SHARE_PAYLOAD {
                        return (
                            RemoteShareResponse::err(
                                RemoteShareErrorCode::PayloadTooLarge,
                                format!("tool response exceeds {MAX_REMOTE_SHARE_PAYLOAD} bytes limit"),
                            ),
                            redacted,
                        );
                    }
                    (RemoteShareResponse::Ok(payload), redacted)
                }
                Err(err) => {
                    let msg_raw = err.to_string();
                    if let Some(detail) = msg_raw.strip_prefix("[not_read_only] ") {
                        let (clean, err_redacted) = sanitize_error_message(detail, &exact_secrets);
                        (RemoteShareResponse::err(RemoteShareErrorCode::NotReadOnly, clean), err_redacted)
                    } else if let Some(detail) = msg_raw.strip_prefix("[not_shared] ") {
                        let (clean, err_redacted) = sanitize_error_message(detail, &exact_secrets);
                        (RemoteShareResponse::err(RemoteShareErrorCode::NotShared, clean), err_redacted)
                    } else {
                        let (code, clean, err_redacted) = map_mcp_ui_err(err, &exact_secrets);
                        (RemoteShareResponse::err(code, clean), err_redacted)
                    }
                }
            }
        }

        RemoteShareRequest::ListSharedSkills => {
            if pol.shared_skills.is_empty() {
                return (RemoteShareResponse::Ok(RemoteSharePayload::SharedSkills { skills: Vec::new() }), false);
            }
            let hub = Arc::clone(hub);
            let shared_ids = pol.shared_skills.clone();
            let res = tokio::task::spawn_blocking(move || list_shared_skills_sync(&hub, &shared_ids)).await;
            match res {
                Ok((skills, redacted)) => {
                    (RemoteShareResponse::Ok(RemoteSharePayload::SharedSkills { skills }), redacted)
                }
                Err(err) => {
                    let (clean, redacted) = sanitize_error_message(&format!("skill list failed: {err}"), &[]);
                    (RemoteShareResponse::err(RemoteShareErrorCode::Internal, clean), redacted)
                }
            }
        }

        RemoteShareRequest::ReadSharedSkill { skill_id } => {
            let clean_id = match validate_remote_skill_id(skill_id) {
                Ok(id) => id,
                Err((code, msg)) => return (RemoteShareResponse::err(code, msg), false),
            };
            if !pol.shared_skills.iter().any(|s| s == &clean_id) {
                return (
                    RemoteShareResponse::err(
                        RemoteShareErrorCode::NotShared,
                        format!("skill '{clean_id}' is not shared"),
                    ),
                    false,
                );
            }
            let hub = Arc::clone(hub);
            let res = tokio::task::spawn_blocking(move || read_shared_skill_sync(&hub, &clean_id)).await;
            match res {
                Ok(Ok((payload, redacted))) => (RemoteShareResponse::Ok(payload), redacted),
                Ok(Err((code, msg))) => {
                    let (clean, redacted) = sanitize_error_message(&msg, &[]);
                    (RemoteShareResponse::err(code, clean), redacted)
                }
                Err(err) => {
                    let (clean, redacted) = sanitize_error_message(&format!("skill read failed: {err}"), &[]);
                    (RemoteShareResponse::err(RemoteShareErrorCode::Internal, clean), redacted)
                }
            }
        }
    }
}

fn list_shared_skills_sync(hub: &Hub, shared_ids: &[String]) -> (Vec<SharedSkillInfo>, bool) {
    let installed = market::skills(&hub.store);
    let skills_root = hub.remote_share.skills_dir();
    let mut out = Vec::new();
    let mut any_redacted = false;
    for id in shared_ids {
        let Some(skill) = installed.iter().find(|s| s.id == *id) else {
            continue;
        };
        let Ok(raw_md) = market::read_installed_skill_md_safely(&skills_root, id, MAX_SHARED_SKILL_BYTES) else {
            continue;
        };
        let (clean_md, md_redacted) = sanitize_error_message(&raw_md, &[]);
        let (clean_name, n_redacted) = sanitize_error_message(&skill.name, &[]);
        let (clean_desc, d_redacted) = sanitize_error_message(&skill.description, &[]);
        any_redacted |= md_redacted || n_redacted || d_redacted;
        let bytes = clean_md.as_bytes();
        out.push(SharedSkillInfo {
            id: skill.id.clone(),
            name: clean_name,
            description: clean_desc,
            source: skill.source.clone(),
            sha256: sha256_hex(bytes),
            size_bytes: bytes.len(),
        });
    }
    (out, any_redacted)
}

fn map_skill_read_err(err: SkillReadError) -> (RemoteShareErrorCode, String) {
    match err {
        SkillReadError::PathEscape(m) => (RemoteShareErrorCode::PathEscape, m),
        SkillReadError::InvalidId(m) | SkillReadError::NotRegularFile(m) => (RemoteShareErrorCode::InvalidPath, m),
        SkillReadError::NotFound(m) => (RemoteShareErrorCode::NotFound, m),
        SkillReadError::TooLarge(m) => (RemoteShareErrorCode::PayloadTooLarge, m),
        SkillReadError::InvalidUtf8(m) => (RemoteShareErrorCode::InvalidRequest, m),
        SkillReadError::Io(m) => (RemoteShareErrorCode::Internal, m),
    }
}

fn read_shared_skill_sync(
    hub: &Hub,
    skill_id: &str,
) -> std::result::Result<(RemoteSharePayload, bool), (RemoteShareErrorCode, String)> {
    let installed = market::skills(&hub.store);
    let Some(skill) = installed.into_iter().find(|s| s.id == skill_id) else {
        return Err((RemoteShareErrorCode::NotFound, format!("skill '{skill_id}' was not found")));
    };
    let skills_root = hub.remote_share.skills_dir();
    let raw_md = market::read_installed_skill_md_safely(&skills_root, skill_id, MAX_SHARED_SKILL_BYTES)
        .map_err(map_skill_read_err)?;
    let (clean_md, md_redacted) = sanitize_error_message(&raw_md, &[]);
    let (clean_name, n_redacted) = sanitize_error_message(&skill.name, &[]);
    let (clean_desc, d_redacted) = sanitize_error_message(&skill.description, &[]);
    let redacted = md_redacted || n_redacted || d_redacted;
    let bytes = clean_md.as_bytes();
    let info = SharedSkillInfo {
        id: skill.id,
        name: clean_name,
        description: clean_desc,
        source: skill.source,
        sha256: sha256_hex(bytes),
        size_bytes: bytes.len(),
    };
    Ok((RemoteSharePayload::SharedSkillContent { skill: info, markdown: clean_md, redacted }, redacted))
}

// MARK: Consumer Discovery, Execution, Virtual Tool Naming, and Host MCP Bridge

fn resolve_caller_agent(hub: &Hub, bot_id: Option<&str>, host_tool: Option<&str>) -> Result<String> {
    let Some(bid) = bot_id else {
        return Ok(crate::network::CLIENT_HANDLE.to_owned());
    };
    let row = hub.store.bot(bid)?.filter(|r| !r.deleted).ok_or_else(|| anyhow!("unknown bot '{bid}'"))?;
    if let Some(tool) = host_tool {
        hub.ceilings.check_tool(bid, tool)?;
    }
    let owner = row.config.owner();
    hub.network.handle_of(owner).ok_or_else(|| {
        RemoteShareApiError::err(RemoteShareErrorCode::AccessDenied, format!("bot '{owner}' has no network handle"))
    })
}

fn short_hash4(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    format!("{:02x}{:02x}", digest[0], digest[1])
}

fn peer_display_name(hub: &Hub, slot_name: &str, peer_name: &str) -> String {
    if hub.network.slots().len() > 1 || peer_name.eq_ignore_ascii_case(crate::network::CLOUD) {
        format!("{peer_name}.{slot_name}")
    } else {
        peer_name.to_owned()
    }
}

fn unwrap_remote_share_resp(resp: RemoteShareResponse) -> Result<RemoteSharePayload> {
    match resp {
        RemoteShareResponse::Ok(payload) => Ok(payload),
        RemoteShareResponse::Err { code, message } => Err(RemoteShareApiError::err(code, message)),
    }
}

pub async fn discover_remote_mcp_tools(
    hub: &Hub,
    computer: Option<&str>,
    server_id: Option<&str>,
    bot_id: Option<&str>,
) -> Result<Value> {
    let caller_agent = resolve_caller_agent(hub, bot_id, Some("remote_shared_mcp_tools"))?;
    let clean_server_filter = server_id.map(validate_server_id_str).transpose()?;

    let targets: Vec<(String, String)> = if let Some(target) = computer.map(str::trim).filter(|s| !s.is_empty()) {
        let (slot, peer) = hub.network.resolve_profile_sync_peer(target)?;
        vec![(target.to_owned(), peer_display_name(hub, &slot.name, &peer.name))]
    } else {
        hub.network
            .remote_share_peers()
            .into_iter()
            .map(|(slot, peer)| {
                let disp = peer_display_name(hub, &slot.name, &peer.name);
                (disp.clone(), disp)
            })
            .collect()
    };

    let explicit_target = computer.is_some();
    let mut servers_out = Vec::new();
    let mut tools_out = Vec::new();
    let mut skipped_peers = Vec::new();
    let mut used_virtual_names = HashSet::new();

    for (target, display_computer) in targets {
        let op = RemoteShareRequest::ListSharedMcpTools { server_id: clean_server_filter.clone() };
        let (_, _, resp) = match hub.network.remote_share_op(&target, &caller_agent, op, REMOTE_SHARE_OP_TIMEOUT).await
        {
            Ok(res) => res,
            Err(err) if !explicit_target => {
                skipped_peers.push(json!({"computer": display_computer, "error": err.to_string()}));
                continue;
            }
            Err(err) => return Err(err),
        };
        let payload = match unwrap_remote_share_resp(resp) {
            Ok(p) => p,
            Err(err) if !explicit_target => {
                skipped_peers.push(json!({"computer": display_computer, "error": err.to_string()}));
                continue;
            }
            Err(err) => return Err(err),
        };
        let RemoteSharePayload::SharedMcpTools { servers } = payload else {
            return Err(RemoteShareApiError::err(
                RemoteShareErrorCode::Unsupported,
                "unexpected remote share payload for tools listing",
            ));
        };

        for srv in servers {
            let base_virtual = format_virtual_server_name(&srv.server_id, &display_computer)?;
            let virtual_name = if used_virtual_names.insert(base_virtual.clone()) {
                base_virtual
            } else {
                let base_srv =
                    base_virtual.split_once('@').and_then(|(l, _)| l.strip_prefix("mcp_")).unwrap_or_default();
                let suffix = format!("-{}", short_hash4(&format!("{display_computer}/{}", srv.server_id)));
                let max_prefix = 64usize.saturating_sub(suffix.len());
                let prefix = base_srv[..base_srv.len().min(max_prefix)].trim_end_matches(['-', '_']);
                let disambiguated_srv =
                    if prefix.is_empty() { format!("srv{suffix}") } else { format!("{prefix}{suffix}") };
                let full = format!("mcp_{disambiguated_srv}@{}", display_computer.to_ascii_lowercase());
                used_virtual_names.insert(full.clone());
                full
            };
            hub.remote_share.record_virtual_server(&virtual_name, &display_computer, &srv.server_id);

            let mut srv_tools_json = Vec::new();
            for tool in srv.tools {
                let ann = SharedMcpToolAnnotations {
                    read_only_hint: tool.annotations.read_only_hint,
                    destructive_hint: tool.annotations.destructive_hint,
                    idempotent_hint: tool.annotations.idempotent_hint,
                    open_world_hint: tool.annotations.open_world_hint,
                };
                if !ann.read_only_hint || ann.destructive_hint || has_high_risk_write_verb(&tool.name) {
                    continue;
                }
                let (clean_desc, _) = redact_text(&tool.description, &[]);
                let (mut clean_schema, _) = redact_json_value(&tool.input_schema, &[]);
                crate::mcp::normalize_tool_schemas(&mut clean_schema);
                let virtual_tool_name = format!("{virtual_name}::{}", tool.name);
                let tool_json = json!({
                    "virtualName": virtual_name,
                    "virtualToolName": virtual_tool_name,
                    "serverId": srv.server_id,
                    "computer": display_computer,
                    "name": tool.name,
                    "description": clean_desc,
                    "inputSchema": clean_schema,
                    "annotations": ann,
                });
                tools_out.push(tool_json.clone());
                srv_tools_json.push(tool_json);
            }
            let (clean_srv_name, _) = redact_text(&srv.name, &[]);
            let (clean_srv_desc, _) = redact_text(&srv.description, &[]);
            servers_out.push(json!({
                "virtualName": virtual_name,
                "serverId": srv.server_id,
                "computer": display_computer,
                "name": clean_srv_name,
                "description": clean_srv_desc,
                "tools": srv_tools_json,
            }));
        }
    }

    Ok(json!({
        "servers": servers_out,
        "tools": tools_out,
        "skippedPeers": skipped_peers,
    }))
}

pub async fn call_remote_mcp_tool(
    hub: &Hub,
    virtual_name: Option<&str>,
    computer: Option<&str>,
    server_id: Option<&str>,
    tool: &str,
    arguments: Value,
    bot_id: Option<&str>,
) -> Result<Value> {
    let caller_agent = resolve_caller_agent(hub, bot_id, Some("remote_shared_mcp_call"))?;
    let tool = tool.trim();
    if tool.is_empty() || tool.len() > MAX_TOOL_NAME_LEN || tool.chars().any(|c| c.is_control() || c == '\0') {
        return Err(RemoteShareApiError::err(RemoteShareErrorCode::InvalidRequest, "invalid `tool` name"));
    }
    if has_high_risk_write_verb(tool) {
        return Err(RemoteShareApiError::err(
            RemoteShareErrorCode::NotReadOnly,
            format!("tool '{tool}' matches a high-risk write/exec verb and is blocked"),
        ));
    }
    if !arguments.is_object() && !arguments.is_null() {
        return Err(RemoteShareApiError::err(
            RemoteShareErrorCode::InvalidRequest,
            "`arguments` must be a JSON object",
        ));
    }

    let (resolved_server, resolved_computer, response_virtual) = if let Some(vname) = virtual_name {
        let normalized_vname = vname.trim().to_ascii_lowercase();
        let (parsed_srv, parsed_comp) = parse_virtual_server_name(&normalized_vname)?;
        if let Some((mapped_comp, mapped_srv)) = hub.remote_share.resolve_virtual_server(&normalized_vname) {
            if let Some(s) = server_id.map(str::trim).filter(|s| !s.is_empty())
                && s != mapped_srv
            {
                return Err(RemoteShareApiError::err(
                    RemoteShareErrorCode::InvalidRequest,
                    "`serverId` conflicts with `virtualName`",
                ));
            }
            if let Some(c) = computer.map(str::trim).filter(|s| !s.is_empty())
                && !c.eq_ignore_ascii_case(&mapped_comp)
            {
                return Err(RemoteShareApiError::err(
                    RemoteShareErrorCode::InvalidRequest,
                    "`computer` conflicts with `virtualName`",
                ));
            }
            (mapped_srv, mapped_comp, normalized_vname)
        } else {
            let target_srv = if let Some(s) = server_id.map(str::trim).filter(|s| !s.is_empty()) {
                if !s.eq_ignore_ascii_case(&parsed_srv) {
                    return Err(RemoteShareApiError::err(
                        RemoteShareErrorCode::InvalidRequest,
                        "`serverId` conflicts with `virtualName`",
                    ));
                }
                s.to_owned()
            } else {
                parsed_srv
            };
            if let Some(c) = computer.map(str::trim).filter(|s| !s.is_empty())
                && !c.eq_ignore_ascii_case(&parsed_comp)
            {
                return Err(RemoteShareApiError::err(
                    RemoteShareErrorCode::InvalidRequest,
                    "`computer` conflicts with `virtualName`",
                ));
            }
            (target_srv, parsed_comp, normalized_vname)
        }
    } else {
        let srv = server_id.map(str::trim).filter(|s| !s.is_empty()).ok_or_else(|| {
            RemoteShareApiError::err(
                RemoteShareErrorCode::InvalidRequest,
                "`virtualName` or (`serverId` and `computer`) is required",
            )
        })?;
        let clean_srv = validate_server_id_str(srv)?;
        let comp = computer
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| RemoteShareApiError::err(RemoteShareErrorCode::InvalidRequest, "`computer` is required"))?;
        let canonical = format_virtual_server_name(&clean_srv, comp)?;
        let (_, clean_comp) = parse_virtual_server_name(&canonical)?;
        (clean_srv, clean_comp, canonical)
    };

    let op = RemoteShareRequest::CallSharedMcpTool {
        server_id: resolved_server.clone(),
        tool_name: tool.to_owned(),
        arguments: if arguments.is_null() { Value::Object(Map::new()) } else { arguments },
    };

    let (slot, peer, resp) =
        hub.network.remote_share_op(&resolved_computer, &caller_agent, op, REMOTE_SHARE_OP_TIMEOUT).await?;
    let payload = unwrap_remote_share_resp(resp)?;
    let RemoteSharePayload::McpToolResult { server_id, tool_name, result, is_error, redacted } = payload else {
        return Err(RemoteShareApiError::err(
            RemoteShareErrorCode::Unsupported,
            "unexpected remote share payload for tool call",
        ));
    };

    let (clean_result, extra_redacted) = redact_json_value(&result, &[]);
    let disp = peer_display_name(hub, &slot.name, &peer.name);
    Ok(json!({
        "virtualName": response_virtual,
        "computer": disp,
        "serverId": server_id,
        "tool": tool_name,
        "result": clean_result,
        "isError": is_error,
        "redacted": redacted || extra_redacted,
    }))
}

pub async fn discover_remote_skills(hub: &Hub, computer: Option<&str>, bot_id: Option<&str>) -> Result<Value> {
    let caller_agent = resolve_caller_agent(hub, bot_id, Some("remote_shared_skills"))?;
    let local_skill_ids: HashSet<String> = market::skills(&hub.store).into_iter().map(|s| s.id).collect();

    let targets: Vec<(String, String)> = if let Some(target) = computer.map(str::trim).filter(|s| !s.is_empty()) {
        let (slot, peer) = hub.network.resolve_profile_sync_peer(target)?;
        vec![(target.to_owned(), peer_display_name(hub, &slot.name, &peer.name))]
    } else {
        hub.network
            .remote_share_peers()
            .into_iter()
            .map(|(slot, peer)| {
                let disp = peer_display_name(hub, &slot.name, &peer.name);
                (disp.clone(), disp)
            })
            .collect()
    };

    let explicit_target = computer.is_some();
    let mut skills_out = Vec::new();
    let mut skipped_peers = Vec::new();

    for (target, display_computer) in targets {
        let (_, _, resp) = match hub
            .network
            .remote_share_op(&target, &caller_agent, RemoteShareRequest::ListSharedSkills, REMOTE_SHARE_OP_TIMEOUT)
            .await
        {
            Ok(res) => res,
            Err(err) if !explicit_target => {
                skipped_peers.push(json!({"computer": display_computer, "error": err.to_string()}));
                continue;
            }
            Err(err) => return Err(err),
        };
        let payload = match unwrap_remote_share_resp(resp) {
            Ok(p) => p,
            Err(err) if !explicit_target => {
                skipped_peers.push(json!({"computer": display_computer, "error": err.to_string()}));
                continue;
            }
            Err(err) => return Err(err),
        };
        let RemoteSharePayload::SharedSkills { skills } = payload else {
            return Err(RemoteShareApiError::err(
                RemoteShareErrorCode::Unsupported,
                "unexpected remote share payload for skills listing",
            ));
        };
        for sk in skills {
            let Ok(valid_id) = validate_remote_skill_id(&sk.id) else {
                continue;
            };
            let local_collision = local_skill_ids.contains(&valid_id);
            let virtual_id = format!("{valid_id}@{}", display_computer.to_ascii_lowercase());
            let (clean_name, _) = redact_text(&sk.name, &[]);
            let (clean_desc, _) = redact_text(&sk.description, &[]);
            skills_out.push(json!({
                "id": valid_id,
                "virtualId": virtual_id,
                "computer": display_computer,
                "name": clean_name,
                "description": clean_desc,
                "source": sk.source,
                "sha256": sk.sha256,
                "sizeBytes": sk.size_bytes,
                "localCollision": local_collision,
                "readOnly": true,
            }));
        }
    }

    Ok(json!({
        "skills": skills_out,
        "skippedPeers": skipped_peers,
    }))
}

pub async fn read_remote_skill(
    hub: &Hub,
    computer: &str,
    skill_id: &str,
    cache: bool,
    bot_id: Option<&str>,
) -> Result<Value> {
    let caller_agent = resolve_caller_agent(hub, bot_id, Some("remote_shared_skill_read"))?;
    let clean_id = validate_remote_skill_id(skill_id).map_err(|(code, msg)| RemoteShareApiError::err(code, msg))?;
    let op = RemoteShareRequest::ReadSharedSkill { skill_id: clean_id.clone() };
    let (slot, peer, resp) = hub.network.remote_share_op(computer, &caller_agent, op, REMOTE_SHARE_OP_TIMEOUT).await?;
    let payload = unwrap_remote_share_resp(resp)?;
    let RemoteSharePayload::SharedSkillContent { skill, markdown, redacted } = payload else {
        return Err(RemoteShareApiError::err(
            RemoteShareErrorCode::Unsupported,
            "unexpected remote share payload for skill read",
        ));
    };

    let (clean_md, md_redacted) = redact_text(&markdown, &[]);
    let clean_body = market::skill_body(&clean_md).to_owned();
    let (clean_name, n_redacted) = redact_text(&skill.name, &[]);
    let (clean_desc, d_redacted) = redact_text(&skill.description, &[]);
    let any_redacted = redacted || md_redacted || n_redacted || d_redacted;

    let display_computer = peer_display_name(hub, &slot.name, &peer.name);
    let virtual_id = format!("{clean_id}@{}", display_computer.to_ascii_lowercase());
    let local_collision = market::skills(&hub.store).iter().any(|s| s.id == clean_id);
    let fetched_at_ms = now_ms();

    if cache {
        hub.remote_share.cache_skill(CachedRemoteSkill {
            computer: display_computer.clone(),
            skill_id: clean_id.clone(),
            virtual_id: virtual_id.clone(),
            name: clean_name.clone(),
            description: clean_desc.clone(),
            source: skill.source.clone(),
            sha256: skill.sha256.clone(),
            size_bytes: skill.size_bytes,
            markdown: clean_md.clone(),
            body: clean_body.clone(),
            fetched_at_ms,
            local_collision,
        });
        save_skill_mirror_meta(
            &hub.store,
            SkillMirrorMeta {
                skill_id: clean_id.clone(),
                computer: display_computer.clone(),
                virtual_id: virtual_id.clone(),
                name: clean_name.clone(),
                description: clean_desc.clone(),
                source: skill.source.clone(),
                sha256: skill.sha256.clone(),
                size_bytes: skill.size_bytes,
                fetched_at_ms,
                local_collision,
            },
        )?;
    }

    Ok(json!({
        "id": clean_id,
        "virtualId": virtual_id,
        "computer": display_computer,
        "name": clean_name,
        "description": clean_desc,
        "source": skill.source,
        "sha256": skill.sha256,
        "sizeBytes": skill.size_bytes,
        "markdown": clean_md,
        "body": clean_body,
        "redacted": any_redacted,
        "cached": cache,
        "localCollision": local_collision,
        "readOnly": true,
    }))
}

pub fn mcp_tools() -> Value {
    json!([
        {
            "name": "remote_shared_mcp_tools",
            "description": "Discover strictly read-only MCP tools shared by paired online computers, returning virtual names `mcp_<server>@<computer>`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "computer": {"type": "string", "description": "Optional remote computer name or `<computer>.<network>`."},
                    "serverId": {"type": "string", "description": "Optional remote MCP server id filter."}
                }
            },
            "annotations": {"readOnlyHint": true, "destructiveHint": false}
        },
        {
            "name": "remote_shared_mcp_call",
            "description": "Call an explicitly shared read-only MCP tool on another paired online computer via `mcp_<server>@<computer>`.",
            "inputSchema": {
                "type": "object",
                "required": ["tool"],
                "properties": {
                    "virtualName": {"type": "string", "description": "Virtual server name `mcp_<server>@<computer>` from `remote_shared_mcp_tools`."},
                    "computer": {"type": "string", "description": "Remote computer name when `virtualName` is omitted."},
                    "serverId": {"type": "string", "description": "Remote MCP server id when `virtualName` is omitted."},
                    "tool": {"type": "string", "description": "Exact read-only MCP tool name to invoke."},
                    "arguments": {"type": "object", "description": "JSON object arguments for the tool."}
                }
            },
            "annotations": {"readOnlyHint": true, "destructiveHint": false}
        },
        {
            "name": "remote_shared_skills",
            "description": "List read-only Skills explicitly shared by paired online computers.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "computer": {"type": "string", "description": "Optional remote computer name or `<computer>.<network>`."}
                }
            },
            "annotations": {"readOnlyHint": true, "destructiveHint": false}
        },
        {
            "name": "remote_shared_skill_read",
            "description": "Read a shared Skill (`SKILL.md`) in read-only mode from a paired online computer without overwriting local skills.",
            "inputSchema": {
                "type": "object",
                "required": ["computer", "skillId"],
                "properties": {
                    "computer": {"type": "string", "description": "Remote computer name or `<computer>.<network>`."},
                    "skillId": {"type": "string", "description": "Shared skill id to read."},
                    "cache": {"type": "boolean", "description": "Whether to keep a read-only metadata/cache mirror on this computer (default true)."}
                }
            },
            "annotations": {"readOnlyHint": true, "destructiveHint": false}
        }
    ])
}

pub async fn call_mcp_host_tool(hub: &Hub, bot_id: &str, name: &str, args: &Value) -> Result<Value> {
    let opt_str = |k: &str| args.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
    match name {
        "remote_shared_mcp_tools" => {
            discover_remote_mcp_tools(hub, opt_str("computer"), opt_str("serverId"), Some(bot_id)).await
        }
        "remote_shared_mcp_call" => {
            let tool = args
                .get("tool")
                .and_then(Value::as_str)
                .ok_or_else(|| RemoteShareApiError::err(RemoteShareErrorCode::InvalidRequest, "`tool` is required"))?;
            let arguments = args.get("arguments").cloned().unwrap_or_else(|| Value::Object(Map::new()));
            call_remote_mcp_tool(
                hub,
                opt_str("virtualName"),
                opt_str("computer"),
                opt_str("serverId"),
                tool,
                arguments,
                Some(bot_id),
            )
            .await
        }
        "remote_shared_skills" => discover_remote_skills(hub, opt_str("computer"), Some(bot_id)).await,
        "remote_shared_skill_read" => {
            let computer = opt_str("computer").ok_or_else(|| {
                RemoteShareApiError::err(RemoteShareErrorCode::InvalidRequest, "`computer` is required")
            })?;
            let skill_id = args.get("skillId").and_then(Value::as_str).ok_or_else(|| {
                RemoteShareApiError::err(RemoteShareErrorCode::InvalidRequest, "`skillId` is required")
            })?;
            let cache = args.get("cache").and_then(Value::as_bool).unwrap_or(true);
            read_remote_skill(hub, computer, skill_id, cache, Some(bot_id)).await
        }
        _ => bail!("unknown remote share host tool '{name}'"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::{Slot, attach_test_node};
    use crate::remote::identity::Identity;
    use crate::store::{BotConfig, Store};
    use codync_network::{Access, Agent, AgentKind, Connector, Node, Reach, Rule};

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn new(prefix: &str) -> Self {
            let path = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn test_hub(dir: &Path) -> Arc<Hub> {
        let store = Store::open(Path::new(":memory:")).expect("open memory store");
        let hub = Hub::new(store, "test".into(), Identity::load_or_create(dir).expect("id"), "tok".into(), 0);
        hub.remote_share.set_skills_dir_for_test(dir.join("skills"));
        hub
    }

    fn test_ctx(peer_name: &str, op: RemoteShareRequest) -> RemoteShareRequestContext {
        RemoteShareRequestContext {
            peer_id: codync_network::random_endpoint_id(),
            peer_name: peer_name.into(),
            caller_agent: "lead".into(),
            access: Access::Allow,
            op,
            cancelled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    #[test]
    fn double_layer_read_only_guard_enforces_hints_and_verbs() {
        let rule_all = SharedMcpServerRule {
            server_id: "srv".into(),
            allowed_tools: Vec::new(),
            read_only_tools: vec!["custom_lookup".into(), "write_override".into()],
        };

        let ok = json!({"name": "get_settings", "annotations": {"readOnlyHint": true}});
        assert!(is_tool_strictly_read_only(&ok, &rule_all).is_ok());

        let offset = json!({"name": "offset_read", "annotations": {"readOnlyHint": true}});
        assert!(is_tool_strictly_read_only(&offset, &rule_all).is_ok());

        let destructive = json!({
            "name": "get_status",
            "annotations": {"readOnlyHint": true, "destructiveHint": true}
        });
        assert_eq!(
            is_tool_strictly_read_only(&destructive, &rule_all).unwrap_err().0,
            RemoteShareErrorCode::NotReadOnly
        );

        let explicit_write = json!({"name": "get_status", "annotations": {"readOnlyHint": false}});
        assert_eq!(
            is_tool_strictly_read_only(&explicit_write, &rule_all).unwrap_err().0,
            RemoteShareErrorCode::NotReadOnly
        );

        let no_hint_unlisted = json!({"name": "inspect_item"});
        assert_eq!(
            is_tool_strictly_read_only(&no_hint_unlisted, &rule_all).unwrap_err().0,
            RemoteShareErrorCode::NotReadOnly
        );

        let no_hint_allowlisted = json!({"name": "custom_lookup"});
        assert!(is_tool_strictly_read_only(&no_hint_allowlisted, &rule_all).is_ok());

        for verb in [
            "write_item",
            "deleteUser",
            "execShell",
            "create_record",
            "set_secret",
            "updateConfig",
            "wRiTe_record",
            "DeLeTe_user",
            "eXeC_cmd",
            "UpDaTe-config",
            "sEt.value",
        ] {
            let with_hint = json!({"name": verb, "annotations": {"readOnlyHint": true}});
            assert_eq!(
                is_tool_strictly_read_only(&with_hint, &rule_all).unwrap_err().0,
                RemoteShareErrorCode::NotReadOnly,
                "{verb}"
            );
        }
        // Even if explicitly placed in readOnlyTools, high-risk write verb is still blocked.
        let bypass_attempt = json!({"name": "write_override"});
        assert_eq!(
            is_tool_strictly_read_only(&bypass_attempt, &rule_all).unwrap_err().0,
            RemoteShareErrorCode::NotReadOnly
        );
    }

    #[test]
    fn virtual_naming_validates_and_blocks_injection() {
        let name = format_virtual_server_name("GitHub-MCP", "Mac-B.work").expect("valid");
        assert_eq!(name, "mcp_github-mcp@mac-b.work");
        assert_eq!(parse_virtual_server_name(&name).expect("parse"), ("github-mcp".into(), "mac-b.work".into()));

        for bad in [
            "github@mac-b",
            "mcp_a;rm@mac-b",
            "mcp_../x@mac-b",
            "mcp_a@local",
            "mcp_a@localhost",
            "mcp_a@cloud",
            "mcp_a@mac-b@c",
            "mcp_a@mac b",
            "mcp_@mac-b",
        ] {
            assert!(parse_virtual_server_name(bad).is_err(), "expected error for {bad}");
        }
    }

    #[test]
    fn redaction_scrubs_exact_secrets_patterns_and_sensitive_keys() {
        let exact = vec!["my-super-secret-value-123".to_owned()];
        let val = json!({
            "authorization": "anything-here",
            "nested": {
                "cookie": "sid=abc",
                "api_key": "raw-val",
                "text": "leaked my-super-secret-value-123 and sk-abcdefghijklmno and ghp_12345678901234567890 and Bearer tok123456789012"
            }
        });
        let (clean, redacted) = redact_json_value(&val, &exact);
        assert!(redacted);
        assert_eq!(clean["authorization"], "[REDACTED]");
        assert_eq!(clean["nested"]["cookie"], "[REDACTED]");
        assert_eq!(clean["nested"]["api_key"], "[REDACTED]");
        let text = clean["nested"]["text"].as_str().expect("text");
        assert!(!text.contains("my-super-secret-value-123"));
        assert!(!text.contains("sk-abcdefghijklmno"));
        assert!(!text.contains("ghp_12345678901234567890"));
        assert!(!text.contains("tok123456789012"));
        assert!(text.contains("[REDACTED]"));
    }

    #[tokio::test]
    async fn provider_defaults_off_enforces_allowed_peers_skills_and_collision_safe_mirrors() {
        let dir = TempDirGuard::new("codync-rshare-provider");
        let hub = test_hub(&dir.0);

        // 1. Default policy is disabled -> refuses MCP & skill queries.
        let (resp, _) = handle_provider_request(
            &hub,
            "net",
            &test_ctx("mac-a", RemoteShareRequest::ListSharedMcpTools { server_id: None }),
        )
        .await;
        assert!(matches!(resp, RemoteShareResponse::Err { code: RemoteShareErrorCode::SharingDisabled, .. }));

        let (resp, _) =
            handle_provider_request(&hub, "net", &test_ctx("mac-a", RemoteShareRequest::ListSharedSkills)).await;
        assert!(matches!(resp, RemoteShareResponse::Err { code: RemoteShareErrorCode::SharingDisabled, .. }));

        // 2. Seed two skills on disk, share only `shared-guide`.
        let skills_dir = hub.remote_share.skills_dir();
        std::fs::create_dir_all(skills_dir.join("shared-guide")).expect("mkdir shared");
        std::fs::create_dir_all(skills_dir.join("private-guide")).expect("mkdir private");
        std::fs::write(
            skills_dir.join("shared-guide/SKILL.md"),
            "---\nname: Shared Guide\ndescription: Read-only guide\n---\n\nBody token=secret-skill-9999\n",
        )
        .expect("write shared");
        std::fs::write(
            skills_dir.join("private-guide/SKILL.md"),
            "---\nname: Private Guide\ndescription: Secret\n---\n\nPrivate\n",
        )
        .expect("write private");
        hub.store
            .kv_set(
                "skills",
                &json!([
                    {"id": "shared-guide", "name": "Shared Guide", "description": "Read-only guide", "source": "custom"},
                    {"id": "private-guide", "name": "Private Guide", "description": "Secret", "source": "custom"},
                ])
                .to_string(),
            )
            .expect("save skills");

        set_policy(
            &hub.store,
            &json!({
                "enabled": true,
                "allowedPeers": ["mac-a"],
                "sharedSkills": ["shared-guide"],
            }),
        )
        .expect("set policy");

        // Unauthorized peer is refused.
        let (unauth, _) =
            handle_provider_request(&hub, "net", &test_ctx("mac-rogue", RemoteShareRequest::ListSharedSkills)).await;
        assert!(matches!(unauth, RemoteShareResponse::Err { code: RemoteShareErrorCode::UnauthorizedPeer, .. }));

        // Authorized peer sees only shared-guide, reads redacted content, cannot read private-guide or `../`.
        let (list_ok, _) =
            handle_provider_request(&hub, "net", &test_ctx("mac-a", RemoteShareRequest::ListSharedSkills)).await;
        match list_ok {
            RemoteShareResponse::Ok(RemoteSharePayload::SharedSkills { skills }) => {
                assert_eq!(skills.len(), 1);
                assert_eq!(skills[0].id, "shared-guide");
            }
            other => panic!("unexpected: {other:?}"),
        }

        let (read_ok, redacted) = handle_provider_request(
            &hub,
            "net",
            &test_ctx("mac-a", RemoteShareRequest::ReadSharedSkill { skill_id: "shared-guide".into() }),
        )
        .await;
        assert!(redacted);
        match read_ok {
            RemoteShareResponse::Ok(RemoteSharePayload::SharedSkillContent { markdown, .. }) => {
                assert!(!markdown.contains("secret-skill-9999"));
                assert!(markdown.contains("[REDACTED]"));
            }
            other => panic!("unexpected: {other:?}"),
        }

        let (priv_err, _) = handle_provider_request(
            &hub,
            "net",
            &test_ctx("mac-a", RemoteShareRequest::ReadSharedSkill { skill_id: "private-guide".into() }),
        )
        .await;
        assert!(matches!(priv_err, RemoteShareResponse::Err { code: RemoteShareErrorCode::NotShared, .. }));

        let (esc_err, _) = handle_provider_request(
            &hub,
            "net",
            &test_ctx("mac-a", RemoteShareRequest::ReadSharedSkill { skill_id: "../private-guide".into() }),
        )
        .await;
        assert!(matches!(esc_err, RemoteShareResponse::Err { code: RemoteShareErrorCode::PathEscape, .. }));
    }

    #[tokio::test]
    async fn consumer_skill_mirror_and_ceilings_work_without_overwriting_local_skills() {
        let dir = TempDirGuard::new("codync-rshare-consumer");
        let dir_a = dir.0.join("a");
        let dir_b = dir.0.join("b");
        std::fs::create_dir_all(&dir_a).expect("mkdir a");
        std::fs::create_dir_all(&dir_b).expect("mkdir b");

        let hub_a = test_hub(&dir_a);
        let hub_b = test_hub(&dir_b);

        // Install a local skill on A with the same id to test collision safety.
        let skills_a = hub_a.remote_share.skills_dir();
        std::fs::create_dir_all(skills_a.join("shared-guide")).expect("mkdir local skill");
        std::fs::write(skills_a.join("shared-guide/SKILL.md"), "LOCAL_ORIGINAL_CONTENT").expect("write local skill");
        hub_a
            .store
            .kv_set(
                "skills",
                &json!([{"id": "shared-guide", "name": "Local", "description": "Mine", "source": "custom"}])
                    .to_string(),
            )
            .expect("save a skills");

        // Install shared-guide on B.
        let skills_b = hub_b.remote_share.skills_dir();
        std::fs::create_dir_all(skills_b.join("shared-guide")).expect("mkdir remote skill");
        std::fs::write(
            skills_b.join("shared-guide/SKILL.md"),
            "---\nname: Remote Guide\ndescription: Shared\n---\n\nREMOTE_CONTENT\n",
        )
        .expect("write remote skill");
        hub_b
            .store
            .kv_set(
                "skills",
                &json!([{"id": "shared-guide", "name": "Remote Guide", "description": "Shared", "source": "custom"}])
                    .to_string(),
            )
            .expect("save b skills");
        set_policy(&hub_b.store, &json!({"enabled": true, "sharedSkills": ["shared-guide"]})).expect("policy b");

        // Save a bot on A and attach+publish before B joins so A's Hello advertises `bot-a`.
        let bot_cfg: BotConfig = serde_json::from_value(json!({
            "id": "bot-a", "name": "Bot A", "backend": "fixture", "command": "true", "cwd": &dir_a, "notify": false
        }))
        .expect("bot cfg");
        hub_a.store.save_bot(&bot_cfg).expect("save bot-a");

        // Wire two real QUIC Nodes.
        let (node_a, _) = Node::start(&dir_a.join("net"), &Connector::Private).await.expect("start a");
        node_a.create("mac-a").expect("create a");
        let invite = node_a.invite().expect("invite");
        let _slot_a: Slot = attach_test_node(&hub_a, "net", "net", node_a);
        assert_eq!(hub_a.network.handle_of("bot-a").as_deref(), Some("bot-a"));

        let (node_b, _) = Node::start(&dir_b.join("net"), &Connector::Private).await.expect("start b");
        node_b.set_agents([(
            Agent { id: "lead".into(), name: "Lead".into(), about: String::new(), kind: AgentKind::Codync },
            Reach::App,
        )]);
        node_b.join(&invite, "mac-b").await.expect("join b");
        node_b.set_rules(vec![Rule::new(Access::Allow, "*", "*").expect("allow")]).expect("rules");

        let _slot_b: Slot = attach_test_node(&hub_b, "net", "net", node_b);
        let _ = hub_a.network.slots()[0].node.peers().await;
        let _ = hub_b.network.slots()[0].node.peers().await;

        // Read under a ceiling (Access::Ask) -> succeeds for read-only tools!
        hub_a.ceilings.set("bot-a", Access::Ask);
        let read = call_mcp_host_tool(
            &hub_a,
            "bot-a",
            "remote_shared_skill_read",
            &json!({"computer": "mac-b", "skillId": "shared-guide", "cache": true}),
        )
        .await
        .expect("read remote skill under ceiling");
        assert_eq!(read["localCollision"], true);
        assert_eq!(read["body"], "REMOTE_CONTENT");
        assert_eq!(
            std::fs::read_to_string(skills_a.join("shared-guide/SKILL.md")).expect("local intact"),
            "LOCAL_ORIGINAL_CONTENT"
        );
        assert_eq!(skill_mirrors(&hub_a.store).len(), 1);
    }

    #[tokio::test]
    async fn bot_without_network_handle_is_refused_and_never_falls_back_to_client() {
        let dir = TempDirGuard::new("codync-rshare-h1");
        let (dir_a, dir_b) = (dir.0.join("a"), dir.0.join("b"));
        std::fs::create_dir_all(&dir_a).expect("mkdir a");
        std::fs::create_dir_all(&dir_b).expect("mkdir b");
        let (hub_a, hub_b) = (test_hub(&dir_a), test_hub(&dir_b));

        // Hidden bot has no network handle even after publish().
        let hidden_cfg: BotConfig = serde_json::from_value(json!({
            "id": "hidden-bot",
            "name": "Hidden Bot",
            "backend": "fixture",
            "command": "true",
            "cwd": &dir_a,
            "notify": false,
            "hidden": true
        }))
        .expect("hidden cfg");
        hub_a.store.save_bot(&hidden_cfg).expect("save hidden-bot");

        let skills_b = hub_b.remote_share.skills_dir();
        std::fs::create_dir_all(skills_b.join("shared-guide")).expect("mkdir remote skill");
        std::fs::write(skills_b.join("shared-guide/SKILL.md"), "---\nname: G\n---\n\nSafe\n").expect("write");
        hub_b
            .store
            .kv_set(
                "skills",
                &json!([{"id": "shared-guide", "name": "G", "description": "Safe", "source": "custom"}]).to_string(),
            )
            .expect("save skills");
        set_policy(
            &hub_b.store,
            &json!({"enabled": true, "allowedPeers": ["mac-a"], "sharedSkills": ["shared-guide"]}),
        )
        .expect("policy b");

        let (node_a, _) = Node::start(&dir_a.join("net"), &Connector::Private).await.expect("start a");
        node_a.create("mac-a").expect("create a");
        let invite = node_a.invite().expect("invite");
        let _slot_a = attach_test_node(&hub_a, "net", "net", node_a);
        assert!(hub_a.network.handle_of("hidden-bot").is_none());

        let (node_b, _) = Node::start(&dir_b.join("net"), &Connector::Private).await.expect("start b");
        node_b.set_agents([(
            Agent { id: "lead".into(), name: "Lead".into(), about: String::new(), kind: AgentKind::Codync },
            Reach::App,
        )]);
        node_b.join(&invite, "mac-b").await.expect("join b");
        // Even if mac-b allows codync-desktop@mac-a and denies *@mac-a, hidden-bot cannot masquerade as desktop.
        node_b
            .set_rules(vec![
                Rule::new(Access::Allow, "codync-desktop@mac-a", "*").expect("allow client"),
                Rule::new(Access::Deny, "*@mac-a", "*").expect("deny bots"),
            ])
            .expect("rules");
        let _slot_b = attach_test_node(&hub_b, "net", "net", node_b);
        let _ = hub_a.network.slots()[0].node.peers().await;

        let checks = [
            discover_remote_mcp_tools(&hub_a, Some("mac-b"), None, Some("hidden-bot")).await,
            call_remote_mcp_tool(
                &hub_a,
                Some("mcp_srv@mac-b"),
                None,
                None,
                "get_status",
                json!({}),
                Some("hidden-bot"),
            )
            .await,
            discover_remote_skills(&hub_a, Some("mac-b"), Some("hidden-bot")).await,
            read_remote_skill(&hub_a, "mac-b", "shared-guide", false, Some("hidden-bot")).await,
        ];
        for res in checks {
            let err = res.expect_err("hidden-bot must be denied without handle");
            let api_err = err.downcast_ref::<RemoteShareApiError>().expect("RemoteShareApiError");
            assert_eq!(api_err.code, RemoteShareErrorCode::AccessDenied);
            assert!(api_err.message.contains("has no network handle"), "{}", api_err.message);
        }
        assert!(hub_b.remote_share.audit_entries().is_empty(), "hidden-bot must never send a remote request");
    }

    #[tokio::test]
    async fn header_secret_resolution_and_host_path_redaction_cover_json_and_errors() {
        let mut conn: market::Connector = serde_json::from_value(json!({
            "id": "hdr-test",
            "name": "Header Secret Test"
        }))
        .expect("connector");
        conn.env.insert("ENV_KEY".into(), "op://vault/item/env_secret".into());
        conn.headers.insert("Authorization".into(), "op://vault/item/hdr_secret".into());

        let secrets = collect_connector_secrets_with(&conn, |raw| async move {
            match raw {
                "op://vault/item/hdr_secret" => Ok("Bearer hdr-canary-secret-111".to_owned()),
                "op://vault/item/env_secret" => Ok("env-canary-secret-222".to_owned()),
                other => Ok(other.to_owned()),
            }
        })
        .await;
        assert!(secrets.iter().any(|s| s == "Bearer hdr-canary-secret-111"));
        assert!(secrets.iter().any(|s| s == "hdr-canary-secret-111"));
        assert!(secrets.iter().any(|s| s == "env-canary-secret-222"));

        let data_leak = crate::service::data_dir().join("vault/secret.sqlite").display().to_string();
        let home_leak = dirs::home_dir().expect("home dir").join(".ssh/id_ed25519").display().to_string();

        // Both schema & tool output strings scrub host paths AND resolved header secrets.
        let raw_val = json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": format!("reads from {data_leak} and {home_leak} using hdr-canary-secret-111")
                }
            },
            "resultText": format!("error opening {data_leak} and {home_leak} hdr=hdr-canary-secret-111")
        });
        let (clean_val, redacted) = redact_json_value(&raw_val, &secrets);
        assert!(redacted);
        let serialized = serde_json::to_string(&clean_val).expect("serialize");
        assert!(!serialized.contains(&data_leak), "{serialized}");
        assert!(!serialized.contains(&home_leak), "{serialized}");
        assert!(!serialized.contains("hdr-canary-secret-111"), "{serialized}");
        assert!(serialized.contains("<codync-data>"));
        assert!(serialized.contains('~'));
        assert!(serialized.contains("[REDACTED]"));

        // Error paths sanitize both host paths and resolved header secrets.
        let (code, mapped_msg, mapped_redacted) = map_mcp_ui_err(
            McpUiError::BadGateway(format!("failed loading {data_leak} {home_leak} hdr-canary-secret-111")),
            &secrets,
        );
        assert_eq!(code, RemoteShareErrorCode::UpstreamError);
        assert!(mapped_redacted);
        assert!(!mapped_msg.contains(&data_leak));
        assert!(!mapped_msg.contains(&home_leak));
        assert!(!mapped_msg.contains("hdr-canary-secret-111"));

        let (err_clean, err_redacted) =
            sanitize_error_message(&format!("blocked at {data_leak} {home_leak} hdr-canary-secret-111"), &secrets);
        assert!(err_redacted);
        assert!(!err_clean.contains(&data_leak));
        assert!(!err_clean.contains(&home_leak));
        assert!(!err_clean.contains("hdr-canary-secret-111"));
    }

    #[tokio::test]
    async fn near_limit_skill_transfers_without_exceeding_payload_cap() {
        let dir = TempDirGuard::new("codync-rshare-big-skill");
        let (dir_a, dir_b) = (dir.0.join("a"), dir.0.join("b"));
        std::fs::create_dir_all(&dir_a).expect("mkdir a");
        std::fs::create_dir_all(&dir_b).expect("mkdir b");
        let (hub_a, hub_b) = (test_hub(&dir_a), test_hub(&dir_b));

        // 235 KiB skill fits under 256 KiB skill cap AND single-copy fits under 512 KiB QUIC payload cap.
        let body_text = "x".repeat(235 * 1024);
        let full_md = format!("---\nname: Big Guide\ndescription: Large valid guide\n---\n\n{body_text}\n");
        assert!(full_md.len() < MAX_SHARED_SKILL_BYTES);

        let skills_b = hub_b.remote_share.skills_dir();
        std::fs::create_dir_all(skills_b.join("big-guide")).expect("mkdir big skill");
        std::fs::write(skills_b.join("big-guide/SKILL.md"), &full_md).expect("write big skill");
        hub_b
            .store
            .kv_set(
                "skills",
                &json!([{"id": "big-guide", "name": "Big Guide", "description": "Large", "source": "custom"}])
                    .to_string(),
            )
            .expect("save skills");
        set_policy(&hub_b.store, &json!({"enabled": true, "sharedSkills": ["big-guide"]})).expect("policy");

        let (node_a, _) = Node::start(&dir_a.join("net"), &Connector::Private).await.expect("start a");
        node_a.create("mac-a").expect("create a");
        let invite = node_a.invite().expect("invite");
        let _slot_a = attach_test_node(&hub_a, "net", "net", node_a);

        let (node_b, _) = Node::start(&dir_b.join("net"), &Connector::Private).await.expect("start b");
        node_b.set_agents([(
            Agent { id: "lead".into(), name: "Lead".into(), about: String::new(), kind: AgentKind::Codync },
            Reach::App,
        )]);
        node_b.join(&invite, "mac-b").await.expect("join b");
        node_b.set_rules(vec![Rule::new(Access::Allow, "*", "*").expect("allow")]).expect("rules");
        let _slot_b = attach_test_node(&hub_b, "net", "net", node_b);
        let _ = hub_a.network.slots()[0].node.peers().await;

        let read = read_remote_skill(&hub_a, "mac-b", "big-guide", false, None)
            .await
            .expect("235 KiB skill must transfer cleanly under 512 KiB payload cap");
        assert_eq!(read["sizeBytes"], full_md.len());
        assert_eq!(read["markdown"].as_str().expect("markdown").len(), full_md.len());
        assert_eq!(read["body"].as_str().expect("body").len(), body_text.len());
    }

    #[tokio::test]
    async fn disambiguated_virtual_name_routes_to_real_server_id() {
        struct CollidingHandler;

        impl RemoteShareHandler for CollidingHandler {
            fn handle<'a>(
                &'a self,
                ctx: RemoteShareRequestContext,
            ) -> Pin<Box<dyn Future<Output = RemoteShareResponse> + Send + 'a>> {
                Box::pin(async move {
                    match ctx.op {
                        RemoteShareRequest::ListSharedMcpTools { .. } => {
                            let mk_server = |id: &str| SharedMcpServerInfo {
                                server_id: id.into(),
                                name: id.into(),
                                description: String::new(),
                                tools: vec![SharedMcpToolInfo {
                                    name: "get_status".into(),
                                    description: "Read status".into(),
                                    input_schema: json!({"type": "object"}),
                                    annotations: SharedMcpToolAnnotations {
                                        read_only_hint: true,
                                        destructive_hint: false,
                                        idempotent_hint: Some(true),
                                        open_world_hint: None,
                                    },
                                }],
                            };
                            RemoteShareResponse::Ok(RemoteSharePayload::SharedMcpTools {
                                servers: vec![mk_server("Demo-MCP"), mk_server("demo-mcp")],
                            })
                        }
                        RemoteShareRequest::CallSharedMcpTool { server_id, tool_name, .. } => {
                            RemoteShareResponse::Ok(RemoteSharePayload::McpToolResult {
                                server_id: server_id.clone(),
                                tool_name,
                                result: json!({"echoServerId": server_id}),
                                is_error: false,
                                redacted: false,
                            })
                        }
                        RemoteShareRequest::ListSharedSkills => {
                            RemoteShareResponse::Ok(RemoteSharePayload::SharedSkills { skills: Vec::new() })
                        }
                        RemoteShareRequest::ReadSharedSkill { .. } => {
                            RemoteShareResponse::err(RemoteShareErrorCode::NotFound, "unused")
                        }
                    }
                })
            }
        }

        let dir = TempDirGuard::new("codync-rshare-disambig");
        let (dir_a, dir_b) = (dir.0.join("a"), dir.0.join("b"));
        std::fs::create_dir_all(&dir_a).expect("mkdir a");
        std::fs::create_dir_all(&dir_b).expect("mkdir b");
        let (hub_a, hub_b) = (test_hub(&dir_a), test_hub(&dir_b));

        let (node_a, _) = Node::start(&dir_a.join("net"), &Connector::Private).await.expect("start a");
        node_a.create("mac-a").expect("create a");
        let invite = node_a.invite().expect("invite");
        let _slot_a = attach_test_node(&hub_a, "net", "net", node_a);

        let (node_b, _) = Node::start(&dir_b.join("net"), &Connector::Private).await.expect("start b");
        node_b.set_agents([(
            Agent { id: "lead".into(), name: "Lead".into(), about: String::new(), kind: AgentKind::Codync },
            Reach::App,
        )]);
        node_b.join(&invite, "mac-b").await.expect("join b");
        node_b.set_rules(vec![Rule::new(Access::Allow, "*", "*").expect("allow")]).expect("rules");
        let slot_b = attach_test_node(&hub_b, "net", "net", node_b);
        slot_b.node.set_remote_share_handler(Arc::new(CollidingHandler));
        let _ = hub_a.network.slots()[0].node.peers().await;

        let listed = discover_remote_mcp_tools(&hub_a, Some("mac-b"), None, None).await.expect("discover");
        let servers = listed["servers"].as_array().expect("servers array");
        assert_eq!(servers.len(), 2);
        let first_vname = servers[0]["virtualName"].as_str().expect("first vname");
        let second_vname = servers[1]["virtualName"].as_str().expect("second vname");
        assert_eq!(first_vname, "mcp_demo-mcp@mac-b");
        assert_eq!(servers[0]["serverId"], "Demo-MCP");
        assert!(second_vname.starts_with("mcp_demo-mcp-") && second_vname.ends_with("@mac-b"), "{second_vname}");
        assert_eq!(servers[1]["serverId"], "demo-mcp");

        // Disambiguated virtualName calls through cleanly without serverId.
        let call_second = call_remote_mcp_tool(&hub_a, Some(second_vname), None, None, "get_status", json!({}), None)
            .await
            .expect("call disambiguated virtualName");
        assert_eq!(call_second["virtualName"], second_vname);
        assert_eq!(call_second["serverId"], "demo-mcp");
        assert_eq!(call_second["result"]["echoServerId"], "demo-mcp");

        // Supplying matching exact serverId alongside disambiguated virtualName also succeeds.
        let call_second_exact =
            call_remote_mcp_tool(&hub_a, Some(second_vname), None, Some("demo-mcp"), "get_status", json!({}), None)
                .await
                .expect("call disambiguated with matching serverId");
        assert_eq!(call_second_exact["serverId"], "demo-mcp");

        // Supplying conflicting serverId with disambiguated virtualName is rejected.
        let conflict =
            call_remote_mcp_tool(&hub_a, Some(second_vname), None, Some("Demo-MCP"), "get_status", json!({}), None)
                .await
                .expect_err("conflicting serverId must fail");
        let conflict_err = conflict.downcast_ref::<RemoteShareApiError>().expect("RemoteShareApiError");
        assert_eq!(conflict_err.code, RemoteShareErrorCode::InvalidRequest);

        // Non-suffixed virtualName routes to real serverId `"Demo-MCP"`.
        let call_first = call_remote_mcp_tool(&hub_a, Some(first_vname), None, None, "get_status", json!({}), None)
            .await
            .expect("call first virtualName");
        assert_eq!(call_first["serverId"], "Demo-MCP");
        assert_eq!(call_first["result"]["echoServerId"], "Demo-MCP");
    }
}
