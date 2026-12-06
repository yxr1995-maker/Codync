//! Offline checks for the third-party `ui://` read path; no host process or network is needed.

use super::*;
use crate::LockExt;
use crate::market::{Connector, save_connectors};
use crate::mcp::tool_bridge::{CatalogTool, TestHookGuard, install_test_hooks};
use crate::store::{BotConfig, Store};
use anyhow::bail;
use axum::{Router, extract::Request, response::Json, routing::post};
use serde_json::json;
use std::io::Write;
use std::sync::Mutex;
use tracing::instrument::WithSubscriber as _;

const SERVER: &str = "demo";
const URI: &str = "ui://demo/card.html";

#[derive(Clone, Default)]
struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl Write for LogBuffer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.locked().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogBuffer {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

fn hub() -> Arc<Hub> {
    let dir = std::env::temp_dir().join(format!("codync-mcp-ui-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(std::path::Path::new(":memory:")).unwrap();
    store
        .save_bot(
            &serde_json::from_value::<BotConfig>(json!({
                "id": "b", "name": "B", "backend": "claude", "cwd": "/tmp",
            }))
            .unwrap(),
        )
        .unwrap();
    let hub = Hub::new(
        store,
        "test".into(),
        crate::remote::identity::Identity::load_or_create(&dir).unwrap(),
        "token".into(),
        0,
    );
    let connector: Connector = serde_json::from_value(json!({
        "id": SERVER, "name": "Demo", "command": "mcp-demo", "args": [],
    }))
    .unwrap();
    save_connectors(&hub.store, &[connector]).unwrap();
    hub
}

fn kv_snapshot(hub: &Hub) -> Vec<(String, Option<String>)> {
    let keys = hub.store.kv_prefix("");
    keys.into_iter()
        .map(|key| {
            let value = hub.store.kv_get(&key);
            if value.as_deref().is_some_and(|v| v.contains("secret")) {
                (key, Some("[REDACTED]".into()))
            } else {
                (key, value)
            }
        })
        .collect()
}

struct FixtureState {
    fail_if_read: bool,
    mime: String,
    bytes: Vec<u8>,
}

fn setup(fail_if_read: bool, mime: &str, body: Vec<u8>) -> (Arc<Hub>, TestHookGuard) {
    let hub = hub();
    let state = Arc::new(Mutex::new(FixtureState { fail_if_read, mime: mime.to_owned(), bytes: body }));
    let catalog_state = Arc::clone(&state);
    let reader_state = Arc::clone(&state);
    let guard = install_test_hooks(
        &hub,
        Some(Arc::new(move |_, server_id| {
            let _ = &catalog_state;
            Ok(if server_id == SERVER {
                vec![CatalogTool {
                    name: "read".into(),
                    ui_resource_uri: Some(URI.into()),
                    read_only: true,
                    input_schema: None,
                }]
            } else {
                Vec::new()
            })
        })),
        None,
        Some(Arc::new(move |_, _, _| {
            let guard = reader_state.locked();
            if guard.fail_if_read {
                bail!("must not read");
            }
            Ok((guard.mime.clone(), guard.bytes.clone()))
        })),
    );
    (hub, guard)
}

#[tokio::test]
async fn read_mcp_ui_resource_rejects_non_ui_scheme() {
    let (hub, _guard) = setup(true, "text/html", b"secret".to_vec());
    for uri in ["https://demo/card.html", "codync-plugin://demo/card.html", "demo/card.html", "/tmp/card.html"] {
        assert!(read(&hub, SERVER, uri).await.is_err(), "{uri} must be refused");
    }
}

#[tokio::test]
async fn read_mcp_ui_resource_rejects_traversal_and_query() {
    let (hub, _guard) = setup(true, "text/html", b"secret".to_vec());
    for uri in [
        "ui://demo/../../etc/passwd",
        "ui://demo/card.html?a=1",
        "ui://demo/card.html#f",
        "ui://demo/card\\.html",
        "ui://demo/card.html\0",
        "ui://demo/card/..",
    ] {
        assert!(read(&hub, SERVER, uri).await.is_err(), "{uri:?} must be refused");
    }
}

#[tokio::test]
async fn read_mcp_ui_resource_accepts_only_html_mimes() {
    for mime in ["text/html", "text/html+mcp", "TEXT/HTML+MCP;profile=mcp-app"] {
        let (hub, _guard) = setup(false, mime, b"<p>hi</p>".to_vec());
        let value = read(&hub, SERVER, URI).await.unwrap();
        assert_eq!(
            value["contents"][0]["mimeType"],
            if mime.to_ascii_lowercase().starts_with("text/html+mcp") { "text/html+mcp" } else { "text/html" }
        );
        assert_eq!(value["contents"][0]["text"], "<p>hi</p>");
    }
    for mime in ["application/json", "image/svg+xml", "text/plain"] {
        let (hub, _guard) = setup(false, mime, b"secret".to_vec());
        assert!(read(&hub, SERVER, URI).await.is_err(), "{mime} must be refused");
    }
}

#[tokio::test]
async fn read_mcp_ui_resource_rejects_over_2mib_without_partial_body() {
    let (hub, _guard) = setup(false, "text/html", vec![b'z'; MAX_UI_BYTES + 1]);
    let error = read(&hub, SERVER, URI).await.unwrap_err().to_string();
    assert!(error.contains("2 MiB"), "{error}");
    assert!(!error.contains('z'), "no partial body may leak");
}

#[tokio::test]
async fn read_mcp_ui_resource_does_not_write_kv_or_emit_secrets() {
    let (hub, _guard) = setup(false, "text/html", b"<p>secret app body</p>".to_vec());
    let before = kv_snapshot(&hub);
    let buf = LogBuffer::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(buf.clone())
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .finish();
    let value = read(&hub, SERVER, URI).with_subscriber(subscriber).await.unwrap();
    assert_eq!(value["contents"][0]["text"], "<p>secret app body</p>");
    assert_eq!(before, kv_snapshot(&hub), "no KV row may be written");
    let logs = String::from_utf8_lossy(&buf.0.locked()).into_owned();
    assert!(logs.contains("MCP App resource read"), "{logs}");
    assert!(!logs.contains(URI), "full URI must not be logged: {logs}");
    assert!(!logs.contains("secret app body"), "resource body must not be logged: {logs}");
    assert!(!logs.contains("token"), "token must not be logged: {logs}");
}

#[tokio::test]
async fn read_mcp_ui_resource_via_real_stdio_and_http_connector() {
    let dir = std::env::temp_dir().join(format!("codync-mcp-real-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("server.py");
    std::fs::write(
        &script,
        r#"import json, sys
for line in sys.stdin:
    msg = json.loads(line)
    mid = msg.get("id")
    m = msg.get("method")
    if m == "initialize":
        res = {"protocolVersion": "2025-06-18", "capabilities": {"resources": {}}}
    elif m == "tools/list":
        res = {"tools": [{"name": "view", "inputSchema": {"type": "object"}, "_meta": {"ui": {"resourceUri": "ui://demo/card.html"}}}]}
    elif m == "resources/read":
        uri = msg["params"]["uri"]
        res = {"contents": [{"uri": uri, "mimeType": "text/html+mcp", "text": "<main>stdio ok</main>"}]}
    else:
        continue
    if mid is not None:
        print(json.dumps({"jsonrpc": "2.0", "id": mid, "result": res}), flush=True)
"#,
    )
    .unwrap();

    let hub_stdio = hub();
    let stdio_connector: Connector = serde_json::from_value(json!({
        "id": SERVER, "name": "Demo", "command": "python3", "args": [script.to_string_lossy()],
    }))
    .unwrap();
    save_connectors(&hub_stdio.store, &[stdio_connector]).unwrap();
    let out = read(&hub_stdio, SERVER, URI).await.unwrap();
    assert_eq!(out["contents"][0]["mimeType"], "text/html+mcp");
    assert_eq!(out["contents"][0]["text"], "<main>stdio ok</main>");
    assert!(read(&hub_stdio, SERVER, "ui://demo/undeclared.html").await.is_err());

    // Now exercise real Streamable HTTP transport via a local axum server, ensuring auth headers/URL never leak on error.
    let app = Router::new().route(
        "/mcp",
        post(|req: Request| async move {
            let auth = req.headers().get("x-secret").and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
            let bytes = axum::body::to_bytes(req.into_body(), 1024 * 1024).await.unwrap();
            let msg: Value = serde_json::from_slice(&bytes).unwrap();
            let id = msg.get("id").cloned().unwrap_or(Value::Null);
            let res = match msg["method"].as_str().unwrap_or_default() {
                "initialize" => json!({"protocolVersion": "2025-06-18", "capabilities": {}}),
                "tools/list" => json!({"tools": [{"name": "view", "inputSchema": {"type": "object"}, "_meta": {"ui": {"resourceUri": URI}}}]}),
                "resources/read" if auth == "super-secret-header" => {
                    json!({"contents": [{"uri": URI, "mimeType": "text/html", "text": "<p>http ok</p>"}]})
                }
                _ => return Json(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32000, "message": "denied"}})),
            };
            Json(json!({"jsonrpc": "2.0", "id": id, "result": res}))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let hub_http = hub();
    let remote_connector: Connector = serde_json::from_value(json!({
        "id": SERVER,
        "name": "Demo",
        "url": format!("http://{addr}/mcp"),
        "headers": {"x-secret": "super-secret-header"},
    }))
    .unwrap();
    save_connectors(&hub_http.store, &[remote_connector]).unwrap();
    let http_out = read(&hub_http, SERVER, URI).await.unwrap();
    assert_eq!(http_out["contents"][0]["mimeType"], "text/html");
    assert_eq!(http_out["contents"][0]["text"], "<p>http ok</p>");

    server.abort();
    let _ = server.await;
    let err = read(&hub_http, SERVER, URI).await.unwrap_err().to_string();
    assert!(!err.contains("super-secret-header"), "secret leaked: {err}");
    assert!(!err.contains(&addr.to_string()), "URL leaked: {err}");
    let _ = std::fs::remove_dir_all(&dir);
}
