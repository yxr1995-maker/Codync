//! Host RPC endpoints for sandboxed MCP App UI cards (`readMcpUiResource` and `callMcpToolFromUi`).
//!
//! Enforces strict `botId`/`serverId` binding, `ui://` URI validation, HTML MIME and size bounds,
//! `readOnlyHint` secondary confirmation tokens (single-use, TTL-bound, context-bound), concurrent
//! write locking, and zero credential leakage.

use super::devices::Caller;
use super::str_arg;
use crate::LockExt as _;
use crate::hub::Hub;
use crate::market::{self, Connector};
use crate::store::BotConfig;
use anyhow::Result;
use axum::http::StatusCode;
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::ops::ControlFlow;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};

/// Matches desktop `MCP_APP_MAX_UI_BYTES` (2 MiB), stricter than `pluginUiResource` (16 MiB).
pub const MAX_MCP_APP_UI_BYTES: usize = 2 * 1024 * 1024;
/// Transport cap for bounded JSON-RPC / SSE reads so JSON-escaped 2 MiB HTML fits while huge payloads abort early.
const MAX_MCP_RPC_BYTES: usize = 8 * 1024 * 1024;
/// Matches desktop `MCP_APP_DEFAULT_CONFIRM_SECONDS`.
const CONFIRMATION_TTL: Duration = Duration::from_mins(1);
const CONFIRMATION_TTL_SECS: u64 = 60;
const MAX_PENDING_CONFIRMATIONS: usize = 128;
const MAX_URI_LEN: usize = 1024;
const MAX_ID_LEN: usize = 128;
const MAX_TOOL_NAME_LEN: usize = 256;
const MAX_TOOL_LIST_PAGES: usize = 20;
const MAX_SHARED_TOOLS_PER_SERVER: usize = 256;
const MCP_CALL_TIMEOUT: Duration = Duration::from_secs(45);

#[derive(Debug)]
pub(crate) enum McpUiError {
    BadRequest(String),
    Forbidden(String),
    NotFound(String),
    PayloadTooLarge(String),
    BadGateway(String),
    GatewayTimeout(String),
}

impl std::fmt::Display for McpUiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadRequest(msg)
            | Self::Forbidden(msg)
            | Self::NotFound(msg)
            | Self::PayloadTooLarge(msg)
            | Self::BadGateway(msg)
            | Self::GatewayTimeout(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for McpUiError {}

pub(crate) fn error_status(err: &McpUiError) -> (StatusCode, String) {
    match err {
        McpUiError::BadRequest(msg) => (StatusCode::BAD_REQUEST, msg.clone()),
        McpUiError::Forbidden(msg) => (StatusCode::FORBIDDEN, msg.clone()),
        McpUiError::NotFound(msg) => (StatusCode::NOT_FOUND, msg.clone()),
        McpUiError::PayloadTooLarge(msg) => (StatusCode::PAYLOAD_TOO_LARGE, msg.clone()),
        McpUiError::BadGateway(msg) => (StatusCode::BAD_GATEWAY, msg.clone()),
        McpUiError::GatewayTimeout(msg) => (StatusCode::GATEWAY_TIMEOUT, msg.clone()),
    }
}

/// Ephemeral confirmation tokens and per-server write locks held on `Hub`.
#[derive(Default)]
pub struct McpUiState {
    confirmations: Mutex<ConfirmStore>,
    write_locks: Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>,
}

#[derive(Default)]
struct ConfirmStore {
    pending: HashMap<String, PendingConfirmation>,
}

struct PendingConfirmation {
    caller_key: String,
    bot_id: String,
    server_id: String,
    tool: String,
    args_digest: [u8; 32],
    resource_uri: String,
    computer_id: Option<String>,
    expires_at: Instant,
}

#[derive(Clone)]
struct ConfirmationBinding {
    caller_key: String,
    bot_id: String,
    server_id: String,
    tool: String,
    args_digest: [u8; 32],
    resource_uri: String,
    computer_id: Option<String>,
}

impl ConfirmationBinding {
    fn matches(&self, entry: &PendingConfirmation) -> bool {
        entry.caller_key == self.caller_key
            && entry.bot_id == self.bot_id
            && entry.server_id == self.server_id
            && entry.tool == self.tool
            && entry.args_digest == self.args_digest
            && entry.resource_uri == self.resource_uri
            && entry.computer_id == self.computer_id
    }
}

impl McpUiState {
    fn issue_confirmation(&self, binding: ConfirmationBinding, ttl: Duration) -> String {
        let now = Instant::now();
        let token = uuid::Uuid::new_v4().to_string();
        let mut store = self.confirmations.locked();
        store.pending.retain(|_, entry| entry.expires_at > now);
        while store.pending.len() >= MAX_PENDING_CONFIRMATIONS {
            if let Some(oldest_key) =
                store.pending.iter().min_by_key(|(_, entry)| entry.expires_at).map(|(k, _)| k.clone())
            {
                store.pending.remove(&oldest_key);
            } else {
                break;
            }
        }
        store.pending.insert(
            token.clone(),
            PendingConfirmation {
                caller_key: binding.caller_key,
                bot_id: binding.bot_id,
                server_id: binding.server_id,
                tool: binding.tool,
                args_digest: binding.args_digest,
                resource_uri: binding.resource_uri,
                computer_id: binding.computer_id,
                expires_at: now + ttl,
            },
        );
        token
    }

    /// Atomically validates and consumes a single-use confirmation token under the mutex.
    fn consume_confirmation(&self, token: &str, binding: &ConfirmationBinding) -> Result<(), McpUiError> {
        let now = Instant::now();
        let mut store = self.confirmations.locked();
        store.pending.retain(|_, entry| entry.expires_at > now);
        let Some(entry) = store.pending.get(token) else {
            return Err(McpUiError::Forbidden("tool confirmation token is missing, expired, or already used".into()));
        };
        if !binding.matches(entry) {
            return Err(McpUiError::Forbidden("tool confirmation token does not match this request".into()));
        }
        store.pending.remove(token);
        Ok(())
    }

    fn write_lock(&self, server_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut map = self.write_locks.locked();
        map.retain(|_, weak| weak.strong_count() > 0);
        if let Some(existing) = map.get(server_id).and_then(Weak::upgrade) {
            return existing;
        }
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        map.insert(server_id.to_owned(), Arc::downgrade(&lock));
        lock
    }
}

enum ResolvedServer {
    Connector { connector: Box<Connector>, bot_cwd: Option<String> },
    Plugin { plugin_id: String },
}

enum ToolCallOutcome {
    Executed(Value),
    ConfirmationRequired(Value),
}

pub(super) async fn call(hub: &Arc<Hub>, caller: &Caller, method: &str, b: Value) -> Result<ControlFlow<Value, Value>> {
    match method {
        "readMcpUiResource" => Ok(ControlFlow::Break(read_mcp_ui_resource(hub, &b).await?)),
        "callMcpToolFromUi" => Ok(ControlFlow::Break(call_mcp_tool_from_ui(hub, caller, &b).await?)),
        _ => Ok(ControlFlow::Continue(b)),
    }
}

async fn read_mcp_ui_resource(hub: &Arc<Hub>, b: &Value) -> Result<Value> {
    let server_id = validated_identifier(
        str_arg(b, "serverId").map_err(|e| McpUiError::BadRequest(e.to_string()))?,
        "serverId",
        true,
    )?;
    let uri = b
        .get("uri")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::Error::new(McpUiError::BadRequest("`uri` is required".into())))?;
    validate_mcp_ui_uri(uri)?;

    let bot_id = match b.get("botId") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => Some(validated_identifier(raw, "botId", false)?),
        Some(_) => return Err(McpUiError::BadRequest("`botId` must be a string".into()).into()),
    };

    let target = authorize_target(hub, server_id, bot_id, uri).await?;
    let raw = match target {
        ResolvedServer::Connector { connector, bot_cwd } => {
            read_connector_ui_resource(hub, &connector, bot_cwd.as_deref(), uri).await?
        }
        ResolvedServer::Plugin { .. } => {
            let asset = hub.plugins.read_ui_resource(hub, uri).await?;
            if asset.bytes.len() > MAX_MCP_APP_UI_BYTES {
                return Err(McpUiError::PayloadTooLarge(format!(
                    "MCP UI resource exceeds maximum size ({MAX_MCP_APP_UI_BYTES} bytes)"
                ))
                .into());
            }
            let mime = if Path::new(uri).extension().is_some_and(|ext| ext.eq_ignore_ascii_case("html")) {
                "text/html;profile=mcp-app"
            } else {
                asset.content_type
            };
            let text = String::from_utf8(asset.bytes)
                .map_err(|_| McpUiError::BadRequest("plugin UI resource is not valid UTF-8".into()))?;
            json!({
                "contents": [{
                    "uri": uri,
                    "mimeType": mime,
                    "text": text,
                }]
            })
        }
    };

    Ok(extract_ui_resource_contents(uri, &raw)?)
}

async fn call_mcp_tool_from_ui(hub: &Arc<Hub>, caller: &Caller, b: &Value) -> Result<Value> {
    let server_id = validated_identifier(
        str_arg(b, "serverId").map_err(|e| McpUiError::BadRequest(e.to_string()))?,
        "serverId",
        true,
    )?;
    let tool = validated_tool_name(str_arg(b, "tool").map_err(|e| McpUiError::BadRequest(e.to_string()))?)?;

    let arguments = match b.get("arguments") {
        None | Some(Value::Null) => Value::Object(Map::new()),
        Some(Value::Object(_)) => b["arguments"].clone(),
        Some(_) => return Err(McpUiError::BadRequest("`arguments` must be an object".into()).into()),
    };

    let confirmation_id = match b.get("confirmationId") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.len() > MAX_ID_LEN || trimmed != raw || raw.chars().any(char::is_control) {
                return Err(McpUiError::BadRequest("invalid `confirmationId`".into()).into());
            }
            Some(trimmed.to_owned())
        }
        Some(_) => return Err(McpUiError::BadRequest("`confirmationId` must be a string or null".into()).into()),
    };

    let origin = b
        .get("origin")
        .and_then(Value::as_object)
        .ok_or_else(|| anyhow::Error::new(McpUiError::BadRequest("`origin` object is required".into())))?;
    let bot_id = origin
        .get("botId")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::Error::new(McpUiError::BadRequest("`origin.botId` is required".into())))?;
    let bot_id = validated_identifier(bot_id, "origin.botId", false)?;
    if let Some(top_bot_id) = b.get("botId").and_then(Value::as_str)
        && top_bot_id != bot_id
    {
        return Err(McpUiError::BadRequest("`botId` does not match `origin.botId`".into()).into());
    }

    let resource_uri = origin
        .get("resourceUri")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::Error::new(McpUiError::BadRequest("`origin.resourceUri` is required".into())))?;
    validate_mcp_ui_uri(resource_uri)?;

    let computer_id = match origin.get("computerId") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => Some(validated_identifier(raw, "origin.computerId", false)?.to_owned()),
        Some(_) => return Err(McpUiError::BadRequest("`origin.computerId` must be a string".into()).into()),
    };

    let target = authorize_target(hub, server_id, Some(bot_id), resource_uri).await?;
    let binding = ConfirmationBinding {
        caller_key: caller.device_key().to_owned(),
        bot_id: bot_id.to_owned(),
        server_id: server_id.to_owned(),
        tool: tool.to_owned(),
        args_digest: canonical_json_hash(&arguments),
        resource_uri: resource_uri.to_owned(),
        computer_id,
    };

    if let Some(token) = confirmation_id.as_deref() {
        hub.mcp_ui.consume_confirmation(token, &binding)?;
    }

    // Hold the per-server write lock whenever a confirmed non-readonly operation runs.
    let write_lock = if confirmation_id.is_some() { Some(hub.mcp_ui.write_lock(server_id)) } else { None };
    let _write_guard = match &write_lock {
        Some(lock) => Some(lock.lock().await),
        None => None,
    };

    let outcome = match target {
        ResolvedServer::Connector { connector, bot_cwd } => {
            call_connector_tool(
                hub,
                &connector,
                bot_cwd.as_deref(),
                tool,
                &arguments,
                confirmation_id.is_some(),
                &binding,
            )
            .await?
        }
        ResolvedServer::Plugin { plugin_id } => {
            if !hub.plugins.plugin_has_tool(&hub.store, &plugin_id, tool) {
                return Err(McpUiError::NotFound(format!("tool `{tool}` was not found on `{server_id}`")).into());
            }
            // Plugin manifests do not declare `readOnlyHint`, so every plugin UI tool call requires confirmation.
            if confirmation_id.is_none() {
                let token = hub.mcp_ui.issue_confirmation(binding, CONFIRMATION_TTL);
                ToolCallOutcome::ConfirmationRequired(confirmation_payload(server_id, tool, &token))
            } else {
                let result = hub.plugins.call_mcp_tool_for_plugin(hub, &plugin_id, bot_id, tool, &arguments).await?;
                ToolCallOutcome::Executed(result)
            }
        }
    };

    Ok(match outcome {
        ToolCallOutcome::Executed(result) | ToolCallOutcome::ConfirmationRequired(result) => result,
    })
}

fn confirmation_payload(server_id: &str, tool: &str, token: &str) -> Value {
    json!({
        "confirmationRequired": true,
        "confirmationId": token,
        "serverId": server_id,
        "tool": tool,
        "expiresInSec": CONFIRMATION_TTL_SECS,
    })
}

fn validated_identifier<'a>(raw: &'a str, field: &str, reject_slash: bool) -> Result<&'a str, McpUiError> {
    if raw.is_empty() || raw.len() > MAX_ID_LEN || raw.trim() != raw {
        return Err(McpUiError::BadRequest(format!("invalid `{field}`")));
    }
    if raw.chars().any(char::is_control) || raw.contains(['\\', '\0']) || raw.contains("..") {
        return Err(McpUiError::BadRequest(format!("invalid `{field}`")));
    }
    if reject_slash && raw.contains('/') {
        return Err(McpUiError::BadRequest(format!("invalid `{field}`")));
    }
    Ok(raw)
}

fn validated_tool_name(raw: &str) -> Result<&str, McpUiError> {
    if raw.is_empty() || raw.len() > MAX_TOOL_NAME_LEN || raw.trim() != raw {
        return Err(McpUiError::BadRequest("invalid `tool`".into()));
    }
    if raw.chars().any(char::is_control) || raw.contains('\0') {
        return Err(McpUiError::BadRequest("invalid `tool`".into()));
    }
    Ok(raw)
}

/// Validates a `ui://` resource URI strictly before sending to any MCP server.
pub(crate) fn validate_mcp_ui_uri(uri: &str) -> Result<(), McpUiError> {
    if uri.is_empty() || uri.len() > MAX_URI_LEN || uri.trim() != uri {
        return Err(McpUiError::BadRequest("invalid `ui://` resource URI".into()));
    }
    if !uri.starts_with("ui://") {
        return Err(McpUiError::BadRequest("MCP UI resource URI must use the `ui://` scheme".into()));
    }
    if uri.chars().any(char::is_control) || uri.contains(['\\', '\0', '#']) || uri.contains("..") {
        return Err(McpUiError::BadRequest("invalid `ui://` resource URI".into()));
    }
    let lower = uri.to_ascii_lowercase();
    if lower.contains("%2e") || lower.contains("%5c") || lower.contains("%00") {
        return Err(McpUiError::BadRequest("invalid `ui://` resource URI".into()));
    }
    let parsed = url::Url::parse(uri).map_err(|_| McpUiError::BadRequest("invalid `ui://` resource URI".into()))?;
    if parsed.scheme() != "ui"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.fragment().is_some()
    {
        return Err(McpUiError::BadRequest("invalid `ui://` resource URI".into()));
    }
    let Some(host) = parsed.host_str() else {
        return Err(McpUiError::BadRequest("`ui://` resource URI needs a host".into()));
    };
    if host.is_empty() || host.contains("..") {
        return Err(McpUiError::BadRequest("invalid `ui://` resource URI".into()));
    }
    if parsed.path().split('/').any(|seg| matches!(seg, "." | "..")) {
        return Err(McpUiError::BadRequest("invalid `ui://` resource URI".into()));
    }
    Ok(())
}

async fn authorize_target(hub: &Arc<Hub>, server_id: &str, bot_id: Option<&str>, uri: &str) -> Result<ResolvedServer> {
    let bot_cfg = if let Some(bid) = bot_id {
        let row = hub
            .store
            .bot(bid)?
            .filter(|r| !r.deleted)
            .ok_or_else(|| McpUiError::Forbidden("unknown or deleted bot".into()))?;
        if !bot_may_use_mcp_ui(&row.config) {
            return Err(McpUiError::Forbidden("conversation is not permitted to use MCP App servers".into()).into());
        }
        if let Some(owner_id) = row.config.thread_of.as_deref() {
            let owner = hub
                .store
                .bot(owner_id)?
                .filter(|r| !r.deleted)
                .ok_or_else(|| McpUiError::Forbidden("thread owner bot is unavailable".into()))?;
            if !bot_may_use_mcp_ui(&owner.config) {
                return Err(McpUiError::Forbidden("conversation is not permitted to use MCP App servers".into()).into());
            }
            Some((row.config, Some(owner.config)))
        } else {
            Some((row.config, None))
        }
    } else {
        None
    };

    let connectors = if market::connectors_saved(&hub.store)? {
        market::vault::unlock(Arc::clone(hub)).await?;
        market::connectors(&hub.store)?
    } else {
        Vec::new()
    };

    if let Some(connector) = connectors.into_iter().find(|c| c.id == server_id) {
        if connector.oauth.as_ref().is_some_and(|o| !o.signed_in()) {
            return Err(McpUiError::Forbidden(format!("MCP server `{server_id}` requires sign-in")).into());
        }
        let bot_cwd = if let Some((cfg, owner)) = &bot_cfg {
            let allowed = cfg.connectors.iter().any(|id| id == server_id)
                && owner.as_ref().is_none_or(|o| o.connectors.iter().any(|id| id == server_id));
            if !allowed {
                return Err(McpUiError::Forbidden(format!("bot is not authorized for MCP server `{server_id}`")).into());
            }
            Some(cfg.cwd.clone())
        } else {
            let active_bots = hub.store.bots()?;
            let any_enabled = active_bots.iter().any(|row| {
                !row.deleted
                    && bot_may_use_mcp_ui(&row.config)
                    && row.config.connectors.iter().any(|id| id == server_id)
            });
            if !any_enabled {
                return Err(McpUiError::Forbidden(format!("MCP server `{server_id}` is not enabled")).into());
            }
            active_bots
                .into_iter()
                .find(|row| {
                    !row.deleted
                        && bot_may_use_mcp_ui(&row.config)
                        && row.config.connectors.iter().any(|id| id == server_id)
                        && Path::new(&row.config.cwd).is_dir()
                })
                .map(|row| row.config.cwd)
        };
        return Ok(ResolvedServer::Connector { connector: Box::new(connector), bot_cwd });
    }

    let plugin_id = if server_id == "plugins" {
        crate::plugins::manifest::validate_ui_uri(uri).map_err(|e| McpUiError::BadRequest(format!("{e:#}")))?;
        let Some((id, _)) = uri.trim_start_matches("ui://").split_once('/') else {
            return Err(McpUiError::BadRequest("invalid plugin UI resource URI".into()).into());
        };
        id.to_owned()
    } else {
        let valid_plugin = crate::plugins::manifest::validate_plugin_id(server_id).is_ok()
            && hub.plugins.is_enabled_and_verified(&hub.store, server_id);
        if !valid_plugin {
            return Err(McpUiError::NotFound(format!("MCP server `{server_id}` was not found")).into());
        }
        crate::plugins::manifest::validate_ui_uri(uri).map_err(|e| McpUiError::BadRequest(format!("{e:#}")))?;
        let Some((uri_plugin_id, _)) = uri.trim_start_matches("ui://").split_once('/') else {
            return Err(McpUiError::BadRequest("invalid plugin UI resource URI".into()).into());
        };
        if uri_plugin_id != server_id {
            return Err(McpUiError::Forbidden("UI resource URI does not belong to this plugin server".into()).into());
        }
        server_id.to_owned()
    };

    if !hub.plugins.is_enabled_and_verified(&hub.store, &plugin_id) {
        return Err(McpUiError::Forbidden(format!("plugin `{plugin_id}` is not enabled")).into());
    }

    Ok(ResolvedServer::Plugin { plugin_id })
}

fn bot_may_use_mcp_ui(cfg: &BotConfig) -> bool {
    !cfg.is_group() && !cfg.plain && !cfg.plan
}

fn canonical_json_hash(value: &Value) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hash_canonical_value(&mut hasher, value);
    hasher.finalize().into()
}

fn hash_canonical_value(hasher: &mut Sha256, value: &Value) {
    match value {
        Value::Null => hasher.update(b"N"),
        Value::Bool(true) => hasher.update(b"T"),
        Value::Bool(false) => hasher.update(b"F"),
        Value::Number(num) => {
            hasher.update(b"n");
            let s = num.to_string();
            hasher.update(s.len().to_le_bytes());
            hasher.update(s.as_bytes());
        }
        Value::String(s) => {
            hasher.update(b"s");
            hasher.update(s.len().to_le_bytes());
            hasher.update(s.as_bytes());
        }
        Value::Array(items) => {
            hasher.update(b"a");
            hasher.update(items.len().to_le_bytes());
            for item in items {
                hash_canonical_value(hasher, item);
            }
        }
        Value::Object(map) => {
            hasher.update(b"o");
            let sorted: BTreeMap<&str, &Value> = map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            hasher.update(sorted.len().to_le_bytes());
            for (k, v) in sorted {
                hasher.update(k.len().to_le_bytes());
                hasher.update(k.as_bytes());
                hash_canonical_value(hasher, v);
            }
        }
    }
}

fn normalize_ui_mime_type(raw: &str) -> Option<&'static str> {
    let mut parts = raw.split(';');
    let base = parts.next()?.trim().to_ascii_lowercase();
    let normalized = match base.as_str() {
        "text/html" => "text/html",
        "text/html+mcp" => "text/html+mcp",
        _ => return None,
    };
    for param in parts {
        let param = param.trim();
        if param.is_empty() {
            continue;
        }
        let (key, val) = param.split_once('=')?;
        let key = key.trim().to_ascii_lowercase();
        let val = val.trim().trim_matches('"').to_ascii_lowercase();
        match key.as_str() {
            "charset" if val == "utf-8" || val == "utf8" => {}
            "profile" if val == "mcp-app" => {}
            _ => return None,
        }
    }
    Some(normalized)
}

fn extract_ui_resource_contents(requested_uri: &str, raw_result: &Value) -> Result<Value, McpUiError> {
    let contents = raw_result
        .get("contents")
        .and_then(Value::as_array)
        .filter(|items| !items.is_empty())
        .ok_or_else(|| McpUiError::NotFound("MCP UI resource returned empty contents".into()))?;

    let mut saw_bad_mime = false;
    let mut saw_blob = false;

    for entry in contents {
        let Some(obj) = entry.as_object() else { continue };
        let Some(mime_raw) = obj.get("mimeType").and_then(Value::as_str) else {
            continue;
        };
        let Some(mime) = normalize_ui_mime_type(mime_raw) else {
            saw_bad_mime = true;
            continue;
        };
        if let Some(text) = obj.get("text").and_then(Value::as_str) {
            if text.len() > MAX_MCP_APP_UI_BYTES {
                return Err(McpUiError::PayloadTooLarge(format!(
                    "MCP UI resource exceeds maximum size ({MAX_MCP_APP_UI_BYTES} bytes)"
                )));
            }
            if text.trim().is_empty() {
                continue;
            }
            let entry_uri = match obj.get("uri").and_then(Value::as_str) {
                Some(returned) => {
                    validate_mcp_ui_uri(returned)?;
                    returned
                }
                None => requested_uri,
            };
            return Ok(json!({
                "contents": [{
                    "uri": entry_uri,
                    "mimeType": mime,
                    "text": text,
                }]
            }));
        }
        if obj.contains_key("blob") {
            saw_blob = true;
        }
    }

    if saw_bad_mime {
        Err(McpUiError::BadRequest("unsupported MCP UI resource MIME type".into()))
    } else if saw_blob {
        Err(McpUiError::BadRequest("binary MCP UI resources are not supported".into()))
    } else {
        Err(McpUiError::NotFound("MCP UI resource returned no HTML content".into()))
    }
}

fn tool_is_read_only(tool_def: &Value) -> bool {
    tool_def.get("annotations").and_then(|a| a.get("readOnlyHint")).and_then(Value::as_bool) == Some(true)
}

async fn read_connector_ui_resource(
    hub: &Arc<Hub>,
    connector: &Connector,
    bot_cwd: Option<&str>,
    uri: &str,
) -> Result<Value> {
    if connector.command.is_some() {
        let mut session = LocalMcpSession::spawn(hub, connector, bot_cwd).await?;
        let res = tokio::time::timeout(MCP_CALL_TIMEOUT, async {
            session.initialize().await?;
            session.request("resources/read", json!({ "uri": uri })).await
        })
        .await;
        session.shutdown().await;
        return match res {
            Ok(inner) => Ok(inner?),
            Err(_) => Err(McpUiError::GatewayTimeout("local MCP server timed out".into()).into()),
        };
    }

    if connector.url.is_some() {
        return Ok(remote_session_read_resource(hub, connector, uri).await?);
    }

    Err(McpUiError::BadRequest(format!("MCP server `{}` has no command or URL", connector.id)).into())
}

async fn call_connector_tool(
    hub: &Arc<Hub>,
    connector: &Connector,
    bot_cwd: Option<&str>,
    tool_name: &str,
    arguments: &Value,
    has_valid_confirmation: bool,
    binding: &ConfirmationBinding,
) -> Result<ToolCallOutcome> {
    if connector.command.is_some() {
        let mut session = LocalMcpSession::spawn(hub, connector, bot_cwd).await?;
        let res: std::result::Result<std::result::Result<ToolCallOutcome, McpUiError>, _> =
            tokio::time::timeout(MCP_CALL_TIMEOUT, async {
                session.initialize().await?;
                let tool_def = session.find_tool(tool_name).await?;
                let read_only = tool_is_read_only(&tool_def);
                if !read_only && !has_valid_confirmation {
                    let token = hub.mcp_ui.issue_confirmation(binding.clone(), CONFIRMATION_TTL);
                    return Ok(ToolCallOutcome::ConfirmationRequired(confirmation_payload(
                        &connector.id,
                        tool_name,
                        &token,
                    )));
                }
                let result =
                    session.request("tools/call", json!({ "name": tool_name, "arguments": arguments })).await?;
                Ok(ToolCallOutcome::Executed(result))
            })
            .await;
        session.shutdown().await;
        return match res {
            Ok(Ok(outcome)) => Ok(outcome),
            Ok(Err(err)) => Err(err.into()),
            Err(_) => Err(McpUiError::GatewayTimeout("local MCP server timed out".into()).into()),
        };
    }

    if connector.url.is_some() {
        return Ok(
            remote_session_call_tool(hub, connector, tool_name, arguments, has_valid_confirmation, binding).await?
        );
    }

    Err(McpUiError::BadRequest(format!("MCP server `{}` has no command or URL", connector.id)).into())
}

/// Lists tools exposed by a connector for cross-machine read-only sharing (never runs tools).
pub(crate) async fn list_connector_tools_for_share(
    hub: &Arc<Hub>,
    connector: &Connector,
    timeout: Duration,
) -> Result<Vec<Value>, McpUiError> {
    if connector.command.is_some() {
        let mut session = LocalMcpSession::spawn(hub, connector, None).await?;
        let res = tokio::time::timeout(timeout, async {
            session.initialize().await?;
            session.list_all_tools().await
        })
        .await;
        session.shutdown().await;
        return match res {
            Ok(inner) => inner,
            Err(_) => Err(McpUiError::GatewayTimeout("local MCP server timed out".into())),
        };
    }

    if connector.url.is_some() {
        return tokio::time::timeout(timeout, async {
            for stale in [false, true] {
                let target = resolve_remote_target(hub, connector, stale).await?;
                let mut session: Option<String> = None;
                let mut next_id = 1i64;
                match remote_init(&target, &mut session, &mut next_id).await? {
                    RemoteInit::Ready => match remote_list_all_tools(&target, session.as_deref(), &mut next_id).await {
                        Ok(tools) => return Ok(tools),
                        Err(RemoteFindError::Unauthorized) if target.oauth && !stale => {}
                        Err(RemoteFindError::Unauthorized) => return Err(unauthorized_remote_err()),
                        Err(RemoteFindError::Other(err)) => return Err(err),
                    },
                    RemoteInit::Unauthorized if target.oauth && !stale => {}
                    RemoteInit::Unauthorized => return Err(unauthorized_remote_err()),
                    RemoteInit::LegacySse => {
                        let mut legacy = LegacySseSession::open(&target).await?;
                        legacy.initialize().await?;
                        return legacy.list_all_tools().await;
                    }
                }
            }
            Err(unauthorized_remote_err())
        })
        .await
        .map_err(|_| McpUiError::GatewayTimeout("remote MCP server timed out".into()))?;
    }

    Err(McpUiError::BadRequest(format!("MCP server `{}` has no command or URL", connector.id)))
}

/// Executes a connector tool only after `verify_read_only` approves its `tools/list` definition in the same session.
pub(crate) async fn call_connector_read_only_tool_for_share<F>(
    hub: &Arc<Hub>,
    connector: &Connector,
    tool_name: &str,
    arguments: &Value,
    timeout: Duration,
    verify_read_only: F,
) -> Result<Value, McpUiError>
where
    F: Fn(&Value) -> Result<(), McpUiError>,
{
    if connector.command.is_some() {
        let mut session = LocalMcpSession::spawn(hub, connector, None).await?;
        let res = tokio::time::timeout(timeout, async {
            session.initialize().await?;
            let tool_def = session.find_tool(tool_name).await?;
            verify_read_only(&tool_def)?;
            session.request("tools/call", json!({ "name": tool_name, "arguments": arguments })).await
        })
        .await;
        session.shutdown().await;
        return match res {
            Ok(inner) => inner,
            Err(_) => Err(McpUiError::GatewayTimeout("local MCP server timed out".into())),
        };
    }

    if connector.url.is_some() {
        return tokio::time::timeout(timeout, async {
            for stale in [false, true] {
                let target = resolve_remote_target(hub, connector, stale).await?;
                let mut session: Option<String> = None;
                let mut next_id = 1i64;
                match remote_init(&target, &mut session, &mut next_id).await? {
                    RemoteInit::Ready => {
                        let tool_def =
                            match remote_find_tool(&target, session.as_deref(), &mut next_id, tool_name).await {
                                Ok(def) => def,
                                Err(RemoteFindError::Unauthorized) if target.oauth && !stale => continue,
                                Err(RemoteFindError::Unauthorized) => return Err(unauthorized_remote_err()),
                                Err(RemoteFindError::Other(err)) => return Err(err),
                            };
                        verify_read_only(&tool_def)?;
                        let call_id = next_id;
                        let msg = json!({
                            "jsonrpc": "2.0",
                            "id": call_id,
                            "method": "tools/call",
                            "params": { "name": tool_name, "arguments": arguments },
                        });
                        match remote_post(&target, session.as_deref(), &msg).await? {
                            RemoteReply::Answered(reply) => return unwrap_jsonrpc_result(&reply),
                            RemoteReply::Unauthorized if target.oauth && !stale => {}
                            RemoteReply::Unauthorized => return Err(unauthorized_remote_err()),
                            RemoteReply::UnsupportedStreamable => {
                                return Err(McpUiError::BadGateway("remote MCP server rejected tools/call".into()));
                            }
                        }
                    }
                    RemoteInit::Unauthorized if target.oauth && !stale => {}
                    RemoteInit::Unauthorized => return Err(unauthorized_remote_err()),
                    RemoteInit::LegacySse => {
                        let mut legacy = LegacySseSession::open(&target).await?;
                        legacy.initialize().await?;
                        let tool_def = legacy.find_tool(tool_name).await?;
                        verify_read_only(&tool_def)?;
                        return legacy
                            .request("tools/call", json!({ "name": tool_name, "arguments": arguments }))
                            .await;
                    }
                }
            }
            Err(unauthorized_remote_err())
        })
        .await
        .map_err(|_| McpUiError::GatewayTimeout("remote MCP server timed out".into()))?;
    }

    Err(McpUiError::BadRequest(format!("MCP server `{}` has no command or URL", connector.id)))
}

struct LocalMcpSession {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: i64,
}

impl LocalMcpSession {
    async fn spawn(hub: &Hub, connector: &Connector, bot_cwd: Option<&str>) -> Result<Self, McpUiError> {
        let exe =
            connector.command.as_deref().ok_or_else(|| McpUiError::BadRequest("connector has no command".into()))?;
        let mut resolved_env: Vec<(String, String)> = Vec::with_capacity(connector.env.len());
        for (key, value) in &connector.env {
            let resolved = market::passwords::resolve(&hub.store, value)
                .await
                .map_err(|_| McpUiError::Forbidden(format!("could not resolve credentials for `{}`", connector.id)))?;
            resolved_env.push((key.clone(), resolved));
        }
        let server_path = resolved_env
            .iter()
            .rfind(|(key, _)| if cfg!(windows) { key.eq_ignore_ascii_case("PATH") } else { key == "PATH" })
            .map(|(_, val)| val.as_str());

        let mut command = tokio::process::Command::new(codync_agent::shell::program_in(exe, server_path));
        command.args(&connector.args);
        for (key, value) in resolved_env {
            command.env(key, value);
        }
        if let Some(cwd) = bot_cwd.filter(|p| Path::new(p).is_dir()) {
            command.current_dir(cwd);
        }
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);

        let mut child = command
            .spawn()
            .map_err(|_| McpUiError::BadGateway(format!("could not start local MCP server `{}`", connector.id)))?;
        let stdin =
            child.stdin.take().ok_or_else(|| McpUiError::BadGateway("local MCP server stdin unavailable".into()))?;
        let stdout =
            child.stdout.take().ok_or_else(|| McpUiError::BadGateway("local MCP server stdout unavailable".into()))?;

        Ok(Self { child, stdin, stdout: BufReader::new(stdout), next_id: 1 })
    }

    async fn initialize(&mut self) -> Result<(), McpUiError> {
        let init_result = self
            .request(
                "initialize",
                json!({
                    "protocolVersion": crate::mcp::PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": { "name": "Codync", "version": env!("CARGO_PKG_VERSION") },
                }),
            )
            .await?;
        if !init_result.is_object() {
            return Err(McpUiError::BadGateway("invalid MCP initialize response".into()));
        }
        let note = serde_json::to_vec(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
            .map_err(|_| McpUiError::BadGateway("failed encoding MCP notification".into()))?;
        self.stdin
            .write_all(&note)
            .await
            .map_err(|_| McpUiError::BadGateway("local MCP server closed stdin".into()))?;
        self.stdin
            .write_all(b"\n")
            .await
            .map_err(|_| McpUiError::BadGateway("local MCP server closed stdin".into()))?;
        self.stdin.flush().await.map_err(|_| McpUiError::BadGateway("local MCP server closed stdin".into()))?;
        Ok(())
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value, McpUiError> {
        let id = self.next_id;
        self.next_id += 1;
        let payload = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .map_err(|_| McpUiError::BadGateway("failed encoding MCP request".into()))?;
        self.stdin
            .write_all(&payload)
            .await
            .map_err(|_| McpUiError::BadGateway("local MCP server closed stdin".into()))?;
        self.stdin
            .write_all(b"\n")
            .await
            .map_err(|_| McpUiError::BadGateway("local MCP server closed stdin".into()))?;
        self.stdin.flush().await.map_err(|_| McpUiError::BadGateway("local MCP server closed stdin".into()))?;

        loop {
            let Some(line) = read_bounded_line(&mut self.stdout, MAX_MCP_RPC_BYTES).await? else {
                return Err(McpUiError::BadGateway("local MCP server exited before answering".into()));
            };
            if line.trim().is_empty() {
                continue;
            }
            let Ok(reply) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if reply.get("id") != Some(&json!(id)) || reply.get("method").is_some() {
                continue;
            }
            return unwrap_jsonrpc_result(&reply);
        }
    }

    async fn find_tool(&mut self, tool_name: &str) -> Result<Value, McpUiError> {
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_TOOL_LIST_PAGES {
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let listed = self.request("tools/list", params).await?;
            if let Some(tools) = listed.get("tools").and_then(Value::as_array)
                && let Some(found) = tools.iter().find(|t| t["name"].as_str() == Some(tool_name))
            {
                return Ok(found.clone());
            }
            cursor = listed
                .get("nextCursor")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .map(str::to_owned);
            if cursor.is_none() {
                break;
            }
        }
        Err(McpUiError::NotFound(format!("tool `{tool_name}` was not found")))
    }

    async fn list_all_tools(&mut self) -> Result<Vec<Value>, McpUiError> {
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_TOOL_LIST_PAGES {
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let listed = self.request("tools/list", params).await?;
            if let Some(tools) = listed.get("tools").and_then(Value::as_array) {
                for tool in tools {
                    if all.len() >= MAX_SHARED_TOOLS_PER_SERVER {
                        return Ok(all);
                    }
                    all.push(tool.clone());
                }
            }
            cursor = listed
                .get("nextCursor")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .map(str::to_owned);
            if cursor.is_none() {
                break;
            }
        }
        Ok(all)
    }

    async fn shutdown(mut self) {
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
    }
}

async fn read_bounded_line<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<String>, McpUiError> {
    let mut buf = Vec::new();
    loop {
        let chunk =
            reader.fill_buf().await.map_err(|_| McpUiError::BadGateway("failed reading local MCP server".into()))?;
        if chunk.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }
        if let Some(pos) = chunk.iter().position(|&b| b == b'\n') {
            if buf.len() + pos > max_bytes {
                return Err(McpUiError::PayloadTooLarge("MCP server response exceeded size limit".into()));
            }
            buf.extend_from_slice(&chunk[..pos]);
            reader.consume(pos + 1);
            break;
        }
        if buf.len() + chunk.len() > max_bytes {
            return Err(McpUiError::PayloadTooLarge("MCP server response exceeded size limit".into()));
        }
        let len = chunk.len();
        buf.extend_from_slice(chunk);
        reader.consume(len);
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|_| McpUiError::BadGateway("local MCP server returned non-UTF-8 output".into()))
}

fn no_redirect_http() -> &'static reqwest::Client {
    static CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("TLS setup failed: install the ca-certificates package")
    });
    &CLIENT
}

struct RemoteTarget {
    url: String,
    headers: reqwest::header::HeaderMap,
    oauth: bool,
    base: Option<String>,
}

async fn resolve_remote_target(hub: &Hub, connector: &Connector, stale: bool) -> Result<RemoteTarget, McpUiError> {
    let raw = market::oauth::target(&hub.store, &connector.id, stale)
        .await
        .map_err(|e| McpUiError::Forbidden(sanitize_target_error(&connector.id, &e)))?;
    let url = raw["url"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| McpUiError::BadGateway("remote MCP server URL unavailable".into()))?;
    market::validate_url(&url).map_err(|e| McpUiError::Forbidden(format!("{e:#}")))?;
    market::ensure_public_host(&url).await.map_err(|e| McpUiError::Forbidden(format!("{e:#}")))?;

    let mut headers = reqwest::header::HeaderMap::new();
    for (k, v) in raw["headers"].as_object().into_iter().flatten() {
        let name = reqwest::header::HeaderName::from_bytes(k.as_bytes())
            .map_err(|_| McpUiError::BadRequest("invalid MCP connector header name".into()))?;
        let val = reqwest::header::HeaderValue::from_str(v.as_str().unwrap_or_default())
            .map_err(|_| McpUiError::BadRequest("invalid MCP connector header value".into()))?;
        headers.insert(name, val);
    }
    Ok(RemoteTarget {
        url,
        headers,
        oauth: raw["oauth"].as_bool() == Some(true),
        base: raw["base"].as_str().map(str::to_owned),
    })
}

fn sanitize_target_error(connector_id: &str, err: &anyhow::Error) -> String {
    let text = format!("{err:#}");
    if text.contains("Sign in to ") { text } else { format!("cannot prepare remote MCP server `{connector_id}`") }
}

enum RemoteReply {
    Answered(Value),
    Unauthorized,
    UnsupportedStreamable,
}

async fn remote_session_read_resource(hub: &Hub, connector: &Connector, uri: &str) -> Result<Value, McpUiError> {
    tokio::time::timeout(MCP_CALL_TIMEOUT, async {
        for stale in [false, true] {
            let target = resolve_remote_target(hub, connector, stale).await?;
            let mut session: Option<String> = None;
            let mut next_id = 1i64;
            match remote_init(&target, &mut session, &mut next_id).await? {
                RemoteInit::Ready => {
                    let read_id = next_id;
                    let msg = json!({
                        "jsonrpc": "2.0",
                        "id": read_id,
                        "method": "resources/read",
                        "params": { "uri": uri },
                    });
                    match remote_post(&target, session.as_deref(), &msg).await? {
                        RemoteReply::Answered(reply) => return unwrap_jsonrpc_result(&reply),
                        RemoteReply::Unauthorized if target.oauth && !stale => {}
                        RemoteReply::Unauthorized => return Err(unauthorized_remote_err()),
                        RemoteReply::UnsupportedStreamable => {
                            return Err(McpUiError::BadGateway("remote MCP server rejected resources/read".into()));
                        }
                    }
                }
                RemoteInit::Unauthorized if target.oauth && !stale => {}
                RemoteInit::Unauthorized => return Err(unauthorized_remote_err()),
                RemoteInit::LegacySse => {
                    let mut legacy = LegacySseSession::open(&target).await?;
                    legacy.initialize().await?;
                    return legacy.request("resources/read", json!({ "uri": uri })).await;
                }
            }
        }
        Err(unauthorized_remote_err())
    })
    .await
    .map_err(|_| McpUiError::GatewayTimeout("remote MCP server timed out".into()))?
}

async fn remote_session_call_tool(
    hub: &Hub,
    connector: &Connector,
    tool_name: &str,
    arguments: &Value,
    has_valid_confirmation: bool,
    binding: &ConfirmationBinding,
) -> Result<ToolCallOutcome, McpUiError> {
    tokio::time::timeout(MCP_CALL_TIMEOUT, async {
        for stale in [false, true] {
            let target = resolve_remote_target(hub, connector, stale).await?;
            let mut session: Option<String> = None;
            let mut next_id = 1i64;
            match remote_init(&target, &mut session, &mut next_id).await? {
                RemoteInit::Ready => {
                    let tool_def = match remote_find_tool(&target, session.as_deref(), &mut next_id, tool_name).await {
                        Ok(def) => def,
                        Err(RemoteFindError::Unauthorized) if target.oauth && !stale => continue,
                        Err(RemoteFindError::Unauthorized) => return Err(unauthorized_remote_err()),
                        Err(RemoteFindError::Other(err)) => return Err(err),
                    };
                    let read_only = tool_is_read_only(&tool_def);
                    if !read_only && !has_valid_confirmation {
                        let token = hub.mcp_ui.issue_confirmation(binding.clone(), CONFIRMATION_TTL);
                        return Ok(ToolCallOutcome::ConfirmationRequired(confirmation_payload(
                            &connector.id,
                            tool_name,
                            &token,
                        )));
                    }
                    let call_id = next_id;
                    let msg = json!({
                        "jsonrpc": "2.0",
                        "id": call_id,
                        "method": "tools/call",
                        "params": { "name": tool_name, "arguments": arguments },
                    });
                    match remote_post(&target, session.as_deref(), &msg).await? {
                        RemoteReply::Answered(reply) => {
                            return Ok(ToolCallOutcome::Executed(unwrap_jsonrpc_result(&reply)?));
                        }
                        RemoteReply::Unauthorized if target.oauth && !stale => {}
                        RemoteReply::Unauthorized => return Err(unauthorized_remote_err()),
                        RemoteReply::UnsupportedStreamable => {
                            return Err(McpUiError::BadGateway("remote MCP server rejected tools/call".into()));
                        }
                    }
                }
                RemoteInit::Unauthorized if target.oauth && !stale => {}
                RemoteInit::Unauthorized => return Err(unauthorized_remote_err()),
                RemoteInit::LegacySse => {
                    let mut legacy = LegacySseSession::open(&target).await?;
                    legacy.initialize().await?;
                    let tool_def = legacy.find_tool(tool_name).await?;
                    let read_only = tool_is_read_only(&tool_def);
                    if !read_only && !has_valid_confirmation {
                        let token = hub.mcp_ui.issue_confirmation(binding.clone(), CONFIRMATION_TTL);
                        return Ok(ToolCallOutcome::ConfirmationRequired(confirmation_payload(
                            &connector.id,
                            tool_name,
                            &token,
                        )));
                    }
                    let result =
                        legacy.request("tools/call", json!({ "name": tool_name, "arguments": arguments })).await?;
                    return Ok(ToolCallOutcome::Executed(result));
                }
            }
        }
        Err(unauthorized_remote_err())
    })
    .await
    .map_err(|_| McpUiError::GatewayTimeout("remote MCP server timed out".into()))?
}

fn unauthorized_remote_err() -> McpUiError {
    McpUiError::Forbidden(
        "Remote MCP server returned 401 Unauthorized; check or update its credentials in Extensions.".into(),
    )
}

enum RemoteInit {
    Ready,
    Unauthorized,
    LegacySse,
}

async fn remote_init(
    target: &RemoteTarget,
    session: &mut Option<String>,
    next_id: &mut i64,
) -> Result<RemoteInit, McpUiError> {
    let init_id = *next_id;
    *next_id += 1;
    let init_msg = json!({
        "jsonrpc": "2.0",
        "id": init_id,
        "method": "initialize",
        "params": {
            "protocolVersion": crate::mcp::PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": { "name": "Codync", "version": env!("CARGO_PKG_VERSION") },
        },
    });
    let mut req = no_redirect_http()
        .post(&target.url)
        .headers(target.headers.clone())
        .header("accept", "application/json, text/event-stream")
        .json(&init_msg);
    if let Some(s) = session.as_deref() {
        req = req.header("mcp-session-id", s);
    }
    let res = req
        .send()
        .await
        .map_err(|e| McpUiError::BadGateway(format!("remote MCP server unreachable: {}", e.without_url())))?;
    if res.status() == StatusCode::UNAUTHORIZED {
        return Ok(RemoteInit::Unauthorized);
    }
    if matches!(res.status().as_u16(), 400 | 404 | 405) {
        return Ok(RemoteInit::LegacySse);
    }
    if let Some(s) = res.headers().get("mcp-session-id").and_then(|v| v.to_str().ok()) {
        *session = Some(s.to_owned());
    }
    let reply = parse_http_mcp_response(res, &json!(init_id)).await?;
    let result = unwrap_jsonrpc_result(&reply)?;
    if !result.is_object() {
        return Err(McpUiError::BadGateway("invalid remote MCP initialize response".into()));
    }

    let note = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
    let mut note_req = no_redirect_http()
        .post(&target.url)
        .headers(target.headers.clone())
        .header("accept", "application/json, text/event-stream")
        .json(&note);
    if let Some(s) = session.as_deref() {
        note_req = note_req.header("mcp-session-id", s);
    }
    let note_res = note_req
        .send()
        .await
        .map_err(|e| McpUiError::BadGateway(format!("remote MCP server unreachable: {}", e.without_url())))?;
    if note_res.status() == StatusCode::UNAUTHORIZED {
        return Ok(RemoteInit::Unauthorized);
    }
    Ok(RemoteInit::Ready)
}

async fn remote_post(target: &RemoteTarget, session: Option<&str>, msg: &Value) -> Result<RemoteReply, McpUiError> {
    let mut req = no_redirect_http()
        .post(&target.url)
        .headers(target.headers.clone())
        .header("accept", "application/json, text/event-stream")
        .json(msg);
    if let Some(s) = session {
        req = req.header("mcp-session-id", s);
    }
    let res = req
        .send()
        .await
        .map_err(|e| McpUiError::BadGateway(format!("remote MCP server unreachable: {}", e.without_url())))?;
    if res.status() == StatusCode::UNAUTHORIZED {
        return Ok(RemoteReply::Unauthorized);
    }
    if session.is_none() && matches!(res.status().as_u16(), 400 | 404 | 405) {
        return Ok(RemoteReply::UnsupportedStreamable);
    }
    let expected_id = msg.get("id").cloned().unwrap_or(Value::Null);
    Ok(RemoteReply::Answered(parse_http_mcp_response(res, &expected_id).await?))
}

enum RemoteFindError {
    Unauthorized,
    Other(McpUiError),
}

async fn remote_find_tool(
    target: &RemoteTarget,
    session: Option<&str>,
    next_id: &mut i64,
    tool_name: &str,
) -> Result<Value, RemoteFindError> {
    let mut cursor: Option<String> = None;
    for _ in 0..MAX_TOOL_LIST_PAGES {
        let id = *next_id;
        *next_id += 1;
        let params = match &cursor {
            Some(c) => json!({ "cursor": c }),
            None => json!({}),
        };
        let msg = json!({ "jsonrpc": "2.0", "id": id, "method": "tools/list", "params": params });
        let reply = match remote_post(target, session, &msg).await.map_err(RemoteFindError::Other)? {
            RemoteReply::Answered(r) => r,
            RemoteReply::Unauthorized => return Err(RemoteFindError::Unauthorized),
            RemoteReply::UnsupportedStreamable => {
                return Err(RemoteFindError::Other(McpUiError::BadGateway(
                    "remote MCP server rejected tools/list".into(),
                )));
            }
        };
        let listed = unwrap_jsonrpc_result(&reply).map_err(RemoteFindError::Other)?;
        if let Some(tools) = listed.get("tools").and_then(Value::as_array)
            && let Some(found) = tools.iter().find(|t| t["name"].as_str() == Some(tool_name))
        {
            return Ok(found.clone());
        }
        cursor = listed
            .get("nextCursor")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    Err(RemoteFindError::Other(McpUiError::NotFound(format!("tool `{tool_name}` was not found"))))
}

async fn remote_list_all_tools(
    target: &RemoteTarget,
    session: Option<&str>,
    next_id: &mut i64,
) -> Result<Vec<Value>, RemoteFindError> {
    let mut all = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..MAX_TOOL_LIST_PAGES {
        let id = *next_id;
        *next_id += 1;
        let params = match &cursor {
            Some(c) => json!({ "cursor": c }),
            None => json!({}),
        };
        let msg = json!({ "jsonrpc": "2.0", "id": id, "method": "tools/list", "params": params });
        let reply = match remote_post(target, session, &msg).await.map_err(RemoteFindError::Other)? {
            RemoteReply::Answered(r) => r,
            RemoteReply::Unauthorized => return Err(RemoteFindError::Unauthorized),
            RemoteReply::UnsupportedStreamable => {
                return Err(RemoteFindError::Other(McpUiError::BadGateway(
                    "remote MCP server rejected tools/list".into(),
                )));
            }
        };
        let listed = unwrap_jsonrpc_result(&reply).map_err(RemoteFindError::Other)?;
        if let Some(tools) = listed.get("tools").and_then(Value::as_array) {
            for tool in tools {
                if all.len() >= MAX_SHARED_TOOLS_PER_SERVER {
                    return Ok(all);
                }
                all.push(tool.clone());
            }
        }
        cursor = listed
            .get("nextCursor")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    Ok(all)
}

async fn parse_http_mcp_response(mut res: reqwest::Response, expected_id: &Value) -> Result<Value, McpUiError> {
    let status = res.status();
    if !status.is_success() {
        return Err(McpUiError::BadGateway(format!("remote MCP server answered HTTP {status}")));
    }
    let is_sse = res
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim_start().to_ascii_lowercase().starts_with("text/event-stream"));

    if is_sse {
        let mut buf = String::new();
        let mut total = 0usize;
        while let Some(chunk) = res
            .chunk()
            .await
            .map_err(|e| McpUiError::BadGateway(format!("reading remote MCP stream failed: {}", e.without_url())))?
        {
            total = total.saturating_add(chunk.len());
            if total > MAX_MCP_RPC_BYTES {
                return Err(McpUiError::PayloadTooLarge("remote MCP stream exceeded size limit".into()));
            }
            buf.push_str(&String::from_utf8_lossy(&chunk).replace("\r\n", "\n"));
            while let Some(end) = buf.find("\n\n") {
                let event: String = buf.drain(..end + 2).collect();
                if let Some(val) = sse_data(&event)
                    && val.get("id") == Some(expected_id)
                    && val.get("method").is_none()
                {
                    return Ok(val);
                }
            }
        }
        if !buf.trim().is_empty()
            && let Some(val) = sse_data(&buf)
            && val.get("id") == Some(expected_id)
            && val.get("method").is_none()
        {
            return Ok(val);
        }
        return Err(McpUiError::BadGateway("remote MCP SSE stream ended without a reply".into()));
    }

    let bytes = read_bounded_bytes(&mut res, MAX_MCP_RPC_BYTES).await?;
    let parsed: Value = serde_json::from_slice(&bytes)
        .map_err(|_| McpUiError::BadGateway("remote MCP server returned invalid JSON".into()))?;
    match parsed {
        Value::Array(items) => items
            .into_iter()
            .find(|v| v.get("id") == Some(expected_id) && v.get("method").is_none())
            .ok_or_else(|| McpUiError::BadGateway("remote MCP batch response missing expected reply".into())),
        other => Ok(other),
    }
}

async fn read_bounded_bytes(res: &mut reqwest::Response, max_bytes: usize) -> Result<Vec<u8>, McpUiError> {
    let mut out = Vec::new();
    while let Some(chunk) = res
        .chunk()
        .await
        .map_err(|e| McpUiError::BadGateway(format!("reading remote MCP response failed: {}", e.without_url())))?
    {
        if out.len().saturating_add(chunk.len()) > max_bytes {
            return Err(McpUiError::PayloadTooLarge("remote MCP response exceeded size limit".into()));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

fn sse_data(event: &str) -> Option<Value> {
    let text = event
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .map(|data| data.strip_prefix(' ').unwrap_or(data))
        .collect::<Vec<_>>()
        .join("\n");
    serde_json::from_str(&text).ok()
}

struct LegacySseSession<'a> {
    target: &'a RemoteTarget,
    endpoint_url: String,
    res: reqwest::Response,
    buf: String,
    total_read: usize,
    next_id: i64,
}

impl<'a> LegacySseSession<'a> {
    async fn open(target: &'a RemoteTarget) -> Result<Self, McpUiError> {
        let mut res = no_redirect_http()
            .get(&target.url)
            .headers(target.headers.clone())
            .header("accept", "text/event-stream")
            .send()
            .await
            .map_err(|e| McpUiError::BadGateway(format!("remote MCP server unreachable: {}", e.without_url())))?;
        if res.status() == StatusCode::UNAUTHORIZED {
            return Err(unauthorized_remote_err());
        }
        let is_sse = res
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.trim_start().to_ascii_lowercase().starts_with("text/event-stream"));
        if !res.status().is_success() || !is_sse {
            return Err(McpUiError::BadGateway(format!(
                "remote MCP server speaks neither streamable HTTP nor SSE ({})",
                res.status()
            )));
        }
        let mut buf = String::new();
        let mut total_read = 0usize;
        let endpoint_raw = loop {
            let Some(event) = next_sse_event(&mut res, &mut buf, &mut total_read).await? else {
                return Err(McpUiError::BadGateway("remote MCP SSE stream closed before naming endpoint".into()));
            };
            if event.lines().any(|l| l.trim() == "event: endpoint" || l.trim() == "event:endpoint") {
                let raw: String = event
                    .lines()
                    .filter_map(|l| l.strip_prefix("data:"))
                    .map(|d| d.strip_prefix(' ').unwrap_or(d))
                    .collect::<Vec<_>>()
                    .join("\n");
                break raw.trim().to_owned();
            }
        };
        let endpoint_url = resolve_legacy_endpoint(&target.url, target.base.as_deref(), &endpoint_raw)?;
        Ok(Self { target, endpoint_url, res, buf, total_read, next_id: 1 })
    }

    async fn initialize(&mut self) -> Result<(), McpUiError> {
        let init_result = self
            .request(
                "initialize",
                json!({
                    "protocolVersion": crate::mcp::PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": { "name": "Codync", "version": env!("CARGO_PKG_VERSION") },
                }),
            )
            .await?;
        if !init_result.is_object() {
            return Err(McpUiError::BadGateway("invalid remote MCP initialize response".into()));
        }
        let note = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        let res = no_redirect_http()
            .post(&self.endpoint_url)
            .headers(self.target.headers.clone())
            .json(&note)
            .send()
            .await
            .map_err(|e| McpUiError::BadGateway(format!("remote MCP server unreachable: {}", e.without_url())))?;
        if res.status() == StatusCode::UNAUTHORIZED {
            return Err(unauthorized_remote_err());
        }
        Ok(())
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value, McpUiError> {
        let id = self.next_id;
        self.next_id += 1;
        let msg = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let mut res = no_redirect_http()
            .post(&self.endpoint_url)
            .headers(self.target.headers.clone())
            .json(&msg)
            .send()
            .await
            .map_err(|e| McpUiError::BadGateway(format!("remote MCP server unreachable: {}", e.without_url())))?;
        if res.status() == StatusCode::UNAUTHORIZED {
            return Err(unauthorized_remote_err());
        }
        if !res.status().is_success() {
            return Err(McpUiError::BadGateway(format!("remote MCP endpoint answered HTTP {}", res.status())));
        }
        let body = read_bounded_bytes(&mut res, MAX_MCP_RPC_BYTES).await?;
        if !body.iter().all(u8::is_ascii_whitespace)
            && let Ok(parsed) = serde_json::from_slice::<Value>(&body)
        {
            let matched = match parsed {
                Value::Array(items) => items.into_iter().find(|v| v.get("id") == Some(&json!(id))),
                one if one.get("id") == Some(&json!(id)) => Some(one),
                _ => None,
            };
            if let Some(reply) = matched {
                return unwrap_jsonrpc_result(&reply);
            }
        }
        loop {
            let Some(event) = next_sse_event(&mut self.res, &mut self.buf, &mut self.total_read).await? else {
                return Err(McpUiError::BadGateway("remote MCP SSE stream ended without a reply".into()));
            };
            if let Some(val) = sse_data(&event)
                && val.get("id") == Some(&json!(id))
                && val.get("method").is_none()
            {
                return unwrap_jsonrpc_result(&val);
            }
        }
    }

    async fn find_tool(&mut self, tool_name: &str) -> Result<Value, McpUiError> {
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_TOOL_LIST_PAGES {
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let listed = self.request("tools/list", params).await?;
            if let Some(tools) = listed.get("tools").and_then(Value::as_array)
                && let Some(found) = tools.iter().find(|t| t["name"].as_str() == Some(tool_name))
            {
                return Ok(found.clone());
            }
            cursor = listed
                .get("nextCursor")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .map(str::to_owned);
            if cursor.is_none() {
                break;
            }
        }
        Err(McpUiError::NotFound(format!("tool `{tool_name}` was not found")))
    }

    async fn list_all_tools(&mut self) -> Result<Vec<Value>, McpUiError> {
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_TOOL_LIST_PAGES {
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let listed = self.request("tools/list", params).await?;
            if let Some(tools) = listed.get("tools").and_then(Value::as_array) {
                for tool in tools {
                    if all.len() >= MAX_SHARED_TOOLS_PER_SERVER {
                        return Ok(all);
                    }
                    all.push(tool.clone());
                }
            }
            cursor = listed
                .get("nextCursor")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .map(str::to_owned);
            if cursor.is_none() {
                break;
            }
        }
        Ok(all)
    }
}

async fn next_sse_event(
    res: &mut reqwest::Response,
    buf: &mut String,
    total_read: &mut usize,
) -> Result<Option<String>, McpUiError> {
    loop {
        if let Some(end) = buf.find("\n\n") {
            return Ok(Some(buf.drain(..end + 2).collect()));
        }
        match res
            .chunk()
            .await
            .map_err(|e| McpUiError::BadGateway(format!("reading remote MCP SSE stream failed: {}", e.without_url())))?
        {
            Some(chunk) => {
                *total_read = total_read.saturating_add(chunk.len());
                if *total_read > MAX_MCP_RPC_BYTES {
                    return Err(McpUiError::PayloadTooLarge("remote MCP stream exceeded size limit".into()));
                }
                buf.push_str(&String::from_utf8_lossy(&chunk).replace("\r\n", "\n"));
            }
            None => return Ok(None),
        }
    }
}

fn resolve_legacy_endpoint(stream_url: &str, base: Option<&str>, path: &str) -> Result<String, McpUiError> {
    let stream_parsed =
        reqwest::Url::parse(stream_url).map_err(|_| McpUiError::BadGateway("invalid MCP stream URL".into()))?;
    let joined = stream_parsed.join(path).map_err(|_| McpUiError::BadGateway("invalid MCP SSE endpoint".into()))?;
    if let Some(base_url) = base {
        let under = if path.starts_with('/') && !path.starts_with("//") {
            Some(path)
        } else {
            joined.as_str().strip_prefix(base_url)
        };
        if let Some(rel) = under {
            return Ok(format!("{base_url}{rel}"));
        }
    }
    if joined.origin() != stream_parsed.origin() {
        return Err(McpUiError::Forbidden("remote MCP SSE endpoint crossed origin".into()));
    }
    Ok(joined.to_string())
}

fn unwrap_jsonrpc_result(reply: &Value) -> Result<Value, McpUiError> {
    if let Some(err) = reply.get("error").filter(|v| !v.is_null()) {
        let msg = err.get("message").and_then(Value::as_str).unwrap_or("MCP server returned an error");
        let code = err.get("code").and_then(Value::as_i64);
        return Err(match code {
            Some(-32601 | -32602) => McpUiError::BadRequest(msg.to_owned()),
            _ => McpUiError::BadGateway(msg.to_owned()),
        });
    }
    reply.get("result").cloned().ok_or_else(|| McpUiError::BadGateway("MCP server response missing `result`".into()))
}

#[cfg(test)]
#[path = "mcp_ui_tests.rs"]
mod tests;
