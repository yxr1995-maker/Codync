import assert from 'node:assert/strict'
import { existsSync, readFileSync } from 'node:fs'
import { registerHooks } from 'node:module'
import { test } from 'node:test'
import ts from 'typescript'
import {
  concurrencyDetailLine,
  concurrencyTone,
  parseConcurrencyStatus,
  type ConcurrencyStatus,
} from './concurrency.ts'
import {
  buildApproveSkillProposalPayload,
  buildApproveWorkflowDraftPayload,
  pendingSkillProposals,
  pendingWorkflowDrafts,
  workflowDraftNodeLabel,
  type SkillProposal,
  type WorkflowDraft,
} from './distill.ts'
import { isUnknownMethodError } from './host-error.ts'
import {
  canAutoSyncProfile,
  isRemoteUnreachableError,
  isSlotOccupiedError,
  oauthOwnershipBadge,
  oauthProfileActions,
  peerTargetId,
  shouldShowProfileSyncUi,
  type LoginProfileSyncStatus,
  type OAuthProfileSyncItem,
  type ProfileSyncItem,
} from './profile-sync.ts'
import type { HostEvent, HostTransport } from '../renderer/client/host-client.ts'

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier.startsWith('@shared/')) {
      return nextResolve(new URL(`./${specifier.slice(8)}.ts`, import.meta.url).href, context)
    }
    if (specifier.startsWith('.') && context.parentURL && !/\.[a-z]+$/.test(specifier)) {
      const url = new URL(`${specifier}.ts`, context.parentURL)
      if (existsSync(url)) return nextResolve(url.href, context)
    }
    return nextResolve(specifier, context)
  },
  load(url, context, nextLoad) {
    if (url.endsWith('.ts')) {
      return {
        format: 'module',
        shortCircuit: true,
        source: ts.transpileModule(readFileSync(new URL(url), 'utf8'), {
          compilerOptions: { target: ts.ScriptTarget.ESNext, module: ts.ModuleKind.ESNext },
        }).outputText,
      }
    }
    return nextLoad(url, context)
  },
})

const storage = new Map<string, string>()
Object.assign(globalThis, {
  localStorage: {
    getItem: (k: string) => storage.get(k) ?? null,
    setItem: (k: string, v: string) => void storage.set(k, v),
    removeItem: (k: string) => void storage.delete(k),
  },
  window: {
    codync: { appVersion: '2.59.1', platform: 'darwin' },
    addEventListener: () => {},
  },
})

const { HostClient, HostError, parseEvent } = await import('../renderer/client/host-client.ts')
const { BotStore } = await import('../renderer/store/bot-store.ts')

function mockOnlineStore(call: HostTransport['call']) {
  const transport: HostTransport = {
    call,
    stream: () => () => {},
  }
  const store = new BotStore({ id: 'c1', name: 'Mac', signKey: '', urls: [] }, true, () => transport, '2.59.1')
  store.connection = { kind: 'online' }
  store.client = new HostClient(transport, '2.59.1')
  store.hello = {
    hostId: 'h1',
    name: 'Mac',
    version: '2.59.1',
    os: 'macos',
    backends: [],
    rev: 1,
    workflows: true,
  }
  return {
    store,
    receive: (event: HostEvent) => (store as unknown as { apply(e: HostEvent): void }).apply(event),
  }
}

const sampleProposal = (status: SkillProposal['status'] = 'pending'): SkillProposal => ({
  id: `sp-${status}`,
  status,
  sourceTaskId: 'task-1',
  sourceBotId: 'bot-1',
  sourceTitle: 'Deploy docs',
  patternFingerprint: 'fp-1',
  triggerReasons: [{ kind: 'multiStepToolExecution', succeededSteps: 4, substantiveSteps: 3 }],
  action: { kind: 'createNew', suggestedSlug: 'deploy-docs' },
  name: 'Deploy Docs',
  description: 'Automates docs deploy checks',
  instructions: '1. Build\n2. Verify links',
  keywords: ['deploy', 'docs'],
  createdAt: 1000,
  updatedAt: 1000,
})

const sampleDraft = (overrides: Partial<WorkflowDraft> = {}): WorkflowDraft => ({
  id: 'wd-1',
  status: 'draft',
  enabled: false,
  sourceTaskId: 'task-2',
  sourceBotId: 'bot-1',
  title: 'Nightly Release Check',
  description: 'Verified workflow draft',
  patternFingerprint: 'fp-2',
  triggerReasons: [{ kind: 'repeatedPattern', occurrences: 2 }],
  crossBotIds: ['bot-2'],
  approvalCheckpoints: [
    {
      nodeId: 'ap-1',
      beforeNodeId: 'step-3',
      ruleId: 'deploy-prod',
      category: 'deploy',
      label: 'Production deployment',
      question: 'Approve production push?',
    },
  ],
  pruneStats: {
    originalSteps: 6,
    keptSteps: 4,
    droppedFailed: 1,
    droppedRollbacks: 0,
    droppedSuperseded: 1,
    droppedSkipped: 0,
  },
  graph: {
    nodes: [
      { id: 't_start', kind: 'trigger', fields: { trigger: 'manual' } },
      { id: 'ap_1', kind: 'approval', fields: { question: 'Approve Deployment (bot-1): Run deploy script' } },
      { id: 'step_1', kind: 'agent', fields: { botId: 'bot-1', task: 'Run check\nnpm test -- --ci' } },
      { id: 'out_notify', kind: 'output', fields: { target: 'notify' } },
    ],
    edges: [
      { id: 'e1', from: 't_start', to: 'ap_1' },
      { id: 'e2', from: 'ap_1', to: 'step_1' },
      { id: 'e3', from: 'step_1', to: 'out_notify' },
    ],
  },
  script: '',
  createdAt: 2000,
  updatedAt: 2000,
  ...overrides,
})

test('parseConcurrencyStatus and display helpers handle valid, override, and malformed payloads', () => {
  const valid = parseConcurrencyStatus({
    hardwareCap: 8,
    autoBudget: 6,
    targetBudget: 5,
    activeCount: 2,
    activeByPriority: { p0: 1, p1: 1, p2: 0, p3: 0 },
    waitingCount: 3,
    activeFolderLeases: 1,
    pressure: 'elevated',
    backpressure: 'mild',
    backpressureEvents: 1,
    inCooldown: true,
    envOverride: 4,
  })
  assert.ok(valid)
  assert.equal(valid.targetBudget, 5)
  assert.equal(valid.envOverride, 4)
  assert.equal(concurrencyTone(valid), 'attention')
  const detail = concurrencyDetailLine(valid, (s) => s)
  assert.match(detail, /Pressure: Elevated/)
  assert.match(detail, /3 waiting/)
  assert.match(detail, /Backpressure: Mild/)
  assert.match(detail, /Cooldown active/)
  assert.match(detail, /Env override: 4/)

  const critical: ConcurrencyStatus = { ...valid, pressure: 'critical', backpressure: 'none', inCooldown: false }
  assert.equal(concurrencyTone(critical), 'danger')
  assert.equal(parseConcurrencyStatus({ activeCount: 1 }), null)
  assert.equal(parseConcurrencyStatus(null), null)
})

test('isUnknownMethodError and auto-concurrency old-host fallback behave silently', async () => {
  assert.equal(isUnknownMethodError(new HostError(404, 'unknown method')), true)
  assert.equal(isUnknownMethodError({ status: 404, message: 'Not Found' }), true)
  assert.equal(isUnknownMethodError(new Error('Unknown method: concurrencyStatus')), true)
  assert.equal(isUnknownMethodError(new HostError(500, 'internal error')), false)

  const { store } = mockOnlineStore(async (method) => {
    if (method === 'concurrencyStatus') throw new HostError(404, 'unknown method')
    return {}
  })
  const result = await store.refreshConcurrencyStatus()
  assert.equal(result, null)
  assert.equal(store.concurrencyUnsupported, true)
  assert.equal(store.concurrencyStatus, null)
  assert.equal(store.lastError, null)

  const { store: storeOk } = mockOnlineStore(async (method) => {
    if (method === 'concurrencyStatus') {
      return {
        hardwareCap: 8,
        autoBudget: 6,
        targetBudget: 6,
        activeCount: 1,
        activeByPriority: { p0: 1, p1: 0, p2: 0, p3: 0 },
        waitingCount: 0,
        activeFolderLeases: 1,
        pressure: 'normal',
        backpressure: 'none',
        backpressureEvents: 0,
        inCooldown: false,
      }
    }
    return {}
  })
  const loaded = await storeOk.refreshConcurrencyStatus()
  assert.equal(loaded?.targetBudget, 6)
  assert.equal(storeOk.concurrencyUnsupported, false)
  assert.equal(storeOk.concurrencyStatus?.activeCount, 1)
})

test('UI restores single-entry manual concurrency controls while keeping slow brake and duplicate panels off', () => {
  const botEditor = readFileSync(new URL('../renderer/views/bots/BotEditorView.tsx', import.meta.url), 'utf8')
  const newBot = readFileSync(new URL('../renderer/views/bots/NewBotView.tsx', import.meta.url), 'utf8')
  const groupEditor = readFileSync(new URL('../renderer/views/bots/GroupEditorView.tsx', import.meta.url), 'utf8')
  const details = readFileSync(new URL('../renderer/views/chat/DetailsPanel.tsx', import.meta.url), 'utf8')
  const limits = readFileSync(new URL('../renderer/views/bots/Limits.tsx', import.meta.url), 'utf8')
  const workRows = readFileSync(new URL('../renderer/views/chat/WorkRows.tsx', import.meta.url), 'utf8')
  const computers = readFileSync(new URL('../renderer/views/settings/ComputersView.tsx', import.meta.url), 'utf8')
  const statusRow = readFileSync(new URL('../renderer/views/ConcurrencyStatusRow.tsx', import.meta.url), 'utf8')

  assert.match(limits, /<ValueRow label="Threads at once"/)
  assert.doesNotMatch(botEditor, /Threads at once/)
  assert.doesNotMatch(newBot, /Threads at once/)
  assert.match(details, /<ValueRow label="Group concurrency limit"/)
  assert.doesNotMatch(groupEditor, /Group concurrency limit/)
  assert.doesNotMatch(limits, /spec=\{SLOW\}/)
  assert.doesNotMatch(workRows, /title="Slow down near usage limit"/)
  assert.match(limits, /spec=\{PAUSE\}/)
  assert.match(limits, /export function GroupLimitsSection/)
  assert.match(computers, /<ConcurrencyStatusValueRow/)
  assert.match(details, /<ConcurrencyStatusValueRow/)
  assert.match(statusRow, /refreshConcurrencyStatus/)
})

test('distill parseEvent, status filtering, and draft-disabled approval flow', async () => {
  for (const change of [
    'skillProposalCreated',
    'skillProposalApplied',
    'skillProposalDismissed',
    'workflowDraftCreated',
    'workflowDraftMaterialized',
    'workflowDraftActivated',
    'workflowDraftDismissed',
  ] as const) {
    const ev = parseEvent(JSON.stringify({ type: 'distill', change, id: 'rec-1', targetId: null }))
    assert.deepEqual(ev, { type: 'distill', change, id: 'rec-1', targetId: null })
  }
  assert.equal(parseEvent(JSON.stringify({ type: 'distill', change: 'invalid', id: 'rec-1' })), null)

  assert.deepEqual(
    pendingSkillProposals([sampleProposal('pending'), sampleProposal('applied'), sampleProposal('dismissed')]).map((p) => p.id),
    ['sp-pending'],
  )
  assert.deepEqual(
    pendingWorkflowDrafts([
      sampleDraft({ id: 'd-pending', status: 'draft', workflowId: null }),
      sampleDraft({ id: 'd-saved-draft', status: 'draft', workflowId: 'wf-12' }),
      sampleDraft({ id: 'd-active', status: 'activated', workflowId: 'wf-13' }),
      sampleDraft({ id: 'd-dismissed', status: 'dismissed', workflowId: null }),
    ]).map((d) => d.id),
    ['d-pending'],
  )

  assert.deepEqual(buildApproveWorkflowDraftPayload({ id: 'wd-1', title: '  My Draft  ' }), {
    id: 'wd-1',
    title: 'My Draft',
    enable: false,
  })

  const calls: Array<{ method: string; body: unknown }> = []
  let mockProposals: SkillProposal[] = [sampleProposal('pending')]
  let mockDrafts: WorkflowDraft[] = [sampleDraft()]
  const { store, receive } = mockOnlineStore(async (method, body) => {
    calls.push({ method, body })
    if (method === 'distillList') {
      return { skillProposals: mockProposals, workflowDrafts: mockDrafts }
    }
    if (method === 'distillApproveSkillProposal') {
      const applied = sampleProposal('applied')
      mockProposals = [{ ...applied, id: 'sp-pending' }]
      return { proposal: mockProposals[0], skill: { id: 'deploy-docs', name: 'Deploy Docs' } }
    }
    if (method === 'distillApproveWorkflowDraft') {
      const materialized = sampleDraft({ workflowId: 'wf-99', enabled: false })
      mockDrafts = [materialized]
      return {
        draft: materialized,
        workflow: { id: 'wf-99', title: 'Release Flow', revision: 1, enabled: false, updatedAt: 5000 },
      }
    }
    if (method === 'distillDismissWorkflowDraft') {
      const dismissed = sampleDraft({ status: 'dismissed' })
      mockDrafts = [dismissed]
      return { deleted: false, draft: dismissed }
    }
    return {}
  })

  await store.refreshDistill()
  assert.equal(store.distillSkillProposals.length, 1)
  assert.equal(store.distillWorkflowDrafts.length, 1)
  assert.equal(calls.find((c) => c.method === 'distillList')?.body && 'status' in (calls.find((c) => c.method === 'distillList')!.body as object), false)

  await store.approveSkillProposal({ id: 'sp-pending', name: 'Deploy Docs' })
  assert.equal(pendingSkillProposals(store.distillSkillProposals).length, 0)

  const approvedDraft = await store.approveWorkflowDraft({ id: 'wd-1', title: 'Release Flow' })
  assert.equal(approvedDraft.workflow.enabled, false)
  assert.deepEqual(
    calls.find((c) => c.method === 'distillApproveWorkflowDraft')?.body,
    { id: 'wd-1', title: 'Release Flow', enable: false },
  )
  assert.equal(store.workflows.some((w) => w.id === 'wf-99' && w.enabled === false), true)
  assert.equal(pendingWorkflowDrafts(store.distillWorkflowDrafts).length, 0)

  mockDrafts = [sampleDraft({ id: 'wd-live', title: 'Live SSE Draft' })]
  receive({ type: 'distill', change: 'workflowDraftCreated', id: 'wd-live', targetId: null })
  await new Promise((r) => setTimeout(r, 10))
  assert.deepEqual(pendingWorkflowDrafts(store.distillWorkflowDrafts).map((d) => d.id), ['wd-live'])

  // Old host fallback checks
  const { store: oldHost } = mockOnlineStore(async (method) => {
    if (method === 'distillList') throw new HostError(404, 'unknown method')
    return {}
  })
  await oldHost.refreshDistill()
  assert.equal(oldHost.distillUnsupported, true)
  assert.equal(oldHost.distillLoaded, true)
  assert.equal(oldHost.lastError, null)

  // UI safety: never auto-approve inside effects
  const skillPanelSrc = readFileSync(new URL('../renderer/views/marketplace/SkillProposalsSection.tsx', import.meta.url), 'utf8')
  const draftSectionSrc = readFileSync(new URL('../renderer/views/workflows/WorkflowDraftsSection.tsx', import.meta.url), 'utf8')
  assert.doesNotMatch(skillPanelSrc, /useEffect\([^)]*approveSkillProposal/)
  assert.doesNotMatch(draftSectionSrc, /useEffect\([^)]*approveWorkflowDraft/)
  assert.match(skillPanelSrc, /buildApproveSkillProposalPayload\(/)
  assert.match(skillPanelSrc, /\{!isUpdate \? \(\s*<CardSection title="Instructions">/)
  assert.match(draftSectionSrc, /workflowDraftNodeLabel\(node,\s*tr\)/)
})

test('buildApproveSkillProposalPayload protects existing skills on updateExisting and workflowDraftNodeLabel parses real Rust nodes', () => {
  const createProposal = sampleProposal('pending')
  assert.deepEqual(
    buildApproveSkillProposalPayload(createProposal, {
      name: '  Deploy Docs Pro  ',
      description: '  Checks links before deploy  ',
      instructions: '  1. Build\n2. Verify  ',
      enableForBots: ['bot-1'],
    }),
    {
      id: 'sp-pending',
      name: 'Deploy Docs Pro',
      description: 'Checks links before deploy',
      instructions: '1. Build\n2. Verify',
      enableForBots: ['bot-1'],
    },
  )

  const updateProposal: SkillProposal = {
    ...sampleProposal('pending'),
    id: 'sp-update',
    name: 'Existing Deploy Skill',
    description: 'Original skill description',
    instructions: 'Only incremental patch steps',
    action: {
      kind: 'updateExisting',
      targetSkill: 'existing-deploy',
      targetSkillName: 'Existing Deploy Skill',
      similarityScore: 0.72,
      matchedTerms: ['deploy'],
      patchSummary: 'Adds link verification step',
      patchMarkdown: '## Link check\n- Verify docs links',
    },
  }

  // Unchanged name/description: omit name, description, and NEVER include instructions
  const unchangedUpdate = buildApproveSkillProposalPayload(updateProposal, {
    name: 'Existing Deploy Skill',
    description: 'Original skill description',
    instructions: 'Only incremental patch steps',
  })
  assert.deepEqual(unchangedUpdate, { id: 'sp-update' })
  assert.equal('instructions' in unchangedUpdate, false)
  assert.equal('name' in unchangedUpdate, false)
  assert.equal('description' in unchangedUpdate, false)

  // Changed name only: sends name, still omits unchanged description and NEVER sends instructions
  const renamedUpdate = buildApproveSkillProposalPayload(updateProposal, {
    name: '  Updated Deploy Name  ',
    description: 'Original skill description',
    instructions: 'MUST NOT BE SENT',
    enableForBots: ['bot-2'],
  })
  assert.deepEqual(renamedUpdate, {
    id: 'sp-update',
    name: 'Updated Deploy Name',
    enableForBots: ['bot-2'],
  })
  assert.equal('instructions' in renamedUpdate, false)

  // Changed description only
  const reDescribedUpdate = buildApproveSkillProposalPayload(updateProposal, {
    name: 'Existing Deploy Skill',
    description: '  Updated summary  ',
    instructions: 'MUST NOT BE SENT',
  })
  assert.deepEqual(reDescribedUpdate, {
    id: 'sp-update',
    description: 'Updated summary',
  })
  assert.equal('instructions' in reDescribedUpdate, false)

  // Real workflow_distill.rs node structures (no fake fields.title)
  assert.equal(workflowDraftNodeLabel({ id: 't_start', kind: 'trigger', fields: { trigger: 'manual' } }), 'Manual trigger')
  assert.equal(workflowDraftNodeLabel({ id: 't_hook', kind: 'trigger', fields: { trigger: 'webhook' } }), 'Trigger: webhook')
  assert.equal(
    workflowDraftNodeLabel({ id: 'ap_1', kind: 'approval', fields: { question: 'Approve Deploy (bot-1): Push prod' } }),
    'Approve Deploy (bot-1): Push prod',
  )
  assert.equal(
    workflowDraftNodeLabel({ id: 'step_1', kind: 'agent', fields: { botId: 'bot-1', task: 'Run checks\nnpm test' } }),
    'Run checks',
  )
  const longTask = `${'A'.repeat(120)}\nsecond line`
  const clipped = workflowDraftNodeLabel({ id: 'step_2', kind: 'agent', fields: { botId: 'bot-1', task: longTask } })
  assert.equal(clipped.length, 96)
  assert.equal(clipped.endsWith('…'), true)
  assert.equal(workflowDraftNodeLabel({ id: 'out_notify', kind: 'output', fields: { target: 'notify' } }), 'Notify output')
  assert.equal(workflowDraftNodeLabel({ id: 'out_chat', kind: 'output', fields: { target: 'chat' } }), 'Output: chat')
  assert.equal(workflowDraftNodeLabel({ id: 'custom_1', kind: 'condition' }), 'condition')
})

test('profile_sync enforces strict separation between API key auto-sync and OAuth one-shot ownership', async () => {
  const oauthItem: OAuthProfileSyncItem = {
    id: 'lp-oauth',
    kind: 'account',
    agent: 'claude',
    email: 'dev@example.com',
    signedIn: true,
    syncMode: 'oneShotOAuthOnly',
    autoSyncAllowed: false,
    usableLocally: true,
    ownership: { state: 'localActive' },
  }
  const peers = [{ computer: 'MacMini', network: 'home', endpointId: 'ep-mini', online: true }]

  const apiKeyItem: ProfileSyncItem = {
    id: 'lp-key',
    kind: 'apiKey',
    agent: 'codex',
    vars: ['OPENAI_API_KEY'],
    syncMode: 'autoE2e',
    version: 1,
  }
  assert.equal(canAutoSyncProfile(apiKeyItem), true)
  assert.equal(canAutoSyncProfile(oauthItem), false)

  const localActions = oauthProfileActions(oauthItem, peers)
  assert.equal(localActions.showAutoSyncToggle, false)
  assert.equal(localActions.canPush, true)
  assert.equal(localActions.canReclaim, false)
  assert.equal(localActions.canRelease, false)

  const delegatedActions = oauthProfileActions(
    { ...oauthItem, ownership: { state: 'delegated', assignedComputer: 'MacMini' } },
    peers,
  )
  assert.equal(delegatedActions.showAutoSyncToggle, false)
  assert.equal(delegatedActions.canPush, false)
  assert.equal(delegatedActions.canReclaim, true)
  assert.deepEqual(
    oauthOwnershipBadge({ ownership: { state: 'delegated', assignedComputer: 'MacMini' } }),
    { kind: 'delegated', computer: 'MacMini', tone: 'attention' },
  )

  const borrowedActions = oauthProfileActions(
    { ...oauthItem, ownership: { state: 'remoteReceived', sourceComputer: 'MacBook' } },
    peers,
  )
  assert.equal(borrowedActions.showAutoSyncToggle, false)
  assert.equal(borrowedActions.canRelease, true)
  assert.deepEqual(
    oauthOwnershipBadge({ ownership: { state: 'remoteReceived', sourceComputer: 'MacBook' } }),
    { kind: 'borrowed', computer: 'MacBook', tone: 'secondary' },
  )

  const singleHostStatus: LoginProfileSyncStatus = {
    autoSyncEnv: true,
    versionClock: 0,
    lastEnvSyncAtMs: null,
    profiles: [oauthItem],
    peers: [],
  }
  assert.equal(shouldShowProfileSyncUi(singleHostStatus), false)
  assert.equal(shouldShowProfileSyncUi({ ...singleHostStatus, peers }), true)
  assert.equal(peerTargetId(peers[0]!), 'ep-mini')
  assert.equal(isRemoteUnreachableError(new Error('[remote_unreachable] offline')), true)
  assert.equal(isSlotOccupiedError(new Error('[slot_occupied] occupied')), true)

  const syncControlsSrc = readFileSync(
    new URL('../renderer/views/marketplace/LoginProfileSyncControls.tsx', import.meta.url),
    'utf8',
  )
  const loginProfilesSrc = readFileSync(
    new URL('../renderer/views/marketplace/LoginProfiles.tsx', import.meta.url),
    'utf8',
  )
  assert.match(syncControlsSrc, /title="API key sync"/)
  assert.match(syncControlsSrc, /OAuth accounts never auto-sync/)
  assert.doesNotMatch(syncControlsSrc, /<OAuthProfileSyncActions[\s\S]*?<Switch/)
  assert.match(loginProfilesSrc, /canAutoSyncProfile\(syncItem\)/)

  // Mock store backends sync
  const { store } = mockOnlineStore(async (method) => {
    if (method === 'syncLoginProfilesEnv') {
      return {
        autoSyncEnv: true,
        versionClock: 2,
        sentItems: 1,
        excludedOAuthProfiles: 1,
        localApplied: 0,
        localDeleted: 0,
        localSkipped: 0,
        peers: [],
        backends: [{ id: 'claude', name: 'Claude Code', installed: true, available: true, loginProfiles: [] }],
      }
    }
    return {}
  })
  const res = await store.syncLoginProfilesEnv({ autoSyncEnv: true })
  assert.equal(res.excludedOAuthProfiles, 1)
  assert.equal(store.hello?.backends.length, 1)
})
