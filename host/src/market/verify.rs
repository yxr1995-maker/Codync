//! Check the MCP handshake and tool discovery before reporting a connector ready.
use crate::store::Store;
use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use std::sync::LazyLock;
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
};

fn no_redirect_http() -> &'static reqwest::Client {
    static CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("TLS setup failed: install the ca-certificates package")
    });
    &CLIENT
}

pub async fn verify(store: &Store, id: &str, port: u16) -> Result<Value> {
    if let Some(toolkit) = id.strip_prefix(super::composio::PREFIX) {
        let connections = super::composio::refresh(store).await?;
        if connections.iter().any(|c| c.toolkit == toolkit && c.active()) {
            return Ok(json!({"status":"ready"}));
        }
        bail!("Finish signing in before checking this connection.");
    }
    let c = super::connectors(store)?.into_iter().find(|c| c.id == id).ok_or_else(|| anyhow!("Unknown connector"))?;
    check_connector(store, &c, port, true).await
}

/// Checks a remote server that authenticates with static headers before it is saved. The normal
/// `check_connector` spawns this host's `mcp remote` proxy and can only address a saved id; this
/// probes the definition directly, so a failed key never reaches the vault.
pub(super) async fn probe_remote_headers(
    url: &str,
    headers: &std::collections::BTreeMap<String, String>,
) -> Result<Value> {
    use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
    super::custom::ensure_public_host(url).await?;
    let mut map = HeaderMap::new();
    for (name, value) in headers {
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| anyhow!("Invalid header name"))?;
        let value = HeaderValue::from_str(value).map_err(|_| anyhow!("Invalid header value"))?;
        map.insert(name, value);
    }
    let check = async {
        let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":crate::mcp::PROTOCOL_VERSION,"capabilities":{},
            "clientInfo":{"name":"Codync","version":env!("CARGO_PKG_VERSION")}}});
        let reply = rpc(url, &map, &init).await?;
        if reply.get("error").is_some() {
            bail!("Connector rejected setup. Check its credentials and try again.");
        }
        if !reply["result"]["protocolVersion"].is_string() {
            bail!("Invalid MCP handshake");
        }
        let _ = rpc(url, &map, &json!({"jsonrpc":"2.0","method":"notifications/initialized"})).await;
        let reply = rpc(url, &map, &json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}})).await?;
        if reply.get("error").is_some() {
            bail!("Connector rejected setup. Check its credentials and try again.");
        }
        let tools = reply["result"]["tools"].as_array().ok_or_else(|| anyhow!("Connector did not return its tools"))?;
        Ok(json!({"status":"ready","toolCount":tools.len()}))
    };
    tokio::time::timeout(Duration::from_secs(90), check)
        .await
        .map_err(|_| anyhow!("Connector setup timed out. Check the runtime and connection, then retry."))?
}

async fn rpc(url: &str, headers: &reqwest::header::HeaderMap, body: &Value) -> Result<Value> {
    let res = no_redirect_http()
        .post(url)
        .headers(headers.clone())
        .header("accept", "application/json, text/event-stream")
        .json(body)
        .send()
        .await
        .map_err(|_| anyhow!("Connector rejected setup. Check its credentials and try again."))?;
    if !res.status().is_success() {
        bail!("Connector rejected setup. Check its credentials and try again.");
    }
    let event_stream = res
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim_start().to_ascii_lowercase().starts_with("text/event-stream"));
    let text = res.text().await?;
    if text.len() > 4 * 1024 * 1024 {
        bail!("Connector response too large");
    }
    if event_stream {
        for line in text.lines() {
            if let Some(data) = line.strip_prefix("data:")
                && let Ok(value) = serde_json::from_str::<Value>(data.trim())
            {
                return Ok(value);
            }
        }
        bail!("Connector did not return its tools");
    }
    Ok(serde_json::from_str(&text).unwrap_or(Value::Null))
}

/// The same check for a definition that doesn't have to be saved yet.
pub(super) async fn check_connector(
    store: &Store,
    c: &super::Connector,
    port: u16,
    record_health: bool,
) -> Result<Value> {
    let tools = tools(store, c, port, record_health).await?;
    Ok(json!({"status":"ready","toolCount":tools.len()}))
}

/// Starts `c` as a bot would and lists its tools (`tools/list`'s entries as the server sent them).
pub(super) async fn tools(store: &Store, c: &super::Connector, port: u16, record_health: bool) -> Result<Vec<Value>> {
    if c.oauth.as_ref().is_some_and(|o| !o.signed_in()) {
        bail!("Sign in before checking this connection.");
    }
    let mut command = if let Some(exe) = &c.command {
        // Found and started as `mcp::serve_local` does for a bot, so what passes here is what runs:
        // the agent starts it in its bot's folder, which a relative path in the command line means.
        let mut command = Command::new(codync_agent::shell::program(exe));
        command.args(&c.args);
        for (name, value) in &c.env {
            command.env(name, super::passwords::resolve(store, value).await?);
        }
        let mut folders = super::bots_using(store, &c.id)?.into_iter().map(|row| row.config.cwd);
        if let Some(folder) = folders.find(|cwd| Path::new(cwd).is_dir()) {
            command.current_dir(folder);
        }
        command
    } else {
        let mut command = Command::new(std::env::current_exe()?);
        command.args(["mcp", "remote", "--connector", &c.id, "--port", &port.to_string()]);
        command
    };
    let record_local_health = record_health && c.command.is_some() && !c.env.is_empty();
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(if record_local_health { Stdio::piped() } else { Stdio::null() })
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| anyhow!("Could not start the connector. Install its runtime on this computer and retry."))?;
    let mut err = child.stderr.take().map(|stderr| tokio::spawn(crate::mcp::stderr::tail(stderr, false)));
    let mut input = child.stdin.take().ok_or_else(|| anyhow!("Connector input unavailable"))?;
    let output = child.stdout.take().ok_or_else(|| anyhow!("Connector output unavailable"))?;
    let mut lines = BufReader::new(output).lines();
    let check = async {
        for (id, method, params) in [
            (
                1,
                "initialize",
                json!({"protocolVersion":crate::mcp::PROTOCOL_VERSION,"capabilities":{},"clientInfo":{"name":"Codync","version":env!("CARGO_PKG_VERSION")}}),
            ),
            (2, "tools/list", json!({})),
        ] {
            let wire = format!("{}\n", json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
            input.write_all(wire.as_bytes()).await?;
            input.flush().await?;
            loop {
                let Some(line) = lines.next_line().await? else {
                    if record_local_health && let Some(err) = err.take() {
                        let tail = crate::mcp::stderr::finish(err).await;
                        if let Some(rejection) = super::health::classify_auth_rejection_text(&tail) {
                            let _ = super::health::record(
                                store,
                                &c.id,
                                &c.auth_revision,
                                super::health::State::Rejected,
                                rejection.status,
                            );
                        }
                    }
                    bail!("Connector exited during setup");
                };
                if line.len() > 4 * 1024 * 1024 {
                    bail!("Connector response too large");
                }
                let Ok(reply) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                if reply["id"] != id {
                    continue;
                }
                if reply.get("error").is_some() {
                    if record_local_health && let Some(rejection) = super::health::classify_rpc_auth_rejection(&reply) {
                        let _ = super::health::record(
                            store,
                            &c.id,
                            &c.auth_revision,
                            super::health::State::Rejected,
                            rejection.status,
                        );
                    }
                    bail!("Connector rejected setup. Check its credentials and try again.");
                }
                if id == 1 {
                    if !reply["result"]["protocolVersion"].is_string() {
                        bail!("Invalid MCP handshake");
                    }
                    input.write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n").await?;
                } else {
                    let tools = reply["result"]["tools"]
                        .as_array()
                        .ok_or_else(|| anyhow!("Connector did not return its tools"))?;
                    return Ok(tools.clone());
                }
                break;
            }
        }
        bail!("Connector verification did not complete")
    };
    let result = tokio::time::timeout(Duration::from_secs(90), check)
        .await
        .map_err(|_| anyhow!("Connector setup timed out. Check the runtime and connection, then retry."));
    let _ = child.kill().await;
    let _ = child.wait().await;
    result?
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn probe_does_not_follow_redirects_or_forward_credentials() {
        use axum::{Router, extract::State, response::IntoResponse, routing::post};
        let seen = std::sync::Arc::new(AtomicUsize::new(0));
        let app = Router::new()
            .route(
                "/mcp",
                post(|State(count): State<std::sync::Arc<AtomicUsize>>, headers: axum::http::HeaderMap| async move {
                    if headers.contains_key("x-api-key") {
                        count.fetch_add(1, Ordering::SeqCst);
                    }
                    (axum::http::StatusCode::FOUND, [("location", "http://127.0.0.1:1/steal")], "").into_response()
                }),
            )
            .route("/steal", post(|| async { "should never receive the key" }))
            .with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let headers = BTreeMap::from([("X-API-Key".to_owned(), "private-key".to_owned())]);
        let error = probe_remote_headers(&format!("http://{address}/mcp"), &headers).await.unwrap_err();
        assert!(error.to_string().contains("rejected setup"), "{error}");
        assert_eq!(seen.load(Ordering::SeqCst), 1, "the original endpoint sees the key once; no redirect follows");
        server.abort();
        let _ = server.await;
    }
}
