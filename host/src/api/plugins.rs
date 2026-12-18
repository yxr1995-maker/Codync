//! HTTP REST and `/channel` RPC handlers for plugin management, snapshots, UI bundle assets,
//! and scoped short-lived Bridge Token / Bridge API access.

use super::devices::Caller;
use super::http::{ApiError, authorized, is_loopback, unauthorized};
use super::{error_status, str_arg};
use crate::hub::Hub;
use crate::plugins::{
    ALL_BRIDGE_SCOPES, BridgeError, InstallAction, InstallPluginRequest, PluginManager, UiAssetError,
};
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
pub(super) struct InstallBody {
    source: String,
    #[serde(default)]
    subpath: Option<String>,
    #[serde(default)]
    overwrite: bool,
    #[serde(default = "default_enable")]
    enable: bool,
    #[serde(default)]
    action: Option<InstallAction>,
}

fn default_enable() -> bool {
    true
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

pub(super) async fn install(
    State(hub): State<Arc<Hub>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<InstallBody>,
) -> Result<Json<Value>, ApiError> {
    if !authorized(&hub, &headers, peer) {
        return Err(unauthorized());
    }
    install_with_manager(&hub.plugins, &hub, &Caller::Local, body).await.map(Json).map_err(|e| {
        let (status, msg) = error_status(&e);
        ApiError(status, msg)
    })
}

async fn install_with_manager(
    mgr: &Arc<PluginManager>,
    hub: &Arc<Hub>,
    caller: &Caller,
    body: InstallBody,
) -> Result<Value> {
    if !matches!(caller, Caller::Local) {
        return Err(anyhow::Error::new(super::devices::Forbidden));
    }
    let res = mgr
        .install(
            hub,
            InstallPluginRequest {
                source: body.source,
                subpath: body.subpath,
                overwrite: body.overwrite,
                enable: body.enable,
                action: body.action,
            },
        )
        .await?;
    Ok(serde_json::to_value(res)?)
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
        .map(|snap| {
            let mut value = json!({"type": "plugins.snapshot", "rev": snap.rev, "plugins": snap.plugins});
            if let Some(bundle) = snap.bundle {
                value["bundle"] = bundle;
            }
            Json(value)
        })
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
        "pluginInstall" => {
            if !matches!(caller, Caller::Local) {
                return Err(anyhow::Error::new(super::devices::Forbidden));
            }
            let body: InstallBody =
                serde_json::from_value(b).map_err(|e| anyhow!("invalid pluginInstall payload: {e}"))?;
            install_with_manager(&hub.plugins, hub, caller, body).await?
        }
        "pluginUninstall" => {
            let id = str_arg(&b, "id")?;
            let snap = hub.plugins.uninstall(hub, id).await?;
            let mut value = json!({"type": "plugins.snapshot", "rev": snap.rev, "plugins": snap.plugins});
            if let Some(bundle) = snap.bundle {
                value["bundle"] = bundle;
            }
            value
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analytics::{answered, observe_call};
    use crate::api::{dispatch, error_status};
    use crate::store::Store;
    use std::path::PathBuf;
    use uuid::Uuid;

    struct TempDirGuard(PathBuf);

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn test_hub(dir: &std::path::Path) -> Arc<Hub> {
        let store = Store::open(std::path::Path::new(":memory:")).expect("in-memory store");
        let identity = crate::remote::identity::Identity::load_or_create(dir).expect("identity");
        Hub::new(store, "api-plugin-install-test".into(), identity, "test".into(), 0)
    }

    fn write_sample_plugin(dir: &std::path::Path, id: &str, version: &str) {
        std::fs::create_dir_all(dir).unwrap();
        let entry = dir.join("run.sh");
        std::fs::write(&entry, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&entry, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let manifest = json!({
            "id": id,
            "name": "API Sample Plugin",
            "version": version,
            "apiVersion": "codync/plugin/v2",
            "entry": "run.sh"
        });
        std::fs::write(dir.join("plugin.json"), serde_json::to_string_pretty(&manifest).unwrap()).unwrap();
    }

    #[tokio::test]
    async fn plugin_install_rejects_remote_device_and_handles_conflict_and_analytics() {
        let temp = TempDirGuard(std::env::temp_dir().join(format!("codync-api-plug-install-{}", Uuid::new_v4())));
        let plugins_root = temp.0.join("plugins");
        let src_dir = temp.0.join("src-v1");
        let src_v2 = temp.0.join("src-v2");
        write_sample_plugin(&src_dir, "demo.api", "1.0.0");
        write_sample_plugin(&src_v2, "demo.api", "2.0.0");

        let hub = test_hub(&temp.0);
        let mgr = PluginManager::new(plugins_root, hub.events.clone());

        let device = Caller::Device { key: "phone-1".into(), scopes: vec![Scope::Control, Scope::Screen] };
        let pairing = Caller::Pairing { key: "pair-1".into() };

        for remote in [&device, &pairing] {
            let err = dispatch(&hub, remote, "pluginInstall", json!({"source": src_dir.to_string_lossy()}))
                .await
                .unwrap_err();
            let (status, _) = error_status(&err);
            assert_eq!(status, StatusCode::FORBIDDEN, "remote caller must receive 403 Forbidden");

            let direct_err = install_with_manager(
                &mgr,
                &hub,
                remote,
                InstallBody {
                    source: src_dir.to_string_lossy().into_owned(),
                    subpath: None,
                    overwrite: false,
                    enable: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
            assert_eq!(error_status(&direct_err).0, StatusCode::FORBIDDEN);
        }

        // HTTP endpoint rejects invalid token and non-loopback peer with 401.
        let bad_peer: SocketAddr = "203.0.113.10:4444".parse().unwrap();
        let mut bad_headers = HeaderMap::new();
        bad_headers.insert(header::AUTHORIZATION, "Bearer wrong-token".parse().unwrap());
        let http_err = install(
            State(Arc::clone(&hub)),
            ConnectInfo(bad_peer),
            bad_headers,
            Json(InstallBody {
                source: src_dir.to_string_lossy().into_owned(),
                subpath: None,
                overwrite: false,
                enable: true,
                ..Default::default()
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(http_err.0, StatusCode::UNAUTHORIZED);

        // Local install succeeds.
        let answer = install_with_manager(
            &mgr,
            &hub,
            &Caller::Local,
            InstallBody {
                source: src_dir.to_string_lossy().into_owned(),
                subpath: None,
                overwrite: false,
                enable: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(answer["plugin"]["id"], "demo.api");
        assert_eq!(answer["plugin"]["version"], "1.0.0");

        // Re-install without overwrite yields 409 Conflict.
        let conflict_err = install_with_manager(
            &mgr,
            &hub,
            &Caller::Local,
            InstallBody {
                source: src_v2.to_string_lossy().into_owned(),
                subpath: None,
                overwrite: false,
                enable: true,
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
        assert_eq!(error_status(&conflict_err).0, StatusCode::CONFLICT);

        // Overwrite replaces cleanly.
        let upgraded = install_with_manager(
            &mgr,
            &hub,
            &Caller::Local,
            InstallBody {
                source: src_v2.to_string_lossy().into_owned(),
                subpath: None,
                overwrite: true,
                enable: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(upgraded["plugin"]["version"], "2.0.0");

        // Analytics sanitization check: never leaks raw source URL, local path, or plugin id.
        let local_req = json!({"source": "/Users/secret/path/my-plugin", "overwrite": false});
        let (ev_local, props_local) = observe_call(&hub, &Caller::Local, "pluginInstall", &local_req).unwrap();
        let props_local = answered(ev_local, props_local, &answer).unwrap();
        assert_eq!(props_local["action"], "installed");
        assert_eq!(props_local["kind"], "local");
        assert_eq!(props_local["overwrite"], false);
        assert_eq!(props_local["enabled"], true);
        let serialized_local = serde_json::to_string(&props_local).unwrap();
        assert!(!serialized_local.contains("/Users/secret"));
        assert!(!serialized_local.contains("demo.api"));

        let gh_req = json!({"source": "https://github.com/acme/private-repo", "overwrite": true});
        let (ev_gh, props_gh) = observe_call(&hub, &Caller::Local, "pluginInstall", &gh_req).unwrap();
        let props_gh = answered(ev_gh, props_gh, &upgraded).unwrap();
        assert_eq!(props_gh["kind"], "github");
        assert_eq!(props_gh["overwrite"], true);
        let serialized_gh = serde_json::to_string(&props_gh).unwrap();
        assert!(!serialized_gh.contains("github.com"));
        assert!(!serialized_gh.contains("private-repo"));
    }
}
