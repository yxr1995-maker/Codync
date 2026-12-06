//! End-to-end test for Step 4A (`readMcpUiResource` and `callMcpToolFromUi`) against a real `codync-host`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "integration tests report failures by panicking"
)]

mod common;

use common::host::Host;
use serde_json::{Value, json};
use std::path::Path;

fn write_ui_mcp_server(path: &Path, count_file: &Path) {
    let count_path = count_file.to_string_lossy().replace('\\', "\\\\").replace('\'', "\\'");
    let script = format!(
        r#"import json
import pathlib
import sys

COUNT_FILE = pathlib.Path('{count_path}')
TOOLS = [
    {{
        "name": "inspect_item",
        "description": "Read-only inspection tool",
        "annotations": {{"readOnlyHint": True}},
        "inputSchema": {{
            "type": "object",
            "properties": {{"id": {{"type": "string"}}}},
            "required": ["id"],
            "additionalProperties": False,
        }},
        "_meta": {{"ui": {{"resourceUri": "ui://demo/card.html"}}}},
    }},
    {{
        "name": "update_item",
        "description": "Mutating update tool",
        "annotations": {{"readOnlyHint": False}},
        "inputSchema": {{
            "type": "object",
            "properties": {{"id": {{"type": "string"}}, "value": {{"type": "number"}}}},
            "required": ["id", "value"],
            "additionalProperties": False,
        }},
        "_meta": {{"ui": {{"resourceUri": "ui://demo/card.html"}}}},
    }},
]

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    if "id" not in msg:
        continue
    req_id = msg["id"]
    method = msg.get("method")
    params = msg.get("params") or {{}}
    if method == "initialize":
        result = {{
            "protocolVersion": "2025-06-18",
            "capabilities": {{"tools": {{}}, "resources": {{}}}},
            "serverInfo": {{"name": "ui-demo", "version": "1"}},
        }}
    elif method == "tools/list":
        result = {{"tools": TOOLS}}
    elif method == "resources/read":
        if params.get("uri") == "ui://demo/card.html":
            result = {{
                "contents": [{{
                    "uri": "ui://demo/card.html",
                    "mimeType": "text/html+mcp",
                    "text": "<div>MCP App Card</div>",
                }}]
            }}
        else:
            print(json.dumps({{"jsonrpc": "2.0", "id": req_id, "error": {{"message": "not found"}}}}), flush=True)
            continue
    elif method == "tools/call":
        name = params.get("name")
        args = params.get("arguments") or {{}}
        if name == "inspect_item":
            result = {{"content": [{{"type": "text", "text": f"inspected:{{args.get('id')}}"}}]}}
        elif name == "update_item":
            prev = int(COUNT_FILE.read_text()) if COUNT_FILE.exists() else 0
            COUNT_FILE.write_text(str(prev + 1))
            result = {{"content": [{{"type": "text", "text": f"updated:{{args.get('id')}}={{args.get('value')}}"}}]}}
        else:
            print(json.dumps({{"jsonrpc": "2.0", "id": req_id, "error": {{"message": "unknown tool"}}}}), flush=True)
            continue
    else:
        result = {{}}
    print(json.dumps({{"jsonrpc": "2.0", "id": req_id, "result": result}}), flush=True)
"#
    );
    std::fs::write(path, script).unwrap();
}

#[tokio::test]
async fn mcp_ui_resource_and_tool_bridge_e2e() {
    if common::python_missing() {
        return;
    }

    let host = Host::start().await;
    let script_path = host.home.join("ui_mcp_server.py");
    let count_file = host.home.join("write_count.txt");
    write_ui_mcp_server(&script_path, &count_file);

    let installed = host
        .call(
            "installConnector",
            json!({
                "name": "UiDemo",
                "command": common::python(),
                "args": ["-u", script_path],
            }),
        )
        .await;
    let server_id = installed["connector"]["id"].as_str().unwrap().to_owned();
    let bot_id = host.bot("UiBot", "ask").await;

    let read_res = host.call("readMcpUiResource", json!({"serverId": server_id, "uri": "ui://demo/card.html"})).await;
    assert_eq!(
        read_res,
        json!({
            "contents": [{
                "uri": "ui://demo/card.html",
                "mimeType": "text/html+mcp",
                "text": "<div>MCP App Card</div>",
            }]
        })
    );

    let traversal_err =
        host.refused("readMcpUiResource", json!({"serverId": server_id, "uri": "ui://demo/../secret.html"})).await;
    assert_ne!(traversal_err, "");
    let scheme_err =
        host.refused("readMcpUiResource", json!({"serverId": server_id, "uri": "file:///etc/passwd"})).await;
    assert_ne!(scheme_err, "");
    let undeclared_err =
        host.refused("readMcpUiResource", json!({"serverId": server_id, "uri": "ui://demo/other.html"})).await;
    assert_ne!(undeclared_err, "");

    let origin = json!({"botId": bot_id, "resourceUri": "ui://demo/card.html"});
    let inspect_res = host
        .call(
            "callMcpToolFromUi",
            json!({
                "serverId": server_id,
                "tool": "inspect_item",
                "arguments": {"id": "item-1"},
                "confirmationId": Value::Null,
                "origin": origin,
            }),
        )
        .await;
    assert_eq!(inspect_res["content"][0]["text"], "inspected:item-1");

    let validation_err = host
        .refused(
            "callMcpToolFromUi",
            json!({
                "serverId": server_id,
                "tool": "inspect_item",
                "arguments": {},
                "origin": origin,
            }),
        )
        .await;
    assert_ne!(validation_err, "");

    let pending = host
        .call(
            "callMcpToolFromUi",
            json!({
                "serverId": server_id,
                "tool": "update_item",
                "arguments": {"id": "item-1", "value": 42},
                "confirmationId": Value::Null,
                "origin": origin,
            }),
        )
        .await;
    assert_eq!(pending["confirmationRequired"], true);
    assert_eq!(pending["expiresInSec"], 60);
    let confirmation_id = pending["confirmationId"].as_str().unwrap().to_owned();
    assert!(!count_file.exists(), "write tool must not run before confirmation");

    let mismatch_err = host
        .refused(
            "callMcpToolFromUi",
            json!({
                "serverId": server_id,
                "tool": "update_item",
                "arguments": {"id": "item-1", "value": 99},
                "confirmationId": confirmation_id,
                "origin": origin,
            }),
        )
        .await;
    assert_ne!(mismatch_err, "");
    assert!(!count_file.exists(), "mismatched confirmation must not execute");

    let spent_after_mismatch = host
        .refused(
            "callMcpToolFromUi",
            json!({
                "serverId": server_id,
                "tool": "update_item",
                "arguments": {"id": "item-1", "value": 42},
                "confirmationId": confirmation_id,
                "origin": origin,
            }),
        )
        .await;
    assert_ne!(spent_after_mismatch, "");
    assert!(!count_file.exists(), "failed confirmation attempt must invalidate the single-use ID");

    let pending_fresh = host
        .call(
            "callMcpToolFromUi",
            json!({
                "serverId": server_id,
                "tool": "update_item",
                "arguments": {"id": "item-1", "value": 42},
                "confirmationId": Value::Null,
                "origin": origin,
            }),
        )
        .await;
    let confirmation_id = pending_fresh["confirmationId"].as_str().unwrap().to_owned();

    let confirmed = host
        .call(
            "callMcpToolFromUi",
            json!({
                "serverId": server_id,
                "tool": "update_item",
                "arguments": {"id": "item-1", "value": 42},
                "confirmationId": confirmation_id,
                "origin": origin,
            }),
        )
        .await;
    assert_eq!(confirmed["content"][0]["text"], "updated:item-1=42");
    assert_eq!(std::fs::read_to_string(&count_file).unwrap(), "1");

    let replay_err = host
        .refused(
            "callMcpToolFromUi",
            json!({
                "serverId": server_id,
                "tool": "update_item",
                "arguments": {"id": "item-1", "value": 42},
                "confirmationId": confirmation_id,
                "origin": origin,
            }),
        )
        .await;
    assert_ne!(replay_err, "");
    assert_eq!(std::fs::read_to_string(&count_file).unwrap(), "1");
}
