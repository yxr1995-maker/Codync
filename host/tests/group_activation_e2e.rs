//! Group activation and hard safety-cap regressions against the real host binary.
//!
//! These cases use the host process because the fixture's chat MCP calls must be
//! served by `codync-host`, not by Cargo's test executable.

use serde_json::{Value, json};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(90);
const SAFETY_CEILING: usize = 50;

async fn until(host: &common::host::Host, bot: &str, predicate: impl Fn(&Value) -> bool, what: &str) -> Value {
    let deadline = Instant::now() + WAIT;
    loop {
        let history = host.call("history", json!({"botId": bot})).await;
        if let Some(entry) = history["entries"].as_array().expect("history entries").iter().find(|e| predicate(e)) {
            return entry.clone();
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}: {history}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn idle(host: &common::host::Host, bot: &str) {
    let deadline = Instant::now() + WAIT;
    loop {
        let snapshot = host.snapshot().await;
        if common::bot(&snapshot, bot)["status"] == "idle" {
            return;
        }
        assert!(Instant::now() < deadline, "group never became idle: {snapshot}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn named_room(host: &common::host::Host, first: &str, second: &str) -> (String, String, String) {
    let a = host.fixture_bot(first, "team_agent.py", "").await;
    let b = host.fixture_bot(second, "team_agent.py", "").await;
    let group =
        host.call("createBot", json!({"name": "Room", "kind": "group", "members": [&a, &b]})).await["bot"]["id"]
            .as_str()
            .expect("group id")
            .to_owned();
    (a, b, group)
}

#[tokio::test]
async fn send_message_missing_mention_is_visible_once_and_does_not_dispatch() {
    if common::python_missing() {
        return;
    }
    let host = common::host::Host::start().await;
    let (a, b, group) = named_room(&host, "a", "b").await;
    host.call("send", json!({"botId": &group, "text": "@a SEND_MISSING_PASS"})).await;
    let notice = until(
        &host,
        &group,
        |entry| {
            entry["kind"] == "notice" && entry["data"]["text"].as_str().is_some_and(|text| text.contains("@missing"))
        },
        "missing-member notice",
    )
    .await;
    idle(&host, &group).await;

    let entries = host.call("history", json!({"botId": &group, "limit": 500})).await["entries"]
        .as_array()
        .expect("history entries")
        .clone();
    assert_eq!(entries.iter().filter(|entry| entry["kind"] == "notice").count(), 1, "{entries:?}");
    assert!(notice["data"]["text"].as_str().unwrap_or_default().contains("@missing"), "{notice}");
    assert_eq!(
        entries
            .iter()
            .filter(|entry| entry["kind"] == "agent"
                && entry["data"]["author"] == a
                && entry["data"]["text"] == "@missing please help")
            .count(),
        1,
        "the member's visible send remains one room line",
    );
    assert!(!host.workspace(&b).join("prompts.jsonl").exists(), "missing target dispatched");
}

#[tokio::test]
async fn send_message_mention_then_pass_activates_the_cited_member() {
    if common::python_missing() {
        return;
    }
    let host = common::host::Host::start().await;
    let (a, b, group) = named_room(&host, "a", "b").await;
    host.call("send", json!({"botId": &group, "text": "@a SEND_MENTION_PASS"})).await;
    until(
        &host,
        &group,
        |entry| entry["kind"] == "agent" && entry["data"]["text"] == "reply: group" && entry["data"]["author"] == b,
        "cited member reply",
    )
    .await;
    idle(&host, &group).await;

    let entries = host.call("history", json!({"botId": &group, "limit": 500})).await["entries"]
        .as_array()
        .expect("history entries")
        .clone();
    let replies: Vec<_> = entries
        .iter()
        .filter(|entry| entry["kind"] == "agent")
        .map(|entry| (entry["data"]["author"].clone(), entry["data"]["text"].clone()))
        .collect();
    assert_eq!(
        replies,
        [(json!(a), json!("@b TRIGGER_REPLY")), (json!(a), json!("(pass)")), (json!(b), json!("reply: group"))]
    );
    let pass = entries
        .iter()
        .find(|entry| entry["kind"] == "agent" && entry["data"]["author"] == a && entry["data"]["text"] == "(pass)")
        .expect("the member's pass entry");
    assert_ne!(pass["data"]["final"], json!(true), "a pass is not a final reply");
    let prompts = host.log(&b, "prompts.jsonl");
    assert_eq!(prompts.len(), 1, "the citation must run once, without broadcast or duplicate activation");
    assert!(prompts[0].as_str().is_some_and(|text| text.contains("@b TRIGGER_REPLY")), "{prompts:?}");
    assert!(host.call("history", json!({"botId": &a})).await["entries"].as_array().is_some_and(Vec::is_empty));
}

async fn assert_hard_cap(command: &str, kind: &str) {
    if common::python_missing() {
        return;
    }
    let host = common::host::Host::start().await;
    let (_a, _b, group) = named_room(&host, "Alpha", "Beta").await;
    host.call("send", json!({"botId": &group, "text": format!("@Alpha {command}")})).await;
    until(
        &host,
        &group,
        |entry| entry["kind"] == "notice" && entry["data"]["safetyCap"] == true,
        "hard safety-cap notice",
    )
    .await;
    idle(&host, &group).await;

    let entries = host.call("history", json!({"botId": &group, "limit": 500})).await["entries"]
        .as_array()
        .expect("history entries")
        .clone();
    let notices: Vec<_> =
        entries.iter().filter(|entry| entry["kind"] == "notice" && entry["data"]["safetyCap"] == true).collect();
    assert_eq!(notices.len(), 1, "one visible hard-cap notice per user budget");
    assert_eq!(notices[0]["data"]["kind"], kind);
    assert_eq!(notices[0]["data"]["at"], SAFETY_CEILING);
    assert!(notices[0]["data"]["text"].as_str().is_some_and(|text| text.contains("安全上限")));
    assert_eq!(entries.iter().filter(|entry| entry["kind"] == "agent").count(), SAFETY_CEILING);
}

#[tokio::test]
async fn coordinator_hard_reply_cap_is_visible() {
    assert_hard_cap("BOUNCE", "replies").await;
}
