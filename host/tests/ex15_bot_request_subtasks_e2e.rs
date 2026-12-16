//! End-to-end integration tests for EX-15: `BotRequest` waiting for derived `add_task` subtasks.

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
        let home = std::env::temp_dir().join(format!("codync-ex15-e2e-{}", uuid::Uuid::new_v4()));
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
async fn request_waits_for_derived_subtask_and_aggregates_reply_under_single_thread() {
    if common::python_missing() {
        return;
    }
    let host = Host::start().await;
    let sender = host.bot("lead", 2).await;
    // maxThreads=1 proves the request's primary turn frees its seat cleanly while parking BotReply.
    let receiver = host.bot("worker", 1).await;
    let gate = host.home.join("gate-single");

    host.call("send", json!({"botId": sender, "text": format!("DELEGATE {receiver} EX15_SINGLE {}", gate.display())}))
        .await;
    host.wait_for(&sender, |e| {
        e["kind"] == "agent" && e["data"]["final"] == true && e["data"]["text"] == "Message queued"
    })
    .await;

    // Wait until the derived subtask "Inspect auth module" is actively running on worker.
    host.wait_until("child subtask working on worker", |sync| {
        sync["bots"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|b| b["id"] == receiver.as_str())
            .and_then(|b| b["work"].as_array())
            .is_some_and(|work| work.iter().any(|t| t["title"] == "Inspect auth module" && t["status"] == "working"))
    })
    .await;

    // While child runs, Bot A must NOT have received a completed notice or BotReply yet.
    tokio::time::sleep(Duration::from_millis(400)).await;
    let sender_mid = host.call("history", json!({"botId": sender})).await;
    assert_eq!(finals(&sender_mid), ["Message queued"], "Bot A must not receive premature final reply: {sender_mid}");
    let notice_mid = sender_mid["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["data"]["delegationId"].is_string())
        .expect("exchange notice");
    assert_ne!(notice_mid["data"]["status"], "completed", "notice must still be pending: {notice_mid}");

    // Unblock child subtask -> parent request aggregates primary summary + subtask output.
    std::fs::write(&gate, "go").unwrap();
    let relayed = host
        .wait_for(&sender, |e| {
            e["kind"] == "agent" && e["data"]["final"] == true && e["data"]["text"] != "Message queued"
        })
        .await;
    let text = relayed["data"]["text"].as_str().unwrap();
    assert!(text.contains("Delegated auth inspection to subtask."), "missing main summary: {text}");
    assert!(text.contains("[Subtask results]"), "missing aggregation header: {text}");
    assert!(text.contains("Inspect auth module"), "missing child title: {text}");
    assert!(text.contains("[done]"), "missing done status: {text}");
    assert!(text.contains("SUBTASK_DONE_42"), "missing subtask result: {text}");

    // Ensure child report did not leak into worker's user chat.
    let worker_history = host.call("history", json!({"botId": receiver})).await;
    assert_eq!(finals(&worker_history), Vec::<&str>::new(), "subtask report must not leak into worker chat");
}

#[tokio::test]
async fn request_aggregates_multiple_subtasks_including_failed_ones() {
    if common::python_missing() {
        return;
    }
    let host = Host::start().await;
    let sender = host.bot("lead", 2).await;
    let receiver = host.bot("worker", 2).await;
    let gate = host.home.join("gate-multi");

    host.call("send", json!({"botId": sender, "text": format!("DELEGATE {receiver} EX15_MULTI {}", gate.display())}))
        .await;

    host.wait_until("both subtasks queued/working", |sync| {
        sync["bots"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|b| b["id"] == receiver.as_str())
            .and_then(|b| b["work"].as_array())
            .is_some_and(|work| {
                let p1 = work.iter().any(|t| t["title"] == "Part One Check");
                let p2 = work.iter().any(|t| t["title"] == "Part Two Check");
                p1 && p2
            })
    })
    .await;

    std::fs::write(&gate, "go").unwrap();
    let relayed = host
        .wait_for(&sender, |e| {
            e["kind"] == "agent" && e["data"]["final"] == true && e["data"]["text"] != "Message queued"
        })
        .await;
    let text = relayed["data"]["text"].as_str().unwrap();
    assert!(text.contains("Dispatched two subtasks."), "{text}");
    assert!(text.contains("Part One Check") && text.contains("[done]") && text.contains("PART_ONE_OK"), "{text}");
    assert!(
        text.contains("Part Two Check") && text.contains("[failed]") && text.contains("subtask_two_exploded"),
        "{text}"
    );
}

#[tokio::test]
async fn stopping_parked_request_cascade_stops_derived_subtasks() {
    if common::python_missing() {
        return;
    }
    let host = Host::start().await;
    let sender = host.bot("lead", 2).await;
    let receiver = host.bot("worker", 1).await;
    let gate = host.home.join("gate-cancel");

    host.call(
        "send",
        json!({"botId": sender, "text": format!("DELEGATE {receiver} EX15_CANCEL_WAIT {}", gate.display())}),
    )
    .await;

    // Wait for child task to start working while parent request is parked.
    host.wait_until("cancellable child working", |sync| {
        sync["bots"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|b| b["id"] == receiver.as_str())
            .and_then(|b| b["work"].as_array())
            .is_some_and(|work| work.iter().any(|t| t["title"] == "Cancellable Child" && t["status"] == "working"))
    })
    .await;

    // Stop all work on worker -> must cancel parked request AND cascade-stop the running child task.
    host.call("stopWork", json!({"botId": receiver})).await;

    host.wait_until("child stopped and notice cancelled", |sync| {
        let child_stopped = sync["bots"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|b| b["id"] == receiver.as_str())
            .and_then(|b| b["work"].as_array())
            .is_some_and(|work| work.iter().any(|t| t["title"] == "Cancellable Child" && t["status"] == "stopped"));
        let notice_cancelled = sync["entries"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|e| e["data"]["delegationId"].is_string())
            .all(|e| e["data"]["status"] == "cancelled");
        let idle = sync["bots"].as_array().into_iter().flatten().all(|b| b["status"] == "idle");
        child_stopped && notice_cancelled && idle
    })
    .await;

    let sender_reply = host
        .wait_for(&sender, |e| {
            e["kind"] == "agent" && e["data"]["final"] == true && e["data"]["text"] != "Message queued"
        })
        .await;
    assert!(sender_reply["data"]["text"].as_str().unwrap().contains("couldn't finish"));
}

#[tokio::test]
async fn ordinary_bot_request_without_subtasks_keeps_exact_plain_reply() {
    if common::python_missing() {
        return;
    }
    let host = Host::start().await;
    let sender = host.bot("lead", 2).await;
    let receiver = host.bot("worker", 1).await;

    host.call("send", json!({"botId": sender, "text": format!("DELEGATE {receiver} PLAIN_HELLO")})).await;
    let relayed = host
        .wait_for(&sender, |e| {
            e["kind"] == "agent" && e["data"]["final"] == true && e["data"]["text"] != "Message queued"
        })
        .await;
    let text = relayed["data"]["text"].as_str().unwrap();
    assert_eq!(text, "Relayed:\nPlain direct reply: PLAIN_HELLO");
    assert!(!text.contains("[Subtask results]"));
}

#[tokio::test]
async fn request_thread_tools_list_exposes_add_task_while_normal_subtask_thread_hides_it() {
    if common::python_missing() {
        return;
    }
    let host = Host::start().await;
    let sender = host.bot("lead", 2).await;
    let receiver = host.bot("worker", 1).await;
    let gate = host.home.join("gate-tools-list");

    host.call(
        "send",
        json!({"botId": sender, "text": format!("DELEGATE {receiver} EX15_CHECK_TOOLS {}", gate.display())}),
    )
    .await;

    host.wait_until("child subtask verifies tools/list hides add_task", |sync| {
        sync["bots"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|b| b["id"] == receiver.as_str())
            .and_then(|b| b["work"].as_array())
            .is_some_and(|work| work.iter().any(|t| t["title"] == "Verify child tools" && t["status"] == "working"))
    })
    .await;

    std::fs::write(&gate, "go").unwrap();
    let relayed = host
        .wait_for(&sender, |e| {
            e["kind"] == "agent" && e["data"]["final"] == true && e["data"]["text"] != "Message queued"
        })
        .await;
    let text = relayed["data"]["text"].as_str().unwrap();
    assert!(text.contains("Request thread listed add_task."), "{text}");
    assert!(text.contains("Verify child tools"), "{text}");
    assert!(text.contains("CHILD_TOOLS_VERIFIED"), "{text}");
}
