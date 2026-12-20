//! One run: a snapshot of the graph, then steps until only a bot or a person is left.

use super::graph::BotState;
use super::graph::loop_edges;
use super::limits::{MAX_RUN_PAGE, MAX_STEPS, MAX_TEXT};
use super::model::{
    ACTIVE_RUN_STATUSES, Branch, Graph, Node, NodeKind, OutputTarget, RunSource, RunStatus, StepStatus, field_str,
    new_id,
};
use super::store;
use super::walk::{self, Action, Recorded};
use crate::hub::Hub;
use crate::prompt::{Element, NoteKind, Tag, note};
use crate::remote::push::{AlertKind, WorkflowLink};
use crate::store::{EntryKind, Lane, Store, now_ms, run_session_key};
use anyhow::{Result, bail};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initiator_bot: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_bot: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_thread: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initiator_cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    #[serde(default)]
    pub from_bot_tool: bool,
    #[serde(default)]
    pub allow_async_wake: bool,
}

fn run_ctx_key(run_id: &str) -> String {
    format!("workflow.run.ctx.{run_id}")
}

pub(super) fn load_run_context(store: &Store, run_id: &str) -> Option<RunContext> {
    store.kv_get_json(&run_ctx_key(run_id))
}

pub(super) fn save_run_context(store: &Store, run_id: &str, ctx: &RunContext) {
    if ctx.task_id.is_none()
        && ctx.initiator_bot.is_none()
        && ctx.wake_bot.is_none()
        && ctx.wake_thread.is_none()
        && ctx.initiator_cwd.is_none()
        && ctx.paths.is_empty()
        && !ctx.from_bot_tool
    {
        return;
    }
    let _ = store.kv_set_json(&run_ctx_key(run_id), ctx);
}

pub(super) fn enable_async_wake(store: &Store, run_id: &str) {
    if let Some(mut ctx) = load_run_context(store, run_id)
        && ctx.from_bot_tool
        && !ctx.allow_async_wake
    {
        ctx.allow_async_wake = true;
        let _ = store.kv_set_json(&run_ctx_key(run_id), &ctx);
    }
}

pub(super) fn clear_run_context(store: &Store, run_id: &str) {
    let _ = store.kv_delete(&run_ctx_key(run_id));
}

pub struct Effects {
    pub agents: Vec<(String, String)>,
    pub pushes: Vec<Push>,
}

pub struct Push {
    pub bot: String,
    pub title: String,
    pub body: String,
    pub kind: AlertKind,
    pub workflow: String,
    pub run: Option<String>,
    pub step: String,
}

enum Begun {
    Graph(Value),
    Script(String),
}

pub fn start(
    hub: &Hub,
    id: &str,
    request: &str,
    from: Option<&str>,
    source: RunSource,
    payload: &str,
    scheduled_for: Option<i64>,
) -> Result<Value> {
    start_with_context(hub, id, request, from, source, payload, scheduled_for, &RunContext::default())
}

#[expect(clippy::too_many_arguments, reason = "matches run::start parameters plus optional RunContext")]
pub fn start_with_context(
    hub: &Hub,
    id: &str,
    request: &str,
    from: Option<&str>,
    source: RunSource,
    payload: &str,
    scheduled_for: Option<i64>,
    ctx: &RunContext,
) -> Result<Value> {
    let key = match source {
        RunSource::Manual => format!("manual:{request}"),
        RunSource::Schedule => format!("schedule:{}:{}", from.unwrap_or(""), scheduled_for.unwrap_or(0)),
        RunSource::Webhook => format!("webhook:{}:{request}", from.unwrap_or("")),
    };
    let begun = {
        // Held for the check and the insert. A script replay runs after this guard drops.
        let _gate = hub.workflows.enter();
        if let Some(existing) = find_key(&hub.store, id, &key)? {
            return run_detail(hub, &existing);
        }
        let Some((summary, graph)) = store::load(&hub.store, id)? else { bail!("This workflow was deleted") };
        if source == RunSource::Schedule && !scheduled_trigger(&graph, from) {
            bail!("This trigger is no longer on a schedule");
        }
        if !can_start(&graph, summary["source"].as_str() == Some("script"), source) {
            bail!("Add a trigger first");
        }
        let enabled = summary["enabled"].as_bool().unwrap_or(false);
        if !enabled && source != RunSource::Manual {
            bail!("This workflow is paused");
        }
        if open_run(&hub.store, id)?.is_some() {
            bail!("A run is already in progress");
        }
        let snapshot = graph.clone();
        let new =
            NewRun { workflow: id, from, source, payload, scheduled_for, key: &key, task_id: ctx.task_id.as_deref() };
        if summary["source"].as_str() == Some("script") {
            let run_id = super::script_run::start_script(hub, &new, &summary, &snapshot)?;
            save_run_context(&hub.store, &run_id, ctx);
            Begun::Script(run_id)
        } else {
            Begun::Graph(start_graph(hub, &new, &summary, &snapshot, ctx)?)
        }
    };
    match begun {
        Begun::Graph(detail) => Ok(detail),
        Begun::Script(run_id) => {
            super::script_run::replay(hub, &run_id)?;
            hub.emit_workflow(json!({"type": "workflow", "change": "run", "workflowId": id, "runId": run_id}));
            run_detail(hub, &run_id)
        }
    }
}

/// What a new `workflow_runs` row records besides its graph: the workflow, where and why it starts, its idempotency key.
#[derive(Clone, Copy)]
pub(super) struct NewRun<'a> {
    pub workflow: &'a str,
    pub from: Option<&'a str>,
    pub source: RunSource,
    pub payload: &'a str,
    pub scheduled_for: Option<i64>,
    pub key: &'a str,
    pub task_id: Option<&'a str>,
}

fn start_graph(hub: &Hub, new: &NewRun<'_>, summary: &Value, snapshot: &Graph, ctx: &RunContext) -> Result<Value> {
    let NewRun { workflow: id, from, source, payload, scheduled_for, key, task_id } = *new;
    let scope = scope_of(snapshot, from)?;
    check_ready(snapshot, &scope)?;
    let run_id = new_id();
    let now = now_ms();
    let number = hub.store.with_immediate(|tx| {
        let number: i64 = tx.query_row("SELECT next_run_number FROM workflows WHERE id = ?1", [id], |r| r.get(0))?;
        tx.execute("UPDATE workflows SET next_run_number = ?2 WHERE id = ?1", params![id, number + 1])?;
        tx.execute(
            "INSERT INTO workflow_runs(id, workflow_id, number, trigger_node_id, from_node_id, source, scheduled_for, idempotency_key, revision, graph_json, payload, status, started_at, updated_at, task_id)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,'running',?12,?12,?13)",
            params![
                run_id,
                id,
                number,
                from.filter(|node| snapshot.nodes.iter().any(|n| n.id == *node && n.kind == NodeKind::Trigger)),
                from,
                source.as_str(),
                scheduled_for,
                key,
                summary["revision"].as_i64().unwrap_or(0),
                serde_json::to_string(snapshot)?,
                payload,
                now,
                task_id,
            ],
        )?;
        if from.is_some_and(|node| snapshot.nodes.iter().any(|n| n.id == node && n.kind != NodeKind::Trigger)) {
            reuse(tx, id, &run_id, snapshot, &scope, now)?;
        }
        Ok(number)
    })?;
    let _ = number;
    save_run_context(&hub.store, &run_id, ctx);
    let _ = store::record_version(
        &hub.store,
        id,
        summary["revision"].as_i64().unwrap_or(0),
        super::model::VersionKind::Run,
        snapshot,
    );
    let effects = advance(hub, &run_id)?;
    if open_run(&hub.store, id)?.as_deref() == Some(run_id.as_str()) {
        enable_async_wake(&hub.store, &run_id);
    }
    dispatch_agents(hub, &effects);
    dispatch_pushes(hub, &effects);
    hub.emit_workflow(json!({"type": "workflow", "change": "run", "workflowId": id, "runId": run_id}));
    run_detail(hub, &run_id)
}

fn scope_of(graph: &Graph, from: Option<&str>) -> Result<HashSet<String>> {
    let steps: HashSet<String> = graph.nodes.iter().filter(|n| n.kind.is_step()).map(|n| n.id.clone()).collect();
    let Some(from) = from else { return Ok(steps) };
    if !steps.contains(from) {
        bail!("That step is not in this workflow");
    }
    let forward = walk(graph, from, true);
    let kind = graph.nodes.iter().find(|n| n.id == from).map(|n| n.kind);
    if kind == Some(NodeKind::Trigger) {
        let mut scope = forward;
        scope.extend(walk_back(graph, &scope));
        Ok(scope.into_iter().filter(|id| steps.contains(id)).collect())
    } else {
        Ok(forward.into_iter().filter(|id| steps.contains(id)).collect())
    }
}

fn walk(graph: &Graph, start: &str, forward: bool) -> HashSet<String> {
    let mut seen = HashSet::from([start.to_owned()]);
    let mut queue = vec![start.to_owned()];
    while let Some(id) = queue.pop() {
        for edge in &graph.edges {
            let next = if forward { edge.from == id } else { edge.to == id };
            let other = if forward { edge.to.clone() } else { edge.from.clone() };
            if next && seen.insert(other.clone()) {
                queue.push(other);
            }
        }
    }
    seen
}

fn walk_back(graph: &Graph, seeds: &HashSet<String>) -> HashSet<String> {
    let mut seen = HashSet::new();
    let mut queue: Vec<String> = seeds.iter().cloned().collect();
    while let Some(id) = queue.pop() {
        for edge in &graph.edges {
            if edge.to != id {
                continue;
            }
            let other = graph.nodes.iter().find(|n| n.id == edge.from);
            if other.is_some_and(|n| n.kind == NodeKind::Trigger) {
                continue;
            }
            if seen.insert(edge.from.clone()) {
                queue.push(edge.from.clone());
            }
        }
    }
    seen
}

/// A manual run with steps can start from those steps. A blank canvas, a script, or a
/// schedule or webhook still needs a trigger node.
fn scheduled_trigger(graph: &Graph, from: Option<&str>) -> bool {
    let Some(id) = from else { return false };
    graph.nodes.iter().any(|node| {
        node.id == id
            && node.kind == NodeKind::Trigger
            && field_str(&node.fields, "trigger") == Some("schedule")
            && node.schedule.is_some()
    })
}

fn can_start(graph: &Graph, scripted: bool, source: RunSource) -> bool {
    if graph.nodes.iter().any(|node| node.kind == NodeKind::Trigger) {
        return true;
    }
    if scripted || source != RunSource::Manual {
        return false;
    }
    graph.nodes.iter().any(|node| {
        matches!(
            node.kind,
            NodeKind::Prompt | NodeKind::Agent | NodeKind::Condition | NodeKind::Approval | NodeKind::Output
        )
    })
}

fn check_ready(graph: &Graph, scope: &HashSet<String>) -> Result<()> {
    for node in graph.nodes.iter().filter(|n| scope.contains(&n.id)) {
        match node.kind {
            NodeKind::Agent => {
                if field_str(&node.fields, "botId").unwrap_or("").trim().is_empty() || bot_state_bad(node) {
                    bail!("Choose a bot for this step");
                }
                let task = field_str(&node.fields, "task").unwrap_or("").trim();
                let fed = graph.edges.iter().any(|edge| edge.to == node.id);
                if task.is_empty() && !fed {
                    bail!("This step needs instructions");
                }
            }
            NodeKind::Output
                if field_str(&node.fields, "target") == Some("chat")
                    && field_str(&node.fields, "botId").unwrap_or("").trim().is_empty() =>
            {
                bail!("Choose a bot for this step");
            }
            NodeKind::Trigger
                if field_str(&node.fields, "trigger") == Some("schedule")
                    && !matches!(node.schedule, Some(crate::routines::Trigger::Cron { .. })) =>
            {
                bail!("Pick when this workflow runs");
            }
            _ => {}
        }
    }
    Ok(())
}

fn bot_state_bad(node: &Node) -> bool {
    field_str(&node.fields, "botId").unwrap_or("").trim().is_empty()
}

fn reuse(
    tx: &rusqlite::Transaction<'_>,
    workflow: &str,
    run: &str,
    graph: &Graph,
    scope: &HashSet<String>,
    now: i64,
) -> Result<()> {
    let mut needed = HashSet::new();
    for id in scope {
        for edge in &graph.edges {
            if edge.to == *id && !scope.contains(&edge.from) {
                needed.insert(edge.from.clone());
            }
        }
    }
    for node in needed {
        let Some(previous) = tx.query_row(
            "SELECT output, branch FROM workflow_steps WHERE workflow_id = ?1 AND node_id = ?2 AND status = 'done' ORDER BY ended_at DESC, id DESC LIMIT 1",
            params![workflow, node],
            |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?)),
        ).optional()? else { continue };
        let kind = graph.nodes.iter().find(|n| n.id == node).map_or("prompt", |n| n.kind.as_str());
        insert_step(
            tx,
            &NewStep {
                id: &new_id(),
                workflow,
                run: Some(run),
                node: &node,
                attempt: 1,
                request: &format!("{run}:{node}:reused"),
                kind,
                bot: None,
                status: StepStatus::Done,
                input: "",
                output: previous.0.as_deref().unwrap_or(""),
                branch: previous.1.as_deref(),
                passes: 1,
                truncated: false,
                error: None,
                now,
            },
        )?;
    }
    Ok(())
}

pub fn advance(hub: &Hub, run_id: &str) -> Result<Effects> {
    let mut effects = Effects { agents: Vec::new(), pushes: Vec::new() };
    let cap = usize::try_from(MAX_STEPS).unwrap_or(2000);
    for _ in 0..cap {
        let Some(run) = load_run(&hub.store, run_id)? else { return Ok(effects) };
        if !RunStatus::parse(&run.status).is_some_and(RunStatus::is_open) {
            return Ok(effects);
        }
        let graph: Graph = serde_json::from_str(&run.graph)?;
        let steps = load_steps(&hub.store, run_id)?;
        let open = steps.iter().any(|s| s.status.is_open());
        let actions = if run.status == "stopping" {
            Vec::new()
        } else {
            let scope: HashSet<String> =
                graph.nodes.iter().filter(|n| n.kind.is_step()).map(|n| n.id.clone()).collect();
            walk::next_actions(&graph, &recorded(&steps), &scope_for_run(&graph, &run, &steps), &loop_edges(&graph))
                .into_iter()
                .filter(|action| scope.contains(action_node(action)))
                .collect()
        };
        if actions.is_empty() {
            settle_run(hub, &run, &steps, &mut effects)?;
            return Ok(effects);
        }
        let _ = open;
        for action in actions {
            apply(hub, &run, &graph, &action, &mut effects)?;
        }
    }
    Ok(effects)
}

fn scope_for_run(graph: &Graph, run: &RunRow, steps: &[StepRow]) -> HashSet<String> {
    if run.from.is_none() {
        return graph.nodes.iter().filter(|n| n.kind.is_step()).map(|n| n.id.clone()).collect();
    }
    let mut scope = HashSet::new();
    if let Some(from) = &run.from {
        scope = scope_of(graph, Some(from)).unwrap_or_default();
    }
    for step in steps {
        if step.request_id.ends_with(":reused") {
            scope.remove(&step.node_id);
        }
    }
    scope
}

fn action_node(action: &Action) -> &str {
    match action {
        Action::Start { node_id, .. } | Action::Skip { node_id } | Action::Fail { node_id, .. } => node_id,
    }
}

fn apply(hub: &Hub, run: &RunRow, graph: &Graph, action: &Action, effects: &mut Effects) -> Result<()> {
    let node_id = action_node(action);
    let Some(node) = graph.nodes.iter().find(|n| n.id == node_id).cloned() else { return Ok(()) };
    let now = now_ms();
    match action {
        Action::Skip { .. } => {
            record(hub, run, &node, &StepWrite::new(StepStatus::Skipped, "", false, 1), now).map(drop)
        }
        Action::Fail { error, .. } => {
            let failed = StepWrite { error: Some(error), ..StepWrite::new(StepStatus::Failed, "", false, 1) };
            record(hub, run, &node, &failed, now).map(drop)
        }
        Action::Start { input, truncated, passes, .. } => {
            let started = StepWrite::new(StepStatus::Done, input, *truncated, *passes);
            match node.kind {
                NodeKind::Trigger => {
                    record(hub, run, &node, &StepWrite { output: Some(&run.payload), ..started }, now).map(drop)
                }
                NodeKind::Prompt => {
                    let text = field_str(&node.fields, "text").unwrap_or("");
                    record(hub, run, &node, &StepWrite { output: Some(text), ..started }, now).map(drop)
                }
                NodeKind::Condition => {
                    let branch = condition_branch(&node, input);
                    let done = StepWrite { output: Some(input.as_str()), branch: Some(branch), ..started };
                    record(hub, run, &node, &done, now).map(drop)
                }
                NodeKind::Approval => {
                    let step = record(hub, run, &node, &StepWrite { status: StepStatus::Approval, ..started }, now)?;
                    let question = approval_question(Some(&node), "");
                    let context = approval_context(input, &run.payload);
                    if let Some(bot) = approval_target(hub, &run.workflow, Some(graph), None, Some(&run.id)) {
                        post_approval_card(
                            hub,
                            &bot,
                            &run.workflow,
                            &run.title,
                            Some(&run.id),
                            &step,
                            &node.id,
                            &question,
                            context.as_deref(),
                        )?;
                        effects.pushes.push(Push {
                            bot,
                            title: run.title.clone(),
                            body: question,
                            kind: AlertKind::NeedsInput,
                            workflow: run.workflow.clone(),
                            run: Some(run.id.clone()),
                            step,
                        });
                    }
                    Ok(())
                }
                NodeKind::Output => finish_output(hub, run, &node, started, now, effects),
                NodeKind::Agent => {
                    let bot = field_str(&node.fields, "botId").unwrap_or("").trim().to_owned();
                    if bot.is_empty() || !matches!(store::bot_state(&hub.store, &bot), BotState::Ok) {
                        let failed = StepWrite {
                            status: StepStatus::Failed,
                            truncated: false,
                            error: Some("Choose a bot for this step"),
                            ..started
                        };
                        return record(hub, run, &node, &failed, now).map(drop);
                    }
                    let step = record(hub, run, &node, &StepWrite { status: StepStatus::Running, ..started }, now)?;
                    effects.agents.push((bot, step));
                    Ok(())
                }
                NodeKind::Text | NodeKind::Note | NodeKind::Shape => Ok(()),
            }
        }
    }
}

fn condition_branch(node: &Node, input: &str) -> Branch {
    let op = field_str(&node.fields, "op").unwrap_or("");
    let value = field_str(&node.fields, "value").unwrap_or("");
    let yes = match op {
        "contains" => input.contains(value),
        "equals" => input == value,
        "regex" => regex::Regex::new(value).is_ok_and(|re| re.is_match(input)),
        "empty" => input.trim().is_empty(),
        _ => false,
    };
    if yes { Branch::Yes } else { Branch::No }
}

/// `started`: the output step's input, as `Action::Start` handed it over.
fn finish_output(
    hub: &Hub,
    run: &RunRow,
    node: &Node,
    started: StepWrite<'_>,
    now: i64,
    effects: &mut Effects,
) -> Result<()> {
    let shown = output_text(node, started.input);
    if OutputTarget::parse(field_str(&node.fields, "target")).is_chat() {
        let bot = field_str(&node.fields, "botId").unwrap_or("").trim();
        if !matches!(store::bot_state(&hub.store, bot), BotState::Ok) {
            let failed = StepWrite { status: StepStatus::Failed, error: Some("Choose a bot for this step"), ..started };
            return record(hub, run, node, &failed, now).map(drop);
        }
        let step = new_id();
        let turn = hub.store.max_turn(bot) + 1;
        let data = json!({"text": clip(&shown), "workflowId": run.workflow, "runId": run.id, "stepId": step, "notice": "workflow-output"});
        hub.add_entry_once(&format!("workflow-output-{step}"), &Lane::main(bot), EntryKind::Notice, turn, &data)?;
        write_step(&hub.store, run, node, &step, &StepWrite { output: Some(&shown), ..started }, now)?;
        return Ok(());
    }
    let step = record(hub, run, node, &StepWrite { input: &shown, output: Some(&shown), ..started }, now)?;
    if let Some(bot) = anchor(hub, run, Some(node)) {
        effects.pushes.push(Push {
            bot,
            title: run.title.clone(),
            body: clip(&shown),
            kind: AlertKind::Done,
            workflow: run.workflow.clone(),
            run: Some(run.id.clone()),
            step,
        });
    }
    Ok(())
}

fn output_text(node: &Node, input: &str) -> String {
    if !input.is_empty() {
        return input.to_owned();
    }
    field_str(&node.fields, "text").unwrap_or("").to_owned()
}

fn approval_question(node: Option<&Node>, fallback: &str) -> String {
    let raw = node.and_then(|n| field_str(&n.fields, "question")).unwrap_or(fallback).trim();
    if raw.is_empty() { "Approve this step?".to_owned() } else { raw.to_owned() }
}

pub(super) fn approval_context(input: &str, payload: &str) -> Option<String> {
    let candidate = if input.trim().is_empty() { payload.trim() } else { input.trim() };
    if candidate.is_empty() {
        return None;
    }
    Some(clip_chars(candidate, 400))
}

fn clip_chars(text: &str, max: usize) -> String {
    let mut out: String = text.chars().take(max).collect();
    if text.chars().count() > max {
        out.push('…');
    }
    out
}

pub(super) fn eligible_chat_bot(store: &Store, id: &str) -> bool {
    let id = id.trim();
    if id.is_empty() {
        return false;
    }
    store.bot(id).ok().flatten().is_some_and(|row| {
        !row.deleted && !row.config.plain && !row.config.plan && !row.config.is_group() && !row.config.is_thread()
    })
}

/// Resolves the persistent chat that owns workflow cards and terminal handoffs:
/// recorded run initiator -> `workflows.owner_bot_id` -> optional `Output(chat)` bot ->
/// first valid `Agent` node/step -> `script::agent_ids` -> `lead` bot.
fn resolve_chat_target(
    hub: &Hub,
    workflow_id: &str,
    graph: Option<&Graph>,
    script: Option<&str>,
    run_id: Option<&str>,
    prefer_output_chat: bool,
) -> Option<String> {
    if let Some(run_id) = run_id
        && let Some(initiator) = load_run_context(&hub.store, run_id).and_then(|c| c.initiator_bot)
        && eligible_chat_bot(&hub.store, &initiator)
    {
        return Some(initiator);
    }
    if let Ok(Some(owner)) = store::owner(&hub.store, workflow_id) {
        let owner = owner.trim().to_owned();
        if eligible_chat_bot(&hub.store, &owner) {
            return Some(owner);
        }
    }
    let loaded_graph;
    let effective_graph = if let Some(graph) = graph {
        Some(graph)
    } else if let Some(run_id) = run_id {
        loaded_graph =
            load_run(&hub.store, run_id).ok().flatten().and_then(|run| serde_json::from_str::<Graph>(&run.graph).ok());
        loaded_graph.as_ref()
    } else {
        loaded_graph = store::load(&hub.store, workflow_id).ok().flatten().map(|(_, graph)| graph);
        loaded_graph.as_ref()
    };
    if prefer_output_chat
        && let Some(bot) = effective_graph.and_then(|graph| {
            graph.nodes.iter().find_map(|node| {
                if node.kind != NodeKind::Output || !OutputTarget::parse(field_str(&node.fields, "target")).is_chat() {
                    return None;
                }
                let bot = field_str(&node.fields, "botId").unwrap_or("").trim().to_owned();
                eligible_chat_bot(&hub.store, &bot).then_some(bot)
            })
        })
    {
        return Some(bot);
    }
    if let Some(bot) = effective_graph.and_then(|graph| {
        graph.nodes.iter().find_map(|node| {
            if node.kind != NodeKind::Agent {
                return None;
            }
            let bot = field_str(&node.fields, "botId").unwrap_or("").trim().to_owned();
            eligible_chat_bot(&hub.store, &bot).then_some(bot)
        })
    }) {
        return Some(bot);
    }
    if let Some(run_id) = run_id {
        let step_bots = hub
            .store
            .with_immediate(|tx| {
                let mut st = tx.prepare(
                    "SELECT COALESCE(bot_id, '') FROM workflow_steps WHERE run_id = ?1 AND kind = 'agent' AND bot_id IS NOT NULL ORDER BY created_at, id",
                )?;
                let rows = st.query_map([run_id], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .unwrap_or_default();
        if let Some(bot) = step_bots.into_iter().find(|id| eligible_chat_bot(&hub.store, id)) {
            return Some(bot);
        }
    }
    let loaded_script;
    let effective_script = if let Some(script) = script {
        Some(script)
    } else if let Some(run_id) = run_id {
        loaded_script = hub
            .store
            .with_immediate(|tx| {
                tx.query_row("SELECT COALESCE(script_text, '') FROM workflow_runs WHERE id = ?1", [run_id], |r| {
                    r.get::<_, String>(0)
                })
                .optional()
                .map_err(anyhow::Error::from)
            })
            .ok()
            .flatten();
        loaded_script.as_deref()
    } else {
        loaded_script = store::load(&hub.store, workflow_id)
            .ok()
            .flatten()
            .and_then(|(summary, _)| summary["script"].as_str().map(str::to_owned));
        loaded_script.as_deref()
    };
    if let Some(script) = effective_script.filter(|s| !s.trim().is_empty())
        && let Ok(ids) = super::script::agent_ids(script)
        && let Some(bot) = ids.into_iter().find(|id| eligible_chat_bot(&hub.store, id))
    {
        return Some(bot);
    }
    lead(&hub.store)
}

pub(super) fn approval_target(
    hub: &Hub,
    workflow_id: &str,
    graph: Option<&Graph>,
    script: Option<&str>,
    run_id: Option<&str>,
) -> Option<String> {
    resolve_chat_target(hub, workflow_id, graph, script, run_id, false)
}

pub(super) fn handoff_target(
    hub: &Hub,
    workflow_id: &str,
    graph: Option<&Graph>,
    script: Option<&str>,
    run_id: Option<&str>,
) -> Option<String> {
    resolve_chat_target(hub, workflow_id, graph, script, run_id, true)
}

fn approval_entry_text(title: &str, question: &str, status: &str) -> String {
    let base = format!("Workflow · {title}\n{question}");
    match status {
        "approved" => format!("{base}\nApproved"),
        "rejected" => format!("{base}\nRejected"),
        "stopped" => format!("{base}\nStopped"),
        _ => base,
    }
}

#[expect(clippy::too_many_arguments, reason = "card metadata fields passed cleanly by run and script_run")]
pub(super) fn post_approval_card(
    hub: &Hub,
    bot: &str,
    workflow_id: &str,
    workflow_title: &str,
    run_id: Option<&str>,
    step_id: &str,
    node_id: &str,
    question: &str,
    context: Option<&str>,
) -> Result<()> {
    let title = if workflow_title.trim().is_empty() { "Workflow" } else { workflow_title.trim() };
    let question = if question.trim().is_empty() { "Approve this step?" } else { question.trim() };
    let text = approval_entry_text(title, question, "pending");
    let turn = hub.store.max_turn(bot) + 1;
    let mut approval = json!({
        "workflowId": workflow_id,
        "workflowTitle": title,
        "runId": run_id,
        "stepId": step_id,
        "nodeId": node_id,
        "question": question,
        "status": "pending",
    });
    if let Some(ctx) = context.map(str::trim).filter(|s| !s.is_empty()) {
        approval["context"] = json!(clip_chars(ctx, 400));
    }
    let data = json!({
        "text": text,
        "workflowId": workflow_id,
        "workflowTitle": title,
        "runId": run_id,
        "stepId": step_id,
        "notice": "workflow-approval",
        "workflowApproval": approval,
    });
    hub.add_entry_once(&format!("workflow-approval-{step_id}"), &Lane::main(bot), EntryKind::Notice, turn, &data)?;
    Ok(())
}

pub(super) fn settle_approval_card(hub: &Hub, step_id: &str, status: &str) {
    let entry_id = format!("workflow-approval-{step_id}");
    let Some(mut entry) = hub.store.entry(&entry_id) else {
        return;
    };
    let Some(card) = entry.data.get_mut("workflowApproval").and_then(Value::as_object_mut) else {
        return;
    };
    if card.get("status").and_then(Value::as_str) != Some("pending") {
        return;
    }
    card.insert("status".to_owned(), json!(status));
    let title = card.get("workflowTitle").and_then(Value::as_str).unwrap_or("Workflow").to_owned();
    let question = card.get("question").and_then(Value::as_str).unwrap_or("Approve this step?").to_owned();
    entry.data["text"] = json!(approval_entry_text(&title, &question, status));
    let _ = hub.set_entry(&entry_id, &entry.data);
}

pub(super) fn settle_run_pending_approvals(hub: &Hub, run_id: &str, status: &str) {
    let ids = hub
        .store
        .with_immediate(|tx| {
            let mut st = tx.prepare("SELECT id FROM workflow_steps WHERE run_id = ?1 AND kind = 'approval'")?;
            let rows = st.query_map([run_id], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .unwrap_or_default();
    for step_id in ids {
        settle_approval_card(hub, &step_id, status);
    }
}

pub(super) fn settle_workflow_pending_approvals(hub: &Hub, workflow_id: &str, status: &str) {
    let ids = hub
        .store
        .with_immediate(|tx| {
            let mut st = tx.prepare("SELECT id FROM workflow_steps WHERE workflow_id = ?1 AND kind = 'approval'")?;
            let rows = st.query_map([workflow_id], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .unwrap_or_default();
    for step_id in ids {
        settle_approval_card(hub, &step_id, status);
    }
}

fn anchor(hub: &Hub, run: &RunRow, node: Option<&Node>) -> Option<String> {
    if let Some(node) = node.filter(|n| OutputTarget::parse(field_str(&n.fields, "target")).is_chat()) {
        return field_str(&node.fields, "botId").map(str::trim).filter(|id| !id.is_empty()).map(str::to_owned);
    }
    handoff_target(hub, &run.workflow, None, None, Some(&run.id))
}

fn lead(store: &Store) -> Option<String> {
    store
        .bots()
        .ok()?
        .into_iter()
        .find(|b| {
            !b.deleted
                && b.config.lead
                && !b.config.plain
                && !b.config.plan
                && !b.config.is_group()
                && !b.config.is_thread()
        })
        .map(|b| b.config.id)
}

fn graph_terminal_output(steps: &[StepRow]) -> Option<String> {
    let latest: Vec<&StepRow> = steps
        .iter()
        .enumerate()
        .filter(|(i, s)| !steps[i + 1..].iter().any(|t| t.node_id == s.node_id))
        .map(|(_, s)| s)
        .collect();
    let output_step = latest.iter().rev().find(|s| {
        s.kind == "output" && s.status == StepStatus::Done && s.output.as_deref().is_some_and(|t| !t.trim().is_empty())
    });
    let fallback_step = latest.iter().rev().find(|s| {
        matches!(s.kind.as_str(), "agent" | "prompt" | "approval" | "condition")
            && s.status == StepStatus::Done
            && s.output.as_deref().is_some_and(|t| !t.trim().is_empty())
    });
    output_step.or(fallback_step).and_then(|s| s.output.as_deref()).map(clip)
}

pub(super) struct HandoffInfo<'a> {
    pub workflow_id: &'a str,
    pub workflow_title: &'a str,
    pub run_id: &'a str,
    pub run_number: i64,
    pub status: &'a str,
    pub output: Option<&'a str>,
    pub error: Option<&'a str>,
    pub started_at: i64,
    pub ended_at: i64,
    pub failed_step_id: Option<&'a str>,
    pub failed_step_title: Option<&'a str>,
    pub notify_already_queued: bool,
}

fn handoff_status_label(status: &str) -> &'static str {
    match status {
        "done" => "Done",
        "failed" => "Failed",
        "stopped" => "Stopped",
        _ => "Finished",
    }
}

fn handoff_duration_ms(started_at: i64, ended_at: i64) -> Option<i64> {
    (started_at > 0 && ended_at > 0).then(|| ended_at.saturating_sub(started_at).max(0))
}

fn post_handoff_notice(hub: &Hub, chat: &str, entry_id: &str, data: &Value) -> bool {
    if hub.store.entry(entry_id).is_some() {
        hub.set_entry(entry_id, data).is_some()
    } else {
        let turn = hub.store.max_turn(chat) + 1;
        hub.add_entry_once(entry_id, &Lane::main(chat), EntryKind::Notice, turn, data).is_ok()
    }
}

fn build_handoff_wake_prompt(info: &HandoffInfo<'_>, summary: &str) -> String {
    let el = Element::new(Tag::WorkflowHandoff)
        .attr("workflow_id", info.workflow_id)
        .attr("run_id", info.run_id)
        .attr("status", info.status)
        .ours(format!(
            "Workflow \"{}\" (Run #{}) ended with status: {}.",
            info.workflow_title, info.run_number, info.status
        ));
    let el = if let (Some(step_id), Some(step_title)) = (info.failed_step_id, info.failed_step_title) {
        el.ours(format!("Failed step ({step_id}):")).data(step_title)
    } else {
        el
    };
    let el = if summary.trim().is_empty() {
        el
    } else {
        el.ours("Terminal outcome:").data(&clip_chars(summary.trim(), 4000))
    };
    let guidance = note(
        NoteKind::WorkflowHandoff,
        "A workflow run you started reached a terminal state and its handoff card is already posted in chat. \
         Summarize what matters or act on the outcome for the user, or reply (pass) if nothing else is needed.",
    );
    format!("{el}\n\n{guidance}")
}

pub(super) fn finalize_run_handoff(hub: &Hub, info: &HandoffInfo<'_>, effects: &mut Effects) {
    if info.status != "done" {
        settle_run_pending_approvals(hub, info.run_id, "stopped");
    }
    let ctx = load_run_context(&hub.store, info.run_id);
    let chat_bot = handoff_target(hub, info.workflow_id, None, None, Some(info.run_id));
    let title = if info.workflow_title.trim().is_empty() { "Workflow" } else { info.workflow_title.trim() };
    let status_label = handoff_status_label(info.status);
    let output_text = info.output.map(str::trim).filter(|s| !s.is_empty());
    let error_text = info.error.map(str::trim).filter(|s| !s.is_empty());
    let summary_raw = match info.status {
        "failed" => error_text.or(output_text).unwrap_or("Workflow run failed"),
        "stopped" => output_text.or(error_text).unwrap_or("Stopped"),
        _ => output_text.unwrap_or("Done"),
    };
    let summary = clip_chars(summary_raw, 1200);
    let fallback_text = format!("Workflow · {title} · {status_label}\n{summary}");
    let duration_ms = handoff_duration_ms(info.started_at, info.ended_at);
    let mut handoff_card = json!({
        "workflowId": info.workflow_id,
        "workflowTitle": title,
        "runId": info.run_id,
        "runNumber": info.run_number,
        "status": info.status,
        "summary": summary,
        "startedAt": info.started_at,
        "endedAt": info.ended_at,
    });
    if let Some(ms) = duration_ms {
        handoff_card["durationMs"] = json!(ms);
    }
    if let Some(out) = output_text {
        handoff_card["output"] = json!(clip(out));
    }
    if let Some(err) = error_text {
        handoff_card["error"] = json!(clip(err));
    }
    if let Some(step_id) = info.failed_step_id {
        handoff_card["failedStepId"] = json!(step_id);
    }
    if let Some(step_title) = info.failed_step_title {
        handoff_card["failedStepTitle"] = json!(step_title);
    }
    let notice_data = json!({
        "text": fallback_text,
        "workflowId": info.workflow_id,
        "workflowTitle": title,
        "runId": info.run_id,
        "notice": "workflow-handoff",
        "workflowHandoff": handoff_card,
    });
    let mut posted = false;
    if let Some(bot) = chat_bot.as_deref() {
        posted |= post_handoff_notice(hub, bot, &format!("workflow-handoff-{}", info.run_id), &notice_data);
    }
    if let Some(thread) = ctx.as_ref().and_then(|c| c.wake_thread.as_deref())
        && chat_bot.as_deref() != Some(thread)
        && hub.store.bot(thread).ok().flatten().is_some_and(|row| !row.deleted)
    {
        posted |= post_handoff_notice(hub, thread, &format!("workflow-handoff-{}-thread", info.run_id), &notice_data);
    }
    if let Some(bot) = chat_bot {
        if info.status == "failed" {
            effects.pushes.push(Push {
                bot,
                title: title.to_owned(),
                body: clip_chars(summary_raw, 180),
                kind: AlertKind::Failed,
                workflow: info.workflow_id.to_owned(),
                run: Some(info.run_id.to_owned()),
                step: info.failed_step_id.unwrap_or(info.run_id).to_owned(),
            });
        } else if info.status == "done" && !info.notify_already_queued {
            effects.pushes.push(Push {
                bot,
                title: title.to_owned(),
                body: clip_chars(summary_raw, 180),
                kind: AlertKind::Done,
                workflow: info.workflow_id.to_owned(),
                run: Some(info.run_id.to_owned()),
                step: info.run_id.to_owned(),
            });
        }
    }
    let mut woke = false;
    if let Some(ctx) = &ctx
        && ctx.from_bot_tool
        && ctx.allow_async_wake
        && let Some(wake) = ctx.wake_bot.as_deref()
        && hub.store.bot(wake).ok().flatten().is_some_and(|row| !row.deleted && !row.config.is_group())
    {
        let prompt = build_handoff_wake_prompt(info, summary_raw);
        if let Err(error) = hub.send_cmd(wake, crate::agent::bot::Cmd::WorkflowHandoff { prompt }) {
            tracing::warn!(
                bot = wake,
                run = info.run_id,
                error = format!("{error:#}"),
                "couldn't deliver workflow handoff to initiating bot"
            );
        } else {
            woke = true;
        }
    }
    let analytics_status = match info.status {
        "done" | "failed" | "stopped" => info.status,
        _ => "other",
    };
    let mut analytics_props = serde_json::Map::new();
    analytics_props.insert("status".into(), analytics_status.into());
    analytics_props.insert("posted".into(), posted.into());
    analytics_props.insert("woke".into(), woke.into());
    analytics_props.insert("has_duration".into(), duration_ms.is_some().into());
    crate::analytics::capture(hub, crate::analytics::Event::WorkflowRunHandoff, analytics_props);
    clear_run_context(&hub.store, info.run_id);
}

fn settle_run(hub: &Hub, run: &RunRow, steps: &[StepRow], effects: &mut Effects) -> Result<()> {
    let stopping = run.status == "stopping";
    if stopping {
        for step in steps.iter().filter(|s| s.status.is_open()) {
            hub.store.with_immediate(|tx| {
                tx.execute(
                    "UPDATE workflow_steps SET status = 'stopped', ended_at = ?2, updated_at = ?2 WHERE id = ?1",
                    params![step.id, now_ms()],
                )?;
                Ok(())
            })?;
        }
    } else if steps.iter().any(|s| s.status == StepStatus::Running) {
        hub.store.with_immediate(|tx| {
            Ok(tx.execute(
                "UPDATE workflow_runs SET status = 'running', updated_at = ?2 WHERE id = ?1",
                params![run.id, now_ms()],
            )?)
        })?;
        return Ok(());
    } else if steps.iter().any(|s| s.status == StepStatus::Approval) {
        hub.store.with_immediate(|tx| {
            Ok(tx.execute(
                "UPDATE workflow_runs SET status = 'approval', updated_at = ?2 WHERE id = ?1",
                params![run.id, now_ms()],
            )?)
        })?;
        hub.emit_workflow(json!({"type": "workflow", "change": "run", "workflowId": run.workflow, "runId": run.id}));
        return Ok(());
    }
    let steps = load_steps(&hub.store, &run.id)?;
    let (status, error) = outcome(stopping, &steps);
    let output = graph_terminal_output(&steps);
    let now = now_ms();
    hub.store.with_immediate(|tx| {
        tx.execute(
            "UPDATE workflow_runs SET status = ?2, error = ?3, output = ?4, ended_at = ?5, updated_at = ?5 WHERE id = ?1",
            params![run.id, status.as_str(), error, output, now],
        )?;
        Ok(())
    })?;
    for step in &steps {
        if step.kind == "agent"
            && let Some(bot) = &step.bot
        {
            let _ = hub.store.kv_delete(&run_session_key(bot, &format!("workflow-{}", step.id)));
        }
    }
    let graph: Option<Graph> = serde_json::from_str(&run.graph).ok();
    let latest_failed = steps
        .iter()
        .enumerate()
        .filter(|(i, s)| !steps[i + 1..].iter().any(|t| t.node_id == s.node_id))
        .map(|(_, s)| s)
        .find(|s| s.status == StepStatus::Failed);
    let failed_step_title = latest_failed.map(|s| {
        graph
            .as_ref()
            .and_then(|g| g.nodes.iter().find(|n| n.id == s.node_id))
            .map_or_else(|| s.kind.clone(), step_title)
    });
    let notify_already_queued =
        effects.pushes.iter().any(|p| p.kind == AlertKind::Done && p.run.as_deref() == Some(run.id.as_str()))
            || steps.iter().any(|s| {
                s.kind == "output"
                    && s.status == StepStatus::Done
                    && graph
                        .as_ref()
                        .and_then(|g| g.nodes.iter().find(|n| n.id == s.node_id))
                        .is_some_and(|n| !OutputTarget::parse(field_str(&n.fields, "target")).is_chat())
            });
    finalize_run_handoff(
        hub,
        &HandoffInfo {
            workflow_id: &run.workflow,
            workflow_title: &run.title,
            run_id: &run.id,
            run_number: run.number,
            status: status.as_str(),
            output: output.as_deref(),
            error: error.as_deref(),
            started_at: run.started,
            ended_at: now,
            failed_step_id: latest_failed.map(|s| s.id.as_str()),
            failed_step_title: failed_step_title.as_deref(),
            notify_already_queued,
        },
        effects,
    );
    hub.emit_workflow(json!({"type": "workflow", "change": "run", "workflowId": run.workflow, "runId": run.id}));
    Ok(())
}

/// The run's status and error, read from each node's latest attempt: a retried step's older attempt no longer counts.
fn outcome(stopping: bool, steps: &[StepRow]) -> (RunStatus, Option<String>) {
    // Rows are in attempt order: a row is its node's latest when no later row has the same node.
    // Kept in row order so the first failed step's error is stable.
    let latest: Vec<&StepRow> = steps
        .iter()
        .enumerate()
        .filter(|(i, s)| !steps[i + 1..].iter().any(|t| t.node_id == s.node_id))
        .map(|(_, s)| s)
        .collect();
    let failed = latest.iter().find(|s| s.status == StepStatus::Failed);
    let status = if stopping || (failed.is_none() && latest.iter().any(|s| s.status == StepStatus::Stopped)) {
        RunStatus::Stopped
    } else if failed.is_some() {
        RunStatus::Failed
    } else {
        RunStatus::Done
    };
    (status, failed.and_then(|s| s.error.clone()))
}

/// What a new step row holds about its node: where it stands, what went in and came out.
#[derive(Clone, Copy)]
struct StepWrite<'a> {
    status: StepStatus,
    input: &'a str,
    output: Option<&'a str>,
    branch: Option<Branch>,
    truncated: bool,
    error: Option<&'a str>,
    passes: i64,
}

impl<'a> StepWrite<'a> {
    const fn new(status: StepStatus, input: &'a str, truncated: bool, passes: i64) -> Self {
        Self { status, input, output: None, branch: None, truncated, error: None, passes }
    }
}

/// Writes a new step for `node` and tells the clients; returns its id.
fn record(hub: &Hub, run: &RunRow, node: &Node, write: &StepWrite<'_>, now: i64) -> Result<String> {
    let step = new_id();
    write_step(&hub.store, run, node, &step, write, now)?;
    emit_step(hub, &run.workflow, Some(&run.id), &step);
    Ok(step)
}

/// `run` None: a step run on its own ("Run this step").
pub(super) fn emit_step(hub: &Hub, workflow: &str, run: Option<&str>, step: &str) {
    hub.emit_workflow(
        json!({"type": "workflow", "change": "step", "workflowId": workflow, "runId": run, "stepId": step}),
    );
}

fn write_step(store: &Store, run: &RunRow, node: &Node, step: &str, write: &StepWrite<'_>, now: i64) -> Result<()> {
    let attempt = next_attempt(store, &run.id, &node.id)?;
    let bot = field_str(&node.fields, "botId").map(str::trim).filter(|id| !id.is_empty());
    store.with_immediate(|tx| {
        insert_step(
            tx,
            &NewStep {
                id: step,
                workflow: &run.workflow,
                run: Some(&run.id),
                node: &node.id,
                attempt,
                request: &format!("{}:{}:{attempt}", run.id, node.id),
                kind: node.kind.as_str(),
                bot,
                status: write.status,
                input: write.input,
                output: write.output.unwrap_or(""),
                branch: write.branch.map(Branch::as_str),
                passes: write.passes,
                truncated: write.truncated,
                error: write.error,
                now,
            },
        )
    })
}

/// A new `workflow_steps` row, a field per column the INSERT binds.
#[derive(Clone, Copy)]
struct NewStep<'a> {
    id: &'a str,
    workflow: &'a str,
    run: Option<&'a str>,
    node: &'a str,
    attempt: i64,
    request: &'a str,
    kind: &'a str,
    bot: Option<&'a str>,
    status: StepStatus,
    input: &'a str,
    output: &'a str,
    branch: Option<&'a str>,
    passes: i64,
    truncated: bool,
    error: Option<&'a str>,
    now: i64,
}

fn insert_step(tx: &rusqlite::Transaction<'_>, row: &NewStep<'_>) -> Result<()> {
    let &NewStep {
        id,
        workflow,
        run,
        node,
        attempt,
        request,
        kind,
        bot,
        status,
        input,
        output,
        branch,
        passes,
        truncated,
        error,
        now,
    } = row;
    tx.execute(
        "INSERT INTO workflow_steps(id, workflow_id, run_id, node_id, attempt, request_id, kind, bot_id, status, input, output, branch, passes, truncated, error, started_at, ended_at, created_at, updated_at)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?18)",
        params![id, workflow, run, node, attempt, request, kind, bot, status.as_str(), input, output, branch, passes, i64::from(truncated), error, (kind != "agent" || !status.is_open()).then_some(now), (!status.is_open()).then_some(now), now],
    )?;
    Ok(())
}

fn next_attempt(store: &Store, run: &str, node: &str) -> Result<i64> {
    let count: i64 = store.with_immediate(|tx| {
        Ok(tx.query_row(
            "SELECT COALESCE(MAX(attempt), 0) FROM workflow_steps WHERE run_id = ?1 AND node_id = ?2",
            params![run, node],
            |r| r.get(0),
        )?)
    })?;
    Ok(count + 1)
}

pub fn run_detail(hub: &Hub, run_id: &str) -> Result<Value> {
    let Some(run) = load_run(&hub.store, run_id)? else { bail!("This run was deleted") };
    let steps = load_steps(&hub.store, run_id)?;
    let graph: Graph =
        serde_json::from_str(&run.graph).unwrap_or(Graph { nodes: vec![], edges: vec![], strokes: vec![] });
    Ok(json!({
        "run": {
            "id": run.id,
            "workflowId": run.workflow,
            "number": run.number,
            "source": run.source,
            "status": run.status,
            "exec": run.exec,
            "output": run.output,
            "startedAt": run.started,
            "endedAt": run.ended,
            "taskId": run.task_id,
            "error": run.error,
            "graph": graph,
            "steps": steps.into_iter().map(|s| step_json(&s, &graph)).collect::<Vec<_>>(),
        }
    }))
}

fn step_json(step: &StepRow, graph: &Graph) -> Value {
    let node = graph.nodes.iter().find(|n| n.id == step.node_id);
    let label = step
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| node.and_then(|n| field_str(&n.fields, "label")).map(str::trim).filter(|s| !s.is_empty()));
    let phase = step.phase.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let title = label.map_or_else(
        || {
            node.map_or_else(
                || match step.kind.as_str() {
                    "agent" => "Agent".to_owned(),
                    "approval" => first_line(Some(&step.input)).unwrap_or("Approval").to_owned(),
                    "output" => "Output".to_owned(),
                    _ => step.kind.clone(),
                },
                step_title,
            )
        },
        str::to_owned,
    );
    json!({
        "id": step.id,
        "nodeId": step.node_id,
        "attempt": step.attempt,
        "requestId": step.request_id,
        "kind": step.kind,
        "botId": step.bot,
        "status": step.status.as_str(),
        "input": clip(&step.input),
        "output": step.output.as_ref().map(|t| clip(t)),
        "branch": step.branch.map(Branch::as_str),
        "passes": step.passes,
        "truncated": step.truncated,
        "error": step.error.as_ref().map(|t| clip(t)),
        "startedAt": step.started,
        "endedAt": step.ended,
        "title": title,
        "label": label,
        "phase": phase,
    })
}

pub fn step_title(node: &Node) -> String {
    match node.kind {
        NodeKind::Trigger => match field_str(&node.fields, "trigger") {
            Some("schedule") => "Schedule",
            Some("webhook") => "Webhook",
            _ => "Manual",
        }
        .into(),
        NodeKind::Prompt => first_line(field_str(&node.fields, "text")).unwrap_or("Prompt").into(),
        NodeKind::Agent => first_line(field_str(&node.fields, "label")).unwrap_or("Agent").into(),
        NodeKind::Condition => "Condition".into(),
        NodeKind::Approval => first_line(field_str(&node.fields, "question")).unwrap_or("Approval").into(),
        NodeKind::Output if field_str(&node.fields, "target") == Some("chat") => "Chat".into(),
        NodeKind::Output => "Notification".into(),
        NodeKind::Text | NodeKind::Note | NodeKind::Shape => "Note".into(),
    }
}

fn first_line(text: Option<&str>) -> Option<&str> {
    text.map(str::trim).filter(|t| !t.is_empty()).map(|t| t.lines().next().unwrap_or(t))
}

fn clip(text: &str) -> String {
    text.chars().take(MAX_TEXT).collect()
}

struct RunRow {
    id: String,
    workflow: String,
    number: i64,
    from: Option<String>,
    source: String,
    graph: String,
    payload: String,
    status: String,
    error: Option<String>,
    output: Option<String>,
    exec: String,
    started: i64,
    ended: Option<i64>,
    task_id: Option<String>,
    title: String,
}

struct StepRow {
    id: String,
    node_id: String,
    attempt: i64,
    request_id: String,
    kind: String,
    bot: Option<String>,
    status: StepStatus,
    input: String,
    output: Option<String>,
    branch: Option<Branch>,
    passes: i64,
    truncated: bool,
    error: Option<String>,
    started: Option<i64>,
    ended: Option<i64>,
    label: Option<String>,
    phase: Option<String>,
}

fn load_run(store: &Store, id: &str) -> Result<Option<RunRow>> {
    store.with_immediate(|tx| {
        tx.query_row(
            "SELECT r.id, r.workflow_id, r.number, r.from_node_id, r.source, r.graph_json, COALESCE(r.payload, ''), r.status, r.error, r.output, COALESCE(r.exec, 'graph'), r.started_at, r.ended_at, r.task_id, w.title
             FROM workflow_runs r JOIN workflows w ON w.id = r.workflow_id WHERE r.id = ?1",
            [id],
            |r| {
                Ok(RunRow {
                    id: r.get(0)?,
                    workflow: r.get(1)?,
                    number: r.get(2)?,
                    from: r.get(3)?,
                    source: r.get(4)?,
                    graph: r.get(5)?,
                    payload: r.get(6)?,
                    status: r.get(7)?,
                    error: r.get(8)?,
                    output: r.get(9)?,
                    exec: r.get(10)?,
                    started: r.get(11)?,
                    ended: r.get(12)?,
                    task_id: r.get(13)?,
                    title: r.get(14)?,
                })
            },
        )
        .optional()
        .map_err(Into::into)
    })
}

fn load_steps(store: &Store, run: &str) -> Result<Vec<StepRow>> {
    store.with_immediate(|tx| {
        let mut st = tx.prepare(
            "SELECT id, node_id, attempt, request_id, kind, bot_id, status, input, output, branch, passes, truncated, error, started_at, ended_at, label, phase FROM workflow_steps WHERE run_id = ?1 ORDER BY created_at, id",
        )?;
        let rows = st.query_map([run], |r| {
            Ok(StepRow {
                id: r.get(0)?,
                node_id: r.get(1)?,
                attempt: r.get(2)?,
                request_id: r.get(3)?,
                kind: r.get(4)?,
                bot: r.get(5)?,
                status: StepStatus::parse(&r.get::<_, String>(6)?).unwrap_or(StepStatus::Failed),
                input: r.get(7)?,
                output: r.get(8)?,
                branch: r.get::<_, Option<String>>(9)?.as_deref().and_then(|b| match b { "yes" => Some(Branch::Yes), "no" => Some(Branch::No), _ => None }),
                passes: r.get(10)?,
                truncated: r.get::<_, i64>(11)? == 1,
                error: r.get(12)?,
                started: r.get(13)?,
                ended: r.get(14)?,
                label: r.get(15)?,
                phase: r.get(16)?,
            })
        })?.collect::<Result<Vec<_>, _>>()?;
        Ok(in_attempt_order(rows))
    })
}

/// Rows come in creation order. Each node's own rows are put back in attempt order in the places they hold,
/// so a retry written in the same millisecond, or after the clock moved back, still reads as that node's latest.
fn in_attempt_order(rows: Vec<StepRow>) -> Vec<StepRow> {
    let order: Vec<String> = rows.iter().map(|r| r.node_id.clone()).collect();
    let mut by_node: HashMap<String, Vec<StepRow>> = HashMap::new();
    for row in rows {
        by_node.entry(row.node_id.clone()).or_default().push(row);
    }
    for attempts in by_node.values_mut() {
        attempts.sort_by_key(|r| std::cmp::Reverse(r.attempt));
    }
    order.into_iter().filter_map(|node| by_node.get_mut(&node).and_then(Vec::pop)).collect()
}

fn recorded(steps: &[StepRow]) -> Vec<Recorded> {
    steps
        .iter()
        .map(|s| Recorded {
            node_id: s.node_id.clone(),
            status: s.status,
            output: s.output.clone().unwrap_or_default(),
            branch: s.branch,
            ended_at: s.ended.unwrap_or(0),
        })
        .collect()
}

fn find_key(store: &Store, workflow: &str, key: &str) -> Result<Option<String>> {
    store.with_immediate(|tx| {
        tx.query_row(
            "SELECT id FROM workflow_runs WHERE workflow_id = ?1 AND idempotency_key = ?2",
            params![workflow, key],
            |r| r.get(0),
        )
        .optional()
        .map_err(Into::into)
    })
}

pub fn open_run(store: &Store, workflow: &str) -> Result<Option<String>> {
    store.with_immediate(|tx| {
        tx.query_row(
            &format!(
                "SELECT id FROM workflow_runs WHERE workflow_id = ?1 AND status IN ({ACTIVE_RUN_STATUSES}) LIMIT 1"
            ),
            [workflow],
            |r| r.get(0),
        )
        .optional()
        .map_err(Into::into)
    })
}

fn step_node(store: &Store, step: &str) -> Option<String> {
    store
        .with_immediate(|tx| {
            tx.query_row("SELECT node_id FROM workflow_steps WHERE id = ?1", [step], |r| r.get(0))
                .optional()
                .map_err(Into::into)
        })
        .ok()
        .flatten()
}

pub fn dispatch_pushes(hub: &Hub, effects: &Effects) {
    for push in &effects.pushes {
        let Ok(Some(bot)) = hub.store.bot(&push.bot) else { continue };
        crate::remote::push::notify(
            hub,
            &bot.config,
            None,
            &push.title,
            &push.body,
            push.kind,
            // Its Notification node is something the user asked to hear; a review card or a failure sounds anyway.
            crate::remote::push::AlertSource::Workflow,
            Some(&WorkflowLink {
                workflow: push.workflow.clone(),
                run: push.run.clone(),
                step: push.step.clone(),
                node: step_node(&hub.store, &push.step).unwrap_or_default(),
            }),
        );
    }
}

pub fn dispatch_agents(hub: &Hub, effects: &Effects) {
    for (bot, step) in &effects.agents {
        if let Err(error) = hub.send_cmd(bot, crate::agent::bot::Cmd::WorkflowStep { step_id: step.clone() }) {
            tracing::warn!(bot, step, error = format!("{error:#}"), "couldn't start a workflow step");
            let _ = fail_step(hub, step, "Choose a bot for this step");
        }
    }
}

pub fn fail_step(hub: &Hub, step: &str, error: &str) -> Result<()> {
    let now = now_ms();
    let run: Option<String> = hub.store.with_immediate(|tx| {
        tx.execute("UPDATE workflow_steps SET status = 'failed', error = ?2, ended_at = ?3, updated_at = ?3 WHERE id = ?1 AND status = 'running'", params![step, error, now])?;
        Ok(tx.query_row("SELECT run_id FROM workflow_steps WHERE id = ?1", [step], |r| r.get::<_, Option<String>>(0))?)
    })?;
    if let Some(run) = run {
        let effects = advance(hub, &run)?;
        dispatch_agents(hub, &effects);
        dispatch_pushes(hub, &effects);
    }
    Ok(())
}

pub fn runs_page(
    store: &Store,
    workflow: &str,
    limit: i64,
    before_at: Option<i64>,
    before_id: Option<&str>,
) -> Result<Value> {
    run_page(store, Some(workflow), limit, before_at, before_id)
}

pub fn all_runs_page(store: &Store, limit: i64, before_at: Option<i64>, before_id: Option<&str>) -> Result<Value> {
    run_page(store, None, limit, before_at, before_id)
}

fn run_page(
    store: &Store,
    workflow: Option<&str>,
    limit: i64,
    before_at: Option<i64>,
    before_id: Option<&str>,
) -> Result<Value> {
    let limit = limit.clamp(1, MAX_RUN_PAGE);
    let take = usize::try_from(limit).unwrap_or(20);
    store.with_immediate(|tx| {
        let rows = if let (Some(at), Some(id)) = (before_at, before_id) {
            if let Some(workflow) = workflow {
                let mut st = tx.prepare("SELECT r.id, r.number, r.workflow_id, r.source, r.status, r.started_at, r.ended_at, r.error, r.output, r.task_id, w.title FROM workflow_runs r LEFT JOIN workflows w ON w.id = r.workflow_id WHERE r.workflow_id = ?1 AND (r.started_at, r.id) < (?2, ?3) ORDER BY r.started_at DESC, r.id DESC LIMIT ?4")?;
                st.query_map(params![workflow, at, id, limit + 1], run_summary)?.collect::<Result<Vec<_>, _>>()?
            } else {
                let mut st = tx.prepare("SELECT r.id, r.number, r.workflow_id, r.source, r.status, r.started_at, r.ended_at, r.error, r.output, r.task_id, w.title FROM workflow_runs r LEFT JOIN workflows w ON w.id = r.workflow_id WHERE (r.started_at, r.id) < (?1, ?2) ORDER BY r.started_at DESC, r.id DESC LIMIT ?3")?;
                st.query_map(params![at, id, limit + 1], run_summary)?.collect::<Result<Vec<_>, _>>()?
            }
        } else if let Some(workflow) = workflow {
            let mut st = tx.prepare("SELECT r.id, r.number, r.workflow_id, r.source, r.status, r.started_at, r.ended_at, r.error, r.output, r.task_id, w.title FROM workflow_runs r LEFT JOIN workflows w ON w.id = r.workflow_id WHERE r.workflow_id = ?1 ORDER BY r.started_at DESC, r.id DESC LIMIT ?2")?;
            st.query_map(params![workflow, limit + 1], run_summary)?.collect::<Result<Vec<_>, _>>()?
        } else {
            let mut st = tx.prepare("SELECT r.id, r.number, r.workflow_id, r.source, r.status, r.started_at, r.ended_at, r.error, r.output, r.task_id, w.title FROM workflow_runs r LEFT JOIN workflows w ON w.id = r.workflow_id ORDER BY r.started_at DESC, r.id DESC LIMIT ?1")?;
            st.query_map(params![limit + 1], run_summary)?.collect::<Result<Vec<_>, _>>()?
        };
        let has_more = rows.len() > take;
        Ok(json!({"runs": rows.into_iter().take(take).collect::<Vec<_>>(), "hasMore": has_more}))
    })
}

fn run_summary(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let output: Option<String> = r.get(8)?;
    let output = output.map(|s| clip_chars(s.trim(), 400)).filter(|s| !s.is_empty());
    Ok(
        json!({"id": r.get::<_, String>(0)?, "number": r.get::<_, i64>(1)?, "workflowId": r.get::<_, String>(2)?, "workflowTitle": r.get::<_, Option<String>>(10)?, "source": r.get::<_, String>(3)?, "status": r.get::<_, String>(4)?, "startedAt": r.get::<_, i64>(5)?, "endedAt": r.get::<_, Option<i64>>(6)?, "error": r.get::<_, Option<String>>(7)?, "output": output, "taskId": r.get::<_, Option<String>>(9)?}),
    )
}

/// One node, outside a full run. An assistant step stays `running` until the bot answers.
pub fn run_solo(hub: &Hub, workflow: &str, node_id: &str, request: &str) -> Result<Value> {
    if let Some(existing) = find_request(&hub.store, workflow, request)? {
        return step_value(hub, &existing);
    }
    let Some((summary, graph)) = store::load(&hub.store, workflow)? else { bail!("This workflow was deleted") };
    if open_run(&hub.store, workflow)?.is_some() {
        bail!("A run is already in progress");
    }
    if summary["source"].as_str() == Some("script") {
        bail!("This workflow decides its steps when it runs");
    }
    let Some(node) = graph.nodes.iter().find(|n| n.id == node_id).cloned() else {
        bail!("That step is not in this workflow");
    };
    if !matches!(node.kind, NodeKind::Agent | NodeKind::Condition | NodeKind::Approval | NodeKind::Output) {
        bail!("This step can't run on its own");
    }
    let upstream = upstream_text(&hub.store, workflow, &graph, node_id)?;
    let input = match node.kind {
        NodeKind::Agent => upstream.unwrap_or_default(),
        _ => upstream.context_missing()?,
    };
    let title = summary_title(&summary);
    let now = now_ms();
    let step = new_id();
    let attempt = solo_attempt(&hub.store, workflow, node_id)?;
    let bot = field_str(&node.fields, "botId").map(str::trim).filter(|id| !id.is_empty()).map(str::to_owned);
    let solo = NewStep {
        id: &step,
        workflow,
        run: None,
        node: node_id,
        attempt,
        request,
        kind: node.kind.as_str(),
        bot: None,
        status: StepStatus::Done,
        input: &input,
        output: "",
        branch: None,
        passes: 1,
        truncated: false,
        error: None,
        now,
    };
    match node.kind {
        NodeKind::Agent => {
            if bot.as_deref().is_none_or(|id| !matches!(store::bot_state(&hub.store, id), BotState::Ok)) {
                bail!("Choose a bot for this step");
            }
            if field_str(&node.fields, "task").unwrap_or("").trim().is_empty() && input.trim().is_empty() {
                bail!("This step needs instructions");
            }
            hub.store.with_immediate(|tx| {
                insert_step(tx, &NewStep { bot: bot.as_deref(), status: StepStatus::Running, ..solo })
            })?;
            if let Some(bot) = &bot {
                dispatch_agents(hub, &Effects { agents: vec![(bot.clone(), step.clone())], pushes: Vec::new() });
            }
        }
        NodeKind::Condition => {
            let branch = condition_branch(&node, &input);
            hub.store.with_immediate(|tx| {
                insert_step(tx, &NewStep { output: &input, branch: Some(branch.as_str()), ..solo })
            })?;
        }
        NodeKind::Approval => {
            hub.store.with_immediate(|tx| insert_step(tx, &NewStep { status: StepStatus::Approval, ..solo }))?;
            if let Some(bot) = approval_target(hub, workflow, Some(&graph), None, None) {
                let question = approval_question(Some(&node), "");
                let context = approval_context(&input, "");
                post_approval_card(hub, &bot, workflow, &title, None, &step, &node.id, &question, context.as_deref())?;
                dispatch_pushes(
                    hub,
                    &Effects {
                        agents: Vec::new(),
                        pushes: vec![Push {
                            bot,
                            title: title.clone(),
                            body: question,
                            kind: AlertKind::NeedsInput,
                            workflow: workflow.to_owned(),
                            run: None,
                            step: step.clone(),
                        }],
                    },
                );
            }
        }
        NodeKind::Output => finish_solo_output(hub, &title, &node, solo)?,
        _ => bail!("This step can't run on its own"),
    }
    emit_step(hub, workflow, None, &step);
    step_value(hub, &step)
}

fn summary_title(summary: &Value) -> String {
    summary["title"].as_str().unwrap_or("Workflow").to_owned()
}

trait MissingInput {
    fn context_missing(self) -> Result<String>;
}

impl MissingInput for Option<String> {
    fn context_missing(self) -> Result<String> {
        self.ok_or_else(|| anyhow::anyhow!("Run the previous step first"))
    }
}

/// `solo`: the step row `run_solo` began, which this fills in for an output node.
fn finish_solo_output(hub: &Hub, title: &str, node: &Node, solo: NewStep<'_>) -> Result<()> {
    let NewStep { id: step, workflow, input, .. } = solo;
    let shown = output_text(node, input);
    if OutputTarget::parse(field_str(&node.fields, "target")).is_chat() {
        let bot = field_str(&node.fields, "botId").unwrap_or("").trim();
        if !matches!(store::bot_state(&hub.store, bot), BotState::Ok) {
            bail!("Choose a bot for this step");
        }
        let turn = hub.store.max_turn(bot) + 1;
        let data = json!({"text": clip(&shown), "workflowId": workflow, "runId": Value::Null, "stepId": step, "notice": "workflow-output"});
        hub.add_entry_once(&format!("workflow-output-{step}"), &Lane::main(bot), EntryKind::Notice, turn, &data)?;
    } else if let Some(bot) = lead(&hub.store) {
        dispatch_pushes(
            hub,
            &Effects {
                agents: Vec::new(),
                pushes: vec![Push {
                    bot,
                    title: title.to_owned(),
                    body: clip(&shown),
                    kind: AlertKind::Done,
                    workflow: workflow.to_owned(),
                    run: None,
                    step: step.to_owned(),
                }],
            },
        );
    }
    hub.store.with_immediate(|tx| {
        insert_step(tx, &NewStep { bot: field_str(&node.fields, "botId"), output: &shown, ..solo })
    })
}

/// Stops one step. An assistant that is still queued or running is cancelled on that bot.
pub fn stop_one(hub: &Hub, step_id: &str) -> Result<()> {
    let Some(row) = step_meta(&hub.store, step_id)? else { bail!("This step was deleted") };
    if !row.status.is_open() {
        // The canvas can still be showing this step as running. Tell it to reload.
        if let Some(run) = &row.run {
            hub.emit_workflow(json!({"type": "workflow", "change": "run", "workflowId": row.workflow, "runId": run}));
        }
        return Ok(());
    }
    if row.kind == "agent"
        && row.status == StepStatus::Running
        && let Some(bot) = &row.bot
        && hub.send_cmd(bot, crate::agent::bot::Cmd::WorkflowStop { step_id: step_id.to_owned() }).is_ok()
    {
        return Ok(());
    }
    let now = now_ms();
    hub.store.with_immediate(|tx| {
        Ok(tx.execute("UPDATE workflow_steps SET status = 'stopped', ended_at = ?2, updated_at = ?2 WHERE id = ?1 AND status IN ('running','approval')", params![step_id, now])?)
    })?;
    if row.kind == "approval" {
        settle_approval_card(hub, step_id, "stopped");
    }
    if let Some(run) = row.run {
        let effects = advance(hub, &run)?;
        dispatch_agents(hub, &effects);
        dispatch_pushes(hub, &effects);
    } else {
        emit_step(hub, &row.workflow, None, step_id);
    }
    Ok(())
}

/// Runs the same node again. A closed run is reopened; a different open run blocks it.
pub fn retry_one(hub: &Hub, step_id: &str) -> Result<Value> {
    let Some(row) = step_meta(&hub.store, step_id)? else { bail!("This step was deleted") };
    if row.status.is_open() {
        bail!("This step is still running");
    }
    let Some(run_id) = row.run.clone() else {
        return run_solo(hub, &row.workflow, &row.node, &new_id());
    };
    let gate = hub.workflows.enter();
    if let Some(open) = open_run(&hub.store, &row.workflow)?
        && open != run_id
    {
        bail!("A run is already in progress");
    }
    if node_busy(&hub.store, &run_id, &row.node)? {
        bail!("This step is still running");
    }
    if super::script_run::is_script_run(&hub.store, &run_id) {
        drop(gate);
        return retry_script(hub, &row, &run_id, step_id);
    }
    let now = now_ms();
    hub.store.with_immediate(|tx| {
        Ok(tx.execute(
            "UPDATE workflow_runs SET status = 'running', error = NULL, ended_at = NULL, updated_at = ?2 WHERE id = ?1",
            params![run_id, now],
        )?)
    })?;
    let Some(run) = load_run(&hub.store, &run_id)? else { bail!("This run was deleted") };
    let graph: Graph = serde_json::from_str(&run.graph)?;
    let mut effects = Effects { agents: Vec::new(), pushes: Vec::new() };
    apply(
        hub,
        &run,
        &graph,
        &Action::Start {
            node_id: row.node.clone(),
            input: row.input.clone(),
            truncated: row.truncated,
            passes: row.passes.saturating_add(1),
        },
        &mut effects,
    )?;
    let more = advance(hub, &run_id)?;
    effects.agents.extend(more.agents);
    effects.pushes.extend(more.pushes);
    dispatch_agents(hub, &effects);
    dispatch_pushes(hub, &effects);
    hub.emit_workflow(json!({"type": "workflow", "change": "run", "workflowId": row.workflow, "runId": run_id}));
    let latest = hub.store.with_immediate(|tx| {
        tx.query_row(
            "SELECT id FROM workflow_steps WHERE run_id = ?1 AND node_id = ?2 ORDER BY attempt DESC, id DESC LIMIT 1",
            params![run_id, row.node],
            |r| r.get::<_, String>(0),
        )
        .map_err(anyhow::Error::from)
    })?;
    step_value(hub, &latest)
}

fn node_busy(store: &Store, run_id: &str, node: &str) -> Result<bool> {
    store.with_immediate(|tx| {
        let count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM workflow_steps WHERE run_id = ?1 AND node_id = ?2 AND status IN ('running','approval')",
            params![run_id, node],
            |r| r.get(0),
        )?;
        Ok(count > 0)
    })
}

fn retry_script(hub: &Hub, row: &StepMeta, run_id: &str, step_id: &str) -> Result<Value> {
    let now = now_ms();
    hub.store.with_immediate(|tx| {
        tx.execute(
            "UPDATE workflow_runs SET status = 'running', error = NULL, ended_at = NULL, updated_at = ?2 WHERE id = ?1",
            params![run_id, now],
        )?;
        // Keep the failed row and its request id. Hide it from replay; the new attempt
        // takes a different request id when it is inserted.
        tx.execute("UPDATE workflow_steps SET node_id = node_id || '#' || id WHERE id = ?1", [step_id])?;
        Ok(())
    })?;
    super::script_run::replay(hub, run_id)?;
    hub.emit_workflow(json!({"type": "workflow", "change": "run", "workflowId": row.workflow, "runId": run_id}));
    let latest = hub.store.with_immediate(|tx| {
        tx.query_row(
            "SELECT id FROM workflow_steps WHERE run_id = ?1 AND node_id = ?2 ORDER BY created_at DESC, id DESC LIMIT 1",
            params![run_id, row.node],
            |r| r.get::<_, String>(0),
        )
        .map_err(anyhow::Error::from)
    })?;
    step_value(hub, &latest)
}

struct StepMeta {
    workflow: String,
    run: Option<String>,
    node: String,
    kind: String,
    bot: Option<String>,
    status: StepStatus,
    input: String,
    passes: i64,
    truncated: bool,
}

fn step_meta(store: &Store, id: &str) -> Result<Option<StepMeta>> {
    store.with_immediate(|tx| {
        tx.query_row(
            "SELECT workflow_id, run_id, node_id, kind, bot_id, status, input, passes, truncated FROM workflow_steps WHERE id = ?1",
            [id],
            |r| {
                Ok(StepMeta {
                    workflow: r.get(0)?,
                    run: r.get(1)?,
                    node: r.get(2)?,
                    kind: r.get(3)?,
                    bot: r.get(4)?,
                    status: StepStatus::parse(&r.get::<_, String>(5)?).unwrap_or(StepStatus::Failed),
                    input: r.get(6)?,
                    passes: r.get(7)?,
                    truncated: r.get::<_, i64>(8)? == 1,
                })
            },
        )
        .optional()
        .map_err(Into::into)
    })
}

pub fn step_value(hub: &Hub, step: &str) -> Result<Value> {
    let Some(meta) = step_meta(&hub.store, step)? else { bail!("This step was deleted") };
    let graph = match &meta.run {
        Some(run) => match load_run(&hub.store, run)? {
            Some(row) => serde_json::from_str(&row.graph)?,
            None => live_graph(hub, &meta.workflow)?,
        },
        None => live_graph(hub, &meta.workflow)?,
    };
    let row = load_steps_one(&hub.store, step)?.unwrap_or_else(|| StepRow {
        id: step.to_owned(),
        node_id: meta.node,
        attempt: 1,
        request_id: String::new(),
        kind: meta.kind,
        bot: meta.bot,
        status: meta.status,
        input: meta.input,
        output: None,
        branch: None,
        passes: meta.passes,
        truncated: meta.truncated,
        error: None,
        started: None,
        ended: None,
        label: None,
        phase: None,
    });
    Ok(json!({"step": step_json(&row, &graph)}))
}

pub(super) fn live_graph(hub: &Hub, workflow: &str) -> Result<Graph> {
    Ok(store::load(&hub.store, workflow)?.map_or_else(empty_graph, |(_, graph)| graph))
}

fn empty_graph() -> Graph {
    Graph { nodes: Vec::new(), edges: Vec::new(), strokes: Vec::new() }
}

fn load_steps_one(store: &Store, id: &str) -> Result<Option<StepRow>> {
    store.with_immediate(|tx| {
        tx.query_row(
            "SELECT id, node_id, attempt, request_id, kind, bot_id, status, input, output, branch, passes, truncated, error, started_at, ended_at, label, phase FROM workflow_steps WHERE id = ?1",
            [id],
            |r| {
                Ok(StepRow {
                    id: r.get(0)?,
                    node_id: r.get(1)?,
                    attempt: r.get(2)?,
                    request_id: r.get(3)?,
                    kind: r.get(4)?,
                    bot: r.get(5)?,
                    status: StepStatus::parse(&r.get::<_, String>(6)?).unwrap_or(StepStatus::Failed),
                    input: r.get(7)?,
                    output: r.get(8)?,
                    branch: r.get::<_, Option<String>>(9)?.as_deref().and_then(|b| match b {
                        "yes" => Some(Branch::Yes),
                        "no" => Some(Branch::No),
                        _ => None,
                    }),
                    passes: r.get(10)?,
                    truncated: r.get::<_, i64>(11)? == 1,
                    error: r.get(12)?,
                    started: r.get(13)?,
                    ended: r.get(14)?,
                    label: r.get(15)?,
                    phase: r.get(16)?,
                })
            },
        )
        .optional()
        .map_err(Into::into)
    })
}

fn find_request(store: &Store, workflow: &str, request: &str) -> Result<Option<String>> {
    store.with_immediate(|tx| {
        tx.query_row(
            "SELECT id FROM workflow_steps WHERE workflow_id = ?1 AND request_id = ?2",
            params![workflow, request],
            |r| r.get(0),
        )
        .optional()
        .map_err(Into::into)
    })
}

fn solo_attempt(store: &Store, workflow: &str, node: &str) -> Result<i64> {
    let count: i64 = store.with_immediate(|tx| {
        Ok(tx.query_row("SELECT COALESCE(MAX(attempt), 0) FROM workflow_steps WHERE workflow_id = ?1 AND node_id = ?2 AND run_id IS NULL", params![workflow, node], |r| r.get(0))?)
    })?;
    Ok(count + 1)
}

fn upstream_text(store: &Store, workflow: &str, graph: &Graph, node: &str) -> Result<Option<String>> {
    let incoming: Vec<String> =
        graph.edges.iter().filter(|edge| edge.to == node).map(|edge| edge.from.clone()).collect();
    if incoming.is_empty() {
        return Ok(None);
    }
    let mut parts = Vec::new();
    for from in incoming {
        let output: Option<String> = store.with_immediate(|tx| {
            Ok(tx
                .query_row(
                    "SELECT output FROM workflow_steps WHERE workflow_id = ?1 AND node_id = ?2 AND status = 'done' ORDER BY ended_at DESC, id DESC LIMIT 1",
                    params![workflow, from],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()?
                .flatten())
        })?;
        let Some(output) = output else { return Ok(None) };
        parts.push(output);
    }
    Ok(Some(parts.join("\n\n")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, node: &str, status: StepStatus, error: Option<&str>) -> StepRow {
        StepRow {
            id: id.into(),
            node_id: node.into(),
            attempt: 1,
            request_id: id.into(),
            kind: "agent".into(),
            bot: None,
            status,
            input: String::new(),
            output: None,
            branch: None,
            passes: 1,
            truncated: false,
            error: error.map(str::to_owned),
            started: None,
            ended: None,
            label: None,
            phase: None,
        }
    }

    #[test]
    fn a_retried_step_that_succeeds_finishes_the_run() {
        let steps = [row("1", "a", StepStatus::Failed, Some("boom")), row("2", "a", StepStatus::Done, None)];
        assert_eq!(outcome(false, &steps), (RunStatus::Done, None));
        let steps = [row("1", "a", StepStatus::Stopped, None), row("2", "a", StepStatus::Done, None)];
        assert_eq!(outcome(false, &steps), (RunStatus::Done, None));
        let steps = [row("1", "a", StepStatus::Done, None), row("2", "b", StepStatus::Failed, Some("boom"))];
        assert_eq!(outcome(false, &steps), (RunStatus::Failed, Some("boom".into())));
        let steps = [row("1", "a", StepStatus::Done, None), row("2", "b", StepStatus::Stopped, None)];
        assert_eq!(outcome(false, &steps), (RunStatus::Stopped, None));
        let steps = [row("1", "a", StepStatus::Stopped, None), row("2", "b", StepStatus::Failed, Some("boom"))];
        assert_eq!(outcome(false, &steps), (RunStatus::Failed, Some("boom".into())));
        let steps = [row("1", "a", StepStatus::Failed, Some("boom"))];
        assert_eq!(outcome(true, &steps), (RunStatus::Stopped, Some("boom".into())));
    }

    #[test]
    fn rows_created_out_of_attempt_order_still_end_on_the_latest_attempt() {
        let attempt = |id, node, n, status, error| StepRow { attempt: n, ..row(id, node, status, error) };
        let rows = vec![
            attempt("z", "a", 2, StepStatus::Done, None),
            attempt("b1", "b", 1, StepStatus::Done, None),
            attempt("y", "a", 1, StepStatus::Failed, Some("boom")),
        ];
        let rows = in_attempt_order(rows);
        let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["y", "b1", "z"]);
        assert_eq!(outcome(false, &rows), (RunStatus::Done, None));
    }

    #[test]
    fn an_awaiting_review_run_blocks_another_start() {
        let hub = crate::chat::calls::context::tests::hub();
        hub.store.save_bot(&crate::chat::calls::context::tests::bot("owner", "Owner", "/tmp")).unwrap();
        let wf = hub.workflows.create(&hub, "Review Gate", None, None, None, Some("owner")).unwrap();
        let wf_id = wf["workflow"]["id"].as_str().unwrap().to_owned();
        let graph: Graph = serde_json::from_value(json!({
            "nodes": [
                {"id": "t", "kind": "trigger", "at": {"x": 80, "y": 80}, "fields": {"trigger": "manual"}},
                {"id": "p", "kind": "approval", "at": {"x": 380, "y": 80}, "fields": {"question": "Ship it?"}}
            ],
            "edges": [{"id": "t>p:text", "from": "t", "to": "p", "type": "text"}]
        }))
        .unwrap();
        hub.workflows.save(&hub, &wf_id, 1, &graph).unwrap();
        let started = start_with_context(
            &hub,
            &wf_id,
            "req-awaiting-1",
            None,
            RunSource::Manual,
            "First",
            None,
            &RunContext { task_id: Some("task-1".into()), ..Default::default() },
        )
        .unwrap();
        let run_id = started["run"]["id"].as_str().unwrap().to_owned();
        assert_eq!(started["run"]["status"], "approval");
        hub.store
            .with_immediate(|tx| {
                Ok(tx.execute("UPDATE workflow_runs SET status = 'awaitingReview' WHERE id = ?1", [&run_id])?)
            })
            .unwrap();
        assert_eq!(open_run(&hub.store, &wf_id).unwrap().as_deref(), Some(run_id.as_str()));
        let detail = run_detail(&hub, &run_id).unwrap();
        assert_eq!(detail["run"]["status"], "awaitingReview");
        assert_eq!(detail["run"]["taskId"], json!("task-1"));
        for page in
            [all_runs_page(&hub.store, 20, None, None).unwrap(), runs_page(&hub.store, &wf_id, 20, None, None).unwrap()]
        {
            let listed = page["runs"][0].clone();
            assert_eq!(listed["id"], json!(run_id));
            assert_eq!(listed["workflowTitle"], json!("Review Gate"));
            assert_eq!(listed["taskId"], json!("task-1"));
        }
        let before: i64 = hub
            .store
            .with_immediate(|tx| {
                Ok(tx.query_row("SELECT COUNT(*) FROM workflow_runs WHERE workflow_id = ?1", [&wf_id], |r| r.get(0))?)
            })
            .unwrap();
        let second = start_with_context(
            &hub,
            &wf_id,
            "req-awaiting-2",
            None,
            RunSource::Manual,
            "Second",
            None,
            &RunContext::default(),
        );
        assert!(second.is_err(), "an awaiting-review run must not be started twice");
        let after: i64 = hub
            .store
            .with_immediate(|tx| {
                Ok(tx.query_row("SELECT COUNT(*) FROM workflow_runs WHERE workflow_id = ?1", [&wf_id], |r| r.get(0))?)
            })
            .unwrap();
        assert_eq!(after, before);
    }

    #[test]
    fn approval_step_posts_chat_card_survives_expire_and_settles_bidirectionally() {
        let hub = crate::chat::calls::context::tests::hub();
        hub.store.save_bot(&crate::chat::calls::context::tests::bot("owner", "Owner", "/tmp")).unwrap();
        let wf = hub.workflows.create(&hub, "Deploy Gate", None, None, None, Some("owner")).unwrap();
        let wf_id = wf["workflow"]["id"].as_str().unwrap().to_owned();
        let graph: Graph = serde_json::from_value(json!({
            "nodes": [
                {"id": "t", "kind": "trigger", "at": {"x": 80, "y": 80}, "fields": {"trigger": "manual"}},
                {"id": "p", "kind": "approval", "at": {"x": 380, "y": 80}, "fields": {"question": "Deploy production?"}}
            ],
            "edges": [{"id": "t>p:text", "from": "t", "to": "p", "type": "text"}]
        }))
        .unwrap();
        hub.workflows.save(&hub, &wf_id, 1, &graph).unwrap();

        let started = start_with_context(
            &hub,
            &wf_id,
            "req-approval-1",
            None,
            RunSource::Manual,
            "Release v2",
            None,
            &RunContext::default(),
        )
        .unwrap();
        let run_id = started["run"]["id"].as_str().unwrap().to_owned();
        let step_id =
            started["run"]["steps"].as_array().unwrap().iter().find(|s| s["kind"] == "approval").unwrap()["id"]
                .as_str()
                .unwrap()
                .to_owned();

        let card_id = format!("workflow-approval-{step_id}");
        let card = hub.store.entry(&card_id).expect("chat approval card created");
        assert_eq!(card.bot_id, "owner");
        assert_eq!(card.kind, "notice");
        assert!(card.waits_on_user());
        assert_eq!(card.data["workflowApproval"]["status"], "pending");
        assert_eq!(card.data["workflowApproval"]["question"], "Deploy production?");
        assert_eq!(
            hub.store.expire_pending().unwrap().closed,
            0,
            "workflow approval cards must survive restart expiry"
        );

        hub.workflows.decide(&hub, &step_id, true).unwrap();
        let settled = hub.store.entry(&card_id).expect("card stays in chat");
        assert!(!settled.waits_on_user());
        assert_eq!(settled.data["workflowApproval"]["status"], "approved");

        let detail = run_detail(&hub, &run_id).unwrap();
        assert_eq!(detail["run"]["status"], "done");

        // Rejecting via stop_run also settles open approval card to stopped.
        let second = start_with_context(
            &hub,
            &wf_id,
            "req-approval-2",
            None,
            RunSource::Manual,
            "Release v3",
            None,
            &RunContext::default(),
        )
        .unwrap();
        let run2_id = second["run"]["id"].as_str().unwrap().to_owned();
        let step2_id =
            second["run"]["steps"].as_array().unwrap().iter().find(|s| s["kind"] == "approval").unwrap()["id"]
                .as_str()
                .unwrap()
                .to_owned();
        hub.workflows.stop_run(&hub, &run2_id).unwrap();
        let stopped_card = hub.store.entry(&format!("workflow-approval-{step2_id}")).unwrap();
        assert_eq!(stopped_card.data["workflowApproval"]["status"], "stopped");
    }

    #[test]
    fn graph_run_writes_output_posts_handoff_to_initiator_and_clears_context() {
        let hub = crate::chat::calls::context::tests::hub();
        hub.store.save_bot(&crate::chat::calls::context::tests::bot("initiator", "Initiator", "/repo/init")).unwrap();
        hub.store.save_bot(&crate::chat::calls::context::tests::bot("owner", "Owner", "/repo/owner")).unwrap();
        let wf = hub.workflows.create(&hub, "Release Summary", None, None, None, Some("owner")).unwrap();
        let wf_id = wf["workflow"]["id"].as_str().unwrap().to_owned();
        let graph: Graph = serde_json::from_value(json!({
            "nodes": [
                {"id": "pr", "kind": "prompt", "at": {"x": 320, "y": 80}, "fields": {"text": "Audit complete: all green"}},
                {"id": "out", "kind": "output", "at": {"x": 600, "y": 80}, "fields": {"target": "notify"}}
            ],
            "edges": [
                {"id": "pr>out:text", "from": "pr", "to": "out", "type": "text"}
            ]
        }))
        .unwrap();
        hub.workflows.save(&hub, &wf_id, 1, &graph).unwrap();

        let ctx = RunContext {
            initiator_bot: Some("initiator".into()),
            wake_bot: Some("initiator".into()),
            initiator_cwd: Some("/repo/init".into()),
            paths: vec!["/repo/init/Cargo.toml".into()],
            from_bot_tool: true,
            ..Default::default()
        };
        let detail =
            start_with_context(&hub, &wf_id, "req-handoff-1", None, RunSource::Manual, "Check workspace", None, &ctx)
                .unwrap();
        let run_id = detail["run"]["id"].as_str().unwrap().to_owned();
        assert_eq!(detail["run"]["status"], "done");
        assert_eq!(detail["run"]["output"], "Audit complete: all green");

        let handoff =
            hub.store.entry(&format!("workflow-handoff-{run_id}")).expect("handoff posted to initiating chat");
        assert_eq!(handoff.bot_id, "initiator");
        assert_eq!(handoff.kind, "notice");
        assert_eq!(handoff.data["workflowHandoff"]["status"], "done");
        assert_eq!(handoff.data["workflowHandoff"]["output"], "Audit complete: all green");
        let started_at = handoff.data["workflowHandoff"]["startedAt"].as_i64().expect("startedAt present");
        let ended_at = handoff.data["workflowHandoff"]["endedAt"].as_i64().expect("endedAt present");
        assert!(started_at > 0 && ended_at >= started_at);
        assert_eq!(handoff.data["workflowHandoff"]["durationMs"].as_i64(), Some(ended_at - started_at));
        let events = hub.analytics.take_events();
        assert!(
            events.iter().any(|e| {
                e["event"] == "workflow_run_handoff"
                    && e["properties"]["status"] == "done"
                    && e["properties"]["posted"] == true
                    && e["properties"]["has_duration"] == true
            }),
            "expected workflow_run_handoff analytics event, got {events:?}"
        );
        assert!(load_run_context(&hub.store, &run_id).is_none(), "RunContext is cleaned up at terminal settle");
    }

    #[test]
    fn handoff_duration_ms_derives_clamped_elapsed_only_when_both_timestamps_exist() {
        assert_eq!(handoff_duration_ms(1_000, 42_500), Some(41_500));
        assert_eq!(handoff_duration_ms(1_000, 900), Some(0));
        assert_eq!(handoff_duration_ms(0, 42_500), None);
        assert_eq!(handoff_duration_ms(1_000, 0), None);
    }
}
