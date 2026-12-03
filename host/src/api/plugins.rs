//! HTTP REST and `/channel` RPC handlers for plugin management, snapshots, UI bundle assets,
//! and scoped short-lived Bridge Token / Bridge API access.

use super::devices::Caller;
use super::http::{ApiError, authorized, is_loopback, unauthorized};
use super::{error_status, str_arg};
use crate::hub::Hub;
use crate::plugins::{ALL_BRIDGE_SCOPES, BridgeError, UiAssetError};
use crate::store::Scope;
use anyhow::{Result, anyhow};
use axum::Json;
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::ops::ControlFlow;
use std::sync::Arc;

#[derive(Default, Deserialize)]
pub(super) struct ListQuery {
    since_rev: Option<u64>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RoutinesQuery {
    bot_id: Option<String>,
    #[serde(rename = "bot_id")]
    bot_id_snake: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct BridgeTokenQuery {
    bot_id: Option<String>,
    #[serde(rename = "bot_id")]
    bot_id_snake: Option<String>,
}

impl BridgeTokenQuery {
    fn bot_id(&self) -> Option<String> {
        self.bot_id.as_deref().or(self.bot_id_snake.as_deref()).map(str::to_owned)
    }
}

fn etag_matches(headers: &HeaderMap, rev: u64) -> bool {
    let Some(raw) = headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let expected = rev.to_string();
    raw.split(',').any(|part| {
        let trimmed = part.trim();
        let trimmed = trimmed.strip_prefix("W/").unwrap_or(trimmed).trim();
        let unquoted = trimmed.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(trimmed);
        unquoted == "*" || unquoted == expected
    })
}

fn should_return_not_modified(
    since_rev: Option<u64>,
    headers: &HeaderMap,
    current_rev: u64,
    has_plugins: bool,
) -> bool {
    if etag_matches(headers, current_rev) {
        return true;
    }
    since_rev.is_some_and(|since| since >= current_rev && !(since == 0 && has_plugins && current_rev == 0))
}

/// `GET /api/plugins` with optional `?since_rev=<u64>` and `If-None-Match` (`304 Not Modified` + `ETag`).
pub(super) async fn list(
    State(hub): State<Arc<Hub>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<ListQuery>,
) -> Response {
    if !authorized(&hub, &headers, peer) {
        return unauthorized().into_response();
    }
    let snap = match hub.plugins.snapshot(&hub.store) {
        Ok(snap) => snap,
        Err(err) => {
            let (status, msg) = error_status(&err);
            return ApiError(status, msg).into_response();
        }
    };
    let etag = format!("\"{}\"", snap.rev);
    if should_return_not_modified(q.since_rev, &headers, snap.rev, !snap.plugins.is_empty()) {
        return (StatusCode::NOT_MODIFIED, [(header::ETAG, etag)]).into_response();
    }
    (
        StatusCode::OK,
        [(header::ETAG, etag)],
        Json(json!({
            "type": "plugins.snapshot",
            "rev": snap.rev,
            "plugins": snap.plugins,
        })),
    )
        .into_response()
}

pub(super) async fn enable(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    if !authorized(&hub, &headers, peer) {
        return Err(unauthorized());
    }
    hub.plugins.enable(&hub, &id).await.and_then(|s| Ok(Json(serde_json::to_value(s)?))).map_err(|e| {
        let (status, msg) = error_status(&e);
        ApiError(status, msg)
    })
}

pub(super) async fn disable(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    if !authorized(&hub, &headers, peer) {
        return Err(unauthorized());
    }
    hub.plugins.disable(&hub, &id).await.and_then(|s| Ok(Json(serde_json::to_value(s)?))).map_err(|e| {
        let (status, msg) = error_status(&e);
        ApiError(status, msg)
    })
}

pub(super) async fn reload(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    if !authorized(&hub, &headers, peer) {
        return Err(unauthorized());
    }
    hub.plugins.reload(&hub, &id).await.and_then(|s| Ok(Json(serde_json::to_value(s)?))).map_err(|e| {
        let (status, msg) = error_status(&e);
        ApiError(status, msg)
    })
}

pub(super) async fn uninstall(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    if !authorized(&hub, &headers, peer) {
        return Err(unauthorized());
    }
    hub.plugins
        .uninstall(&hub, &id)
        .await
        .map(|snap| Json(json!({"type": "plugins.snapshot", "rev": snap.rev, "plugins": snap.plugins})))
        .map_err(|e| {
            let (status, msg) = error_status(&e);
            ApiError(status, msg)
        })
}

pub(super) async fn issue_bridge_token(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(query): Query<BridgeTokenQuery>,
) -> Result<Json<Value>, ApiError> {
    if !authorized(&hub, &headers, peer) {
        return Err(unauthorized());
    }
    hub.plugins.ensure_activated(&hub, &id).await.map_err(|e| {
        let (status, msg) = error_status(&e);
        ApiError(status, msg)
    })?;
    let bot_id = query.bot_id();
    let issued = hub.plugins.issue_bridge_token(&id, "local", ALL_BRIDGE_SCOPES, bot_id).map_err(|e| {
        let (status, msg) = error_status(&e);
        ApiError(status, msg)
    })?;
    Ok(Json(serde_json::to_value(issued).map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?))
}

/// Extracts `Authorization: Bridge <token>` on loopback only. NEVER accepts `Bearer <hub.token>`.
fn bridge_token_from_headers(headers: &HeaderMap, peer: SocketAddr) -> Result<&str, ApiError> {
    if !is_loopback(peer.ip()) {
        return Err(ApiError(StatusCode::UNAUTHORIZED, "bridge endpoint requires loopback".into()));
    }
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bridge "))
        .filter(|t| !t.is_empty())
        .ok_or_else(|| ApiError(StatusCode::UNAUTHORIZED, "missing or invalid bridge token".into()))
}

pub(super) fn bridge_error_status(err: &BridgeError) -> (StatusCode, String) {
    match err {
        BridgeError::Unauthorized(msg) => (StatusCode::UNAUTHORIZED, msg.clone()),
        BridgeError::Forbidden(msg) => (StatusCode::FORBIDDEN, msg.clone()),
        BridgeError::NotFound(msg) => (StatusCode::NOT_FOUND, msg.clone()),
        BridgeError::BadRequest(msg) => (StatusCode::BAD_REQUEST, msg.clone()),
        BridgeError::PayloadTooLarge(msg) => (StatusCode::PAYLOAD_TOO_LARGE, msg.clone()),
        BridgeError::Conflict(msg) => (StatusCode::CONFLICT, msg.clone()),
        BridgeError::Internal(err) => (StatusCode::INTERNAL_SERVER_ERROR, format!("{err:#}")),
    }
}

fn map_bridge_result(res: std::result::Result<Value, BridgeError>) -> Result<Json<Value>, ApiError> {
    res.map(Json).map_err(|e| {
        let (status, msg) = bridge_error_status(&e);
        ApiError(status, msg)
    })
}

pub(super) async fn bridge_bots(
    State(hub): State<Arc<Hub>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let token = bridge_token_from_headers(&headers, peer)?;
    map_bridge_result(hub.plugins.bridge_bots(&hub, token))
}

pub(super) async fn bridge_routines(
    State(hub): State<Arc<Hub>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<RoutinesQuery>,
) -> Result<Json<Value>, ApiError> {
    let token = bridge_token_from_headers(&headers, peer)?;
    let bot_id = q.bot_id.as_deref().or(q.bot_id_snake.as_deref());
    map_bridge_result(hub.plugins.bridge_routines(&hub, token, bot_id))
}

pub(super) async fn bridge_kv_list(
    State(hub): State<Arc<Hub>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let token = bridge_token_from_headers(&headers, peer)?;
    map_bridge_result(hub.plugins.bridge_kv_list(token))
}

pub(super) async fn bridge_kv_get(
    State(hub): State<Arc<Hub>>,
    Path(key): Path<String>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let token = bridge_token_from_headers(&headers, peer)?;
    map_bridge_result(hub.plugins.bridge_kv_get(token, &key))
}

pub(super) async fn bridge_kv_set(
    State(hub): State<Arc<Hub>>,
    Path(key): Path<String>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let token = bridge_token_from_headers(&headers, peer)?;
    let value = body.get("value").unwrap_or(&body);
    map_bridge_result(hub.plugins.bridge_kv_set(token, &key, value))
}

pub(super) async fn bridge_kv_remove(
    State(hub): State<Arc<Hub>>,
    Path(key): Path<String>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let token = bridge_token_from_headers(&headers, peer)?;
    map_bridge_result(hub.plugins.bridge_kv_remove(token, &key))
}

pub(super) async fn bridge_http_call(
    State(hub): State<Arc<Hub>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let token = bridge_token_from_headers(&headers, peer)?;
    let method =
        body["method"].as_str().ok_or_else(|| ApiError(StatusCode::BAD_REQUEST, "`method` is required".into()))?;
    map_bridge_result(hub.plugins.bridge_call(&hub, token, method, &body["params"]).await)
}

pub(super) async fn ui_index(
    State(hub): State<Arc<Hub>>,
    Path((id, hash)): Path<(String, String)>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    serve_ui_asset(&hub, &headers, peer, &id, &hash, "")
}

pub(super) async fn ui_asset(
    State(hub): State<Arc<Hub>>,
    Path((id, hash, path)): Path<(String, String, String)>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    serve_ui_asset(&hub, &headers, peer, &id, &hash, &path)
}

fn serve_ui_asset(hub: &Hub, headers: &HeaderMap, peer: SocketAddr, id: &str, hash: &str, path: &str) -> Response {
    if !authorized(hub, headers, peer) {
        return unauthorized().into_response();
    }
    match hub.plugins.read_ui_asset(id, hash, path) {
        Ok(asset) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, asset.content_type), (header::CACHE_CONTROL, asset.cache_control)],
            asset.bytes,
        )
            .into_response(),
        Err(err) => {
            let (status, msg) = ui_error_status(&err);
            ApiError(status, msg).into_response()
        }
    }
}

pub(super) fn ui_error_status(err: &UiAssetError) -> (StatusCode, String) {
    match err {
        UiAssetError::InvalidPath(msg) => (StatusCode::BAD_REQUEST, msg.clone()),
        UiAssetError::ForbiddenPath(msg) => (StatusCode::FORBIDDEN, msg.clone()),
        UiAssetError::NotFound(msg) => (StatusCode::NOT_FOUND, msg.clone()),
        UiAssetError::PayloadTooLarge(msg) => (StatusCode::PAYLOAD_TOO_LARGE, msg.clone()),
        UiAssetError::Internal(err) => (StatusCode::INTERNAL_SERVER_ERROR, format!("{err:#}")),
    }
}

fn caller_bridge_profile(caller: &Caller) -> (String, &'static [&'static str]) {
    match caller {
        Caller::Local => ("local".to_owned(), ALL_BRIDGE_SCOPES),
        Caller::Device { key, scopes } => {
            let allowed = if scopes.contains(&Scope::Control) { ALL_BRIDGE_SCOPES } else { &[] };
            (format!("device:{key}"), allowed)
        }
        Caller::Pairing { key } => (format!("pairing:{key}"), &[]),
    }
}

/// RPC dispatch for `/channel` and `/api/<method>`.
pub(super) async fn call(hub: &Arc<Hub>, caller: &Caller, method: &str, b: Value) -> Result<ControlFlow<Value, Value>> {
    Ok(ControlFlow::Break(match method {
        "pluginsSnapshot" => {
            let snap = hub.plugins.snapshot(&hub.store)?;
            let since_rev = b["sinceRev"].as_u64();
            let unchanged = since_rev
                .is_some_and(|since| since >= snap.rev && !(since == 0 && !snap.plugins.is_empty() && snap.rev == 0));
            if unchanged {
                json!({
                    "type": "plugins.snapshot",
                    "rev": snap.rev,
                    "unchanged": true,
                })
            } else {
                json!({
                    "type": "plugins.snapshot",
                    "rev": snap.rev,
                    "plugins": snap.plugins,
                })
            }
        }
        "pluginUiResource" => {
            let uri = str_arg(&b, "uri")?;
            let asset = hub.plugins.read_ui_resource(hub, uri).await?;
            json!({
                "contents": [{
                    "uri": uri,
                    "mimeType": if std::path::Path::new(uri).extension().is_some_and(|ext| ext.eq_ignore_ascii_case("html")) { "text/html;profile=mcp-app" } else { asset.content_type },
                    "text": String::from_utf8_lossy(&asset.bytes),
                }],
            })
        }
        "pluginUiAsset" => {
            let id = str_arg(&b, "id")?;
            let hash = str_arg(&b, "hash")?;
            let path = b["path"].as_str().unwrap_or("");
            let asset = hub.plugins.read_ui_asset(id, hash, path)?;
            json!({
                "contentType": asset.content_type,
                "cacheControl": asset.cache_control,
                "encoding": "base64",
                "body": STANDARD.encode(&asset.bytes),
            })
        }
        "pluginEnable" => {
            let id = str_arg(&b, "id")?;
            serde_json::to_value(hub.plugins.enable(hub, id).await?)?
        }
        "pluginDisable" => {
            let id = str_arg(&b, "id")?;
            serde_json::to_value(hub.plugins.disable(hub, id).await?)?
        }
        "pluginReload" => {
            let id = str_arg(&b, "id")?;
            serde_json::to_value(hub.plugins.reload(hub, id).await?)?
        }
        "pluginUninstall" => {
            let id = str_arg(&b, "id")?;
            let snap = hub.plugins.uninstall(hub, id).await?;
            json!({"type": "plugins.snapshot", "rev": snap.rev, "plugins": snap.plugins})
        }
        "pluginBridgeToken" => {
            let id = str_arg(&b, "id")?;
            let (caller_kind, allowed_scopes) = caller_bridge_profile(caller);
            let bound_bot_id = b["botId"].as_str().or_else(|| b["bot_id"].as_str()).map(str::to_owned);
            hub.plugins.ensure_activated(hub, id).await?;
            serde_json::to_value(hub.plugins.issue_bridge_token(id, &caller_kind, allowed_scopes, bound_bot_id)?)?
        }
        "pluginGetSettings" => {
            let id = str_arg(&b, "pluginId")?;
            hub.plugins.get_plugin_settings(id).map_err(anyhow::Error::new)?
        }
        "pluginSetSettings" => {
            let id = str_arg(&b, "pluginId")?;
            let value = b.get("value").ok_or_else(|| anyhow!("`value` is required"))?;
            hub.plugins.set_plugin_settings(id, value).map_err(anyhow::Error::new)?
        }
        "pluginBridgeCall" => {
            let token = b["bridgeToken"]
                .as_str()
                .or_else(|| b["token"].as_str())
                .ok_or_else(|| anyhow!("`bridgeToken` is required"))?;
            let bridge_method = str_arg(&b, "method")?;
            hub.plugins.bridge_call(hub, token, bridge_method, &b["params"]).await.map_err(anyhow::Error::new)?
        }
        _ => return Ok(ControlFlow::Continue(b)),
    }))
}
