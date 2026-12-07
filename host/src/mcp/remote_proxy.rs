//! Built-in read-only cross-computer MCP discovery and call tools (`remote_mcp_tools`, `remote_mcp_call`).
//!
//! Offered on the host's `chat` MCP server and allowed under network ceilings because they strictly
//! invoke read-only (`readOnlyHint == true && destructiveHint != true`) tools on peer computers
//! without ever exposing credentials or local configs.

use crate::hub::Hub;
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::sync::Arc;

pub(crate) const TOOLS: [&str; 2] = ["remote_mcp_tools", "remote_mcp_call"];

pub(crate) fn tools() -> Vec<Value> {
    vec![
        json!({
            "name": TOOLS[0],
            "description": "Lists read-only MCP connectors and tools shared by peer computers on your network.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "computer": {
                        "type": "string",
                        "description": "Optional peer computer name (or '<computer>.<network>') to filter offers."
                    }
                }
            },
            "annotations": {"readOnlyHint": true}
        }),
        json!({
            "name": TOOLS[1],
            "description": "Calls a read-only MCP tool shared by a peer computer without accessing its credentials.",
            "inputSchema": {
                "type": "object",
                "required": ["computer", "connectorId", "toolName"],
                "properties": {
                    "computer": {
                        "type": "string",
                        "description": "Target peer computer name (e.g. 'desk' or 'desk.home')."
                    },
                    "connectorId": {
                        "type": "string",
                        "description": "Connector id listed by remote_mcp_tools."
                    },
                    "toolName": {
                        "type": "string",
                        "description": "Read-only tool name listed by remote_mcp_tools."
                    },
                    "arguments": {
                        "type": "object",
                        "description": "JSON object arguments passed to the remote MCP tool."
                    }
                }
            },
            "annotations": {"readOnlyHint": true}
        }),
    ]
}

fn non_empty_str<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("`{key}` is required"))
}

pub(crate) fn api_tools(hub: &Arc<Hub>, body: &Value) -> Result<Value> {
    if let Some(bot_id) = body.get("botId").filter(|v| !v.is_null()) {
        let bot_id = bot_id.as_str().context("`botId` must be a string")?;
        let _ = hub.store.bot(bot_id)?.filter(|r| !r.deleted).context("unknown bot")?;
        hub.ceilings.check_tool(bot_id, TOOLS[0])?;
    }
    let computer = body
        .get("arguments")
        .and_then(|a| a.get("computer"))
        .and_then(Value::as_str)
        .or_else(|| body.get("computer").and_then(Value::as_str));
    Ok(crate::network::mcp_proxy::list_remote_offers(hub, computer))
}

pub(crate) async fn api_call(hub: &Arc<Hub>, body: &Value) -> Result<Value> {
    let bot_id = non_empty_str(body, "botId")?;
    hub.ceilings.check_tool(bot_id, TOOLS[1])?;

    let (computer, connector_id, tool_name, arguments) = if body.get("name").and_then(Value::as_str) == Some(TOOLS[1]) {
        let args_obj = body.get("arguments").filter(|v| v.is_object()).context("`arguments` must be an object")?;
        (
            non_empty_str(args_obj, "computer")?,
            non_empty_str(args_obj, "connectorId")?,
            non_empty_str(args_obj, "toolName")?,
            args_obj.get("arguments").cloned().unwrap_or_else(|| json!({})),
        )
    } else {
        (
            non_empty_str(body, "computer")?,
            non_empty_str(body, "connectorId")?,
            non_empty_str(body, "toolName")?,
            body.get("arguments").cloned().unwrap_or_else(|| json!({})),
        )
    };

    let resp =
        crate::network::mcp_proxy::call_remote_mcp(hub, bot_id, computer, connector_id, tool_name, arguments).await?;
    if resp.ok {
        Ok(json!({
            "ok": true,
            "result": resp.result.unwrap_or(Value::Null),
            "truncated": resp.truncated,
        }))
    } else {
        let code = resp.error_code.map_or("internal", |c| c.as_str());
        let msg = resp.error.unwrap_or_else(|| "remote MCP call failed".to_owned());
        bail!("[{code}] {msg}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_tools_are_marked_read_only() {
        let listed = tools();
        assert_eq!(listed.len(), 2);
        for item in listed {
            assert_eq!(item["annotations"]["readOnlyHint"], Value::Bool(true));
        }
    }
}
