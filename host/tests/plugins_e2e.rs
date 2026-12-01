//! End-to-end integration tests for Codync Plugin Host Runtime, sync protocol, security gates, and L2 hooks.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "test code: a panic is the failure report")]

mod common;

#[path = "../src/remote/crypto.rs"]
#[allow(dead_code, reason = "the test uses only the device side of the host's crypto")]
mod crypto;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use ed25519_dalek::SigningKey;
use futures::{SinkExt as _, StreamExt as _};
use serde_json::{Value, json};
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

async fn get_plugins(host: &common::host::Host) -> (reqwest::StatusCode, Option<String>, Value) {
    let res =
        reqwest::Client::new().get(format!("{}/api/plugins", host.base)).bearer_auth(&host.token).send().await.unwrap();
    let status = res.status();
    let etag = res.headers().get("etag").and_then(|v| v.to_str().ok()).map(str::to_owned);
    let body = res.json().await.unwrap();
    (status, etag, body)
}

#[tokio::test]
async fn unauthenticated_plugin_routes_return_401() {
    let host = common::host::Host::start().await;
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
    let mut host = common::host::Host::start_with(&[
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
    let mut host = common::host::Host::start().await;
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
    assert!(snap_after["plugins"].as_array().unwrap().is_empty());
    assert!(!host.home.join("plugins/stubborn").exists());
    assert!(!common::alive(&new_pid));
    assert!(!common::alive(&new_child_pid));
}

#[tokio::test]
async fn three_consecutive_crashes_degrade_and_reload_recovers() {
    if common::python_missing() {
        return;
    }
    let mut host = common::host::Host::start().await;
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
    let mut host = common::host::Host::start().await;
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
        let ek = x25519_dalek::StaticSecret::from(crypto::random::<32>());
        let ek_pub = crypto::x25519_pub(&ek);
        let n = crypto::random::<32>();
        let sig = crypto::sign(key, &crypto::hs1_input(&cid, &dk, &ek_pub, &n));
        let hello = json!({
            "t": "hello", "v": 1, "dk": crypto::b64(&dk), "ek": crypto::b64(&ek_pub),
            "n": crypto::b64(&n), "sig": crypto::b64(&sig), "pair": pair
        });
        ws.send(hello.to_string().into()).await.unwrap();
        let welcome: Value = serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(welcome["t"], "welcome", "{welcome}");
        let ek_h: [u8; 32] = crypto::unb64_n(welcome["ek"].as_str().unwrap()).unwrap();
        let th = crypto::transcript_hash(&cid, &dk, &ek_pub, &n, &ek_h);
        crypto::verify(sk, &th, &crypto::unb64_n(welcome["sig"].as_str().unwrap()).unwrap()).unwrap();
        let keys = crypto::channel_keys(&crypto::x25519(&ek, &ek_h).unwrap(), &th);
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
    let mut host = common::host::Host::start().await;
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
