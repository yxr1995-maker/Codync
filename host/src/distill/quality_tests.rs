//! Recommendation quality: a skill proposal or a workflow draft is offered only for work the user has asked for
//! more than once and that succeeded each time, says what it is for and how to tell it worked, and stays away for
//! good once the user dismisses it. The contracts that already held (a proposal waits for approval, an existing
//! skill is updated rather than duplicated, failed work leaves nothing) are kept here too.

use super::model::{
    ApprovalPolicy, DedupPolicy, DistillOptions, DraftStatus, ProposalStatus, SkillProposalAction, StepOutcome,
    TaskOutcome, TraceStep, Trajectory, TriggerReason,
};
use super::skill_dedup::build_skill_proposal;
use super::store as distill_store;
use super::workflow_distill::{build_workflow_draft, default_approval_rules};
use super::{approve_skill_proposal, dismiss_skill_proposal, dismiss_workflow_draft, distill_trajectory};
use crate::hub::Hub;
use crate::market;
use crate::remote::identity::Identity;
use crate::store::{BotConfig, Store};
use crate::workflows::NodeKind;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("codync-distill-quality-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn setup_hub() -> (Arc<Hub>, TempDirGuard) {
    let dir = TempDirGuard::new();
    let store = Store::open(Path::new(":memory:")).expect("memory store");
    for id in ["bot-a", "bot-b"] {
        let cfg: BotConfig = serde_json::from_value(json!({"id": id, "name": id, "backend": "claude", "cwd": dir.0}))
            .expect("bot config");
        store.save_bot(&cfg).expect("save bot");
    }
    let hub = Hub::new(
        store,
        "distill-quality-test".into(),
        Identity::load_or_create(&dir.0).expect("identity"),
        "tok".into(),
        0,
    );
    (hub, dir)
}

fn step(id: &str, tool: &str, kind: &str, title: &str, input: &str, outcome: StepOutcome) -> TraceStep {
    TraceStep {
        id: id.into(),
        bot_id: None,
        tool: tool.into(),
        tool_kind: kind.into(),
        title: title.into(),
        input: input.into(),
        output: if outcome == StepOutcome::Succeeded { "ok".into() } else { "exit 1".into() },
        outcome,
        is_rollback: false,
        attempt_group: None,
    }
}

/// Building the weekly report: four successful steps, one of them sending mail outside.
fn weekly_report(task: &str, outcome: TaskOutcome) -> Trajectory {
    Trajectory {
        task_id: task.into(),
        bot_id: "bot-a".into(),
        title: "Send the weekly report".into(),
        brief: "Build the weekly report from the numbers in data.csv and mail it to the team".into(),
        result: if outcome == TaskOutcome::Done { "Report mailed to the team".into() } else { String::new() },
        outcome,
        steps: vec![
            step("1", "read_file", "read", "Read data", "data.csv", StepOutcome::Succeeded),
            step("2", "edit_file", "edit", "Write the report", "report.md", StepOutcome::Succeeded),
            step("3", "shell", "execute", "Export the PDF", "pandoc report.md -o report.pdf", StepOutcome::Succeeded),
            step("4", "shell", "execute", "Mail it", "mail -a report.pdf team@example.com", StepOutcome::Succeeded),
        ],
        tags: Vec::new(),
    }
}

fn both() -> DistillOptions {
    DistillOptions::default()
}

// ---- Only repeated, successful work is recommended ----

/// The first time work is done, however long, nothing is suggested: one task says nothing about what the user
/// will want again.
#[test]
fn a_single_completed_task_recommends_nothing() {
    let (hub, _dir) = setup_hub();
    let first = distill_trajectory(&hub, &weekly_report("t1", TaskOutcome::Done), &both()).expect("first");
    assert!(!first.triggered, "a first-time task must not recommend: {:?}", first.reasons);
    assert!(first.skill_proposal.is_none() && first.workflow_draft.is_none());
    assert!(distill_store::list_skill_proposals(&hub.store).expect("list").is_empty());
    assert!(distill_store::list_workflow_drafts(&hub.store).expect("list").is_empty());
}

/// An elaborate first task — many steps, a failure recovered from — is still one task.
#[test]
fn an_elaborate_first_task_recommends_nothing() {
    let (hub, _dir) = setup_hub();
    let mut traj = weekly_report("t1", TaskOutcome::Done);
    traj.steps.push(step("5", "shell", "execute", "Mail it", "mail", StepOutcome::Failed));
    traj.steps.push(step("6", "shell", "execute", "Mail it", "mail -a report.pdf", StepOutcome::Succeeded));
    let out = distill_trajectory(&hub, &traj, &both()).expect("distill");
    assert!(!out.triggered, "many steps and a recovery are still one task: {:?}", out.reasons);
}

/// The same work done twice, both times successfully, is offered once, for the user to approve.
#[test]
fn the_same_successful_work_twice_is_offered_for_approval() {
    let (hub, _dir) = setup_hub();
    distill_trajectory(&hub, &weekly_report("t1", TaskOutcome::Done), &both()).expect("first");
    let second = distill_trajectory(&hub, &weekly_report("t2", TaskOutcome::Done), &both()).expect("second");
    assert!(second.triggered);
    assert!(
        second.reasons.iter().any(|r| matches!(r, TriggerReason::RepeatedPattern { occurrences: 2 })),
        "{:?}",
        second.reasons
    );
    let proposal = second.skill_proposal.as_ref().expect("a skill is proposed");
    assert_eq!(proposal.status, ProposalStatus::Pending);
    assert_eq!(second.workflow_draft.as_ref().expect("a draft is suggested").status, DraftStatus::Draft);
    assert!(market::skills(&hub.store).is_empty(), "nothing is written before the user approves");
}

/// Running the same task again (its report delivered twice, a retry) is not a second time.
#[test]
fn counting_the_same_task_twice_is_not_repetition() {
    let (hub, _dir) = setup_hub();
    distill_trajectory(&hub, &weekly_report("t1", TaskOutcome::Done), &both()).expect("first");
    let again = distill_trajectory(&hub, &weekly_report("t1", TaskOutcome::Done), &both()).expect("same task");
    assert!(!again.triggered, "{:?}", again.reasons);
}

/// Work that was asked for twice but failed one of the two times has not been shown to work.
#[test]
fn work_repeated_but_once_failed_is_not_recommended() {
    let (hub, _dir) = setup_hub();
    distill_trajectory(&hub, &weekly_report("t1", TaskOutcome::Failed), &both()).expect("failed first");
    let second = distill_trajectory(&hub, &weekly_report("t2", TaskOutcome::Done), &both()).expect("then a success");
    assert!(!second.triggered, "one success is one success: {:?}", second.reasons);
    let third = distill_trajectory(&hub, &weekly_report("t3", TaskOutcome::Done), &both()).expect("a second success");
    assert!(third.triggered, "two successes are a repeat: {:?}", third.reasons);
}

/// A proposal already waiting for this pattern is not joined by a second one on the third run.
#[test]
fn a_third_run_adds_no_second_proposal() {
    let (hub, _dir) = setup_hub();
    distill_trajectory(&hub, &weekly_report("t1", TaskOutcome::Done), &both()).expect("first");
    distill_trajectory(&hub, &weekly_report("t2", TaskOutcome::Done), &both()).expect("second");
    distill_trajectory(&hub, &weekly_report("t3", TaskOutcome::Done), &both()).expect("third");
    let proposals = distill_store::list_skill_proposals(&hub.store).expect("list");
    assert_eq!(proposals.len(), 1, "one waiting proposal per pattern: {proposals:?}");
    assert_eq!(distill_store::list_workflow_drafts(&hub.store).expect("list").len(), 1, "one waiting draft");
}

/// A first task that failed still counts as a first asking when the second one succeeds only if the first one
/// succeeded too — covered above; here: a failed task between two good ones changes nothing.
#[test]
fn a_failed_run_in_between_does_not_reset_or_double_the_count() {
    let (hub, _dir) = setup_hub();
    distill_trajectory(&hub, &weekly_report("t1", TaskOutcome::Done), &both()).expect("first");
    let failed = distill_trajectory(&hub, &weekly_report("t-failed", TaskOutcome::Failed), &both()).expect("failed");
    assert!(!failed.triggered);
    let second = distill_trajectory(&hub, &weekly_report("t2", TaskOutcome::Done), &both()).expect("second");
    assert!(second.triggered, "the second success is still the second success");
}

// ---- What is offered says what it is for and how to tell it worked ----

/// The skill's description says when to use it, in the user's own words from the task, not a fixed phrase.
#[test]
fn the_description_names_when_to_use_the_skill_from_the_task() {
    let (hub, _dir) = setup_hub();
    distill_trajectory(&hub, &weekly_report("t1", TaskOutcome::Done), &both()).expect("first");
    let second = distill_trajectory(&hub, &weekly_report("t2", TaskOutcome::Done), &both()).expect("second");
    let proposal = second.skill_proposal.expect("proposed");
    assert!(
        !proposal.description.starts_with("Use when handling:"),
        "the description is written for this task, not stamped from a template: {}",
        proposal.description
    );
    assert!(
        proposal.description.to_lowercase().contains("weekly report"),
        "it says what the work is: {}",
        proposal.description
    );
    assert!(!proposal.description.contains("Tools:"), "a tool list is not when to use it: {}", proposal.description);
}

/// The instructions are a procedure someone can follow: what it needs, what to do in order, and how to tell it
/// worked — not a list of step titles with the commands that happened to be typed.
#[test]
fn the_instructions_give_what_it_needs_the_steps_and_how_to_check_the_result() {
    let (hub, _dir) = setup_hub();
    distill_trajectory(&hub, &weekly_report("t1", TaskOutcome::Done), &both()).expect("first");
    let second = distill_trajectory(&hub, &weekly_report("t2", TaskOutcome::Done), &both()).expect("second");
    let body = second.skill_proposal.expect("proposed").instructions;
    assert!(body.contains("## When to use"), "says when: {body}");
    assert!(body.contains("## You need"), "says what it needs: {body}");
    assert!(body.contains("data.csv"), "names the input the work took: {body}");
    assert!(body.contains("## Steps"), "has steps: {body}");
    assert!(body.contains("## Check"), "says how to check: {body}");
    assert!(body.contains("Report mailed to the team"), "the check is the result the user saw: {body}");
    assert!(body.contains("mail"), "the steps keep the commands that worked: {body}");
    assert!(!body.contains("1. **Read data** (`data.csv`)"), "steps are not a title next to the raw input: {body}");
}

/// A task in Chinese is written up in Chinese.
#[test]
fn a_chinese_task_is_written_up_in_chinese() {
    let (_hub, _dir) = setup_hub();
    let traj = Trajectory {
        task_id: "zh-1".into(),
        bot_id: "bot-a".into(),
        title: "发送周报".into(),
        brief: "从 data.csv 汇总本周数据并生成周报，然后发给团队".into(),
        result: "周报已发送".into(),
        outcome: TaskOutcome::Done,
        steps: vec![
            step("1", "read_file", "read", "读取数据", "data.csv", StepOutcome::Succeeded),
            step("2", "shell", "execute", "发送周报", "mail report.pdf", StepOutcome::Succeeded),
        ],
        tags: Vec::new(),
    };
    let proposal = build_skill_proposal(&traj, &second_decision(), &[], &DedupPolicy::default(), 1);
    assert!(proposal.description.contains("周报"), "{}", proposal.description);
    assert!(!proposal.description.starts_with("Use when handling:"), "{}", proposal.description);
    assert!(proposal.instructions.contains("## 使用时机"), "{}", proposal.instructions);
}

/// What was tried and failed is kept as a warning, not as a step to follow.
#[test]
fn a_failed_attempt_becomes_a_warning_and_not_a_step() {
    let (hub, _dir) = setup_hub();
    distill_trajectory(&hub, &weekly_report("t1", TaskOutcome::Done), &both()).expect("first");
    let mut traj = weekly_report("t2", TaskOutcome::Done);
    traj.steps.push(step("5", "shell", "execute", "Mail it", "sendmail -t", StepOutcome::Failed));
    traj.steps.push(step(
        "6",
        "shell",
        "execute",
        "Mail it",
        "mail -a report.pdf team@example.com",
        StepOutcome::Succeeded,
    ));
    let second = distill_trajectory(&hub, &traj, &both()).expect("second");
    let body = second.skill_proposal.expect("proposed").instructions;
    assert!(body.contains("## Watch out"), "failed attempts are kept apart from the steps: {body}");
    assert!(body.contains("sendmail -t"), "the warning names what went wrong: {body}");
}

// ---- A workflow draft is the task, not a replay of its tool calls ----

/// The draft runs the task as the user asked for it, once, and tells them it is done: it is not one agent step
/// per tool call the bot happened to make.
#[test]
fn a_draft_runs_the_task_as_asked_and_does_not_replay_tool_calls() {
    let (hub, _dir) = setup_hub();
    distill_trajectory(&hub, &weekly_report("t1", TaskOutcome::Done), &both()).expect("first");
    let second = distill_trajectory(&hub, &weekly_report("t2", TaskOutcome::Done), &both()).expect("second");
    let draft = second.workflow_draft.expect("a draft");
    let agents: Vec<_> = draft.graph.nodes.iter().filter(|n| n.kind == NodeKind::Agent).collect();
    assert_eq!(agents.len(), 1, "one step does the work: {:?}", draft.script);
    let task = agents[0].fields.get("task").and_then(|v| v.as_str()).expect("a task");
    assert!(task.contains("Build the weekly report"), "the step is given the task as asked: {task}");
    assert!(!task.contains("Read data"), "it is not told to read a file as its whole job: {task}");
    assert!(draft.graph.nodes.iter().any(|n| n.kind == NodeKind::Trigger), "it can be started");
    assert!(draft.graph.nodes.iter().any(|n| n.kind == NodeKind::Output), "it says when it is done");
    assert!(!draft.enabled && draft.status == DraftStatus::Draft, "it waits for the user");
}

/// The task mails something outside, so the draft asks before it runs.
#[test]
fn a_draft_of_work_that_reaches_outside_asks_before_it_runs() {
    let (hub, _dir) = setup_hub();
    distill_trajectory(&hub, &weekly_report("t1", TaskOutcome::Done), &both()).expect("first");
    let second = distill_trajectory(&hub, &weekly_report("t2", TaskOutcome::Done), &both()).expect("second");
    let draft = second.workflow_draft.expect("a draft");
    assert!(
        draft.graph.nodes.iter().any(|n| n.kind == NodeKind::Approval),
        "mailing the team is not something to do unwatched: {}",
        draft.script
    );
}

/// Work that only touches files in the project is not made to stop for an approval.
#[test]
fn a_draft_of_work_that_stays_inside_does_not_ask() {
    let (hub, _dir) = setup_hub();
    let mut traj = weekly_report("t1", TaskOutcome::Done);
    traj.title = "Tidy the imports".into();
    traj.brief = "Sort the imports of every Swift file in the project and run the linter".into();
    traj.result = "Imports sorted, linter clean".into();
    traj.steps = vec![
        step("1", "shell", "execute", "Find files", "find . -name '*.swift'", StepOutcome::Succeeded),
        step("2", "edit_file", "edit", "Sort imports", "Sources/App.swift", StepOutcome::Succeeded),
        step("3", "shell", "execute", "Lint", "swiftlint lint", StepOutcome::Succeeded),
    ];
    distill_trajectory(&hub, &traj, &both()).expect("first");
    let mut second = traj.clone();
    second.task_id = "t2".into();
    let draft = distill_trajectory(&hub, &second, &both()).expect("second").workflow_draft.expect("a draft");
    assert!(
        draft.graph.nodes.iter().all(|n| n.kind != NodeKind::Approval),
        "work inside the project needs no approval: {}",
        draft.script
    );
}

/// The draft's script is one the canvas can draw, and it passes the workflow checks.
#[test]
fn a_drafts_script_is_valid_and_drawable() {
    let (hub, _dir) = setup_hub();
    distill_trajectory(&hub, &weekly_report("t1", TaskOutcome::Done), &both()).expect("first");
    let second = distill_trajectory(&hub, &weekly_report("t2", TaskOutcome::Done), &both()).expect("second");
    let draft = second.workflow_draft.expect("a draft");
    assert!(crate::workflows::script_draws(&draft.script).expect("parses"), "{}", draft.script);
    crate::workflows::validate(&draft.graph, &|_| crate::workflows::BotState::Ok).expect("a valid graph");
}

// ---- A dismissed suggestion stays away, and can be asked for again ----

/// Dismissing a suggestion is the user's answer for this kind of work: doing it again does not bring the
/// suggestion back.
#[test]
fn a_dismissed_suggestion_does_not_come_back_for_the_same_work() {
    let (hub, _dir) = setup_hub();
    distill_trajectory(&hub, &weekly_report("t1", TaskOutcome::Done), &both()).expect("first");
    let second = distill_trajectory(&hub, &weekly_report("t2", TaskOutcome::Done), &both()).expect("second");
    let proposal = second.skill_proposal.expect("proposed");
    dismiss_skill_proposal(&hub, &proposal.id, Some("not useful"), false).expect("dismissed");

    let third = distill_trajectory(&hub, &weekly_report("t3", TaskOutcome::Done), &both()).expect("third");
    let pending = || distill_store::list_skill_proposals(&hub.store).expect("list");
    assert!(
        !third.skill_proposal.as_ref().is_some_and(|p| p.status == ProposalStatus::Pending),
        "the user already said no to this work: {:?}",
        third.reasons
    );
    assert!(pending().iter().all(|p| p.status != ProposalStatus::Pending), "no new proposal waits for approval");
    assert!(market::skills(&hub.store).is_empty());
}

/// Dismissing the workflow draft is an answer about workflows for this work, not about its skill.
#[test]
fn a_dismissed_draft_does_not_come_back_and_leaves_the_skill_alone() {
    let (hub, _dir) = setup_hub();
    distill_trajectory(&hub, &weekly_report("t1", TaskOutcome::Done), &both()).expect("first");
    let second = distill_trajectory(&hub, &weekly_report("t2", TaskOutcome::Done), &both()).expect("second");
    let draft = second.workflow_draft.expect("a draft");
    dismiss_workflow_draft(&hub, &draft.id, None, false).expect("dismissed");

    let third = distill_trajectory(&hub, &weekly_report("t3", TaskOutcome::Done), &both()).expect("third");
    assert!(
        third.skill_proposal.as_ref().is_some_and(
            |p| p.id == second.skill_proposal.expect("the skill").id && p.status == ProposalStatus::Pending
        ),
        "dismissing the draft leaves its skill waiting: {:?}",
        third.skill_proposal
    );
    assert!(third.workflow_draft.is_none(), "the dismissed draft does not come back: {:?}", third.workflow_draft);
}

/// Another kind of work is not affected by a dismissal.
#[test]
fn a_dismissal_does_not_silence_other_work() {
    let (hub, _dir) = setup_hub();
    distill_trajectory(&hub, &weekly_report("t1", TaskOutcome::Done), &both()).expect("first");
    let second = distill_trajectory(&hub, &weekly_report("t2", TaskOutcome::Done), &both()).expect("second");
    dismiss_skill_proposal(&hub, &second.skill_proposal.expect("proposed").id, None, false).expect("dismissed");
    dismiss_workflow_draft(&hub, &second.workflow_draft.expect("draft").id, None, false).expect("dismissed");

    let mut other = Trajectory {
        task_id: "o1".into(),
        bot_id: "bot-a".into(),
        title: "Translate the release notes".into(),
        brief: "Translate the release notes into Japanese and save them as ja.md".into(),
        result: "ja.md written".into(),
        outcome: TaskOutcome::Done,
        steps: vec![
            step("1", "read_file", "read", "Read notes", "release.md", StepOutcome::Succeeded),
            step("2", "edit_file", "edit", "Write Japanese", "ja.md", StepOutcome::Succeeded),
        ],
        tags: Vec::new(),
    };
    distill_trajectory(&hub, &other, &both()).expect("first other");
    other.task_id = "o2".into();
    let offered = distill_trajectory(&hub, &other, &both()).expect("second other");
    assert!(offered.triggered && offered.skill_proposal.is_some(), "other work is still offered");
}

/// The user can ask for the suggestion again: a forced distill reopens the pattern, and from then on the next
/// time the work is done it is offered as if never dismissed.
#[test]
fn dismissed_work_can_be_offered_again_when_the_user_asks() {
    let (hub, _dir) = setup_hub();
    distill_trajectory(&hub, &weekly_report("t1", TaskOutcome::Done), &both()).expect("first");
    let second = distill_trajectory(&hub, &weekly_report("t2", TaskOutcome::Done), &both()).expect("second");
    let proposal = second.skill_proposal.expect("proposed");
    dismiss_skill_proposal(&hub, &proposal.id, None, false).expect("dismissed");
    distill_trajectory(&hub, &weekly_report("t3", TaskOutcome::Done), &both()).expect("stays away");

    let reopened =
        distill_trajectory(&hub, &weekly_report("t4", TaskOutcome::Done), &DistillOptions { force: true, ..both() })
            .expect("asked again");
    assert!(
        reopened.skill_proposal.as_ref().is_some_and(|p| p.status == ProposalStatus::Pending),
        "asking for it again offers it: {:?}",
        reopened.reasons
    );
    let after = distill_trajectory(&hub, &weekly_report("t5", TaskOutcome::Done), &both()).expect("offered again");
    assert!(
        after.skill_proposal.as_ref().is_some_and(|p| p.status == ProposalStatus::Pending),
        "once reopened, the work is offered like any other: {:?}",
        after.reasons
    );
}

// ---- Contracts that already held, kept ----

#[test]
fn an_existing_skill_for_the_same_work_is_updated_not_duplicated() {
    let (hub, _dir) = setup_hub();
    let existing = market::add_custom_skill(
        &hub.store,
        "Send the weekly report",
        "When the weekly report has to go out",
        "1. Ask finance for the numbers first.",
        None,
    )
    .expect("existing skill");
    let _cleanup = RemoveOnDrop(existing.dir());
    distill_trajectory(&hub, &weekly_report("t1", TaskOutcome::Done), &both()).expect("first");
    let second = distill_trajectory(&hub, &weekly_report("t2", TaskOutcome::Done), &both()).expect("second");
    let proposal = second.skill_proposal.expect("proposed");
    assert!(
        matches!(&proposal.action, SkillProposalAction::UpdateExisting { target_skill, .. } if *target_skill == existing.id),
        "the skill that already covers this work is updated: {:?}",
        proposal.action
    );
    assert_eq!(market::skills(&hub.store).len(), 1, "no second skill for the same work");
    let on_disk = std::fs::read_to_string(existing.dir().join("SKILL.md")).expect("read");
    assert_eq!(
        market::skill_body(&on_disk).trim(),
        "1. Ask finance for the numbers first.",
        "not changed before approval"
    );
}

#[test]
fn failed_or_stopped_work_leaves_nothing_behind() {
    let (hub, _dir) = setup_hub();
    for outcome in [TaskOutcome::Failed, TaskOutcome::Stopped, TaskOutcome::Running] {
        let out =
            distill_trajectory(&hub, &weekly_report(&format!("t-{outcome:?}"), outcome), &both()).expect("distill");
        assert!(!out.triggered, "{outcome:?} must not recommend");
    }
    assert!(distill_store::list_skill_proposals(&hub.store).expect("list").is_empty());
    assert!(distill_store::list_workflow_drafts(&hub.store).expect("list").is_empty());
    assert!(market::skills(&hub.store).is_empty());
}

#[test]
fn a_proposal_writes_nothing_until_it_is_approved() {
    let (hub, _dir) = setup_hub();
    distill_trajectory(&hub, &weekly_report("t1", TaskOutcome::Done), &both()).expect("first");
    let second = distill_trajectory(&hub, &weekly_report("t2", TaskOutcome::Done), &both()).expect("second");
    assert!(market::skills(&hub.store).is_empty());
    assert_eq!(
        hub.workflows.list(&hub).expect("workflows")["workflows"],
        json!([]),
        "no workflow is created for a draft"
    );
    let (applied, _skill) =
        approve_skill_proposal(&hub, &second.skill_proposal.expect("proposed").id, None, None, None, &[])
            .expect("approved");
    assert_eq!(applied.status, ProposalStatus::Applied);
    assert_eq!(market::skills(&hub.store).len(), 1);
    let _cleanup = RemoveOnDrop(market::skills(&hub.store)[0].dir());
}

/// A draft the desktop saves stays disabled: the default of the method that saves it must not enable it.
#[tokio::test]
async fn saving_a_draft_without_saying_so_leaves_it_disabled() {
    let (hub, _dir) = setup_hub();
    distill_trajectory(&hub, &weekly_report("t1", TaskOutcome::Done), &both()).expect("first");
    let second = distill_trajectory(&hub, &weekly_report("t2", TaskOutcome::Done), &both()).expect("second");
    let id = second.workflow_draft.expect("draft").id.clone();
    let saved = crate::api::dispatch(
        &hub,
        &crate::api::devices::Caller::Local,
        "distillApproveWorkflowDraft",
        json!({"id": id}),
    )
    .await
    .expect("saved");
    assert_eq!(saved["workflow"]["enabled"], json!(false), "nothing starts until the user turns it on: {saved}");
    let workflows = hub.workflows.list(&hub).expect("workflows")["workflows"].as_array().cloned().expect("list");
    for workflow in workflows {
        let _ = hub.workflows.remove(&hub, workflow["id"].as_str().expect("id"));
    }
}

struct RemoveOnDrop(PathBuf);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn second_decision() -> super::model::TriggerDecision {
    super::model::TriggerDecision {
        triggered: true,
        reasons: vec![TriggerReason::RepeatedPattern { occurrences: 2 }],
        skip_reason: None,
        pattern_fingerprint: String::new(),
        pattern_occurrences: 2,
    }
}

/// The builder alone is still reachable, for callers with a decision of their own.
#[test]
fn the_builders_keep_their_signatures() {
    let (hub, _dir) = setup_hub();
    let decision = second_decision();
    let _ = build_skill_proposal(&weekly_report("t1", TaskOutcome::Done), &decision, &[], &DedupPolicy::default(), 1);
    let policy = ApprovalPolicy { rules: default_approval_rules() };
    let _ = build_workflow_draft(&hub.store, &weekly_report("t1", TaskOutcome::Done), &decision, &policy, 1);
}

/// The same work done with a different tool the second time is still the same work: the pattern is what the
/// user asked for, not which tools the bot happened to pick.
#[test]
fn the_same_work_with_different_tools_is_still_the_same_work() {
    let (hub, _dir) = setup_hub();
    distill_trajectory(&hub, &weekly_report("t1", TaskOutcome::Done), &both()).expect("first");
    let mut second = weekly_report("t2", TaskOutcome::Done);
    second.steps[3] =
        step("4", "shell", "execute", "Mail it", "sendmail -a report.pdf team@example.com", StepOutcome::Succeeded);
    second.steps.push(step("5", "shell", "execute", "Archive it", "cp report.pdf archive/", StepOutcome::Succeeded));
    let out = distill_trajectory(&hub, &second, &both()).expect("second");
    assert!(out.triggered, "a different mail command is still the weekly report: {:?}", out.reasons);
}
