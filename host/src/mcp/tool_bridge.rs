//! The narrow bridge from an MCP App frame to one declared tool on the same server.
//! Writes and undeclared read-only hints need a one-shot, argument-bound confirmation.

use crate::LockExt;
use crate::hub::Hub;
use crate::market::{Connector, bots_using, connectors, connectors_saved, oauth, passwords, vault};
use crate::plugins::manifest;
use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures::StreamExt;
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

#[derive(Debug)]
pub struct Reason(pub &'static str);

impl std::fmt::Display for Reason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Reason {}

pub const CONFIRMATION_TTL: Duration = Duration::from_secs(60);
pub(crate) const MAX_UI_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const MAX_WIRE_BYTES: usize = 8 * 1024 * 1024;
const MAX_ARGUMENTS_BYTES: usize = 256 * 1024;
const MCP_RPC_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug)]
pub struct CatalogTool {
    pub name: String,
    pub ui_resource_uri: Option<String>,
    pub read_only: bool,
    pub input_schema: Option<Value>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ConnectorTool {
    pub name: String,
    pub description: String,
    pub read_only_hint: Option<bool>,
    pub destructive_hint: Option<bool>,
    pub input_schema: Option<Value>,
}

impl ConnectorTool {
    pub(crate) fn is_strictly_read_only(&self) -> bool {
        self.read_only_hint == Some(true) && self.destructive_hint != Some(true)
    }
}

#[derive(Debug)]
pub(crate) enum ReadonlyCallError {
    NotFound(String),
    NotReadOnly(String),
    Timeout(String),
    Failed(String),
}

impl std::fmt::Display for ReadonlyCallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(m) | Self::NotReadOnly(m) | Self::Timeout(m) | Self::Failed(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for ReadonlyCallError {}

#[derive(Clone)]
enum SecondAction {
    None,
    Call { method: String, params: Value },
    ReadOnlyCall { tool_name: String, arguments: Value },
}

#[derive(Clone)]
pub(crate) enum ServerTarget {
    Connector(Box<Connector>),
    Plugin(String),
}

#[cfg(test)]
pub(crate) type CatalogHook = Arc<dyn Fn(&Arc<Hub>, &str) -> Result<Vec<CatalogTool>> + Send + Sync>;
#[cfg(test)]
pub(crate) type InvokeHook = Arc<dyn Fn(&Arc<Hub>, &str, &str, &Value) -> Result<Value> + Send + Sync>;
#[cfg(test)]
pub(crate) type ReaderHook = Arc<dyn Fn(&Arc<Hub>, &str, &str) -> Result<(String, Vec<u8>)> + Send + Sync>;

#[cfg(test)]
#[derive(Default)]
struct TestHooks {
    catalog: Option<CatalogHook>,
    invoker: Option<InvokeHook>,
    reader: Option<ReaderHook>,
}

#[cfg(test)]
static TEST_HOOKS: LazyLock<Mutex<HashMap<usize, TestHooks>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

#[cfg(test)]
pub(crate) struct TestHookGuard {
    key: usize,
}

#[cfg(test)]
impl Drop for TestHookGuard {
    fn drop(&mut self) {
        TEST_HOOKS.locked().remove(&self.key);
    }
}

#[cfg(test)]
fn hub_key(hub: &Arc<Hub>) -> usize {
    Arc::as_ptr(hub) as usize
}

#[cfg(test)]
pub(crate) fn install_test_hooks(
    hub: &Arc<Hub>,
    catalog: Option<CatalogHook>,
    invoker: Option<InvokeHook>,
    reader: Option<ReaderHook>,
) -> TestHookGuard {
    let key = hub_key(hub);
    TEST_HOOKS.locked().insert(key, TestHooks { catalog, invoker, reader });
    TestHookGuard { key }
}

#[cfg(test)]
pub(crate) fn test_reader_for(hub: &Arc<Hub>) -> Option<ReaderHook> {
    TEST_HOOKS.locked().get(&hub_key(hub)).and_then(|hooks| hooks.reader.clone())
}

#[cfg(test)]
fn test_catalog_for(hub: &Arc<Hub>) -> Option<CatalogHook> {
    TEST_HOOKS.locked().get(&hub_key(hub)).and_then(|hooks| hooks.catalog.clone())
}

#[cfg(test)]
fn test_invoker_for(hub: &Arc<Hub>) -> Option<InvokeHook> {
    TEST_HOOKS.locked().get(&hub_key(hub)).and_then(|hooks| hooks.invoker.clone())
}

#[derive(Clone)]
struct Pending {
    bot_id: String,
    server_id: String,
    tool: String,
    arguments_hash: String,
    expires_at: Instant,
}

#[derive(Default)]
struct Confirmations {
    pending: HashMap<String, Pending>,
}

impl Confirmations {
    fn issue(&mut self, pending: Pending) -> String {
        let now = Instant::now();
        self.pending.retain(|_, existing| existing.expires_at > now);
        let mut id = String::from("mcu_");
        for byte in crate::remote::crypto::random::<16>() {
            let _ = write!(id, "{byte:02x}");
        }
        self.pending.insert(id.clone(), pending);
        id
    }

    fn take(&mut self, id: &str, expected: &Pending) -> bool {
        let Some(pending) = self.pending.get(id) else { return false };
        let live = pending.expires_at > Instant::now();
        let matches = pending.bot_id == expected.bot_id
            && pending.server_id == expected.server_id
            && pending.tool == expected.tool
            && pending.arguments_hash == expected.arguments_hash;
        // Any use of the ID ends it: wrong arguments cannot be retried with the right ones.
        self.pending.remove(id);
        live && matches
    }

    #[cfg(test)]
    fn cancel_bot(&mut self, bot_id: &str) {
        self.pending.retain(|_, pending| pending.bot_id != bot_id);
    }
}

static CONFIRMATIONS: LazyLock<Mutex<Confirmations>> =
    LazyLock::new(|| Mutex::new(Confirmations { pending: HashMap::new() }));

fn confirmations() -> std::sync::MutexGuard<'static, Confirmations> {
    CONFIRMATIONS.locked()
}

#[cfg(test)]
pub(crate) fn deny(bot_id: &str) {
    confirmations().cancel_bot(bot_id);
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

pub(crate) async fn ensure_connectors_readable(hub: &Arc<Hub>) -> Result<()> {
    if hub.store.secret_key.locked().is_none() && connectors_saved(&hub.store)? {
        vault::unlock(Arc::clone(hub)).await?;
    }
    Ok(())
}

/// The server must be configured and authorized (signed-in connector or enabled plugin).
pub(crate) async fn resolve_server(hub: &Arc<Hub>, server_id: &str) -> Result<ServerTarget> {
    if server_id.is_empty() || server_id.len() > 128 {
        bail!("invalid MCP server id");
    }
    ensure_connectors_readable(hub).await?;
    if let Some(connector) = connectors(&hub.store)?.into_iter().find(|c| c.id == server_id) {
        let authorized = connector.command.is_some()
            || connector.url.as_ref().is_some_and(|_| connector.oauth.as_ref().is_none_or(oauth::OAuth::signed_in));
        if !authorized {
            bail!("MCP server is not connected or authorized");
        }
        return Ok(ServerTarget::Connector(Box::new(connector)));
    }
    if let Ok(snapshot) = hub.plugins.snapshot(&hub.store)
        && snapshot.plugins.iter().any(|p| p.id == server_id && p.enabled)
    {
        return Ok(ServerTarget::Plugin(server_id.to_owned()));
    }
    bail!("MCP server is not connected or authorized")
}

fn hash_arguments(arguments: &Value) -> String {
    let bytes = serde_json::to_vec(arguments).unwrap_or_default();
    crate::chat::files::digest_hex(&Sha256::digest(bytes))
}

pub(crate) fn short_uri_hash(uri: &str) -> String {
    crate::chat::files::digest_hex(&Sha256::digest(uri.as_bytes()))[..12].to_owned()
}

pub(crate) fn parse_catalog_tools(result: &Value) -> Result<Vec<CatalogTool>> {
    let items = result["tools"].as_array().ok_or_else(|| anyhow!("MCP server did not return tools"))?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(name) = item["name"].as_str() else { continue };
        let ui_resource_uri = item
            .get("_meta")
            .and_then(|meta| meta.get("ui"))
            .and_then(|ui| ui.get("resourceUri"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let read_only =
            item.get("annotations").and_then(|ann| ann.get("readOnlyHint")).and_then(Value::as_bool) == Some(true);
        out.push(CatalogTool {
            name: name.to_owned(),
            ui_resource_uri,
            read_only,
            input_schema: item.get("inputSchema").cloned(),
        });
    }
    Ok(out)
}

pub(crate) fn parse_connector_tools(result: &Value) -> Result<Vec<ConnectorTool>> {
    let items = result["tools"].as_array().ok_or_else(|| anyhow!("MCP server did not return tools"))?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(name) = item["name"].as_str() else { continue };
        let description = item.get("description").and_then(Value::as_str).unwrap_or_default().to_owned();
        let ann = item.get("annotations");
        let read_only_hint = ann.and_then(|a| a.get("readOnlyHint")).and_then(Value::as_bool);
        let destructive_hint = ann.and_then(|a| a.get("destructiveHint")).and_then(Value::as_bool);
        out.push(ConnectorTool {
            name: name.to_owned(),
            description,
            read_only_hint,
            destructive_hint,
            input_schema: item.get("inputSchema").cloned(),
        });
    }
    Ok(out)
}

fn prepare_second_rpc(tools_result: &Value, action: &SecondAction) -> Result<Option<(String, Value)>> {
    match action {
        SecondAction::None => Ok(None),
        SecondAction::Call { method, params } => Ok(Some((method.clone(), params.clone()))),
        SecondAction::ReadOnlyCall { tool_name, arguments } => {
            let tools = parse_connector_tools(tools_result)?;
            let Some(tool) = tools.iter().find(|t| t.name == *tool_name) else {
                return Err(anyhow::Error::new(ReadonlyCallError::NotFound(format!("tool `{tool_name}` not found"))));
            };
            if !tool.is_strictly_read_only() {
                return Err(anyhow::Error::new(ReadonlyCallError::NotReadOnly(format!(
                    "tool `{tool_name}` is not read-only"
                ))));
            }
            Ok(Some(("tools/call".to_owned(), json!({"name": tool_name, "arguments": arguments}))))
        }
    }
}

async fn read_bounded_line<R: AsyncBufRead + Unpin>(reader: &mut R, limit: usize) -> Result<Option<String>> {
    let mut buf = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return if buf.is_empty() {
                Ok(None)
            } else {
                Ok(Some(String::from_utf8(buf).map_err(|_| anyhow!("MCP server sent invalid UTF-8"))?))
            };
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if buf.len() + take > limit {
                bail!("resource exceeds 2 MiB limit");
            }
            buf.extend_from_slice(&available[..take]);
            reader.consume(take);
            return Ok(Some(String::from_utf8(buf).map_err(|_| anyhow!("MCP server sent invalid UTF-8"))?));
        }
        let len = available.len();
        if buf.len() + len > limit {
            bail!("resource exceeds 2 MiB limit");
        }
        buf.extend_from_slice(available);
        reader.consume(len);
    }
}

async fn stdio_session_raw(
    hub: &Arc<Hub>,
    connector: &Connector,
    second: SecondAction,
) -> Result<(Value, Option<Value>)> {
    let exe = connector.command.as_deref().ok_or_else(|| anyhow!("MCP server has no local command"))?;
    let mut command = Command::new(codync_agent::shell::program(exe));
    command.args(&connector.args);
    for (name, value) in &connector.env {
        command.env(name, passwords::resolve(&hub.store, value).await?);
    }
    let mut folders = bots_using(&hub.store, &connector.id)?.into_iter().map(|row| row.config.cwd);
    if let Some(folder) = folders.find(|cwd| Path::new(cwd).is_dir()) {
        command.current_dir(folder);
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| anyhow!("could not start MCP server"))?;
    let mut input = child.stdin.take().ok_or_else(|| anyhow!("MCP server input unavailable"))?;
    let output = child.stdout.take().ok_or_else(|| anyhow!("MCP server output unavailable"))?;
    let mut lines = BufReader::new(output);

    let session = async {
        let init = stdio_send_and_wait(
            &mut input,
            &mut lines,
            1,
            "initialize",
            json!({
                "protocolVersion": crate::mcp::PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {"name": "Codync", "version": env!("CARGO_PKG_VERSION")},
            }),
        )
        .await?;
        if !init["protocolVersion"].is_string() {
            bail!("invalid MCP handshake");
        }
        input.write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n").await?;
        input.flush().await?;

        let tools_res = stdio_send_and_wait(&mut input, &mut lines, 2, "tools/list", json!({})).await?;
        let extra = if let Some((method, params)) = prepare_second_rpc(&tools_res, &second)? {
            Some(stdio_send_and_wait(&mut input, &mut lines, 3, &method, params).await?)
        } else {
            None
        };
        Ok((tools_res, extra))
    };

    let result = tokio::time::timeout(MCP_RPC_TIMEOUT, session)
        .await
        .map_err(|_| anyhow::Error::new(ReadonlyCallError::Timeout("MCP server request timed out".into())));
    let _ = child.kill().await;
    let _ = child.wait().await;
    result?
}

async fn stdio_send_and_wait(
    input: &mut tokio::process::ChildStdin,
    lines: &mut BufReader<tokio::process::ChildStdout>,
    id: u64,
    method: &str,
    params: Value,
) -> Result<Value> {
    let wire = format!("{}\n", json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
    input.write_all(wire.as_bytes()).await?;
    input.flush().await?;
    loop {
        let Some(line) = read_bounded_line(lines, MAX_WIRE_BYTES).await? else {
            bail!("MCP server disconnected");
        };
        let Ok(reply) = serde_json::from_str::<Value>(&line) else { continue };
        if reply["id"] != id {
            continue;
        }
        if reply.get("error").is_some() {
            bail!("MCP server rejected {method}");
        }
        return Ok(reply["result"].clone());
    }
}

async fn next_sse_event<S, B, E>(stream: &mut S, buf: &mut String) -> Result<String>
where
    S: futures::Stream<Item = std::result::Result<B, E>> + Unpin,
    B: AsRef<[u8]>,
{
    loop {
        if let Some(end) = buf.find("\n\n") {
            return Ok(buf.drain(..end + 2).collect());
        }
        let Some(chunk) = stream.next().await else {
            bail!("MCP server closed stream");
        };
        let chunk = chunk.map_err(|_| anyhow!("could not read MCP server stream"))?;
        let bytes = chunk.as_ref();
        if buf.len().saturating_add(bytes.len()) > MAX_WIRE_BYTES {
            bail!("resource exceeds 2 MiB limit");
        }
        buf.push_str(&String::from_utf8_lossy(bytes).replace("\r\n", "\n"));
    }
}

fn build_headers(raw: &BTreeMap<String, String>) -> Result<HeaderMap> {
    let mut map = HeaderMap::new();
    for (name, value) in raw {
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| anyhow!("invalid MCP header"))?;
        let value = HeaderValue::from_str(value).map_err(|_| anyhow!("invalid MCP header"))?;
        map.insert(name, value);
    }
    Ok(map)
}

async fn read_bounded_body(res: reqwest::Response) -> Result<Vec<u8>> {
    if res.content_length().is_some_and(|len| len > MAX_WIRE_BYTES as u64) {
        bail!("resource exceeds 2 MiB limit");
    }
    let mut body = Vec::new();
    let mut stream = res.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| anyhow!("could not read MCP server response"))?;
        if body.len().saturating_add(chunk.len()) > MAX_WIRE_BYTES {
            bail!("resource exceeds 2 MiB limit");
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn is_sse(res: &reqwest::Response) -> bool {
    res.headers().get(CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|t| t.starts_with("text/event-stream"))
}

fn sse_data_json(event: &str) -> Option<Value> {
    let mut data = String::new();
    for line in event.lines() {
        if let Some(rest) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(rest.strip_prefix(' ').unwrap_or(rest));
        }
    }
    serde_json::from_str(&data).ok()
}

fn sse_text(event: &str) -> String {
    let mut out = String::new();
    for line in event.lines() {
        if let Some(rest) = line.strip_prefix("data:") {
            out.push_str(rest.strip_prefix(' ').unwrap_or(rest));
        }
    }
    out
}

async fn read_sse_reply(res: reqwest::Response, id: u64) -> Result<Value> {
    let mut stream = res.bytes_stream();
    let mut buf = String::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| anyhow!("could not read MCP server response"))?;
        if buf.len().saturating_add(chunk.len()) > MAX_WIRE_BYTES {
            bail!("resource exceeds 2 MiB limit");
        }
        buf.push_str(&String::from_utf8_lossy(&chunk).replace("\r\n", "\n"));
        while let Some(end) = buf.find("\n\n") {
            let event: String = buf.drain(..end + 2).collect();
            if let Some(value) = sse_data_json(&event)
                && value["id"] == id
                && value.get("method").is_none()
            {
                return Ok(value);
            }
        }
    }
    bail!("MCP server closed stream before answering")
}

async fn post_streamable(
    url: &str,
    headers: &HeaderMap,
    session: &mut Option<String>,
    body: &Value,
) -> Result<std::result::Result<Value, u16>> {
    let mut req = no_redirect_http()
        .post(url)
        .headers(headers.clone())
        .header("accept", "application/json, text/event-stream")
        .json(body)
        .timeout(MCP_RPC_TIMEOUT);
    if let Some(sid) = session.as_deref() {
        req = req.header("mcp-session-id", sid);
    }
    let res = req.send().await.map_err(|_| anyhow!("could not reach MCP server"))?;
    let status = res.status().as_u16();
    if !res.status().is_success() {
        return Ok(Err(status));
    }
    if let Some(sid) = res.headers().get("mcp-session-id").and_then(|v| v.to_str().ok()) {
        *session = Some(sid.to_owned());
    }
    if is_sse(&res) {
        let id = body["id"].as_u64().unwrap_or(0);
        return Ok(Ok(if id == 0 { Value::Null } else { read_sse_reply(res, id).await? }));
    }
    let bytes = read_bounded_body(res).await?;
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(Ok(Value::Null));
    }
    let parsed: Value = serde_json::from_slice(&bytes).map_err(|_| anyhow!("MCP server sent invalid JSON"))?;
    if let Value::Array(items) = parsed {
        let id = body["id"].as_u64();
        return Ok(Ok(items.into_iter().find(|v| id.is_some_and(|i| v["id"] == i)).unwrap_or(Value::Null)));
    }
    Ok(Ok(parsed))
}

async fn sse_post(endpoint_url: &str, headers: &HeaderMap, id: u64, method: &str, params: Value) -> Result<Vec<u8>> {
    let body = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
    let res = no_redirect_http()
        .post(endpoint_url)
        .headers(headers.clone())
        .json(&body)
        .timeout(MCP_RPC_TIMEOUT)
        .send()
        .await
        .map_err(|_| anyhow!("could not reach MCP server"))?;
    if !res.status().is_success() {
        bail!("MCP server rejected {method} (HTTP {})", res.status().as_u16());
    }
    read_bounded_body(res).await
}

async fn remote_legacy_sse_session_raw(
    url: &str,
    headers: &HeaderMap,
    second: SecondAction,
) -> Result<std::result::Result<(Value, Option<Value>), u16>> {
    let res = no_redirect_http()
        .get(url)
        .headers(headers.clone())
        .header("accept", "text/event-stream")
        .timeout(MCP_RPC_TIMEOUT)
        .send()
        .await
        .map_err(|_| anyhow!("could not reach MCP server"))?;
    if !res.status().is_success() {
        return Ok(Err(res.status().as_u16()));
    }
    if !is_sse(&res) {
        bail!("MCP server speaks neither streamable HTTP nor SSE");
    }
    let mut stream = res.bytes_stream();
    let mut buf = String::new();

    let endpoint_path = loop {
        let event = next_sse_event(&mut stream, &mut buf).await?;
        if event.lines().any(|l| l.trim() == "event: endpoint" || l.trim() == "event:endpoint") {
            break sse_text(&event).trim().to_owned();
        }
    };
    let endpoint_url = reqwest::Url::parse(url)
        .and_then(|base| base.join(&endpoint_path))
        .map_err(|_| anyhow!("invalid MCP endpoint"))?
        .to_string();

    let init_body = sse_post(
        &endpoint_url,
        headers,
        1,
        "initialize",
        json!({
            "protocolVersion": crate::mcp::PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {"name": "Codync", "version": env!("CARGO_PKG_VERSION")},
        }),
    )
    .await?;
    let init_reply = if !init_body.iter().all(u8::is_ascii_whitespace)
        && let Ok(reply) = serde_json::from_slice::<Value>(&init_body)
        && reply["id"] == 1
    {
        reply
    } else {
        loop {
            let event = next_sse_event(&mut stream, &mut buf).await?;
            if let Some(reply) = sse_data_json(&event)
                && reply["id"] == 1
                && reply.get("method").is_none()
            {
                break reply;
            }
        }
    };
    if init_reply.get("error").is_some() || !init_reply["result"]["protocolVersion"].is_string() {
        bail!("invalid MCP handshake");
    }

    let _ = no_redirect_http()
        .post(&endpoint_url)
        .headers(headers.clone())
        .json(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
        .timeout(MCP_RPC_TIMEOUT)
        .send()
        .await;

    let tools_body = sse_post(&endpoint_url, headers, 2, "tools/list", json!({})).await?;
    let tools_reply = if !tools_body.iter().all(u8::is_ascii_whitespace)
        && let Ok(reply) = serde_json::from_slice::<Value>(&tools_body)
        && reply["id"] == 2
    {
        reply
    } else {
        loop {
            let event = next_sse_event(&mut stream, &mut buf).await?;
            if let Some(reply) = sse_data_json(&event)
                && reply["id"] == 2
                && reply.get("method").is_none()
            {
                break reply;
            }
        }
    };
    if tools_reply.get("error").is_some() {
        bail!("MCP server rejected tools/list");
    }
    let tools_res = tools_reply["result"].clone();

    let extra = if let Some((method, params)) = prepare_second_rpc(&tools_res, &second)? {
        let extra_body = sse_post(&endpoint_url, headers, 3, &method, params).await?;
        let extra_reply = if !extra_body.iter().all(u8::is_ascii_whitespace)
            && let Ok(reply) = serde_json::from_slice::<Value>(&extra_body)
            && reply["id"] == 3
        {
            reply
        } else {
            loop {
                let event = next_sse_event(&mut stream, &mut buf).await?;
                if let Some(reply) = sse_data_json(&event)
                    && reply["id"] == 3
                    && reply.get("method").is_none()
                {
                    break reply;
                }
            }
        };
        if extra_reply.get("error").is_some() {
            bail!("MCP server rejected {method}");
        }
        Some(extra_reply["result"].clone())
    } else {
        None
    };

    Ok(Ok((tools_res, extra)))
}

async fn remote_session_raw(
    hub: &Arc<Hub>,
    connector: &Connector,
    second: SecondAction,
) -> Result<(Value, Option<Value>)> {
    for stale in [false, true] {
        let target = oauth::target(&hub.store, &connector.id, stale).await?;
        let url = target["url"].as_str().ok_or_else(|| anyhow!("MCP server target missing URL"))?;
        let raw_headers: BTreeMap<String, String> =
            serde_json::from_value(target["headers"].clone()).unwrap_or_default();
        let headers = build_headers(&raw_headers)?;
        let oauth_enabled = target["oauth"] == true;
        let mut session = None;
        let init_req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": crate::mcp::PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {"name": "Codync", "version": env!("CARGO_PKG_VERSION")},
            },
        });
        match post_streamable(url, &headers, &mut session, &init_req).await? {
            Err(401) if !stale && oauth_enabled => continue,
            Err(400 | 404 | 405) => match remote_legacy_sse_session_raw(url, &headers, second.clone()).await? {
                Err(401) if !stale && oauth_enabled => continue,
                Err(code) => bail!("MCP server rejected connection (HTTP {code})"),
                Ok(res) => return Ok(res),
            },
            Err(code) => bail!("MCP server rejected connection (HTTP {code})"),
            Ok(init_reply) => {
                if init_reply.get("error").is_some() || !init_reply["result"]["protocolVersion"].is_string() {
                    bail!("invalid MCP handshake");
                }
            }
        }
        let _ = post_streamable(
            url,
            &headers,
            &mut session,
            &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        )
        .await;
        let tools_reply = match post_streamable(
            url,
            &headers,
            &mut session,
            &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}),
        )
        .await?
        {
            Ok(reply) => reply,
            Err(401) if !stale && oauth_enabled => continue,
            Err(code) => bail!("MCP server rejected tools/list (HTTP {code})"),
        };
        if tools_reply.get("error").is_some() {
            bail!("MCP server rejected tools/list");
        }
        let tools_res = tools_reply["result"].clone();
        let extra = if let Some((method, params)) = prepare_second_rpc(&tools_res, &second)? {
            let reply = match post_streamable(
                url,
                &headers,
                &mut session,
                &json!({"jsonrpc": "2.0", "id": 3, "method": &method, "params": params}),
            )
            .await?
            {
                Ok(reply) => reply,
                Err(401) if !stale && oauth_enabled => continue,
                Err(code) => bail!("MCP server rejected {method} (HTTP {code})"),
            };
            if reply.get("error").is_some() {
                bail!("MCP server rejected {method}");
            }
            Some(reply["result"].clone())
        } else {
            None
        };
        return Ok((tools_res, extra));
    }
    bail!("MCP server authentication failed")
}

async fn connector_session_raw(
    hub: &Arc<Hub>,
    connector: &Connector,
    second: SecondAction,
) -> Result<(Value, Option<Value>)> {
    if connector.command.is_some() {
        stdio_session_raw(hub, connector, second).await
    } else if connector.url.is_some() {
        tokio::time::timeout(MCP_RPC_TIMEOUT, remote_session_raw(hub, connector, second))
            .await
            .map_err(|_| anyhow::Error::new(ReadonlyCallError::Timeout("MCP server request timed out".into())))?
    } else {
        Err(anyhow::Error::new(ReadonlyCallError::Failed("MCP server has no transport".into())))
    }
}

async fn connector_session(
    hub: &Arc<Hub>,
    connector: &Connector,
    second: Option<(&str, Value)>,
) -> Result<(Vec<CatalogTool>, Option<Value>)> {
    let action = match second {
        Some((method, params)) => SecondAction::Call { method: method.to_owned(), params },
        None => SecondAction::None,
    };
    let (tools_res, extra) = connector_session_raw(hub, connector, action).await?;
    Ok((parse_catalog_tools(&tools_res)?, extra))
}

pub(crate) async fn connector_list_tools(hub: &Arc<Hub>, connector: &Connector) -> Result<Vec<ConnectorTool>> {
    let (tools_res, _) = connector_session_raw(hub, connector, SecondAction::None).await?;
    parse_connector_tools(&tools_res)
}

pub(crate) async fn connector_call_readonly(
    hub: &Arc<Hub>,
    connector: &Connector,
    tool_name: &str,
    arguments: &Value,
) -> Result<Value> {
    if !arguments.is_object() {
        return Err(anyhow::Error::new(ReadonlyCallError::Failed("tool arguments must be a JSON object".into())));
    }
    let (_, extra) = connector_session_raw(
        hub,
        connector,
        SecondAction::ReadOnlyCall { tool_name: tool_name.to_owned(), arguments: arguments.clone() },
    )
    .await?;
    let raw = extra
        .ok_or_else(|| anyhow::Error::new(ReadonlyCallError::Failed("MCP server returned no tool result".into())))?;
    Ok(normalize_tool_result(&raw))
}

pub(crate) fn extract_resource_content(result: &Value, uri: &str) -> Result<(String, Vec<u8>)> {
    let contents = result["contents"].as_array().ok_or_else(|| anyhow!("MCP server returned no resource contents"))?;
    let entry = contents
        .iter()
        .find(|item| item["uri"].as_str().is_none_or(|found| found == uri))
        .ok_or_else(|| anyhow!("MCP server returned mismatched resource URI"))?;
    let mime = entry["mimeType"].as_str().unwrap_or_default().to_owned();
    let bytes = if let Some(text) = entry["text"].as_str() {
        text.as_bytes().to_vec()
    } else if let Some(blob) = entry["blob"].as_str() {
        if blob.len() > MAX_UI_BYTES * 2 {
            bail!("resource exceeds 2 MiB limit");
        }
        STANDARD.decode(blob).map_err(|_| anyhow!("MCP App resource blob is invalid base64"))?
    } else {
        bail!("MCP App resource has no content");
    };
    Ok((mime, bytes))
}

pub(crate) async fn read_connector_resource(
    hub: &Arc<Hub>,
    connector: &Connector,
    uri: &str,
) -> Result<(String, Vec<u8>)> {
    let (tools, extra) = connector_session(hub, connector, Some(("resources/read", json!({"uri": uri})))).await?;
    if !tools.iter().any(|tool| tool.ui_resource_uri.as_deref() == Some(uri)) {
        bail!("the resource is not declared by this MCP server");
    }
    let result = extra.ok_or_else(|| anyhow!("MCP server returned no resource"))?;
    extract_resource_content(&result, uri)
}

#[cfg(test)]
pub(crate) fn declared_ui_resource_with_catalog(tools: &[CatalogTool], uri: &str) -> bool {
    tools.iter().any(|tool| tool.ui_resource_uri.as_deref() == Some(uri))
}

pub(crate) async fn list_tools_for_call(
    hub: &Arc<Hub>,
    target: &ServerTarget,
    server_id: &str,
    bot_id: &str,
) -> Result<Vec<CatalogTool>> {
    let _ = server_id;
    #[cfg(test)]
    if let Some(hook) = test_catalog_for(hub) {
        return hook(hub, server_id);
    }
    match target {
        ServerTarget::Connector(connector) => {
            let (tools, _) = connector_session(hub, connector, None).await?;
            Ok(tools)
        }
        ServerTarget::Plugin(plugin_id) => {
            let snapshot = hub.plugins.snapshot(&hub.store)?;
            let plugin_tools: std::collections::HashSet<String> = snapshot
                .plugins
                .into_iter()
                .find(|p| p.id == *plugin_id && p.enabled)
                .map(|p| p.tools.into_iter().collect())
                .unwrap_or_default();
            let items = hub.plugins.mcp_tools_for_bot(hub, bot_id);
            let mut out = Vec::new();
            for item in items {
                let Some(name) = item["name"].as_str() else { continue };
                if !plugin_tools.contains(name) {
                    continue;
                }
                let ui_resource_uri = item
                    .get("_meta")
                    .and_then(|meta| meta.get("ui"))
                    .and_then(|ui| ui.get("resourceUri"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let read_only =
                    item.get("annotations").and_then(|ann| ann.get("readOnlyHint")).and_then(Value::as_bool)
                        == Some(true);
                out.push(CatalogTool {
                    name: name.to_owned(),
                    ui_resource_uri,
                    read_only,
                    input_schema: item.get("inputSchema").cloned(),
                });
            }
            Ok(out)
        }
    }
}

fn value_matches_json_type(ty: &str, value: &Value) -> bool {
    match ty {
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "number" => value.is_number(),
        "integer" => value.as_i64().is_some() || value.as_u64().is_some(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        "null" => value.is_null(),
        _ => true,
    }
}

fn validate_arguments(schema: Option<&Value>, arguments: &Value) -> Result<()> {
    let obj = arguments.as_object().ok_or_else(|| anyhow!("invalid tool arguments"))?;
    if serde_json::to_vec(arguments).is_ok_and(|bytes| bytes.len() > MAX_ARGUMENTS_BYTES) {
        bail!("invalid tool arguments");
    }
    let Some(schema) = schema.and_then(Value::as_object) else {
        return Ok(());
    };
    if let Some(required) = schema.get("required").and_then(Value::as_array) {
        for key in required.iter().filter_map(Value::as_str) {
            ensure!(obj.contains_key(key), "missing required tool argument `{key}`");
        }
    }
    let props = schema.get("properties").and_then(Value::as_object);
    if schema.get("additionalProperties").and_then(Value::as_bool) == Some(false)
        && let Some(props) = props
    {
        for key in obj.keys() {
            ensure!(props.contains_key(key), "unexpected tool argument `{key}`");
        }
    }
    if let Some(props) = props {
        for (key, value) in obj {
            let Some(prop_schema) = props.get(key).and_then(Value::as_object) else { continue };
            if let Some(ty) = prop_schema.get("type").and_then(Value::as_str) {
                ensure!(value_matches_json_type(ty, value), "tool argument `{key}` must be `{ty}`");
            }
        }
    }
    Ok(())
}

fn normalize_tool_result(raw: &Value) -> Value {
    let mut result = json!({
        "content": raw.get("content").and_then(Value::as_array).cloned().unwrap_or_default(),
    });
    if let Some(structured) = raw.get("structuredContent") {
        result["structuredContent"] = structured.clone();
    }
    if let Some(is_error) = raw.get("isError").and_then(Value::as_bool) {
        result["isError"] = Value::Bool(is_error);
    }
    result
}

async fn execute_tool(
    hub: &Arc<Hub>,
    target: &ServerTarget,
    server_id: &str,
    bot_id: &str,
    tool: &str,
    arguments: &Value,
) -> Result<Value> {
    let _ = server_id;
    #[cfg(test)]
    if let Some(hook) = test_invoker_for(hub) {
        return hook(hub, server_id, tool, arguments);
    }
    match target {
        ServerTarget::Plugin(_) => hub.plugins.call_mcp_tool(hub, bot_id, tool, arguments).await,
        ServerTarget::Connector(connector) => {
            let (_, extra) =
                connector_session(hub, connector, Some(("tools/call", json!({"name": tool, "arguments": arguments}))))
                    .await?;
            let raw = extra.ok_or_else(|| anyhow!("MCP server returned no tool result"))?;
            Ok(normalize_tool_result(&raw))
        }
    }
}

pub async fn call_from_ui(
    hub: &Arc<Hub>,
    server_id: &str,
    tool: &str,
    arguments: &Value,
    confirmation_id: Option<&str>,
    bot_id: &str,
    resource_uri: &str,
) -> Result<Value> {
    let target = resolve_server(hub, server_id).await?;
    if bot_id.is_empty() || bot_id.len() > 128 {
        bail!("invalid MCP App origin");
    }
    let bot = hub.store.bot(bot_id)?.filter(|row| !row.deleted).context("unknown bot")?;
    ensure!(!bot.config.plain, "plain agents cannot invoke MCP App tools");
    manifest::validate_third_party_ui_uri(resource_uri).map_err(|_| anyhow!("invalid MCP App origin"))?;

    let tools = list_tools_for_call(hub, &target, server_id, bot_id).await?;
    let declared = tools
        .into_iter()
        .find(|entry| entry.name == tool && entry.ui_resource_uri.as_deref() == Some(resource_uri))
        .ok_or_else(|| anyhow::Error::new(Reason("tool is not declared by this MCP App")))?;
    validate_arguments(declared.input_schema.as_ref(), arguments)?;

    let arguments_hash = hash_arguments(arguments);
    if !declared.read_only {
        let expected = Pending {
            bot_id: bot_id.to_owned(),
            server_id: server_id.to_owned(),
            tool: tool.to_owned(),
            arguments_hash,
            expires_at: Instant::now() + CONFIRMATION_TTL,
        };
        match confirmation_id {
            None => {
                let id = confirmations().issue(expected);
                tracing::info!(server_id, tool, outcome = "confirmation_required", "MCP App tool call");
                return Ok(json!({
                    "confirmationRequired": true,
                    "confirmationId": id,
                    "serverId": server_id,
                    "tool": tool,
                    "expiresInSec": CONFIRMATION_TTL.as_secs(),
                }));
            }
            Some(id) if !confirmations().take(id, &expected) => {
                tracing::warn!(server_id, tool, outcome = "confirmation_rejected", "MCP App tool call");
                bail!("invalid or expired tool confirmation");
            }
            Some(_) => {}
        }
    }

    let started = Instant::now();
    let result = execute_tool(hub, &target, server_id, bot_id, tool, arguments).await;
    let outcome = match &result {
        Ok(value) if value.get("isError") == Some(&Value::Bool(true)) => "tool_error",
        Ok(_) => "ok",
        Err(_) => "failed",
    };
    tracing::info!(
        server_id,
        tool,
        outcome,
        elapsed_ms = u64::try_from(started.elapsed().as_millis().min(u128::from(u64::MAX))).unwrap_or(u64::MAX),
        "MCP App tool call"
    );
    result
}

#[cfg(test)]
#[path = "tool_bridge_tests.rs"]
mod tests;
