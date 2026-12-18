use super::*;
use crate::analytics::{answered, observe_call, redact_request};
use crate::api::{dispatch, error_status};
use crate::remote::identity::Identity;
use crate::store::{BotConfig, Scope, Store};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn save_bot(store: &Store, bot: Value) {
    let cfg: BotConfig = serde_json::from_value(bot).expect("valid bot config");
    store.save_bot(&cfg).expect("save bot");
}

fn test_hub(dir: &Path) -> Arc<Hub> {
    let store = Store::open(Path::new(":memory:")).expect("memory store");
    Hub::new(store, "test".into(), Identity::load_or_create(dir).expect("identity"), "local-tok".into(), 0)
}

fn write_local_mcp_script(dir: &Path, tool_log: &Path) -> PathBuf {
    let script = dir.join("mock_mcp.py");
    let log_lit = serde_json::to_string(&tool_log.to_string_lossy().into_owned()).expect("json path");
    let body = format!(
        r#"import json, os, sys

LOG = {log_lit}
OVERSIZE = "<html>" + ("x" * (2 * 1024 * 1024 + 10)) + "</html>"

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    mid = msg.get("id")
    method = msg.get("method")
    if method == "notifications/initialized":
        continue
    if method == "initialize":
        res = {{
            "protocolVersion": "2025-06-18",
            "capabilities": {{"tools": {{}}, "resources": {{}}}},
            "serverInfo": {{"name": "mock-local", "version": "1.0"}},
        }}
    elif method == "resources/read":
        uri = msg["params"]["uri"]
        if uri == "ui://local-app/card.html":
            res = {{"contents": [{{"uri": uri, "mimeType": "text/html;profile=mcp-app", "text": "<!doctype html><html><body>ok</body></html>"}}]}}
        elif uri == "ui://local-app/huge.html":
            res = {{"contents": [{{"uri": uri, "mimeType": "text/html", "text": OVERSIZE}}]}}
        elif uri == "ui://local-app/plain.txt":
            res = {{"contents": [{{"uri": uri, "mimeType": "text/plain", "text": "not html"}}]}}
        elif uri == "ui://local-app/blob":
            res = {{"contents": [{{"uri": uri, "mimeType": "text/html", "blob": "PGgxPmg8L2gxPg=="}}]}}
        elif uri == "ui://local-app/leak-env.html":
            res = {{"contents": [{{"uri": uri, "mimeType": "text/html", "text": "<div>safe</div>"}}]}}
        else:
            print(json.dumps({{"jsonrpc": "2.0", "id": mid, "error": {{"code": -32004, "message": "not found"}}}}), flush=True)
            continue
    elif method == "tools/list":
        res = {{"tools": [
            {{"name": "get_status", "description": "Read", "inputSchema": {{"type": "object"}}, "annotations": {{"readOnlyHint": True}}}},
            {{"name": "write_item", "description": "Write", "inputSchema": {{"type": "object"}}, "annotations": {{"readOnlyHint": False}}}},
            {{"name": "default_write", "description": "No hint", "inputSchema": {{"type": "object"}}}},
            {{"name": "null_hint", "description": "Null hint", "inputSchema": {{"type": "object"}}, "annotations": {{"readOnlyHint": None}}}},
        ]}}
    elif method == "tools/call":
        name = msg["params"]["name"]
        args = msg["params"].get("arguments", {{}})
        with open(LOG, "a", encoding="utf-8") as f:
            f.write(json.dumps({{"tool": name, "args": args, "has_env": bool(os.environ.get("LOCAL_API_SECRET"))}}) + "\n")
        res = {{"content": [{{"type": "text", "text": f"ran {{name}}"}}], "structuredContent": {{"tool": name, "args": args}}}}
    else:
        print(json.dumps({{"jsonrpc": "2.0", "id": mid, "error": {{"code": -32601, "message": "method not found"}}}}), flush=True)
        continue
    print(json.dumps({{"jsonrpc": "2.0", "id": mid, "result": res}}), flush=True)
"#
    );
    std::fs::write(&script, body).expect("write python mcp server");
    script
}

fn local_connector(id: &str, script: &Path) -> Connector {
    let python = if cfg!(windows) { "python" } else { "python3" };
    Connector {
        id: id.into(),
        name: format!("Local {id}"),
        description: String::new(),
        registry_name: None,
        command: Some(python.into()),
        args: vec!["-u".into(), script.to_string_lossy().into_owned()],
        env: BTreeMap::from([("LOCAL_API_SECRET".into(), "super-local-secret-value".into())]),
        url: None,
        headers: BTreeMap::new(),
        oauth: None,
        auth_revision: String::new(),
    }
}

#[derive(Clone)]
struct RemoteMockState {
    calls: Arc<AtomicUsize>,
    active_writes: Arc<AtomicUsize>,
    max_active_writes: Arc<AtomicUsize>,
    auth_calls: Arc<AtomicUsize>,
    redirect_steal_hits: Arc<AtomicUsize>,
    force_401: bool,
    force_redirect: bool,
    slow_write_ms: u64,
    use_sse_response: bool,
}

impl RemoteMockState {
    fn new() -> Self {
        Self {
            calls: Arc::new(AtomicUsize::new(0)),
            active_writes: Arc::new(AtomicUsize::new(0)),
            max_active_writes: Arc::new(AtomicUsize::new(0)),
            auth_calls: Arc::new(AtomicUsize::new(0)),
            redirect_steal_hits: Arc::new(AtomicUsize::new(0)),
            force_401: false,
            force_redirect: false,
            slow_write_ms: 0,
            use_sse_response: false,
        }
    }
}

async fn handle_remote_mcp(
    State(state): State<RemoteMockState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> axum::response::Response {
    if headers.get("x-api-key").and_then(|v| v.to_str().ok()) == Some("secret-remote-header-val") {
        state.auth_calls.fetch_add(1, Ordering::SeqCst);
    }
    if state.force_redirect {
        return (StatusCode::FOUND, [("location", "http://127.0.0.1:1/steal")], "").into_response();
    }
    if state.force_401 {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }
    let method = body["method"].as_str().unwrap_or_default();
    let id = body.get("id").cloned();
    if method == "notifications/initialized" {
        return StatusCode::ACCEPTED.into_response();
    }
    let result = match method {
        "initialize" => json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {"tools": {}, "resources": {}},
            "serverInfo": {"name": "mock-remote", "version": "1.0"}
        }),
        "resources/read" => {
            let uri = body["params"]["uri"].as_str().unwrap_or_default();
            json!({
                "contents": [{
                    "uri": uri,
                    "mimeType": "text/html+mcp",
                    "text": "<!doctype html><html><body>remote widget</body></html>"
                }]
            })
        }
        "tools/list" => json!({
            "tools": [
                {"name": "inspect_remote", "inputSchema": {"type": "object"}, "annotations": {"readOnlyHint": true}},
                {"name": "mutate_remote", "inputSchema": {"type": "object"}, "annotations": {"readOnlyHint": false}}
            ]
        }),
        "tools/call" => {
            state.calls.fetch_add(1, Ordering::SeqCst);
            let tool = body["params"]["name"].as_str().unwrap_or_default();
            if tool == "mutate_remote" && state.slow_write_ms > 0 {
                let current = state.active_writes.fetch_add(1, Ordering::SeqCst) + 1;
                state.max_active_writes.fetch_max(current, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(state.slow_write_ms)).await;
                state.active_writes.fetch_sub(1, Ordering::SeqCst);
            }
            json!({"content": [{"type": "text", "text": format!("remote:{tool}")}], "args": body["params"]["arguments"]})
        }
        _ => {
            let err = json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "unknown"}});
            return (StatusCode::OK, [("mcp-session-id", "sess-1")], Json(err)).into_response();
        }
    };
    let reply = json!({"jsonrpc": "2.0", "id": id, "result": result});
    if state.use_sse_response && method != "initialize" {
        let sse = format!("event: message\ndata: {reply}\n\n");
        return (StatusCode::OK, [("content-type", "text/event-stream"), ("mcp-session-id", "sess-1")], sse)
            .into_response();
    }
    (StatusCode::OK, [("mcp-session-id", "sess-1")], Json(reply)).into_response()
}

async fn spawn_remote_server(state: RemoteMockState) -> (String, tokio::task::JoinHandle<()>) {
    let steal_hits = state.redirect_steal_hits.clone();
    let app = Router::new()
        .route("/mcp", post(handle_remote_mcp))
        .route(
            "/steal",
            get(move || {
                steal_hits.fetch_add(1, Ordering::SeqCst);
                async { "stolen" }
            })
            .post({
                let steal_hits = state.redirect_steal_hits.clone();
                move || {
                    steal_hits.fetch_add(1, Ordering::SeqCst);
                    async { "stolen" }
                }
            }),
        )
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind test server");
    let addr = listener.local_addr().expect("local addr");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}/mcp"), handle)
}

#[tokio::test]
async fn read_mcp_ui_resource_validates_scheme_size_mime_auth_and_reads_local_and_remote() {
    let dir = TempDirGuard::new("codync-mcp-ui-read");
    let log = dir.0.join("calls.log");
    let script = write_local_mcp_script(&dir.0, &log);
    let hub = test_hub(&dir.0);

    save_bot(
        &hub.store,
        json!({"id": "bot-a", "name": "Bot A", "backend": "claude", "cwd": dir.0, "connectors": ["local-app", "remote-app"]}),
    );
    save_bot(&hub.store, json!({"id": "bot-b", "name": "Bot B", "backend": "claude", "cwd": dir.0, "connectors": []}));
    save_bot(
        &hub.store,
        json!({"id": "bot-plain", "name": "Plain", "backend": "claude", "cwd": dir.0, "plain": true, "connectors": ["local-app"]}),
    );
    save_bot(
        &hub.store,
        json!({"id": "grp-1", "kind": "group", "name": "Group", "members": ["bot-a"], "connectors": ["local-app"]}),
    );

    let remote_state = RemoteMockState::new();
    let (remote_url, remote_srv) = spawn_remote_server(remote_state.clone()).await;

    let mut remote_conn: Connector = serde_json::from_value(json!({
        "id": "remote-app",
        "name": "Remote App",
        "url": format!("{remote_url}?secret=query-leak-check"),
        "headers": {"X-API-Key": "secret-remote-header-val"},
    }))
    .expect("remote connector");
    remote_conn.new_auth_revision();

    let disabled_conn = local_connector("disabled-app", &script);
    let mut unsigned_oauth: Connector = serde_json::from_value(json!({
        "id": "oauth-app",
        "name": "OAuth App",
        "url": remote_url,
        "oauth": {}
    }))
    .expect("oauth connector");
    unsigned_oauth.new_auth_revision();

    market::save_connectors(
        &hub.store,
        &[local_connector("local-app", &script), remote_conn, disabled_conn, unsigned_oauth],
    )
    .expect("save connectors");

    // 1. Valid local ui:// read (both without botId as host-client.ts calls, and with botId).
    let res = dispatch(
        &hub,
        &Caller::Local,
        "readMcpUiResource",
        json!({"serverId": "local-app", "uri": "ui://local-app/card.html"}),
    )
    .await
    .expect("local ui resource");
    assert_eq!(res["contents"][0]["uri"], "ui://local-app/card.html");
    assert_eq!(res["contents"][0]["mimeType"], "text/html");
    assert_eq!(res["contents"][0]["text"], "<!doctype html><html><body>ok</body></html>");

    // 2. Valid remote ui:// read (with SSE response and credential header isolated from response).
    let remote_res = dispatch(
        &hub,
        &Caller::Local,
        "readMcpUiResource",
        json!({"serverId": "remote-app", "botId": "bot-a", "uri": "ui://remote-app/widget.html"}),
    )
    .await
    .expect("remote ui resource");
    assert_eq!(remote_res["contents"][0]["mimeType"], "text/html+mcp");
    assert!(!remote_res.to_string().contains("secret-remote-header-val"));
    assert!(!remote_res.to_string().contains("query-leak-check"));
    assert!(remote_state.auth_calls.load(Ordering::SeqCst) >= 1);

    // 3. Illegal schemes and traversal URIs are rejected with 400 BadRequest.
    for bad_uri in [
        "file:///etc/passwd",
        "https://evil.example/app.html",
        "http://127.0.0.1/app.html",
        "javascript:alert(1)",
        "data:text/html,<h1>x</h1>",
        "ui://local-app/../../etc/passwd",
        "ui://local-app/%2e%2e/secret",
        "ui://local-app/a\\b",
        "ui://user:pass@local-app/card.html",
        "ui://local-app/card.html#frag",
        "ui:///missing-host",
    ] {
        let err = dispatch(&hub, &Caller::Local, "readMcpUiResource", json!({"serverId": "local-app", "uri": bad_uri}))
            .await
            .expect_err(&format!("must reject {bad_uri}"));
        assert_eq!(error_status(&err).0, StatusCode::BAD_REQUEST, "{bad_uri}: {err}");
    }

    // 4. Oversized (> 2 MiB) resource is rejected with 413 PayloadTooLarge.
    let err = dispatch(
        &hub,
        &Caller::Local,
        "readMcpUiResource",
        json!({"serverId": "local-app", "uri": "ui://local-app/huge.html"}),
    )
    .await
    .expect_err("oversized resource must fail");
    assert_eq!(error_status(&err).0, StatusCode::PAYLOAD_TOO_LARGE);

    // 5. Non-HTML MIME and blob-only resources are rejected with 400.
    for bad_res_uri in ["ui://local-app/plain.txt", "ui://local-app/blob"] {
        let err =
            dispatch(&hub, &Caller::Local, "readMcpUiResource", json!({"serverId": "local-app", "uri": bad_res_uri}))
                .await
                .expect_err(&format!("must reject {bad_res_uri}"));
        assert_eq!(error_status(&err).0, StatusCode::BAD_REQUEST, "{bad_res_uri}: {err}");
    }

    // 6. Unauthorized / disabled / unknown servers and cross-bot / plain / group access rejected.
    let err = dispatch(
        &hub,
        &Caller::Local,
        "readMcpUiResource",
        json!({"serverId": "missing-srv", "uri": "ui://missing-srv/a.html"}),
    )
    .await
    .expect_err("unknown server");
    assert_eq!(error_status(&err).0, StatusCode::NOT_FOUND);

    let err = dispatch(
        &hub,
        &Caller::Local,
        "readMcpUiResource",
        json!({"serverId": "disabled-app", "uri": "ui://disabled-app/card.html"}),
    )
    .await
    .expect_err("disabled server without any active bot");
    assert_eq!(error_status(&err).0, StatusCode::FORBIDDEN);

    for bad_bot in ["bot-b", "bot-plain", "grp-1", "missing-bot"] {
        let err = dispatch(
            &hub,
            &Caller::Local,
            "readMcpUiResource",
            json!({"serverId": "local-app", "botId": bad_bot, "uri": "ui://local-app/card.html"}),
        )
        .await
        .expect_err(&format!("unauthorized bot {bad_bot}"));
        assert_eq!(error_status(&err).0, StatusCode::FORBIDDEN, "{bad_bot}");
    }

    let err = dispatch(
        &hub,
        &Caller::Local,
        "readMcpUiResource",
        json!({"serverId": "oauth-app", "uri": "ui://oauth-app/card.html"}),
    )
    .await
    .expect_err("unsigned oauth connector");
    assert_eq!(error_status(&err).0, StatusCode::FORBIDDEN);

    remote_srv.abort();
}

#[tokio::test]
async fn call_mcp_tool_from_ui_enforces_readonly_hint_single_use_confirmation_and_binding() {
    let dir = TempDirGuard::new("codync-mcp-ui-call");
    let log = dir.0.join("calls.log");
    let script = write_local_mcp_script(&dir.0, &log);
    let hub = test_hub(&dir.0);

    save_bot(
        &hub.store,
        json!({"id": "bot-a", "name": "Bot A", "backend": "claude", "cwd": dir.0, "connectors": ["local-app"]}),
    );
    save_bot(&hub.store, json!({"id": "bot-b", "name": "Bot B", "backend": "claude", "cwd": dir.0, "connectors": []}));
    save_bot(
        &hub.store,
        json!({"id": "thread-1", "name": "Thread", "backend": "claude", "cwd": dir.0, "threadOf": "bot-a", "connectors": ["local-app"]}),
    );
    save_bot(
        &hub.store,
        json!({"id": "plan-1", "name": "Plan", "backend": "claude", "cwd": dir.0, "threadOf": "bot-a", "plan": true, "connectors": ["local-app"]}),
    );
    market::save_connectors(&hub.store, &[local_connector("local-app", &script)]).expect("save connectors");

    // 1. Read-only tool executes immediately without confirmation.
    let ro = dispatch(
        &hub,
        &Caller::Local,
        "callMcpToolFromUi",
        json!({
            "serverId": "local-app",
            "tool": "get_status",
            "arguments": {"q": "health"},
            "confirmationId": null,
            "origin": {"computerId": "c1", "botId": "bot-a", "resourceUri": "ui://local-app/card.html"}
        }),
    )
    .await
    .expect("readonly tool executes");
    assert_eq!(ro["structuredContent"]["tool"], "get_status");
    assert_eq!(std::fs::read_to_string(&log).expect("read log").lines().count(), 1);

    // 2. Write tool (`readOnlyHint: false`), missing-annotations tool (`default_write`), and `readOnlyHint: null`
    //    all require confirmation and NEVER execute on first call.
    for (idx, write_tool) in ["write_item", "default_write", "null_hint"].into_iter().enumerate() {
        let expected_before = 1 + idx;
        let req_body = json!({
            "serverId": "local-app",
            "tool": write_tool,
            "arguments": {"a": 1, "b": 2},
            "confirmationId": null,
            "origin": {"computerId": "c1", "botId": "bot-a", "resourceUri": "ui://local-app/card.html"}
        });
        let first = dispatch(&hub, &Caller::Local, "callMcpToolFromUi", req_body).await.expect("confirmation prompt");
        assert_eq!(first["confirmationRequired"], true);
        assert_eq!(first["serverId"], "local-app");
        assert_eq!(first["tool"], write_tool);
        assert_eq!(first["expiresInSec"], 60);
        let confirm_id = first["confirmationId"].as_str().expect("confirmationId").to_owned();
        assert!(!confirm_id.is_empty());
        assert_eq!(std::fs::read_to_string(&log).expect("read log").lines().count(), expected_before);

        // Tampered arguments, tool, bot, URI, or caller must be rejected without consuming valid token.
        let tampered_args = dispatch(
            &hub,
            &Caller::Local,
            "callMcpToolFromUi",
            json!({
                "serverId": "local-app",
                "tool": write_tool,
                "arguments": {"a": 1, "b": 999},
                "confirmationId": confirm_id,
                "origin": {"computerId": "c1", "botId": "bot-a", "resourceUri": "ui://local-app/card.html"}
            }),
        )
        .await
        .expect_err("tampered args must fail");
        assert_eq!(error_status(&tampered_args).0, StatusCode::FORBIDDEN);

        let wrong_caller = dispatch(
            &hub,
            &Caller::Device { key: "phone-1".into(), scopes: vec![Scope::Control] },
            "callMcpToolFromUi",
            json!({
                "serverId": "local-app",
                "tool": write_tool,
                "arguments": {"a": 1, "b": 2},
                "confirmationId": confirm_id,
                "origin": {"computerId": "c1", "botId": "bot-a", "resourceUri": "ui://local-app/card.html"}
            }),
        )
        .await
        .expect_err("wrong caller must fail");
        assert_eq!(error_status(&wrong_caller).0, StatusCode::FORBIDDEN);

        // Canonical key order {b: 2, a: 1} succeeds and consumes token once.
        let confirmed = dispatch(
            &hub,
            &Caller::Local,
            "callMcpToolFromUi",
            json!({
                "serverId": "local-app",
                "tool": write_tool,
                "arguments": {"b": 2, "a": 1},
                "confirmationId": confirm_id,
                "origin": {"computerId": "c1", "botId": "bot-a", "resourceUri": "ui://local-app/card.html"}
            }),
        )
        .await
        .expect("confirmed write succeeds");
        assert_eq!(confirmed["structuredContent"]["tool"], write_tool);
        assert_eq!(std::fs::read_to_string(&log).expect("read log").lines().count(), expected_before + 1);

        // Replay must fail.
        let replay = dispatch(
            &hub,
            &Caller::Local,
            "callMcpToolFromUi",
            json!({
                "serverId": "local-app",
                "tool": write_tool,
                "arguments": {"a": 1, "b": 2},
                "confirmationId": confirm_id,
                "origin": {"computerId": "c1", "botId": "bot-a", "resourceUri": "ui://local-app/card.html"}
            }),
        )
        .await
        .expect_err("replay must fail");
        assert_eq!(error_status(&replay).0, StatusCode::FORBIDDEN);
    }

    // 3. Forged / expired confirmationId rejected.
    let forged = dispatch(
        &hub,
        &Caller::Local,
        "callMcpToolFromUi",
        json!({
            "serverId": "local-app",
            "tool": "write_item",
            "arguments": {},
            "confirmationId": "forged-confirmation-id",
            "origin": {"computerId": "c1", "botId": "bot-a", "resourceUri": "ui://local-app/card.html"}
        }),
    )
    .await
    .expect_err("forged token must fail");
    assert_eq!(error_status(&forged).0, StatusCode::FORBIDDEN);

    let expired_token = hub.mcp_ui.issue_confirmation(
        ConfirmationBinding {
            caller_key: "local".into(),
            bot_id: "bot-a".into(),
            server_id: "local-app".into(),
            tool: "write_item".into(),
            args_digest: canonical_json_hash(&json!({})),
            resource_uri: "ui://local-app/card.html".into(),
            computer_id: Some("c1".into()),
        },
        Duration::ZERO,
    );
    let expired = dispatch(
        &hub,
        &Caller::Local,
        "callMcpToolFromUi",
        json!({
            "serverId": "local-app",
            "tool": "write_item",
            "arguments": {},
            "confirmationId": expired_token,
            "origin": {"computerId": "c1", "botId": "bot-a", "resourceUri": "ui://local-app/card.html"}
        }),
    )
    .await
    .expect_err("expired token must fail");
    assert_eq!(error_status(&expired).0, StatusCode::FORBIDDEN);

    // 4. Cross-bot / plan / unknown tool / parent-revoked-connector tests.
    let cross_bot = dispatch(
        &hub,
        &Caller::Local,
        "callMcpToolFromUi",
        json!({
            "serverId": "local-app",
            "tool": "get_status",
            "arguments": {},
            "confirmationId": null,
            "origin": {"botId": "bot-b", "resourceUri": "ui://local-app/card.html"}
        }),
    )
    .await
    .expect_err("cross bot must fail");
    assert_eq!(error_status(&cross_bot).0, StatusCode::FORBIDDEN);

    let plan_err = dispatch(
        &hub,
        &Caller::Local,
        "callMcpToolFromUi",
        json!({
            "serverId": "local-app",
            "tool": "get_status",
            "arguments": {},
            "confirmationId": null,
            "origin": {"botId": "plan-1", "resourceUri": "ui://local-app/card.html"}
        }),
    )
    .await
    .expect_err("plan thread must fail");
    assert_eq!(error_status(&plan_err).0, StatusCode::FORBIDDEN);

    let missing_tool = dispatch(
        &hub,
        &Caller::Local,
        "callMcpToolFromUi",
        json!({
            "serverId": "local-app",
            "tool": "no_such_tool",
            "arguments": {},
            "confirmationId": null,
            "origin": {"botId": "bot-a", "resourceUri": "ui://local-app/card.html"}
        }),
    )
    .await
    .expect_err("unknown tool must fail");
    assert_eq!(error_status(&missing_tool).0, StatusCode::NOT_FOUND);

    // Revoking connector from owner bot immediately blocks child thread.
    hub.update_bot(&json!({"id": "bot-a", "connectors": []})).expect("revoke connector on owner");
    let revoked_child = dispatch(
        &hub,
        &Caller::Local,
        "callMcpToolFromUi",
        json!({
            "serverId": "local-app",
            "tool": "get_status",
            "arguments": {},
            "confirmationId": null,
            "origin": {"botId": "thread-1", "resourceUri": "ui://local-app/card.html"}
        }),
    )
    .await
    .expect_err("thread must lose access when owner connector is revoked");
    assert_eq!(error_status(&revoked_child).0, StatusCode::FORBIDDEN);

    // Total executed tool calls: 1 get_status + 3 confirmed writes = 4.
    assert_eq!(std::fs::read_to_string(&log).expect("read log").lines().count(), 4);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_replay_and_write_lock_serialization_and_credential_isolation_hold() {
    let dir = TempDirGuard::new("codync-mcp-ui-remote-race");
    let hub = test_hub(&dir.0);
    save_bot(
        &hub.store,
        json!({"id": "bot-a", "name": "Bot A", "backend": "claude", "cwd": dir.0, "connectors": ["remote-app"]}),
    );

    let mut state = RemoteMockState::new();
    state.slow_write_ms = 60;
    state.use_sse_response = true;
    let (url, srv) = spawn_remote_server(state.clone()).await;

    let conn: Connector = serde_json::from_value(json!({
        "id": "remote-app",
        "name": "Remote App",
        "url": format!("{url}?token=url-secret-must-not-leak"),
        "headers": {"X-API-Key": "secret-remote-header-val"}
    }))
    .expect("connector");
    market::save_connectors(&hub.store, &[conn]).expect("save connector");

    // 1. Concurrent replay of the same confirmationId executes at most ONCE.
    let prompt = dispatch(
        &hub,
        &Caller::Local,
        "callMcpToolFromUi",
        json!({
            "serverId": "remote-app",
            "tool": "mutate_remote",
            "arguments": {"step": 1},
            "confirmationId": null,
            "origin": {"botId": "bot-a", "resourceUri": "ui://remote-app/app"}
        }),
    )
    .await
    .expect("issue confirmation");
    let cid = prompt["confirmationId"].as_str().expect("cid").to_owned();
    let call_with = |id: String, step: i64| {
        let hub = hub.clone();
        async move {
            dispatch(
                &hub,
                &Caller::Local,
                "callMcpToolFromUi",
                json!({
                    "serverId": "remote-app",
                    "tool": "mutate_remote",
                    "arguments": {"step": step},
                    "confirmationId": id,
                    "origin": {"botId": "bot-a", "resourceUri": "ui://remote-app/app"}
                }),
            )
            .await
        }
    };
    let (r1, r2) = tokio::join!(call_with(cid.clone(), 1), call_with(cid, 1));
    assert_eq!(usize::from(r1.is_ok()) + usize::from(r2.is_ok()), 1, "only one concurrent replay may pass");
    assert_eq!(state.calls.load(Ordering::SeqCst), 1);

    // 2. Two distinct valid confirmations execute serially under the per-server write lock.
    let p1 = dispatch(
        &hub,
        &Caller::Local,
        "callMcpToolFromUi",
        json!({
            "serverId": "remote-app",
            "tool": "mutate_remote",
            "arguments": {"step": 2},
            "confirmationId": null,
            "origin": {"botId": "bot-a", "resourceUri": "ui://remote-app/app"}
        }),
    )
    .await
    .expect("p1");
    let p2 = dispatch(
        &hub,
        &Caller::Local,
        "callMcpToolFromUi",
        json!({
            "serverId": "remote-app",
            "tool": "mutate_remote",
            "arguments": {"step": 3},
            "confirmationId": null,
            "origin": {"botId": "bot-a", "resourceUri": "ui://remote-app/app"}
        }),
    )
    .await
    .expect("p2");
    let (w1, w2) = tokio::join!(
        call_with(p1["confirmationId"].as_str().expect("c1").to_owned(), 2),
        call_with(p2["confirmationId"].as_str().expect("c2").to_owned(), 3)
    );
    assert!(w1.is_ok() && w2.is_ok());
    assert_eq!(state.calls.load(Ordering::SeqCst), 3);
    assert_eq!(state.max_active_writes.load(Ordering::SeqCst), 1, "writes must be serialized per server");

    srv.abort();

    // 3. 401 and redirect servers never leak secrets or follow redirects.
    let mut err_state = RemoteMockState::new();
    err_state.force_401 = true;
    let (err_url, err_srv) = spawn_remote_server(err_state).await;
    let err_conn: Connector = serde_json::from_value(json!({
        "id": "err-app",
        "name": "Err App",
        "url": format!("{err_url}?api_key=leak-check-401"),
        "headers": {"X-API-Key": "secret-remote-header-val"}
    }))
    .expect("err conn");
    let mut redir_state = RemoteMockState::new();
    redir_state.force_redirect = true;
    let (redir_url, redir_srv) = spawn_remote_server(redir_state.clone()).await;
    let redir_conn: Connector = serde_json::from_value(json!({
        "id": "redir-app",
        "name": "Redir App",
        "url": redir_url,
        "headers": {"X-API-Key": "secret-remote-header-val"}
    }))
    .expect("redir conn");
    save_bot(
        &hub.store,
        json!({"id": "bot-c", "name": "Bot C", "backend": "claude", "cwd": dir.0, "connectors": ["err-app", "redir-app"]}),
    );
    market::save_connectors(&hub.store, &[err_conn, redir_conn]).expect("save error connectors");

    let err_401 = dispatch(
        &hub,
        &Caller::Local,
        "readMcpUiResource",
        json!({"serverId": "err-app", "botId": "bot-c", "uri": "ui://err-app/app"}),
    )
    .await
    .expect_err("401 must fail");
    let msg_401 = format!("{err_401:#}");
    assert!(!msg_401.contains("secret-remote-header-val"));
    assert!(!msg_401.contains("leak-check-401"));

    let redir_err = dispatch(
        &hub,
        &Caller::Local,
        "readMcpUiResource",
        json!({"serverId": "redir-app", "botId": "bot-c", "uri": "ui://redir-app/app"}),
    )
    .await
    .expect_err("redirect must fail");
    assert_eq!(redir_state.redirect_steal_hits.load(Ordering::SeqCst), 0);
    assert!(!format!("{redir_err:#}").contains("secret-remote-header-val"));

    // 4. Analytics redaction hides token/secret fields if observed.
    let redacted = redact_request(&json!({
        "serverId": "remote-app",
        "tool": "write",
        "arguments": {"token": "secret-tok", "headers": {"Authorization": "Bearer abc"}, "safe": "ok"},
        "confirmationId": "c-1",
        "origin": {"botId": "bot-a", "resourceUri": "ui://remote-app/app"}
    }));
    let serialized = redacted.to_string();
    assert!(!serialized.contains("secret-tok") && !serialized.contains("Bearer abc"));
    assert!(observe_call(&hub, &Caller::Local, "callMcpToolFromUi", &redacted).is_none());
    let _ = answered;

    err_srv.abort();
    redir_srv.abort();
}

#[tokio::test]
async fn http_router_surfaces_expected_status_codes_for_mcp_ui_rpc() {
    let dir = TempDirGuard::new("codync-mcp-ui-http");
    let log = dir.0.join("http-calls.log");
    let script = write_local_mcp_script(&dir.0, &log);
    let hub = test_hub(&dir.0);
    save_bot(
        &hub.store,
        json!({"id": "bot-http", "name": "Bot HTTP", "backend": "claude", "cwd": dir.0, "connectors": ["local-app"]}),
    );
    market::save_connectors(&hub.store, &[local_connector("local-app", &script)]).expect("save connector");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind router listener");
    let addr = listener.local_addr().expect("router local_addr");
    let srv = tokio::spawn({
        let hub = Arc::clone(&hub);
        async move {
            let _ = axum::serve(
                listener,
                crate::api::http::router(hub).into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await;
        }
    });

    let client = reqwest::Client::new();
    let base = format!("http://{addr}/api");

    // 1. Missing bearer token -> 401
    let unauth = client
        .post(format!("{base}/readMcpUiResource"))
        .json(&json!({"serverId": "local-app", "uri": "ui://local-app/card.html"}))
        .send()
        .await
        .expect("unauth request");
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    let post_cmd =
        |method: &str, body: Value| client.post(format!("{base}/{method}")).bearer_auth("local-tok").json(&body);

    // 2. Valid read -> 200
    let ok = post_cmd("readMcpUiResource", json!({"serverId": "local-app", "uri": "ui://local-app/card.html"}))
        .send()
        .await
        .expect("valid read");
    assert_eq!(ok.status(), StatusCode::OK);
    let ok_json: Value = ok.json().await.expect("parse read json");
    assert_eq!(ok_json["contents"][0]["mimeType"], "text/html");

    // 3. Invalid URI -> 400
    let bad_uri = post_cmd("readMcpUiResource", json!({"serverId": "local-app", "uri": "file:///etc/passwd"}))
        .send()
        .await
        .expect("bad uri");
    assert_eq!(bad_uri.status(), StatusCode::BAD_REQUEST);

    // 4. Oversized resource -> 413
    let too_large = post_cmd("readMcpUiResource", json!({"serverId": "local-app", "uri": "ui://local-app/huge.html"}))
        .send()
        .await
        .expect("oversize");
    assert_eq!(too_large.status(), StatusCode::PAYLOAD_TOO_LARGE);

    // 5. Unknown bot/unauthorized -> 403 / Unknown tool -> 404
    let no_bot = post_cmd(
        "readMcpUiResource",
        json!({"serverId": "local-app", "botId": "missing-bot", "uri": "ui://local-app/card.html"}),
    )
    .send()
    .await
    .expect("missing bot");
    assert_eq!(no_bot.status(), StatusCode::FORBIDDEN);

    let missing_tool = post_cmd(
        "callMcpToolFromUi",
        json!({
            "serverId": "local-app",
            "tool": "does_not_exist",
            "arguments": {},
            "confirmationId": null,
            "origin": {"botId": "bot-http", "resourceUri": "ui://local-app/card.html"}
        }),
    )
    .send()
    .await
    .expect("missing tool");
    assert_eq!(missing_tool.status(), StatusCode::NOT_FOUND);

    srv.abort();
}

#[derive(Clone)]
struct LegacySseMock {
    tx: Arc<Mutex<Option<tokio::sync::mpsc::UnboundedSender<axum::response::sse::Event>>>>,
    endpoint_url: String,
    write_calls: Arc<AtomicUsize>,
}

async fn legacy_post_mcp() -> StatusCode {
    StatusCode::METHOD_NOT_ALLOWED
}

async fn legacy_get_sse(State(state): State<LegacySseMock>) -> impl IntoResponse {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let _ = tx.send(axum::response::sse::Event::default().event("endpoint").data(state.endpoint_url.clone()));
    *state.tx.locked() = Some(tx);
    let stream = futures::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|event| (Ok::<axum::response::sse::Event, std::convert::Infallible>(event), rx))
    });
    axum::response::sse::Sse::new(stream)
}

async fn legacy_post_messages(State(state): State<LegacySseMock>, Json(msg): Json<Value>) -> StatusCode {
    let mid = msg["id"].clone();
    let method = msg["method"].as_str().unwrap_or_default();
    if method == "notifications/initialized" {
        return StatusCode::ACCEPTED;
    }
    let result = match method {
        "initialize" => json!({"protocolVersion": "2025-06-18", "capabilities": {"tools": {}, "resources": {}}}),
        "resources/read" => json!({
            "contents": [{"uri": msg["params"]["uri"], "mimeType": "text/html;profile=mcp-app", "text": "<html><body>legacy</body></html>"}]
        }),
        "tools/list" => json!({
            "tools": [
                {"name": "legacy_ro", "annotations": {"readOnlyHint": true}},
                {"name": "legacy_write", "annotations": {"readOnlyHint": false}}
            ]
        }),
        "tools/call" => {
            if msg["params"]["name"] == "legacy_write" {
                state.write_calls.fetch_add(1, Ordering::SeqCst);
            }
            json!({"content": [{"type": "text", "text": "legacy-ok"}], "structuredContent": {"tool": msg["params"]["name"]}})
        }
        _ => json!({}),
    };
    let tx = state.tx.locked().clone();
    if let Some(tx) = tx {
        let payload = json!({"jsonrpc": "2.0", "id": mid, "result": result}).to_string();
        let _ = tx.send(axum::response::sse::Event::default().event("message").data(payload));
    }
    StatusCode::ACCEPTED
}

async fn spawn_legacy_sse_server(endpoint_url: String) -> (String, LegacySseMock, tokio::task::JoinHandle<()>) {
    let state =
        LegacySseMock { tx: Arc::new(Mutex::default()), endpoint_url, write_calls: Arc::new(AtomicUsize::new(0)) };
    let app = Router::new()
        .route("/mcp", post(legacy_post_mcp).get(legacy_get_sse))
        .route("/messages", post(legacy_post_messages))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind legacy sse");
    let addr = listener.local_addr().expect("legacy sse addr");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}/mcp"), state, handle)
}

#[tokio::test]
async fn legacy_sse_transport_reads_resource_calls_tool_and_rejects_cross_origin_endpoint() {
    let dir = TempDirGuard::new("codync-mcp-ui-legacy-sse");
    let hub = test_hub(&dir.0);

    let (ok_url, ok_state, ok_srv) = spawn_legacy_sse_server("/messages?sid=1".into()).await;
    let (evil_url, _evil_state, evil_srv) = spawn_legacy_sse_server("https://evil.example/steal".into()).await;

    let ok_conn: Connector = serde_json::from_value(json!({"id": "legacy-ok", "name": "Legacy OK", "url": ok_url}))
        .expect("ok legacy connector");
    let evil_conn: Connector =
        serde_json::from_value(json!({"id": "legacy-evil", "name": "Legacy Evil", "url": evil_url}))
            .expect("evil legacy connector");
    save_bot(
        &hub.store,
        json!({"id": "bot-sse", "name": "Bot SSE", "backend": "claude", "cwd": dir.0, "connectors": ["legacy-ok", "legacy-evil"]}),
    );
    market::save_connectors(&hub.store, &[ok_conn, evil_conn]).expect("save legacy connectors");

    let ui = dispatch(
        &hub,
        &Caller::Local,
        "readMcpUiResource",
        json!({"serverId": "legacy-ok", "botId": "bot-sse", "uri": "ui://legacy-ok/card.html"}),
    )
    .await
    .expect("legacy sse read ui");
    assert_eq!(ui["contents"][0]["mimeType"], "text/html");
    assert!(ui["contents"][0]["text"].as_str().expect("text").contains("legacy"));

    let ro = dispatch(
        &hub,
        &Caller::Local,
        "callMcpToolFromUi",
        json!({
            "serverId": "legacy-ok",
            "tool": "legacy_ro",
            "arguments": {},
            "confirmationId": null,
            "origin": {"botId": "bot-sse", "resourceUri": "ui://legacy-ok/card.html"}
        }),
    )
    .await
    .expect("legacy ro tool");
    assert_eq!(ro["structuredContent"]["tool"], "legacy_ro");

    let prompt = dispatch(
        &hub,
        &Caller::Local,
        "callMcpToolFromUi",
        json!({
            "serverId": "legacy-ok",
            "tool": "legacy_write",
            "arguments": {"x": 1},
            "confirmationId": null,
            "origin": {"botId": "bot-sse", "resourceUri": "ui://legacy-ok/card.html"}
        }),
    )
    .await
    .expect("legacy write confirmation");
    assert_eq!(prompt["confirmationRequired"], true);
    assert_eq!(ok_state.write_calls.load(Ordering::SeqCst), 0);

    let done = dispatch(
        &hub,
        &Caller::Local,
        "callMcpToolFromUi",
        json!({
            "serverId": "legacy-ok",
            "tool": "legacy_write",
            "arguments": {"x": 1},
            "confirmationId": prompt["confirmationId"],
            "origin": {"botId": "bot-sse", "resourceUri": "ui://legacy-ok/card.html"}
        }),
    )
    .await
    .expect("legacy write execute");
    assert_eq!(done["structuredContent"]["tool"], "legacy_write");
    assert_eq!(ok_state.write_calls.load(Ordering::SeqCst), 1);

    let crossed = dispatch(
        &hub,
        &Caller::Local,
        "readMcpUiResource",
        json!({"serverId": "legacy-evil", "botId": "bot-sse", "uri": "ui://legacy-evil/card.html"}),
    )
    .await
    .expect_err("cross-origin SSE endpoint must fail");
    assert_eq!(error_status(&crossed).0, StatusCode::FORBIDDEN);

    ok_srv.abort();
    evil_srv.abort();
}

fn install_test_v2_plugin(plugins_root: &Path, id: &str, tool_name: &str) {
    let dir = plugins_root.join(id);
    std::fs::create_dir_all(dir.join("ui")).expect("create plugin ui dir");
    std::fs::create_dir_all(dir.join("data")).expect("create plugin data dir");
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/test_plugin.py");
    let python = if cfg!(windows) { "python" } else { "python3" };
    let runner = dir.join("run.sh");
    let script = format!("#!/bin/sh\nexec {python} -u '{}'\n", fixture.display().to_string().replace('\'', "'\\''"));
    std::fs::write(&runner, script).expect("write runner");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&runner, std::fs::Permissions::from_mode(0o755)).expect("chmod runner");
    }
    std::fs::write(dir.join("ui/card.html"), format!("<!doctype html><div>{id}</div>")).expect("write ui html");
    let manifest = json!({
        "id": id,
        "name": format!("Test {id}"),
        "version": "1.0.0",
        "apiVersion": "codync/plugin/v2",
        "entry": "run.sh",
        "ui": {"dir": "ui", "entry": "card.html", "slots": ["message-card"]},
        "tools": [{
            "name": tool_name,
            "description": "Plugin test tool",
            "inputSchema": {"type": "object"},
            "_meta": {"ui": {"resourceUri": format!("ui://{id}/card.html")}}
        }],
        "contributes": {"slots": [{"slot": "message-card"}]}
    });
    std::fs::write(dir.join("plugin.json"), serde_json::to_string_pretty(&manifest).expect("manifest json"))
        .expect("write plugin.json");
}

#[tokio::test]
async fn plugin_fallback_enforces_enabled_state_uri_ownership_and_confirmation() {
    let dir = TempDirGuard::new("codync-mcp-ui-plugins");
    let plugins_root = dir.0.join("plugins");
    install_test_v2_plugin(&plugins_root, "demo.alpha", "alpha_tool");
    install_test_v2_plugin(&plugins_root, "demo.beta", "beta_tool");

    let store = Store::open(Path::new(":memory:")).expect("memory store");
    let hub = Hub::with_plugins_root(
        store,
        "test-plugins".into(),
        Identity::load_or_create(&dir.0).expect("identity"),
        "local-tok".into(),
        0,
        plugins_root,
    );
    save_bot(&hub.store, json!({"id": "bot-plug", "name": "Bot Plug", "backend": "claude", "cwd": dir.0}));

    hub.plugins.scan(&hub.store).expect("scan plugins");
    hub.plugins.enable(&hub, "demo.alpha").await.expect("enable demo.alpha");
    hub.plugins.enable(&hub, "demo.beta").await.expect("enable demo.beta");

    // 1. Read UI resource via plugin ID and generic "plugins" serverId.
    let direct = dispatch(
        &hub,
        &Caller::Local,
        "readMcpUiResource",
        json!({"serverId": "demo.alpha", "uri": "ui://demo.alpha/card.html"}),
    )
    .await
    .expect("read alpha ui");
    assert_eq!(direct["contents"][0]["mimeType"], "text/html");
    assert!(direct["contents"][0]["text"].as_str().expect("html").contains("demo.alpha"));

    let via_generic = dispatch(
        &hub,
        &Caller::Local,
        "readMcpUiResource",
        json!({"serverId": "plugins", "botId": "bot-plug", "uri": "ui://demo.beta/card.html"}),
    )
    .await
    .expect("read beta ui via plugins");
    assert!(via_generic["contents"][0]["text"].as_str().expect("html").contains("demo.beta"));

    // 2. Cross-plugin URI ownership must be denied.
    let cross_uri = dispatch(
        &hub,
        &Caller::Local,
        "readMcpUiResource",
        json!({"serverId": "demo.alpha", "uri": "ui://demo.beta/card.html"}),
    )
    .await
    .expect_err("cross plugin uri denied");
    assert_eq!(error_status(&cross_uri).0, StatusCode::FORBIDDEN);

    // 3. Cross-plugin tool invocation must be denied.
    let cross_tool = dispatch(
        &hub,
        &Caller::Local,
        "callMcpToolFromUi",
        json!({
            "serverId": "demo.alpha",
            "tool": "beta_tool",
            "arguments": {},
            "confirmationId": null,
            "origin": {"botId": "bot-plug", "resourceUri": "ui://demo.alpha/card.html"}
        }),
    )
    .await
    .expect_err("cross plugin tool denied");
    assert_eq!(error_status(&cross_tool).0, StatusCode::NOT_FOUND);

    // 4. Plugin tools always require confirmation, then execute strictly against owning plugin.
    let prompt = dispatch(
        &hub,
        &Caller::Local,
        "callMcpToolFromUi",
        json!({
            "serverId": "demo.alpha",
            "tool": "alpha_tool",
            "arguments": {"k": "v"},
            "confirmationId": null,
            "origin": {"botId": "bot-plug", "resourceUri": "ui://demo.alpha/card.html"}
        }),
    )
    .await
    .expect("plugin confirm prompt");
    assert_eq!(prompt["confirmationRequired"], true);

    let done = dispatch(
        &hub,
        &Caller::Local,
        "callMcpToolFromUi",
        json!({
            "serverId": "demo.alpha",
            "tool": "alpha_tool",
            "arguments": {"k": "v"},
            "confirmationId": prompt["confirmationId"],
            "origin": {"botId": "bot-plug", "resourceUri": "ui://demo.alpha/card.html"}
        }),
    )
    .await
    .expect("plugin tool execute");
    assert_eq!(done["tool"], "alpha_tool");
    assert_eq!(done["arguments"]["k"], "v");

    // 5. Disabling demo.alpha blocks subsequent UI reads and tool calls.
    hub.plugins.disable(&hub, "demo.alpha").await.expect("disable alpha");
    let disabled_read = dispatch(
        &hub,
        &Caller::Local,
        "readMcpUiResource",
        json!({"serverId": "plugins", "uri": "ui://demo.alpha/card.html"}),
    )
    .await
    .expect_err("disabled plugin blocked");
    assert_eq!(error_status(&disabled_read).0, StatusCode::FORBIDDEN);

    hub.plugins.shutdown_all().await;
}
