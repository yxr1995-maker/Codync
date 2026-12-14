//! Two real hosts on this machine in one network: a group on one computer includes bots on the
//! other, routes direct `@name` / `@name@computer` mentions and round-2 handoffs over the wire,
//! surfaces denials/cancellations as room notices, and aborts cleanly on Stop.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "test code: a panic is the failure report")]

use serde_json::{Value, json};
use std::ffi::OsStr;
use std::path::PathBuf;
use std::process::Child;
use std::time::Duration;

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
        Self::start_with(&[]).await
    }

    async fn start_with(env: &[(&str, &OsStr)]) -> Self {
        let home = std::env::temp_dir().join(format!("codync-group-net-e2e-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&home).unwrap();
        let (child, base) = common::serve_with(&home, env).await;
        let token = std::fs::read_to_string(home.join("token")).unwrap().trim().to_owned();
        Self { child, home, base, token }
    }

    async fn post(&self, method: &str, body: Value) -> (bool, Value) {
        let response = reqwest::Client::new()
            .post(format!("{}/api/{method}", self.base))
            .bearer_auth(&self.token)
            .json(&body)
            .timeout(Duration::from_mins(2))
            .send()
            .await
            .unwrap();
        (response.status().is_success(), response.json().await.unwrap())
    }

    async fn call(&self, method: &str, body: Value) -> Value {
        let (ok, value) = self.post(method, body).await;
        assert!(ok, "{method}: {value}");
        value
    }

    async fn refused(&self, method: &str, body: Value) -> String {
        let (ok, value) = self.post(method, body).await;
        assert!(!ok, "{method} should have been refused: {value}");
        value["error"].as_str().unwrap_or_default().to_owned()
    }

    async fn bot(&self, name: &str) -> String {
        let agent = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/team_agent.py");
        let result = self
            .call(
                "createBot",
                json!({
                    "name": name, "backend": "custom", "permission": "ask", "notify": false,
                    "command": common::python_agent(&agent),
                }),
            )
            .await;
        result["bot"]["id"].as_str().unwrap().to_owned()
    }

    async fn wait_for(&self, bot: &str, predicate: impl Fn(&Value) -> bool) -> Value {
        tokio::time::timeout(Duration::from_secs(40), async {
            loop {
                let history = self.call("history", json!({"botId": bot})).await;
                if let Some(entry) = history["entries"].as_array().unwrap().iter().find(|e| predicate(e)) {
                    return entry.clone();
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("the group network flow did not finish")
    }

    async fn wait_bot(&self, bot_id: &str, predicate: impl Fn(&Value) -> bool) -> Value {
        tokio::time::timeout(Duration::from_secs(40), async {
            loop {
                let snap = common::snapshot(&self.base, &self.token).await;
                if let Some(bot) = snap["bots"].as_array().unwrap().iter().find(|b| b["id"] == bot_id && predicate(b)) {
                    return bot.clone();
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("the bot did not reach expected state")
    }
}

fn is_final(e: &Value) -> bool {
    e["kind"] == "agent" && e["data"]["final"] == true
}

fn computer<'a>(view: &'a Value, name: &str) -> &'a Value {
    view["networks"][0]["computers"].as_array().unwrap().iter().find(|c| c["name"] == name).unwrap()
}

async fn wait_agent_listed(host: &Host, peer_name: &str, agent_id: &str) {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let peers = host.call("networkPeers", json!({})).await;
            if computer(&peers, peer_name)["agents"]
                .as_array()
                .is_some_and(|a| a.iter().any(|row| row["id"] == agent_id))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("peer agent was never listed in directory");
}

async fn two_computers() -> (Host, Host, String, String) {
    two_computers_with(&[], &[]).await
}

async fn two_computers_with(
    desk_env: &[(&str, &OsStr)],
    laptop_env: &[(&str, &OsStr)],
) -> (Host, Host, String, String) {
    let (desk, laptop) = (Host::start_with(desk_env).await, Host::start_with(laptop_env).await);
    desk.call("networkCreate", json!({"name": "desk", "connector": "private"})).await;
    let invite = desk.call("networkInvite", json!({})).await["invite"].as_str().unwrap().to_owned();
    laptop.call("networkJoin", json!({"invite": invite, "name": "laptop", "connector": "private"})).await;
    let reviewer = desk.bot("Reviewer").await;
    let lead = laptop.bot("Lead").await;
    let allow = json!({"rules": [{"fromComputer": "*", "fromAgent": "*", "toAgent": "*", "access": "allow"}]});
    desk.call("setNetworkRules", allow.clone()).await;
    laptop.call("setNetworkRules", allow).await;
    wait_agent_listed(&laptop, "desk", "reviewer").await;
    wait_agent_listed(&desk, "laptop", "lead").await;
    (desk, laptop, reviewer, lead)
}

#[tokio::test]
async fn cross_machine_group_routes_mentions_and_round_two_handoffs() {
    let (desk, laptop, _reviewer, lead) = two_computers().await;
    let _b_remote = desk.bot("B").await;
    wait_agent_listed(&laptop, "desk", "b").await;

    let created = laptop
        .call(
            "createBot",
            json!({
                "kind": "group",
                "name": "Cross Squad",
                "description": "Ship cross-machine feature",
                "members": [&lead, "reviewer@desk", "b@desk"]
            }),
        )
        .await;
    let group = created["bot"]["id"].as_str().unwrap().to_owned();

    // Direct @Reviewer@desk mention only asks reviewer@desk; local Lead and remote b@desk stay idle.
    laptop.call("send", json!({"botId": &group, "text": "@Reviewer@desk please check"})).await;
    let reply = laptop.wait_for(&group, is_final).await;
    assert_eq!(reply["data"]["author"], "reviewer@desk");
    assert_eq!(reply["data"]["text"], "reply: group");
    let settled = laptop.wait_bot(&group, |b| b["status"] == "idle").await;
    assert_eq!(settled["lastMessage"], "Reviewer on desk: reply: group");
    assert!(!common::folder(&laptop.home, "Lead").join("prompts.jsonl").exists());
    assert!(!common::folder(&desk.home, "B").join("prompts.jsonl").exists());

    // Round-2 handoff: @lead PING makes Lead answer "@b over to you", which dispatches to b@desk.
    laptop.call("send", json!({"botId": &group, "text": "@lead PING"})).await;
    laptop
        .wait_for(&group, |e| is_final(e) && e["data"]["author"] == lead && e["data"]["text"] == "@b over to you")
        .await;
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let log =
                std::fs::read_to_string(common::folder(&desk.home, "B").join("prompts.jsonl")).unwrap_or_default();
            if log
                .lines()
                .filter_map(|line| serde_json::from_str::<String>(line).ok())
                .any(|prompt| prompt.contains("from=\"Lead\">\n@b over to you\n</room_message>"))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("b@desk never received round-2 handoff");
    laptop.wait_bot(&group, |b| b["status"] == "idle").await;
    // b@desk saw a bot spoke last so it returned (pass), which is not persisted into group chat.
    let history = laptop.call("history", json!({"botId": &group})).await;
    assert!(!history["entries"].as_array().unwrap().iter().any(|e| is_final(e) && e["data"]["author"] == "b@desk"));
}

#[tokio::test]
async fn stop_aborts_remote_group_wait_and_ignores_late_reply() {
    let (desk, laptop, _reviewer, lead) = two_computers().await;
    let group = laptop
        .call(
            "createBot",
            json!({
                "kind": "group",
                "name": "Block Room",
                "members": ["reviewer@desk", &lead]
            }),
        )
        .await["bot"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    laptop.call("send", json!({"botId": &group, "text": "@reviewer@desk BLOCK wait"})).await;
    laptop
        .wait_bot(&group, |bot| {
            bot["status"] == "working"
                && bot["activity"].as_str().is_some_and(|activity| activity.contains("Reviewer on desk"))
        })
        .await;
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if common::folder(&desk.home, "Reviewer").join("prompts.jsonl").exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("reviewer@desk never started working");

    laptop.call("stop", json!({"botId": &group})).await;
    laptop.wait_bot(&group, |b| b["status"] == "idle").await;

    // Unblock reviewer on desk; its overdue response after Stop must not land in the group.
    std::fs::write(common::folder(&desk.home, "Reviewer").join("release"), "").unwrap();
    tokio::time::sleep(Duration::from_millis(800)).await;
    let history = laptop.call("history", json!({"botId": &group})).await;
    let entries = history["entries"].as_array().unwrap();
    assert!(!entries.iter().any(is_final), "no reply after Stop: {entries:?}");
    assert!(!entries.iter().any(|e| e["kind"] == "notice"), "no error notice after user Stop: {entries:?}");
}

#[tokio::test]
async fn remote_deny_and_cancellation_post_error_notices_without_stalling_group() {
    let (desk, laptop, reviewer, lead) = two_computers().await;
    let group = laptop
        .call(
            "createBot",
            json!({
                "kind": "group",
                "name": "Resilient Room",
                "members": ["reviewer@desk", &lead]
            }),
        )
        .await["bot"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Peer deny rule produces a room error notice, and local Lead still answers its turn.
    let deny = json!({"rules": [{"fromComputer": "laptop", "fromAgent": "*", "toAgent": "*", "access": "deny"}]});
    desk.call("setNetworkRules", deny).await;
    laptop.call("send", json!({"botId": &group, "text": "status update"})).await;
    let notice = laptop
        .wait_for(&group, |e| {
            e["kind"] == "notice"
                && e["data"]["style"] == "error"
                && e["data"]["text"].as_str().unwrap_or_default().contains("Reviewer on desk couldn't answer here")
        })
        .await;
    assert!(notice["data"]["text"].as_str().unwrap().contains("doesn't take messages"), "{notice}");
    let local_reply = laptop.wait_for(&group, |e| is_final(e) && e["data"]["author"] == lead).await;
    assert_eq!(local_reply["data"]["text"], "reply: group");
    laptop.wait_bot(&group, |b| b["status"] == "idle").await;

    // Peer cancellation while waiting on a permission: group-chat actors live on
    // `groupchat-<group>.<member>` (not listed in the client bot roster), so Stop that actor.
    let allow = json!({"rules": [{"fromComputer": "*", "fromAgent": "*", "toAgent": "*", "access": "allow"}]});
    desk.call("setNetworkRules", allow).await;
    laptop.call("send", json!({"botId": &group, "text": "@reviewer@desk PERMISSION edit"})).await;
    let room_thread = format!("groupchat-{group}.{reviewer}");
    desk.wait_for(&room_thread, |e| e["kind"] == "permission" && e["data"]["status"] == "pending").await;
    desk.call("stop", json!({"botId": &room_thread})).await;
    let cancelled_notice = laptop
        .wait_for(&group, |e| {
            e["kind"] == "notice"
                && e["data"]["style"] == "error"
                && e["data"]["text"].as_str().unwrap_or_default().contains("Reviewer on desk couldn't answer here")
                && e["data"]["text"].as_str().unwrap_or_default().contains("stopped")
        })
        .await;
    assert_eq!(cancelled_notice["data"]["style"], "error");
    laptop.wait_bot(&group, |b| b["status"] == "idle").await;
}

#[tokio::test]
async fn network_qualified_remote_address_for_cloud_peer_works_in_group_and_bare_cloud_is_rejected() {
    let (desk, laptop) = (Host::start().await, Host::start().await);
    desk.call("networkCreate", json!({"name": "desk", "connector": "private"})).await;
    let invite = desk.call("networkInvite", json!({})).await["invite"].as_str().unwrap().to_owned();
    laptop.call("networkJoin", json!({"invite": invite, "name": "cloud", "connector": "private"})).await;
    let reviewer = desk.bot("Reviewer").await;
    let _remote_lead = laptop.bot("Lead").await;
    let allow = json!({"rules": [{"fromComputer": "*", "fromAgent": "*", "toAgent": "*", "access": "allow"}]});
    desk.call("setNetworkRules", allow.clone()).await;
    laptop.call("setNetworkRules", allow).await;
    wait_agent_listed(&desk, "cloud", "lead").await;

    let network = desk.call("networkStatus", json!({})).await["networks"][0]["name"].as_str().unwrap().to_owned();
    let refused = desk
        .refused(
            "createBot",
            json!({
                "kind": "group",
                "name": "Bad Cloud",
                "members": ["lead@cloud"]
            }),
        )
        .await;
    assert!(refused.contains("at least one bot"), "{refused}");

    let qualified = format!("lead@cloud.{network}");
    let group = desk
        .call(
            "createBot",
            json!({
                "kind": "group",
                "name": "Qualified Cloud",
                "members": [&reviewer, &qualified]
            }),
        )
        .await["bot"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    desk.call("send", json!({"botId": &group, "text": format!("@lead@cloud.{network} hi")})).await;
    let reply = desk.wait_for(&group, |e| is_final(e) && e["data"]["author"] == qualified).await;
    assert_eq!(reply["data"]["text"], "reply: group");
    desk.wait_bot(&group, |b| b["status"] == "idle").await;
}

#[tokio::test]
async fn remote_member_timeout_skips_slow_peer_and_continues_turn_rotation() {
    let (desk, laptop, reviewer, lead) =
        two_computers_with(&[], &[("CODYNC_GROUP_MEMBER_TIMEOUT_MS", OsStr::new("1500"))]).await;
    let group = laptop
        .call(
            "createBot",
            json!({
                "kind": "group",
                "name": "Timeout Room",
                "members": ["reviewer@desk", &lead]
            }),
        )
        .await["bot"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Warm up local Lead first so its fixture session answers well within the shortened timeout.
    laptop.call("send", json!({"botId": &group, "text": "@lead warmup"})).await;
    laptop.wait_for(&group, |e| is_final(e) && e["data"]["author"] == lead).await;
    laptop.wait_bot(&group, |b| b["status"] == "idle").await;

    // Only Reviewer on desk blocks on "BLOCK"; Lead has a release marker so it answers immediately once reached.
    std::fs::write(common::folder(&laptop.home, "Lead").join("release"), "").unwrap();
    laptop.call("send", json!({"botId": &group, "text": "BLOCK check timeout"})).await;

    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if common::folder(&desk.home, "Reviewer").join("prompts.jsonl").exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("reviewer@desk never received the prompt");

    // Laptop must time out waiting for reviewer@desk and move on to Lead without blocking.
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let history = laptop.call("history", json!({"botId": &group})).await;
            let lead_finals = history["entries"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|e| is_final(e) && e["data"]["author"] == lead)
                .count();
            if lead_finals == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("Lead never answered after remote member timeout");
    let settled = laptop.wait_bot(&group, |b| b["status"] == "idle").await;
    assert_eq!(settled["lastMessage"], "Lead: reply: group");

    let history = laptop.call("history", json!({"botId": &group})).await;
    let entries = history["entries"].as_array().unwrap();
    assert!(!entries.iter().any(|e| e["kind"] == "notice"), "timeout skips silently: {entries:?}");
    assert!(
        !entries.iter().any(|e| is_final(e) && e["data"]["author"] == "reviewer@desk"),
        "reviewer@desk is still blocked: {entries:?}"
    );

    // Once unblocked, the overdue remote reply still lands cleanly via answered_late_remote.
    std::fs::write(common::folder(&desk.home, "Reviewer").join("release"), "").unwrap();
    let late = laptop.wait_for(&group, |e| is_final(e) && e["data"]["author"] == "reviewer@desk").await;
    assert_eq!(late["data"]["text"], "reply: group");
    desk.wait_bot(&reviewer, |b| b["status"] == "idle").await;
}

#[tokio::test]
async fn targeted_steer_increments_member_gen_discards_stale_remote_reply_and_keeps_peer_alive() {
    let (desk, laptop, reviewer, lead) = two_computers().await;
    let group = laptop
        .call(
            "createBot",
            json!({
                "kind": "group",
                "name": "Epoch Room",
                "members": ["reviewer@desk", &lead]
            }),
        )
        .await["bot"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    laptop
        .call(
            "groupMetaSave",
            json!({"groupId": &group, "revision": 1, "adminId": "reviewer@desk"}),
        )
        .await;

    // Only Reviewer on desk should block on "BLOCK"; Lead must answer concurrently via Rule d without interruption.
    std::fs::write(common::folder(&laptop.home, "Lead").join("release"), "").unwrap();

    // Admin reviewer@desk starts and blocks in turn 1 (PING would produce "@b over to you" if not discarded).
    laptop.call("send", json!({"botId": &group, "text": "@reviewer@desk BLOCK PING first turn"})).await;
    laptop
        .wait_bot(&group, |bot| {
            bot["status"] == "working"
                && bot["activity"].as_str().is_some_and(|activity| activity.contains("Reviewer on desk"))
        })
        .await;
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if common::folder(&desk.home, "Reviewer").join("prompts.jsonl").exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("reviewer@desk never started working");

    // Rule d: idle Lead enters directly as `sent` and finishes without cancelling busy reviewer@desk.
    let direct = laptop.call("send", json!({"botId": &group, "text": "@lead concurrent turn"})).await;
    assert_eq!(direct["entry"]["data"]["status"], "sent");
    let lead_reply = laptop.wait_for(&group, |e| is_final(e) && e["data"]["author"] == lead).await;
    assert_eq!(lead_reply["data"]["text"], "reply: group");

    // Rule d + b: targeting busy admin reviewer@desk queues, and steering preempts only reviewer@desk.
    let queued = laptop.call("send", json!({"botId": &group, "text": "@reviewer@desk second turn"})).await;
    assert_eq!(queued["entry"]["data"]["status"], "queued");
    laptop.call("steer", json!({"botId": &group, "entryId": queued["entry"]["id"]})).await;

    // Unblock Reviewer on desk: stale gen-0 reply ("@b over to you") is discarded; gen-1 reply ("reply: group") lands.
    std::fs::write(common::folder(&desk.home, "Reviewer").join("release"), "").unwrap();
    let rev_reply = laptop
        .wait_for(&group, |e| is_final(e) && e["data"]["author"] == "reviewer@desk")
        .await;
    assert_eq!(rev_reply["data"]["text"], "reply: group");
    desk.wait_bot(&reviewer, |b| b["status"] == "idle").await;
    let settled = laptop.wait_bot(&group, |b| b["status"] == "idle").await;
    assert_eq!(settled["lastMessage"], "Reviewer on desk: reply: group");

    let history = laptop.call("history", json!({"botId": &group})).await;
    let entries = history["entries"].as_array().unwrap();
    let finals: Vec<&Value> = entries.iter().filter(|e| is_final(e)).collect();
    assert_eq!(finals.len(), 2, "lead concurrent reply + steered reviewer reply only: {finals:?}");
    assert!(
        !entries.iter().any(|e| e["data"]["text"].as_str() == Some("@b over to you")),
        "stale gen-0 remote reply leaked: {entries:?}"
    );
    assert!(!entries.iter().any(|e| e["kind"] == "notice"), "no error notice expected: {entries:?}");
}

#[tokio::test]
async fn cross_machine_letter_body_contains_only_group_snapshot_and_no_credentials() {
    let sensitive_env = [
        ("ANTHROPIC_API_KEY", OsStr::new("sk-ant-secret-e2e-test-key")),
        ("OPENAI_API_KEY", OsStr::new("sk-proj-secret-e2e-test-key")),
        ("AUTHORIZATION", OsStr::new("Bearer secret-auth-header-token")),
        ("CODYNC_PRIVATE_RELAY_TOKEN", OsStr::new("relay-secret-token-should-not-leak")),
    ];
    let (desk, laptop, reviewer, lead) = two_computers_with(&[], &sensitive_env).await;

    // Seed private 1-on-1 context on Lead to verify it never leaks across the wire.
    laptop.call("send", json!({"botId": &lead, "text": "PRIVATE_DM_SECRET_CONTEXT"})).await;
    laptop.wait_for(&lead, is_final).await;
    laptop.wait_bot(&lead, |b| b["status"] == "idle").await;

    let group = laptop
        .call(
            "createBot",
            json!({
                "kind": "group",
                "name": "Payload Room",
                "description": "Verify wire payload hygiene",
                "members": [&lead, "reviewer@desk"]
            }),
        )
        .await["bot"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    laptop.call("send", json!({"botId": &group, "text": "@reviewer@desk inspect payload"})).await;
    laptop.wait_for(&group, |e| is_final(e) && e["data"]["author"] == "reviewer@desk").await;
    laptop.wait_bot(&group, |b| b["status"] == "idle").await;

    // Inspect the exact Letter::body: remote group turns land as BotRequest notices on the group chat.
    let room_thread = format!("groupchat-{group}.{reviewer}");
    let notice =
        desk.wait_for(&room_thread, |e| e["kind"] == "notice" && e["data"]["botMessage"]["text"].is_string()).await;
    let letter_body = notice["data"]["botMessage"]["text"].as_str().unwrap();

    for expected in [
        "You are Reviewer on desk, one participant in a group chat (\"Payload Room\" — Verify wire payload hygiene)",
        "Other participants in the room:",
        "<group_chat name=\"Payload Room\" with=\"Lead\">",
        "New messages in the room (oldest first):",
        "from=\"user\">\n@reviewer@desk inspect payload\n</room_message>",
        "It's your turn, Reviewer on desk.",
    ] {
        assert!(letter_body.contains(expected), "missing {expected:?} in Letter::body: {letter_body}");
    }

    let prompt_log = std::fs::read_to_string(common::folder(&desk.home, "Reviewer").join("prompts.jsonl")).unwrap();
    for forbidden in [
        laptop.token.as_str(),
        desk.token.as_str(),
        "sk-ant-secret-e2e-test-key",
        "sk-proj-secret-e2e-test-key",
        "secret-auth-header-token",
        "relay-secret-token-should-not-leak",
        "ANTHROPIC_API_KEY",
        "OPENAI_API_KEY",
        "Authorization",
        "Bearer ",
        "CODYNC_DEVICE_CERT_KEY",
        "PRIVATE_DM_SECRET_CONTEXT",
    ] {
        assert!(
            !letter_body.contains(forbidden),
            "credential/private leak {forbidden:?} in Letter::body: {letter_body}"
        );
        assert!(
            !prompt_log.contains(forbidden),
            "credential/private leak {forbidden:?} in remote prompt: {prompt_log}"
        );
    }
}

#[tokio::test]
async fn bot_creates_and_updates_cross_machine_group_via_team_mcp_and_routes_group_turns() {
    let (desk, laptop, _reviewer, lead) = two_computers().await;
    let _b_remote = desk.bot("B").await;
    wait_agent_listed(&laptop, "desk", "b").await;

    // 1. Lead creates a cross-machine group via the built-in `team` MCP tool (`create_group`).
    let create_cmd = format!(
        "TEAM create_group {}",
        json!({
            "name": "MCP Cross Room",
            "title": "Created by Lead",
            "members": [&lead, "reviewer@desk"]
        })
    );
    laptop.call("send", json!({"botId": &lead, "text": create_cmd})).await;
    let created_reply = laptop
        .wait_for(&lead, |e| is_final(e) && e["data"]["text"].as_str().unwrap_or_default().starts_with("Done: "))
        .await;
    laptop.wait_bot(&lead, |b| b["status"] == "idle").await;

    let created_json: Value =
        serde_json::from_str(created_reply["data"]["text"].as_str().unwrap().trim_start_matches("Done: ")).unwrap();
    let group_id = created_json["id"].as_str().unwrap().to_owned();
    assert_eq!(created_json["name"], "MCP Cross Room");
    assert_eq!(created_json["title"], "Created by Lead");
    assert_eq!(created_json["members"], json!([&lead, "reviewer@desk"]));
    assert_eq!(created_json["hasRemoteMembers"], true);
    assert_eq!(created_json["alreadyExisted"], false);
    assert_eq!(created_json["memberDetails"][1]["computer"], "desk");
    assert_eq!(created_json["memberDetails"][1]["name"], "Reviewer");

    // 2. Lead verifies the group via `list_groups`.
    laptop.call("send", json!({"botId": &lead, "text": "TEAM list_groups {}"})).await;
    let list_reply = laptop
        .wait_for(&lead, |e| {
            let text = e["data"]["text"].as_str().unwrap_or_default();
            is_final(e) && text.starts_with("Done: ") && text.contains("\"groups\"") && text.contains(&group_id)
        })
        .await;
    laptop.wait_bot(&lead, |b| b["status"] == "idle").await;
    let listed: Value =
        serde_json::from_str(list_reply["data"]["text"].as_str().unwrap().trim_start_matches("Done: ")).unwrap();
    assert_eq!(listed["total"], 1);
    assert_eq!(listed["groups"][0]["id"], group_id);

    // 3. First group message routes over codync-network to reviewer@desk and delivers its reply.
    laptop.call("send", json!({"botId": &group_id, "text": "@reviewer@desk hello from mcp group"})).await;
    let reply = laptop.wait_for(&group_id, |e| is_final(e) && e["data"]["author"] == "reviewer@desk").await;
    assert_eq!(reply["data"]["text"], "reply: group");
    laptop.wait_bot(&group_id, |b| b["status"] == "idle").await;

    // 4. Reject invalid member (`assistant@cloud`) via `update_group` over MCP.
    let bad_update = format!("TEAM update_group {}", json!({"groupId": &group_id, "addMembers": ["assistant@cloud"]}));
    laptop.call("send", json!({"botId": &lead, "text": bad_update})).await;
    let refused_reply = laptop
        .wait_for(&lead, |e| is_final(e) && e["data"]["text"].as_str().unwrap_or_default().starts_with("Refused: "))
        .await;
    assert!(refused_reply["data"]["text"].as_str().unwrap().contains("cloud"), "{refused_reply}");
    laptop.wait_bot(&lead, |b| b["status"] == "idle").await;

    // 5. Update group name & swap remote member from reviewer@desk to b@desk, then verify routing.
    let update_cmd = format!(
        "TEAM update_group {}",
        json!({
            "groupId": &group_id,
            "name": "MCP Cross Room v2",
            "addMembers": ["b@desk"],
            "removeMembers": ["Reviewer@Desk"]
        })
    );
    laptop.call("send", json!({"botId": &lead, "text": update_cmd})).await;
    let updated_reply = laptop
        .wait_for(&lead, |e| {
            is_final(e)
                && e["data"]["text"].as_str().unwrap_or_default().starts_with("Done: ")
                && e["data"]["text"].as_str().unwrap_or_default().contains("MCP Cross Room v2")
        })
        .await;
    laptop.wait_bot(&lead, |b| b["status"] == "idle").await;
    let updated: Value =
        serde_json::from_str(updated_reply["data"]["text"].as_str().unwrap().trim_start_matches("Done: ")).unwrap();
    assert_eq!(updated["name"], "MCP Cross Room v2");
    assert_eq!(updated["members"], json!([&lead, "b@desk"]));

    laptop.call("send", json!({"botId": &group_id, "text": "@b@desk hello after update"})).await;
    let b_reply = laptop.wait_for(&group_id, |e| is_final(e) && e["data"]["author"] == "b@desk").await;
    assert_eq!(b_reply["data"]["text"], "reply: group");
    laptop.wait_bot(&group_id, |b| b["status"] == "idle").await;
}

#[tokio::test]
async fn bot_posts_to_cross_machine_group_via_message_group_and_wakes_remote_member() {
    let (desk, laptop, _reviewer, lead) = two_computers().await;
    let _b_remote = desk.bot("B").await;
    wait_agent_listed(&laptop, "desk", "b").await;
    let bystander = laptop.bot("Bystander").await;

    // Seed private 1-on-1 context on Lead to verify message_group never leaks it to the group.
    laptop.call("send", json!({"botId": &lead, "text": "PRIVATE_1ON1_SECRET_PAYLOAD"})).await;
    laptop.wait_for(&lead, is_final).await;
    laptop.wait_bot(&lead, |b| b["status"] == "idle").await;

    // Lead creates a cross-machine group with [Lead, reviewer@desk, b@desk].
    let create_cmd = format!(
        "TEAM create_group {}",
        json!({
            "name": "Bridge Room",
            "title": "Cross-machine bot-to-group bridge",
            "members": [&lead, "reviewer@desk", "b@desk"]
        })
    );
    laptop.call("send", json!({"botId": &lead, "text": create_cmd})).await;
    let created_reply = laptop
        .wait_for(&lead, |e| is_final(e) && e["data"]["text"].as_str().unwrap_or_default().starts_with("Done: "))
        .await;
    laptop.wait_bot(&lead, |b| b["status"] == "idle").await;
    let created_json: Value =
        serde_json::from_str(created_reply["data"]["text"].as_str().unwrap().trim_start_matches("Done: ")).unwrap();
    let group_id = created_json["id"].as_str().unwrap().to_owned();

    // Non-member non-lead bot `Bystander` is rejected.
    let unauthorized_cmd =
        format!("TEAM message_group {}", json!({"groupId": &group_id, "message": "TRIGGER_REPLY unauthorized"}));
    laptop.call("send", json!({"botId": &bystander, "text": unauthorized_cmd})).await;
    let denied_reply = laptop
        .wait_for(&bystander, |e| {
            is_final(e) && e["data"]["text"].as_str().unwrap_or_default().starts_with("Refused: ")
        })
        .await;
    assert!(denied_reply["data"]["text"].as_str().unwrap().contains("not a member"), "{denied_reply}");
    laptop.wait_bot(&bystander, |b| b["status"] == "idle").await;

    // Unknown groupId and self-mention are rejected.
    let bad_group_cmd =
        format!("TEAM message_group {}", json!({"groupId": "nonexistent-group", "message": "TRIGGER_REPLY missing"}));
    laptop.call("send", json!({"botId": &lead, "text": bad_group_cmd})).await;
    let bad_group_reply = laptop
        .wait_for(&lead, |e| is_final(e) && e["data"]["text"].as_str().unwrap_or_default().starts_with("Refused: "))
        .await;
    assert!(bad_group_reply["data"]["text"].as_str().unwrap().contains("unknown group"), "{bad_group_reply}");
    laptop.wait_bot(&lead, |b| b["status"] == "idle").await;

    let self_mention_cmd =
        format!("TEAM message_group {}", json!({"groupId": &group_id, "message": "self ping", "mentions": [&lead]}));
    laptop.call("send", json!({"botId": &lead, "text": self_mention_cmd})).await;
    let self_refused = laptop
        .wait_for(&lead, |e| {
            let text = e["data"]["text"].as_str().unwrap_or_default();
            is_final(e) && text.starts_with("Refused: ") && text.contains("cannot mention itself")
        })
        .await;
    assert!(self_refused["data"]["text"].as_str().unwrap().contains("cannot mention itself"));
    laptop.wait_bot(&lead, |b| b["status"] == "idle").await;

    // Lead posts the opening message via `message_group` targeting `reviewer@desk`.
    let msg_cmd = format!(
        "TEAM message_group {}",
        json!({
            "groupId": &group_id,
            "message": "TRIGGER_REPLY check PR #656",
            "mentions": ["reviewer@desk"]
        })
    );
    laptop.call("send", json!({"botId": &lead, "text": msg_cmd})).await;
    let posted_ack = laptop
        .wait_for(&lead, |e| {
            let text = e["data"]["text"].as_str().unwrap_or_default();
            is_final(e) && text.starts_with("Done: ") && text.contains("\"posted\"")
        })
        .await;
    laptop.wait_bot(&lead, |b| b["status"] == "idle").await;
    let posted_json: Value =
        serde_json::from_str(posted_ack["data"]["text"].as_str().unwrap().trim_start_matches("Done: ")).unwrap();
    assert_eq!(posted_json["groupId"], group_id);
    assert_eq!(posted_json["author"], lead);
    assert_eq!(posted_json["mentions"], json!(["reviewer@desk"]));
    assert_eq!(posted_json["status"], "posted");

    // Cross-machine reply from reviewer@desk lands in the group.
    let remote_reply = laptop.wait_for(&group_id, |e| is_final(e) && e["data"]["author"] == "reviewer@desk").await;
    assert_eq!(remote_reply["data"]["text"], "reply: group");
    let settled = laptop.wait_bot(&group_id, |b| b["status"] == "idle").await;
    assert_eq!(settled["lastMessage"], "Reviewer on desk: reply: group");

    // Group transcript holds Lead's post as EntryKind::Agent (`author == lead`), never impersonating User.
    let history = laptop.call("history", json!({"botId": &group_id})).await;
    let entries = history["entries"].as_array().unwrap();
    assert!(!entries.iter().any(|e| e["kind"] == "user"), "must not impersonate User: {entries:?}");
    assert!(
        entries.iter().any(|e| {
            is_final(e)
                && e["data"]["author"] == lead
                && e["data"]["text"] == "TRIGGER_REPLY check PR #656"
                && e["data"]["mentions"] == json!(["reviewer@desk"])
        }),
        "missing Lead's persisted group entry: {entries:?}"
    );

    // Reviewer saw `from="Lead">\nTRIGGER_REPLY check PR #656\n</room_message>` (never `from="user"` and never Lead's 1-on-1 secret); B stayed idle.
    let reviewer_prompts =
        std::fs::read_to_string(common::folder(&desk.home, "Reviewer").join("prompts.jsonl")).unwrap();
    let decoded_prompts = reviewer_prompts
        .lines()
        .filter_map(|line| serde_json::from_str::<String>(line).ok())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        decoded_prompts.contains("from=\"Lead\">\nTRIGGER_REPLY check PR #656\n</room_message>"),
        "{reviewer_prompts}"
    );
    assert!(!decoded_prompts.contains("from=\"user\">\nTRIGGER_REPLY"), "{reviewer_prompts}");
    assert!(!decoded_prompts.contains("PRIVATE_1ON1_SECRET_PAYLOAD"), "{reviewer_prompts}");
    assert!(!common::folder(&desk.home, "B").join("prompts.jsonl").exists(), "unmentioned b@desk should stay idle");

    // Inline `@b@desk` in `message` body without `mentions` array also wakes `b@desk`.
    let inline_cmd = format!(
        "TEAM message_group {}",
        json!({"groupId": &group_id, "message": "@b@desk TRIGGER_REPLY please verify inline mention"})
    );
    laptop.call("send", json!({"botId": &lead, "text": inline_cmd})).await;
    let b_reply = laptop.wait_for(&group_id, |e| is_final(e) && e["data"]["author"] == "b@desk").await;
    assert_eq!(b_reply["data"]["text"], "reply: group");
    laptop.wait_bot(&group_id, |b| b["status"] == "idle").await;
    let reviewer_prompts_after =
        std::fs::read_to_string(common::folder(&desk.home, "Reviewer").join("prompts.jsonl")).unwrap();
    assert_eq!(reviewer_prompts_after.lines().count(), 1, "reviewer should not be woken again");
}
