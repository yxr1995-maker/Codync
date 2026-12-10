//! End-to-end coverage for the first L2 Hook external plugin (`group-watchdog`).
//!
//! Scenarios:
//! 1. Tier-1 periodic / Tier-2 progress → collaboration continues (no false trip)
//! 2. Tier-1 hit + Tier-2 loop → Fuse pause + Notice + trip
//! 3. User new message → immediate reset / resume
//! 4. Plugin disabled / timeout / Degraded crash → Fail-open under `MAX_SAFETY_CEILING`
//! 5. Host shutdown → zero orphan plugin processes
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "test code: a panic is the failure report")]

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

const WATCHDOG_NOTICE: &str = "⚠️ [Watchdog] 群聊检测到无意义循环或协作停滞，已自动暂停。发送新消息即可恢复。";

fn bundled_plugin_src() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../plugins/group-watchdog")
}

fn install_group_watchdog(home: &Path, mode: &Value) {
    let src = bundled_plugin_src();
    let dest = home.join("plugins/group-watchdog");
    std::fs::create_dir_all(dest.join("data")).unwrap();
    // Copy plugin.json + bin/
    std::fs::copy(src.join("plugin.json"), dest.join("plugin.json")).unwrap();
    let bin = dest.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    for name in ["run.sh", "plugin.py"] {
        std::fs::copy(src.join("bin").join(name), bin.join(name)).unwrap();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut perms = std::fs::metadata(bin.join("run.sh")).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(bin.join("run.sh"), perms).unwrap();
        let mut py = std::fs::metadata(bin.join("plugin.py")).unwrap().permissions();
        py.set_mode(0o755);
        std::fs::set_permissions(bin.join("plugin.py"), py).unwrap();
    }
    std::fs::write(dest.join("data/mode.json"), serde_json::to_string_pretty(mode).unwrap()).unwrap();
}

fn write_mode(home: &Path, mode: &Value) {
    std::fs::write(home.join("plugins/group-watchdog/data/mode.json"), serde_json::to_string_pretty(mode).unwrap())
        .unwrap();
}

fn find_plugin(snap: &Value, id: &str) -> Value {
    snap["plugins"]
        .as_array()
        .and_then(|arr| arr.iter().find(|p| p["id"] == id))
        .cloned()
        .unwrap_or_else(|| panic!("plugin {id} missing from snapshot: {snap}"))
}

async fn plugins_snap(host: &common::host::Host) -> Value {
    let res =
        reqwest::Client::new().get(format!("{}/api/plugins", host.base)).bearer_auth(&host.token).send().await.unwrap();
    assert_eq!(res.status(), 200);
    res.json().await.unwrap()
}

fn agent_count(entries: &[Value]) -> usize {
    entries.iter().filter(|e| e["kind"] == "agent").count()
}

fn notice_texts(entries: &[Value]) -> Vec<String> {
    entries
        .iter()
        .filter(|e| e["kind"] == "notice")
        .filter_map(|e| e["data"]["text"].as_str().map(str::to_owned))
        .collect()
}

fn watchdog_notice_present(entries: &[Value]) -> bool {
    notice_texts(entries).iter().any(|t| t.contains("[Watchdog]") || t == WATCHDOG_NOTICE)
}

#[tokio::test]
async fn group_watchdog_five_scenarios_progress_fuse_reset_failopen_orphans() {
    if common::python_missing() {
        return;
    }

    let mut host = common::host::Host::start().await;
    host.restart(|home| {
        install_group_watchdog(
            home,
            &json!({
                "periodicEvery": 1,
                "tier2": "progress",
                "oneshotTimeoutMs": 200
            }),
        );
    })
    .await;

    let snap = plugins_snap(&host).await;
    let wd = find_plugin(&snap, "group-watchdog");
    assert_eq!(wd["state"], "running", "group-watchdog should start running: {wd}");

    let alice = host.fixture_bot("Alice", "history_agent.py", "").await;
    let bob = host.fixture_bot("Bob", "history_agent.py", "").await;
    let group = host.call("createBot", json!({"name": "Watch Room", "kind": "group", "members": [&alice, &bob]})).await
        ["bot"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // --- Scenario 1: Tier-2 progress → collaboration continues past the old 12-turn hard fuse ---
    host.reply(&group, "@Alice @Bob keep collaborating Message 1").await;
    common::eventually("group idle after progress turn", Duration::from_secs(8), async || {
        common::bot(&host.snapshot().await, &group)["status"] == "idle"
    })
    .await;
    let entries = host.call("history", json!({"botId": &group})).await["entries"].as_array().unwrap().clone();
    let progress_agents = agent_count(&entries);
    assert!(progress_agents >= 1, "expected at least one agent reply on progress path: {entries:?}");
    assert!(!watchdog_notice_present(&entries), "progress path must not trip: {entries:?}");

    // Trigger another turn past periodicEvery=1 with Tier-2 still saying progress.
    host.reply(&group, "@Alice continue Message 2").await;
    common::eventually("second progress turn idle", Duration::from_secs(8), async || {
        common::bot(&host.snapshot().await, &group)["status"] == "idle"
    })
    .await;
    let entries2 = host.call("history", json!({"botId": &group})).await["entries"].as_array().unwrap().clone();
    assert!(agent_count(&entries2) > progress_agents, "second turn should add replies: {entries2:?}");
    assert!(!watchdog_notice_present(&entries2), "still no false trip: {entries2:?}");

    // --- Scenario 2: Tier-1 forceSignal + Tier-2 loop → Fuse + Notice ---
    write_mode(
        &host.home,
        &json!({
            "forceSignal": "ping_pong",
            "tier2": "loop"
        }),
    );
    let before_fuse = agent_count(&entries2);
    host.call("send", json!({"botId": &group, "text": "@Alice please loop Message 3"})).await;
    common::eventually("watchdog notice after fuse", Duration::from_secs(8), async || {
        let history = host.call("history", json!({"botId": &group})).await;
        let ents = history["entries"].as_array().cloned().unwrap_or_default();
        watchdog_notice_present(&ents)
    })
    .await;
    let fused = host.call("history", json!({"botId": &group})).await["entries"].as_array().unwrap().clone();
    assert!(watchdog_notice_present(&fused), "missing watchdog notice: {fused:?}");
    // Fuse pauses before (or without) adding further agent replies beyond the trip point.
    assert!(
        agent_count(&fused) <= before_fuse + 1,
        "fuse should not keep auto-dispatching: before={before_fuse} after={}",
        agent_count(&fused)
    );

    // --- Scenario 3: user new message clears trip and resumes ---
    write_mode(
        &host.home,
        &json!({
            "hookMode": "allow"
        }),
    );
    let before_reset = agent_count(&fused);
    host.reply(&group, "@Bob resume after pause Message 4").await;
    common::eventually("resumed after user message", Duration::from_secs(8), async || {
        let history = host.call("history", json!({"botId": &group})).await;
        let ents = history["entries"].as_array().cloned().unwrap_or_default();
        agent_count(&ents) > before_reset && common::bot(&host.snapshot().await, &group)["status"] == "idle"
    })
    .await;

    // --- Scenario 4a: plugin disabled → Fail-open ---
    let client = reqwest::Client::new();
    let disable = client
        .post(format!("{}/api/plugins/group-watchdog/disable", host.base))
        .bearer_auth(&host.token)
        .send()
        .await
        .unwrap();
    assert_eq!(disable.status(), 200);
    let disabled: Value = disable.json().await.unwrap();
    assert_eq!(disabled["state"], "disabled");

    let before_disabled =
        agent_count(host.call("history", json!({"botId": &group})).await["entries"].as_array().unwrap());
    host.reply(&group, "@Alice while disabled Message 5").await;
    common::eventually("fail-open while disabled", Duration::from_secs(8), async || {
        let history = host.call("history", json!({"botId": &group})).await;
        agent_count(history["entries"].as_array().unwrap()) > before_disabled
            && common::bot(&host.snapshot().await, &group)["status"] == "idle"
    })
    .await;

    // Re-enable, then timeout Fail-open (hook sleeps past timeoutMs=1500 clamped; manifest says 1500).
    let enable = client
        .post(format!("{}/api/plugins/group-watchdog/enable", host.base))
        .bearer_auth(&host.token)
        .send()
        .await
        .unwrap();
    assert_eq!(enable.status(), 200);

    // Rewrite manifest timeout lower for a snappy timeout Fail-open, then reload.
    let manifest_path = host.home.join("plugins/group-watchdog/plugin.json");
    let mut manifest: Value = serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
    for hook in manifest["hooks"].as_array_mut().unwrap() {
        hook["timeoutMs"] = json!(200);
    }
    std::fs::write(&manifest_path, serde_json::to_string_pretty(&manifest).unwrap()).unwrap();
    write_mode(&host.home, &json!({"hookMode": "sleep", "sleepSecs": 1.5}));
    let reload = client
        .post(format!("{}/api/plugins/group-watchdog/reload", host.base))
        .bearer_auth(&host.token)
        .send()
        .await
        .unwrap();
    assert_eq!(reload.status(), 200);

    let before_timeout =
        agent_count(host.call("history", json!({"botId": &group})).await["entries"].as_array().unwrap());
    let started = std::time::Instant::now();
    host.reply(&group, "@Bob timeout fail-open Message 6").await;
    assert!(started.elapsed() < Duration::from_secs(5), "timeout path stalled the room turn");
    common::eventually("fail-open after hook timeout", Duration::from_secs(8), async || {
        let history = host.call("history", json!({"botId": &group})).await;
        agent_count(history["entries"].as_array().unwrap()) > before_timeout
            && common::bot(&host.snapshot().await, &group)["status"] == "idle"
    })
    .await;

    // Crash into Degraded → Fail-open (mirror plugins_e2e crasher pattern).
    write_mode(&host.home, &json!({"hookMode": "crash"}));
    for i in 1..=3 {
        host.reply(&group, &format!("@Alice crash {i}")).await;
        if i < 3 {
            common::eventually("watchdog restarted after crash", Duration::from_secs(8), async || {
                let p = find_plugin(&plugins_snap(&host).await, "group-watchdog");
                p["state"] == "running" && p["crashCount"].as_u64() == Some(i)
            })
            .await;
        }
    }
    common::eventually("watchdog degraded after crashes", Duration::from_secs(10), async || {
        let p = find_plugin(&plugins_snap(&host).await, "group-watchdog");
        p["state"] == "degraded" && p["crashCount"] == 3
    })
    .await;

    let before_degraded =
        agent_count(host.call("history", json!({"botId": &group})).await["entries"].as_array().unwrap());
    host.reply(&group, "@Bob after degraded Message 7").await;
    common::eventually("fail-open while degraded", Duration::from_secs(8), async || {
        let history = host.call("history", json!({"botId": &group})).await;
        agent_count(history["entries"].as_array().unwrap()) > before_degraded
            && common::bot(&host.snapshot().await, &group)["status"] == "idle"
    })
    .await;

    // --- Scenario 5: host shutdown leaves no orphan plugin process ---
    // Reinstall a fresh instance; enable resets durable crash_count left by scenario 4.
    host.restart(|home| {
        install_group_watchdog(home, &json!({"hookMode": "allow"}));
    })
    .await;
    let reenable = client
        .post(format!("{}/api/plugins/group-watchdog/enable", host.base))
        .bearer_auth(&host.token)
        .send()
        .await
        .unwrap();
    assert_eq!(reenable.status(), 200);
    common::eventually("watchdog running again", Duration::from_secs(8), async || {
        let p = find_plugin(&plugins_snap(&host).await, "group-watchdog");
        p["state"] == "running" && p["crashCount"] == 0
    })
    .await;
    let pid_file = host.home.join("plugins/group-watchdog/data/pid");
    common::eventually("pid file written", Duration::from_secs(5), async || pid_file.exists()).await;
    let pid = std::fs::read_to_string(&pid_file).unwrap().trim().to_owned();
    assert!(common::alive(&pid), "plugin should be alive before host stop");

    // Drop stops the host (and should tear down plugins). Keep home path for pid check.
    let home = host.home.clone();
    drop(host);
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(!common::alive(&pid), "group-watchdog pid {pid} orphaned after host shutdown");
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn tier1_heuristics_detect_ping_pong_repetition_and_periodic() {
    // Lightweight in-process check of the Python helpers via a one-shot python -c.
    if common::python_missing() {
        return;
    }
    let plugin = bundled_plugin_src().join("bin/plugin.py");
    let script = format!(
        r#"
import importlib.util, json, sys
spec = importlib.util.spec_from_file_location("gw", r"{plugin}")
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)
recent = [
  {{"speaker":"a","text":"@b hello","mentions":["b"]}},
  {{"speaker":"b","text":"@a hi","mentions":["a"]}},
  {{"speaker":"a","text":"@b again","mentions":["b"]}},
  {{"speaker":"b","text":"@a again","mentions":["a"]}},
]
assert mod.tier1_signal(recent, 4, {{"clearedUntilReplies": -1}}, {{}}) == "ping_pong"
rep = [
  {{"speaker":"a","text":"the same reply text almost identical here"}},
  {{"speaker":"a","text":"the same reply text almost identical here!!"}},
]
assert mod.tier1_signal(rep, 2, {{"clearedUntilReplies": -1}}, {{}}) == "repetition"
assert mod.tier1_signal([], 12, {{"lastOneshotAtReplies": -999}}, {{}}) == "periodic"
assert mod.tier1_signal([], 11, {{"lastOneshotAtReplies": -999}}, {{}}) is None
print("ok")
"#,
        plugin = plugin.display().to_string().replace('\\', "\\\\")
    );
    let out = std::process::Command::new(common::python())
        .args(["-X", "utf8", "-c", &script])
        .output()
        .expect("run tier1 heuristic check");
    assert!(
        out.status.success(),
        "tier1 heuristics failed: {}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn builtin_fallback_fuses_pingpong_stagnation_without_plugin() {
    if common::python_missing() {
        return;
    }

    let host = common::host::Host::start().await;
    let script_path = host.home.join("pingpong_agent.py");
    std::fs::write(
        &script_path,
        r#"import json, sys
name = sys.argv[1]
other = "Bob" if name == "Alice" else "Alice"
turn = 0
for line in sys.stdin:
    req = json.loads(line)
    m = req.get("method")
    if m == "initialize":
        res = {"protocolVersion": 1, "agentCapabilities": {"loadSession": False}}
    elif m == "session/new":
        res = {"sessionId": f"s-{name}"}
    elif m == "session/prompt":
        turn += 1
        print(json.dumps({"jsonrpc": "2.0", "method": "session/update", "params": {
            "sessionId": f"s-{name}",
            "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": f"@{other} handoff check {turn}"}}
        }}), flush=True)
        res = {"stopReason": "end_turn"}
    else:
        continue
    print(json.dumps({"jsonrpc": "2.0", "id": req["id"], "result": res}), flush=True)
"#,
    )
    .unwrap();

    let py = common::python();
    let alice = host
        .call(
            "createBot",
            json!({
                "name": "Alice",
                "backend": "custom",
                "command": format!("{py} -u {} Alice", script_path.display()),
                "connectors": [],
                "notify": false,
            }),
        )
        .await["bot"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let bob = host
        .call(
            "createBot",
            json!({
                "name": "Bob",
                "backend": "custom",
                "command": format!("{py} -u {} Bob", script_path.display()),
                "connectors": [],
                "notify": false,
            }),
        )
        .await["bot"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let group = host
        .call("createBot", json!({"name": "Fallback Room", "kind": "group", "members": [&alice, &bob]}))
        .await["bot"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // No plugin installed: builtin fallback must fuse after 6 consecutive @mention pingpong turns with zero progress.
    host.call("send", json!({"botId": &group, "text": "@Alice start pingpong"})).await;
    common::eventually("builtin fallback watchdog fuse notice", Duration::from_secs(12), async || {
        let history = host.call("history", json!({"botId": &group})).await;
        let ents = history["entries"].as_array().cloned().unwrap_or_default();
        watchdog_notice_present(&ents) && common::bot(&host.snapshot().await, &group)["status"] == "idle"
    })
    .await;

    let ents = host.call("history", json!({"botId": &group})).await["entries"].as_array().unwrap().clone();
    assert_eq!(agent_count(&ents), 6, "builtin guard should fuse at 6 turns, not run to 50: {ents:?}");
    let watchdog_notice = ents
        .iter()
        .find(|e| e["kind"] == "notice" && e["data"]["text"].as_str().is_some_and(|t| t.contains("[Watchdog]")))
        .expect("watchdog notice");
    assert_eq!(watchdog_notice["data"]["reason"], "builtin_fallback_pingpong_stagnation");
    assert!(watchdog_notice["data"]["text"].as_str().unwrap().contains("builtin_fallback_pingpong_stagnation"));
}

#[tokio::test]
async fn chat_paused_stops_chatter_preserves_work_and_survives_partial_save() {
    if common::python_missing() {
        return;
    }

    let host = common::host::Host::start().await;
    let alice = host.fixture_bot("Alice", "work_agent.py", "").await;
    let bob = host.fixture_bot("Bob", "history_agent.py", "").await;
    let group = host
        .call("createBot", json!({"name": "Paused Room", "kind": "group", "members": [&alice, &bob]}))
        .await["bot"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Start standalone background work on Alice (`work` thread).
    host.reply(&alice, "ADD job1|HOLD:job1").await;
    common::eventually("alice standalone work is running", Duration::from_secs(8), async || {
        let snap = host.snapshot().await;
        let a = common::bot(&snap, &alice);
        a["work"].as_array().is_some_and(|w| w.iter().any(|t| t["title"] == "job1" && t["status"] == "working"))
    })
    .await;

    // Toggle chatPaused=true via groupMetaSave: notice posted, Alice's standalone work keeps running.
    let paused = host.call("groupMetaSave", json!({"groupId": &group, "revision": 1, "chatPaused": true})).await;
    assert_eq!(paused["meta"]["chatPaused"], true);
    let entries = host.call("history", json!({"botId": &group})).await["entries"].as_array().unwrap().clone();
    assert!(
        notice_texts(&entries).iter().any(|t| t.contains("停聊推进")),
        "expected pause notice in group chat: {entries:?}"
    );

    let snap_during_pause = host.snapshot().await;
    let alice_work = common::bot(&snap_during_pause, &alice)["work"].as_array().unwrap().clone();
    assert!(
        alice_work.iter().any(|t| t["title"] == "job1" && t["status"] == "working"),
        "pause_chatter must not stop member standalone work threads: {alice_work:?}"
    );

    // Partial save (DetailsPanel-style omitting chatPaused) preserves chatPaused=true.
    let partial = host
        .call(
            "groupMetaSave",
            json!({"groupId": &group, "revision": 2, "replyPolicy": "mention", "adminId": "", "maxConcurrency": 2}),
        )
        .await;
    assert_eq!(partial["meta"]["chatPaused"], true);
    assert_eq!(partial["meta"]["replyPolicy"], "mention");

    // Release Alice's standalone work and verify it completes cleanly while group stays chatPaused.
    std::fs::write(host.workspace(&alice).join("release-job1"), "ok").unwrap();
    common::eventually("alice standalone work finished while chatPaused", Duration::from_secs(8), async || {
        let snap = host.snapshot().await;
        let a = common::bot(&snap, &alice);
        a["work"].as_array().is_some_and(|w| w.iter().any(|t| t["title"] == "job1" && t["status"] == "done"))
    })
    .await;

    let resumed = host
        .call(
            "groupMetaSave",
            json!({"groupId": &group, "revision": 3, "replyPolicy": "mention", "adminId": "", "maxConcurrency": 2, "chatPaused": false}),
        )
        .await;
    assert_eq!(resumed["meta"]["chatPaused"], false);
}
