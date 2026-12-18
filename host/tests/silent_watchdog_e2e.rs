//! Real-host regression tests for the two-stage silent-progress watchdog.
//!
//! Each test starts its own host and passes short timeouts as environment
//! variables to that child process. Tests never call `set_var` in the test
//! process, so Cargo's parallel runner cannot race them.

#![cfg(unix)]

use common::host::Host;
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::time::{Duration, Instant};

struct WatchdogHost {
    inner: Host,
}

fn strip_ansi(input: &str) -> String {
    let mut clean = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\x1b' {
            clean.push(ch);
            continue;
        }
        match chars.next() {
            Some('[') => {
                for end in chars.by_ref() {
                    if ('@'..='~').contains(&end) {
                        break;
                    }
                }
            }
            Some(']') => {
                while let Some(end) = chars.next() {
                    if end == '\x07' {
                        break;
                    }
                    if end == '\x1b' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            Some(_) | None => {}
        }
    }
    clean
}

impl WatchdogHost {
    async fn start(turn_secs: u64, tool_secs: u64) -> Self {
        let turn = turn_secs.to_string();
        let tool = tool_secs.to_string();
        let env = [
            ("CODYNC_TURN_SILENT_SECS", OsStr::new(&turn)),
            ("CODYNC_TOOL_SILENT_SECS", OsStr::new(&tool)),
            ("NO_COLOR", OsStr::new("1")),
        ];
        Self { inner: Host::start_with(&env).await }
    }

    async fn bot(&self, name: &str, mode: &str, seconds: u64) -> String {
        let command = common::fixture_command("silent_watchdog_agent.py", &format!("{mode} {seconds}"));
        let created = self
            .inner
            .call(
                "createBot",
                json!({"name": name, "backend": "custom", "command": command, "connectors": [], "notify": false}),
            )
            .await;
        created["bot"]["id"].as_str().expect("createBot answers with an id").to_owned()
    }

    async fn history(&self, bot: &str) -> Vec<Value> {
        self.inner.call("history", json!({"botId": bot})).await["entries"]
            .as_array()
            .expect("history lists entries")
            .clone()
    }

    async fn wait_for(&self, bot: &str, what: &str, found: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(entry) = self.history(bot).await.into_iter().rev().find(&found) {
                return entry;
            }
            assert!(Instant::now() < deadline, "no {what} in history: {:?}", self.history(bot).await);
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn wait_terminal(&self, bot: &str, may_be_gone: bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let snapshot = self.inner.snapshot().await;
            let status = snapshot["bots"]
                .as_array()
                .expect("bots is a list")
                .iter()
                .find(|candidate| candidate["id"] == bot)
                .and_then(|candidate| candidate["status"].as_str());
            if matches!(status, Some("idle" | "failed")) || (may_be_gone && status.is_none()) {
                return;
            }
            assert!(Instant::now() < deadline, "the bot never became idle: {snapshot}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

fn says(text: &str) -> impl Fn(&Value) -> bool + '_ {
    move |entry| entry["kind"] == "agent" && entry["data"]["text"].as_str() == Some(text)
}

fn says_containing(text: &'static str) -> impl Fn(&Value) -> bool + 'static {
    move |entry| entry["kind"] == "agent" && entry["data"]["text"].as_str().is_some_and(|value| value.contains(text))
}

fn stopped_notice(entry: &Value) -> bool {
    entry["kind"] == "notice" && entry["data"]["text"].as_str() == Some("Stopped.")
}

fn error_notice(entry: &Value) -> bool {
    entry["kind"] == "notice" && entry["data"]["style"] == "error"
}

fn timeout_notice(entry: &Value) -> bool {
    error_notice(entry)
        && entry["data"]["text"].as_str().is_some_and(|text| text.contains("timed out"))
        && entry["data"]["stopReason"] == "error"
}

impl WatchdogHost {
    async fn thread_of(&self, bot: &str, task: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let snapshot = self.inner.snapshot().await;
            let work = common::bot(&snapshot, bot)["work"].as_array().expect("the bot lists its work");
            if let Some(thread) = work.iter().find(|item| item["id"] == task).and_then(|item| item["thread"].as_str()) {
                return thread.to_owned();
            }
            assert!(Instant::now() < deadline, "{task} never named its thread: {work:?}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    fn host_log_line(&self, thread: &str, mode: &str) -> Option<String> {
        let log = strip_ansi(&std::fs::read_to_string(self.inner.home.join("host.log")).unwrap_or_default());
        log.lines()
            .find(|line| {
                line.contains("thread agent turn began")
                    && line.contains(&format!("bot_id={thread}"))
                    && line.contains("task_id=turn-1")
                    && (line.contains(&format!("mode={mode}")) || line.contains(&format!("mode=\"{mode}\"")))
            })
            .map(str::to_owned)
    }

    fn host_prompt_ended(&self, thread: &str) -> bool {
        let log = strip_ansi(&std::fs::read_to_string(self.inner.home.join("host.log")).unwrap_or_default());
        log.lines().any(|line| line.contains("thread prompt turn ended") && line.contains(&format!("bot_id={thread}")))
    }

    async fn wait_host_prompt_end(&self, thread: &str) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if self.host_prompt_ended(thread) {
                return;
            }
            assert!(Instant::now() < deadline, "the host never ended {thread}'s initial prompt turn");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn assert_host_agent_turn(&self, thread: &str, mode: &str) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(line) = self.host_log_line(thread, mode) {
                eprintln!("Host evidence: {line}");
                return;
            }
            if Instant::now() >= deadline {
                let log = std::fs::read_to_string(self.inner.home.join("host.log")).unwrap_or_default();
                let lines: Vec<_> = log
                    .lines()
                    .filter(|line| {
                        line.contains("thread agent turn began") || line.contains("thread prompt turn ended")
                    })
                    .collect();
                panic!("the host never logged AgentTurn::{mode} for {thread}: {lines:#?}");
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn assert_thread_agent_turn(&self, bot: &str, thread: &str, mode: &str) {
        // Only a thread asks its ACP agent for `asyncTasks`; this chat stays an ordinary one.
        let init = self.inner.log(bot, "initialize.jsonl");
        assert!(
            init.iter().any(|entry| entry["asyncTasks"] == true),
            "{mode}: the thread's ACP session must ask for background tasks: {init:?}"
        );
        // The report `TaskChange::Started(TaskKind::Turn)` is what sets `Actor::agent_turn =
        // Some(AgentTurn::Own | Joined)` in `background_tasks.rs`.
        let prompt_session = self
            .inner
            .log(bot, "prompts.jsonl")
            .iter()
            .find(|entry| entry["session"] != Value::Null)
            .and_then(|entry| entry["session"].as_str())
            .expect("the thread got a prompt")
            .to_owned();
        let events_log = self.inner.log(bot, "agent_turn_events.jsonl");
        assert!(
            events_log.iter().any(|entry| { entry["session"] == prompt_session && entry["taskType"] == "turn" }),
            "{mode}: the thread's ACP session must report TaskKind::Turn to enter agent_turn: {events_log:?}"
        );
        let turn_modes = self.inner.log(bot, "turn_mode.jsonl");
        let thread_turn_modes = self.inner.log(thread, "turn_mode.jsonl");
        let expected = if mode == "own-turn" { "Own" } else { "Joined" };
        assert!(
            turn_modes.iter().any(|entry| entry["mode"] == expected)
                || thread_turn_modes.iter().any(|entry| entry["mode"] == expected),
            "{mode}: the fixture must enter AgentTurn::{expected}: bot={turn_modes:?} thread={thread_turn_modes:?}"
        );
        self.assert_host_agent_turn(thread, if expected == "Own" { "own" } else { "joined" }).await;
        let history = self.history(thread).await;
        assert!(
            history.iter().any(says_containing("Partial own turn")),
            "{mode}: the thread's self-turn text must be in its own transcript: {history:?}"
        );
    }
}

#[tokio::test]
async fn a_partial_reply_that_goes_silent_times_out_instead_of_staying_working() {
    if common::python_missing() {
        return;
    }
    let host = WatchdogHost::start(2, 20).await;
    let bot = host.bot("Silent", "silent", 3).await;
    let started = Instant::now();
    host.inner.call("send", json!({"botId": bot, "text": "go"})).await;

    host.wait_for(&bot, "a timeout notice", timeout_notice).await;
    host.wait_terminal(&bot, false).await;
    assert!(started.elapsed() < Duration::from_secs(15), "the silent turn did not converge promptly");
    let history = host.history(&bot).await;
    assert!(!history.iter().any(stopped_notice), "a timeout must not be reported as a user stop: {history:?}");
    let snapshot = host.inner.snapshot().await;
    let resting = common::bot(&snapshot, &bot)["resting"].as_array().expect("resting agents are listed");
    assert!(
        resting.iter().any(|r| r["reason"] == "notStarting"),
        "Timeout must map to NotStarting and trigger fallback: {resting:?}"
    );
    let log = std::fs::read_to_string(host.inner.home.join("host.log")).expect("the host logs to its home");
    assert!(log.contains("turn exceeded silent progress deadline"), "the watchdog must record the timeout: {log}");
}

#[tokio::test]
async fn a_usage_update_keeps_a_working_turn_alive() {
    if common::python_missing() {
        return;
    }
    let host = WatchdogHost::start(2, 20).await;
    let bot = host.bot("Usage", "usage-heartbeat", 5).await;
    host.inner.call("send", json!({"botId": bot, "text": "go"})).await;

    host.wait_for(&bot, "the reply after repeated usage updates", |entry| {
        entry["kind"] == "agent" && entry["data"]["final"] == true
    })
    .await;
    host.wait_terminal(&bot, false).await;
    let history = host.history(&bot).await;
    assert!(!history.iter().any(error_notice), "an active turn must not time out: {history:?}");
    let log = std::fs::read_to_string(host.inner.home.join("host.log")).expect("the host logs to its home");
    assert!(
        !log.contains("turn exceeded silent progress deadline"),
        "usage updates must keep the watchdog alive: {log}"
    );
}

#[tokio::test]
async fn background_task_updates_do_not_hold_the_turns_watchdog_open() {
    if common::python_missing() {
        return;
    }
    let host = WatchdogHost::start(2, 20).await;
    let bot = host.bot("Background task", "background-heartbeat", 4).await;
    host.inner.call("send", json!({"botId": bot, "text": "go"})).await;

    host.wait_for(&bot, "the partial reply before background work", says("Part way")).await;
    host.wait_for(&bot, "the watchdog timeout after background work", timeout_notice).await;
    host.wait_terminal(&bot, true).await;
    let history = host.history(&bot).await;
    assert!(
        history.iter().any(timeout_notice),
        "background work must not keep an otherwise silent turn alive: {history:?}"
    );
    let log = std::fs::read_to_string(host.inner.home.join("host.log")).expect("the host logs to its home");
    assert!(log.contains("turn exceeded silent progress deadline"), "the watchdog must stop the silent turn: {log}");
}

#[tokio::test]
async fn an_explicit_user_stop_is_still_reported_as_stopped() {
    if common::python_missing() {
        return;
    }
    let host = WatchdogHost::start(2, 20).await;
    let bot = host.bot("Stop", "silent", 0).await;
    host.inner.call("send", json!({"botId": bot, "text": "go"})).await;
    host.wait_for(&bot, "the partial reply", says("Part way")).await;
    host.inner.call("stop", json!({"botId": bot})).await;
    host.wait_for(&bot, "the user stop notice", stopped_notice).await;
    host.wait_terminal(&bot, false).await;
}

#[tokio::test]
async fn an_active_tool_keeps_its_longer_deadline_and_a_stuck_tool_times_out() {
    if common::python_missing() {
        return;
    }
    let host = WatchdogHost::start(2, 10).await;
    let bot = host.bot("Tool", "tool", 3).await;
    host.inner.call("send", json!({"botId": bot, "text": "go"})).await;
    host.wait_for(&bot, "the tool's reply", says("Done")).await;
    host.wait_terminal(&bot, false).await;

    let stuck =
        Host::start_with(&[("CODYNC_TURN_SILENT_SECS", OsStr::new("2")), ("CODYNC_TOOL_SILENT_SECS", OsStr::new("2"))])
            .await;
    let command = common::fixture_command("silent_watchdog_agent.py", "tool-stuck 0");
    let created = stuck
        .call(
            "createBot",
            json!({"name": "Stuck", "backend": "custom", "command": command, "connectors": [], "notify": false}),
        )
        .await;
    let bot = created["bot"]["id"].as_str().expect("createBot answers with an id").to_owned();
    stuck.call("send", json!({"botId": bot, "text": "go"})).await;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let history = stuck.call("history", json!({"botId": bot})).await;
        let entries = history["entries"].as_array().expect("history lists entries");
        if entries.iter().any(timeout_notice) {
            break;
        }
        assert!(Instant::now() < deadline, "the stuck tool never timed out: {history}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn an_unanswered_card_holds_the_deadline_until_the_user_answers() {
    if common::python_missing() {
        return;
    }
    for (name, mode) in [("Permission", "permission")] {
        let host = WatchdogHost::start(1, 1).await;
        let bot = host.bot(name, mode, 0).await;
        host.inner.call("send", json!({"botId": bot, "text": "go"})).await;
        let card = host
            .wait_for(&bot, "an unanswered card", |e| {
                e["data"]["status"] == "pending" && (e["kind"] == "permission" || e["data"]["decision"] == true)
            })
            .await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        let history = host.history(&bot).await;
        assert!(!history.iter().any(error_notice), "{name} must hold the watchdog while it waits: {history:?}");
        let method = "respondPermission";
        let key = "optionId";
        let option = "allow";
        host.inner.call(method, json!({"entryId": card["id"], key: option})).await;
        host.wait_for(&bot, "the answer's reply", |e| {
            e["kind"] == "agent"
                && e["data"]["final"] == true
                && e["data"]["text"].as_str().is_some_and(|t| t.starts_with("Approved") || t.starts_with("Chosen"))
        })
        .await;
        host.wait_terminal(&bot, false).await;
    }
}

#[tokio::test]
async fn an_unanswered_decision_card_holds_the_deadline_until_the_user_chooses() {
    if common::python_missing() {
        return;
    }
    let host = WatchdogHost::start(1, 1).await;
    let command = common::fixture_command("team_agent.py", "");
    let created = host
        .inner
        .call(
            "createBot",
            json!({"name": "Decision", "backend": "custom", "command": command, "connectors": [], "notify": false}),
        )
        .await;
    let bot = created["bot"]["id"].as_str().expect("createBot answers with an id").to_owned();
    host.inner.call("send", json!({"botId": bot, "text": "ASK Which way?|One|Two"})).await;
    let card = host
        .wait_for(&bot, "an unanswered decision card", |e| {
            e["kind"] == "notice" && e["data"]["decision"] == true && e["data"]["status"] == "pending"
        })
        .await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let history = host.history(&bot).await;
    assert!(!history.iter().any(error_notice), "a decision card must hold the watchdog while it waits: {history:?}");
    host.inner.call("respondDecision", json!({"entryId": card["id"], "option": "Two"})).await;
    host.wait_for(&bot, "the decision's reply", |e| {
        e["kind"] == "agent"
            && e["data"]["final"] == true
            && e["data"]["text"].as_str().is_some_and(|text| text.starts_with("Asked: "))
    })
    .await;
    host.wait_terminal(&bot, false).await;
}

#[tokio::test]
async fn an_agent_turn_the_thread_began_still_times_out_after_a_partial_reply() {
    if common::python_missing() {
        return;
    }
    for mode in ["own-turn", "joined-turn"] {
        let host = WatchdogHost::start(2, 20).await;
        let bot = host.bot(mode, mode, 12).await;
        let started = host.inner.call("startThread", json!({"botId": bot, "text": "go"})).await;
        let task = started["taskId"].as_str().expect("startThread answers with a task id").to_owned();
        let thread = host.thread_of(&bot, &task).await;
        if mode == "own-turn" {
            host.wait_for(&thread, "the initial prompt's final reply", |entry| {
                entry["kind"] == "agent"
                    && entry["data"]["final"] == true
                    && entry["data"]["text"].as_str().is_some_and(|text| text.contains("Prompt done"))
            })
            .await;
            host.wait_host_prompt_end(&thread).await;
            let snapshot = host.inner.snapshot().await;
            let work = common::bot(&snapshot, &bot)["work"].as_array().expect("the bot lists its work");
            assert!(
                work.iter().any(|item| {
                    item["id"].as_str() == Some(task.as_str())
                        && item["background"]
                            .as_array()
                            .is_some_and(|background| background.iter().any(|task| task["id"] == "work-1"))
                }),
                "{mode}: the initial prompt must leave Host-visible background work: {work:?}"
            );
            eprintln!("{mode}: Host ended the prompt turn; background keeps the thread alive");
            std::fs::write(host.inner.workspace(&bot).join("release-own-turn"), "").expect("release the own turn");
        }
        if mode == "joined-turn" {
            eprintln!("{mode}: joined turn begins before the initial prompt ends");
        }
        host.wait_for(&thread, "the agent turn's partial text", says_containing("Partial own turn")).await;
        if mode == "joined-turn" {
            assert!(!host.host_prompt_ended(&thread), "a Joined turn must begin before the initial prompt ends");
        }
        host.assert_thread_agent_turn(&bot, &thread, mode).await;
        host.wait_for(&thread, "the agent turn's timeout", timeout_notice).await;
        host.wait_terminal(&thread, true).await;
        let history = host.history(&thread).await;
        assert!(history.iter().any(timeout_notice), "{mode} must time out instead of deadlocking: {history:?}");
        assert!(!history.iter().any(stopped_notice), "{mode} must not report a timeout as a user stop: {history:?}");
    }
}
