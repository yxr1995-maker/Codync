//! Switching a bot to Pi (or starting a legacy Pi bot) when its stored mode is one Pi doesn't have: a thinking level
//! an older host listed under Permissions, or another agent's permission mode.

use common::host::Host;
use common::{bot, fixture_command};
use serde_json::{Value, json};
use std::path::Path;
use std::time::{Duration, Instant};

fn pi_command() -> String {
    fixture_command("pi_thinking_agent.py", "")
}

async fn pi_bot(host: &Host, name: &str, extra: Value) -> String {
    let mut body = json!({"name": name, "backend": "pi", "command": pi_command(), "connectors": [], "notify": false});
    for (k, v) in extra.as_object().into_iter().flatten() {
        body[k] = v.clone();
    }
    host.call("createBot", body).await["bot"]["id"].as_str().expect("id").to_owned()
}

fn stored_mode(host_home: &Path, bot_id: &str) -> Option<String> {
    let script = r"
import json, sqlite3, sys
db = sqlite3.connect(sys.argv[1])
row = db.execute('SELECT config FROM bots WHERE id = ?', (sys.argv[2],)).fetchone()
print(json.loads(row[0]).get('mode') or '')
";
    let out = std::process::Command::new(common::python())
        .arg("-c")
        .arg(script)
        .arg(host_home.join("codync.db"))
        .arg(bot_id)
        .output()
        .expect("python runs");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let value = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (!value.is_empty()).then_some(value)
}

fn write_stored_mode(home: &Path, bot_id: &str, mode: &str) {
    let script = r"
import json, sqlite3, sys
db = sqlite3.connect(sys.argv[1])
row = db.execute('SELECT config FROM bots WHERE id = ?', (sys.argv[2],)).fetchone()
cfg = json.loads(row[0])
cfg['mode'] = sys.argv[3]
db.execute('UPDATE bots SET config = ? WHERE id = ?', (json.dumps(cfg), sys.argv[2]))
db.commit()
";
    let out = std::process::Command::new(common::python())
        .arg("-c")
        .arg(script)
        .arg(home.join("codync.db"))
        .arg(bot_id)
        .arg(mode)
        .output()
        .expect("python runs");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

async fn wait_for(host: &Host, bot_id: &str, what: &str, found: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let history = host.call("history", json!({"botId": bot_id})).await;
        if let Some(e) = history["entries"].as_array().expect("entries is a list").iter().rev().find(|e| found(e)) {
            return e.clone();
        }
        assert!(Instant::now() < deadline, "no {what}: {history}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn switching_to_pi_with_another_agents_mode_settles_and_runs_without_session_set_mode() {
    let host = Host::start().await;
    for old in ["medium", "session", "agent-full-access"] {
        let bot_id = pi_bot(&host, &format!("Switch {old}"), json!({"mode": null})).await;
        // The bot used to be on an agent with permission modes (or another thinking id was stored), and a form sends it.
        host.call("updateBot", json!({"id": bot_id, "backend": "codex", "command": fixture_command("named_mode_agent.py", &format!("codex {old}")), "mode": old})).await;
        assert_eq!(host.call("updateBot", json!({"id": bot_id, "mode": old})).await["bot"]["mode"], old);
        let switched = host.call("updateBot", json!({"id": bot_id, "backend": "pi", "command": pi_command()})).await;
        assert_eq!(switched["bot"]["mode"], "ask", "{old} settles to Codync's default on Pi");
        host.call("updateBot", json!({"id": bot_id, "mode": old})).await;
        assert_eq!(bot(&host.snapshot().await, &bot_id)["mode"], "ask", "{old} sent explicitly on Pi settles too");

        host.reply(&bot_id, "Say hello").await;
        let reply =
            wait_for(&host, &bot_id, "agent reply", |e| e["kind"] == "agent" && e["data"]["final"] == true).await;
        assert!(reply["data"]["text"].as_str().unwrap_or_default().contains("medium thinking"), "{reply}");
        assert!(host.requests(&bot_id, "session/set_mode").is_empty(), "no session/set_mode is sent to Pi");
    }
}

#[tokio::test]
async fn legacy_pi_rows_with_unsupported_modes_start_in_ask_and_keep_thought_level() {
    let mut host = Host::start().await;
    let medium = pi_bot(&host, "Legacy medium", json!({})).await;
    let session_mode = pi_bot(&host, "Legacy session", json!({})).await;
    let full_access = pi_bot(&host, "Legacy full access", json!({"modelOptions": {"thought_level": "high"}})).await;
    let readonly = pi_bot(&host, "Legacy plan", json!({})).await;

    // Rows saved by a host that listed Pi's thinking levels as modes (or before a backend change).
    let ids = [
        (medium.as_str(), "medium"),
        (session_mode.as_str(), "session"),
        (full_access.as_str(), "agent-full-access"),
        (readonly.as_str(), "plan"),
    ];
    host.restart(move |home| {
        for (id, mode) in ids {
            write_stored_mode(home, id, mode);
            assert_eq!(stored_mode(home, id).as_deref(), Some(mode), "legacy row written before start");
        }
    })
    .await;

    for id in [&medium, &session_mode, &full_access] {
        host.reply(id, "Hello").await;
        let snap = host.snapshot().await;
        assert_eq!(bot(&snap, id)["mode"], "ask", "legacy mode settled on {id}");
        assert!(host.requests(id, "session/set_mode").is_empty(), "no session/set_mode for {id}");
        assert!(!host.requests(id, "session/prompt").is_empty(), "the turn ran for {id}");
        let history = host.call("history", json!({"botId": id})).await;
        let notes: Vec<&str> = history["entries"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|e| e["data"]["text"].as_str())
            .filter(|t| t.contains("no permission modes"))
            .collect();
        assert_eq!(notes.len(), 1, "one accurate notice, {id}: {notes:?}");
        assert!(!notes[0].contains("Pick another under Permissions"), "{notes:?}");
    }

    // Reasoning (`thought_level` config option) still reaches Pi through session/set_config_option.
    let opts = host.requests(&full_access, "session/set_config_option");
    assert!(
        opts.iter().any(|r| r["params"]["configId"] == "thought_level" && r["params"]["value"] == "high"),
        "{opts:?}"
    );

    // A read-only pick is never silently run more freely: it fails closed with an accurate message.
    host.call("send", json!({"botId": readonly, "text": "Do not edit"})).await;
    let failed = wait_for(&host, &readonly, "read-only refusal", |e| e["data"]["style"] == "error").await;
    let text = failed["data"]["text"].as_str().unwrap_or_default();
    assert!(text.contains("Pi has no permission modes") && text.contains("plan"), "{text}");
    assert!(!text.contains("Pick another under Permissions"), "{text}");
    assert!(host.requests(&readonly, "session/prompt").is_empty(), "read-only bot never ran a prompt");
}
