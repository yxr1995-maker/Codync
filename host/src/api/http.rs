//! HTTP routes: bearer-token checks for this computer's apps, SSE streams, the channel
//! upgrade, OAuth callbacks and local routine webhooks.

use super::devices::Caller;
use super::{browser_stream as open_browser_stream, dispatch, error_status, events_stream, term_events};
use crate::hub::Hub;
use crate::remote::crypto;
use crate::{market, usage};
use axum::body::{Body, Bytes};
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::header::CONTENT_LENGTH;
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use futures::{Stream, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub fn router(hub: Arc<Hub>) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/hooks/routines/{id}", post(routine_hook))
        .route("/hooks/workflows/{id}", post(workflow_hook))
        .route("/events", get(events))
        .route("/api/plugins", get(super::plugins::list))
        .route("/api/plugins/install", post(super::plugins::install))
        .route("/api/plugins/{id}/enable", post(super::plugins::enable))
        .route("/api/plugins/{id}/disable", post(super::plugins::disable))
        .route("/api/plugins/{id}/reload", post(super::plugins::reload))
        .route("/api/plugins/{id}/uninstall", post(super::plugins::uninstall))
        .route("/api/plugins/{id}/bridge-token", post(super::plugins::issue_bridge_token))
        .route("/api/plugins/{id}/ui/{hash}", get(super::plugins::ui_index))
        .route("/api/plugins/{id}/ui/{hash}/{*path}", get(super::plugins::ui_asset))
        .route("/api/plugins/bridge/bots", get(super::plugins::bridge_bots))
        .route("/api/plugins/bridge/routines", get(super::plugins::bridge_routines))
        .route("/api/plugins/bridge/storage", get(super::plugins::bridge_kv_list))
        .route(
            "/api/plugins/bridge/storage/{key}",
            get(super::plugins::bridge_kv_get).delete(super::plugins::bridge_kv_remove).merge(
                put(super::plugins::bridge_kv_set)
                    .post(super::plugins::bridge_kv_set)
                    .layer(axum::extract::DefaultBodyLimit::max(128 * 1024)),
            ),
        )
        .route(
            "/api/plugins/bridge/call",
            post(super::plugins::bridge_http_call).layer(axum::extract::DefaultBodyLimit::max(4 * 1024 * 1024)),
        )
        .route("/api/{method}", post(command))
        .route("/api/preview/pdf", get(super::workspace::pdf_response))
        .route("/api/setIcon", post(icon_command))
        .route("/term/{id}", get(term_stream))
        .route("/browser/{sessionId}", get(browser_stream))
        .route("/ingest/statusline", post(statusline))
        .route("/channel", get(channel))
        .route("/oauth/callback", get(oauth_callback))
        .with_state(hub)
}

const DEFAULT_API_BODY_LIMIT: usize = 2 * 1024 * 1024;
const LARGE_API_BODY_LIMIT: usize = 8 * 1024 * 1024;

fn api_body_limit(method: &str) -> usize {
    match method {
        "setUserAvatar" | "createBot" | "updateBot" | "updateRemoteBot" | "manageCall" => LARGE_API_BODY_LIMIT,
        _ => DEFAULT_API_BODY_LIMIT,
    }
}

fn is_length_limit_error(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut current = Some(error);
    while let Some(err) = current {
        if err.to_string().contains("length limit exceeded") {
            return true;
        }
        current = err.source();
    }
    false
}

async fn read_json_body(headers: &HeaderMap, body: Body, limit: usize, allow_empty: bool) -> Result<Value, ApiError> {
    if let Some(len) =
        headers.get(CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|s| s.trim().parse::<u64>().ok())
        && usize::try_from(len).ok().is_none_or(|n| n > limit)
    {
        return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE, "request body too large".into()));
    }
    let bytes = axum::body::to_bytes(body, limit).await.map_err(|e| {
        if is_length_limit_error(&e) {
            ApiError(StatusCode::PAYLOAD_TOO_LARGE, "request body too large".into())
        } else {
            ApiError(StatusCode::BAD_REQUEST, format!("failed to read request body: {e}"))
        }
    })?;
    if bytes.is_empty() {
        if allow_empty {
            return Ok(Value::Null);
        }
        return Err(ApiError(StatusCode::BAD_REQUEST, "invalid JSON: empty body".into()));
    }
    serde_json::from_slice(&bytes).map_err(|e| ApiError(StatusCode::BAD_REQUEST, format!("invalid JSON: {e}")))
}

async fn icon_command(
    State(hub): State<Arc<Hub>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<Value>, ApiError> {
    if !authorized(&hub, &headers, peer) {
        return Err(unauthorized());
    }
    let body = read_json_body(&headers, body, LARGE_API_BODY_LIMIT, false).await?;
    dispatch(&hub, &Caller::Local, "setIcon", body).await.map(Json).map_err(|e| {
        let (status, message) = error_status(&e);
        ApiError(status, message)
    })
}

/// Loopback, also as an IPv4-mapped IPv6 address (`::ffff:127.0.0.1` under `--bind ::`).
pub(super) fn is_loopback(ip: IpAddr) -> bool {
    ip.to_canonical().is_loopback()
}

/// The bearer token only works from this computer; phones use the E2E channel.
pub(super) fn authorized(hub: &Hub, headers: &HeaderMap, peer: SocketAddr) -> bool {
    let given = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or_default();
    let local = is_loopback(peer.ip());
    let ok = local && crypto::ct_eq(given.as_bytes(), hub.token.as_bytes());
    // A sandboxed session's token is checked on its own (`sandbox_grant`).
    if local && !ok && !given.is_empty() && crate::sandbox::check_token(&hub.token, given).is_none() {
        report_rejected_token(hub);
    }
    ok
}

/// The grant of a sandboxed session's token (`sandbox::token_for`), from this computer only.
fn sandbox_grant(hub: &Hub, headers: &HeaderMap, peer: SocketAddr) -> Option<crate::sandbox::Grant> {
    let given = headers.get("authorization")?.to_str().ok()?.strip_prefix("Bearer ")?;
    is_loopback(peer.ip()).then(|| crate::sandbox::check_token(&hub.token, given)).flatten()
}

/// `body` for `method` called with a sandboxed session's `grant`: only the calls its servers make, always as that
/// session.
fn scoped(grant: &crate::sandbox::Grant, method: &str, mut body: Value) -> Result<Value, ApiError> {
    if !grant.allows(method) {
        return Err(ApiError(StatusCode::FORBIDDEN, format!("a sandboxed session can't call {method}")));
    }
    if body.is_null() {
        body = json!({});
    }
    let Some(fields) = body.as_object_mut() else {
        return Err(ApiError(StatusCode::BAD_REQUEST, "expected a JSON object".into()));
    };
    fields.insert("botId".into(), grant.bot.clone().into());
    Ok(body)
}

/// A program on this computer sent a token this host doesn't hold: most often another user's Codync on the same
/// port (`local_token_rejected`), whose terminal UI showed only "invalid token". Once per host run.
fn report_rejected_token(hub: &Hub) {
    static REPORTED: AtomicBool = AtomicBool::new(false);
    if !REPORTED.swap(true, Ordering::Relaxed) {
        crate::analytics::capture(hub, crate::analytics::Event::LocalTokenRejected, serde_json::Map::new());
    }
}

pub(super) fn unauthorized() -> ApiError {
    ApiError(StatusCode::UNAUTHORIZED, "invalid token".into())
}

pub(super) struct ApiError(pub(super) StatusCode, pub(super) String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error": self.1}))).into_response()
    }
}

#[derive(Default, Deserialize)]
struct HealthQuery {
    /// Sent by the desktop app's own poll: it's open to carry out an update request.
    #[serde(default)]
    app: bool,
}

/// `GET /health`, open to the network. Where the binary lives (a path with the user's name) and whether
/// a turn is running are for this computer's updater and desktop app only.
async fn health(
    State(hub): State<Arc<Hub>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(q): Query<HealthQuery>,
) -> Json<Value> {
    let mut health = json!({
        "ok": true,
        "hostId": hub.host_id,
        "computerId": hub.identity.computer_id(),
        "version": env!("CARGO_PKG_VERSION"),
        "environment": crate::environment::Environment::current().name(),
    });
    if is_loopback(peer.ip()) {
        if q.app {
            crate::update::note_app_poll();
        }
        let binary = crate::service::binary_identity();
        health["binaryPath"] = json!(binary.map(|(path, _)| path));
        health["binaryHash"] = json!(binary.map(|(_, hash)| hash));
        health["busy"] = hub.busy().into();
        health["updateRequested"] = crate::update::app_requested().into();
    }
    Json(health)
}

/// The login the status line's session runs on: a login profile, or with none the default login.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct StatuslineFrom {
    login_profile: Option<String>,
}

async fn statusline(
    State(hub): State<Arc<Hub>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(from): Query<StatuslineFrom>,
    headers: HeaderMap,
    body: Bytes,
) -> StatusCode {
    if !authorized(&hub, &headers, peer) {
        return StatusCode::UNAUTHORIZED;
    }
    let Ok(body) = serde_json::from_slice::<Value>(&body) else {
        return StatusCode::BAD_REQUEST;
    };
    usage::ingest_statusline(&hub, from.login_profile.as_deref(), &body);
    StatusCode::NO_CONTENT
}

async fn command(
    State(hub): State<Arc<Hub>>,
    Path(method): Path<String>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<Value>, ApiError> {
    // Both authentication and sandbox method permissions are verified before reading any body bytes.
    let sandboxed = if authorized(&hub, &headers, peer) {
        None
    } else {
        let grant = sandbox_grant(&hub, &headers, peer).ok_or_else(unauthorized)?;
        if !grant.allows(&method) {
            return Err(ApiError(StatusCode::FORBIDDEN, format!("a sandboxed session can't call {method}")));
        }
        Some(grant)
    };
    let body = read_json_body(&headers, body, api_body_limit(&method), true).await?;
    let body = match sandboxed {
        Some(grant) => scoped(&grant, &method, body)?,
        None => body,
    };
    dispatch(&hub, &Caller::Local, &method, body).await.map(Json).map_err(|e| {
        let (status, message) = error_status(&e);
        ApiError(status, message)
    })
}

#[derive(Deserialize)]
struct OAuthCallback {
    state: Option<String>,
    code: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

/// `GET /oauth/callback`: where a connector's sign-in page returns when the browser runs on
/// this computer. No bearer token: the one-time `state` (and the host-held PKCE verifier) authenticate.
async fn oauth_callback(
    State(hub): State<Arc<Hub>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(q): Query<OAuthCallback>,
) -> Response {
    if !is_loopback(peer.ip()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let error = q.error_description.or(q.error);
    let result =
        market::oauth::finish(&hub.store, q.state.as_deref().unwrap_or_default(), q.code.as_deref(), error.as_deref())
            .await;
    if let Ok(c) = &result {
        super::marketplace::refresh_tools_for_bots_using(&hub, &c.id);
    }
    let (title, detail) = match &result {
        Ok(c) => (format!("{} is connected", c.name), "You can close this tab and go back to Codync.".to_owned()),
        Err(e) => ("Sign-in didn't finish".to_owned(), format!("{e:#}")),
    };
    let escape = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    axum::response::Html(format!(
        "<!doctype html><meta charset=utf-8><meta name=viewport content=\"width=device-width\"><title>Codync</title>\
         <body style=\"font:16px system-ui;margin:20vh auto;max-width:28em;padding:0 16px;text-align:center\">\
         <h2>{}</h2><p>{}</p></body>",
        escape(&title),
        escape(&detail)
    ))
    .into_response()
}

#[derive(Deserialize)]
struct ChannelQuery {
    v: Option<u32>,
}

/// `GET /channel?v=1`: the direct E2E channel. No bearer token: the handshake authenticates.
async fn channel(
    State(hub): State<Arc<Hub>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(q): Query<ChannelQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    if q.v != Some(1) {
        return (StatusCode::UPGRADE_REQUIRED, Json(json!({"error": {"code": "upgradeRequired"}}))).into_response();
    }
    ws.max_message_size(crate::remote::channel::MAX_WS_MESSAGE)
        .on_upgrade(move |socket| crate::remote::channel::serve_direct(hub, socket, peer.ip()))
}

async fn term_stream(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    if !authorized(&hub, &headers, peer) {
        return Err(unauthorized());
    }
    let events = term_events(&hub, &id)
        .map_err(|error| {
            let status = if error.downcast_ref::<crate::api::event_lease::EventLeaseExhausted>().is_some() {
                StatusCode::TOO_MANY_REQUESTS
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            };
            ApiError(status, format!("{error:#}"))
        })?
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "that terminal is gone".into()))?;
    let events = events.map(|v| Ok(Event::default().data(v.to_string())));
    Ok(Sse::new(events).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}

async fn browser_stream(
    State(hub): State<Arc<Hub>>,
    Path(session_id): Path<String>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    if !authorized(&hub, &headers, peer) {
        return Err(unauthorized());
    }
    let stream = open_browser_stream(&hub, &session_id, &Caller::Local).await.map_err(|e| {
        let (status, message) = error_status(&e);
        ApiError(status, message)
    })?;
    let events = stream.map(|v| Ok(Event::default().data(v.to_string())));
    Ok(Sse::new(events).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}

#[derive(Deserialize)]
struct EventsQuery {
    since: Option<i64>,
    client: Option<String>,
}

async fn events(
    State(hub): State<Arc<Hub>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<EventsQuery>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    if !authorized(&hub, &headers, peer) {
        return Err(unauthorized());
    }
    let events = events_stream(&hub, q.since.unwrap_or(0), q.client.as_deref(), &Caller::Local).map_err(|error| {
        let status = if error.downcast_ref::<crate::api::event_lease::EventLeaseExhausted>().is_some() {
            StatusCode::TOO_MANY_REQUESTS
        } else {
            StatusCode::INTERNAL_SERVER_ERROR
        };
        ApiError(status, format!("{error:#}"))
    })?;
    let events = events.map(|v| Ok(Event::default().data(v.to_string())));
    Ok(Sse::new(events).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}

/// A scoped webhook credential authorizes only firing its own routine.
/// `POST /hooks/routines/:id`: a webhook delivery made on this computer (the public one
/// arrives through the relay, `remote::relay`). Same checks and answers either way.
async fn routine_hook(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    use crate::routines::hooks::MAX_BODY;
    if body.len() > MAX_BODY {
        return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE, "event too large".into()));
    }
    let headers =
        headers.iter().filter_map(|(k, v)| Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned()))).collect();
    hub.routines.receive(&hub, &id, &headers, &body).map(Json).map_err(ApiError::from)
}

async fn workflow_hook(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    use crate::routines::hooks::MAX_BODY;
    if body.len() > MAX_BODY {
        return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE, "event too large".into()));
    }
    let headers =
        headers.iter().filter_map(|(k, v)| Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned()))).collect();
    crate::workflows::receive_hook(&hub, &id, &headers, &body).map(Json).map_err(ApiError::from)
}

impl From<crate::routines::hooks::Refused> for ApiError {
    fn from(error: crate::routines::hooks::Refused) -> Self {
        use crate::routines::hooks::Refused;
        let status = match error {
            Refused::Unauthorized => StatusCode::UNAUTHORIZED,
            Refused::Paused | Refused::Busy => StatusCode::CONFLICT,
            Refused::Invalid(_) => StatusCode::BAD_REQUEST,
        };
        Self(status, error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_app_threads_token_reaches_the_host_only_as_that_thread() {
        use crate::sandbox::{Grant, GrantKind};
        let grant = Grant { bot: "thread-1".into(), kind: GrantKind::App };
        for method in ["agentCall", "networkHook", "manageCall", "updateBot", "setAccessRules"] {
            let refused = scoped(&grant, method, json!({})).err().map(|e| e.0);
            assert_eq!(refused, Some(StatusCode::FORBIDDEN), "{method}");
        }
        let body = scoped(&grant, "chatCall", json!({"botId": "b1", "name": "send_message"})).ok().unwrap();
        assert_eq!(body["botId"], "thread-1", "never as another bot");
    }

    /// A hub on an in-memory store, with its identity in a temp folder the test removes.
    fn temp_hub() -> (Arc<Hub>, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("codync-http-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let hub = Hub::new(
            crate::store::Store::open(std::path::Path::new(":memory:")).expect("store"),
            "test".into(),
            crate::remote::identity::Identity::load_or_create(&dir).expect("identity"),
            "test".into(),
            19222,
        );
        (hub, dir)
    }

    #[test]
    fn phone_streams_hold_pushes_until_the_last_one_closes() {
        let (hub, dir) = temp_hub();
        let desktop = events_stream(&hub, 0, Some("macos"), &Caller::Local).expect("desktop events");
        assert!(!hub.phone_connected());
        let android = events_stream(&hub, 0, Some("android"), &Caller::Local).expect("Android events");
        let ios = events_stream(&hub, 0, Some("ios"), &Caller::Local).expect("iOS events");
        assert!(hub.phone_connected());
        drop(android);
        assert!(hub.phone_connected(), "the iPhone remains connected");
        drop(ios);
        assert!(!hub.phone_connected(), "desktop streams do not hold phone alerts");
        drop(desktop);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn health_keeps_the_binary_and_busy_state_on_this_computer() {
        let (hub, dir) = temp_hub();
        let at = |addr: &str| ConnectInfo(addr.parse::<SocketAddr>().expect("address"));
        let lan = health(State(hub.clone()), at("192.168.1.20:50000"), Query(HealthQuery::default())).await.0;
        assert!(lan["computerId"].is_string());
        for key in ["binaryPath", "binaryHash", "busy", "updateRequested"] {
            assert!(lan.get(key).is_none(), "{key} reached the network");
        }
        let local = health(State(hub), at("[::ffff:127.0.0.1]:50000"), Query(HealthQuery::default())).await.0;
        assert_eq!(local["busy"], false);
        assert!(local["updateRequested"].is_null(), "nobody asked this computer to update");
        assert!(local.get("binaryPath").is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn only_loopback_counts_as_this_computer() {
        let ip = |s: &str| s.parse::<IpAddr>().expect("test addresses are valid");
        assert!(is_loopback(ip("127.0.0.1")));
        assert!(is_loopback(ip("::1")));
        assert!(is_loopback(ip("::ffff:127.0.0.1")), "IPv4 loopback seen through `--bind ::`");
        assert!(!is_loopback(ip("192.168.1.20")));
        assert!(!is_loopback(ip("::ffff:192.168.1.20")));
        assert!(!is_loopback(ip("100.101.102.103")));
    }

    #[tokio::test]
    async fn avatar_api_routes_set_clear_and_reject_unsafe_inputs() {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        let (hub, dir) = temp_hub();
        let mut png = std::io::Cursor::new(Vec::new());
        ::image::DynamicImage::new_rgba8(6, 6).write_to(&mut png, ::image::ImageFormat::Png).unwrap();
        let png_data_url = format!("data:image/png;base64,{}", STANDARD.encode(png.into_inner()));
        let svg_b64 = STANDARD.encode(br#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#);

        // User avatar: read empty -> set -> read -> clear.
        assert!(dispatch(&hub, &Caller::Local, "userAvatar", json!({})).await.unwrap()["avatarImage"].is_null());
        let saved_user =
            dispatch(&hub, &Caller::Local, "setUserAvatar", json!({"avatarImage": png_data_url})).await.unwrap();
        assert!(saved_user["avatarImage"].as_str().unwrap().starts_with("data:image/png;base64,"));
        assert_eq!(
            dispatch(&hub, &Caller::Local, "userAvatar", json!({})).await.unwrap()["avatarImage"],
            saved_user["avatarImage"]
        );
        assert!(
            dispatch(
                &hub,
                &Caller::Local,
                "setUserAvatar",
                json!({"avatarImage": format!("data:image/svg+xml;base64,{svg_b64}")})
            )
            .await
            .is_err()
        );
        let cleared_user = dispatch(&hub, &Caller::Local, "setUserAvatar", json!({"remove": true})).await.unwrap();
        assert!(cleared_user["avatarImage"].is_null());

        // createBot & updateBot with avatarImage on bot and group, rejecting SVG without saving.
        let created_bot = dispatch(
            &hub,
            &Caller::Local,
            "createBot",
            json!({"name": "AvatarBot", "backend": "claude", "cwd": dir, "avatarImage": png_data_url}),
        )
        .await
        .unwrap();
        let bot_id = created_bot["bot"]["id"].as_str().unwrap().to_owned();
        assert!(created_bot["avatarImage"].as_str().unwrap().starts_with("data:image/png;base64,"));

        assert!(
            dispatch(
                &hub,
                &Caller::Local,
                "createBot",
                json!({"name": "BadBot", "backend": "claude", "cwd": dir, "avatarImage": format!("data:text/html;base64,{svg_b64}")}),
            )
            .await
            .is_err()
        );
        assert!(!hub.store.bots().unwrap().iter().any(|r| r.config.name == "BadBot"));

        let created_group = dispatch(
            &hub,
            &Caller::Local,
            "createBot",
            json!({"name": "AvatarGroup", "kind": "group", "members": [bot_id], "avatarImage": png_data_url}),
        )
        .await
        .unwrap();
        let group_id = created_group["bot"]["id"].as_str().unwrap().to_owned();
        assert!(created_group["avatarImage"].as_str().unwrap().starts_with("data:image/png;base64,"));

        assert!(
            dispatch(
                &hub,
                &Caller::Local,
                "updateBot",
                json!({"id": group_id, "avatarImage": format!("data:image/svg+xml;base64,{svg_b64}")}),
            )
            .await
            .is_err()
        );
        assert!(crate::icons::get_data_url(&hub.store, &format!("bot:{group_id}")).unwrap().is_some());

        let cleared_group =
            dispatch(&hub, &Caller::Local, "updateBot", json!({"id": group_id, "avatarImage": Value::Null}))
                .await
                .unwrap();
        assert!(cleared_group["avatarImage"].is_null());
        assert!(crate::icons::get_data_url(&hub.store, &format!("bot:{group_id}")).unwrap().is_none());

        let _ = std::fs::remove_dir_all(dir);
    }

    fn tracked_body() -> (Body, Arc<AtomicBool>) {
        let polled = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&polled);
        let stream = futures::stream::poll_fn(move |_cx| {
            flag.store(true, Ordering::SeqCst);
            std::task::Poll::Ready(Some(Ok::<Bytes, std::io::Error>(Bytes::from_static(b"{}"))))
        });
        (Body::from_stream(stream), polled)
    }

    fn streaming_oversized_body(size: usize) -> Body {
        let mut remaining = size;
        let stream = futures::stream::poll_fn(move |_cx| {
            if remaining == 0 {
                return std::task::Poll::Ready(None);
            }
            let chunk = remaining.min(64 * 1024);
            remaining -= chunk;
            std::task::Poll::Ready(Some(Ok::<Bytes, std::io::Error>(Bytes::from(vec![b'a'; chunk]))))
        });
        Body::from_stream(stream)
    }

    fn auth_headers(token: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::AUTHORIZATION,
            axum::http::HeaderValue::from_str(&format!("Bearer {token}")).expect("auth header"),
        );
        headers
    }

    #[tokio::test]
    async fn unauthorized_and_forbidden_commands_reject_without_reading_body_and_enforce_limits() {
        let (hub, dir) = temp_hub();
        let loopback: SocketAddr = "127.0.0.1:50000".parse().expect("loopback addr");
        let lan: SocketAddr = "192.168.1.20:50000".parse().expect("lan addr");
        let sandbox_tok = crate::sandbox::token_for(
            &hub.token,
            &crate::sandbox::Grant { bot: "b1".into(), kind: crate::sandbox::GrantKind::Plan },
        );

        for method in ["setUserAvatar", "updateBot", "updateRemoteBot", "createBot", "manageCall"] {
            let (body, polled) = tracked_body();
            let err =
                command(State(hub.clone()), Path(method.to_owned()), ConnectInfo(loopback), HeaderMap::new(), body)
                    .await
                    .expect_err("missing token must fail");
            assert_eq!(err.0, StatusCode::UNAUTHORIZED);
            assert!(!polled.load(Ordering::SeqCst), "body polled on unauth {method}");

            let (body, polled) = tracked_body();
            let err =
                command(State(hub.clone()), Path(method.to_owned()), ConnectInfo(lan), auth_headers(&hub.token), body)
                    .await
                    .expect_err("non-loopback must fail");
            assert_eq!(err.0, StatusCode::UNAUTHORIZED);
            assert!(!polled.load(Ordering::SeqCst), "body polled on non-loopback {method}");

            let (body, polled) = tracked_body();
            let err = command(
                State(hub.clone()),
                Path(method.to_owned()),
                ConnectInfo(loopback),
                auth_headers(&sandbox_tok),
                body,
            )
            .await
            .expect_err("sandbox disallowed method must fail");
            assert_eq!(err.0, StatusCode::FORBIDDEN);
            assert!(!polled.load(Ordering::SeqCst), "body polled on forbidden sandbox {method}");
        }

        for headers in [HeaderMap::new(), auth_headers(&sandbox_tok)] {
            let (body, polled) = tracked_body();
            let err = icon_command(State(hub.clone()), ConnectInfo(loopback), headers, body)
                .await
                .expect_err("setIcon requires local bearer auth");
            assert_eq!(err.0, StatusCode::UNAUTHORIZED);
            assert!(!polled.load(Ordering::SeqCst), "body polled on unauth setIcon");
        }

        let err = command(
            State(hub.clone()),
            Path("userAvatar".to_owned()),
            ConnectInfo(loopback),
            auth_headers(&hub.token),
            streaming_oversized_body(DEFAULT_API_BODY_LIMIT + 1),
        )
        .await
        .expect_err("oversized default route must return 413");
        assert_eq!(err.0, StatusCode::PAYLOAD_TOO_LARGE);

        let err = command(
            State(hub.clone()),
            Path("updateRemoteBot".to_owned()),
            ConnectInfo(loopback),
            auth_headers(&hub.token),
            streaming_oversized_body(LARGE_API_BODY_LIMIT + 1),
        )
        .await
        .expect_err("oversized updateRemoteBot must return 413");
        assert_eq!(err.0, StatusCode::PAYLOAD_TOO_LARGE);

        let err = icon_command(
            State(hub.clone()),
            ConnectInfo(loopback),
            auth_headers(&hub.token),
            streaming_oversized_body(LARGE_API_BODY_LIMIT + 1),
        )
        .await
        .expect_err("oversized setIcon must return 413");
        assert_eq!(err.0, StatusCode::PAYLOAD_TOO_LARGE);

        let _ = std::fs::remove_dir_all(dir);
    }

    async fn send_headers_only_and_read_status(addr: SocketAddr, request: &str) -> u16 {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect(addr).await.expect("connect");
        stream.write_all(request.as_bytes()).await.expect("write headers");
        let mut buf = [0_u8; 512];
        let n = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buf))
            .await
            .expect("router should reply immediately without waiting for body")
            .expect("read response");
        let head = std::str::from_utf8(&buf[..n]).expect("utf8 status line");
        let status_line = head.lines().next().expect("status line");
        status_line.split_whitespace().nth(1).and_then(|code| code.parse().ok()).expect("http status code")
    }

    #[tokio::test]
    async fn http_router_rejects_unauth_before_reading_and_allows_large_update_remote_bot() {
        let (hub, dir) = temp_hub();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let token = hub.token.clone();
        let sandbox_tok = crate::sandbox::token_for(
            &token,
            &crate::sandbox::Grant { bot: "b1".into(), kind: crate::sandbox::GrantKind::Plan },
        );
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, router(hub).into_make_service_with_connect_info::<SocketAddr>()).await;
        });

        for path in ["/api/setUserAvatar", "/api/setIcon", "/api/updateRemoteBot"] {
            let req = format!(
                "POST {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: 9437184\r\n\r\n"
            );
            assert_eq!(send_headers_only_and_read_status(addr, &req).await, 401, "{path}");
        }

        let sandbox_req = format!(
            "POST /api/updateRemoteBot HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {sandbox_tok}\r\nContent-Type: application/json\r\nContent-Length: 9437184\r\n\r\n"
        );
        assert_eq!(send_headers_only_and_read_status(addr, &sandbox_req).await, 403);

        let too_large_default = format!(
            "POST /api/userAvatar HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: 3145728\r\n\r\n"
        );
        assert_eq!(send_headers_only_and_read_status(addr, &too_large_default).await, 413);

        let too_large_remote = format!(
            "POST /api/updateRemoteBot HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: 9437184\r\n\r\n"
        );
        assert_eq!(send_headers_only_and_read_status(addr, &too_large_remote).await, 413);

        // Authorized 3 MiB JSON body (> 2 MiB default limit, < 8 MiB large limit) reaches handler validation (400), not 413.
        let client = reqwest::Client::builder().no_proxy().build().expect("client");
        let large_json = json!({"pad": "x".repeat(3 * 1024 * 1024)});
        for path in ["/api/updateRemoteBot", "/api/updateBot", "/api/setUserAvatar", "/api/setIcon"] {
            let res = client
                .post(format!("http://{addr}{path}"))
                .bearer_auth(&token)
                .json(&large_json)
                .send()
                .await
                .expect("send large authorized request");
            assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{path} should accept 3 MiB body");
        }

        srv.abort();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn browser_sse_route_enforces_local_auth_and_returns_404_for_missing_session() {
        let (hub, dir) = temp_hub();
        let at = |addr: &str| ConnectInfo(addr.parse::<SocketAddr>().expect("address"));
        let mut headers = HeaderMap::new();
        let unauth = browser_stream(State(hub.clone()), Path("s1".into()), at("127.0.0.1:50000"), headers.clone())
            .await
            .expect_err("missing token must fail");
        assert_eq!(unauth.0, StatusCode::UNAUTHORIZED);

        headers.insert("authorization", "Bearer test".parse().unwrap());
        let remote = browser_stream(State(hub.clone()), Path("s1".into()), at("192.168.1.20:50000"), headers.clone())
            .await
            .expect_err("non-loopback must fail");
        assert_eq!(remote.0, StatusCode::UNAUTHORIZED);

        let missing = browser_stream(State(hub.clone()), Path("s1".into()), at("127.0.0.1:50000"), headers)
            .await
            .expect_err("missing session must return 404");
        assert_eq!(missing.0, StatusCode::NOT_FOUND);
        hub.shutdown().await;
        let _ = std::fs::remove_dir_all(dir);
    }
}
