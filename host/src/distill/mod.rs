//! Skill auto-proposal (dedup-first, pending confirmation) and workflow trajectory distillation
//! (success-path pruning, pre-inserted approvals, cross-bot drafts disabled by default).

pub mod model;
pub mod redact;
pub mod skill_dedup;
pub mod store;
pub mod trigger;
pub mod workflow_distill;

#[cfg(test)]
mod quality_tests;
#[cfg(test)]
mod tests;

use crate::hub::Hub;
use crate::market::{self, Installed};
use crate::store::now_ms;
use crate::workflows::BotState;
use anyhow::{Result, anyhow, bail, ensure};
use model::{
    DistillOptions, DistillOutcome, DistillTarget, DraftStatus, ProposalStatus, SkillProposal, SkillProposalAction,
    SkipReason, TaskOutcome, Trajectory, WorkflowDraft,
};
use redact::{sanitize_markdown, sanitize_single_line, validate_node_id, validate_record_id};
use serde_json::{Value, json};
use std::sync::Arc;

/// Evaluates a completed task and keeps a pending Skill proposal and a disabled Workflow draft for it. A task
/// is offered only when it succeeded and the same kind of work has succeeded before (`model::TriggerPolicy`),
/// and not when the user dismissed a suggestion for it.
///
/// Never modifies formal `SKILL.md` files and never activates a workflow.
pub fn distill_trajectory(hub: &Hub, trajectory: &Trajectory, options: &DistillOptions) -> Result<DistillOutcome> {
    let now = now_ms();
    let fingerprint = trigger::pattern_fingerprint(trajectory);
    // Only a task that did something counts as one of the times this kind of work succeeded: one that only
    // read, searched or thought is recorded nowhere, so it never brings a suggestion closer.
    let prior_count = if trajectory.outcome == TaskOutcome::Done
        && trigger::count_tool_steps(&trajectory.steps) > 0
        && trigger::did_something(trajectory)
    {
        store::record_pattern_and_prior_count(&hub.store, &fingerprint, &trajectory.task_id, now)?
    } else {
        store::prior_success_count(&hub.store, &fingerprint, &trajectory.task_id)?
    };
    let decision = trigger::evaluate_trigger(trajectory, prior_count, &options.trigger_policy);
    if !decision.triggered {
        return Ok(DistillOutcome {
            triggered: false,
            reasons: decision.reasons,
            skip_reason: decision.skip_reason,
            pattern_fingerprint: decision.pattern_fingerprint,
            pattern_occurrences: decision.pattern_occurrences,
            skill_proposal: None,
            workflow_draft: None,
        });
    }

    // Asking for suggestions again is how a pattern the user once dismissed is reopened: after a forced
    // distill, the next time the work succeeds it is offered as if never dismissed.
    if options.force {
        store::allow_pattern_again(&hub.store, &fingerprint)?;
    }
    // The user's earlier answer stands until then.
    let dismissed = store::dismissed_for(&hub.store, &fingerprint)?;
    let wants_skill = options.targets.contains(&DistillTarget::Skill) && (options.force || !dismissed.skill);
    let wants_workflow = options.targets.contains(&DistillTarget::Workflow) && (options.force || !dismissed.workflow);
    if !options.targets.is_empty() && !wants_skill && !wants_workflow {
        return Ok(DistillOutcome {
            triggered: true,
            reasons: decision.reasons,
            skip_reason: Some(SkipReason::Dismissed),
            pattern_fingerprint: decision.pattern_fingerprint,
            pattern_occurrences: decision.pattern_occurrences,
            skill_proposal: None,
            workflow_draft: None,
        });
    }

    let skill_proposal = if wants_skill {
        let existing = if options.force {
            None
        } else {
            store::find_pending_skill_proposal_for_pattern(&hub.store, &fingerprint)?
        };
        if let Some(found) = existing {
            Some(found)
        } else {
            let local_skills = skill_dedup::scan_local_skills(&hub.store);
            let proposal =
                skill_dedup::build_skill_proposal(trajectory, &decision, &local_skills, &options.dedup_policy, now);
            store::save_skill_proposal(&hub.store, &proposal)?;
            emit_distill_event(hub, "skillProposalCreated", &proposal.id, None);
            Some(proposal)
        }
    } else {
        None
    };

    let workflow_draft = if wants_workflow {
        let existing =
            if options.force { None } else { store::find_open_workflow_draft_for_pattern(&hub.store, &fingerprint)? };
        if let Some(found) = existing {
            Some(found)
        } else {
            let draft = workflow_distill::build_workflow_draft(
                &hub.store,
                trajectory,
                &decision,
                &options.approval_policy,
                now,
            )?;
            store::save_workflow_draft(&hub.store, &draft)?;
            emit_distill_event(hub, "workflowDraftCreated", &draft.id, None);
            Some(draft)
        }
    } else {
        None
    };

    Ok(DistillOutcome {
        triggered: true,
        reasons: decision.reasons,
        skip_reason: None,
        pattern_fingerprint: decision.pattern_fingerprint,
        pattern_occurrences: decision.pattern_occurrences,
        skill_proposal,
        workflow_draft,
    })
}

/// Best-effort hook invoked when a work task completes (`Done`).
pub fn on_task_finished(hub: &Hub, bot_id: &str, task_id: &str) {
    let trajectory = match trigger::extract_task_trajectory(&hub.store, bot_id, task_id) {
        Ok(t) => t,
        Err(error) => {
            tracing::warn!(
                bot = bot_id,
                task = task_id,
                error = format!("{error:#}"),
                "distill trajectory extract failed"
            );
            return;
        }
    };
    if let Err(error) = distill_trajectory(hub, &trajectory, &DistillOptions::default()) {
        tracing::warn!(bot = bot_id, task = task_id, error = format!("{error:#}"), "distill trajectory failed");
    }
}

/// Approves a pending Skill proposal and atomically writes/updates the target `SKILL.md`.
pub fn approve_skill_proposal(
    hub: &Arc<Hub>,
    id: &str,
    name: Option<&str>,
    description: Option<&str>,
    instructions: Option<&str>,
    enable_for_bots: &[String],
) -> Result<(SkillProposal, Value)> {
    validate_record_id(id)?;
    let mut proposal = store::get_skill_proposal(&hub.store, id)?.ok_or_else(|| anyhow!("skill proposal not found"))?;
    ensure!(proposal.status == ProposalStatus::Pending, "skill proposal is already {:?}", proposal.status);

    let effective_name = name.map_or_else(|| proposal.name.clone(), |v| sanitize_single_line(v, 64));
    let effective_desc = description.map_or_else(|| proposal.description.clone(), |v| sanitize_single_line(v, 1024));
    let custom_instructions = instructions.map(|v| sanitize_markdown(v, 64 * 1024));

    let skill = match &proposal.action {
        SkillProposalAction::CreateNew { suggested_slug } => {
            market::validate_skill_id(suggested_slug)?;
            let body = custom_instructions.as_deref().unwrap_or(&proposal.instructions);
            market::apply_distilled_skill_create(
                &hub.store,
                Some(suggested_slug),
                &effective_name,
                &effective_desc,
                body,
            )?
        }
        SkillProposalAction::UpdateExisting { target_skill, patch_markdown, .. } => {
            market::validate_skill_id(target_skill)?;
            let existing = market::skills(&hub.store)
                .into_iter()
                .find(|s| s.id == *target_skill)
                .ok_or_else(|| anyhow!("target skill `{target_skill}` no longer exists"))?;
            let next_body = if let Some(override_body) = custom_instructions.as_deref() {
                override_body.to_owned()
            } else {
                let raw = std::fs::read_to_string(existing.dir().join("SKILL.md")).unwrap_or_default();
                let current_body = market::skill_body(&raw);
                skill_dedup::merge_skill_body(current_body, patch_markdown)
            };
            market::apply_distilled_skill_update(
                &hub.store,
                target_skill,
                name.map(|_| effective_name.as_str()),
                description.map(|_| effective_desc.as_str()),
                &next_body,
            )?
        }
    };

    if !enable_for_bots.is_empty() {
        let skill_ids = [skill.id.clone()];
        for bot_id in enable_for_bots {
            if workflow_distill::is_valid_workflow_agent_bot(&hub.store, bot_id) {
                market::turn_on(hub, Installed::Skills, &skill_ids, Some(bot_id))?;
            }
        }
    }

    let now = now_ms();
    proposal.status = ProposalStatus::Applied;
    proposal.name = effective_name;
    proposal.description = effective_desc;
    if let Some(custom) = custom_instructions {
        proposal.instructions = custom;
    }
    proposal.applied_skill_id = Some(skill.id.clone());
    proposal.applied_at = Some(now);
    proposal.updated_at = now;
    store::save_skill_proposal(&hub.store, &proposal)?;
    emit_distill_event(hub, "skillProposalApplied", &proposal.id, Some(&skill.id));
    Ok((proposal, skill.public()))
}

/// The user says no to a suggested skill. That skill stops waiting, and no skill is suggested again for this
/// same kind of work until the user asks for it again ([`store::allow_pattern_again`]). Other kinds of work
/// are not affected. The answer is kept whether the proposal is kept as dismissed or deleted (`delete`).
pub fn dismiss_skill_proposal(
    hub: &Hub,
    id: &str,
    reason: Option<&str>,
    delete: bool,
) -> Result<Option<SkillProposal>> {
    validate_record_id(id)?;
    let mut proposal = store::get_skill_proposal(&hub.store, id)?.ok_or_else(|| anyhow!("skill proposal not found"))?;
    ensure!(proposal.status != ProposalStatus::Applied, "applied skill proposal cannot be dismissed");
    store::mark_dismissed(
        &hub.store,
        &proposal.pattern_fingerprint,
        store::Dismissed { skill: true, workflow: false },
    )?;
    if delete {
        store::delete_skill_proposal(&hub.store, id)?;
        emit_distill_event(hub, "skillProposalDismissed", id, None);
        return Ok(None);
    }
    let now = now_ms();
    proposal.status = ProposalStatus::Dismissed;
    proposal.dismiss_reason = reason.map(|r| sanitize_single_line(r, 240)).filter(|r| !r.is_empty());
    proposal.updated_at = now;
    store::save_skill_proposal(&hub.store, &proposal)?;
    emit_distill_event(hub, "skillProposalDismissed", id, None);
    Ok(Some(proposal))
}

/// Approves a Workflow draft, optionally creating it disabled (`enable=false`) or activating it (`enable=true`).
pub fn approve_workflow_draft(
    hub: &Hub,
    id: &str,
    title: Option<&str>,
    enable: bool,
) -> Result<(WorkflowDraft, Value)> {
    validate_record_id(id)?;
    let mut draft = store::get_workflow_draft(&hub.store, id)?.ok_or_else(|| anyhow!("workflow draft not found"))?;
    ensure!(draft.status == DraftStatus::Draft, "workflow draft is already {:?}", draft.status);

    let mut all_bots = draft.cross_bot_ids.clone();
    all_bots.extend(workflow_distill::collect_graph_bot_ids(&draft.graph));
    workflow_distill::validate_cross_bot_ids(&hub.store, &all_bots)?;
    for node in &draft.graph.nodes {
        validate_node_id(&node.id)?;
    }
    crate::workflows::validate(&draft.graph, &|bot_id| {
        if workflow_distill::is_valid_workflow_agent_bot(&hub.store, bot_id) { BotState::Ok } else { BotState::Missing }
    })?;

    let effective_title =
        title.map(|t| sanitize_single_line(t, 120)).filter(|t| !t.is_empty()).unwrap_or_else(|| draft.title.clone());

    let detail = if let Some(existing_wf_id) =
        draft.workflow_id.clone().filter(|wf_id| crate::workflows::exists(&hub.store, wf_id).unwrap_or(false))
    {
        if effective_title != draft.title {
            hub.workflows.rename(hub, &existing_wf_id, &effective_title)?;
        }
        if enable {
            hub.workflows.set_enabled(hub, &existing_wf_id, true)?;
        }
        hub.workflows.workflow(hub, &existing_wf_id, false)?
    } else if enable {
        hub.workflows.create(hub, &effective_title, Some(draft.graph.clone()), None, None, None)?
    } else {
        hub.workflows.create_draft(hub, &effective_title, Some(draft.graph.clone()), None, None, None)?
    };

    let wf = detail["workflow"].clone();
    let wf_id = wf["id"].as_str().map(str::to_owned).ok_or_else(|| anyhow!("created workflow missing id"))?;
    let now = now_ms();
    draft.workflow_id = Some(wf_id.clone());
    draft.title = effective_title;
    draft.enabled = enable;
    draft.status = if enable { DraftStatus::Activated } else { DraftStatus::Draft };
    draft.activated_at = enable.then_some(now);
    draft.updated_at = now;
    store::save_workflow_draft(&hub.store, &draft)?;
    emit_distill_event(
        hub,
        if enable { "workflowDraftActivated" } else { "workflowDraftMaterialized" },
        &draft.id,
        Some(&wf_id),
    );
    Ok((draft, wf))
}

pub fn dismiss_workflow_draft(
    hub: &Hub,
    id: &str,
    reason: Option<&str>,
    delete: bool,
) -> Result<Option<WorkflowDraft>> {
    validate_record_id(id)?;
    let mut draft = store::get_workflow_draft(&hub.store, id)?.ok_or_else(|| anyhow!("workflow draft not found"))?;
    if draft.status == DraftStatus::Activated {
        bail!("activated workflow draft cannot be dismissed");
    }
    store::mark_dismissed(&hub.store, &draft.pattern_fingerprint, store::Dismissed { skill: false, workflow: true })?;
    if let Some(wf_id) = draft.workflow_id.take() {
        let _ = hub.workflows.remove(hub, &wf_id);
    }
    if delete {
        store::delete_workflow_draft(&hub.store, id)?;
        emit_distill_event(hub, "workflowDraftDismissed", id, None);
        return Ok(None);
    }
    let now = now_ms();
    draft.status = DraftStatus::Dismissed;
    draft.enabled = false;
    draft.dismiss_reason = reason.map(|r| sanitize_single_line(r, 240)).filter(|r| !r.is_empty());
    draft.updated_at = now;
    store::save_workflow_draft(&hub.store, &draft)?;
    emit_distill_event(hub, "workflowDraftDismissed", id, None);
    Ok(Some(draft))
}

fn emit_distill_event(hub: &Hub, change: &str, id: &str, target_id: Option<&str>) {
    let payload = json!({
        "type": "distill",
        "change": change,
        "id": id,
        "targetId": target_id,
    });
    hub.emit_workflow(payload);
}
