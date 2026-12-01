//! HTTP REST and `/channel` RPC handlers for plugin management, snapshots, and UI bundle assets.

use super::http::{ApiError, authorized, unauthorized};
use super::{error_status, str_arg};
use crate::hub::Hub;
use crate::plugins::UiAssetError;
use anyhow::Result;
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

/// RPC dispatch for `/channel` and `/api/<method>`.
pub(super) async fn call(hub: &Arc<Hub>, method: &str, b: Value) -> Result<ControlFlow<Value, Value>> {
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
        _ => return Ok(ControlFlow::Continue(b)),
    }))
}
