//! Trajectory pruning, approval-checkpoint insertion, cross-bot validation, and disabled workflow draft generation.

use super::model::{
    ApprovalCheckpoint, ApprovalPolicy, ApprovalRule, DraftStatus, PruneStats, StepOutcome, TraceStep, Trajectory,
    TriggerDecision, WorkflowDraft,
};
use super::redact::{redact_trajectory, sanitize_markdown, sanitize_single_line, validate_node_id};
use super::trigger::{is_rollback_step, is_substantive_step};
use crate::store::{Store, is_side_id};
use crate::workflows::{BotState, Edge, Graph, Node, NodeKind, Point, PortType, field_str};
use anyhow::{Result, bail};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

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
            ],
            text_patterns: vec![
                "send email".into(),
                "post to slack".into(),
                "send_mail".into(),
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
            ],
            text_patterns: vec![
                "rm -rf".into(),
                "rm -r ".into(),
                "unlink ".into(),
                "delete_file".into(),
                "drop table".into(),
                "drop database".into(),
                "删文件".into(),
                "删除文件".into(),
            ],
        },
        ApprovalRule {
            id: "git_remote".into(),
            category: "git_remote_mutation".into(),
            label: "Git push or remote release".into(),
            tool_patterns: vec!["git_push".into(), "publish_release".into(), "npm_publish".into()],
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
            tool_patterns: vec!["deploy".into(), "kubectl".into(), "terraform".into(), "helm".into()],
            text_patterns: vec![
                "deploy".into(),
                "kubectl apply".into(),
                "kubectl delete".into(),
                "terraform apply".into(),
                "docker push".into(),
                "systemctl restart".into(),
                "部署".into(),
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
                "production.toml".into(),
                "production.yaml".into(),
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

pub fn match_approval_rule<'a>(step: &TraceStep, policy: &'a ApprovalPolicy) -> Option<&'a ApprovalRule> {
    let tool = step.tool.trim().to_ascii_lowercase();
    let kind = step.tool_kind.trim().to_ascii_lowercase();
    let hay = format!("{} {} {} {}", tool, kind, step.title, step.input).to_ascii_lowercase();
    policy.rules.iter().find(|rule| {
        rule.tool_patterns
            .iter()
            .any(|p| !p.is_empty() && (tool == p.to_ascii_lowercase() || tool.contains(&p.to_ascii_lowercase())))
            || rule.text_patterns.iter().any(|p| !p.is_empty() && hay.contains(&p.to_ascii_lowercase()))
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

/// Distills a converged, approval-guarded, disabled (`enabled = false`) workflow draft.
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

    let mut referenced_bots = BTreeSet::new();
    let mut step_bots = Vec::with_capacity(kept.len());
    for step in &kept {
        let bot_id =
            step.bot_id.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(clean.bot_id.trim()).to_owned();
        referenced_bots.insert(bot_id.clone());
        step_bots.push(bot_id);
    }
    let all_bots: Vec<String> = referenced_bots.into_iter().collect();
    validate_cross_bot_ids(store, &all_bots)?;

    let title_raw = if clean.title.trim().is_empty() { "Distilled Workflow" } else { clean.title.as_str() };
    let title = sanitize_single_line(title_raw, 120);
    let description = sanitize_single_line(&format!("Distilled from task `{}` ({})", clean.task_id, title), 240);

    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    let mut checkpoints = Vec::new();

    let trigger_id = "t_start".to_owned();
    validate_node_id(&trigger_id)?;
    nodes.push(node(trigger_id.clone(), NodeKind::Trigger, 80.0, 80.0, fields(&[("trigger", json!("manual"))])));

    let mut prev_id = trigger_id;
    let mut col = 1.0_f64;

    for (idx, (step, bot_id)) in kept.iter().zip(step_bots.iter()).enumerate() {
        let ordinal = idx + 1;
        let step_node_id = format!("step_{ordinal}");
        validate_node_id(&step_node_id)?;

        if let Some(rule) = match_approval_rule(step, policy) {
            let ap_id = format!("ap_{ordinal}");
            validate_node_id(&ap_id)?;
            let summary = sanitize_single_line(
                if !step.title.is_empty() {
                    &step.title
                } else if !step.input.is_empty() {
                    &step.input
                } else {
                    &step.tool
                },
                140,
            );
            let question = sanitize_single_line(&format!("Approve {} ({}): {}", rule.label, bot_id, summary), 240);
            nodes.push(node(
                ap_id.clone(),
                NodeKind::Approval,
                80.0 + col * 400.0,
                80.0,
                fields(&[("question", json!(question))]),
            ));
            edges.push(edge(&prev_id, &ap_id));
            checkpoints.push(ApprovalCheckpoint {
                node_id: ap_id.clone(),
                before_node_id: step_node_id.clone(),
                rule_id: rule.id.clone(),
                category: rule.category.clone(),
                label: rule.label.clone(),
                question,
            });
            prev_id = ap_id;
            col += 1.0;
        }

        let step_label = if step.title.is_empty() { step.tool.as_str() } else { step.title.as_str() };
        let task_text = if step.input.trim().is_empty() {
            sanitize_single_line(step_label, 400)
        } else {
            sanitize_markdown(&format!("{}\n{}", sanitize_single_line(step_label, 160), step.input), 4_000)
        };
        nodes.push(node(
            step_node_id.clone(),
            NodeKind::Agent,
            80.0 + col * 400.0,
            80.0,
            fields(&[("botId", json!(bot_id)), ("task", json!(task_text))]),
        ));
        edges.push(edge(&prev_id, &step_node_id));
        prev_id = step_node_id;
        col += 1.0;
    }

    let output_id = "out_notify".to_owned();
    validate_node_id(&output_id)?;
    nodes.push(node(
        output_id.clone(),
        NodeKind::Output,
        80.0 + col * 400.0,
        80.0,
        fields(&[("target", json!("notify"))]),
    ));
    edges.push(edge(&prev_id, &output_id));

    let graph = Graph { nodes, edges, strokes: Vec::new() };
    crate::workflows::validate(&graph, &|id| {
        if is_valid_workflow_agent_bot(store, id) { BotState::Ok } else { BotState::Missing }
    })?;
    let script = crate::workflows::generate_script(&title, &graph);

    let cross_bot_ids: Vec<String> = all_bots.into_iter().filter(|id| id != clean.bot_id.trim()).collect();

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
        cross_bot_ids,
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
