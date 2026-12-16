import { fill } from './fill.ts'

export type SkillProposalStatus = 'pending' | 'applied' | 'dismissed'
export type WorkflowDraftStatus = 'draft' | 'activated' | 'dismissed'

export type TriggerReason =
  | { kind: 'multiStepToolExecution'; succeededSteps: number; substantiveSteps: number }
  | { kind: 'reworkRecovery'; reworkSteps: number; succeededSteps: number }
  | { kind: 'repeatedPattern'; occurrences: number }

export type SkillProposalAction =
  | { kind: 'createNew'; suggestedSlug: string }
  | {
      kind: 'updateExisting'
      targetSkill: string
      targetSkillName: string
      similarityScore: number
      matchedTerms: string[]
      patchSummary: string
      patchMarkdown: string
    }

export interface SkillProposal {
  id: string
  status: SkillProposalStatus
  sourceTaskId: string
  sourceBotId: string
  sourceTitle: string
  patternFingerprint: string
  triggerReasons: TriggerReason[]
  action: SkillProposalAction
  name: string
  description: string
  instructions: string
  keywords: string[]
  createdAt: number
  updatedAt: number
  appliedSkillId?: string | null
  appliedAt?: number | null
  dismissReason?: string | null
}

export interface ApprovalCheckpoint {
  nodeId: string
  beforeNodeId: string
  ruleId: string
  category: string
  label: string
  question: string
}

export interface PruneStats {
  originalSteps: number
  keptSteps: number
  droppedFailed: number
  droppedRollbacks: number
  droppedSuperseded: number
  droppedSkipped: number
}

export interface WorkflowDraftNode {
  id: string
  kind: string
  fields?: Record<string, string | number | boolean | null>
}

export interface WorkflowDraftEdge {
  id: string
  from: string
  to: string
  branch?: 'yes' | 'no' | null
}

export interface WorkflowDraftGraph {
  nodes: WorkflowDraftNode[]
  edges: WorkflowDraftEdge[]
}

export interface WorkflowDraft {
  id: string
  status: WorkflowDraftStatus
  enabled: boolean
  workflowId?: string | null
  sourceTaskId: string
  sourceBotId: string
  title: string
  description: string
  patternFingerprint: string
  triggerReasons: TriggerReason[]
  crossBotIds: string[]
  approvalCheckpoints: ApprovalCheckpoint[]
  pruneStats: PruneStats
  graph: WorkflowDraftGraph
  script: string
  createdAt: number
  updatedAt: number
  activatedAt?: number | null
  dismissReason?: string | null
}

export type DistillChange =
  | 'skillProposalCreated'
  | 'skillProposalApplied'
  | 'skillProposalDismissed'
  | 'workflowDraftCreated'
  | 'workflowDraftMaterialized'
  | 'workflowDraftActivated'
  | 'workflowDraftDismissed'

export interface DistillEvent {
  type: 'distill'
  change: DistillChange
  id: string
  targetId: string | null
}

export interface DistillListResponse {
  skillProposals: SkillProposal[]
  workflowDrafts: WorkflowDraft[]
}

export type DistillGetResponse =
  | { kind: 'skill'; proposal: SkillProposal }
  | { kind: 'workflow'; draft: WorkflowDraft }

const DISTILL_CHANGES = new Set<DistillChange>([
  'skillProposalCreated',
  'skillProposalApplied',
  'skillProposalDismissed',
  'workflowDraftCreated',
  'workflowDraftMaterialized',
  'workflowDraftActivated',
  'workflowDraftDismissed',
])

/** Parses a live SSE `type: "distill"` event from `host/src/distill/mod.rs`. */
export function parseDistillEvent(raw: Record<string, unknown>): DistillEvent | null {
  if (raw.type !== 'distill') return null
  const change = raw.change
  const id = raw.id
  if (typeof change !== 'string' || !DISTILL_CHANGES.has(change as DistillChange) || typeof id !== 'string' || !id) {
    return null
  }
  return {
    type: 'distill',
    change: change as DistillChange,
    id,
    targetId: typeof raw.targetId === 'string' ? raw.targetId : null,
  }
}

/** Pending skill proposals awaiting user review. */
export function pendingSkillProposals(proposals: readonly SkillProposal[]): SkillProposal[] {
  return proposals.filter((proposal) => proposal.status === 'pending')
}

/** Suggested workflow drafts awaiting user approval (unmaterialized drafts only; disabled drafts already saved to Workflows appear in the main list). */
export function pendingWorkflowDrafts(drafts: readonly WorkflowDraft[]): WorkflowDraft[] {
  return drafts.filter((draft) => draft.status === 'draft' && !draft.workflowId)
}

export interface ApproveSkillProposalPayload {
  id: string
  name?: string
  description?: string
  instructions?: string
  enableForBots?: string[]
}

/**
 * Builds the `distillApproveSkillProposal` RPC payload.
 * For `updateExisting`, NEVER includes `instructions` so the host merges `patch_markdown` via
 * `skill_dedup::merge_skill_body` instead of overwriting `SKILL.md`; unchanged `name`/`description` are omitted.
 */
export function buildApproveSkillProposalPayload(
  proposal: Pick<SkillProposal, 'id' | 'action' | 'name' | 'description'>,
  edits: { name: string; description: string; instructions: string; enableForBots?: string[] },
): ApproveSkillProposalPayload {
  const nextName = edits.name.trim()
  const nextDescription = edits.description.trim()
  const nextInstructions = edits.instructions.trim()
  const enableForBots = edits.enableForBots?.length ? edits.enableForBots : undefined

  if (proposal.action.kind === 'createNew') {
    return {
      id: proposal.id,
      name: nextName,
      description: nextDescription,
      instructions: nextInstructions,
      ...(enableForBots ? { enableForBots } : {}),
    }
  }

  return {
    id: proposal.id,
    ...(nextName && nextName !== proposal.name.trim() ? { name: nextName } : {}),
    ...(nextDescription && nextDescription !== proposal.description.trim() ? { description: nextDescription } : {}),
    ...(enableForBots ? { enableForBots } : {}),
  }
}

function firstLinePreview(raw: string, maxLen = 96): string {
  const firstNonEmpty = raw
    .split(/\r?\n/)
    .map((line) => line.replace(/[ \t]+/g, ' ').trim())
    .find((line) => line.length > 0)
  if (!firstNonEmpty) return ''
  if (firstNonEmpty.length <= maxLen) return firstNonEmpty
  return `${firstNonEmpty.slice(0, maxLen - 1)}…`
}

/** Derives a human-readable step preview label aligned with `host/src/distill/workflow_distill.rs` node fields. */
export function workflowDraftNodeLabel(
  node: WorkflowDraftNode,
  tr: (phrase: string) => string = (s) => s,
): string {
  const fields = node.fields
  if (typeof fields?.title === 'string' && fields.title.trim()) {
    const preview = firstLinePreview(fields.title)
    if (preview) return preview
  }
  if (node.kind === 'agent' && typeof fields?.task === 'string' && fields.task.trim()) {
    const preview = firstLinePreview(fields.task)
    if (preview) return preview
  }
  if (node.kind === 'approval' && typeof fields?.question === 'string' && fields.question.trim()) {
    const preview = firstLinePreview(fields.question)
    if (preview) return preview
  }
  if (node.kind === 'trigger' && typeof fields?.trigger === 'string' && fields.trigger.trim()) {
    const trigger = fields.trigger.trim()
    return trigger === 'manual' ? tr('Manual trigger') : fill(tr('Trigger: {trigger}'), { trigger })
  }
  if (node.kind === 'output' && typeof fields?.target === 'string' && fields.target.trim()) {
    const target = fields.target.trim()
    return target === 'notify' ? tr('Notify output') : fill(tr('Output: {target}'), { target })
  }
  return node.kind
}

/** Builds the `distillApproveWorkflowDraft` RPC payload, defaulting `enable` to `false` so approved drafts remain disabled by default. */
export function buildApproveWorkflowDraftPayload(input: {
  id: string
  title?: string
  enable?: boolean
}): { id: string; title?: string; enable: boolean } {
  const title = input.title?.trim()
  return {
    id: input.id,
    ...(title ? { title } : {}),
    enable: input.enable ?? false,
  }
}
