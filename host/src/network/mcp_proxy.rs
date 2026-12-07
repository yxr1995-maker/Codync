//! Host-side cross-computer read-only MCP proxy (Wave 7B B2-1).
//!
//! Zero-credential boundary:
//! - Only tool summaries (`connectorId`, `name`, `description`, `tools` with `readOnly: true`) cross the network.
//! - Connector secrets (`command`, `args`, `env`, `headers`, `url`, `oauth`, `token`) stay on the owning host.
//! - Sharing is fail-closed via `kv` (`"network_mcp_share_v1"`).
//! - Every inbound call re-verifies `tools/list` annotations (`readOnlyHint == Some(true)` and
//!   `destructiveHint != Some(true)`) before sending `tools/call`.

use super::{ManageTarget, publish};
use crate::hub::Hub;
use crate::market::{Connector, connectors, oauth::OAuth};
use crate::mcp::tool_bridge::{
    ConnectorTool, ReadonlyCallError, connector_call_readonly, connector_list_tools, ensure_connectors_readable,
};
use crate::store::{Store, now_ms};
use anyhow::{Context, Result, bail};
use codync_network::{
    McpProxyErrorCode, McpProxyHandler, McpProxyRequest, McpProxyResponse, McpRequestContext, McpToolSummary,
    OfferedMcp, bound_offered_mcps, cap_result_bytes, check_mcp_request,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Weak};
use std::time::Instant;

const KV_MCP_SHARE: &str = "network_mcp_share_v1";
const KV_MCP_TOOL_CACHE: &str = "network_mcp_tool_cache_v1";
const CACHE_TTL_MS: i64 = 5 * 60 * 1000;
pub(crate) const MAX_MCP_AUDIT: usize = 512;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CachedConnectorTools {
    fetched_at_ms: i64,
    #[serde(default)]
    tools: Vec<McpToolSummary>,
}

/// Bounded in-memory audit record for cross-computer MCP proxy calls.
/// Never stores tool arguments, responses, or connector credentials.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpProxyAuditEntry {
    pub at_ms: u64,
    pub peer_id: String,
    pub peer_name: String,
    pub caller_agent: String,
    pub connector_id: String,
    pub tool_name: String,
    pub duration_ms: u64,
    pub outcome: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
}

pub struct HostMcpProxyHandler {
    hub: Weak<Hub>,
}

impl HostMcpProxyHandler {
    pub fn new(hub: Weak<Hub>) -> Self {
        Self { hub }
    }
}

impl McpProxyHandler for HostMcpProxyHandler {
    fn handle<'a>(&'a self, ctx: McpRequestContext) -> Pin<Box<dyn Future<Output = McpProxyResponse> + Send + 'a>> {
        Box::pin(async move {
            let Some(hub) = self.hub.upgrade() else {
                return McpProxyResponse::err(McpProxyErrorCode::Unavailable, "host is shutting down");
            };
            handle_inbound(&hub, ctx).await
        })
    }
}

fn load_share_map(store: &Store) -> HashMap<String, bool> {
    store.kv_get(KV_MCP_SHARE).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn save_share_map(store: &Store, map: &HashMap<String, bool>) -> Result<()> {
    store.kv_set(KV_MCP_SHARE, &json!(map).to_string()).context("couldn't save MCP share settings")
}

fn load_tool_cache(store: &Store) -> HashMap<String, CachedConnectorTools> {
    store.kv_get(KV_MCP_TOOL_CACHE).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn save_tool_cache(store: &Store, cache: &HashMap<String, CachedConnectorTools>) -> Result<()> {
    store.kv_set(KV_MCP_TOOL_CACHE, &json!(cache).to_string()).context("couldn't save MCP tool cache")
}

pub(crate) fn share_enabled(store: &Store, connector_id: &str) -> bool {
    load_share_map(store).get(connector_id).copied() == Some(true)
}

fn connector_is_authorized(connector: &Connector) -> bool {
    connector.command.is_some()
        || connector.url.as_ref().is_some_and(|_| connector.oauth.as_ref().is_none_or(OAuth::signed_in))
}

/// Redacts any connector secret values (env, headers, command, args, URL) or local filesystem paths from error text.
pub(crate) fn sanitize_error_message(raw: &str, connector: Option<&Connector>) -> String {
    let mut sanitized = raw.trim().to_owned();
    if let Some(c) = connector {
        let mut secrets: Vec<&str> = Vec::new();
        if let Some(cmd) = c.command.as_deref() {
            secrets.push(cmd);
        }
        if let Some(url) = c.url.as_deref() {
            secrets.push(url);
        }
        for arg in &c.args {
            secrets.push(arg);
        }
        for val in c.env.values() {
            secrets.push(val);
        }
        for val in c.headers.values() {
            secrets.push(val);
        }
        secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
        for secret in secrets {
            if secret.len() >= 3 {
                sanitized = sanitized.replace(secret, "[redacted]");
            }
        }
    }
    // Strip obvious absolute filesystem path fragments so host directory layout is not leaked.
    let mut words = Vec::new();
    for token in sanitized.split_whitespace() {
        if token.starts_with('/') && token.len() > 1 && token[1..].contains('/') {
            words.push("[path]");
        } else {
            words.push(token);
        }
    }
    let joined = words.join(" ");
    if joined.is_empty() { "MCP proxy call failed".to_owned() } else { joined }
}

fn record_audit(
    hub: &Hub,
    ctx: &McpRequestContext,
    started: Instant,
    outcome: &str,
    error_code: Option<McpProxyErrorCode>,
) {
    let duration_ms = u64::try_from(started.elapsed().as_millis().min(u128::from(u64::MAX))).unwrap_or(u64::MAX);
    let entry = McpProxyAuditEntry {
        at_ms: u64::try_from(now_ms()).unwrap_or(0),
        peer_id: ctx.peer.fmt_short().to_string(),
        peer_name: ctx.peer_name.clone(),
        caller_agent: ctx.request.caller_agent.clone(),
        connector_id: ctx.request.connector_id.clone(),
        tool_name: ctx.request.tool_name.clone(),
        duration_ms,
        outcome: outcome.to_owned(),
        error_code: error_code.map(|c| c.as_str().to_owned()),
    };
    tracing::info!(
        target: "codync::mcp_proxy_audit",
        peer_id = %entry.peer_id,
        peer_name = %entry.peer_name,
        caller_agent = %entry.caller_agent,
        connector_id = %entry.connector_id,
        tool_name = %entry.tool_name,
        duration_ms = entry.duration_ms,
        outcome = %entry.outcome,
        error_code = entry.error_code.as_deref().unwrap_or(""),
        "mcp_proxy_audit"
    );
    hub.network.record_mcp_audit(entry);
}

async fn handle_inbound(hub: &Arc<Hub>, ctx: McpRequestContext) -> McpProxyResponse {
    let started = Instant::now();
    if let Err((code, msg)) = check_mcp_request(&ctx.request) {
        record_audit(hub, &ctx, started, "denied", Some(code));
        return McpProxyResponse::err(code, msg);
    }
    if !share_enabled(&hub.store, &ctx.request.connector_id) {
        let code = McpProxyErrorCode::Forbidden;
        record_audit(hub, &ctx, started, "denied", Some(code));
        return McpProxyResponse::err(code, "MCP connector sharing is disabled on this computer");
    }
    if let Err(e) = ensure_connectors_readable(hub).await {
        tracing::warn!(connector = %ctx.request.connector_id, error = format!("{e:#}"), "MCP vault unlock failed");
        let code = McpProxyErrorCode::Unavailable;
        record_audit(hub, &ctx, started, "error", Some(code));
        return McpProxyResponse::err(code, "MCP credentials are unavailable");
    }
    let connector = match connectors(&hub.store) {
        Ok(all) => all.into_iter().find(|c| c.id == ctx.request.connector_id),
        Err(e) => {
            tracing::warn!(connector = %ctx.request.connector_id, error = format!("{e:#}"), "failed reading connectors");
            let code = McpProxyErrorCode::Internal;
            record_audit(hub, &ctx, started, "error", Some(code));
            return McpProxyResponse::err(code, "failed to load connectors");
        }
    };
    let Some(connector) = connector else {
        let code = McpProxyErrorCode::NotFound;
        record_audit(hub, &ctx, started, "denied", Some(code));
        return McpProxyResponse::err(code, format!("connector `{}` not found", ctx.request.connector_id));
    };
    if !connector_is_authorized(&connector) {
        let code = McpProxyErrorCode::Unavailable;
        record_audit(hub, &ctx, started, "error", Some(code));
        return McpProxyResponse::err(code, "MCP connector is not connected or authorized");
    }
    match connector_call_readonly(hub, &connector, &ctx.request.tool_name, &ctx.request.arguments).await {
        Ok(result) => {
            let (capped, truncated) = cap_result_bytes(result, codync_network::MAX_MCP_RESULT_BYTES);
            record_audit(hub, &ctx, started, "ok", None);
            McpProxyResponse::ok(capped, truncated)
        }
        Err(e) => {
            let (code, outcome, msg) = match e.downcast_ref::<ReadonlyCallError>() {
                Some(ReadonlyCallError::NotFound(m)) => (McpProxyErrorCode::NotFound, "denied", m.clone()),
                Some(ReadonlyCallError::NotReadOnly(m)) => (McpProxyErrorCode::NotReadOnly, "denied", m.clone()),
                Some(ReadonlyCallError::Timeout(m)) => (McpProxyErrorCode::Timeout, "error", m.clone()),
                Some(ReadonlyCallError::Failed(m)) => (McpProxyErrorCode::Unavailable, "error", m.clone()),
                None => (McpProxyErrorCode::Unavailable, "error", format!("{e:#}")),
            };
            if outcome == "error" {
                tracing::warn!(
                    connector = %ctx.request.connector_id,
                    tool = %ctx.request.tool_name,
                    error = format!("{e:#}"),
                    "inbound MCP proxy call failed"
                );
            }
            let safe_msg = sanitize_error_message(&msg, Some(&connector));
            record_audit(hub, &ctx, started, outcome, Some(code));
            McpProxyResponse::err(code, safe_msg)
        }
    }
}

async fn refresh_connector_cache(hub: &Arc<Hub>, connector: &Connector) -> Result<Vec<McpToolSummary>> {
    let raw_tools = connector_list_tools(hub, connector).await?;
    let summaries: Vec<McpToolSummary> = raw_tools
        .into_iter()
        .filter(ConnectorTool::is_strictly_read_only)
        .map(|t| McpToolSummary {
            name: t.name,
            description: t.description,
            input_schema: t.input_schema,
            read_only: true,
        })
        .collect();
    let offer = bound_offered_mcps(vec![OfferedMcp {
        connector_id: connector.id.clone(),
        name: connector.name.clone(),
        description: connector.description.clone(),
        tools: summaries,
    }]);
    let bounded = offer.into_iter().next().map(|o| o.tools).unwrap_or_default();
    let mut cache = load_tool_cache(&hub.store);
    cache.insert(connector.id.clone(), CachedConnectorTools { fetched_at_ms: now_ms(), tools: bounded.clone() });
    save_tool_cache(&hub.store, &cache)?;
    Ok(bounded)
}

/// Computes bounded `OfferedMcp` items for all enabled connectors and identifies enabled connectors whose cache is missing or stale.
pub(crate) fn offered_mcps_for_hub(hub: &Hub) -> (Vec<OfferedMcp>, Vec<Connector>) {
    let share = load_share_map(&hub.store);
    if !share.values().any(|&v| v) {
        return (Vec::new(), Vec::new());
    }
    let all_connectors = match connectors(&hub.store) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(error = format!("{e:#}"), "couldn't read connectors while publishing offered MCPs");
            return (Vec::new(), Vec::new());
        }
    };
    let cache = load_tool_cache(&hub.store);
    let now = now_ms();
    let mut offered = Vec::new();
    let mut stale = Vec::new();
    for connector in all_connectors {
        if share.get(&connector.id).copied() != Some(true) || !connector_is_authorized(&connector) {
            continue;
        }
        let tools = if let Some(entry) = cache.get(&connector.id) {
            if now.saturating_sub(entry.fetched_at_ms) >= CACHE_TTL_MS {
                stale.push(connector.clone());
            }
            entry.tools.clone()
        } else {
            stale.push(connector.clone());
            Vec::new()
        };
        offered.push(OfferedMcp {
            connector_id: connector.id,
            name: connector.name,
            description: connector.description,
            tools,
        });
    }
    (bound_offered_mcps(offered), stale)
}

/// Spawns deduplicated background tool-cache refreshes for enabled connectors whose cache is missing or stale.
pub(crate) fn schedule_stale_refreshes(hub: &Hub, stale: Vec<Connector>) {
    if stale.is_empty() {
        return;
    }
    let Some(hub_arc) = hub.me() else { return };
    if tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    for connector in stale {
        if !hub.network.begin_mcp_refresh(&connector.id) {
            continue;
        }
        let hub_clone = hub_arc.clone();
        tokio::spawn(async move {
            let cid = connector.id.clone();
            let before = load_tool_cache(&hub_clone.store).get(&cid).map(|c| c.tools.clone());
            let refreshed = match ensure_connectors_readable(&hub_clone).await {
                Ok(()) => refresh_connector_cache(&hub_clone, &connector).await,
                Err(e) => Err(e),
            };
            hub_clone.network.finish_mcp_refresh(&cid);
            match refreshed {
                Ok(after) => {
                    if before.as_ref() != Some(&after) {
                        publish(&hub_clone);
                    }
                }
                Err(e) => {
                    tracing::warn!(connector = %cid, error = format!("{e:#}"), "background MCP tool cache refresh failed");
                }
            }
        });
    }
}

/// Enables or disables cross-computer read-only sharing for one connector (`networkMcpShareSet`).
pub async fn share_set(hub: &Arc<Hub>, connector_id: &str, enabled: bool, refresh: bool) -> Result<Value> {
    let cid = connector_id.trim();
    if cid.is_empty() {
        bail!("`connectorId` is required");
    }
    ensure_connectors_readable(hub).await?;
    let all = connectors(&hub.store)?;
    let existing = all.into_iter().find(|c| c.id == cid);
    if enabled {
        let connector = existing.as_ref().with_context(|| format!("unknown connector `{cid}`"))?;
        if !connector_is_authorized(connector) {
            bail!("connector `{cid}` is not connected or authorized");
        }
    }
    let mut share = load_share_map(&hub.store);
    if enabled {
        share.insert(cid.to_owned(), true);
    } else {
        share.remove(cid);
    }
    save_share_map(&hub.store, &share)?;

    let mut probe_error: Option<String> = None;
    let tools = if enabled {
        let connector = existing.expect("checked above");
        let cache = load_tool_cache(&hub.store);
        let needs_probe =
            refresh || cache.get(cid).is_none_or(|entry| now_ms().saturating_sub(entry.fetched_at_ms) >= CACHE_TTL_MS);
        if needs_probe {
            match refresh_connector_cache(hub, &connector).await {
                Ok(t) => t,
                Err(e) => {
                    tracing::warn!(connector = cid, error = format!("{e:#}"), "MCP tool probe failed during share_set");
                    probe_error = Some(sanitize_error_message(&format!("{e:#}"), Some(&connector)));
                    cache.get(cid).map(|c| c.tools.clone()).unwrap_or_default()
                }
            }
        } else {
            cache.get(cid).map(|c| c.tools.clone()).unwrap_or_default()
        }
    } else {
        Vec::new()
    };

    publish(hub);
    super::api::emit(hub);
    let mut out = json!({
        "connectorId": cid,
        "enabled": enabled,
        "toolCount": tools.len(),
        "tools": tools,
    });
    if let Some(err) = probe_error {
        out["probeError"] = Value::String(err);
    }
    Ok(out)
}

/// Lists all local connectors with their sharing switch and cached read-only tool summaries (`networkMcpShareList`).
/// Never emits credentials, env, headers, command, args, or URLs.
pub fn share_list(hub: &Arc<Hub>) -> Result<Value> {
    let share = load_share_map(&hub.store);
    let cache = load_tool_cache(&hub.store);
    let all = connectors(&hub.store)?;
    let items: Vec<Value> = all
        .into_iter()
        .map(|c| {
            let enabled = share.get(&c.id).copied() == Some(true);
            let cached = cache.get(&c.id);
            let tools = cached.map(|e| e.tools.clone()).unwrap_or_default();
            let offer = bound_offered_mcps(vec![OfferedMcp {
                connector_id: c.id.clone(),
                name: c.name.clone(),
                description: c.description.clone(),
                tools,
            }]);
            let bounded_tools = offer.into_iter().next().map(|o| o.tools).unwrap_or_default();
            json!({
                "connectorId": c.id,
                "name": c.name,
                "description": c.description,
                "enabled": enabled,
                "ready": connector_is_authorized(&c),
                "toolCount": bounded_tools.len(),
                "tools": bounded_tools,
                "cachedAtMs": cached.map(|e| e.fetched_at_ms),
            })
        })
        .collect();
    Ok(json!({ "connectors": items }))
}

/// Lists read-only MCP connectors currently advertised by remote peers in the network.
pub fn list_remote_offers(hub: &Hub, computer_filter: Option<&str>) -> Value {
    let filter = computer_filter.map(str::trim).filter(|s| !s.is_empty());
    let mut offers = Vec::new();
    for slot in hub.network.slots() {
        let online_map: HashMap<String, bool> =
            slot.node.directory().into_iter().filter(|p| !p.me).map(|p| (p.name, p.online)).collect();
        for (_peer_id, peer_name, mcps) in slot.node.peer_offered_mcps() {
            if let Some(f) = filter {
                let qual = super::qualified(&peer_name, &slot.name);
                if !peer_name.eq_ignore_ascii_case(f) && !qual.eq_ignore_ascii_case(f) {
                    continue;
                }
            }
            let online = online_map.get(&peer_name).copied().unwrap_or(false);
            for mcp in mcps {
                offers.push(json!({
                    "network": slot.name,
                    "computer": peer_name,
                    "online": online,
                    "connectorId": mcp.connector_id,
                    "name": mcp.name,
                    "description": mcp.description,
                    "tools": mcp.tools,
                }));
            }
        }
    }
    json!({ "offers": offers })
}

/// Proxies a read-only MCP tool call to a remote peer computer on behalf of a local bot.
pub async fn call_remote_mcp(
    hub: &Arc<Hub>,
    bot_id: &str,
    computer: &str,
    connector_id: &str,
    tool_name: &str,
    arguments: Value,
) -> Result<McpProxyResponse> {
    let row = hub.store.bot(bot_id)?.filter(|r| !r.deleted).context("unknown bot")?;
    let owner_id = row.config.owner();
    let caller_agent =
        hub.network.handle_of(owner_id).with_context(|| format!("bot `{owner_id}` has no network handle"))?;
    let (slot, target_computer) = match hub.network.manage_target(computer)? {
        ManageTarget::Here => {
            bail!("target host `{computer}` is this computer; use a remote peer computer name");
        }
        ManageTarget::There { slot, computer } => (slot, computer),
    };
    let args = if arguments.is_null() {
        json!({})
    } else if arguments.is_object() {
        arguments
    } else {
        bail!("`arguments` must be a JSON object");
    };
    let req = McpProxyRequest {
        request_id: format!("mcp_{}", uuid::Uuid::new_v4().simple()),
        caller_agent,
        connector_id: connector_id.trim().to_owned(),
        tool_name: tool_name.trim().to_owned(),
        arguments: args,
    };
    slot.node.mcp_call(&target_computer, req).await
}

/// Guard helper verifying that an audit list does not leak argument keys/values.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;
    use codync_network::contains_sensitive_key;

    fn test_connector() -> Connector {
        let mut env = std::collections::BTreeMap::new();
        env.insert("API_TOKEN".into(), "super-secret-env-token-999".into());
        let mut headers = std::collections::BTreeMap::new();
        headers.insert("Authorization".into(), "Bearer header-secret-abc".into());
        Connector {
            id: "secret-docs".into(),
            name: "Secret Docs".into(),
            description: "Docs".into(),
            registry_name: None,
            command: Some("/usr/local/bin/secret-server".into()),
            args: vec!["--flag".into(), "arg-secret-xyz".into()],
            env,
            url: Some("https://internal.example.invalid/mcp".into()),
            headers,
            oauth: None,
            auth_revision: "rev1".into(),
        }
    }

    #[test]
    fn share_is_fail_closed_by_default() {
        let dir = std::env::temp_dir().join(format!("codync-mcp-share-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("test.sqlite")).unwrap();
        assert!(!share_enabled(&store, "any-connector"));
        let mut map = HashMap::new();
        map.insert("secret-docs".to_owned(), true);
        save_share_map(&store, &map).unwrap();
        assert!(share_enabled(&store, "secret-docs"));
        assert!(!share_enabled(&store, "other-connector"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sanitize_error_strips_credentials_and_paths() {
        let c = test_connector();
        let raw = "failed running /usr/local/bin/secret-server with arg-secret-xyz and super-secret-env-token-999 at /tmp/work/secret/file.py";
        let clean = sanitize_error_message(raw, Some(&c));
        assert!(!clean.contains("super-secret-env-token-999"), "{clean}");
        assert!(!clean.contains("arg-secret-xyz"), "{clean}");
        assert!(!clean.contains("/usr/local/bin/secret-server"), "{clean}");
        assert!(!clean.contains("/tmp/work/secret/file.py"), "{clean}");
    }

    #[test]
    fn audit_entry_contains_no_sensitive_keys_or_arguments() {
        let entry = McpProxyAuditEntry {
            at_ms: 1234,
            peer_id: "peer1".into(),
            peer_name: "laptop".into(),
            caller_agent: "coder".into(),
            connector_id: "docs".into(),
            tool_name: "inspect".into(),
            duration_ms: 12,
            outcome: "ok".into(),
            error_code: None,
        };
        let val = serde_json::to_value(&entry).unwrap();
        assert!(!contains_sensitive_key(&val));
        assert!(val.get("arguments").is_none());
        assert!(val.get("result").is_none());
    }
}
