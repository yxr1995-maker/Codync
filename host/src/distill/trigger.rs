//! Pure trigger gates, pattern fingerprinting, and task trajectory extraction.

use super::model::{
    SkipReason, StepOutcome, TaskOutcome, TraceStep, Trajectory, TriggerDecision, TriggerPolicy, TriggerReason,
};
use super::skill_dedup::tokenize;
use crate::store::{EntryKind, Store};
use anyhow::{Context, Result, anyhow, ensure};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fmt::Write as _;

const ROLLBACK_PATTERNS: [&str; 10] = [
    "git reset",
    "git checkout --",
    "git restore",
    "git revert",
    "rollback",
    "roll back",
    "revert",
    "undo",
    "回滚",
    "撤销",
];

const READ_ONLY_KINDS: [&str; 4] = ["read", "think", "search", "fetch"];
const READ_ONLY_TOOLS: [&str; 12] = [
    "read",
    "read_file",
    "view_file",
    "list_dir",
    "grep",
    "rg",
    "search",
    "find",
    "think",
    "fetch",
    "web_search",
    "status",
];

pub fn is_rollback_step(step: &TraceStep) -> bool {
    if step.is_rollback || step.outcome == StepOutcome::RolledBack {
        return true;
    }
    let hay = format!("{} {} {}", step.tool, step.title, step.input).to_ascii_lowercase();
    ROLLBACK_PATTERNS.iter().any(|pat| hay.contains(pat))
}

/// Whether the step only looked something up. What such a step carried is what it read, not what it did.
pub fn is_read_only_step(step: &TraceStep) -> bool {
    let kind = step.tool_kind.trim().to_ascii_lowercase();
    if !kind.is_empty() && kind != "other" {
        return READ_ONLY_KINDS.contains(&kind.as_str());
    }
    let tool = step.tool.trim().to_ascii_lowercase();
    let title = step.title.trim().to_ascii_lowercase();
    if !tool.is_empty() && READ_ONLY_TOOLS.contains(&tool.as_str()) {
        return true;
    }
    tool.is_empty() && READ_ONLY_TOOLS.iter().any(|ro| title.starts_with(ro))
}

pub fn is_substantive_step(step: &TraceStep) -> bool {
    step.outcome == StepOutcome::Succeeded && !is_rollback_step(step) && !is_read_only_step(step)
}

/// What kind of work a task is: the words of its title and brief, without the tools the bot used. Two tasks are
/// the same kind of work when the user asked for the same thing, whoever did it and however it was done, so the
/// tools are left out: the same report sent with `mail` one week and `sendmail` the next is one pattern. A date
/// or version written as plain numbers in the title doesn't split a pattern either ([`tokenize`] drops those).
pub fn pattern_fingerprint(trajectory: &Trajectory) -> String {
    let mut hasher = Sha256::new();
    for token in tokenize(&format!("{} {}", trajectory.title, trajectory.brief)).into_iter().take(64) {
        hasher.update(token.as_bytes());
        hasher.update(b"\x1f");
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(16);
    for byte in &digest[..8] {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

pub fn count_tool_steps(steps: &[TraceStep]) -> usize {
    steps.iter().filter(|s| !s.tool.trim().is_empty() || !s.title.trim().is_empty()).count()
}

/// Whether the task is work that could be written up as a procedure: it did something, not only read, search
/// or think. A task that only looked things up has no steps to keep, and is not one of the times its kind of
/// work succeeded ([`super::distill_trajectory`]).
pub fn did_something(trajectory: &Trajectory) -> bool {
    trajectory.steps.iter().any(is_substantive_step)
}

/// A decision not to offer the work: why, and how many times it succeeded.
fn skipped(fingerprint: &str, skip_reason: SkipReason, successes: u32) -> TriggerDecision {
    TriggerDecision {
        triggered: false,
        reasons: Vec::new(),
        skip_reason: Some(skip_reason),
        pattern_fingerprint: fingerprint.to_owned(),
        pattern_occurrences: successes,
    }
}

/// Whether work of this kind is offered: it succeeded, it did something, and it is at least the
/// `minRepeatCount`th time it succeeded.
///
/// Work that failed, was stopped or is still running is never offered, and never counts as one of the times.
/// A task that only read, searched or thought is not offered either, however often it happens: there is no
/// procedure in it to keep.
pub fn evaluate_trigger(trajectory: &Trajectory, prior_successes: u32, policy: &TriggerPolicy) -> TriggerDecision {
    let fingerprint = pattern_fingerprint(trajectory);

    if trajectory.outcome != TaskOutcome::Done {
        return skipped(&fingerprint, SkipReason::NotDone, prior_successes);
    }
    if count_tool_steps(&trajectory.steps) == 0 {
        return skipped(&fingerprint, SkipReason::SimpleConversation, prior_successes);
    }
    if !did_something(trajectory) {
        return skipped(&fingerprint, SkipReason::NothingToKeep, prior_successes);
    }
    let successes = prior_successes.saturating_add(1);
    if successes < policy.min_repeat_count() {
        return skipped(&fingerprint, SkipReason::BelowThreshold, successes);
    }
    TriggerDecision {
        triggered: true,
        reasons: vec![TriggerReason::RepeatedPattern { occurrences: successes }],
        skip_reason: None,
        pattern_fingerprint: fingerprint,
        pattern_occurrences: successes,
    }
}

/// Extracts a task trajectory from `work.<bot_id>` and its transcript entries (`Store::history`).
pub fn extract_task_trajectory(store: &Store, bot_id: &str, task_id: &str) -> Result<Trajectory> {
    let bot_id = bot_id.trim();
    let task_id = task_id.trim();
    ensure!(!bot_id.is_empty() && !bot_id.contains(['/', '\\', '\0']) && !bot_id.contains(".."), "invalid `botId`");
    ensure!(!task_id.is_empty() && !task_id.contains(['/', '\\', '\0']) && !task_id.contains(".."), "invalid `taskId`");

    let raw_tasks = store
        .kv_read(&format!("work.{bot_id}"))?
        .ok_or_else(|| anyhow!("no work items recorded for bot `{bot_id}`"))?;
    let tasks: Vec<Value> = serde_json::from_str(&raw_tasks).context("parsing bot work list")?;
    let task = tasks
        .into_iter()
        .find(|item| item["id"].as_str() == Some(task_id))
        .ok_or_else(|| anyhow!("task `{task_id}` not found on bot `{bot_id}`"))?;

    let outcome = match task["status"].as_str().unwrap_or("") {
        "done" => TaskOutcome::Done,
        "failed" => TaskOutcome::Failed,
        "stopped" => TaskOutcome::Stopped,
        _ => TaskOutcome::Running,
    };
    let title = task["title"].as_str().unwrap_or("").to_owned();
    let brief = task["brief"].as_str().unwrap_or("").to_owned();
    let result = task["result"].as_str().unwrap_or("").to_owned();
    let transcript_id = task["thread"].as_str().filter(|s| !s.is_empty()).unwrap_or(bot_id);

    let entries = store.history(transcript_id, i64::MAX, 500)?;
    let mut steps = Vec::new();
    for (idx, entry) in entries.into_iter().enumerate() {
        if entry.kind != EntryKind::Tool.as_str() {
            continue;
        }
        let step_id = entry.data["toolCallId"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map_or_else(|| format!("step_{}", idx + 1), str::to_owned);
        let title_text = entry.data["title"].as_str().unwrap_or("").to_owned();
        let tool_kind = entry.data["toolKind"].as_str().unwrap_or("other").to_owned();
        let tool_name = entry.data["name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| (!tool_kind.is_empty() && tool_kind != "other").then_some(tool_kind.as_str()))
            .unwrap_or(&title_text)
            .to_owned();
        let status = entry.data["status"].as_str().unwrap_or("done").to_ascii_lowercase();
        let step_outcome = match status.as_str() {
            "failed" | "error" => StepOutcome::Failed,
            "retried" | "retry" => StepOutcome::Retried,
            "rolledback" | "rolled_back" | "reverted" => StepOutcome::RolledBack,
            "skipped" | "cancelled" | "canceled" => StepOutcome::Skipped,
            _ => StepOutcome::Succeeded,
        };
        let input = extract_step_input(&entry.data);
        let output = entry.data["output"].as_str().unwrap_or("").to_owned();
        let step_bot = entry.data["botId"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        let mut step = TraceStep {
            id: step_id,
            bot_id: step_bot,
            tool: tool_name,
            tool_kind,
            title: title_text,
            input,
            output,
            outcome: step_outcome,
            is_rollback: false,
            attempt_group: entry.data["attemptGroup"].as_str().map(str::to_owned),
        };
        step.is_rollback = is_rollback_step(&step);
        steps.push(step);
    }

    Ok(Trajectory {
        task_id: task_id.to_owned(),
        bot_id: bot_id.to_owned(),
        title,
        brief,
        result,
        outcome,
        steps,
        tags: Vec::new(),
    })
}

fn extract_step_input(data: &Value) -> String {
    if let Some(s) = data["input"].as_str() {
        return s.to_owned();
    }
    if !data["input"].is_null() {
        return data["input"].to_string();
    }
    if let Some(cmd) = data["command"].as_str() {
        return cmd.to_owned();
    }
    if let Some(locs) = data["locations"].as_array() {
        let paths: Vec<&str> = locs.iter().filter_map(|v| v["path"].as_str().or_else(|| v.as_str())).collect();
        if !paths.is_empty() {
            return paths.join(", ");
        }
    }
    String::new()
}
