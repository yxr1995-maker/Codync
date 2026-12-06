//! The outside apps the user lets drive this computer's work over MCP (`chat::team::control::clients`). Giving an app
//! access and widening it are decided at the computer (`devices::LOCAL_ONLY`); a phone may
//! list the apps and take one's access away.

use super::str_arg;
use crate::chat::team::control::clients;
use crate::hub::Hub;
use crate::mcp::{tool_bridge, ui_resource};
use anyhow::bail;
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::ops::ControlFlow;
use std::sync::Arc;

const MAX_ARGUMENTS_BYTES: usize = 256 * 1024;

pub(super) async fn call(hub: &Arc<Hub>, method: &str, b: Value) -> Result<ControlFlow<Value, Value>> {
    let grant = |b: &Value| serde_json::from_value::<clients::Grant>(b.clone()).context("an app's access");
    Ok(ControlFlow::Break(match method {
        "mcpClients" => clients::list(&hub.store),
        // The token is in this answer only: it is never kept, logged or shown again.
        "mcpClientCreate" => {
            let (client, token) = clients::create(hub, grant(&b)?)?;
            json!({"client": client, "command": clients::command(&token), "token": token})
        }
        "mcpClientUpdate" => json!({"client": clients::update(hub, str_arg(&b, "id")?, grant(&b)?)?}),
        "mcpClientRevoke" => {
            clients::revoke(hub, str_arg(&b, "id")?)?;
            json!({})
        }
        "readMcpUiResource" => {
            let server_id = str_arg(&b, "serverId")?;
            let uri = str_arg(&b, "uri")?;
            ui_resource::read(hub, server_id, uri).await?
        }
        "callMcpToolFromUi" => {
            let server_id = str_arg(&b, "serverId")?;
            let tool = str_arg(&b, "tool")?;
            let arguments = match b.get("arguments") {
                None | Some(Value::Null) => json!({}),
                Some(val) => val.clone(),
            };
            if !arguments.is_object()
                || serde_json::to_vec(&arguments).is_ok_and(|bytes| bytes.len() > MAX_ARGUMENTS_BYTES)
            {
                bail!("invalid tool arguments");
            }
            let confirmation_id = match b.get("confirmationId") {
                None | Some(Value::Null) => None,
                Some(Value::String(id)) => Some(id.as_str()),
                Some(_) => bail!("invalid confirmationId"),
            };
            let origin = b.get("origin").context("origin is required")?;
            let bot_id = origin["botId"].as_str().context("origin.botId is required")?;
            let resource_uri = origin["resourceUri"].as_str().context("origin.resourceUri is required")?;
            if let Some(computer_id) = origin.get("computerId") {
                let computer_id = computer_id.as_str().context("invalid origin.computerId")?;
                if !computer_id.is_empty() && computer_id.len() > 128 {
                    bail!("invalid origin.computerId");
                }
            }
            tool_bridge::call_from_ui(hub, server_id, tool, &arguments, confirmation_id, bot_id, resource_uri).await?
        }
        _ => return Ok(ControlFlow::Continue(b)),
    }))
}

#[cfg(test)]
#[path = "mcp_ui_tests.rs"]
mod tests;
