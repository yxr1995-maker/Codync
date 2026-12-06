//! The new RPCs go through `api::dispatch`'s existing redaction and analytics observation layer.

use crate::LockExt;
use crate::analytics::{observe_call, redact_request};
use crate::api::devices::Caller;
use crate::api::dispatch;
use crate::hub::Hub;
use crate::market::{Connector, save_connectors};
use crate::mcp::tool_bridge::{CatalogTool, install_test_hooks};
use crate::store::{BotConfig, Store};
use serde_json::{Value, json};
use std::io::Write;
use std::sync::{Arc, Mutex};
use tracing::instrument::WithSubscriber as _;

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

#[tokio::test]
async fn mcp_app_rpc_dispatch_uses_existing_redaction() {
    let dir = std::env::temp_dir().join(format!("codync-api-mcp-{}", uuid::Uuid::new_v4()));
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
        "id": "demo", "name": "Demo", "command": "mcp-demo", "args": [],
    }))
    .unwrap();
    save_connectors(&hub.store, &[connector]).unwrap();

    let _guard = install_test_hooks(
        &hub,
        Some(Arc::new(|_, server_id| {
            Ok(if server_id == "demo" {
                vec![CatalogTool {
                    name: "inspect".into(),
                    ui_resource_uri: Some("ui://demo/card.html".into()),
                    read_only: true,
                    input_schema: None,
                }]
            } else {
                Vec::new()
            })
        })),
        Some(Arc::new(|_, _, tool, _| Ok(json!({"content": [{"type": "text", "text": format!("called {tool}")}]})))),
        Some(Arc::new(|_, _, _| Ok(("text/html".into(), b"<p>secret-html-body</p>".to_vec())))),
    );

    let read_body = json!({"serverId": "demo", "uri": "ui://demo/card.html"});
    let call_body = json!({
        "serverId": "demo",
        "tool": "inspect",
        "origin": {"botId": "b", "resourceUri": "ui://demo/card.html", "computerId": "c1"},
        "arguments": {"secret": "secret-argument", "token": "secret-token"},
    });

    let observed = redact_request(&call_body);
    let redacted_text = observed.to_string();
    assert!(!redacted_text.contains("secret-argument") && !redacted_text.contains("secret-token"), "{redacted_text}");
    assert_eq!(call_body["arguments"]["secret"], json!("secret-argument"), "the live request is untouched");
    assert!(observe_call(&hub, &Caller::Local, "readMcpUiResource", &redact_request(&read_body)).is_none());
    assert!(observe_call(&hub, &Caller::Local, "callMcpToolFromUi", &observed).is_none());

    let buf = LogBuffer::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(buf.clone())
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .finish();

    let (res_read, res_call): (Value, Value) = async {
        let r = dispatch(&hub, &Caller::Local, "readMcpUiResource", read_body).await.unwrap();
        let c = dispatch(&hub, &Caller::Local, "callMcpToolFromUi", call_body).await.unwrap();
        (r, c)
    }
    .with_subscriber(subscriber)
    .await;

    assert_eq!(res_read["contents"][0]["text"], "<p>secret-html-body</p>");
    assert_eq!(res_call["content"][0]["text"], "called inspect");

    let logs = String::from_utf8_lossy(&buf.0.locked()).into_owned();
    assert!(!logs.contains("ui://demo/card.html"), "resourceUri leaked to logs: {logs}");
    assert!(!logs.contains("secret-html-body"), "resource body leaked to logs: {logs}");
    assert!(!logs.contains("secret-argument") && !logs.contains("secret-token"), "arguments leaked to logs: {logs}");

    let _ = std::fs::remove_dir_all(&dir);
}
