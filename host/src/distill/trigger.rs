//! Pure trigger gates, pattern fingerprinting, and task trajectory extraction.

use super::model::{
    SkipReason, StepOutcome, TaskOutcome, TraceStep, Trajectory, TriggerDecision, TriggerPolicy, TriggerReason,
};
use super::skill_dedup::tokenize;
use crate::store::{EntryKind, Store};
use anyhow::{Context, Result, anyhow, ensure};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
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

pub fn is_substantive_step(step: &TraceStep) -> bool {
    if step.outcome != StepOutcome::Succeeded || is_rollback_step(step) {
        return false;
    }
    let kind = step.tool_kind.trim().to_ascii_lowercase();
    if !kind.is_empty() && kind != "other" {
        return !READ_ONLY_KINDS.contains(&kind.as_str());
    }
    let tool = step.tool.trim().to_ascii_lowercase();
    let title = step.title.trim().to_ascii_lowercase();
    if !tool.is_empty() && READ_ONLY_TOOLS.contains(&tool.as_str()) {
        return false;
    }
    if tool.is_empty() && READ_ONLY_TOOLS.iter().any(|ro| title.starts_with(ro)) {
        return false;
    }
    true
}

/// Computes a deterministic pattern fingerprint across task intent tokens and tool sequence,
/// ignoring ephemeral numbers/UUIDs so repeated runs converge on the same key.
pub fn pattern_fingerprint(trajectory: &Trajectory) -> String {
    let text_tokens = tokenize(&format!("{} {}", trajectory.title, trajectory.brief));
    let mut tool_tokens = BTreeSet::new();
    for step in &trajectory.steps {
        let normalized = step.tool.trim().to_ascii_lowercase();
        if normalized.is_empty() {
            let kind = step.tool_kind.trim().to_ascii_lowercase();
            if !kind.is_empty() {
                tool_tokens.insert(kind);
            }
        } else {
            tool_tokens.insert(normalized);
        }
    }
    let mut hasher = Sha256::new();
    for token in text_tokens.into_iter().take(24) {
        hasher.update(token.as_bytes());
        hasher.update(b"\x1f");
    }
    hasher.update(b"\x1e");
    for tool in tool_tokens.into_iter().take(16) {
        hasher.update(tool.as_bytes());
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

/// Evaluates whether a trajectory crosses distillation gates.
///
/// Hard gates:
/// 1. Only `TaskOutcome::Done` may trigger; failed/stopped/running tasks never trigger.
/// 2. Pure Q&A with zero tool calls never triggers regardless of repetition.
/// 3. Otherwise triggers if multi-step execution, rework recovery, or pattern repeat meets `policy`.
pub fn evaluate_trigger(trajectory: &Trajectory, prior_pattern_count: u32, policy: &TriggerPolicy) -> TriggerDecision {
    let fingerprint = pattern_fingerprint(trajectory);
    let occurrences = prior_pattern_count.saturating_add(1);

    if trajectory.outcome != TaskOutcome::Done {
        return TriggerDecision {
            triggered: false,
            reasons: Vec::new(),
            skip_reason: Some(SkipReason::NotDone),
            pattern_fingerprint: fingerprint,
            pattern_occurrences: prior_pattern_count,
        };
    }

    if count_tool_steps(&trajectory.steps) == 0 {
        return TriggerDecision {
            triggered: false,
            reasons: Vec::new(),
            skip_reason: Some(SkipReason::SimpleConversation),
            pattern_fingerprint: fingerprint,
            pattern_occurrences: occurrences,
        };
    }

    let succeeded_steps =
        trajectory.steps.iter().filter(|s| s.outcome == StepOutcome::Succeeded && !is_rollback_step(s)).count();
    let substantive_steps = trajectory.steps.iter().filter(|s| is_substantive_step(s)).count();
    let rework_steps = trajectory
        .steps
        .iter()
        .filter(|s| {
            matches!(s.outcome, StepOutcome::Failed | StepOutcome::Retried | StepOutcome::RolledBack)
                || is_rollback_step(s)
        })
        .count();

    let mut reasons = Vec::new();
    if succeeded_steps >= policy.min_tool_steps && substantive_steps >= policy.min_substantive_steps {
        reasons.push(TriggerReason::MultiStepToolExecution { succeeded_steps, substantive_steps });
    }
    if rework_steps >= policy.min_rework_steps && succeeded_steps >= 2 {
        reasons.push(TriggerReason::ReworkRecovery { rework_steps, succeeded_steps });
    }
    if occurrences >= policy.min_repeat_count && succeeded_steps >= 1 {
        reasons.push(TriggerReason::RepeatedPattern { occurrences });
    }

    let triggered = !reasons.is_empty();
    TriggerDecision {
        triggered,
        reasons,
        skip_reason: (!triggered).then_some(SkipReason::BelowThreshold),
        pattern_fingerprint: fingerprint,
        pattern_occurrences: occurrences,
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
