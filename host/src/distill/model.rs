//! Strongly-typed data models for skill auto-proposals and workflow distillation drafts.

use crate::workflows::Graph;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TaskOutcome {
    #[default]
    Done,
    Failed,
    Stopped,
    Running,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StepOutcome {
    #[default]
    Succeeded,
    Failed,
    Retried,
    RolledBack,
    Skipped,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TraceStep {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<String>,
    pub tool: String,
    pub tool_kind: String,
    pub title: String,
    pub input: String,
    pub output: String,
    pub outcome: StepOutcome,
    pub is_rollback: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt_group: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Trajectory {
    pub task_id: String,
    pub bot_id: String,
    pub title: String,
    pub brief: String,
    pub result: String,
    pub outcome: TaskOutcome,
    pub steps: Vec<TraceStep>,
    pub tags: Vec<String>,
}

/// When work is offered as a skill or a workflow: only when the same kind of work succeeded
/// `min_repeatCount` times (distinct tasks; a task delivered twice counts once). Work that failed, stopped or is
/// still running is never counted. The three older fields (`minToolSteps`, `minSubstantiveSteps`, `minReworkSteps`)
/// once let one long or messy task be offered on its own; they are still read so an older caller's options load,
/// and change nothing.
#[expect(clippy::struct_field_names, reason = "trigger policy threshold fields share the min_ prefix on the wire")]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TriggerPolicy {
    pub min_tool_steps: usize,
    pub min_substantive_steps: usize,
    pub min_rework_steps: usize,
    pub min_repeat_count: u32,
}

impl Default for TriggerPolicy {
    fn default() -> Self {
        Self { min_tool_steps: 0, min_substantive_steps: 0, min_rework_steps: 0, min_repeat_count: 2 }
    }
}

impl TriggerPolicy {
    /// How many times the same kind of work must have succeeded before it is offered.
    pub fn min_repeat_count(&self) -> u32 {
        self.min_repeat_count.max(2)
    }
}

/// Why work was offered. Only [`TriggerReason::RepeatedPattern`] is produced now; the other two are kept so
/// suggestions saved by an older host still load, and show what they were offered for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum TriggerReason {
    #[serde(rename_all = "camelCase")]
    MultiStepToolExecution { succeeded_steps: usize, substantive_steps: usize },
    #[serde(rename_all = "camelCase")]
    ReworkRecovery { rework_steps: usize, succeeded_steps: usize },
    #[serde(rename_all = "camelCase")]
    RepeatedPattern { occurrences: u32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SkipReason {
    /// The task failed, was stopped or is still running.
    NotDone,
    /// The task made no tool calls: a question and an answer, with nothing to write up.
    SimpleConversation,
    /// The task only read, searched or thought: there is no procedure in it to keep.
    NothingToKeep,
    /// The work succeeded and has steps, but this is not yet the second time it did.
    BelowThreshold,
    /// The user dismissed a suggestion for this kind of work, and hasn't asked for it again.
    Dismissed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TriggerDecision {
    pub triggered: bool,
    pub reasons: Vec<TriggerReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skip_reason: Option<SkipReason>,
    pub pattern_fingerprint: String,
    pub pattern_occurrences: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DedupPolicy {
    pub similarity_threshold: f64,
}

impl Default for DedupPolicy {
    fn default() -> Self {
        Self { similarity_threshold: 0.35 }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SkillProposalAction {
    #[serde(rename_all = "camelCase")]
    UpdateExisting {
        target_skill: String,
        target_skill_name: String,
        similarity_score: f64,
        matched_terms: Vec<String>,
        patch_summary: String,
        patch_markdown: String,
    },
    #[serde(rename_all = "camelCase")]
    CreateNew { suggested_slug: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ProposalStatus {
    Pending,
    Applied,
    Dismissed,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillProposal {
    pub id: String,
    pub status: ProposalStatus,
    pub source_task_id: String,
    pub source_bot_id: String,
    pub source_title: String,
    pub pattern_fingerprint: String,
    pub trigger_reasons: Vec<TriggerReason>,
    pub action: SkillProposalAction,
    pub name: String,
    pub description: String,
    pub instructions: String,
    pub keywords: Vec<String>,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_skill_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dismiss_reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalRule {
    pub id: String,
    pub category: String,
    pub label: String,
    #[serde(default)]
    pub tool_patterns: Vec<String>,
    #[serde(default)]
    pub text_patterns: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ApprovalPolicy {
    pub rules: Vec<ApprovalRule>,
}

impl Default for ApprovalPolicy {
    fn default() -> Self {
        Self { rules: super::workflow_distill::default_approval_rules() }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalCheckpoint {
    pub node_id: String,
    pub before_node_id: String,
    pub rule_id: String,
    pub category: String,
    pub label: String,
    pub question: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PruneStats {
    pub original_steps: usize,
    pub kept_steps: usize,
    pub dropped_failed: usize,
    pub dropped_rollbacks: usize,
    pub dropped_superseded: usize,
    pub dropped_skipped: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DraftStatus {
    Draft,
    Activated,
    Dismissed,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowDraft {
    pub id: String,
    pub status: DraftStatus,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_id: Option<String>,
    pub source_task_id: String,
    pub source_bot_id: String,
    pub title: String,
    pub description: String,
    pub pattern_fingerprint: String,
    pub trigger_reasons: Vec<TriggerReason>,
    #[serde(default)]
    pub cross_bot_ids: Vec<String>,
    #[serde(default)]
    pub approval_checkpoints: Vec<ApprovalCheckpoint>,
    pub prune_stats: PruneStats,
    pub graph: Graph,
    pub script: String,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activated_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dismiss_reason: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DistillTarget {
    Skill,
    Workflow,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DistillOptions {
    pub targets: Vec<DistillTarget>,
    pub force: bool,
    pub trigger_policy: TriggerPolicy,
    pub dedup_policy: DedupPolicy,
    pub approval_policy: ApprovalPolicy,
}

impl Default for DistillOptions {
    fn default() -> Self {
        Self {
            targets: vec![DistillTarget::Skill, DistillTarget::Workflow],
            force: false,
            trigger_policy: TriggerPolicy::default(),
            dedup_policy: DedupPolicy::default(),
            approval_policy: ApprovalPolicy::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DistillOutcome {
    pub triggered: bool,
    pub reasons: Vec<TriggerReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skip_reason: Option<SkipReason>,
    pub pattern_fingerprint: String,
    pub pattern_occurrences: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skill_proposal: Option<SkillProposal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow_draft: Option<WorkflowDraft>,
}
