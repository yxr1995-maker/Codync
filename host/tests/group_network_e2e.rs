//! Two real hosts on this machine in one network: a group on one computer includes bots on the
//! other, routes direct `@name` / `@name@computer` mentions and round-2 handoffs over the wire,
//! surfaces denials/cancellations as room notices, and aborts cleanly on Stop.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use serde_json::{Value, json};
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
        let home = std::env::temp_dir().join(format!("codync-group-net-e2e-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&home).unwrap();
        let (child, base) = common::serve(&home).await;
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
    let (desk, laptop) = (Host::start().await, Host::start().await);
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
            if log.contains("Lead: @b over to you") {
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
    let working = laptop.wait_bot(&group, |b| b["status"] == "working").await;
    assert!(working["activity"].as_str().unwrap_or_default().contains("Reviewer on desk"), "{working}");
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

    // Peer cancellation via stopWork while waiting on a permission posts an error notice and settles.
    let allow = json!({"rules": [{"fromComputer": "*", "fromAgent": "*", "toAgent": "*", "access": "allow"}]});
    desk.call("setNetworkRules", allow).await;
    laptop.call("send", json!({"botId": &group, "text": "@reviewer@desk PERMISSION edit"})).await;
    desk.wait_for(&reviewer, |e| e["kind"] == "permission" && e["data"]["status"] == "pending").await;
    desk.call("stopWork", json!({"botId": &reviewer})).await;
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
