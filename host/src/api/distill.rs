//! Host RPC methods for skill auto-proposals and workflow distillation drafts.

use super::str_arg;
use crate::distill::model::{
    ApprovalPolicy, DedupPolicy, DistillOptions, DistillTarget, DraftStatus, ProposalStatus, Trajectory, TriggerPolicy,
};
use crate::distill::redact::validate_record_id;
use crate::distill::{self, store as distill_store, trigger};
use crate::hub::Hub;
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::{Value, json};
use std::ops::ControlFlow;
use std::sync::Arc;

#[cfg(test)]
pub(crate) const METHODS: [&str; 7] = [
    "distillTrajectory",
    "distillList",
    "distillGet",
    "distillApproveSkillProposal",
    "distillDismissSkillProposal",
    "distillApproveWorkflowDraft",
    "distillDismissWorkflowDraft",
];

pub(super) async fn call(hub: &Arc<Hub>, method: &str, b: Value) -> Result<ControlFlow<Value, Value>> {
    let answer = match method {
        "distillTrajectory" => handle_distill_trajectory(hub, b).await?,
        "distillList" => handle_distill_list(hub, &b)?,
        "distillGet" => handle_distill_get(hub, &b)?,
        "distillApproveSkillProposal" => handle_approve_skill(hub, &b).await?,
        "distillDismissSkillProposal" => handle_dismiss_skill(hub, &b)?,
        "distillApproveWorkflowDraft" => handle_approve_workflow(hub, &b)?,
        "distillDismissWorkflowDraft" => handle_dismiss_workflow(hub, &b)?,
        _ => return Ok(ControlFlow::Continue(b)),
    };
    Ok(ControlFlow::Break(answer))
}

async fn handle_distill_trajectory(hub: &Arc<Hub>, b: Value) -> Result<Value> {
    let options = parse_distill_options(&b)?;
    let trajectory = if let Some(raw_traj) = b.get("trajectory").filter(|v| !v.is_null()) {
        let traj: Trajectory = serde_json::from_value(raw_traj.clone()).context("invalid `trajectory`")?;
        validate_trajectory_ids(&traj)?;
        traj
    } else {
        let bot_id = str_arg(&b, "botId")?.trim().to_owned();
        let task_id = str_arg(&b, "taskId")?.trim().to_owned();
        trigger::extract_task_trajectory(&hub.store, &bot_id, &task_id)?
    };
    let hub = hub.clone();
    let outcome =
        tokio::task::spawn_blocking(move || distill::distill_trajectory(&hub, &trajectory, &options)).await??;
    Ok(serde_json::to_value(outcome)?)
}

fn handle_distill_list(hub: &Hub, b: &Value) -> Result<Value> {
    let kind = b["kind"].as_str().unwrap_or("all");
    if !matches!(kind, "all" | "skill" | "workflow") {
        bail!("`kind` must be `all`, `skill`, or `workflow`");
    }
    let status_filter = b["status"].as_str().map(str::trim).filter(|s| !s.is_empty());
    let bot_filter = b["botId"].as_str().map(str::trim).filter(|s| !s.is_empty());

    let skill_proposals = if matches!(kind, "all" | "skill") {
        let mut items = distill_store::list_skill_proposals(&hub.store)?;
        if let Some(bot) = bot_filter {
            items.retain(|item| item.source_bot_id == bot);
        }
        if let Some(status) = status_filter {
            let expected = parse_proposal_status(status)?;
            items.retain(|item| item.status == expected);
        }
        items
    } else {
        Vec::new()
    };

    let workflow_drafts = if matches!(kind, "all" | "workflow") {
        let mut items = distill_store::list_workflow_drafts(&hub.store)?;
        if let Some(bot) = bot_filter {
            items.retain(|item| item.source_bot_id == bot);
        }
        if let Some(status) = status_filter {
            let expected = parse_draft_status(status)?;
            items.retain(|item| item.status == expected);
        }
        items
    } else {
        Vec::new()
    };

    Ok(json!({
        "skillProposals": skill_proposals,
        "workflowDrafts": workflow_drafts,
    }))
}

fn handle_distill_get(hub: &Hub, b: &Value) -> Result<Value> {
    let id = str_arg(b, "id")?.trim();
    validate_record_id(id)?;
    let kind = b["kind"].as_str();
    match kind {
        Some("skill") => {
            let proposal = distill_store::get_skill_proposal(&hub.store, id)?
                .ok_or_else(|| anyhow!("skill proposal not found"))?;
            Ok(json!({ "kind": "skill", "proposal": proposal }))
        }
        Some("workflow") => {
            let draft = distill_store::get_workflow_draft(&hub.store, id)?
                .ok_or_else(|| anyhow!("workflow draft not found"))?;
            Ok(json!({ "kind": "workflow", "draft": draft }))
        }
        Some(_) => bail!("`kind` must be `skill` or `workflow`"),
        None => {
            if let Some(proposal) = distill_store::get_skill_proposal(&hub.store, id)? {
                return Ok(json!({ "kind": "skill", "proposal": proposal }));
            }
            if let Some(draft) = distill_store::get_workflow_draft(&hub.store, id)? {
                return Ok(json!({ "kind": "workflow", "draft": draft }));
            }
            bail!("distill record not found")
        }
    }
}

async fn handle_approve_skill(hub: &Arc<Hub>, b: &Value) -> Result<Value> {
    let id = str_arg(b, "id")?.trim().to_owned();
    validate_record_id(&id)?;
    let name = optional_string_arg(b, "name")?;
    let description = optional_string_arg(b, "description")?;
    let instructions = optional_string_arg(b, "instructions")?;
    let enable_for_bots = parse_enable_for_bots(b)?;
    let hub = hub.clone();
    let (proposal, skill) = tokio::task::spawn_blocking(move || {
        distill::approve_skill_proposal(
            &hub,
            &id,
            name.as_deref(),
            description.as_deref(),
            instructions.as_deref(),
            &enable_for_bots,
        )
    })
    .await??;
    Ok(json!({ "proposal": proposal, "skill": skill }))
}

fn handle_dismiss_skill(hub: &Hub, b: &Value) -> Result<Value> {
    let id = str_arg(b, "id")?.trim();
    let reason = optional_string_arg(b, "reason")?;
    let delete = b["delete"].as_bool().unwrap_or(false);
    match distill::dismiss_skill_proposal(hub, id, reason.as_deref(), delete)? {
        Some(proposal) => Ok(json!({ "deleted": false, "proposal": proposal })),
        None => Ok(json!({ "deleted": true, "id": id })),
    }
}

fn handle_approve_workflow(hub: &Hub, b: &Value) -> Result<Value> {
    let id = str_arg(b, "id")?.trim();
    let title = optional_string_arg(b, "title")?;
    // Saved disabled unless the caller asks otherwise: nothing starts without the user saying so.
    let enable = match b.get("enable") {
        None | Some(Value::Null) => false,
        Some(v) => v.as_bool().ok_or_else(|| anyhow!("`enable` must be a boolean"))?,
    };
    let (draft, workflow) = distill::approve_workflow_draft(hub, id, title.as_deref(), enable)?;
    Ok(json!({ "draft": draft, "workflow": workflow }))
}

fn handle_dismiss_workflow(hub: &Hub, b: &Value) -> Result<Value> {
    let id = str_arg(b, "id")?.trim();
    let reason = optional_string_arg(b, "reason")?;
    let delete = b["delete"].as_bool().unwrap_or(false);
    match distill::dismiss_workflow_draft(hub, id, reason.as_deref(), delete)? {
        Some(draft) => Ok(json!({ "deleted": false, "draft": draft })),
        None => Ok(json!({ "deleted": true, "id": id })),
    }
}

fn validate_trajectory_ids(traj: &Trajectory) -> Result<()> {
    let task_id = traj.task_id.trim();
    let bot_id = traj.bot_id.trim();
    ensure!(
        !task_id.is_empty() && task_id.len() <= 128 && !task_id.contains(['/', '\\', '\0']) && !task_id.contains(".."),
        "invalid `trajectory.taskId`"
    );
    ensure!(
        !bot_id.is_empty() && bot_id.len() <= 128 && !bot_id.contains(['/', '\\', '\0']) && !bot_id.contains(".."),
        "invalid `trajectory.botId`"
    );
    Ok(())
}

fn parse_distill_options(b: &Value) -> Result<DistillOptions> {
    let mut options = DistillOptions::default();
    if let Some(raw_targets) = b.get("targets").filter(|v| !v.is_null()) {
        let arr = raw_targets.as_array().ok_or_else(|| anyhow!("`targets` must be an array"))?;
        let mut parsed = Vec::new();
        for item in arr {
            let target: DistillTarget = serde_json::from_value(item.clone()).context("invalid target in `targets`")?;
            if !parsed.contains(&target) {
                parsed.push(target);
            }
        }
        ensure!(!parsed.is_empty(), "`targets` must not be empty");
        options.targets = parsed;
    }
    if let Some(force) = b.get("force").filter(|v| !v.is_null()) {
        options.force = force.as_bool().ok_or_else(|| anyhow!("`force` must be a boolean"))?;
    }
    if let Some(tp) = b.get("triggerPolicy").filter(|v| !v.is_null()) {
        options.trigger_policy =
            serde_json::from_value::<TriggerPolicy>(tp.clone()).context("invalid `triggerPolicy`")?;
    }
    if let Some(dp) = b.get("dedupPolicy").filter(|v| !v.is_null()) {
        options.dedup_policy = serde_json::from_value::<DedupPolicy>(dp.clone()).context("invalid `dedupPolicy`")?;
    }
    if let Some(ap) = b.get("approvalPolicy").filter(|v| !v.is_null()) {
        options.approval_policy =
            serde_json::from_value::<ApprovalPolicy>(ap.clone()).context("invalid `approvalPolicy`")?;
    }
    Ok(options)
}

fn optional_string_arg(b: &Value, key: &str) -> Result<Option<String>> {
    match b.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_str().map(|s| Some(s.to_owned())).ok_or_else(|| anyhow!("`{key}` must be a string")),
    }
}

fn parse_enable_for_bots(b: &Value) -> Result<Vec<String>> {
    let raw = &b["enableForBots"];
    if raw.is_null() {
        return Ok(Vec::new());
    }
    let items = raw.as_array().ok_or_else(|| anyhow!("`enableForBots` must be an array of bot ids"))?;
    let mut out = Vec::new();
    for item in items {
        let id = item.as_str().ok_or_else(|| anyhow!("`enableForBots` must contain string bot ids"))?.trim();
        if !id.is_empty() && !out.iter().any(|seen| seen == id) {
            out.push(id.to_owned());
        }
    }
    Ok(out)
}

fn parse_proposal_status(raw: &str) -> Result<ProposalStatus> {
    match raw {
        "pending" => Ok(ProposalStatus::Pending),
        "applied" => Ok(ProposalStatus::Applied),
        "dismissed" => Ok(ProposalStatus::Dismissed),
        _ => bail!("invalid skill proposal status `{raw}`"),
    }
}

fn parse_draft_status(raw: &str) -> Result<DraftStatus> {
    match raw {
        "draft" => Ok(DraftStatus::Draft),
        "activated" => Ok(DraftStatus::Activated),
        "dismissed" => Ok(DraftStatus::Dismissed),
        _ => bail!("invalid workflow draft status `{raw}`"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::devices::Caller;
    use crate::api::dispatch;
    use crate::remote::identity::Identity;
    use crate::store::{BotConfig, Scope, Store};
    use std::path::PathBuf;

    struct SkillsCleanup(Vec<String>);

    impl Drop for SkillsCleanup {
        fn drop(&mut self) {
            let root = crate::service::data_dir().join("skills");
            for id in &self.0 {
                let _ = std::fs::remove_dir_all(root.join(id));
            }
        }
    }

    fn setup_hub() -> (Arc<Hub>, PathBuf) {
        let dir = std::env::temp_dir().join(format!("codync-api-distill-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let store = Store::open(std::path::Path::new(":memory:")).expect("open memory store");
        for id in ["bot-a", "bot-b"] {
            let cfg: BotConfig = serde_json::from_value(json!({
                "id": id,
                "name": id,
                "backend": "claude",
                "cwd": dir,
            }))
            .expect("bot config");
            store.save_bot(&cfg).expect("save bot");
        }
        let hub =
            Hub::new(store, "distill-api-test".into(), Identity::load_or_create(&dir).expect("id"), "tok".into(), 0);
        hub.start().expect("start hub");
        (hub, dir)
    }

    #[tokio::test]
    async fn rpc_end_to_end_permissions_and_lifecycle() {
        let (hub, dir) = setup_hub();
        let mut cleanup = SkillsCleanup(Vec::new());
        let tag = uuid::Uuid::new_v4().simple().to_string();

        let screen_caller = Caller::Device { key: "scr".into(), scopes: vec![Scope::Screen] };
        let control_caller = Caller::Device { key: "ctl".into(), scopes: vec![Scope::Control] };
        let pairing_caller = Caller::Pairing { key: "pair".into() };

        for method in METHODS {
            assert!(dispatch(&hub, &screen_caller, method, json!({})).await.is_err(), "{method} must reject Screen");
            assert!(dispatch(&hub, &pairing_caller, method, json!({})).await.is_err(), "{method} must reject Pairing");
        }

        let traj = json!({
            "taskId": format!("task-{tag}"),
            "botId": "bot-a",
            "title": format!("Deploy Service {tag}"),
            "brief": "Build, verify, and deploy microservice release",
            "result": "Deployed cleanly",
            "outcome": "done",
            "steps": [
                {"id": "1", "botId": "bot-a", "tool": "read_file", "toolKind": "read", "title": "Read config", "input": "Cargo.toml", "output": "ok", "outcome": "succeeded"},
                {"id": "2", "botId": "bot-a", "tool": "shell", "toolKind": "execute", "title": "Run tests", "input": "cargo test", "output": "pass", "outcome": "succeeded"},
                {"id": "3", "botId": "bot-b", "tool": "shell", "toolKind": "execute", "title": "Deploy service", "input": "deploy --env prod", "output": "ok", "outcome": "succeeded"},
                {"id": "4", "botId": "bot-b", "tool": "shell", "toolKind": "execute", "title": "Verify health", "input": "curl /health", "output": "200", "outcome": "succeeded"}
            ]
        });

        let first = dispatch(&hub, &control_caller, "distillTrajectory", json!({ "trajectory": traj.clone() }))
            .await
            .expect("control caller allowed");
        assert_eq!(first["triggered"], json!(false), "one task is not a pattern");
        let mut second = traj;
        second["taskId"] = json!(format!("task-{tag}-b"));
        let out = dispatch(&hub, &control_caller, "distillTrajectory", json!({ "trajectory": second }))
            .await
            .expect("control caller allowed");
        assert_eq!(out["triggered"], json!(true));
        let prop_id = out["skillProposal"]["id"].as_str().expect("proposal id").to_owned();
        let draft_id = out["workflowDraft"]["id"].as_str().expect("draft id").to_owned();
        assert_eq!(out["workflowDraft"]["enabled"], json!(false));
        assert_eq!(out["workflowDraft"]["status"], json!("draft"));

        let listed = dispatch(&hub, &Caller::Local, "distillList", json!({"kind": "all", "botId": "bot-a"}))
            .await
            .expect("distillList");
        assert_eq!(listed["skillProposals"].as_array().map(Vec::len), Some(1));
        assert_eq!(listed["workflowDrafts"].as_array().map(Vec::len), Some(1));

        let got = dispatch(&hub, &Caller::Local, "distillGet", json!({"id": draft_id})).await.expect("distillGet");
        assert_eq!(got["kind"], json!("workflow"));
        assert_eq!(got["draft"]["crossBotIds"], json!([]), "the drafted step runs on the bot that did the task");
        assert_eq!(got["draft"]["approvalCheckpoints"][0]["ruleId"], json!("deployment"));

        // Approve skill proposal with Local caller and verify disk write.
        let approved_skill = dispatch(
            &hub,
            &Caller::Local,
            "distillApproveSkillProposal",
            json!({"id": prop_id, "enableForBots": ["bot-a"]}),
        )
        .await
        .expect("approve skill");
        let skill_id = approved_skill["skill"]["id"].as_str().expect("skill id").to_owned();
        cleanup.0.push(skill_id.clone());
        assert_eq!(approved_skill["proposal"]["status"], json!("applied"));
        assert!(crate::service::data_dir().join("skills").join(&skill_id).join("SKILL.md").is_file());

        // Approve workflow draft with explicit enable=true.
        let approved_wf =
            dispatch(&hub, &control_caller, "distillApproveWorkflowDraft", json!({"id": draft_id, "enable": true}))
                .await
                .expect("approve workflow");
        assert_eq!(approved_wf["draft"]["status"], json!("activated"));
        assert_eq!(approved_wf["draft"]["enabled"], json!(true));
        assert_eq!(approved_wf["workflow"]["enabled"], json!(true));

        // Dismissing an already applied/activated record fails cleanly.
        assert!(dispatch(&hub, &Caller::Local, "distillDismissSkillProposal", json!({"id": prop_id})).await.is_err());
        assert!(dispatch(&hub, &Caller::Local, "distillDismissWorkflowDraft", json!({"id": draft_id})).await.is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn rpc_task_extraction_dismiss_and_validation_errors() {
        let (hub, dir) = setup_hub();
        let tag = uuid::Uuid::new_v4().simple().to_string();
        let task_id = format!("task-rpc-{tag}");
        let task_id_second = format!("task-rpc-b-{tag}");
        let thread_id = format!("thread-rpc-{tag}");

        // The same kind of work done twice: only the second completion offers it.
        let task = |id: &str, order: u32| {
            json!({
                "id": id,
                "kind": "work",
                "title": format!("RPC Extract {tag}"),
                "brief": "Build, fix, and test endpoint",
                "status": "done",
                "order": order,
                "thread": thread_id,
                "createdAt": 1000
            })
        };
        hub.store
            .kv_set("work.bot-a", &json!([task(&task_id, 0), task(&task_id_second, 1)]).to_string())
            .expect("save work");

        let lane = crate::store::Lane::main(&thread_id);
        for (idx, (title, kind, status)) in [
            ("Read handler", "read", "done"),
            ("Run test", "execute", "failed"),
            ("Edit handler", "edit", "done"),
            ("Run test again", "execute", "done"),
        ]
        .into_iter()
        .enumerate()
        {
            hub.store
                .insert_entry(
                    &lane,
                    crate::store::EntryKind::Tool,
                    1,
                    &json!({"toolCallId": format!("tc_{idx}"), "title": title, "toolKind": kind, "status": status}),
                )
                .expect("insert tool entry");
        }

        let first = dispatch(&hub, &Caller::Local, "distillTrajectory", json!({"botId": "bot-a", "taskId": task_id}))
            .await
            .expect("distill by taskId");
        assert_eq!(first["triggered"], json!(false), "one task is not a pattern");
        let out =
            dispatch(&hub, &Caller::Local, "distillTrajectory", json!({"botId": "bot-a", "taskId": task_id_second}))
                .await
                .expect("distill by taskId");
        assert_eq!(out["triggered"], json!(true));
        let prop_id = out["skillProposal"]["id"].as_str().expect("prop id").to_owned();
        let draft_id = out["workflowDraft"]["id"].as_str().expect("draft id").to_owned();

        let dismissed_prop = dispatch(
            &hub,
            &Caller::Local,
            "distillDismissSkillProposal",
            json!({"id": prop_id, "reason": "not reusable"}),
        )
        .await
        .expect("dismiss prop");
        assert_eq!(dismissed_prop["deleted"], json!(false));
        assert_eq!(dismissed_prop["proposal"]["status"], json!("dismissed"));

        let deleted_draft =
            dispatch(&hub, &Caller::Local, "distillDismissWorkflowDraft", json!({"id": draft_id, "delete": true}))
                .await
                .expect("delete draft");
        assert_eq!(deleted_draft["deleted"], json!(true));

        for (method, body) in [
            ("distillList", json!({"kind": "invalid"})),
            ("distillList", json!({"status": "bogus"})),
            ("distillGet", json!({"id": "../escape"})),
            ("distillGet", json!({"id": "missing_id"})),
            ("distillApproveWorkflowDraft", json!({"id": "missing_id", "enable": "yes"})),
            ("distillTrajectory", json!({"trajectory": {"taskId": "../bad", "botId": "bot-a"}})),
            ("distillTrajectory", json!({"botId": "bot-a", "taskId": task_id, "targets": []})),
        ] {
            let err = dispatch(&hub, &Caller::Local, method, body).await.expect_err("expected error");
            assert_eq!(crate::api::error_status(&err).0, axum::http::StatusCode::BAD_REQUEST);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
