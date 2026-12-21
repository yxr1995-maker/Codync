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

async fn prompts_received(host: &common::host::Host, bot: &str, count: usize, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let prompts = host.log(bot, "prompts.jsonl");
        if prompts.len() >= count {
            return;
        }
        assert!(Instant::now() < deadline, "{what}: only {} prompt(s) arrived", prompts.len());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn held_at_barrier(host: &common::host::Host, bot: &str, what: &str) {
    let path = host.workspace(bot).join("blocked");
    let deadline = Instant::now() + Duration::from_secs(30);
    while !path.exists() {
        assert!(Instant::now() < deadline, "{what}: fixture never entered the barrier");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn final_reply(host: &common::host::Host, group: &str, author: &str) -> Value {
    until(
        host,
        group,
        |entry| entry["kind"] == "agent" && entry["data"]["author"] == author && entry["data"]["final"] == true,
        "group member final reply",
    )
    .await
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
async fn one_user_message_activates_all_mentioned_members_before_any_is_released() {
    if common::python_missing() {
        return;
    }
    let host = common::host::Host::start().await;
    let (a, b, group) = named_room(&host, "a", "b").await;
    host.call("send", json!({"botId": &group, "text": "@a @b BLOCK TRIGGER_REPLY"})).await;

    prompts_received(&host, &a, 1, "member a never received its prompt").await;
    held_at_barrier(&host, &a, "member a").await;
    prompts_received(&host, &b, 1, "member b was not activated concurrently while member a remained blocked").await;
    held_at_barrier(&host, &b, "member b").await;
    assert!(!host.workspace(&a).join("release").exists(), "member a must still be held at the barrier");

    std::fs::write(host.workspace(&a).join("release"), "release a").expect("release member a");
    std::fs::write(host.workspace(&b).join("release"), "release b").expect("release member b");
    let (reply_a, reply_b) = tokio::join!(final_reply(&host, &group, &a), final_reply(&host, &group, &b));
    assert_eq!(reply_a["data"]["text"], "reply: group");
    assert_eq!(reply_b["data"]["text"], "reply: group");
    let prompts_a = host.log(&a, "prompts.jsonl");
    let prompts_b = host.log(&b, "prompts.jsonl");
    assert_eq!(prompts_a.len(), 1, "member a should receive one prompt: {prompts_a:?}");
    assert_eq!(prompts_b.len(), 1, "member b should receive one prompt: {prompts_b:?}");
    idle(&host, &group).await;
}

#[tokio::test]
async fn one_bot_reply_activates_all_mentioned_members_before_any_is_released() {
    if common::python_missing() {
        return;
    }
    let host = common::host::Host::start().await;
    let a = host.fixture_bot("a", "team_agent.py", "").await;
    let b = host.fixture_bot("b", "team_agent.py", "").await;
    let c = host.fixture_bot("c", "team_agent.py", "").await;
    let group = host.call("createBot", json!({"name": "Room", "kind": "group", "members": [&a, &b, &c]})).await["bot"]
        ["id"]
        .as_str()
        .expect("group id")
        .to_owned();
    host.call("send", json!({"botId": &group, "text": "@c MULTI_MENTION_PING"})).await;

    prompts_received(&host, &c, 1, "member c never received its initiating prompt").await;
    prompts_received(&host, &a, 1, "member a was not activated concurrently while member b remained blocked").await;
    held_at_barrier(&host, &a, "member a").await;
    prompts_received(&host, &b, 1, "member b was not activated concurrently while member a remained blocked").await;
    held_at_barrier(&host, &b, "member b").await;
    assert!(!host.workspace(&a).join("release").exists(), "member a must still be held at the barrier");
    assert!(!host.workspace(&b).join("release").exists(), "member b must still be held at the barrier");

    for member in [&a, &b] {
        std::fs::write(host.workspace(member).join("release"), "release member").expect("release group member");
    }
    let reply_c = final_reply(&host, &group, &c).await;
    assert_eq!(reply_c["data"]["text"], "@a @b BLOCK TRIGGER_REPLY");
    let (reply_a, reply_b) = tokio::join!(final_reply(&host, &group, &a), final_reply(&host, &group, &b));
    assert_eq!(reply_a["data"]["text"], "reply: group");
    assert_eq!(reply_b["data"]["text"], "reply: group");
    for member in [&a, &b] {
        let prompts = host.log(member, "prompts.jsonl");
        assert_eq!(prompts.len(), 1, "{member} should receive one prompt: {prompts:?}");
    }
    idle(&host, &group).await;
}

#[tokio::test]
async fn coordinator_hard_reply_cap_is_visible() {
    assert_hard_cap("BOUNCE", "replies").await;
}
