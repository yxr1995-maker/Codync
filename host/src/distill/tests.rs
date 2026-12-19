use super::model::{
    ApprovalPolicy, ApprovalRule, DedupPolicy, DistillOptions, DistillTarget, DraftStatus, ProposalStatus,
    SkillProposalAction, SkipReason, StepOutcome, TaskOutcome, TraceStep, Trajectory, TriggerPolicy, TriggerReason,
};
use super::redact::{redact_text, sanitize_single_line, validate_node_id, validate_record_id};
use super::skill_dedup::{LocalSkillSnapshot, build_skill_proposal, find_best_match, merge_skill_body};
use super::store as distill_store;
use super::trigger::{evaluate_trigger, extract_task_trajectory};
use super::workflow_distill::{build_workflow_draft, is_valid_workflow_agent_bot, prune_success_path};
use super::{
    approve_skill_proposal, approve_workflow_draft, dismiss_skill_proposal, dismiss_workflow_draft, distill_trajectory,
    on_task_finished,
};
use crate::hub::Hub;
use crate::market;
use crate::remote::identity::Identity;
use crate::store::{BotConfig, EntryKind, Lane, Store};
use crate::workflows::{BotState, NodeKind, field_str, outline_of, script_draws, validate};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct SkillsCleanup(Vec<String>);

impl Drop for SkillsCleanup {
    fn drop(&mut self) {
        let root = crate::service::data_dir().join("skills");
        for id in &self.0 {
            let _ = std::fs::remove_dir_all(root.join(id));
        }
    }
}

fn setup_hub() -> (Arc<Hub>, TempDirGuard) {
    let dir = TempDirGuard::new("codync-distill-test");
    let store = Store::open(Path::new(":memory:")).expect("memory store");
    for id in ["bot-a", "bot-b"] {
        let cfg: BotConfig = serde_json::from_value(json!({
            "id": id,
            "name": id,
            "backend": "claude",
            "cwd": dir.0,
        }))
        .expect("bot config");
        store.save_bot(&cfg).expect("save bot");
    }
    let hub =
        Hub::new(store, "distill-test".into(), Identity::load_or_create(&dir.0).expect("identity"), "tok".into(), 0);
    (hub, dir)
}

fn skills_only() -> DistillOptions {
    DistillOptions { targets: vec![DistillTarget::Skill], ..DistillOptions::default() }
}

fn workflows_only() -> DistillOptions {
    DistillOptions { targets: vec![DistillTarget::Workflow], ..DistillOptions::default() }
}

fn step(id: &str, tool: &str, tool_kind: &str, title: &str, input: &str, outcome: StepOutcome) -> TraceStep {
    TraceStep {
        id: id.into(),
        bot_id: None,
        tool: tool.into(),
        tool_kind: tool_kind.into(),
        title: title.into(),
        input: input.into(),
        output: "ok".into(),
        outcome,
        is_rollback: false,
        attempt_group: None,
    }
}

#[test]
fn trigger_gates_need_done_work_that_succeeded_more_than_once() {
    let policy = TriggerPolicy::default();

    // 1. Failed / Stopped / Running never trigger, even with many steps and rework.
    for outcome in [TaskOutcome::Failed, TaskOutcome::Stopped, TaskOutcome::Running] {
        let traj = Trajectory {
            task_id: "t-non-done".into(),
            bot_id: "bot-a".into(),
            title: "Build release".into(),
            brief: "Run checks and build".into(),
            outcome,
            steps: vec![
                step("1", "shell", "execute", "Compile", "cargo build", StepOutcome::Failed),
                step("2", "edit_file", "edit", "Fix", "src/main.rs", StepOutcome::Succeeded),
                step("3", "shell", "execute", "Compile", "cargo build", StepOutcome::Succeeded),
                step("4", "shell", "execute", "Test", "cargo test", StepOutcome::Succeeded),
                step("5", "shell", "execute", "Package", "cargo package", StepOutcome::Succeeded),
            ],
            ..Trajectory::default()
        };
        let d = evaluate_trigger(&traj, 3, &policy);
        assert!(!d.triggered);
        assert_eq!(d.skip_reason, Some(SkipReason::NotDone));
    }

    // 2. Simple 0-tool Q&A never triggers, even if repeated.
    let qa = Trajectory {
        task_id: "t-qa".into(),
        bot_id: "bot-a".into(),
        title: "Explain Rust ownership".into(),
        brief: "What is borrowing in Rust?".into(),
        outcome: TaskOutcome::Done,
        steps: Vec::new(),
        ..Trajectory::default()
    };
    let d_qa = evaluate_trigger(&qa, 5, &policy);
    assert!(!d_qa.triggered);
    assert_eq!(d_qa.skip_reason, Some(SkipReason::SimpleConversation));

    // 3. Work that only read, searched or thought has no procedure to keep, however often it happens.
    let single_read = Trajectory {
        task_id: "t-read-1".into(),
        bot_id: "bot-a".into(),
        title: "Inspect config".into(),
        brief: "Read Cargo.toml".into(),
        outcome: TaskOutcome::Done,
        steps: vec![step("1", "read_file", "read", "Read Cargo.toml", "Cargo.toml", StepOutcome::Succeeded)],
        ..Trajectory::default()
    };
    let d_single = evaluate_trigger(&single_read, 0, &policy);
    assert!(!d_single.triggered);
    assert_eq!(d_single.skip_reason, Some(SkipReason::NothingToKeep));
    assert!(!evaluate_trigger(&single_read, 3, &policy).triggered, "reading is not a procedure, however often");

    // 4. Multi-step execution is offered on its second success, not its first.
    let multi = Trajectory {
        task_id: "t-multi".into(),
        bot_id: "bot-a".into(),
        title: "Release pipeline".into(),
        brief: "Check, edit, test, and tag release".into(),
        outcome: TaskOutcome::Done,
        steps: vec![
            step("1", "read_file", "read", "Read version", "Cargo.toml", StepOutcome::Succeeded),
            step("2", "edit_file", "edit", "Bump version", "Cargo.toml", StepOutcome::Succeeded),
            step("3", "shell", "execute", "Format check", "cargo fmt --check", StepOutcome::Succeeded),
            step("4", "shell", "execute", "Run tests", "cargo test", StepOutcome::Succeeded),
        ],
        ..Trajectory::default()
    };
    let d_multi_first = evaluate_trigger(&multi, 0, &policy);
    assert!(!d_multi_first.triggered, "one task says nothing about what the user will want again");
    assert_eq!(d_multi_first.skip_reason, Some(SkipReason::BelowThreshold));
    let d_multi = evaluate_trigger(&multi, 1, &policy);
    assert!(d_multi.triggered);
    assert!(matches!(d_multi.reasons.as_slice(), [TriggerReason::RepeatedPattern { occurrences: 2 }]));

    // 5. Recovered rework counts too, but still only on the second success.
    let rework = Trajectory {
        task_id: "t-rework".into(),
        bot_id: "bot-a".into(),
        title: "Fix lint failure".into(),
        brief: "Patch clippy warning".into(),
        outcome: TaskOutcome::Done,
        steps: vec![
            step("1", "shell", "execute", "Clippy", "cargo clippy", StepOutcome::Failed),
            step("2", "edit_file", "edit", "Patch warning", "src/lib.rs", StepOutcome::Succeeded),
            step("3", "shell", "execute", "Clippy", "cargo clippy", StepOutcome::Succeeded),
        ],
        ..Trajectory::default()
    };
    assert_eq!(evaluate_trigger(&rework, 0, &policy).skip_reason, Some(SkipReason::BelowThreshold));
    assert!(evaluate_trigger(&rework, 1, &policy).triggered);

    // 6. Pattern repetition via Hub/KV: 1st skips, re-running same taskId stays un-triggered, 2nd distinct task triggers.
    let (hub, _dir) = setup_hub();
    let opts = DistillOptions::default();
    let r1 = distill_trajectory(&hub, &multi, &opts).expect("first run");
    assert!(!r1.triggered);
    assert_eq!(r1.pattern_occurrences, 1);

    let r1_again = distill_trajectory(&hub, &multi, &opts).expect("idempotent repeat same taskId");
    assert!(!r1_again.triggered);
    assert_eq!(r1_again.pattern_occurrences, 1);

    let mut second_run = multi;
    second_run.task_id = "t-multi-2".into();
    let r2 = distill_trajectory(&hub, &second_run, &opts).expect("second distinct run");
    assert!(r2.triggered);
    assert_eq!(r2.pattern_occurrences, 2);
    assert!(r2.reasons.iter().any(|r| matches!(r, TriggerReason::RepeatedPattern { occurrences: 2 })));
}

#[test]
fn skill_dedup_selects_update_existing_for_english_and_chinese_and_create_new_otherwise() {
    let existing = vec![
        LocalSkillSnapshot {
            id: "release-checklist".into(),
            name: "Release Checklist".into(),
            description: "Checklist for bumping version, running cargo test, and tagging release".into(),
            body: "1. Run tests\n2. Tag release".into(),
        },
        LocalSkillSnapshot {
            id: "codync-deploy-cn".into(),
            name: "代码发布部署检查".into(),
            description: "用于自动执行版本检查、构建测试与生产部署发布前核对".into(),
            body: "1. 检查版本\n2. 构建测试".into(),
        },
    ];
    let policy = DedupPolicy::default();

    let en_match = find_best_match(
        "Release Checklist Verification",
        "Use when bumping version, running cargo test, and tagging release",
        &["release".into(), "cargo".into(), "checklist".into()],
        &existing,
        &policy,
    )
    .expect("english match");
    assert_eq!(en_match.skill_id, "release-checklist");

    let cn_match = find_best_match(
        "发布部署前检查流程",
        "在执行版本检查、构建测试与生产部署发布前使用",
        &["发布".into(), "部署".into(), "测试".into()],
        &existing,
        &policy,
    )
    .expect("chinese match");
    assert_eq!(cn_match.skill_id, "codync-deploy-cn");

    let traj = Trajectory {
        task_id: "t-dup".into(),
        bot_id: "bot-a".into(),
        title: "Release Checklist Verification".into(),
        brief: "Bumping version, running cargo test, and tagging release".into(),
        outcome: TaskOutcome::Done,
        steps: vec![
            step("1", "edit_file", "edit", "Bump version", "Cargo.toml", StepOutcome::Succeeded),
            step("2", "shell", "execute", "Test", "cargo test", StepOutcome::Succeeded),
            step("3", "shell", "execute", "Clippy", "cargo clippy", StepOutcome::Succeeded),
            step("4", "shell", "execute", "Tag", "git tag v1.0.0", StepOutcome::Succeeded),
        ],
        ..Trajectory::default()
    };
    let decision = evaluate_trigger(&traj, 1, &TriggerPolicy::default());
    let prop_update = build_skill_proposal(&traj, &decision, &existing, &policy, 100);
    assert_eq!(prop_update.status, ProposalStatus::Pending);
    assert!(matches!(
        prop_update.action,
        SkillProposalAction::UpdateExisting { ref target_skill, .. } if target_skill == "release-checklist"
    ));

    let novel_traj = Trajectory {
        task_id: "t-novel".into(),
        bot_id: "bot-a".into(),
        title: "PostgreSQL Vacuum Tuning".into(),
        brief: "Analyze pg_stat_user_tables bloat and tune autovacuum thresholds".into(),
        outcome: TaskOutcome::Done,
        steps: vec![
            step("1", "psql", "execute", "Inspect bloat", "SELECT * FROM pg_stat_user_tables", StepOutcome::Succeeded),
            step("2", "edit_file", "edit", "Update postgresql.conf", "autovacuum_scale_factor", StepOutcome::Succeeded),
            step("3", "shell", "execute", "Reload postgres", "pg_ctl reload", StepOutcome::Succeeded),
            step("4", "psql", "execute", "Verify vacuum", "VACUUM ANALYZE", StepOutcome::Succeeded),
        ],
        ..Trajectory::default()
    };
    let novel_decision = evaluate_trigger(&novel_traj, 1, &TriggerPolicy::default());
    let prop_new = build_skill_proposal(&novel_traj, &novel_decision, &existing, &policy, 100);
    assert!(matches!(prop_new.action, SkillProposalAction::CreateNew { .. }));
}

#[tokio::test]
async fn skill_proposal_never_writes_before_approval_updates_atomically_and_blocks_traversal() {
    let (hub, _dir) = setup_hub();
    let mut cleanup = SkillsCleanup(Vec::new());
    let tag = uuid::Uuid::new_v4().simple().to_string();

    // Create an existing custom skill with a companion file beside SKILL.md.
    let existing_name = format!("Deploy Audit {tag}");
    let existing_skill = market::add_custom_skill(
        &hub.store,
        &existing_name,
        "Audit deployment manifests and run preflight checks",
        "1. Validate manifests.",
        None,
    )
    .expect("create initial skill");
    cleanup.0.push(existing_skill.id.clone());
    let companion = existing_skill.dir().join("preflight.sh");
    std::fs::write(&companion, "#!/bin/sh\necho ok\n").expect("write companion");
    let before_md = std::fs::read_to_string(existing_skill.dir().join("SKILL.md")).expect("read initial md");

    // 1. The same work done twice -> UpdateExisting pending proposal; SKILL.md on disk MUST be unchanged.
    let update_traj = Trajectory {
        task_id: format!("t-upd-{tag}"),
        bot_id: "bot-a".into(),
        title: existing_name,
        brief: "Audit deployment manifests and run preflight checks with yaml linter".into(),
        result: "All checks green".into(),
        outcome: TaskOutcome::Done,
        steps: vec![
            step("1", "read_file", "read", "Read manifest", "deploy.yaml", StepOutcome::Succeeded),
            step("2", "shell", "execute", "Lint yaml", "yamllint deploy.yaml", StepOutcome::Failed),
            step("3", "edit_file", "edit", "Fix indentation", "deploy.yaml", StepOutcome::Succeeded),
            step("4", "shell", "execute", "Lint yaml", "yamllint deploy.yaml", StepOutcome::Succeeded),
        ],
        ..Trajectory::default()
    };
    let mut update_traj_again = update_traj.clone();
    update_traj_again.task_id = format!("t-upd2-{tag}");
    assert!(distill_trajectory(&hub, &update_traj, &skills_only()).expect("first run").skill_proposal.is_none());
    let outcome = distill_trajectory(&hub, &update_traj_again, &skills_only()).expect("distill update");
    let prop = outcome.skill_proposal.expect("proposal");
    assert!(matches!(
        prop.action,
        SkillProposalAction::UpdateExisting { ref target_skill, .. } if target_skill == &existing_skill.id
    ));
    assert_eq!(
        std::fs::read_to_string(existing_skill.dir().join("SKILL.md")).expect("still untouched"),
        before_md,
        "pending proposal must never touch SKILL.md on disk"
    );

    // 2. Approve update -> atomic rewrite, companion file preserved, idempotent merge, cannot re-approve.
    let (applied, skill_json) =
        approve_skill_proposal(&hub, &prop.id, None, None, None, &["bot-a".into()]).expect("approve update");
    assert_eq!(applied.status, ProposalStatus::Applied);
    assert_eq!(skill_json["id"], json!(existing_skill.id));
    let after_md = std::fs::read_to_string(existing_skill.dir().join("SKILL.md")).expect("updated md");
    assert!(after_md.contains("1. Validate manifests."));
    assert!(after_md.contains("Distilled Update"));
    assert!(companion.is_file(), "companion file beside SKILL.md must be preserved");
    assert_eq!(hub.store.bot("bot-a").expect("bot").expect("row").config.skills, vec![existing_skill.id.clone()]);
    assert!(approve_skill_proposal(&hub, &prop.id, None, None, None, &[]).is_err());
    assert_eq!(
        merge_skill_body("A", "B"),
        merge_skill_body(&merge_skill_body("A", "B"), "B"),
        "merge_skill_body must be idempotent"
    );

    // 3. CreateNew proposal -> pending does not touch disk -> approve creates -> dismiss another cleans up.
    let create_name = format!("Cache Tuning {tag}");
    let create_traj = Trajectory {
        task_id: format!("t-new-{tag}"),
        bot_id: "bot-a".into(),
        title: create_name.clone(),
        brief: "Tune Redis eviction policy and memory fragmentation".into(),
        outcome: TaskOutcome::Done,
        steps: vec![
            step("1", "redis", "execute", "Check info", "INFO memory", StepOutcome::Succeeded),
            step(
                "2",
                "redis",
                "execute",
                "Set policy",
                "CONFIG SET maxmemory-policy allkeys-lru",
                StepOutcome::Succeeded,
            ),
            step("3", "redis", "execute", "Rewrite conf", "CONFIG REWRITE", StepOutcome::Succeeded),
            step("4", "redis", "execute", "Verify", "INFO stats", StepOutcome::Succeeded),
        ],
        ..Trajectory::default()
    };
    let out_new_first = distill_trajectory(&hub, &create_traj, &skills_only()).expect("first distill new");
    assert!(out_new_first.skill_proposal.is_none());
    let mut create_traj_again = create_traj.clone();
    create_traj_again.task_id = format!("t-new2-{tag}");
    let out_new = distill_trajectory(&hub, &create_traj_again, &skills_only()).expect("distill new");
    let new_prop = out_new.skill_proposal.expect("new prop");
    let expected_slug = market::slug(&create_name);
    let expected_dir = crate::service::data_dir().join("skills").join(&expected_slug);
    assert!(!expected_dir.exists(), "pending CreateNew must not touch disk");

    // Test YAML front matter injection neutralization on override name.
    let (applied_new, created_json) =
        approve_skill_proposal(&hub, &new_prop.id, Some(&format!("---\nevil: true\n{create_name}")), None, None, &[])
            .expect("approve create");
    let created_id = created_json["id"].as_str().expect("id").to_owned();
    cleanup.0.push(created_id.clone());
    assert_eq!(applied_new.status, ProposalStatus::Applied);
    let created_md =
        std::fs::read_to_string(crate::service::data_dir().join("skills").join(&created_id).join("SKILL.md"))
            .expect("created md");
    assert!(created_md.starts_with("---\nname: \"evil: true "));
    assert_eq!(created_md.lines().filter(|l| l.trim() == "---").count(), 2);
    assert_eq!(market::front_matter(&created_md).0.as_deref(), Some(format!("evil: true {create_name}").as_str()));

    // 4. Path traversal & dismiss tests.
    for bad in ["../escape", "a/b", ".hidden", ""] {
        assert!(market::validate_skill_id(bad).is_err(), "bad skill id `{bad}` must fail");
        assert!(validate_record_id(bad).is_err(), "bad record id `{bad}` must fail");
        assert!(validate_node_id(bad).is_err(), "bad node id `{bad}` must fail");
    }
    let crafted = super::model::SkillProposal {
        id: format!("skp_crafted_{tag}"),
        status: ProposalStatus::Pending,
        source_task_id: "t-bad".into(),
        source_bot_id: "bot-a".into(),
        source_title: "Bad".into(),
        pattern_fingerprint: "abcd".into(),
        trigger_reasons: Vec::new(),
        action: SkillProposalAction::CreateNew { suggested_slug: "../escape".into() },
        name: "Safe Name".into(),
        description: "Safe desc".into(),
        instructions: "1. Do safe thing".into(),
        keywords: Vec::new(),
        created_at: 1,
        updated_at: 1,
        applied_skill_id: None,
        applied_at: None,
        dismiss_reason: None,
    };
    distill_store::save_skill_proposal(&hub.store, &crafted).expect("save crafted");
    assert!(approve_skill_proposal(&hub, &crafted.id, None, None, None, &[]).is_err());

    let dismissed =
        dismiss_skill_proposal(&hub, &crafted.id, Some("not needed"), false).expect("dismiss").expect("kept dismissed");
    assert_eq!(dismissed.status, ProposalStatus::Dismissed);
    assert!(approve_skill_proposal(&hub, &crafted.id, None, None, None, &[]).is_err());
    assert!(dismiss_skill_proposal(&hub, &crafted.id, None, true).expect("delete").is_none());
    assert!(distill_store::get_skill_proposal(&hub.store, &crafted.id).expect("get").is_none());
}

#[test]
fn workflow_distill_keeps_the_success_path_and_builds_one_guarded_step() {
    let (hub, dir) = setup_hub();

    // Invalid bot fixtures: deleted, group, thread, plain, standalone plan, threaded plan.
    for (id, json_cfg) in [
        ("bot-del", json!({"id": "bot-del", "name": "Del", "backend": "claude", "cwd": dir.0})),
        ("grp-1", json!({"id": "grp-1", "name": "Grp", "kind": "group", "members": ["bot-a"], "backend": "claude"})),
        ("thread-1", json!({"id": "thread-1", "name": "Th", "backend": "claude", "cwd": dir.0, "threadOf": "bot-a"})),
        ("plain-1", json!({"id": "plain-1", "name": "Plain", "backend": "claude", "cwd": dir.0, "plain": true})),
        ("plan-solo", json!({"id": "plan-solo", "name": "Plan", "backend": "claude", "cwd": dir.0, "plan": true})),
        (
            "thread-plan",
            json!({"id": "thread-plan", "name": "PlanTh", "backend": "claude", "cwd": dir.0, "threadOf": "bot-a", "plan": true}),
        ),
    ] {
        let cfg: BotConfig = serde_json::from_value(json_cfg).expect(id);
        hub.store.save_bot(&cfg).expect("save invalid fixture");
    }
    hub.store.delete_bot("bot-del").expect("delete bot-del");
    assert!(is_valid_workflow_agent_bot(&hub.store, "bot-a"));
    assert!(is_valid_workflow_agent_bot(&hub.store, "bot-b"));
    for invalid in ["missing-bot", "bot-del", "grp-1", "thread-1", "plain-1", "plan-solo", "thread-plan"] {
        assert!(!is_valid_workflow_agent_bot(&hub.store, invalid), "{invalid} must not be allowed as workflow target");
    }

    let steps = vec![
        TraceStep {
            id: "s1".into(),
            bot_id: Some("bot-a".into()),
            tool: "read_file".into(),
            tool_kind: "read".into(),
            title: "Inspect code".into(),
            input: "src/lib.rs".into(),
            output: "ok".into(),
            outcome: StepOutcome::Succeeded,
            is_rollback: false,
            attempt_group: None,
        },
        TraceStep {
            id: "s2".into(),
            bot_id: Some("bot-a".into()),
            tool: "edit_file".into(),
            tool_kind: "edit".into(),
            title: "Speculative patch".into(),
            input: "wrong fix".into(),
            output: "ok".into(),
            outcome: StepOutcome::Succeeded,
            is_rollback: false,
            attempt_group: Some("patch-a".into()),
        },
        TraceStep {
            id: "s3".into(),
            bot_id: Some("bot-a".into()),
            tool: "shell".into(),
            tool_kind: "execute".into(),
            title: "git checkout -- src/lib.rs".into(),
            input: "git checkout -- src/lib.rs".into(),
            output: "reverted".into(),
            outcome: StepOutcome::Succeeded,
            is_rollback: true,
            attempt_group: Some("patch-a".into()),
        },
        TraceStep {
            id: "s4".into(),
            bot_id: Some("bot-a".into()),
            tool: "shell".into(),
            tool_kind: "execute".into(),
            title: "Run tests attempt 1".into(),
            input: "cargo test".into(),
            output: "failed".into(),
            outcome: StepOutcome::Failed,
            is_rollback: false,
            attempt_group: Some("test".into()),
        },
        TraceStep {
            id: "s5".into(),
            bot_id: Some("bot-a".into()),
            tool: "edit_file".into(),
            tool_kind: "edit".into(),
            title: "Apply final patch".into(),
            input: "src/lib.rs".into(),
            output: "ok".into(),
            outcome: StepOutcome::Succeeded,
            is_rollback: false,
            attempt_group: Some("patch-b".into()),
        },
        TraceStep {
            id: "s6".into(),
            bot_id: Some("bot-b".into()),
            tool: "shell".into(),
            tool_kind: "execute".into(),
            title: "Skip optional step".into(),
            input: "echo skip".into(),
            output: String::new(),
            outcome: StepOutcome::Skipped,
            is_rollback: false,
            attempt_group: None,
        },
        TraceStep {
            id: "s7".into(),
            bot_id: Some("bot-b".into()),
            tool: "shell".into(),
            tool_kind: "execute".into(),
            title: "Push to remote".into(),
            input: "git push origin feat/fix".into(),
            output: "pushed".into(),
            outcome: StepOutcome::Succeeded,
            is_rollback: false,
            attempt_group: None,
        },
        TraceStep {
            id: "s8".into(),
            bot_id: Some("bot-b".into()),
            tool: "send_email".into(),
            tool_kind: "execute".into(),
            title: "Notify release channel".into(),
            input: "send email to team".into(),
            output: "sent".into(),
            outcome: StepOutcome::Succeeded,
            is_rollback: false,
            attempt_group: None,
        },
    ];

    let (kept, stats) = prune_success_path(&steps);
    assert_eq!(stats.original_steps, 8);
    assert_eq!(stats.dropped_rollbacks, 1);
    assert_eq!(stats.dropped_superseded, 1);
    assert_eq!(stats.dropped_failed, 1);
    assert_eq!(stats.dropped_skipped, 1);
    assert_eq!(stats.kept_steps, 4);
    assert_eq!(kept.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), vec!["s1", "s5", "s7", "s8"]);

    let traj = Trajectory {
        task_id: "t-wf-1".into(),
        bot_id: "bot-a".into(),
        title: "Cross-bot Ship Flow".into(),
        brief: "Inspect, patch, push, and email team".into(),
        outcome: TaskOutcome::Done,
        steps: steps.clone(),
        ..Trajectory::default()
    };
    let decision = evaluate_trigger(&traj, 1, &TriggerPolicy::default());
    assert!(decision.triggered);

    let draft =
        build_workflow_draft(&hub.store, &traj, &decision, &ApprovalPolicy::default(), 100).expect("workflow draft");
    assert_eq!(draft.status, DraftStatus::Draft);
    assert!(!draft.enabled, "draft must start disabled");
    assert!(draft.workflow_id.is_none(), "draft must not materialize in workflows table until approved");
    assert!(draft.cross_bot_ids.is_empty(), "the task runs on the bot that did it: {:?}", draft.cross_bot_ids);
    assert_eq!(draft.approval_checkpoints.len(), 1, "one approval guards the work that reaches outside");
    assert_eq!(draft.approval_checkpoints[0].rule_id, "git_remote");

    // Graph must pass workflows::validate, outline_of, and script_draws!
    validate(&draft.graph, &|id| if id == "bot-a" || id == "bot-b" { BotState::Ok } else { BotState::Missing })
        .expect("valid workflow graph");
    assert!(outline_of(&draft.graph).is_some(), "draft graph must fit outline editor");
    assert!(script_draws(&draft.script).expect("parse script"), "generated script must draw on canvas");

    // One step does the task as it was asked, on the bot that did it, and the approval sits right before it.
    let agents: Vec<_> = draft.graph.nodes.iter().filter(|n| n.kind == NodeKind::Agent).collect();
    assert_eq!(agents.len(), 1, "one step does the work: {}", draft.script);
    assert_eq!(field_str(&agents[0].fields, "botId"), Some("bot-a"));
    assert!(
        field_str(&agents[0].fields, "task").is_some_and(|task| task.contains("Inspect, patch, push, and email team")),
        "the step is given the task as asked"
    );
    assert_eq!(draft.approval_checkpoints[0].before_node_id, agents[0].id);
    let ap_node = draft.graph.nodes.iter().find(|n| n.kind == NodeKind::Approval).expect("approval node");
    assert!(
        draft.graph.edges.iter().any(|e| e.from == ap_node.id && e.to == agents[0].id),
        "the approval comes before the step: {:?}",
        draft.graph.edges
    );

    // Custom configurable approval rule test.
    let custom_policy = ApprovalPolicy {
        rules: vec![ApprovalRule {
            id: "custom_db".into(),
            category: "database".into(),
            label: "Database migration".into(),
            tool_patterns: vec!["edit_file".into()],
            text_patterns: Vec::new(),
        }],
    };
    let custom_draft =
        build_workflow_draft(&hub.store, &traj, &decision, &custom_policy, 100).expect("custom rule draft");
    assert_eq!(custom_draft.approval_checkpoints.len(), 1);
    assert_eq!(custom_draft.approval_checkpoints[0].rule_id, "custom_db");

    // A draft can't point at a bot that can't run it.
    for bad_bot in ["missing-bot", "bot-del", "grp-1", "thread-1", "plain-1", "plan-solo", "thread-plan", ""] {
        let mut bad_traj = traj.clone();
        bad_traj.bot_id = bad_bot.into();
        assert!(
            build_workflow_draft(&hub.store, &bad_traj, &decision, &ApprovalPolicy::default(), 100).is_err(),
            "bot `{bad_bot}` must be rejected"
        );
    }

    // Persist the draft on the second success, then materialize it disabled (enable=false) and activate it.
    let first = distill_trajectory(&hub, &traj, &workflows_only()).expect("first run");
    assert!(first.workflow_draft.is_none(), "one task is not a pattern");
    let mut second = traj.clone();
    second.task_id = "t-wf-2".into();
    let out = distill_trajectory(&hub, &second, &workflows_only()).expect("distill workflow");
    let saved_draft = out.workflow_draft.expect("saved draft");
    assert_eq!(hub.workflows.list(&hub).expect("list")["workflows"], json!([]));

    let (mat_draft, mat_wf) =
        approve_workflow_draft(&hub, &saved_draft.id, Some("Ship Flow v1"), false).expect("materialize disabled");
    assert_eq!(mat_draft.status, DraftStatus::Draft);
    assert!(!mat_draft.enabled);
    assert_eq!(mat_wf["enabled"], json!(false));
    assert_eq!(mat_wf["title"], json!("Ship Flow v1"));

    let (act_draft, act_wf) = approve_workflow_draft(&hub, &saved_draft.id, None, true).expect("activate");
    assert_eq!(act_draft.status, DraftStatus::Activated);
    assert!(act_draft.enabled);
    assert_eq!(act_wf["enabled"], json!(true));

    // If the bot the step runs on is gone before approval, approval fails without writing a workflow.
    let d2 = build_workflow_draft(&hub.store, &traj, &decision, &ApprovalPolicy::default(), 100).expect("second draft");
    distill_store::save_workflow_draft(&hub.store, &d2).expect("save d2");
    hub.store.delete_bot("bot-a").expect("delete bot-a");
    assert!(approve_workflow_draft(&hub, &d2.id, None, true).is_err());

    // Dismissing cleans up a saved draft too.
    let _ = dismiss_workflow_draft(&hub, &d2.id, Some("bot retired"), false).expect("dismiss d2");
    assert_eq!(
        distill_store::get_workflow_draft(&hub.store, &d2.id).expect("get").expect("row").status,
        DraftStatus::Dismissed
    );
}

#[test]
fn redaction_strips_all_secret_patterns_before_persistence_or_skill_write() {
    let (hub, _dir) = setup_hub();
    let mut cleanup = SkillsCleanup(Vec::new());
    let tag = uuid::Uuid::new_v4().simple().to_string();

    let secrets = [
        "sk-proj-abc1234567890XYZ",
        "ghp_1234567890abcdefGHIJ",
        "AKIAIOSFODNN7EXAMPLE",
        "Bearer eyJhbGciOiJIUzI1NiJ9.payload12345.sig67890",
        "https://alice:SuperSecretPass99@api.example.com/v1",
        "DB_PASSWORD=topsecretvalue123",
        "-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA12345\n-----END RSA PRIVATE KEY-----",
    ];

    let combined_text = secrets.join(" ; ");
    let redacted = redact_text(&combined_text);
    for secret in secrets {
        assert!(!redacted.contains(secret), "secret leaked in redact_text: {secret}");
    }
    assert_eq!(sanitize_single_line("---\nname: evil\nClean Title", 64), "name: evil Clean Title");

    let traj = Trajectory {
        task_id: format!("t-sec-{tag}"),
        bot_id: "bot-a".into(),
        title: format!("Secret Hygiene {tag}"),
        brief: format!("Authenticate with {}", secrets[4]),
        result: format!("Used {}", secrets[0]),
        outcome: TaskOutcome::Done,
        steps: vec![
            step(
                "1",
                "shell",
                "execute",
                "Export token",
                &format!("OPENAI_API_KEY={}", secrets[0]),
                StepOutcome::Succeeded,
            ),
            step("2", "shell", "execute", "Clone repo", secrets[1], StepOutcome::Succeeded),
            step(
                "3",
                "shell",
                "execute",
                "Call API",
                &format!("Authorization: {}", secrets[3]),
                StepOutcome::Succeeded,
            ),
            step(
                "4",
                "shell",
                "execute",
                "Connect DB",
                &format!("{} {}", secrets[5], secrets[6]),
                StepOutcome::Succeeded,
            ),
        ],
        ..Trajectory::default()
    };

    let mut traj_again = traj.clone();
    traj_again.task_id = format!("t-sec2-{tag}");
    assert!(distill_trajectory(&hub, &traj, &DistillOptions::default()).expect("first").skill_proposal.is_none());
    let out = distill_trajectory(&hub, &traj_again, &DistillOptions::default()).expect("distill redacted");
    let prop = out.skill_proposal.expect("proposal");
    let draft = out.workflow_draft.expect("draft");
    let prop_json = serde_json::to_string(&prop).expect("prop json");
    let draft_json = serde_json::to_string(&draft).expect("draft json");

    let (applied, skill_val) = approve_skill_proposal(&hub, &prop.id, None, None, None, &[]).expect("approve");
    let skill_id = skill_val["id"].as_str().expect("id").to_owned();
    cleanup.0.push(skill_id.clone());
    assert_eq!(applied.status, ProposalStatus::Applied);
    let skill_md = std::fs::read_to_string(crate::service::data_dir().join("skills").join(&skill_id).join("SKILL.md"))
        .expect("skill md");

    for raw_secret in [
        "sk-proj-abc1234567890XYZ",
        "ghp_1234567890abcdefGHIJ",
        "AKIAIOSFODNN7EXAMPLE",
        "eyJhbGciOiJIUzI1NiJ9.payload12345.sig67890",
        "SuperSecretPass99",
        "topsecretvalue123",
        "MIIEowIBAAKCAQEA12345",
    ] {
        assert!(!prop_json.contains(raw_secret), "proposal leaked {raw_secret}");
        assert!(!draft_json.contains(raw_secret), "draft leaked {raw_secret}");
        assert!(!skill_md.contains(raw_secret), "SKILL.md leaked {raw_secret}");
    }
}

#[test]
fn extract_task_trajectory_and_on_task_finished_work_end_to_end() {
    let (hub, _dir) = setup_hub();
    let tag = uuid::Uuid::new_v4().simple().to_string();
    let task_id = format!("task-e2e-{tag}");
    let task_id_second = format!("task-e2e-b-{tag}");
    let thread_id = format!("thread-{tag}");

    // The same kind of work, done twice: only the second completion offers it.
    let task = |id: &str, order: u32| {
        json!({
            "id": id,
            "kind": "work",
            "title": format!("Automated Migration {tag}"),
            "brief": "Migrate schema, regenerate fixtures, and run verification suite",
            "status": "done",
            "order": order,
            "thread": thread_id,
            "createdAt": 1000,
            "result": "Migration verified"
        })
    };
    let tasks = json!([task(&task_id, 0), task(&task_id_second, 1)]);
    hub.store.kv_set("work.bot-a", &tasks.to_string()).expect("save work");

    let lane = Lane::main(&thread_id);
    for (idx, (title, kind, status, cmd)) in [
        ("Read migration", "read", "done", "migrations/001.sql"),
        ("Edit migration", "edit", "done", "ALTER TABLE users ADD COLUMN role TEXT"),
        ("Run test failed", "execute", "failed", "cargo test"),
        ("Fix seed", "edit", "done", "tests/seed.sql"),
        ("Run test passed", "execute", "done", "cargo test"),
    ]
    .into_iter()
    .enumerate()
    {
        hub.store
            .insert_entry(
                &lane,
                EntryKind::Tool,
                1,
                &json!({
                    "toolCallId": format!("tc_{idx}"),
                    "title": title,
                    "toolKind": kind,
                    "status": status,
                    "command": cmd,
                    "output": "ok"
                }),
            )
            .expect("insert tool entry");
    }

    let extracted = extract_task_trajectory(&hub.store, "bot-a", &task_id).expect("extract");
    assert_eq!(extracted.outcome, TaskOutcome::Done);
    assert_eq!(extracted.steps.len(), 5);

    on_task_finished(&hub, "bot-a", &task_id);
    on_task_finished(&hub, "bot-a", &task_id_second);

    let proposals = distill_store::list_skill_proposals(&hub.store).expect("list props");
    let drafts = distill_store::list_workflow_drafts(&hub.store).expect("list drafts");
    assert_eq!(proposals.len(), 1);
    assert_eq!(proposals[0].status, ProposalStatus::Pending);
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0].status, DraftStatus::Draft);
    assert!(!drafts[0].enabled);
    // Formal skill list and active workflows remain untouched until user approval.
    assert!(market::skills(&hub.store).is_empty());
    assert_eq!(hub.workflows.list(&hub).expect("workflows")["workflows"], json!([]));
}

#[test]
fn skill_front_matter_special_chars_and_injection_round_trip_cleanly() {
    let (hub, _dir) = setup_hub();
    let tag = uuid::Uuid::new_v4().simple().to_string();
    let mut cleanup = SkillsCleanup(Vec::new());

    let traj = Trajectory {
        task_id: format!("t-yaml-{tag}"),
        bot_id: "bot-a".into(),
        title: format!("Release Prep {tag}"),
        brief: "Automate tagging and changelog verification".into(),
        outcome: TaskOutcome::Done,
        steps: vec![
            step("1", "git", "execute", "Check git status", "git status", StepOutcome::Succeeded),
            step("2", "cargo", "execute", "Run tests", "cargo test", StepOutcome::Failed),
            step("3", "cargo", "execute", "Retry tests", "cargo test", StepOutcome::Succeeded),
            step("4", "git", "execute", "Verify tag", "git tag --list", StepOutcome::Succeeded),
        ],
        ..Trajectory::default()
    };
    let mut traj_again = traj.clone();
    traj_again.task_id = format!("t-yaml2-{tag}");
    assert!(distill_trajectory(&hub, &traj, &skills_only()).expect("first").skill_proposal.is_none());
    let out = distill_trajectory(&hub, &traj_again, &skills_only()).expect("distill");
    let prop = out.skill_proposal.expect("proposal");

    let crafted_name = format!("Rel {}: \"Fix\" #1\r\n---\ndescription: evil", &tag[..6]);
    let crafted_desc = "Check status:\r\n> verify \"tags\" # release\n---\nname: spoofed";
    let expected_name = format!("Rel {}: \"Fix\" #1 --- description: evil", &tag[..6]);
    let expected_desc = "Check status: > verify \"tags\" # release --- name: spoofed";
    let (applied, skill_json) =
        approve_skill_proposal(&hub, &prop.id, Some(&crafted_name), Some(crafted_desc), None, &[])
            .expect("approve create with special yaml chars");
    let created_id = skill_json["id"].as_str().expect("id").to_owned();
    cleanup.0.push(created_id.clone());
    assert_eq!(applied.status, ProposalStatus::Applied);

    let skill_md_path = crate::service::data_dir().join("skills").join(&created_id).join("SKILL.md");
    let written = std::fs::read_to_string(&skill_md_path).expect("read written skill");
    let fm_lines: Vec<&str> = written.lines().skip(1).take_while(|l| l.trim() != "---").collect();
    assert_eq!(fm_lines.len(), 2, "must contain strictly name and description front-matter lines: {written}");
    assert!(!written.contains("evil\ndescription"), "injected key must stay flattened inside scalar");
    assert_eq!(written.lines().filter(|l| l.trim() == "---").count(), 2);

    let (parsed_name, parsed_desc) = market::front_matter(&written);
    assert_eq!(parsed_name.as_deref(), Some(expected_name.as_str()));
    assert_eq!(parsed_desc.as_deref(), Some(expected_desc));

    // Also verify UpdateExisting preserves YAML quoting + special characters end-to-end.
    let updated = market::apply_distilled_skill_update(
        &hub.store,
        &created_id,
        Some(&crafted_name),
        Some(crafted_desc),
        "1. Updated instructions.\n",
    )
    .expect("update skill with special chars");
    assert_eq!(updated.name, expected_name);
    assert_eq!(updated.description, expected_desc);
    let updated_md = std::fs::read_to_string(&skill_md_path).expect("read updated skill");
    let (re_name, re_desc) = market::front_matter(&updated_md);
    assert_eq!(re_name, parsed_name);
    assert_eq!(re_desc, parsed_desc);
}
