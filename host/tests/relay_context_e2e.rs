//! End-to-end integration tests for W8-09 controlled cross-bot relay (`RelayContext`).

use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::Child;
use std::time::Duration;

const FLOW: Duration = Duration::from_mins(1);

struct Host {
    child: Child,
    home: PathBuf,
    base: String,
    token: String,
}

impl Drop for Host {
    fn drop(&mut self) {
        common::stop(&mut self.child);
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

impl Host {
    async fn start() -> Self {
        let home = std::env::temp_dir().join(format!("codync-relay-e2e-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&home).expect("create test home");
        let (child, base) = common::serve(&home).await;
        let token = std::fs::read_to_string(home.join("token")).expect("read token").trim().to_owned();
        Self { child, home, base, token }
    }

    async fn call(&self, method: &str, body: Value) -> Value {
        let response = reqwest::Client::new()
            .post(format!("{}/api/{method}", self.base))
            .bearer_auth(&self.token)
            .json(&body)
            .timeout(Duration::from_secs(90))
            .send()
            .await
            .expect("request reaches host");
        let status = response.status();
        let value: Value = response.json().await.expect("valid json");
        assert!(status.is_success(), "{method}: {value}");
        value
    }

    async fn bot(&self, name: &str, max_threads: u8) -> String {
        let agent = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ex15_agent.py");
        let created = self
            .call(
                "createBot",
                json!({
                    "name": name,
                    "backend": "custom",
                    "notify": false,
                    "maxThreads": max_threads,
                    "command": common::python_agent(&agent),
                }),
            )
            .await;
        created["bot"]["id"].as_str().expect("bot id").to_owned()
    }

    async fn wait_for(&self, bot: &str, predicate: impl Fn(&Value) -> bool) -> Value {
        tokio::time::timeout(FLOW, async {
            loop {
                let history = self.call("history", json!({"botId": bot})).await;
                if let Some(entry) = history["entries"].as_array().expect("entries").iter().find(|e| predicate(e)) {
                    return entry.clone();
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("timed out waiting for expected entry")
    }

    async fn wait_until(&self, what: &str, predicate: impl Fn(&Value) -> bool) -> Value {
        tokio::time::timeout(FLOW, async {
            loop {
                let sync = common::snapshot(&self.base, &self.token).await;
                if predicate(&sync) {
                    return sync;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
    }
}

fn finals(history: &Value) -> Vec<&str> {
    history["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .filter(|e| e["kind"] == "agent" && e["data"]["final"] == true)
        .filter_map(|e| e["data"]["text"].as_str())
        .collect()
}

#[tokio::test]
async fn controlled_relay_a_to_b_to_c_returns_full_reply_to_a() {
    if common::python_missing() {
        return;
    }
    let host = Host::start().await;
    let bot_a = host.bot("bot-a", 2).await;
    // maxThreads=1 on B verifies B frees its request seat while waiting for C's relayed reply.
    let bot_b = host.bot("bot-b", 1).await;
    let bot_c = host.bot("bot-c", 1).await;

    host.call(
        "send",
        json!({
            "botId": bot_a,
            "text": format!("DELEGATE_RELAY 2 {bot_b} RELAY_TO {bot_c} RELAY_LEAF C_ANSWER_99")
        }),
    )
    .await;

    let queued = host
        .wait_for(&bot_a, |e| {
            e["kind"] == "agent"
                && e["data"]["final"] == true
                && e["data"]["text"].as_str().is_some_and(|t| t.starts_with("Relay queued:"))
        })
        .await;
    assert!(queued["data"]["text"].as_str().is_some());

    let final_reply = host
        .wait_for(&bot_a, |e| {
            e["kind"] == "agent"
                && e["data"]["final"] == true
                && e["data"]["text"].as_str().is_some_and(|t| t.starts_with("Relayed:\n"))
        })
        .await;
    let text = final_reply["data"]["text"].as_str().unwrap();
    assert!(text.contains("[Relayed bot replies]"), "{text}");
    assert!(text.contains("bot-c"), "{text}");
    assert!(text.contains("[completed]"), "{text}");
    assert!(text.contains("C_ANSWER_99"), "{text}");

    // Intermediate bots' user chats must remain clean (no leaked BotReply bubbles).
    for mid in [&bot_b, &bot_c] {
        let history = host.call("history", json!({"botId": mid})).await;
        assert_eq!(finals(&history), Vec::<&str>::new(), "relay must not leak into {mid} user chat");
    }
}

#[tokio::test]
async fn relay_cycle_a_to_b_to_a_is_blocked() {
    if common::python_missing() {
        return;
    }
    let host = Host::start().await;
    let bot_a = host.bot("bot-a", 2).await;
    let bot_b = host.bot("bot-b", 1).await;
    let bot_c = host.bot("bot-c", 1).await;

    host.call(
        "send",
        json!({
            "botId": bot_a,
            "text": format!("DELEGATE_RELAY 3 {bot_b} RELAY_TRY {bot_a} should fail")
        }),
    )
    .await;

    let final_reply = host
        .wait_for(&bot_a, |e| {
            e["kind"] == "agent"
                && e["data"]["final"] == true
                && e["data"]["text"].as_str().is_some_and(|t| t.starts_with("Relayed:\n"))
        })
        .await;
    let text = final_reply["data"]["text"].as_str().unwrap();
    assert!(text.contains("RELAY_REFUSED:"), "{text}");
    assert!(text.contains("relay cycle detected"), "{text}");

    // Ensure bot_a never received any recursive request notice as target.
    let history_a = host.call("history", json!({"botId": bot_a})).await;
    let recursive = history_a["entries"].as_array().unwrap().iter().any(|e| e["data"]["targetBotId"] == bot_a.as_str());
    assert!(!recursive, "recursive request must never be delivered to bot_a");

    // Indirect cycle A -> B -> C -> B must also be blocked.
    host.call(
        "send",
        json!({
            "botId": bot_a,
            "text": format!("DELEGATE_RELAY 4 {bot_b} RELAY_TO {bot_c} RELAY_TRY {bot_b} indirect_cycle")
        }),
    )
    .await;

    let indirect_reply = host
        .wait_for(&bot_a, |e| {
            e["kind"] == "agent"
                && e["data"]["final"] == true
                && e["data"]["text"]
                    .as_str()
                    .is_some_and(|t| t.starts_with("Relayed:\n") && t.contains(&format!("Relayed to {bot_c}")))
        })
        .await;
    let indirect_text = indirect_reply["data"]["text"].as_str().unwrap();
    assert!(indirect_text.contains("[Relayed bot replies]"), "{indirect_text}");
    assert!(indirect_text.contains("RELAY_REFUSED:"), "{indirect_text}");
    assert!(indirect_text.contains("relay cycle detected"), "{indirect_text}");

    // Ensure bot_b only received the two A -> B notices and never a recursive C -> B notice.
    let history_b = host.call("history", json!({"botId": bot_b})).await;
    let b_entries = history_b["entries"].as_array().unwrap();
    let to_b_count = b_entries.iter().filter(|e| e["data"]["targetBotId"] == bot_b.as_str()).count();
    assert_eq!(to_b_count, 2, "bot_b must only receive the two A->B requests: {b_entries:?}");
    let c_to_b = b_entries
        .iter()
        .any(|e| e["data"]["sourceBotId"] == bot_c.as_str() && e["data"]["targetBotId"] == bot_b.as_str());
    assert!(!c_to_b, "indirect cycle C->B must never be delivered to bot_b");
}

#[tokio::test]
async fn relay_depth_limit_and_downstream_expansion_are_blocked() {
    if common::python_missing() {
        return;
    }
    let host = Host::start().await;
    let bot_a = host.bot("bot-a", 2).await;
    let bot_b = host.bot("bot-b", 1).await;
    let bot_c = host.bot("bot-c", 1).await;
    let bot_d = host.bot("bot-d", 1).await;

    // 1. Default maxRelayDepth (omitted / 0) rejects relay in B -> C.
    host.call(
        "send",
        json!({
            "botId": bot_a,
            "text": format!("DELEGATE {bot_b} RELAY_TRY {bot_c} blocked_default")
        }),
    )
    .await;
    let r1 = host
        .wait_for(&bot_a, |e| {
            e["kind"] == "agent"
                && e["data"]["final"] == true
                && e["data"]["text"].as_str().is_some_and(|t| t.contains("RELAY_REFUSED:"))
        })
        .await;
    assert!(r1["data"]["text"].as_str().unwrap().contains("answering another bot's request"), "{r1}");

    // 2. maxRelayDepth = 2 allows A -> B -> C, and blocks C -> D (depth == max_depth).
    host.call(
        "send",
        json!({
            "botId": bot_a,
            "text": format!("DELEGATE_RELAY 2 {bot_b} RELAY_TO {bot_c} RELAY_TRY {bot_d} past_depth_2")
        }),
    )
    .await;
    let r2 = host
        .wait_for(&bot_a, |e| {
            e["kind"] == "agent"
                && e["data"]["final"] == true
                && e["data"]["text"]
                    .as_str()
                    .is_some_and(|t| t.contains("past_depth_2") || t.contains("relay depth limit reached"))
        })
        .await;
    let r2_text = r2["data"]["text"].as_str().unwrap();
    assert!(r2_text.contains("RELAY_REFUSED:"), "{r2_text}");
    assert!(r2_text.contains("relay depth limit reached"), "{r2_text}");

    // 3. Downstream bot B cannot self-expand maxRelayDepth from 2 to 4.
    host.call(
        "send",
        json!({
            "botId": bot_a,
            "text": format!("DELEGATE_RELAY 2 {bot_b} RELAY_EXPAND 4 {bot_c} RELAY_LEAF ok")
        }),
    )
    .await;
    let r3 = host
        .wait_for(&bot_a, |e| {
            e["kind"] == "agent"
                && e["data"]["final"] == true
                && e["data"]["text"].as_str().is_some_and(|t| t.contains("cannot expand maxRelayDepth"))
        })
        .await;
    assert!(r3["data"]["text"].as_str().unwrap().contains("RELAY_REFUSED:"), "{r3}");
}

#[tokio::test]
async fn cancelling_parent_request_cascade_cancels_active_child_relay_without_false_completed() {
    if common::python_missing() {
        return;
    }
    let host = Host::start().await;
    let bot_a = host.bot("bot-a", 2).await;
    let bot_b = host.bot("bot-b", 1).await;
    let bot_c = host.bot("bot-c", 1).await;
    let gate = host.home.join("gate-relay-cancel");
    let started_marker = host.home.join("gate-relay-cancel.started");

    host.call(
        "send",
        json!({
            "botId": bot_a,
            "text": format!("DELEGATE_RELAY 2 {bot_b} RELAY_TO {bot_c} RELAY_BLOCK {} C_SHOULD_CANCEL", gate.display())
        }),
    )
    .await;

    let queued = host
        .wait_for(&bot_a, |e| {
            e["kind"] == "agent"
                && e["data"]["final"] == true
                && e["data"]["text"].as_str().is_some_and(|t| t.starts_with("Relay queued:"))
        })
        .await;
    let parent_req_id = queued["data"]["text"].as_str().unwrap().strip_prefix("Relay queued:").unwrap().to_owned();

    // Wait until C is actively executing B -> C (so A -> B is parked and B -> C is blocked on gate).
    tokio::time::timeout(FLOW, async {
        while !started_marker.exists() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("bot_c started executing child relay");

    // Cancel A -> B via cancelBotRequest -> must cascade-cancel active B -> C.
    let cancel_res = host.call("cancelBotRequest", json!({"requestId": parent_req_id})).await;
    assert_eq!(cancel_res["status"], "cancelled", "{cancel_res}");

    host.wait_until("parent and child relay notices cancelled and bots idle", |sync| {
        let notices: Vec<&Value> = sync["entries"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|e| e["data"]["delegationId"].is_string())
            .collect();
        let all_cancelled = !notices.is_empty() && notices.iter().all(|e| e["data"]["status"] == "cancelled");
        let all_idle = sync["bots"].as_array().into_iter().flatten().all(|b| b["status"] == "idle");
        all_cancelled && all_idle
    })
    .await;

    // Even after unblocking the gate, neither notice nor A's reply may ever become Completed.
    std::fs::write(&gate, "go").unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;

    let _ = host
        .wait_for(&bot_a, |e| {
            e["kind"] == "agent"
                && e["data"]["final"] == true
                && e["data"]["text"].as_str().is_some_and(|t| t.contains("couldn't finish"))
        })
        .await;

    let history_a = host.call("history", json!({"botId": bot_a})).await;
    let a_finals = finals(&history_a);
    assert_eq!(a_finals.len(), 2, "expected only Relay queued + single cancelled reply: {a_finals:?}");
    assert!(
        a_finals.iter().any(|t| t.contains("couldn't finish") && t.contains("Recipient stopped")),
        "bot_a must receive failure/cancelled notification: {a_finals:?}"
    );
    assert!(
        a_finals.iter().all(|t| {
            !t.contains("[Relayed bot replies]")
                && !t.contains("[completed]")
                && !t.contains("replied to your message_bot request")
        }),
        "cancelled relay must never report child reply as completed: {a_finals:?}"
    );
    for bot in [&bot_a, &bot_b, &bot_c] {
        let hist = host.call("history", json!({"botId": bot})).await;
        let notices: Vec<&Value> =
            hist["entries"].as_array().unwrap().iter().filter(|e| e["data"]["delegationId"].is_string()).collect();
        assert!(!notices.is_empty(), "expected cancelled delegation notice on {bot}");
        if bot == &bot_b {
            assert!(notices.len() >= 2, "expected both parent and child notices on bot_b: {notices:?}");
        }
        for entry in notices {
            assert_eq!(entry["data"]["status"], "cancelled", "notice on {bot} must remain cancelled: {entry}");
            assert!(
                entry["data"]["botMessage"]["reply"].is_null(),
                "cancelled notice on {bot} must have no reply payload: {entry}"
            );
        }
    }
}
