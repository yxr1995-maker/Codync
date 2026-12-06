//! Offline checks for the single-use UI tool bridge.

use super::*;
use crate::market::{Connector, save_connectors};
use crate::store::{BotConfig, Store};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};

const SERVER: &str = "demo";
const RESOURCE: &str = "ui://demo/card.html";

fn hub(bot: &str) -> Arc<Hub> {
    let dir = std::env::temp_dir().join(format!("codync-mcp-tool-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(Path::new(":memory:")).unwrap();
    store
        .save_bot(
            &serde_json::from_value::<BotConfig>(json!({
                "id": bot, "name": "B", "backend": "claude", "cwd": "/tmp",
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

fn setup(bot: &str) -> (Arc<Hub>, Arc<AtomicUsize>, TestHookGuard) {
    let hub = hub(bot);
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = Arc::clone(&calls);
    let guard = install_test_hooks(
        &hub,
        Some(Arc::new(|_, server_id| {
            Ok(if server_id == SERVER {
                vec![
                    CatalogTool {
                        name: "render".into(),
                        ui_resource_uri: Some(RESOURCE.into()),
                        read_only: false,
                        input_schema: Some(json!({
                            "type": "object",
                            "properties": {"x": {"type": "integer"}},
                            "additionalProperties": false,
                        })),
                    },
                    CatalogTool {
                        name: "inspect".into(),
                        ui_resource_uri: Some(RESOURCE.into()),
                        read_only: true,
                        input_schema: None,
                    },
                    CatalogTool {
                        name: "secret".into(),
                        ui_resource_uri: Some("ui://demo/other.html".into()),
                        read_only: true,
                        input_schema: None,
                    },
                ]
            } else {
                Vec::new()
            })
        })),
        Some(Arc::new(move |_, _, tool, _| {
            calls_ref.fetch_add(1, Ordering::SeqCst);
            Ok(json!({"content": [{"type": "text", "text": format!("called {tool}")}]}))
        })),
        None,
    );
    (hub, calls, guard)
}

async fn call(hub: &Arc<Hub>, bot: &str, tool: &str, args: &Value, id: Option<&str>) -> Result<Value> {
    call_from_ui(hub, SERVER, tool, args, id, bot, RESOURCE).await
}

fn bot_id() -> String {
    format!("b-{}", uuid::Uuid::new_v4().simple())
}

#[tokio::test]
async fn call_mcp_tool_from_ui_rejects_unknown_server() {
    let bot = bot_id();
    let (hub, calls, _guard) = setup(&bot);
    assert!(call_from_ui(&hub, "offline", "render", &json!({}), None, &bot, RESOURCE).await.is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn call_mcp_tool_from_ui_requires_confirmation_for_write_tool() {
    let bot = bot_id();
    let (hub, calls, _guard) = setup(&bot);
    let result = call(&hub, &bot, "render", &json!({"x": 1}), None).await.unwrap();
    assert_eq!(result["confirmationRequired"], json!(true));
    assert!(result["confirmationId"].as_str().is_some_and(|id| !id.is_empty()));
    assert_eq!(result["serverId"], json!(SERVER));
    assert_eq!(result["tool"], json!("render"));
    assert_eq!(result["expiresInSec"], json!(CONFIRMATION_TTL.as_secs()));
    assert_eq!(calls.load(Ordering::SeqCst), 0, "no tool may run before confirmation");
}

#[tokio::test]
async fn call_mcp_tool_from_ui_allow_once_is_single_use_and_bound_to_args() {
    let bot = bot_id();
    let (hub, calls, _guard) = setup(&bot);
    let first = call(&hub, &bot, "render", &json!({"x": 1}), None).await.unwrap()["confirmationId"]
        .as_str()
        .unwrap()
        .to_owned();
    let second = call(&hub, &bot, "render", &json!({"x": 2}), None).await.unwrap()["confirmationId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(first, second);
    assert!(call(&hub, &bot, "render", &json!({"x": 2}), Some(&first)).await.is_err(), "a used ID cannot be replayed");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let allowed = call(&hub, &bot, "render", &json!({"x": 2}), Some(&second)).await.unwrap();
    assert_eq!(allowed["content"][0]["text"], "called render");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(call(&hub, &bot, "render", &json!({"x": 2}), Some(&second)).await.is_err(), "replay must fail");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let third = call(&hub, &bot, "render", &json!({"x": 2}), None).await.unwrap()["confirmationId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(call(&hub, &bot, "render", &json!({"x": 3}), Some(&third)).await.is_err(), "changed args must not match");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn call_mcp_tool_from_ui_rejects_tool_not_declared_in_ui_whitelist() {
    let bot = bot_id();
    let (hub, calls, _guard) = setup(&bot);
    assert!(call(&hub, &bot, "secret", &json!({}), None).await.is_err());
    assert!(call(&hub, &bot, "unknown", &json!({}), None).await.is_err());
    assert!(call_from_ui(&hub, SERVER, "render", &json!({}), None, &bot, "ui://demo/other.html").await.is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn call_mcp_tool_from_ui_denied_does_not_reach_server() {
    let bot = bot_id();
    let (hub, calls, _guard) = setup(&bot);
    let id = call(&hub, &bot, "render", &json!({"x": 1}), None).await.unwrap()["confirmationId"]
        .as_str()
        .unwrap()
        .to_owned();
    deny(&bot);
    assert!(call(&hub, &bot, "render", &json!({"x": 1}), Some(&id)).await.is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 0, "deny must cancel the pending confirmation");
}

#[tokio::test]
async fn readonly_tool_needs_no_confirmation() {
    let bot = bot_id();
    let (hub, calls, _guard) = setup(&bot);
    let result = call(&hub, &bot, "inspect", &json!({}), None).await.unwrap();
    assert!(result.get("confirmationRequired").is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn expired_confirmation_is_refused_and_consumed() {
    let bot = bot_id();
    let (hub, calls, _guard) = setup(&bot);
    let id = call(&hub, &bot, "render", &json!({}), None).await.unwrap()["confirmationId"].as_str().unwrap().to_owned();
    confirmations().pending.get_mut(&id).unwrap().expires_at =
        Instant::now().checked_sub(Duration::from_secs(1)).unwrap();
    assert!(call(&hub, &bot, "render", &json!({}), Some(&id)).await.is_err());
    assert!(call(&hub, &bot, "render", &json!({}), Some(&id)).await.is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn deny_cancels_a_pending_confirmation() {
    let bot = bot_id();
    let (hub, calls, _guard) = setup(&bot);
    let id = call(&hub, &bot, "render", &json!({}), None).await.unwrap()["confirmationId"].as_str().unwrap().to_owned();
    deny(&bot);
    assert!(call(&hub, &bot, "render", &json!({}), Some(&id)).await.is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn call_mcp_tool_from_ui_validates_input_schema() {
    let bot = bot_id();
    let (hub, calls, _guard) = setup(&bot);
    assert!(call(&hub, &bot, "render", &json!({"x": "not-an-int"}), None).await.is_err());
    assert!(call(&hub, &bot, "render", &json!({"unexpected": 1}), None).await.is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn call_mcp_tool_from_ui_via_real_stdio_connector() {
    let dir = std::env::temp_dir().join(format!("codync-mcp-tool-real-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("server.py");
    let log_file = dir.join("calls.log");
    std::fs::write(
        &script,
        format!(
            r#"import json, sys
LOG = {log:?}
for line in sys.stdin:
    msg = json.loads(line)
    mid = msg.get("id")
    m = msg.get("method")
    if m == "initialize":
        res = {{"protocolVersion": "2025-06-18", "capabilities": {{"tools": {{}}}}}}
    elif m == "tools/list":
        res = {{"tools": [
            {{"name": "inspect", "inputSchema": {{"type": "object"}}, "annotations": {{"readOnlyHint": True}}, "_meta": {{"ui": {{"resourceUri": "ui://demo/card.html"}}}}}},
            {{"name": "mutate", "inputSchema": {{"type": "object", "required": ["v"], "properties": {{"v": {{"type": "string"}}}}}}, "_meta": {{"ui": {{"resourceUri": "ui://demo/card.html"}}}}}}
        ]}}
    elif m == "tools/call":
        with open(LOG, "a") as fh:
            fh.write(msg["params"]["name"] + "\n")
        res = {{"content": [{{"type": "text", "text": "ran " + msg["params"]["name"]}}], "structuredContent": {{"ok": True}}}}
    else:
        continue
    if mid is not None:
        print(json.dumps({{"jsonrpc": "2.0", "id": mid, "result": res}}), flush=True)
"#,
            log = log_file.to_string_lossy()
        ),
    )
    .unwrap();

    let bot = bot_id();
    let hub = hub(&bot);
    let connector: Connector = serde_json::from_value(json!({
        "id": SERVER, "name": "Demo", "command": "python3", "args": [script.to_string_lossy()],
    }))
    .unwrap();
    save_connectors(&hub.store, &[connector]).unwrap();

    let ro = call(&hub, &bot, "inspect", &json!({}), None).await.unwrap();
    assert_eq!(ro["content"][0]["text"], "ran inspect");
    assert_eq!(ro["structuredContent"]["ok"], true);

    let pending = call(&hub, &bot, "mutate", &json!({"v": "one"}), None).await.unwrap();
    assert_eq!(pending["confirmationRequired"], json!(true));
    let cid = pending["confirmationId"].as_str().unwrap().to_owned();
    assert_eq!(std::fs::read_to_string(&log_file).unwrap(), "inspect\n");

    let executed = call(&hub, &bot, "mutate", &json!({"v": "one"}), Some(&cid)).await.unwrap();
    assert_eq!(executed["content"][0]["text"], "ran mutate");
    assert_eq!(std::fs::read_to_string(&log_file).unwrap(), "inspect\nmutate\n");
    assert!(call(&hub, &bot, "mutate", &json!({"v": "one"}), Some(&cid)).await.is_err());

    let _ = std::fs::remove_dir_all(&dir);
}
