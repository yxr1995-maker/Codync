//! HTTP API: `POST /api/<method>` commands + `GET /events` SSE for this computer's own
//! apps and helpers (loopback + `Authorization: Bearer <token>`), and `GET /channel`, the
//! direct end-to-end encrypted channel phones use (see `channel`).

mod bots;
mod browser;
pub mod devices;
pub(crate) mod distill;
mod doc_revisions;
mod docx_tools;
pub(crate) mod event_lease;
mod events;
mod files;
mod folders;
mod group_kanban;
pub(crate) mod group_meta;
pub(crate) mod host;
mod http;
pub(crate) mod marketplace;
mod mcp;
pub(crate) mod mcp_ui;
mod network;
mod plugins;
mod profile_sync;
mod remote;
mod remote_share;
mod rotation;
mod workflows;
mod workspace;

pub use browser::browser_stream;
pub use events::{events_stream, term_events};
pub use http::router;

use crate::api::devices::{Caller, Forbidden};
use crate::hub::Hub;
use crate::market;
use crate::plugins::{BridgeError, PluginNotFoundError, UiAssetError};
use anyhow::{Result, anyhow};
use axum::http::StatusCode;
use serde_json::Value;
use std::ops::ControlFlow;
use std::sync::Arc;

/// `POST /api/<method>` with a method this host doesn't know (404, not 400).
#[derive(Debug)]
struct UnknownMethod;

impl std::fmt::Display for UnknownMethod {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("unknown method")
    }
}

impl std::error::Error for UnknownMethod {}

/// HTTP status and message for a failed call; channels send the same pair in `err`.
pub fn error_status(e: &anyhow::Error) -> (StatusCode, String) {
    if e.is::<UnknownMethod>() || e.is::<PluginNotFoundError>() {
        (StatusCode::NOT_FOUND, e.to_string())
    } else if let Some(bridge_err) = e.downcast_ref::<BridgeError>() {
        plugins::bridge_error_status(bridge_err)
    } else if let Some(ui_err) = e.downcast_ref::<UiAssetError>() {
        plugins::ui_error_status(ui_err)
    } else if let Some(mcp_ui_err) = e.downcast_ref::<mcp_ui::McpUiError>() {
        mcp_ui::error_status(mcp_ui_err)
    } else if let Some(sync_err) = e.downcast_ref::<crate::agent::profile_sync::ProfileSyncError>() {
        let status = if sync_err.conflict { StatusCode::CONFLICT } else { StatusCode::BAD_REQUEST };
        (status, sync_err.to_string())
    } else if let Some(share_err) = e.downcast_ref::<crate::network::remote_share::RemoteShareApiError>() {
        (share_err.status_code(), share_err.to_string())
    } else if let Some(browser_err) = e.downcast_ref::<crate::browser::BrowserError>() {
        (browser_err.status_code(), browser_err.to_string())
    } else if e.is::<Forbidden>() {
        (StatusCode::FORBIDDEN, e.to_string())
    } else if e.is::<crate::remote::cloud::Conflict>() {
        (StatusCode::CONFLICT, e.to_string())
    } else {
        // `{:#}` keeps the context chain ("starting `npx …`: No such file or directory").
        (StatusCode::BAD_REQUEST, format!("{e:#}"))
    }
}

fn str_arg<'a>(b: &'a Value, k: &str) -> Result<&'a str> {
    b[k].as_str().ok_or_else(|| anyhow!("`{k}` is required"))
}

const MAX_GROUP_ID_CHARS: usize = 64;

/// A group id from a request, checked against the store: path-free, short and an existing live group.
/// The group records (`group_kanban:`, `group_meta:`) share this check before they touch their keys.
pub(crate) fn validated_group_id(hub: &Hub, body: &Value) -> Result<String> {
    let id = str_arg(body, "groupId")?;
    if id.is_empty() || id.len() > MAX_GROUP_ID_CHARS || id.contains(['/', '\\', '\0']) || id.contains("..") {
        return Err(anyhow!("invalid `groupId`"));
    }
    let row = hub.store.bot(id)?.ok_or_else(|| anyhow!("group not found"))?;
    if !row.config.is_group() || row.deleted {
        return Err(anyhow!("group not found"));
    }
    Ok(id.to_owned())
}

/// A bot id from a request, checked against the store: path-free, short and an existing live non-group bot.
pub(crate) fn validated_bot_id(hub: &Hub, body: &Value) -> Result<String> {
    let id = str_arg(body, "botId")?;
    if id.is_empty()
        || id.len() > MAX_GROUP_ID_CHARS
        || id == "."
        || id.contains(['/', '\\', '\0'])
        || id.contains("..")
    {
        return Err(crate::browser::BrowserError::BadRequest("invalid `botId`".into()).into());
    }
    let row = hub.store.bot(id)?.ok_or_else(|| crate::browser::BrowserError::NotFound("bot not found".into()))?;
    if row.config.is_group() || row.deleted {
        return Err(crate::browser::BrowserError::NotFound("bot not found".into()).into());
    }
    Ok(id.to_owned())
}

/// An optional CAS guard from a request: `Some` when the caller named the revision it read, `None` for a plain save.
pub(crate) fn revision_arg(body: &Value) -> Result<Option<u64>> {
    match body.get("revision") {
        None => Ok(None),
        Some(value) => value.as_u64().map(Some).ok_or_else(|| anyhow!("`revision` must be a positive number")),
    }
}

/// Runs one API method for `caller` (permissions per spec §6.6).
pub async fn dispatch(hub: &Arc<Hub>, caller: &Caller, method: &str, b: Value) -> Result<Value> {
    devices::permit(caller, method)?;
    // Beside `a bot's agent changed`: which client asked for that change.
    if matches!(method, "updateBot" | "setChatModel")
        && let Some(backend) = b["backend"].as_str()
        && let Some(bot) = b["id"].as_str().or_else(|| b["botId"].as_str())
        && let Ok(Some(row)) = hub.store.bot(bot)
        && row.config.backend != backend
    {
        let source = match caller {
            Caller::Local => "local",
            Caller::Device { .. } => "device",
            Caller::Pairing { .. } => "pairing",
        };
        tracing::info!(method, source, backend, bot, "asked for a bot's agent");
    }
    // Observation gets a redacted copy: credentials in headers, env, values and tokens must
    // never reach analytics. `route` still receives the untouched request.
    let observed = if method == "browserInput" {
        None
    } else {
        crate::analytics::observe_call(hub, caller, method, &crate::analytics::redact_request(&b))
    };
    let result = route(hub, caller, method, b).await;
    let report = observed.and_then(|(event, properties)| match &result {
        Ok(answer) => crate::analytics::answered(event, properties, answer).map(|p| (event, p)),
        Err(error) => crate::analytics::failed(event, properties, error),
    });
    if let Some((event, properties)) = report {
        crate::analytics::capture(hub, event, properties);
    }
    result
}

async fn route(hub: &Arc<Hub>, caller: &Caller, method: &str, b: Value) -> Result<Value> {
    if method == "setIcon" {
        return crate::icons::set(hub, &b).await;
    }
    if method == "icons" {
        return Ok(serde_json::to_value(crate::icons::snapshot(&hub.store)?)?);
    }
    if method == "userAvatar" {
        return crate::icons::user_avatar(&hub.store);
    }
    if method == "setUserAvatar" {
        return crate::icons::set_user_avatar(hub, &b).await;
    }
    if method.contains("onnector")
        || method.starts_with("composio")
        || method == "setComposioKey"
        || method.starts_with("credential")
        // Only signing in reads the vault; other computer tools work without a keyring.
        || (method == "computerCall" && b["name"] == "type_login")
        || method.starts_with("voice")
        || matches!(method, "setVoiceKey" | "setVoiceServer")
        || matches!(
            method,
            "agentAuth" | "agentAuthenticate" | "setAgentEnv" | "setLoginProfileKeys" | "syncLoginProfilesEnv"
        )
    {
        market::vault::unlock(hub.clone()).await?;
    }
    if method == "readFile" {
        return files::read(hub, &b).await;
    }
    if let Some(result) = workspace::call(hub, caller, method, &b).await? {
        return Ok(result);
    }
    if let Some(result) = group_kanban::call(hub, method, &b)? {
        return Ok(result);
    }
    if let Some(result) = group_meta::call(hub, method, &b)? {
        return Ok(result);
    }
    if let Some(result) = profile_sync::call(hub, caller, method, &b).await? {
        return Ok(result);
    }
    if let Some(result) = remote_share::call(hub, caller, method, &b).await? {
        return Ok(result);
    }
    if let Some(result) = rotation::call(hub, caller, method, &b)? {
        return Ok(result);
    }
    // Each method group answers its own methods and hands the body back otherwise.
    let b = match plugins::call(hub, caller, method, b).await? {
        ControlFlow::Break(v) => return Ok(v),
        ControlFlow::Continue(b) => b,
    };
    let b = match host::call(hub, caller, method, b).await? {
        ControlFlow::Break(v) => return Ok(v),
        ControlFlow::Continue(b) => b,
    };
    let b = match browser::call(hub, caller, method, b).await? {
        ControlFlow::Break(v) => return Ok(v),
        ControlFlow::Continue(b) => b,
    };
    let b = match marketplace::call(hub, caller, method, b).await? {
        ControlFlow::Break(v) => return Ok(v),
        ControlFlow::Continue(b) => b,
    };
    let b = match mcp::call(hub, method, b)? {
        ControlFlow::Break(v) => return Ok(v),
        ControlFlow::Continue(b) => b,
    };
    let b = match mcp_ui::call(hub, caller, method, b).await? {
        ControlFlow::Break(v) => return Ok(v),
        ControlFlow::Continue(b) => b,
    };
    let b = match network::call(hub, method, b).await? {
        ControlFlow::Break(v) => return Ok(v),
        ControlFlow::Continue(b) => b,
    };
    let b = match workflows::call(hub, method, b).await? {
        ControlFlow::Break(v) => return Ok(v),
        ControlFlow::Continue(b) => b,
    };
    let b = match distill::call(hub, method, b).await? {
        ControlFlow::Break(v) => return Ok(v),
        ControlFlow::Continue(b) => b,
    };
    let b = match bots::call(hub, caller, method, b).await? {
        ControlFlow::Break(v) => return Ok(v),
        ControlFlow::Continue(b) => b,
    };
    match remote::call(hub, caller, method, b).await? {
        ControlFlow::Break(v) => Ok(v),
        ControlFlow::Continue(_) => Err(UnknownMethod.into()),
    }
}
