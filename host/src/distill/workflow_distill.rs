//! Workflow drafts: the task as the user asked for it, run as one step on the bot that did it, with a single
//! approval in front when the work reaches outside the project. The tool calls the bot happened to make are not
//! replayed.

use super::model::{
    ApprovalCheckpoint, ApprovalPolicy, ApprovalRule, DraftStatus, PruneStats, StepOutcome, TraceStep, Trajectory,
    TriggerDecision, WorkflowDraft,
};
use super::redact::{redact_trajectory, sanitize_markdown, sanitize_single_line, validate_node_id};
use super::trigger::{is_read_only_step, is_rollback_step, is_substantive_step};
use crate::store::{Store, is_side_id};
use crate::workflows::{BotState, Edge, Graph, Node, NodeKind, Point, PortType, field_str};
use anyhow::{Result, bail};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

/// The kinds of work a draft should not run unwatched: something leaves the project (a message, a request, a
/// push, a deploy), or something is hard to take back (a deletion, a production change). `tool_patterns` name a
/// tool or the program a step ran (`./deploy.sh` is `deploy`); `text_patterns` are phrases in a command.
pub fn default_approval_rules() -> Vec<ApprovalRule> {
    vec![
        ApprovalRule {
            id: "messaging".into(),
            category: "external_messaging".into(),
            label: "External message or email".into(),
            tool_patterns: vec![
                "send_email".into(),
                "send_mail".into(),
                "email".into(),
                "slack_post".into(),
                "send_message".into(),
                "discord_send".into(),
                "lark_send".into(),
                "notify_external".into(),
                "webhook_post".into(),
                "mail".into(),
                "mailx".into(),
                "sendmail".into(),
                "curl".into(),
                "wget".into(),
                "ssh".into(),
            ],
            text_patterns: vec![
                "send email".into(),
                "post to slack".into(),
                "send_mail".into(),
                "gh pr comment".into(),
                "gh issue comment".into(),
                "发邮件".into(),
                "发送邮件".into(),
                "群发".into(),
            ],
        },
        ApprovalRule {
            id: "destructive_fs".into(),
            category: "destructive_filesystem".into(),
            label: "File deletion or destructive write".into(),
            tool_patterns: vec![
                "delete_file".into(),
                "remove_file".into(),
                "rm".into(),
                "unlink".into(),
                "truncate".into(),
                "shred".into(),
            ],
            text_patterns: vec![
                "rm -rf".into(),
                "rm -r ".into(),
                "unlink ".into(),
                "delete_file".into(),
                "drop table".into(),
                "drop database".into(),
                "git clean -".into(),
                "删文件".into(),
                "删除文件".into(),
            ],
        },
        ApprovalRule {
            id: "git_remote".into(),
            category: "git_remote_mutation".into(),
            label: "Git push or remote release".into(),
            tool_patterns: vec![
                "git_push".into(),
                "publish_release".into(),
                "npm_publish".into(),
                "git push".into(),
                "npm publish".into(),
                "cargo publish".into(),
                "gh pr merge".into(),
            ],
            text_patterns: vec![
                "git push".into(),
                "gh pr merge".into(),
                "cargo publish".into(),
                "npm publish".into(),
                "推送远端".into(),
            ],
        },
        ApprovalRule {
            id: "deployment".into(),
            category: "deployment".into(),
            label: "Deployment or service mutation".into(),
            tool_patterns: vec![
                "deploy".into(),
                "部署".into(),
                "kubectl".into(),
                "terraform".into(),
                "helm".into(),
                "ansible-playbook".into(),
            ],
            text_patterns: vec![
                "npm run deploy".into(),
                "yarn deploy".into(),
                "pnpm deploy".into(),
                "kubectl apply".into(),
                "kubectl delete".into(),
                "terraform apply".into(),
                "docker push".into(),
                "systemctl restart".into(),
                "发布上线".into(),
            ],
        },
        ApprovalRule {
            id: "production_config".into(),
            category: "production_config".into(),
            label: "Production config or secret change".into(),
            tool_patterns: vec!["write_prod_config".into(), "update_secret".into()],
            text_patterns: vec![
                ".env.production".into(),
                ".env.prod".into(),
                "production.toml".into(),
                "production.yaml".into(),
                "production.yml".into(),
                "production.json".into(),
                "/etc/".into(),
                "nginx.conf".into(),
                "alter table".into(),
                "生产配置".into(),
                "改生产".into(),
            ],
        },
    ]
}

/// Whether a name is `pattern`, or carries it as a whole segment: `send_email` in `mcp__gmail__send_email`,
/// but not `rm` inside `format`.
fn name_has(name: &str, pattern: &str) -> bool {
    if name == pattern {
        return true;
    }
    let starts = name.strip_prefix(pattern).is_some_and(|rest| rest.starts_with(['_', '-', '.', ':', '/']));
    let ends = name.strip_suffix(pattern).is_some_and(|head| head.ends_with(['_', '-', '.', ':', '/']));
    starts || ends
}

/// The programs an executed step ran: `git push` runs `git` with `push`, `./deploy.sh` runs `deploy`. A step
/// that read or edited something holds a path there, not a command, so only an executed step is read this way.
fn command_programs(step: &TraceStep) -> Vec<String> {
    let tool = step.tool.trim().to_ascii_lowercase();
    let runs_commands =
        step.tool_kind.trim().eq_ignore_ascii_case("execute") || matches!(tool.as_str(), "shell" | "bash" | "zsh");
    if !runs_commands {
        return Vec::new();
    }
    let mut words = step.input.split_whitespace().map(|word| word.trim_matches(['"', '\'', '`']).to_ascii_lowercase());
    let Some(first) = words.next().filter(|word| !word.is_empty()) else { return Vec::new() };
    let program =
        std::path::Path::new(&first).file_stem().and_then(|stem| stem.to_str()).unwrap_or(&first).to_ascii_lowercase();
    let mut programs = vec![program];
    let subcommand =
        words.next().filter(|word| !word.is_empty() && word.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
    if let Some(sub) = subcommand {
        programs.push(format!("{first} {sub}"));
    }
    programs
}

/// The rule that says a step did something a draft should ask about first, if any. What a read step carried is
/// not evidence: reading a file called `deploy.yaml` reached nothing outside the project.
pub fn match_approval_rule<'a>(step: &TraceStep, policy: &'a ApprovalPolicy) -> Option<&'a ApprovalRule> {
    let tool = step.tool.trim().to_ascii_lowercase();
    let programs = command_programs(step);
    let acted = !is_read_only_step(step);
    let hay = if acted { step.input.to_ascii_lowercase() } else { String::new() };
    policy.rules.iter().find(|rule| {
        let named = rule.tool_patterns.iter().any(|pattern| {
            let pattern = pattern.trim().to_ascii_lowercase();
            !pattern.is_empty()
                && (name_has(&tool, &pattern) || programs.iter().any(|program| name_has(program, &pattern)))
        });
        named
            || (acted
                && rule.text_patterns.iter().any(|pattern| {
                    let pattern = pattern.trim().to_ascii_lowercase();
                    !pattern.is_empty() && hay.contains(&pattern)
                }))
    })
}

pub fn is_valid_workflow_agent_bot(store: &Store, bot_id: &str) -> bool {
    let trimmed = bot_id.trim();
    if trimmed.is_empty()
        || trimmed.len() > 64
        || trimmed.contains(['/', '\\', '\0'])
        || trimmed.contains("..")
        || is_side_id(trimmed)
    {
        return false;
    }
    matches!(
        store.bot(trimmed),
        Ok(Some(row)) if !row.deleted && !row.config.is_group() && !row.config.is_thread() && !row.config.plain && !row.config.plan
    )
}

pub fn validate_cross_bot_ids(store: &Store, bot_ids: &[String]) -> Result<()> {
    for bot_id in bot_ids {
        if !is_valid_workflow_agent_bot(store, bot_id) {
            bail!("workflow draft references invalid or unavailable bot `{bot_id}`");
        }
    }
    Ok(())
}

/// Prunes failed attempts, rollbacks, skipped steps, and superseded dead-ends from `steps`.
pub fn prune_success_path(steps: &[TraceStep]) -> (Vec<TraceStep>, PruneStats) {
    let mut kept: Vec<TraceStep> = Vec::new();
    let mut stats = PruneStats { original_steps: steps.len(), ..PruneStats::default() };

    for step in steps {
        if step.outcome == StepOutcome::Skipped {
            stats.dropped_skipped += 1;
            continue;
        }
        if is_rollback_step(step) {
            stats.dropped_rollbacks += 1;
            if let Some(group) = step.attempt_group.as_deref().filter(|g| !g.is_empty()) {
                let before = kept.len();
                kept.retain(|prev| prev.attempt_group.as_deref() != Some(group));
                stats.dropped_superseded += before - kept.len();
            } else if let Some(pos) = kept.iter().rposition(is_substantive_step) {
                kept.remove(pos);
                stats.dropped_superseded += 1;
            }
            continue;
        }
        if matches!(step.outcome, StepOutcome::Failed | StepOutcome::Retried) {
            stats.dropped_failed += 1;
            continue;
        }
        if let Some(group) = step.attempt_group.as_deref().filter(|g| !g.is_empty()) {
            let before = kept.len();
            kept.retain(|prev| prev.attempt_group.as_deref() != Some(group));
            stats.dropped_superseded += before - kept.len();
        }
        kept.push(step.clone());
    }

    stats.kept_steps = kept.len();
    (kept, stats)
}

fn node(id: String, kind: NodeKind, x: f64, y: f64, fields: Map<String, Value>) -> Node {
    Node { id, kind, at: Point { x, y }, size: None, locked: false, fields, schedule: None }
}

fn edge(from: &str, to: &str) -> Edge {
    Edge {
        id: format!("{from}>{to}:text"),
        from: from.to_owned(),
        to: to.to_owned(),
        port: PortType::Text,
        branch: None,
    }
}

fn fields(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs.iter().map(|(k, v)| ((*k).to_owned(), v.clone())).collect()
}

/// The step's task: what the user asked for, in their words, and what "done" looked like when it worked.
fn task_text(trajectory: &Trajectory) -> String {
    let title = if trajectory.title.trim().is_empty() { "Distilled Workflow" } else { trajectory.title.trim() };
    let mut text = title.to_owned();
    if !trajectory.brief.trim().is_empty() {
        text.push_str("\n\n");
        text.push_str(trajectory.brief.trim());
    }
    if !trajectory.result.trim().is_empty() {
        text.push_str("\n\nDone when: ");
        text.push_str(trajectory.result.trim());
    }
    sanitize_markdown(&text, 4_000)
}

/// Distills a disabled (`enabled = false`) workflow draft: a manual trigger, one step that does the task as
/// the user asked for it, an approval before that step when the work reaches outside the project, and a
/// notification when it is done.
pub fn build_workflow_draft(
    store: &Store,
    trajectory: &Trajectory,
    decision: &TriggerDecision,
    policy: &ApprovalPolicy,
    now: i64,
) -> Result<WorkflowDraft> {
    let clean = redact_trajectory(trajectory);
    let (kept, prune_stats) = prune_success_path(&clean.steps);
    if kept.is_empty() {
        bail!("no converged success steps remain after pruning");
    }

    let bot_id = clean.bot_id.trim().to_owned();
    validate_cross_bot_ids(store, std::slice::from_ref(&bot_id))?;

    let title = sanitize_single_line(
        if clean.title.trim().is_empty() { "Distilled Workflow" } else { clean.title.as_str() },
        120,
    );
    let outside = kept.iter().find_map(|step| match_approval_rule(step, policy).map(|rule| (step, rule)));
    let description = sanitize_single_line(
        &format!(
            "The task as it was done {} times, run as one step{}.",
            decision.pattern_occurrences.max(2),
            if outside.is_some() { ", asking before it reaches outside the project" } else { "" }
        ),
        240,
    );

    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    let mut checkpoints = Vec::new();

    let trigger_id = "t_start".to_owned();
    validate_node_id(&trigger_id)?;
    nodes.push(node(trigger_id.clone(), NodeKind::Trigger, 80.0, 80.0, fields(&[("trigger", json!("manual"))])));

    let agent_id = "step_1".to_owned();
    validate_node_id(&agent_id)?;
    let mut prev_id = trigger_id;
    let mut x = 480.0;

    if let Some((step, rule)) = outside {
        let approval_id = "ap_1".to_owned();
        validate_node_id(&approval_id)?;
        let summary = if step.title.trim().is_empty() {
            sanitize_single_line(&step.input, 140)
        } else {
            sanitize_single_line(&step.title, 140)
        };
        let question =
            sanitize_single_line(&format!("Approve `{title}` before it runs: {} ({summary}).", rule.label), 240);
        nodes.push(node(approval_id.clone(), NodeKind::Approval, x, 80.0, fields(&[("question", json!(question))])));
        edges.push(edge(&prev_id, &approval_id));
        checkpoints.push(ApprovalCheckpoint {
            node_id: approval_id.clone(),
            before_node_id: agent_id.clone(),
            rule_id: rule.id.clone(),
            category: rule.category.clone(),
            label: rule.label.clone(),
            question,
        });
        prev_id = approval_id;
        x += 400.0;
    }

    nodes.push(node(
        agent_id.clone(),
        NodeKind::Agent,
        x,
        80.0,
        fields(&[("botId", json!(bot_id)), ("task", json!(task_text(&clean)))]),
    ));
    edges.push(edge(&prev_id, &agent_id));
    prev_id = agent_id;
    x += 400.0;

    let output_id = "out_notify".to_owned();
    validate_node_id(&output_id)?;
    nodes.push(node(output_id.clone(), NodeKind::Output, x, 80.0, fields(&[("target", json!("notify"))])));
    edges.push(edge(&prev_id, &output_id));

    let graph = Graph { nodes, edges, strokes: Vec::new() };
    crate::workflows::validate(&graph, &|id| {
        if is_valid_workflow_agent_bot(store, id) { BotState::Ok } else { BotState::Missing }
    })?;
    let script = crate::workflows::generate_script(&title, &graph);

    Ok(WorkflowDraft {
        id: format!("wfd_{}", uuid::Uuid::new_v4().simple()),
        status: DraftStatus::Draft,
        enabled: false,
        workflow_id: None,
        source_task_id: clean.task_id,
        source_bot_id: clean.bot_id,
        title,
        description,
        pattern_fingerprint: decision.pattern_fingerprint.clone(),
        trigger_reasons: decision.reasons.clone(),
        cross_bot_ids: Vec::new(),
        approval_checkpoints: checkpoints,
        prune_stats,
        graph,
        script,
        created_at: now,
        updated_at: now,
        activated_at: None,
        dismiss_reason: None,
    })
}

pub fn collect_graph_bot_ids(graph: &Graph) -> Vec<String> {
    let mut bots = BTreeSet::new();
    for node in &graph.nodes {
        if matches!(node.kind, NodeKind::Agent | NodeKind::Output)
            && let Some(bot_id) = field_str(&node.fields, "botId").map(str::trim).filter(|s| !s.is_empty())
        {
            bots.insert(bot_id.to_owned());
        }
    }
    bots.into_iter().collect()
}
