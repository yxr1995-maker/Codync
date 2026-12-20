//! Tools a bot on this computer uses to read and rewrite its own workflows.

use super::model::Graph;
use super::service::Workflows;
use super::store;
use crate::agent::bot::Cmd;
use crate::chat::own_action::{APPROVAL_TIMEOUT, MAX_CARD_DETAIL};
use crate::hub::Hub;
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::oneshot;
use uuid::Uuid;

pub const INSTRUCTIONS: &str = "Workflows you created on this computer are graphs you can also read and rewrite as a script. list_workflows and read_workflow show only yours. save_workflow and run_workflow wait for the user to allow them, and a new workflow starts enabled unless `draft: true` is passed (disabled drafts may reference other bots and stay disabled until enabled by the user). Without `draft: true`, every agent() call names your own bot; an empty or another bot's id is refused. When executing workflow steps, let the workflow engine invoke subsequent steps rather than messaging downstream workflow bots with message_bot. Use list_workflows and read_workflow before changing one. save_workflow sends the whole script and the revision you read; a conflict means someone else saved first, so read it again. A save changes the next run, not the one already going. Do not put webhook secrets in the script. In a thread the user opened beside one workflow to build it, these tools work on that workflow only: read_workflow without an id reads it and lists the bots on this computer, and its agent() calls may name any of those bots. Keep the script one the canvas can draw: the shape read_workflow gives, one `// @node` line and one `await agent(botId, text, { label })` per step, a step's task at the start of its text (\"Task\\n\\n\" + step1); save_workflow refuses any other. Save once the user has said what to change.";

pub fn tools() -> Value {
    json!([
        {"name":"list_workflows","description":"List this bot's workflows.","inputSchema":{"type":"object","properties":{}}},
        {"name":"read_workflow","description":"Read one of this bot's workflows, including its script and revision.","inputSchema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}},
        {"name":"save_workflow","description":"Replace one of this bot's scripts, after the user allows it. Send baseRevision from read_workflow. Omit id to create one.","inputSchema":{"type":"object","properties":{"id":{"type":"string"},"baseRevision":{"type":"integer"},"script":{"type":"string"},"title":{"type":"string"},"draft":{"type":"boolean","description":"Save as a disabled draft workflow (enabled=false). Drafts may reference other valid bots on this computer and remain disabled until explicitly enabled."},"triggers":{"type":"array","items":{"type":"object"},"description":"The workflow's triggers, each {\"id\":\"t1\",\"kind\":\"trigger\",\"at\":{\"x\":80,\"y\":80},\"fields\":{\"trigger\":\"manual\"}} (\"schedule\" or \"webhook\" in the place of \"manual\"); left out, they stay as they are"}},"required":["script"]}},
        {"name":"run_workflow","description":"Start one of this bot's workflows, after the user allows it. Fails when one run is already open.","inputSchema":{"type":"object","properties":{"id":{"type":"string"},"input":{"type":"string","description":"Task text or initial payload passed to the workflow run."},"paths":{"type":"array","items":{"type":"string"},"description":"Optional target repository/file paths to carry into every workflow step's context."},"cwd":{"type":"string","description":"Optional working directory path to carry into workflow step context."}},"required":["id"]}}
    ])
}

/// Whose workflows a caller's tools reach: a bot's own, or the one workflow a thread was opened to build.
enum Scope<'a> {
    Owner(&'a str),
    Bound(String),
}

fn scope<'a>(hub: &Hub, bot: &'a str) -> Result<Scope<'a>> {
    let workflow = hub.store.bot(bot)?.filter(|row| !row.deleted).and_then(|row| row.config.workflow);
    Ok(workflow.map_or(Scope::Owner(bot), Scope::Bound))
}

pub async fn call(workflows: &Workflows, hub: &Arc<Hub>, bot: &str, name: &str, args: &Value) -> Result<Value> {
    match scope(hub, bot)? {
        Scope::Owner(bot) => owned(workflows, hub, bot, name, args).await,
        Scope::Bound(workflow) => bound(workflows, hub, bot, &workflow, name, args).await,
    }
}

/// The tools of a thread building `workflow`: that workflow only, whoever owns it, its steps on any bot here.
async fn bound(
    workflows: &Workflows,
    hub: &Arc<Hub>,
    thread: &str,
    workflow: &str,
    name: &str,
    args: &Value,
) -> Result<Value> {
    if let Some(id) = args["id"].as_str().filter(|id| !id.is_empty() && *id != workflow) {
        bail!("this thread builds one workflow ({workflow}), not {id}");
    }
    match name {
        "list_workflows" => Ok(json!({"workflows": [workflows.workflow(hub, workflow, false)?["workflow"].clone()]})),
        "read_workflow" => {
            let mut read = workflows.workflow(hub, workflow, false)?;
            read["bots"] = Value::Array(step_bots(hub)?);
            Ok(read)
        }
        "save_workflow" => {
            let script = args["script"].as_str().context("`script` is required")?;
            if !super::script::draws(script)? {
                bail!(
                    "the canvas can't draw this script, so the user couldn't edit it there: keep the shape read_workflow \
                     gave, one `// @node` line and one `await agent(botId, text, {{ label }})` per step, with a step's \
                     task at the start of its text (`\"Task\\n\\n\" + step1`), not in the options"
                );
            }
            let names = named_bots(hub, script)?;
            let base = args["baseRevision"].as_i64().context("`baseRevision` is required")?;
            // Everything is checked before the card: the user is never asked for a save that then fails.
            let triggers = triggers_of(args)?;
            let title = args["title"].as_str().unwrap_or("Workflow");
            confirm(
                hub,
                thread,
                format!("Save workflow {title}"),
                format!(
                    "Replace this workflow's script ({len} characters). Its steps message {names}.\n\n{script}",
                    len = script.chars().count(),
                    names = if names.is_empty() { "no bot".to_owned() } else { names.join(", ") },
                    script = clip(script)
                ),
            )
            .await?;
            workflows.save_script(hub, workflow, base, Some(script), triggers.as_ref())
        }
        "run_workflow" => {
            ensure_enabled_for_tool_run(hub, workflow, None)?;
            confirm(
                hub,
                thread,
                "Run this workflow".to_owned(),
                "Start this workflow. It can message the bots in its steps, including their tools and computer use."
                    .into(),
            )
            .await?;
            let (input, ctx) = run_args_and_context(hub, thread, args);
            super::start_run_with_context(hub, workflow, &Uuid::new_v4().to_string(), None, &input, &ctx)
        }
        _ => bail!("unknown workflow tool"),
    }
}

/// The bots a step may name: this computer's, not its threads, groups or the box of threads without a bot.
fn step_bots(hub: &Hub) -> Result<Vec<Value>> {
    Ok(hub
        .store
        .bots()?
        .into_iter()
        .filter(|row| {
            !row.deleted && !row.config.plain && !row.config.plan && !row.config.is_group() && !row.config.is_thread()
        })
        .map(|row| json!({"id": row.config.id, "name": row.config.name}))
        .collect())
}

/// The names of the bots `script`'s steps message, each checked to be one a step may name.
fn named_bots(hub: &Hub, script: &str) -> Result<Vec<String>> {
    let bots = step_bots(hub)?;
    let mut names = Vec::new();
    for id in super::script::agent_ids(script)? {
        let Some(bot) = bots.iter().find(|bot| bot["id"] == id.as_str()) else {
            bail!("agent() names {id}, which isn't a bot on this computer: read_workflow lists them");
        };
        let name = bot["name"].as_str().unwrap_or(&id).to_owned();
        if !names.contains(&name) {
            names.push(name);
        }
    }
    Ok(names)
}

async fn owned(workflows: &Workflows, hub: &Arc<Hub>, bot: &str, name: &str, args: &Value) -> Result<Value> {
    match name {
        "list_workflows" => {
            let rows = store::list_owned(&hub.store, bot)?;
            let workflows: Vec<_> = rows.into_iter().filter(|row| !row.is_null()).collect();
            Ok(json!({"workflows": workflows}))
        }
        "read_workflow" => {
            let id = required(args, "id")?;
            require_owner(hub, bot, id)?;
            workflows.workflow(hub, id, false)
        }
        "save_workflow" => {
            let script = args["script"].as_str().context("`script` is required")?;
            let draft = args["draft"].as_bool().unwrap_or(false);
            let title = args["title"].as_str().unwrap_or("Workflow");
            if draft {
                let names = named_bots(hub, script)?;
                let bots_summary = if names.is_empty() { "no bot".to_owned() } else { names.join(", ") };
                if let Some(id) = args["id"].as_str() {
                    require_owner(hub, bot, id)?;
                    let (summary, _) = store::load(&hub.store, id)?.context("workflow not found")?;
                    if summary["enabled"].as_bool().unwrap_or(false) {
                        bail!("only disabled draft workflows may reference other bots");
                    }
                    let base = args["baseRevision"].as_i64().context("`baseRevision` is required")?;
                    confirm(
                        hub,
                        bot,
                        format!("Save draft workflow {title}"),
                        format!(
                            "Replace this disabled draft workflow's script ({len} characters). Its steps message {bots_summary}.\n\n{script}",
                            len = script.chars().count(),
                            script = clip(script)
                        ),
                    )
                    .await?;
                    workflows.save_script(hub, id, base, Some(script), triggers_of(args)?.as_ref())
                } else {
                    confirm(
                        hub,
                        bot,
                        format!("Save draft workflow {title}"),
                        format!(
                            "Create this workflow as a disabled draft ({len} characters). Its steps message {bots_summary}. It stays disabled until explicitly enabled.\n\n{script}",
                            len = script.chars().count(),
                            script = clip(script)
                        ),
                    )
                    .await?;
                    workflows.create_draft(hub, title, None, Some(script), triggers_of(args)?, Some(bot))
                }
            } else {
                own_agents(script, bot)?;
                if let Some(id) = args["id"].as_str() {
                    require_owner(hub, bot, id)?;
                    let base = args["baseRevision"].as_i64().context("`baseRevision` is required")?;
                    confirm(
                        hub,
                        bot,
                        format!("Save workflow {title}"),
                        format!(
                            "Replace this workflow's script ({len} characters). It stays available to you.\n\n{script}",
                            len = script.chars().count(),
                            script = clip(script)
                        ),
                    )
                    .await?;
                    workflows.save_script(hub, id, base, Some(script), triggers_of(args)?.as_ref())
                } else {
                    confirm(
                        hub,
                        bot,
                        format!("Save workflow {title}"),
                        format!(
                            "Create this workflow ({len} characters). It starts enabled.\n\n{script}",
                            len = script.chars().count(),
                            script = clip(script)
                        ),
                    )
                    .await?;
                    workflows.create(hub, title, None, Some(script), triggers_of(args)?, Some(bot))
                }
            }
        }
        "run_workflow" => {
            let id = required(args, "id")?;
            require_owner(hub, bot, id)?;
            ensure_enabled_for_tool_run(hub, id, Some(bot))?;
            let title =
                store::load(&hub.store, id)?.map(|(summary, _)| summary["title"].as_str().unwrap_or(id).to_owned());
            let title = title.unwrap_or_else(|| id.to_owned());
            confirm(
                hub,
                bot,
                format!("Run workflow {title}"),
                "Start this workflow. It can message the bots in its steps, including their tools and computer use."
                    .into(),
            )
            .await?;
            let (input, ctx) = run_args_and_context(hub, bot, args);
            super::start_run_with_context(hub, id, &Uuid::new_v4().to_string(), None, &input, &ctx)
        }
        _ => bail!("unknown workflow tool"),
    }
}

fn require_owner(hub: &Hub, bot: &str, id: &str) -> Result<()> {
    match store::owner(&hub.store, id)? {
        Some(owner) if owner == bot => Ok(()),
        _ => bail!(
            "workflow not found among yours: for another bot's workflow, ask that bot with message_bot to run it with \
             its own run_workflow"
        ),
    }
}

fn own_agents(script: &str, bot: &str) -> Result<()> {
    if super::script::agent_ids(script)?.iter().any(|id| id != bot) {
        bail!("Name your own bot in agent()");
    }
    Ok(())
}

async fn confirm(hub: &Hub, bot: &str, title: String, detail: String) -> Result<()> {
    let (reply, answer) = oneshot::channel();
    hub.send_cmd(bot, Cmd::Approve { title, detail: clip(&detail), reply, allow_idle: false })?;
    match tokio::time::timeout(APPROVAL_TIMEOUT, answer).await {
        Ok(Ok(true)) => Ok(()),
        Ok(_) => bail!("the user didn't allow this change; nothing changed"),
        Err(_) => bail!("the user didn't answer the approval card in time; nothing changed"),
    }
}

fn clip(text: &str) -> String {
    let mut count = 0usize;
    let mut end = text.len();
    for (index, ch) in text.char_indices() {
        let next = count + ch.len_utf16();
        if next > MAX_CARD_DETAIL.saturating_sub(1) {
            end = index;
            break;
        }
        count = next;
    }
    if end == text.len() { text.to_owned() } else { format!("{}…", &text[..end]) }
}

fn required<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args[key].as_str().filter(|s| !s.is_empty()).with_context(|| format!("`{key}` is required"))
}

fn triggers_of(args: &Value) -> Result<Option<Graph>> {
    if args.get("triggers").is_none() || args["triggers"].is_null() {
        return Ok(None);
    }
    let nodes = serde_json::from_value(args["triggers"].clone()).context("`triggers` is invalid")?;
    Ok(Some(Graph { nodes, edges: Vec::new(), strokes: Vec::new() }))
}

/// Normalizes `input` (plain string, `{"input": ...}` JSON wrapper, object, or `task`/`prompt`/`message` fallback)
/// along with optional `paths` / `path` and `cwd` metadata across bot tool, API RPC, and MCP callers.
pub fn parse_run_args(args: &Value) -> (String, Vec<String>, Option<String>) {
    let mut paths = Vec::new();
    let mut cwd = non_empty_str(&args["cwd"]).map(str::to_owned);
    collect_paths_from_value(args, &mut paths);

    let input_val = &args["input"];
    let input = match input_val {
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.starts_with('{')
                && let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed)
            {
                let nested = Value::Object(map);
                collect_paths_from_value(&nested, &mut paths);
                if cwd.is_none() {
                    cwd = non_empty_str(&nested["cwd"]).map(str::to_owned);
                }
                if is_input_wrapper(&nested) {
                    stringified_field(&nested["input"]).unwrap_or_default()
                } else {
                    s.clone()
                }
            } else {
                s.clone()
            }
        }
        Value::Object(_) => {
            collect_paths_from_value(input_val, &mut paths);
            if cwd.is_none() {
                cwd = non_empty_str(&input_val["cwd"]).map(str::to_owned);
            }
            if is_input_wrapper(input_val) {
                stringified_field(&input_val["input"]).unwrap_or_default()
            } else {
                input_val.to_string()
            }
        }
        Value::Null => ["task", "prompt", "message"]
            .iter()
            .find_map(|k| args.get(*k).and_then(stringified_field))
            .unwrap_or_default(),
        other => other.to_string(),
    };
    (input, paths, cwd)
}

fn non_empty_str(val: &Value) -> Option<&str> {
    val.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn stringified_field(val: &Value) -> Option<String> {
    match val {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

fn is_input_wrapper(val: &Value) -> bool {
    let Some(map) = val.as_object() else { return false };
    map.contains_key("input") && map.keys().all(|k| matches!(k.as_str(), "input" | "paths" | "path" | "cwd"))
}

fn push_unique_path(paths: &mut Vec<String>, candidate: &str) {
    let trimmed = candidate.trim();
    if !trimmed.is_empty() && !paths.iter().any(|existing| existing == trimmed) {
        paths.push(trimmed.to_owned());
    }
}

fn collect_paths_from_value(val: &Value, paths: &mut Vec<String>) {
    if let Some(arr) = val["paths"].as_array() {
        for item in arr {
            if let Some(s) = item.as_str() {
                push_unique_path(paths, s);
            }
        }
    }
    if let Some(single) = val["path"].as_str() {
        push_unique_path(paths, single);
    }
}

fn run_args_and_context(hub: &Hub, caller: &str, args: &Value) -> (String, super::RunContext) {
    let (input, paths, arg_cwd) = parse_run_args(args);
    let cfg = hub.store.bot(caller).ok().flatten().map(|b| b.config);
    let initiator_bot = cfg.as_ref().and_then(|c| c.thread_of.as_deref()).unwrap_or(caller).to_owned();
    let wake_thread = cfg.as_ref().filter(|c| c.is_thread()).map(|c| c.id.clone());
    let initiator_cwd = arg_cwd.or_else(|| cfg.as_ref().map(|c| c.cwd.trim().to_owned()).filter(|s| !s.is_empty()));
    let ctx = super::RunContext {
        task_id: cfg
            .as_ref()
            .filter(|c| c.is_thread())
            .and_then(|c| crate::chat::work::card_task(&hub.store, c))
            .map(|(task_id, _)| task_id),
        initiator_bot: Some(initiator_bot.clone()),
        wake_bot: Some(initiator_bot),
        wake_thread,
        initiator_cwd,
        paths,
        from_bot_tool: true,
        allow_async_wake: false,
    };
    (input, ctx)
}

fn ensure_enabled_for_tool_run(hub: &Hub, workflow: &str, caller_owner: Option<&str>) -> Result<()> {
    let Some((summary, _graph)) = store::load(&hub.store, workflow)? else {
        bail!("workflow not found");
    };
    if summary["enabled"].as_bool().unwrap_or(false) {
        return Ok(());
    }
    let Some(bot) = caller_owner else {
        return Ok(());
    };
    let script = summary["script"].as_str().unwrap_or("");
    let cross_bot =
        !script.is_empty() && super::script::agent_ids(script).map_or(true, |ids| ids.iter().any(|id| id != bot));
    if cross_bot {
        bail!("Enable this draft workflow before running it");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::identity::Identity;
    use crate::store::{BotConfig, Store};

    fn arrays_have_items(value: &Value, path: &str) {
        match value {
            Value::Object(map) => {
                if map.get("type").and_then(Value::as_str) == Some("array") {
                    assert!(
                        map.get("items").is_some_and(Value::is_object),
                        "{path} is an array without a schema in `items`: {value}"
                    );
                }
                for (key, child) in map {
                    arrays_have_items(child, &format!("{path}.{key}"));
                }
            }
            Value::Array(items) => {
                for (index, item) in items.iter().enumerate() {
                    arrays_have_items(item, &format!("{path}[{index}]"));
                }
            }
            _ => {}
        }
    }

    #[test]
    fn every_workflow_tool_array_declares_item_schema() {
        let listed = tools();
        arrays_have_items(&listed, "tools");
        let save_workflow = listed
            .as_array()
            .expect("tools")
            .iter()
            .find(|tool| tool["name"] == "save_workflow")
            .expect("save_workflow");
        assert_eq!(save_workflow["inputSchema"]["properties"]["triggers"]["items"], json!({"type": "object"}));
    }

    fn hub() -> Arc<Hub> {
        let dir = std::env::temp_dir().join(format!("codync-wf-tools-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("a temp dir");
        let store = Store::open(&dir.join("t.db")).expect("a store");
        Hub::new(store, "host".into(), Identity::load_or_create(&dir).expect("an identity"), "t".into(), 0)
    }

    fn bot(hub: &Hub, cfg: Value) {
        let cfg: BotConfig = serde_json::from_value(cfg).expect("a bot config");
        hub.store.save_bot(&cfg).expect("saved");
    }

    #[tokio::test]
    async fn a_thread_building_a_workflow_reaches_that_one_only() {
        let hub = hub();
        bot(&hub, json!({"id": "dev", "name": "Dev", "backend": "claude", "cwd": "/tmp"}));
        let made = hub.workflows.create(&hub, "Mine", None, None, None, None).expect("created");
        let id = made["workflow"]["id"].as_str().expect("an id").to_owned();
        let other = hub.workflows.create(&hub, "Other", None, None, None, None).expect("created");
        let other = other["workflow"]["id"].as_str().expect("an id").to_owned();
        bot(
            &hub,
            json!({"id": "thread-1", "name": "t", "backend": "claude", "cwd": "/tmp", "threadOf": "dev", "workflow": id}),
        );

        let read = call(&hub.workflows, &hub, "thread-1", "read_workflow", &json!({})).await.expect("read");
        assert_eq!(read["workflow"]["id"], id.as_str());
        assert_eq!(read["bots"], json!([{"id": "dev", "name": "Dev"}]));
        let listed = call(&hub.workflows, &hub, "thread-1", "list_workflows", &json!({})).await.expect("listed");
        assert_eq!(listed["workflows"].as_array().map(Vec::len), Some(1));
        assert!(call(&hub.workflows, &hub, "thread-1", "read_workflow", &json!({"id": other})).await.is_err());
        // A bot's own tools still see only its own workflows, and a person's isn't one.
        let own = call(&hub.workflows, &hub, "dev", "list_workflows", &json!({})).await.expect("listed");
        assert_eq!(own["workflows"], json!([]));
    }

    #[test]
    fn a_step_names_a_bot_on_this_computer() {
        let hub = hub();
        bot(&hub, json!({"id": "dev", "name": "Dev", "backend": "claude", "cwd": "/tmp"}));
        let script = |bot: &str| {
            let graph: Graph = serde_json::from_value(json!({
                "nodes": [
                    {"id": "t1", "kind": "trigger", "at": {"x": 0, "y": 0}, "fields": {"trigger": "manual"}},
                    {"id": "a1", "kind": "agent", "at": {"x": 400, "y": 0}, "fields": {"botId": bot, "task": "Hi"}}
                ],
                "edges": [{"id": "t1-a1", "from": "t1", "to": "a1", "type": "text"}]
            }))
            .expect("a graph");
            super::super::script::generate("T", &graph)
        };
        assert_eq!(named_bots(&hub, &script("dev")).expect("named"), vec!["Dev".to_owned()]);
        assert!(named_bots(&hub, &script("nobody")).is_err());
        assert!(super::super::script::draws(&script("dev")).expect("read"));
        // A task in the options instead of the text leaves the canvas nothing to draw.
        let decided = "export const meta = {\n  name: \"T\",\n  description: \"\"\n}\n\nexport default async function ({ agent, args }) {\n  // @node a1\n  const step1 = await agent(\"dev\", args.input, { label: \"Agent\", task: \"Hi\" })\n  return step1\n}\n";
        assert!(!super::super::script::draws(decided).expect("read"));
    }

    #[test]
    fn save_workflow_schema_declares_draft_boolean_and_named_bots_rejects_invalid() {
        let listed = tools();
        let save_workflow = listed
            .as_array()
            .expect("tools")
            .iter()
            .find(|tool| tool["name"] == "save_workflow")
            .expect("save_workflow");
        assert_eq!(save_workflow["inputSchema"]["properties"]["draft"]["type"], json!("boolean"));

        let hub = hub();
        bot(&hub, json!({"id": "dev", "name": "Dev", "backend": "claude", "cwd": "/tmp"}));
        bot(&hub, json!({"id": "qa", "name": "QA", "backend": "claude", "cwd": "/tmp"}));
        bot(&hub, json!({"id": "deleted-bot", "name": "Old", "backend": "claude", "cwd": "/tmp"}));
        hub.store.delete_bot("deleted-bot").expect("delete");
        bot(&hub, json!({"id": "grp", "name": "Team", "kind": "group", "members": ["dev"], "backend": "claude"}));
        bot(&hub, json!({"id": "plain-box", "name": "Plain", "backend": "claude", "cwd": "/tmp", "plain": true}));
        bot(&hub, json!({"id": "thread-1", "name": "Th", "backend": "claude", "cwd": "/tmp", "threadOf": "dev"}));
        bot(&hub, json!({"id": "plan-solo", "name": "Plan", "backend": "claude", "cwd": "/tmp", "plan": true}));
        bot(
            &hub,
            json!({"id": "thread-plan", "name": "PlanTh", "backend": "claude", "cwd": "/tmp", "threadOf": "dev", "plan": true}),
        );

        let script = "export const meta = {\n  name: \"Cross\",\n  description: \"\"\n}\n\nexport default async function ({ agent }) {\n  const s1 = await agent(\"dev\", \"Step 1\", { label: \"Step 1\" })\n  const s2 = await agent(\"qa\", s1, { label: \"Step 2\" })\n  return s2\n}\n";
        assert_eq!(named_bots(&hub, script).expect("valid cross-bot"), vec!["Dev".to_owned(), "QA".to_owned()]);
        let allowed_ids: Vec<String> = step_bots(&hub)
            .expect("step_bots")
            .into_iter()
            .filter_map(|v| v["id"].as_str().map(str::to_owned))
            .collect();
        assert_eq!(allowed_ids, vec!["dev".to_owned(), "qa".to_owned()]);

        for bad in ["missing-bot", "deleted-bot", "grp", "plain-box", "thread-1", "plan-solo", "thread-plan"] {
            let bad_script = format!(
                "export const meta = {{\n  name: \"Bad\",\n  description: \"\"\n}}\n\nexport default async function ({{ agent }}) {{\n  return await agent(\"{bad}\", \"Hi\", {{ label: \"Hi\" }})\n}}\n"
            );
            assert!(named_bots(&hub, &bad_script).is_err(), "expected {bad} to be rejected");
        }
    }

    #[test]
    fn create_draft_saves_cross_bot_workflow_disabled() {
        let hub = hub();
        bot(&hub, json!({"id": "dev", "name": "Dev", "backend": "claude", "cwd": "/tmp"}));
        bot(&hub, json!({"id": "qa", "name": "QA", "backend": "claude", "cwd": "/tmp"}));
        let script = "export const meta = {\n  name: \"Cross Draft\",\n  description: \"\"\n}\n\nexport default async function ({ agent }) {\n  const s1 = await agent(\"dev\", \"Build\", { label: \"Build\" })\n  const s2 = await agent(\"qa\", s1, { label: \"Verify\" })\n  return s2\n}\n";
        let created = hub
            .workflows
            .create_draft(&hub, "Cross Draft", None, Some(script), None, Some("dev"))
            .expect("draft created");
        assert_eq!(created["workflow"]["enabled"], json!(false));
        let id = created["workflow"]["id"].as_str().expect("id");
        let (summary, graph) = store::load(&hub.store, id).expect("load").expect("row");
        assert_eq!(summary["enabled"], json!(false));
        assert!(graph.nodes.iter().any(|n| super::super::model::field_str(&n.fields, "botId") == Some("qa")));
    }

    #[test]
    fn parse_run_args_preserves_objects_wrapped_json_paths_and_fallbacks() {
        assert_eq!(parse_run_args(&json!({"input": "Plain request"})), ("Plain request".into(), vec![], None));

        let wrapped = json!({
            "input": "{\"input\":\"Check auth\",\"paths\":[\"/repo/auth.rs\",\"/repo/lib.rs\"],\"cwd\":\"/repo\"}"
        });
        assert_eq!(
            parse_run_args(&wrapped),
            ("Check auth".into(), vec!["/repo/auth.rs".into(), "/repo/lib.rs".into()], Some("/repo".into()))
        );

        let obj = json!({
            "input": {"repo": "/repo", "goal": "audit"},
            "paths": ["/repo/main.rs"],
            "path": "/repo/main.rs"
        });
        let (parsed_input, parsed_paths, _) = parse_run_args(&obj);
        let reparsed: Value = serde_json::from_str(&parsed_input).expect("object serialized, not dropped");
        assert_eq!(reparsed["goal"], "audit");
        assert_eq!(parsed_paths, vec!["/repo/main.rs".to_owned()]);

        let fallback = json!({"task": "Run checks", "path": "/repo/tests.rs", "cwd": "/repo"});
        assert_eq!(
            parse_run_args(&fallback),
            ("Run checks".into(), vec!["/repo/tests.rs".into()], Some("/repo".into()))
        );
    }

    #[tokio::test]
    async fn owned_run_workflow_rejects_disabled_cross_bot_draft() {
        let hub = hub();
        bot(&hub, json!({"id": "dev", "name": "Dev", "backend": "claude", "cwd": "/tmp"}));
        bot(&hub, json!({"id": "qa", "name": "QA", "backend": "claude", "cwd": "/tmp"}));
        let script = "export const meta = {\n  name: \"Cross Draft\",\n  description: \"\"\n}\n\nexport default async function ({ agent }) {\n  return await agent(\"qa\", \"Verify\", { label: \"Verify\" })\n}\n";
        let created = hub
            .workflows
            .create_draft(&hub, "Cross Draft", None, Some(script), None, Some("dev"))
            .expect("draft created");
        let id = created["workflow"]["id"].as_str().expect("id");
        let err = call(&hub.workflows, &hub, "dev", "run_workflow", &json!({"id": id, "input": "go"}))
            .await
            .expect_err("disabled cross-bot draft should be rejected before running");
        assert!(err.to_string().contains("Enable this draft workflow"), "{err}");
    }
}
