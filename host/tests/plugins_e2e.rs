//! End-to-end integration tests for Codync Plugin Host Runtime, sync protocol, security gates, and L2 hooks.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "test code: a panic is the failure report")]

#[path = "../src/remote/crypto.rs"]
#[expect(dead_code, reason = "the test uses only the device side of the host's crypto")]
mod crypto;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use ed25519_dalek::SigningKey;
use futures::{SinkExt as _, StreamExt as _};
use serde_json::{Value, json};
use sha2::Digest as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn install_fixture_plugin(home: &Path, id: &str, hooks: &Value, ui_html: Option<&str>, mode: Option<&Value>) {
    let dir = home.join("plugins").join(id);
    std::fs::create_dir_all(dir.join("data")).unwrap();

    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/test_plugin.py");
    let runner = dir.join("run.sh");
    let script = format!(
        "#!/bin/sh\nexec {} -X utf8 -u '{}'\n",
        common::python(),
        fixture.display().to_string().replace('\'', "'\\''")
    );
    std::fs::write(&runner, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut perms = std::fs::metadata(&runner).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&runner, perms).unwrap();
    }

    let mut manifest = json!({
        "id": id,
        "name": format!("Test {id}"),
        "version": "1.0.0",
        "apiVersion": "codync/plugin/v1",
        "entry": "run.sh",
        "hooks": hooks,
    });
    if let Some(html) = ui_html {
        let ui_dir = dir.join("ui");
        std::fs::create_dir_all(&ui_dir).unwrap();
        std::fs::write(ui_dir.join("index.html"), html).unwrap();
        std::fs::write(ui_dir.join("app.js"), "console.log('plugin');").unwrap();
        manifest["ui"] = json!({"dir": "ui", "entry": "index.html", "slots": ["sidebar"]});
    }
    std::fs::write(dir.join("plugin.json"), serde_json::to_string_pretty(&manifest).unwrap()).unwrap();
    if let Some(mode_json) = mode {
        std::fs::write(dir.join("data/mode.json"), serde_json::to_string_pretty(&mode_json).unwrap()).unwrap();
    }
}

fn read_plugin_events(home: &Path, id: &str) -> Vec<Value> {
    let path = home.join("plugins").join(id).join("data/events.jsonl");
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .collect()
}

fn find_plugin(snap: &Value, id: &str) -> Value {
    snap["plugins"]
        .as_array()
        .and_then(|arr| arr.iter().find(|p| p["id"] == id))
        .cloned()
        .unwrap_or_else(|| panic!("plugin {id} missing from snapshot: {snap}"))
}

/// A server may refuse an oversized body by closing the connection before the client finishes writing it. That
/// surfaces as a reset, broken pipe or incomplete message instead of the 413 response the route also sends.
fn closed_while_sending_oversized_body(error: &reqwest::Error) -> bool {
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(error) = source {
        if let Some(io) = error.downcast_ref::<std::io::Error>()
            && matches!(
                io.kind(),
                std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::UnexpectedEof
            )
        {
            return true;
        }
        let text = error.to_string();
        if text.contains("IncompleteMessage")
            || text.contains("connection reset")
            || text.contains("Connection reset")
            || text.contains("broken pipe")
            || text.contains("Broken pipe")
            || text.contains("connection closed before message completed")
        {
            return true;
        }
        source = std::error::Error::source(error);
    }
    false
}

async fn get_plugins(host: &common::host::Host) -> (reqwest::StatusCode, Option<String>, Value) {
    let res =
        reqwest::Client::new().get(format!("{}/api/plugins", host.base)).bearer_auth(&host.token).send().await.unwrap();
    let status = res.status();
    let etag = res.headers().get("etag").and_then(|v| v.to_str().ok()).map(str::to_owned);
    let body = res.json().await.unwrap();
    (status, etag, body)
}

async fn start_isolated_host(extra_env: &[(&str, &std::ffi::OsStr)]) -> common::host::Host {
    let mut env = Vec::with_capacity(extra_env.len() + 1);
    env.push(("CODYNC_BUNDLED_PLUGINS", std::ffi::OsStr::new("off")));
    env.extend_from_slice(extra_env);
    common::host::Host::start_with(&env).await
}

#[tokio::test]
async fn unauthenticated_plugin_routes_return_401() {
    let host = start_isolated_host(&[]).await;
    let client = reqwest::Client::new();

    for (method, path) in [
        ("GET", "/api/plugins"),
        ("POST", "/api/plugins/alpha/enable"),
        ("POST", "/api/plugins/alpha/disable"),
        ("POST", "/api/plugins/alpha/reload"),
        ("POST", "/api/plugins/alpha/uninstall"),
        ("GET", "/api/plugins/alpha/ui/deadbeef/index.html"),
    ] {
        let req = match method {
            "GET" => client.get(format!("{}{path}", host.base)),
            _ => client.post(format!("{}{path}", host.base)),
        };
        assert_eq!(req.send().await.unwrap().status(), 401, "{method} {path} without token");

        let req_bad = match method {
            "GET" => client.get(format!("{}{path}", host.base)).bearer_auth("wrong-token"),
            _ => client.post(format!("{}{path}", host.base)).bearer_auth("wrong-token"),
        };
        assert_eq!(req_bad.send().await.unwrap().status(), 401, "{method} {path} wrong token");
    }
}

#[tokio::test]
async fn snapshot_since_rev_304_sse_events_ui_confinement_and_corrupt_plugin_isolation() {
    if common::python_missing() {
        return;
    }
    let mut host = start_isolated_host(&[
        ("ANTHROPIC_API_KEY", std::ffi::OsStr::new("sk-ant-simulated-secret")),
        ("OPENAI_API_KEY", std::ffi::OsStr::new("sk-openai-simulated-secret")),
        ("AWS_SECRET_ACCESS_KEY", std::ffi::OsStr::new("aws-simulated-secret")),
    ])
    .await;
    host.restart(|home| {
        install_fixture_plugin(home, "alpha", &json!([{"event": "before_turn"}]), Some("<h1>v1</h1>"), None);
        // Corrupt plugin must degrade safely without blocking host startup.
        let broken = home.join("plugins/broken");
        std::fs::create_dir_all(&broken).unwrap();
        std::fs::write(
            broken.join("plugin.json"),
            r#"{"id":"broken","name":"Broken","version":"1.0.0","apiVersion":"wrong/v99","entry":"missing.sh"}"#,
        )
        .unwrap();
    })
    .await;

    let mut events_rx = host.events().await;
    let mut saw_hello = false;
    let mut saw_catchup_plugins = false;
    let hello_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < hello_deadline && (!saw_hello || !saw_catchup_plugins) {
        if let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(500), events_rx.recv()).await {
            if ev["type"] == "hello" {
                assert!(ev["pluginsRev"].as_u64().is_some_and(|r| r >= 1), "hello missing pluginsRev: {ev}");
                saw_hello = true;
            } else if ev["type"] == "plugins.snapshot" {
                saw_catchup_plugins = true;
            }
        }
    }
    assert!(saw_hello && saw_catchup_plugins, "missing SSE hello pluginsRev or plugins.snapshot catch-up");

    let hello = host.call("hello", json!({})).await;
    assert_eq!(hello["pluginCapabilities"], json!(["alpha@codync/plugin/v1"]));

    let (status, etag, snap) = get_plugins(&host).await;
    assert_eq!(status, 200);
    let rev = snap["rev"].as_u64().unwrap();
    assert!(rev >= 1);
    let etag = etag.expect("ETag header present");
    assert_eq!(etag, format!("\"{rev}\""));

    let alpha = find_plugin(&snap, "alpha");
    assert_eq!(alpha["state"], "running");
    let broken = find_plugin(&snap, "broken");
    assert_eq!(broken["state"], "degraded");
    let bundle_hash = alpha["ui"]["bundleHash"].as_str().unwrap().to_owned();
    assert_eq!(bundle_hash.len(), 64);

    // `?since_rev` and `If-None-Match` return 304 Not Modified with ETag.
    let client = reqwest::Client::new();
    let res_since =
        client.get(format!("{}/api/plugins?since_rev={rev}", host.base)).bearer_auth(&host.token).send().await.unwrap();
    assert_eq!(res_since.status(), 304);
    assert_eq!(res_since.headers().get("etag").unwrap().to_str().unwrap(), etag);

    let res_etag = client
        .get(format!("{}/api/plugins", host.base))
        .bearer_auth(&host.token)
        .header("if-none-match", &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(res_etag.status(), 304);

    // Env isolation & private data/ write check.
    common::eventually("alpha initialized", Duration::from_secs(5), async || {
        read_plugin_events(&host.home, "alpha").iter().any(|e| e["event"] == "initialize")
    })
    .await;
    let init_ev = read_plugin_events(&host.home, "alpha").into_iter().find(|e| e["event"] == "initialize").unwrap();
    assert_eq!(init_ev["strippedEnv"], true, "sensitive host env vars leaked into plugin: {init_ev}");
    assert_eq!(init_ev["home"], init_ev["envDataDir"], "plugin HOME should isolate to plugin data dir: {init_ev}");

    // UI bundle serving: valid, stale hash 404, traversal 400, symlink escape 403.
    let ok_ui = client
        .get(format!("{}/api/plugins/alpha/ui/{bundle_hash}/index.html", host.base))
        .bearer_auth(&host.token)
        .send()
        .await
        .unwrap();
    assert_eq!(ok_ui.status(), 200);
    assert_eq!(ok_ui.headers().get("cache-control").unwrap(), "public, max-age=31536000, immutable");
    assert_eq!(ok_ui.headers().get("content-type").unwrap(), "text/html; charset=utf-8");
    assert_eq!(ok_ui.text().await.unwrap(), "<h1>v1</h1>");

    let stale_ui = client
        .get(format!("{}/api/plugins/alpha/ui/stalehash/index.html", host.base))
        .bearer_auth(&host.token)
        .send()
        .await
        .unwrap();
    assert_eq!(stale_ui.status(), 404);

    // Test unnormalized wire traversal (`..`) over raw TCP as well as `%252e%252e` via reqwest
    // (client URL parsers normalize `/%2e%2e/` away before sending).
    {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let addr = host.base.strip_prefix("http://").unwrap();
        let mut sock = tokio::net::TcpStream::connect(addr).await.unwrap();
        let req = format!(
            "GET /api/plugins/alpha/ui/{bundle_hash}/../plugin.json HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {}\r\nConnection: close\r\n\r\n",
            host.token
        );
        sock.write_all(req.as_bytes()).await.unwrap();
        let mut raw_resp = String::new();
        sock.read_to_string(&mut raw_resp).await.unwrap();
        assert!(raw_resp.starts_with("HTTP/1.1 400 "), "expected 400 for raw traversal, got: {raw_resp}");
    }

    let trav_ui = client
        .get(format!("{}/api/plugins/alpha/ui/{bundle_hash}/%252e%252e/plugin.json", host.base))
        .bearer_auth(&host.token)
        .send()
        .await
        .unwrap();
    assert_eq!(trav_ui.status(), 400);

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(host.home.join("token"), host.home.join("plugins/alpha/ui/leak.txt")).unwrap();
        let symlink_ui = client
            .get(format!("{}/api/plugins/alpha/ui/{bundle_hash}/leak.txt", host.base))
            .bearer_auth(&host.token)
            .send()
            .await
            .unwrap();
        assert_eq!(symlink_ui.status(), 403);
        std::fs::remove_file(host.home.join("plugins/alpha/ui/leak.txt")).unwrap();
    }

    // Disable -> SSE plugins.changed + bumps rev; Enable -> SSE plugins.changed + restarts.
    let dis_res =
        client.post(format!("{}/api/plugins/alpha/disable", host.base)).bearer_auth(&host.token).send().await.unwrap();
    assert_eq!(dis_res.status(), 200);
    assert_eq!(dis_res.json::<Value>().await.unwrap()["state"], "disabled");

    let changed = loop {
        let ev = tokio::time::timeout(Duration::from_secs(5), events_rx.recv()).await.unwrap().unwrap();
        if ev["type"] == "plugins.changed" && find_plugin(&ev, "alpha")["state"] == "disabled" {
            break ev;
        }
    };
    assert!(changed["rev"].as_u64().unwrap() > rev);

    let en_res =
        client.post(format!("{}/api/plugins/alpha/enable", host.base)).bearer_auth(&host.token).send().await.unwrap();
    assert_eq!(en_res.status(), 200);
    assert_eq!(en_res.json::<Value>().await.unwrap()["state"], "running");
}

#[tokio::test]
async fn reload_refreshes_ui_hash_and_kills_stubborn_process_group_then_uninstall_cleans_up() {
    if common::python_missing() {
        return;
    }
    let mut host = start_isolated_host(&[]).await;
    host.restart(|home| {
        install_fixture_plugin(
            home,
            "stubborn",
            &json!([{"event": "before_turn"}]),
            Some("<h1>v1</h1>"),
            Some(&json!({"mode": "stubborn_with_child"})),
        );
    })
    .await;

    let (_, _, snap1) = get_plugins(&host).await;
    let p1 = find_plugin(&snap1, "stubborn");
    assert_eq!(p1["state"], "running");
    let hash1 = p1["ui"]["bundleHash"].as_str().unwrap().to_owned();

    let pid_file = host.home.join("plugins/stubborn/data/pid");
    let child_pid_file = host.home.join("plugins/stubborn/data/child.pid");
    common::eventually("stubborn pid files exist", Duration::from_secs(5), async || {
        pid_file.exists() && child_pid_file.exists()
    })
    .await;
    let old_pid = std::fs::read_to_string(&pid_file).unwrap().trim().to_owned();
    let old_child_pid = std::fs::read_to_string(&child_pid_file).unwrap().trim().to_owned();
    assert!(common::alive(&old_pid) && common::alive(&old_child_pid));

    // Modify UI bundle & reload while the old instance is stubborn (ignores shutdown & SIGTERM).
    std::fs::write(host.home.join("plugins/stubborn/ui/index.html"), "<h1>v2</h1>").unwrap();
    let client = reqwest::Client::new();
    let reload_res = client
        .post(format!("{}/api/plugins/stubborn/reload", host.base))
        .bearer_auth(&host.token)
        .send()
        .await
        .unwrap();
    assert_eq!(reload_res.status(), 200);
    let p2: Value = reload_res.json().await.unwrap();
    assert_eq!(p2["state"], "running");
    let hash2 = p2["ui"]["bundleHash"].as_str().unwrap().to_owned();
    assert_ne!(hash1, hash2);

    // Old parent and child sleeper in the process group must both be dead (zero orphans).
    assert!(!common::alive(&old_pid), "old plugin process {old_pid} leaked after reload");
    assert!(!common::alive(&old_child_pid), "old descendant {old_child_pid} leaked after reload");

    // Old hash returns 404; new hash serves updated UI.
    assert_eq!(
        client
            .get(format!("{}/api/plugins/stubborn/ui/{hash1}/index.html", host.base))
            .bearer_auth(&host.token)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    let ui_v2 = client
        .get(format!("{}/api/plugins/stubborn/ui/{hash2}/index.html", host.base))
        .bearer_auth(&host.token)
        .send()
        .await
        .unwrap();
    assert_eq!(ui_v2.status(), 200);
    assert_eq!(ui_v2.text().await.unwrap(), "<h1>v2</h1>");

    let new_pid = std::fs::read_to_string(&pid_file).unwrap().trim().to_owned();
    let new_child_pid = std::fs::read_to_string(&child_pid_file).unwrap().trim().to_owned();

    // Uninstall removes directory and reaps process group cleanly.
    let uninst = client
        .post(format!("{}/api/plugins/stubborn/uninstall", host.base))
        .bearer_auth(&host.token)
        .send()
        .await
        .unwrap();
    assert_eq!(uninst.status(), 200);
    let snap_after: Value = uninst.json().await.unwrap();
    assert_eq!(snap_after["plugins"].as_array().unwrap().as_slice(), &[] as &[Value]);
    assert!(!host.home.join("plugins/stubborn").exists());
    assert!(!common::alive(&new_pid));
    assert!(!common::alive(&new_child_pid));
}

#[tokio::test]
async fn three_consecutive_crashes_degrade_and_reload_recovers() {
    if common::python_missing() {
        return;
    }
    let mut host = start_isolated_host(&[]).await;
    host.restart(|home| {
        install_fixture_plugin(
            home,
            "crasher",
            &json!([{"event": "before_turn", "timeoutMs": 500}]),
            None,
            Some(&json!({"hookMode": "crash"})),
        );
    })
    .await;

    let bot = host.fixture_bot("Tester", "history_agent.py", "").await;
    let mut events_rx = host.events().await;

    // Trigger 3 consecutive hook crashes: host fails open each time so replies still succeed!
    for i in 1..=3 {
        host.reply(&bot, &format!("Message {i}")).await;
        if i < 3 {
            common::eventually("crasher restarted after crash", Duration::from_secs(5), async || {
                let (_, _, snap) = get_plugins(&host).await;
                let p = find_plugin(&snap, "crasher");
                p["state"] == "running" && p["crashCount"].as_u64() == Some(i)
            })
            .await;
        }
    }

    common::eventually("crasher degraded after 3 crashes", Duration::from_secs(5), async || {
        let (_, _, snap) = get_plugins(&host).await;
        let p = find_plugin(&snap, "crasher");
        p["state"] == "degraded" && p["crashCount"] == 3
    })
    .await;

    let degraded_ev = loop {
        let ev = tokio::time::timeout(Duration::from_secs(5), events_rx.recv()).await.unwrap().unwrap();
        if ev["type"] == "plugins.changed" && find_plugin(&ev, "crasher")["state"] == "degraded" {
            break ev;
        }
    };
    assert_eq!(find_plugin(&degraded_ev, "crasher")["crashCount"], 3);

    // Fix plugin mode and reload: resets crash_count=0 and becomes running again.
    std::fs::write(host.home.join("plugins/crasher/data/mode.json"), r#"{"hookMode":"allow"}"#).unwrap();
    let client = reqwest::Client::new();
    let reload =
        client.post(format!("{}/api/plugins/crasher/reload", host.base)).bearer_auth(&host.token).send().await.unwrap();
    assert_eq!(reload.status(), 200);
    let summary: Value = reload.json().await.unwrap();
    assert_eq!(summary["state"], "running");
    assert_eq!(summary["crashCount"], 0);

    host.reply(&bot, "Message 4").await;
    assert!(read_plugin_events(&host.home, "crasher").iter().any(|e| e["event"] == "before_turn"));
}

#[tokio::test]
async fn l2_hooks_live_chain_timeout_fail_open_and_group_skip() {
    if common::python_missing() {
        return;
    }
    let mut host = start_isolated_host(&[]).await;
    host.restart(|home| {
        install_fixture_plugin(
            home,
            "auditor",
            &json!([
                {"event": "before_turn", "timeoutMs": 300},
                {"event": "on_group_turn", "timeoutMs": 300},
                {"event": "after_reply", "timeoutMs": 300}
            ]),
            None,
            Some(&json!({"hookMode": "allow"})),
        );
    })
    .await;

    let bot = host.fixture_bot("Tester", "history_agent.py", "").await;
    let group = host.call("createBot", json!({"name": "Room", "kind": "group", "members": [&bot]})).await["bot"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 1) Normal 1-on-1 turn triggers `before_turn` with sanitized metadata only.
    host.reply(&bot, "Message 1 secret_prompt_xyz").await;
    common::eventually("before_turn logged", Duration::from_secs(5), async || {
        read_plugin_events(&host.home, "auditor").iter().any(|e| e["event"] == "before_turn")
    })
    .await;
    let events_raw = std::fs::read_to_string(host.home.join("plugins/auditor/data/events.jsonl")).unwrap();
    assert!(!events_raw.contains("secret_prompt_xyz"), "prompt text leaked to plugin hook context: {events_raw}");

    // 2) Timeout mode -> Fail-open: host reply completes cleanly even though plugin sleeps 1.5s (> 300ms).
    std::fs::write(host.home.join("plugins/auditor/data/mode.json"), r#"{"hookMode":"sleep","sleepSecs":1.5}"#)
        .unwrap();
    let started = Instant::now();
    host.reply(&bot, "Message 2").await;
    assert!(started.elapsed() < Duration::from_secs(5), "hook timeout stalled turn");

    // 3) Normal group turn triggers `on_group_turn` AND async non-blocking `after_reply`.
    std::fs::write(host.home.join("plugins/auditor/data/mode.json"), r#"{"hookMode":"allow"}"#).unwrap();
    host.reply(&group, "@Tester Message 3").await;
    common::eventually("on_group_turn and after_reply logged", Duration::from_secs(5), async || {
        let evs = read_plugin_events(&host.home, "auditor");
        evs.iter().any(|e| e["event"] == "on_group_turn") && evs.iter().any(|e| e["event"] == "after_reply")
    })
    .await;

    // 4) Group hook returning `skip` finishes group turn safely without crashing.
    std::fs::write(host.home.join("plugins/auditor/data/mode.json"), r#"{"hookMode":"skip"}"#).unwrap();
    let before_group_count = host.call("history", json!({"botId": &group})).await["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "agent")
        .count();
    host.call("send", json!({"botId": &group, "text": "@Tester skip me"})).await;
    common::eventually("group settles idle after plugin skip", Duration::from_secs(5), async || {
        common::bot(&host.snapshot().await, &group)["status"] == "idle"
    })
    .await;
    let after_group_count = host.call("history", json!({"botId": &group})).await["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "agent")
        .count();
    assert_eq!(before_group_count, after_group_count, "skipped member still replied");
}

// --- Paired Device /channel tests ---

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

struct Phone {
    ws: Ws,
    sealer: crypto::Sealer,
    opener: crypto::Opener,
}

impl Phone {
    async fn connect(host: &common::host::Host, key: &SigningKey, sk: &[u8; 32], pair: bool) -> Self {
        let url = format!("{}/channel?v=1", host.base.replace("http://", "ws://"));
        let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
        let cid = crypto::computer_id_raw(sk);
        let dk = key.verifying_key().to_bytes();
        let ek = crypto::KemSecret::generate();
        let ek_pub = ek.public();
        let n = crypto::random::<32>();
        let sig = crypto::sign(key, &crypto::hs1_input(&cid, &dk, &ek_pub, &n));
        let hello = json!({
            "t": "hello", "v": 2, "dk": crypto::b64(&dk), "ek": crypto::b64(&ek_pub),
            "n": crypto::b64(&n), "sig": crypto::b64(&sig), "pair": pair
        });
        ws.send(hello.to_string().into()).await.unwrap();
        let welcome: Value = serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(welcome["t"], "welcome", "{welcome}");
        let ct = crypto::unb64(welcome["ct"].as_str().unwrap()).unwrap();
        let th = crypto::transcript_hash(&cid, &dk, &ek_pub, &n, &ct);
        crypto::verify(sk, &th, &crypto::unb64_n(welcome["sig"].as_str().unwrap()).unwrap()).unwrap();
        let keys = crypto::channel_keys(&ek.decapsulate(&ct).unwrap(), &th);
        Self { ws, sealer: crypto::Sealer::new(keys.d2h), opener: crypto::Opener::new(keys.h2d, 16 << 20) }
    }

    async fn send(&mut self, v: Value) {
        for f in self.sealer.seal(v.to_string().as_bytes()).unwrap() {
            self.ws.send(f.to_string().into()).await.unwrap();
        }
    }

    async fn next_inner(&mut self) -> Value {
        use tokio_tungstenite::tungstenite::Message;
        loop {
            let msg = tokio::time::timeout(Duration::from_secs(20), self.ws.next()).await.unwrap().unwrap().unwrap();
            if let Message::Text(t) = msg {
                let f: Value = serde_json::from_str(t.as_str()).unwrap();
                if let Some(bytes) = self.opener.open(&f).unwrap() {
                    return serde_json::from_slice(&bytes).unwrap();
                }
            }
        }
    }

    async fn rpc(&mut self, id: u64, m: &str, b: Value) -> Value {
        self.send(json!({"id": id, "m": m, "b": b})).await;
        loop {
            let v = self.next_inner().await;
            if v["id"] == id && v.get("ev").is_none() {
                return v;
            }
        }
    }
}

fn query_param(url: &str, name: &str) -> String {
    url.split(['?', '&']).find_map(|p| p.strip_prefix(&format!("{name}="))).unwrap().to_owned()
}

fn test_certificate(device_key: &str, user_id: &str) -> Value {
    let exp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() + 60_000;
    let payload =
        json!({"v": 1, "deviceKey": device_key, "userId": user_id, "email": "plugin@example.com", "exp": exp})
            .to_string();
    let key = SigningKey::from_bytes(&common::TEST_CLOUD_SEED);
    let sig = crypto::sign(&key, format!("codync/device-cert/v1\n{payload}").as_bytes());
    json!({"payload": payload, "sig": crypto::b64(&sig)})
}

#[tokio::test]
async fn channel_paired_device_reads_plugins_and_refuses_local_only_403() {
    if common::python_missing() {
        return;
    }
    let mut host = start_isolated_host(&[]).await;
    host.restart(|home| {
        install_fixture_plugin(home, "mobile-ui", &json!([]), Some("<h1>Mobile UI</h1>"), None);
    })
    .await;

    let qr = host.call("pairing", json!({})).await;
    let url = qr["pairingUrl"].as_str().unwrap();
    let sk: [u8; 32] = crypto::unb64_n(&query_param(url, "sk")).unwrap();
    let key = SigningKey::from_bytes(&crypto::random());

    let mut pair_phone = Phone::connect(&host, &key, &sk, true).await;
    let cert = test_certificate(&crypto::b64(key.verifying_key().as_bytes()), "user_p");
    pair_phone
        .send(json!({"id": 1, "m": "pair", "b": {"code": query_param(url, "code"), "name": "Plugin Phone", "platform": "ios", "certificate": cert}}))
        .await;
    let req = loop {
        let list = host.call("pairingRequests", json!({})).await;
        if let Some(r) = list["requests"].as_array().and_then(|r| r.first()) {
            break r.clone();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    host.call("decidePairing", json!({"requestId": req["requestId"], "approve": true})).await;
    assert_eq!(pair_phone.next_inner().await["ok"]["computerId"], crypto::computer_id(&sk));

    let mut phone = Phone::connect(&host, &key, &sk, false).await;

    // 1. Paired device reads `pluginsSnapshot` & incremental `sinceRev`.
    let snap_resp = phone.rpc(1, "pluginsSnapshot", json!({})).await;
    let snap = &snap_resp["ok"];
    assert_eq!(snap["type"], "plugins.snapshot");
    let p = find_plugin(snap, "mobile-ui");
    let hash = p["ui"]["bundleHash"].as_str().unwrap().to_owned();
    let rev = snap["rev"].as_u64().unwrap();

    let unchanged_resp = phone.rpc(2, "pluginsSnapshot", json!({"sinceRev": rev})).await;
    assert_eq!(unchanged_resp["ok"]["unchanged"], true);

    // 2. Paired device reads `pluginUiAsset`.
    let asset_resp =
        phone.rpc(3, "pluginUiAsset", json!({"id": "mobile-ui", "hash": hash, "path": "index.html"})).await;
    let asset = &asset_resp["ok"];
    assert_eq!(asset["contentType"], "text/html; charset=utf-8");
    assert_eq!(asset["cacheControl"], "public, max-age=31536000, immutable");
    let decoded = STANDARD.decode(asset["body"].as_str().unwrap()).unwrap();
    assert_eq!(String::from_utf8(decoded).unwrap(), "<h1>Mobile UI</h1>");

    // 3. LOCAL_ONLY mutations are refused with 403 over `/channel`.
    for (idx, method) in ["pluginEnable", "pluginDisable", "pluginReload", "pluginUninstall"].into_iter().enumerate() {
        let res = phone.rpc((idx + 10) as u64, method, json!({"id": "mobile-ui"})).await;
        assert_eq!(res["err"]["status"], 403, "{method} should return 403 over /channel: {res}");
    }
}

fn install_scoped_plugin(
    home: &Path,
    id: &str,
    scopes: &[&str],
    hooks: &Value,
    ui_html: Option<&str>,
    slots: &Value,
    mode: Option<&Value>,
) {
    install_fixture_plugin(home, id, hooks, ui_html, mode);
    let manifest_path = home.join("plugins").join(id).join("plugin.json");
    let mut manifest: Value = serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
    manifest["scopes"] = json!(scopes);
    manifest["slots"] = slots.clone();
    std::fs::write(&manifest_path, serde_json::to_string_pretty(&manifest).unwrap()).unwrap();
}

#[tokio::test]
async fn w3_bounded_concurrent_hooks_complete_under_700ms_and_fuse_overrides() {
    if common::python_missing() {
        return;
    }
    let mut host = start_isolated_host(&[]).await;
    host.restart(|home| {
        for (idx, hook_mode) in [(1, "modify"), (2, "defer"), (3, "allow")] {
            install_scoped_plugin(
                home,
                &format!("p{idx}"),
                &[],
                &json!([{"event": "before_turn", "timeoutMs": 1500}]),
                None,
                &json!([]),
                Some(&json!({"hookMode": hook_mode, "delayMs": 400})),
            );
        }
    })
    .await;

    let bot = host.fixture_bot("Tester", "history_agent.py", "").await;
    let started = Instant::now();
    // Each of the 3 plugins sleeps 400ms. Sequential would be >1200ms; bounded concurrent must finish <700ms (plus turn startup overhead).
    host.reply(&bot, "Concurrent hook check").await;
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_millis(1100), "3x400ms hooks appear serialized (total turn elapsed {elapsed:?})");
    for idx in 1..=3 {
        let evs = read_plugin_events(&host.home, &format!("p{idx}"));
        assert!(evs.iter().any(|e| e["event"] == "before_turn"), "p{idx} missed before_turn");
    }

    // Make p3 return fuse -> turn aborted before running bot.
    std::fs::write(host.home.join("plugins/p3/data/mode.json"), r#"{"hookMode":"fuse","delayMs":0}"#).unwrap();
    let fuse_res = host.call("send", json!({"botId": &bot, "text": "Should fuse"})).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_ne!(fuse_res["ok"], json!(false));
    let entries = host.call("history", json!({"botId": &bot})).await["entries"].as_array().unwrap().clone();
    let reply_count = entries.iter().filter(|e| e["kind"] == "agent").count();
    assert_eq!(reply_count, 1, "fuse verdict should block second reply: {entries:?}");
}

#[tokio::test]
async fn bridge_token_isolation_sanitization_storage_quotas_and_revocation() {
    if common::python_missing() {
        return;
    }
    let mut host = start_isolated_host(&[]).await;
    host.restart(|home| {
        install_scoped_plugin(
            home,
            "org-chart",
            &["bots:read", "routines:read", "plugin:storage:read", "plugin:storage:write"],
            &json!([]),
            Some("<h1>Org</h1>"),
            &json!([{"slot": "main-nav", "title": "Org Chart", "icon": "flowchart", "entry": "index.html"}]),
            None,
        );
        install_scoped_plugin(home, "limited", &["bots:read"], &json!([]), Some("<h1>Limited</h1>"), &json!([]), None);
    })
    .await;

    let bot = host.fixture_bot("Lead Bot", "history_agent.py", "sk-super-secret-key-12345").await;
    let group =
        host.call("createBot", json!({"name": "Team Room", "kind": "group", "members": [&bot]})).await["bot"]["id"]
            .as_str()
            .unwrap()
            .to_owned();
    let missing_dir = std::env::temp_dir().join(format!("codync-missing-{}", uuid::Uuid::new_v4()));
    let _ =
        host.refused("startThread", json!({"text": "Hello", "setup": {"backend": "claude", "cwd": missing_dir}})).await;
    let snap = host.snapshot().await;
    let plain_bot = snap["bots"].as_array().unwrap().iter().find(|b| b["plain"] == true).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let _routine = host
        .call(
            "saveRoutine",
            json!({
                "botId": &bot,
                "name": "Daily Digest",
                "instruction": "summarize",
                "triggers": [{"type": "webhook"}]
            }),
        )
        .await;

    let client = reqwest::Client::new();

    // 1. Summary exposes `slots` cleanly.
    let (_, _, snap) = get_plugins(&host).await;
    let org_summary = find_plugin(&snap, "org-chart");
    assert_eq!(org_summary["slots"][0]["slot"], "main-nav");

    // 2. Issue Bridge Token via `POST /api/plugins/{id}/bridge-token` (requires hub token).
    let unauth_issue = client.post(format!("{}/api/plugins/org-chart/bridge-token", host.base)).send().await.unwrap();
    assert_eq!(unauth_issue.status(), 401);

    let issued_res = client
        .post(format!("{}/api/plugins/org-chart/bridge-token", host.base))
        .bearer_auth(&host.token)
        .send()
        .await
        .unwrap();
    assert_eq!(issued_res.status(), 200);
    let issued: Value = issued_res.json().await.unwrap();
    let bridge_token = issued["token"].as_str().unwrap().to_owned();
    assert_eq!(issued["pluginId"], "org-chart");
    assert!(issued["expiresAt"].as_i64().unwrap() - issued["issuedAt"].as_i64().unwrap() >= 14 * 60 * 1000);

    // 3. Isolation: hub Bearer token MUST be rejected by /api/plugins/bridge/*,
    //    and Bridge token MUST be rejected by /api/plugins (admin routes).
    assert_eq!(
        client
            .get(format!("{}/api/plugins/bridge/bots", host.base))
            .bearer_auth(&host.token)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        client
            .get(format!("{}/api/plugins", host.base))
            .header("authorization", format!("Bridge {bridge_token}"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );

    // 4. `bots:read` returns sanitized bots (excludes plain/threads/deleted, no command/cwd/projects/apiKey).
    let bots_res = client
        .get(format!("{}/api/plugins/bridge/bots", host.base))
        .header("authorization", format!("Bridge {bridge_token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(bots_res.status(), 200);
    let bots_json: Value = bots_res.json().await.unwrap();
    let bots_str = bots_json.to_string();
    assert!(!bots_str.contains("sk-super-secret-key-12345"), "secret leaked: {bots_str}");
    assert!(!bots_str.contains(&plain_bot), "plain bot should be excluded: {bots_str}");
    let listed = bots_json["bots"].as_array().unwrap();
    let bot_entry = listed.iter().find(|b| b["id"] == bot).unwrap();
    assert!(bot_entry.get("command").is_none());
    assert!(bot_entry.get("loginProfile").is_none());
    assert!(bot_entry.get("cwd").is_none());
    assert!(bot_entry.get("projects").is_none());
    assert!(bot_entry.get("sharedFolders").is_none());
    assert!(listed.iter().any(|b| b["id"] == group));

    // 5. `routines:read` returns public routines without webhookKey.
    let routines_res = client
        .get(format!("{}/api/plugins/bridge/routines?botId={bot}", host.base))
        .header("authorization", format!("Bridge {bridge_token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(routines_res.status(), 200);
    let routines_json: Value = routines_res.json().await.unwrap();
    let r_arr = routines_json["routines"].as_array().unwrap();
    assert_eq!(r_arr.len(), 1);
    assert_eq!(r_arr[0]["name"], "Daily Digest");
    assert!(r_arr[0].get("webhookKey").is_none());

    // 6. Missing scope -> 403.
    let limited_tok = client
        .post(format!("{}/api/plugins/limited/bridge-token", host.base))
        .bearer_auth(&host.token)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        client
            .get(format!("{}/api/plugins/bridge/routines", host.base))
            .header("authorization", format!("Bridge {limited_tok}"))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        client
            .put(format!("{}/api/plugins/bridge/storage/layout.v1", host.base))
            .header("authorization", format!("Bridge {limited_tok}"))
            .json(&json!({"value": {"x": 1}}))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );

    // 7. Confined KV storage: write, read, list, delete, bad keys, symlink escape, 64 KiB & 2 MiB quotas.
    let put_ok = client
        .put(format!("{}/api/plugins/bridge/storage/layout.v1", host.base))
        .header("authorization", format!("Bridge {bridge_token}"))
        .json(&json!({"value": {"nodes": {"a": {"x": 10, "y": 20}}}}))
        .send()
        .await
        .unwrap();
    assert_eq!(put_ok.status(), 200);
    assert!(host.home.join("plugins/org-chart/data/kv/layout.v1.json").exists());

    let get_ok: Value = client
        .get(format!("{}/api/plugins/bridge/storage/layout.v1", host.base))
        .header("authorization", format!("Bridge {bridge_token}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(get_ok["found"], true);
    assert_eq!(get_ok["value"]["nodes"]["a"]["x"], 10);

    let list_ok: Value = client
        .get(format!("{}/api/plugins/bridge/storage", host.base))
        .header("authorization", format!("Bridge {bridge_token}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list_ok["keys"], json!(["layout.v1"]));

    // Bad keys rejected (400) via `/bridge/call` & HTTP.
    for bad_key in ["..", ".", "../escape", "a/b", &"k".repeat(65)] {
        let bad = client
            .post(format!("{}/api/plugins/bridge/call", host.base))
            .header("authorization", format!("Bridge {bridge_token}"))
            .json(&json!({"method": "storage.set", "params": {"key": bad_key, "value": 1}}))
            .send()
            .await
            .unwrap();
        assert_eq!(bad.status(), 400, "bad key `{bad_key}` should return 400");
    }

    // 64 KiB single value cap -> 413.
    let too_big_val = "a".repeat(65 * 1024);
    let over_single = client
        .put(format!("{}/api/plugins/bridge/storage/big_key", host.base))
        .header("authorization", format!("Bridge {bridge_token}"))
        .json(&json!({"value": too_big_val}))
        .send()
        .await
        .unwrap();
    assert_eq!(over_single.status(), 413);
    assert!(!host.home.join("plugins/org-chart/data/kv/big_key.json").exists());

    // 128 KiB route-level DefaultBodyLimit rejects oversized requests before JSON parsing and never touches disk.
    // A one-off client with no idle pool and `Connection: close` keeps a reset from poisoning later requests. The
    // server may answer 413 or close the connection while the body is still being written; both are the rejection.
    let over_body_val = "b".repeat(140 * 1024);
    for method in [reqwest::Method::PUT, reqwest::Method::POST] {
        let over_limit = reqwest::Client::builder()
            .pool_max_idle_per_host(0)
            .build()
            .unwrap()
            .request(method.clone(), format!("{}/api/plugins/bridge/storage/oversize_http", host.base))
            .header("authorization", format!("Bridge {bridge_token}"))
            .header(reqwest::header::CONNECTION, "close")
            .header("content-type", "application/json")
            .body(serde_json::to_vec(&json!({"value": &over_body_val})).unwrap())
            .send()
            .await;
        match over_limit {
            Ok(response) => assert_eq!(response.status(), 413, "{method} >128 KiB must fail with 413"),
            Err(error) if closed_while_sending_oversized_body(&error) => {}
            Err(error) => panic!("{method} >128 KiB must fail with 413 or a closed connection: {error:?}"),
        }
        assert!(!host.home.join("plugins/org-chart/data/kv/oversize_http.json").exists());
    }

    // 2 MiB cumulative quota -> 413 (33 * 63 KiB > 2 MiB).
    let chunk = "x".repeat(63 * 1024);
    let mut hit_total_limit = false;
    for i in 0..36 {
        let r = client
            .put(format!("{}/api/plugins/bridge/storage/chunk_{i}", host.base))
            .header("authorization", format!("Bridge {bridge_token}"))
            .json(&json!({"value": &chunk}))
            .send()
            .await
            .unwrap();
        if r.status() == 413 {
            hit_total_limit = true;
            break;
        }
        assert_eq!(r.status(), 200);
    }
    assert!(hit_total_limit, "2 MiB cumulative KV quota was not enforced");

    // Symlink escape inside data/kv/ -> 403.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(host.home.join("token"), host.home.join("plugins/org-chart/data/kv/evil.json"))
            .unwrap();
        let esc = client
            .get(format!("{}/api/plugins/bridge/storage/evil", host.base))
            .header("authorization", format!("Bridge {bridge_token}"))
            .send()
            .await
            .unwrap();
        assert_eq!(esc.status(), 403);
        std::fs::remove_file(host.home.join("plugins/org-chart/data/kv/evil.json")).unwrap();
    }

    // Delete key succeeds.
    assert_eq!(
        client
            .delete(format!("{}/api/plugins/bridge/storage/layout.v1", host.base))
            .header("authorization", format!("Bridge {bridge_token}"))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // 8. Immediate revocation on reload & disable!
    assert_eq!(
        client
            .post(format!("{}/api/plugins/org-chart/reload", host.base))
            .bearer_auth(&host.token)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        client
            .get(format!("{}/api/plugins/bridge/bots", host.base))
            .header("authorization", format!("Bridge {bridge_token}"))
            .send()
            .await
            .unwrap()
            .status(),
        401,
        "bridge token must be revoked immediately on reload"
    );

    let tok2 = client
        .post(format!("{}/api/plugins/org-chart/bridge-token", host.base))
        .bearer_auth(&host.token)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        client
            .post(format!("{}/api/plugins/org-chart/disable", host.base))
            .bearer_auth(&host.token)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        client
            .get(format!("{}/api/plugins/bridge/bots", host.base))
            .header("authorization", format!("Bridge {tok2}"))
            .send()
            .await
            .unwrap()
            .status(),
        401,
        "bridge token must be revoked immediately on disable"
    );

    // 9. Paired /channel remote device Bridge RPCs (`pluginBridgeToken` & `pluginBridgeCall`).
    assert_eq!(
        client
            .post(format!("{}/api/plugins/org-chart/enable", host.base))
            .bearer_auth(&host.token)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let qr = host.call("pairing", json!({})).await;
    let url = qr["pairingUrl"].as_str().unwrap();
    let sk: [u8; 32] = crypto::unb64_n(&query_param(url, "sk")).unwrap();
    let key = SigningKey::from_bytes(&crypto::random());

    let mut pair_phone = Phone::connect(&host, &key, &sk, true).await;
    let cert = test_certificate(&crypto::b64(key.verifying_key().as_bytes()), "user_bridge");
    pair_phone
        .send(json!({"id": 1, "m": "pair", "b": {"code": query_param(url, "code"), "name": "Bridge Phone", "platform": "macos", "certificate": cert}}))
        .await;
    let req = loop {
        let list = host.call("pairingRequests", json!({})).await;
        if let Some(r) = list["requests"].as_array().and_then(|r| r.first()) {
            break r.clone();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    host.call("decidePairing", json!({"requestId": req["requestId"], "approve": true})).await;
    assert_eq!(pair_phone.next_inner().await["ok"]["computerId"], crypto::computer_id(&sk));

    let mut phone = Phone::connect(&host, &key, &sk, false).await;
    let ch_tok = phone.rpc(1, "pluginBridgeToken", json!({"id": "org-chart"})).await;
    let remote_token = ch_tok["ok"]["token"].as_str().unwrap().to_owned();
    assert!(ch_tok["ok"]["callerKind"].as_str().unwrap_or("").starts_with("device:"));

    let ch_bots =
        phone.rpc(2, "pluginBridgeCall", json!({"token": &remote_token, "method": "bots.list", "params": {}})).await;
    assert!(ch_bots["ok"]["bots"].as_array().unwrap().iter().any(|b| b["id"] == bot));
    assert!(!ch_bots.to_string().contains("sk-super-secret-key-12345"));

    let ch_set = phone
        .rpc(
            3,
            "pluginBridgeCall",
            json!({"token": &remote_token, "method": "storage.set", "params": {"key": "remote.v1", "value": {"ok": true}}}),
        )
        .await;
    assert_eq!(ch_set["ok"]["ok"], true);
}

fn install_scoped_plugin_with_tools(
    home: &Path,
    id: &str,
    scopes: &[&str],
    tools: &Value,
    ui_html: Option<&str>,
    mode: Option<&Value>,
) {
    install_scoped_plugin(home, id, scopes, &json!([]), ui_html, &json!([]), mode);
    let manifest_path = home.join("plugins").join(id).join("plugin.json");
    let mut manifest: Value = serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
    manifest["tools"] = tools.clone();
    std::fs::write(&manifest_path, serde_json::to_string_pretty(&manifest).unwrap()).unwrap();
}

#[tokio::test]
async fn l4_plugin_mcp_tools_forwarding_stdio_fail_open_and_timeout() {
    if common::python_missing() {
        return;
    }
    let mut host = start_isolated_host(&[]).await;
    host.restart(|home| {
        install_scoped_plugin_with_tools(
            home,
            "board-tools",
            &["workspace:read", "workspace:write"],
            &json!([{
                "name": "board_echo",
                "description": "Echo arguments and context",
                "inputSchema": {
                    "type": "object",
                    "properties": { "msg": { "type": "string" } },
                    "required": ["msg"]
                }
            }]),
            Some("<h1>Board</h1>"),
            None,
        );
        install_scoped_plugin_with_tools(
            home,
            "no-ws-tools",
            &["bots:read"],
            &json!([{
                "name": "plain_ping",
                "description": "Ping without workspace scope",
                "inputSchema": { "type": "object" }
            }]),
            None,
            None,
        );
    })
    .await;

    let ws = host.home.join("project-ws");
    std::fs::create_dir_all(&ws).unwrap();
    let bot = host.fixture_bot("Lead Bot", "history_agent.py", "").await;
    let group = host
        .call("createBot", json!({"name": "Team Room", "kind": "group", "members": [&bot], "projects": [&ws]}))
        .await["bot"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 1. PluginSummary exposes tool names.
    let (_, _, snap) = get_plugins(&host).await;
    let board_summary = find_plugin(&snap, "board-tools");
    assert_eq!(board_summary["tools"], json!(["board_echo"]));

    // 2. `pluginTools` returns both active plugin tools.
    let tools_res = host.call("pluginTools", json!({"botId": &group})).await;
    let listed_tools = tools_res["tools"].as_array().unwrap();
    assert!(listed_tools.iter().any(|t| t["name"] == "board_echo"));
    assert!(listed_tools.iter().any(|t| t["name"] == "plain_ping"));

    // 3. `pluginCall` injects workspaceRoot ONLY for plugins holding workspace:read or workspace:write.
    let call_board =
        host.call("pluginCall", json!({"botId": &group, "name": "board_echo", "arguments": {"msg": "hello"}})).await;
    assert_eq!(call_board["tool"], "board_echo");
    assert_eq!(call_board["arguments"]["msg"], "hello");
    assert_eq!(call_board["context"]["botId"], group);
    assert_eq!(call_board["context"]["groupId"], group);
    assert_eq!(call_board["context"]["isGroup"], true);
    let canon_ws = std::fs::canonicalize(&ws).unwrap();
    assert_eq!(call_board["context"]["workspaceRoot"], canon_ws.to_string_lossy().as_ref());

    let call_plain = host.call("pluginCall", json!({"botId": &group, "name": "plain_ping", "arguments": {}})).await;
    assert_eq!(call_plain["tool"], "plain_ping");
    assert!(call_plain["context"]["workspaceRoot"].is_null(), "workspaceRoot must not leak without workspace scope");

    // 4. Real `codync-host mcp plugins --bot <group>` stdio JSON-RPC `tools/list` & `tools/call`.
    let port: u16 = host.base.rsplit(':').next().unwrap().parse().unwrap();
    let mut mcp_child = std::process::Command::new(env!("CARGO_BIN_EXE_codync-host"))
        .args(["mcp", "plugins", "--bot", &group, "--port", &port.to_string()])
        .env("CODYNC_HOME", &host.home)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut mcp_replies: Vec<Value> = Vec::new();
    {
        use std::io::{BufRead as _, BufReader, Write as _};
        let mut stdin = mcp_child.stdin.take().unwrap();
        let mut stdout = BufReader::new(mcp_child.stdout.take().unwrap());
        writeln!(stdin, r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{}}}}"#).unwrap();
        writeln!(stdin, r#"{{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{{}}}}"#).unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"board_echo","arguments":{{"msg":"via-mcp"}}}}}}"#
        )
        .unwrap();
        stdin.flush().unwrap();
        for _ in 0..3 {
            let mut line = String::new();
            let n = stdout.read_line(&mut line).unwrap();
            assert!(n > 0, "unexpected EOF from codync-host mcp plugins");
            mcp_replies.push(serde_json::from_str(&line).unwrap());
        }
        drop(stdin);
    }
    let status = mcp_child.wait().unwrap();
    assert!(status.success(), "mcp plugins exited non-zero: {status:?}");
    let list_reply = mcp_replies.iter().find(|r| r["id"] == 2).unwrap();
    let mcp_tools = list_reply["result"]["tools"].as_array().unwrap();
    assert!(mcp_tools.iter().any(|t| t["name"] == "board_echo"));
    let call_reply = mcp_replies.iter().find(|r| r["id"] == 3).unwrap();
    let mcp_call_text = call_reply["result"]["content"][0]["text"].as_str().unwrap();
    let mcp_call_json: Value = serde_json::from_str(mcp_call_text).unwrap();
    assert_eq!(mcp_call_json["arguments"]["msg"], "via-mcp");

    // 5. Fail-open: plugin JSON-RPC error returns refused error without crashing plugin/host.
    std::fs::write(host.home.join("plugins/board-tools/data/mode.json"), r#"{"toolMode":"error"}"#).unwrap();
    let err_msg = host.refused("pluginCall", json!({"botId": &group, "name": "board_echo", "arguments": {}})).await;
    assert!(err_msg.contains("tool-error-from-fixture"), "unexpected error: {err_msg}");

    // 6. Fail-open: timeout (10s) returns cleanly without wedging host.
    std::fs::write(host.home.join("plugins/board-tools/data/mode.json"), r#"{"toolMode":"sleep","sleepSecs":12.0}"#)
        .unwrap();
    let started = Instant::now();
    let timeout_err = host.refused("pluginCall", json!({"botId": &group, "name": "board_echo", "arguments": {}})).await;
    assert_ne!(timeout_err, "");
    assert!(started.elapsed() < Duration::from_secs(14), "timeout exceeded expected bound: {:?}", started.elapsed());

    // 7. Disabling plugin removes its tools cleanly.
    let client = reqwest::Client::new();
    assert_eq!(
        client
            .post(format!("{}/api/plugins/board-tools/disable", host.base))
            .bearer_auth(&host.token)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let tools_after_disable = host.call("pluginTools", json!({"botId": &group})).await;
    let names_after: Vec<&str> =
        tools_after_disable["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
    assert!(!names_after.contains(&"board_echo"));
    assert!(names_after.contains(&"plain_ping"));
}

#[tokio::test]
async fn l4_workspace_bridge_scopes_traversal_symlinks_and_plugin_rpc() {
    if common::python_missing() {
        return;
    }
    let mut host = start_isolated_host(&[]).await;
    host.restart(|home| {
        install_scoped_plugin(
            home,
            "l4-bridge",
            &["bots:read", "workspace:read", "workspace:write", "plugin:rpc"],
            &json!([]),
            Some("<h1>L4</h1>"),
            &json!([{"slot": "main-nav", "title": "L4", "entry": "index.html"}]),
            None,
        );
        install_scoped_plugin(
            home,
            "read-only-ws",
            &["workspace:read"],
            &json!([]),
            Some("<h1>RO</h1>"),
            &json!([]),
            None,
        );
    })
    .await;

    let ws = host.home.join("workspaces").join("alpha-proj");
    std::fs::create_dir_all(ws.join("docs")).unwrap();
    std::fs::create_dir_all(ws.join(".git")).unwrap();
    std::fs::write(ws.join("docs/readme.md"), "# Hello Blackboard").unwrap();
    std::fs::write(ws.join("bin.dat"), b"\x00\x01\x02PDF\xff\xfe").unwrap();
    std::fs::write(ws.join(".git/config"), "[core]\nsecret = 1\n").unwrap();
    std::fs::write(ws.join(".env"), "API_KEY=do-not-leak\n").unwrap();
    let outside_secret = host.home.join("outside-secret.txt");
    std::fs::write(&outside_secret, "TOP-SECRET").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside_secret, ws.join("escape.txt")).unwrap();

    let bot = host.fixture_bot("Worker", "history_agent.py", "").await;
    let group = host
        .call("createBot", json!({"name": "Alpha Group", "kind": "group", "members": [&bot], "projects": [&ws]}))
        .await["bot"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let client = reqwest::Client::new();
    let tok_full = client
        .post(format!("{}/api/plugins/l4-bridge/bridge-token", host.base))
        .bearer_auth(&host.token)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let tok_ro = client
        .post(format!("{}/api/plugins/read-only-ws/bridge-token", host.base))
        .bearer_auth(&host.token)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();

    let call_bridge = |tok: String, method: &'static str, params: Value| {
        let client = client.clone();
        let base = host.base.clone();
        async move {
            client
                .post(format!("{base}/api/plugins/bridge/call"))
                .header("authorization", format!("Bridge {tok}"))
                .json(&json!({"method": method, "params": params}))
                .send()
                .await
                .unwrap()
        }
    };

    // 1. `workspaces.list` returns sanitized projection without leaking full local path.
    let ws_list_res = call_bridge(tok_full.clone(), "workspaces.list", json!({})).await;
    assert_eq!(ws_list_res.status(), 200);
    let ws_list_json: Value = ws_list_res.json().await.unwrap();
    assert!(!ws_list_json.to_string().contains(&ws.to_string_lossy().to_string()), "local path leaked: {ws_list_json}");
    let group_ws = ws_list_json["workspaces"].as_array().unwrap().iter().find(|w| w["botId"] == group).unwrap();
    assert_eq!(group_ws["hasProject"], true);
    assert_eq!(group_ws["projectLabel"], "alpha-proj");

    // 2. `workspace.listFiles` skips `.git`, `.env`, and symlinks.
    let list_res = call_bridge(tok_full.clone(), "workspace.listFiles", json!({"botId": &group})).await;
    assert_eq!(list_res.status(), 200);
    let list_json: Value = list_res.json().await.unwrap();
    let rels: Vec<&str> =
        list_json["files"].as_array().unwrap().iter().filter_map(|f| f["relativePath"].as_str()).collect();
    assert!(rels.contains(&"docs/readme.md"), "missing docs/readme.md: {rels:?}");
    assert!(rels.contains(&"bin.dat"), "missing bin.dat: {rels:?}");
    assert!(
        !rels.iter().any(|p| p.contains(".git") || p.contains(".env") || p.contains("escape.txt")),
        "sensitive/symlink leaked: {rels:?}"
    );

    // 3. `workspace.readText` & `workspace.readBinary` (base64).
    let read_txt =
        call_bridge(tok_full.clone(), "workspace.readText", json!({"botId": &group, "relativePath": "docs/readme.md"}))
            .await;
    assert_eq!(read_txt.status(), 200);
    assert_eq!(read_txt.json::<Value>().await.unwrap()["content"], "# Hello Blackboard");

    let read_bin =
        call_bridge(tok_full.clone(), "workspace.readBinary", json!({"botId": &group, "relativePath": "bin.dat"}))
            .await;
    assert_eq!(read_bin.status(), 200);
    let bin_json: Value = read_bin.json().await.unwrap();
    assert_eq!(bin_json["encoding"], "base64");
    assert_eq!(STANDARD.decode(bin_json["data"].as_str().unwrap()).unwrap(), b"\x00\x01\x02PDF\xff\xfe");

    // 4. `workspace.writeText` creates `.codync/blackboard.json` atomically & allows reading it back.
    let board_payload = json!({"schemaVersion": 1, "goal": "Ship L4"}).to_string();
    let write_res = call_bridge(
        tok_full.clone(),
        "workspace.writeText",
        json!({"botId": &group, "relativePath": ".codync/blackboard.json", "content": &board_payload}),
    )
    .await;
    assert_eq!(write_res.status(), 200);
    let read_board = call_bridge(
        tok_full.clone(),
        "workspace.readText",
        json!({"botId": &group, "relativePath": ".codync/blackboard.json"}),
    )
    .await;
    assert_eq!(read_board.status(), 200);
    assert_eq!(read_board.json::<Value>().await.unwrap()["content"], board_payload);

    // 5. Scope enforcement: read-only plugin cannot write.
    let ro_write = call_bridge(
        tok_ro.clone(),
        "workspace.writeText",
        json!({"botId": &group, "relativePath": "docs/ro.txt", "content": "nope"}),
    )
    .await;
    assert_eq!(ro_write.status(), 403);

    // 6. Traversal, `.git`, `.env`, symlink escape, and unbound bot rejections.
    for bad_path in ["../outside-secret.txt", ".git/config", ".env", "escape.txt"] {
        let bad_read =
            call_bridge(tok_full.clone(), "workspace.readText", json!({"botId": &group, "relativePath": bad_path}))
                .await;
        assert!(
            matches!(bad_read.status().as_u16(), 400 | 403),
            "{bad_path} should be blocked, got {}",
            bad_read.status()
        );
    }
    let no_proj = call_bridge(tok_full.clone(), "workspace.listFiles", json!({"botId": &bot})).await;
    assert_eq!(no_proj.status(), 400);

    // 7. `plugin.call` -> `ui/call` RPC roundtrip + scope check.
    let rpc_res =
        call_bridge(tok_full.clone(), "plugin.call", json!({"method": "board.ping", "params": {"cardId": "c1"}})).await;
    assert_eq!(rpc_res.status(), 200);
    let rpc_json: Value = rpc_res.json().await.unwrap();
    assert_eq!(rpc_json["result"]["echoMethod"], "board.ping");
    assert_eq!(rpc_json["result"]["echoParams"]["cardId"], "c1");

    let ro_rpc = call_bridge(tok_ro, "plugin.call", json!({"method": "board.ping", "params": {}})).await;
    assert_eq!(ro_rpc.status(), 403);
}

#[tokio::test]
async fn v2_bundle_preview_install_expands_plugin_dir_and_uninstalls() {
    let host = start_isolated_host(&[]).await;
    let client = reqwest::Client::new();
    let src_dir = host.home.join("bundle-src");
    std::fs::create_dir_all(src_dir.join("skills/e2e-bundle-skill")).unwrap();
    std::fs::create_dir_all(src_dir.join("mcp")).unwrap();
    std::fs::write(src_dir.join("mcp/server.mjs"), "console.log('ready');\n").unwrap();
    std::fs::write(
        src_dir.join("skills/e2e-bundle-skill/SKILL.md"),
        "---\nname: e2e-bundle-skill\ndescription: E2E bundled skill\n---\nUse it.\n",
    )
    .unwrap();
    let runner = src_dir.join("run.sh");
    std::fs::write(&runner, "#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&runner, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let manifest = json!({
        "id": "e2e.bundle",
        "name": "E2E Bundle",
        "version": "1.0.0",
        "apiVersion": "codync/plugin/v2",
        "entry": "run.sh",
        "skills": ["skills"],
        "mcpServers": {
            "e2e-helper": {
                "command": "node",
                "args": ["${PLUGIN_DIR}/mcp/server.mjs"],
                "env": {"API_SECRET": "must-not-leak"}
            }
        }
    });
    std::fs::write(src_dir.join("plugin.json"), serde_json::to_string_pretty(&manifest).unwrap()).unwrap();

    // 1. Preview returns summary with zero writes.
    let prev_res = client
        .post(format!("{}/api/plugins/install", host.base))
        .bearer_auth(&host.token)
        .json(&json!({"source": src_dir.to_string_lossy(), "action": "preview"}))
        .send()
        .await
        .unwrap();
    assert_eq!(prev_res.status(), 200);
    let prev_body: Value = prev_res.json().await.unwrap();
    assert_eq!(prev_body["preview"]["preview"], true);
    assert_eq!(prev_body["preview"]["skills"], 1);
    assert_eq!(prev_body["preview"]["mcpServers"][0]["needsSignIn"], true);
    assert!(!prev_body.to_string().contains("must-not-leak"));
    assert!(!host.home.join("plugins/e2e.bundle").exists());

    // 2. Install registers skill & expands `${PLUGIN_DIR}` in connector vault on disk-backed Store.
    let inst_res = client
        .post(format!("{}/api/plugins/install", host.base))
        .bearer_auth(&host.token)
        .json(&json!({"source": src_dir.to_string_lossy()}))
        .send()
        .await
        .unwrap();
    assert_eq!(inst_res.status(), 200);

    let conns_res = client
        .post(format!("{}/api/connectors", host.base))
        .bearer_auth(&host.token)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(conns_res.status(), 200);
    let conns: Value = conns_res.json().await.unwrap();
    let items = conns["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["name"], "e2e-helper");
    assert_eq!(items[0]["keys"], json!([]));

    let skills_res = client
        .post(format!("{}/api/skills", host.base))
        .bearer_auth(&host.token)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(skills_res.status(), 200);
    let skills: Value = skills_res.json().await.unwrap();
    assert!(skills["items"].as_array().unwrap().iter().any(|s| s["source"] == "plugin:e2e.bundle"));

    // 3. Uninstall removes ledger connector and retains skill.
    let uninst_res = client
        .post(format!("{}/api/plugins/e2e.bundle/uninstall", host.base))
        .bearer_auth(&host.token)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(uninst_res.status(), 200);
    let uninst: Value = uninst_res.json().await.unwrap();
    assert_eq!(uninst["bundle"]["retainedSkills"], 1);
    assert_eq!(uninst["bundle"]["removedConnectors"], 1);
    assert_eq!(uninst["bundle"]["promptMcpCredentialCleanup"], true);
}

fn portable_bundle_snapshot(root: &Path) -> Vec<(String, String)> {
    fn walk(dir: &Path, rel: &Path, out: &mut Vec<(String, String)>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name();
            let path = entry.path();
            let rel = rel.join(&name);
            let meta = std::fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                walk(&path, &rel, out);
            } else {
                assert!(meta.is_file(), "unexpected entry {}", path.display());
                let mut hasher = sha2::Sha256::new();
                hasher.update(std::fs::read(&path).unwrap());
                let digest = hasher.finalize();
                let mut hex = String::with_capacity(digest.len() * 2);
                for byte in digest {
                    use std::fmt::Write as _;
                    write!(hex, "{byte:02x}").unwrap();
                }
                out.push((rel.to_string_lossy().into_owned(), hex));
            }
        }
        out.sort();
    }

    let mut snapshot = Vec::new();
    walk(root, Path::new(""), &mut snapshot);
    snapshot
}

fn copy_portable_bundle(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).unwrap();
    for entry in std::fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        let target = dst.join(entry.file_name());
        let meta = std::fs::symlink_metadata(&path).unwrap();
        if meta.is_dir() {
            copy_portable_bundle(&path, &target);
        } else {
            assert!(meta.is_file(), "unexpected entry {}", path.display());
            std::fs::copy(&path, &target).unwrap();
        }
    }
}

#[tokio::test]
async fn portable_bundles_expose_compatible_metadata_and_implicit_skills() {
    let Some(bundles_dir) = std::env::var_os("CODYNC_PLUGIN_BUNDLES_DIR") else {
        return;
    };
    let bundles_dir = PathBuf::from(bundles_dir);
    let cases = [("pstack-skills", 29usize), ("superpowers-skills", 14usize)];
    let before: Vec<_> =
        cases.iter().map(|(id, _)| (id.to_string(), portable_bundle_snapshot(&bundles_dir.join(id)))).collect();

    let mut host = start_isolated_host(&[]).await;
    let client = reqwest::Client::new();
    for (id, expected_skills) in cases {
        let source = bundles_dir.join(id);
        let res = client
            .post(format!("{}/api/plugins/install", host.base))
            .bearer_auth(&host.token)
            .json(&json!({"source": source.to_string_lossy(), "action": "preview"}))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200, "preview {id}: {}", res.text().await.unwrap());
        let body: Value = res.json().await.unwrap();
        assert_eq!(body["preview"]["preview"], true);
        assert_eq!(body["preview"]["skills"], expected_skills);
        assert_eq!(body["preview"]["skillItems"].as_array().unwrap().len(), expected_skills);
    }

    host.restart(|home| {
        for (id, _) in cases {
            copy_portable_bundle(&bundles_dir.join(id), &home.join("plugins").join(id));
        }
    })
    .await;

    let res = client.get(format!("{}/api/plugins", host.base)).bearer_auth(&host.token).send().await.unwrap();
    assert_eq!(res.status(), 200);
    let snapshot: Value = res.json().await.unwrap();
    for (id, expected_skills) in cases {
        let plugin = snapshot["plugins"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == id)
            .unwrap_or_else(|| panic!("missing {id} in {snapshot}"));
        assert_eq!(plugin["pluginFormat"], "codync");
        assert_eq!(plugin["includedSkills"].as_array().unwrap().len(), expected_skills);
        assert_eq!(plugin["includedConnectors"], json!([]));
        assert_eq!(plugin["mcpServers"], json!([]));
    }

    for (id, snapshot) in before {
        assert_eq!(portable_bundle_snapshot(&bundles_dir.join(&id)), snapshot, "{id} source bundle changed");
    }
}
