import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import { normalizeBot, type Bot, type Entry } from '../../../shared/models.ts'
import type { Artifact } from '../../../shared/artifacts.ts'
import type { KanbanBoard } from '../../../shared/group-kanban.ts'
import type { WorkTask } from '../../../shared/work.ts'
import { buildSessionFlow, matchesSessionFilter } from './session-flow.ts'

function makeTask(partial: Partial<WorkTask> & { id: string; title: string; status: WorkTask['status'] }): WorkTask {
  return {
    activity: '',
    thread: null,
    wait: null,
    cutIn: false,
    createdAt: 100,
    startedAt: null,
    endedAt: null,
    result: '',
    source: null,
    worktree: null,
    folder: null,
    ownFolder: false,
    talk: false,
    agent: null,
    talkFiles: false,
    seat: true,
    runsOn: null,
    background: [],
    pr: null,
    origin: 'bot',
    dot: null,
    ...partial,
  }
}

function makeBot(partial: Partial<Bot> & { id: string; name: string }): Bot {
  return normalizeBot({
    kind: partial.kind ?? 'bot',
    backend: 'codex',
    ...partial,
  })
}

function makeEntry(partial: Partial<Entry> & { id: string; botId: string; kind: Entry['kind']; turn: number }): Entry {
  return {
    seq: partial.seq ?? partial.turn,
    createdAt: partial.createdAt ?? partial.turn * 1000,
    updatedAt: partial.updatedAt ?? partial.turn * 1000,
    rev: 1,
    data: {},
    ...partial,
  }
}

test('buildSessionFlow aggregates tasks, nested subagents, peer conversations, artifacts, and document roles for a bot', () => {
  const bot = makeBot({
    id: 'b1',
    name: 'Writer',
    status: 'working',
    work: [
      makeTask({
        id: 't1',
        title: 'Draft brief',
        status: 'working',
        activity: 'Editing clause 2',
        thread: 'th1',
        startedAt: 110,
        worktree: { branch: 'feat/brief', path: '/tmp/wt' },
        folder: '/tmp/wt',
        talk: true,
        context: { used: 40_000, size: 100_000 },
      }),
      makeTask({
        id: 't2',
        title: 'Verify citations',
        status: 'done',
        thread: 'th2',
        createdAt: 50,
        startedAt: 60,
        endedAt: 180,
        result: 'ok',
        source: { kind: 'request', id: 'auditor' },
        folder: '/tmp/ref',
      }),
    ],
    groupChats: [{ group: 'g1', status: 'working', activity: 'Coordinating', startedAt: 200 }],
  })

  const auditor = makeBot({ id: 'auditor', name: 'Auditor' })
  const groupBot = makeBot({ id: 'g1', name: 'Doc Team', kind: 'group', members: ['b1', 'auditor'] })
  const entries: Entry[] = [
    makeEntry({
      id: 'e1',
      botId: 'b1',
      kind: 'user',
      turn: 1,
      data: { text: 'Rewrite the contract draft from memo.md' },
    }),
    makeEntry({
      id: 'e2',
      botId: 'b1',
      kind: 'plan',
      turn: 1,
      data: {
        entries: [
          { content: 'Lock template', status: 'completed' },
          { content: 'Update clause 2', status: 'in_progress' },
        ],
      },
    }),
    makeEntry({
      id: 'e3',
      botId: 'b1',
      kind: 'tool',
      turn: 1,
      data: {
        toolCallId: 'call-root',
        title: 'Launch research',
        status: 'completed',
        subagent: { kind: 'research', tokens: 2400, durationMs: 4200 },
      },
    }),
    makeEntry({
      id: 'e4',
      botId: 'b1',
      kind: 'tool',
      turn: 1,
      data: {
        toolCallId: 'call-child',
        parent: 'call-root',
        title: 'Read reference memo',
        status: 'completed',
        locations: [{ path: 'refs/memo.md', line: 12 }],
      },
    }),
    makeEntry({
      id: 'e5',
      botId: 'b1',
      kind: 'notice',
      turn: 1,
      data: {
        conversation: { id: 'c1', name: 'Review Peer', status: 'sent', incoming: true },
      },
    }),
    makeEntry({
      id: 'e6',
      botId: 'b1',
      kind: 'agent',
      turn: 1,
      data: {
        final: true,
        text: 'Updated draft',
        task: 't1',
        artifact: { id: 'art-1', title: 'Redline Summary', updatedAt: 500 },
        verifiedFiles: [{ raw: 'drafts/brief.md#L4', relativePath: 'drafts/brief.md', name: 'brief.md', kind: 'md', size: 120, line: 4 }],
      },
    }),
  ]

  const artifacts = new Map<string, Artifact>([
    ['art-1', { id: 'art-1', botId: 'b1', title: 'Redline Summary v2', size: 320, sha256: 'abc', createdAt: 400, updatedAt: 600 }],
  ])

  const model = buildSessionFlow({
    bot,
    entries,
    conversations: [],
    members: [],
    allBots: new Map([
      ['b1', bot],
      ['auditor', auditor],
      ['g1', groupBot],
    ]),
    artifacts,
  })

  assert.equal(model.isGroup, false)
  assert.equal(model.summary.totalTasks, 2)
  assert.equal(model.summary.activeCount, 1)
  assert.equal(model.summary.doneCount, 1)
  assert.equal(model.summary.failedCount, 0)
  assert.equal(model.summary.stoppedCount, 0)
  assert.equal(
    model.summary.activeCount + model.summary.needsYouCount + model.summary.failedCount + model.summary.stoppedCount + model.summary.doneCount,
    model.summary.totalTasks,
  )
  assert.equal(model.summary.progressPercent, 50)
  assert.equal('contexts' in model, false, 'Tasks tab never exposes a top-level document or artifact list')

  assert.equal(model.tasks[0]?.contextPercent, 40)
  assert.equal(model.tasks[0]?.folderLabel, 'feat/brief')
  assert.equal(model.tasks[1]?.sourceLabel, 'Auditor')

  assert.equal(model.peers.length, 2)
  assert.equal(model.peers[0]?.name, 'Doc Team')
  assert.equal(model.peers[1]?.direction, 'incoming')

  assert.equal(model.turns.length, 1)
  assert.equal(model.turns[0]?.running, true)
  assert.equal(model.turns[0]?.planItems.length, 2)
  assert.deepEqual(
    model.turns[0]?.steps.map((s) => [s.kind, s.depth, s.filePath]),
    [
      ['plan', 0, null],
      ['tool', 0, null],
      ['tool', 1, 'refs/memo.md'],
    ],
  )

  assert.deepEqual(
    model.tasks[0]?.documents.map((d) => [d.kind, d.title, d.line]),
    [
      ['artifact', 'Redline Summary v2', null],
      ['file', 'brief.md', 4],
    ],
    'artifacts and verified files belong to the task that produced them',
  )
  assert.deepEqual(model.tasks[1]?.documents, [])

  assert.equal(matchesSessionFilter('working', 'active'), true)
  assert.equal(matchesSessionFilter('waiting', 'active'), true)
  assert.equal(matchesSessionFilter('needsYou', 'needsYou'), true)
  assert.equal(matchesSessionFilter('failed', 'failed'), true)
  assert.equal(matchesSessionFilter('stopped', 'stopped'), true)
  assert.equal(matchesSessionFilter('done', 'done'), true)
  assert.equal(matchesSessionFilter('stopped', 'done'), false)
  assert.equal(matchesSessionFilter('done', 'active'), false)
})

test('buildSessionFlow merges group member tasks, kanban checklist progress, and speaker turns', () => {
  const memberA = makeBot({
    id: 'm1',
    name: 'Drafter',
    status: 'working',
    activity: 'Drafting',
    work: [
      makeTask({
        id: 'task-1',
        title: 'Write notice',
        status: 'needsYou',
        thread: 'th-m1',
        startedAt: 120,
        source: { kind: 'request', id: null },
        ownFolder: true,
        seat: false,
        card: { id: 'c1', title: 'Confirm merge target' },
      }),
    ],
  })
  const group = makeBot({ id: 'g1', name: 'Editorial Room', kind: 'group', members: ['m1'], status: 'working' })
  const entries: Entry[] = [
    makeEntry({
      id: 'ge1',
      botId: 'g1',
      kind: 'agent',
      turn: 1,
      data: {
        author: 'Drafter',
        text: 'Started notice',
        groupTask: { bot: 'm1', task: 'task-1', title: 'Write notice', status: 'started' },
      },
    }),
  ]
  const kanban: KanbanBoard = {
    revision: 1,
    goal: 'Ship notice docx',
    announcement: '',
    checklist: [
      { id: 'c1', title: 'Template locked', done: true },
      { id: 'c2', title: 'Reviewer signoff', done: false },
    ],
    tasks: [
      { id: 'k1', title: 'Export PDF', description: 'Run soffice check', status: 'todo', owner: 'm1', priority: 'high' },
    ],
  }

  const model = buildSessionFlow({
    bot: group,
    entries,
    conversations: [],
    members: [memberA],
    allBots: new Map([
      ['m1', memberA],
      ['g1', group],
    ]),
    artifacts: new Map(),
    kanban,
  })

  assert.equal(model.isGroup, true)
  assert.equal(model.summary.groupGoal, 'Ship notice docx')
  assert.equal(model.summary.needsYouCount, 1)
  assert.equal(model.summary.activeCount, 1, 'waiting tasks count as active in stats and filter alike')
  assert.equal(model.summary.progressPercent, 25)
  assert.equal(
    model.summary.activeCount + model.summary.needsYouCount + model.summary.failedCount + model.summary.stoppedCount + model.summary.doneCount,
    model.summary.totalTasks,
  )
  assert.equal(model.tasks[0]?.botName, 'Drafter')
  assert.equal(model.tasks[0]?.needsCard, true)
  assert.equal(model.tasks[1]?.sourceKind, 'kanban')
  assert.equal(model.peers[0]?.activeTaskCount, 1)
  assert.equal(model.turns[0]?.speaker, 'Drafter')
})

test('buildSessionFlow keeps group-chat active members non-idle and preserves speaker avatar color & reply previews', () => {
  const executor = makeBot({
    id: 'exec',
    name: '工程执行官',
    avatarColor: 'orange',
    status: 'idle',
    groupChats: [{ group: 'room-1', status: 'working', activity: 'Executing step 2', startedAt: 500 }],
    outside: { status: 'working', startedAt: 500 },
  })
  const reviewer = makeBot({
    id: 'rev',
    name: '独立审查官',
    avatarColor: 'violet',
    status: 'idle',
  })
  const room = makeBot({
    id: 'room-1',
    name: 'Delivery Room',
    kind: 'group',
    members: ['exec', 'rev'],
    status: 'idle',
  })
  const entries: Entry[] = [
    makeEntry({ id: 'u1', botId: 'room-1', kind: 'user', turn: 1, data: { text: 'Ship the patch' } }),
    makeEntry({
      id: 't1',
      botId: 'room-1',
      kind: 'tool',
      turn: 1,
      data: {
        author: 'exec',
        title: 'Run tests',
        command: 'npm test',
        status: 'completed',
        subagent: { kind: 'verify', model: 'sonnet', toolUses: 3, tokens: 900, durationMs: 1200 },
      },
    }),
    makeEntry({
      id: 'c1',
      botId: 'room-1',
      kind: 'notice',
      turn: 1,
      data: { conversation: { id: 'rev', name: '独立审查官', status: 'sent', incoming: false } },
    }),
    makeEntry({
      id: 'a1',
      botId: 'room-1',
      kind: 'agent',
      turn: 1,
      data: { author: 'exec', final: true, text: 'All tests passed and ready for review.' },
    }),
  ]

  const model = buildSessionFlow({
    bot: room,
    entries,
    conversations: [],
    members: [executor, reviewer],
    allBots: new Map([
      ['exec', executor],
      ['rev', reviewer],
      ['room-1', room],
    ]),
    artifacts: new Map(),
  })

  assert.equal(model.summary.botStatus, 'working')
  assert.equal(model.summary.totalTokens, 900)
  assert.equal(model.peers[0]?.name, '工程执行官')
  assert.equal(model.peers[0]?.status, 'working', 'member working in group chat must not show idle')
  assert.equal(model.peers[0]?.botColor, 'orange')
  assert.equal(model.peers[1]?.botColor, 'violet')
  assert.equal(model.turns[0]?.speakerBotId, 'exec')
  assert.equal(model.turns[0]?.speakerColor, 'orange')
  assert.equal(model.turns[0]?.replyPreview, 'All tests passed and ready for review.')
  assert.equal(model.turns[0]?.handoffs[0]?.color, 'violet')
  assert.equal(model.turns[0]?.steps[0]?.detailText, 'npm test')
  assert.equal(model.turns[0]?.steps[0]?.subagentModel, 'sonnet')
})

test('buildSessionFlow keeps artifacts inside their task, counts every status symmetrically, and exposes routine source tasks', () => {
  const bot = makeBot({
    id: 'doc-bot',
    name: 'Drafter',
    work: [
      makeTask({ id: 't-working', title: 'Draft plan', status: 'working', thread: 'th-work' }),
      makeTask({ id: 't-waiting', title: 'Queued review', status: 'waiting' }),
      makeTask({ id: 't-needs', title: 'Confirm contract', status: 'needsYou' }),
      makeTask({ id: 't-failed', title: 'Export PDF', status: 'failed', result: 'soffice failed' }),
      makeTask({ id: 't-stopped', title: 'Stopped pass', status: 'stopped', result: 'cancelled by user' }),
      makeTask({ id: 't-done', title: 'Publish brief', status: 'done' }),
      makeTask({
        id: 't-routine',
        title: 'Morning digest',
        status: 'done',
        source: { kind: 'routine', id: 'routine-1' },
      }),
    ],
  })
  const entries: Entry[] = [
    makeEntry({
      id: 'task-entry',
      botId: 'doc-bot',
      kind: 'agent',
      turn: 1,
      data: {
        task: 't-done',
        artifact: { id: 'art-done', title: 'Final brief', updatedAt: 500 },
        verifiedFiles: [{ raw: 'briefs/final.md', relativePath: 'briefs/final.md', name: 'final.md', kind: 'md', size: 120 }],
      },
    }),
    makeEntry({
      id: 'thread-entry',
      botId: 'doc-bot',
      kind: 'agent',
      turn: 2,
      data: {
        thread: { id: 'th-work', title: 'Draft plan' },
        task: 't-working',
        artifact: { id: 'art-work', title: 'Draft plan', updatedAt: 700 },
      },
    }),
  ]
  const artifacts = new Map<string, Artifact>([
    ['art-done', { id: 'art-done', botId: 'doc-bot', title: 'Final brief v2', size: 320, sha256: 'abc', createdAt: 400, updatedAt: 600 }],
  ])
  const model = buildSessionFlow({
    bot,
    entries,
    conversations: [],
    members: [],
    allBots: new Map([['doc-bot', bot]]),
    artifacts,
  })

  assert.equal(model.summary.totalTasks, 7)
  assert.equal(model.summary.activeCount, 2)
  assert.equal(model.summary.needsYouCount, 1)
  assert.equal(model.summary.failedCount, 1)
  assert.equal(model.summary.stoppedCount, 1)
  assert.equal(model.summary.doneCount, 2)
  assert.equal(
    model.summary.activeCount + model.summary.needsYouCount + model.summary.failedCount + model.summary.stoppedCount + model.summary.doneCount,
    model.summary.totalTasks,
    'every task lands in exactly one status bucket',
  )
  const expectedByFilter = {
    all: 7,
    active: model.summary.activeCount,
    needsYou: model.summary.needsYouCount,
    failed: model.summary.failedCount,
    stopped: model.summary.stoppedCount,
    done: model.summary.doneCount,
  } as const
  for (const [filter, expected] of Object.entries(expectedByFilter)) {
    assert.equal(
      model.tasks.filter((task) => matchesSessionFilter(task.status, filter as keyof typeof expectedByFilter)).length,
      expected,
      `filter ${filter} matches its stat count`,
    )
  }

  assert.equal('contexts' in model, false)
  const byId = new Map(model.tasks.map((task) => [task.taskId, task]))
  assert.deepEqual(byId.get('t-done')?.documents.map((d) => [d.kind, d.title, d.artifactId]), [
    ['artifact', 'Final brief v2', 'art-done'],
    ['file', 'final.md', null],
  ])
  assert.deepEqual(byId.get('t-working')?.documents.map((d) => [d.kind, d.artifactId]), [['artifact', 'art-work']])
  assert.deepEqual(byId.get('t-failed')?.documents, [])
  assert.equal(model.tasks.filter((task) => task.sourceKind === 'routine').length, 1)
})

test('Tasks tab has no top-level document list while task detail and thread tabs own artifacts', () => {
  const view = readFileSync(new URL('./SessionFlowView.tsx', import.meta.url), 'utf8')
  const thread = readFileSync(new URL('./ThreadChat.tsx', import.meta.url), 'utf8')
  const details = readFileSync(new URL('./DetailsPanel.tsx', import.meta.url), 'utf8')

  assert.doesNotMatch(view, /previewFiles|previewRoles|model\.contexts|Document context/)
  assert.match(view, /data-testid="session-flow-task-detail"/)
  assert.match(view, /handleDocumentActivate/)
  assert.match(view, /tr\('Tasks'\)/)
  assert.match(view, /contextLine\(task\.context, tr\)/)
  assert.match(view, /const \[showRoutines, setShowRoutines\] = useState\(false\)/)
  assert.match(thread, /openArtifact=\{openArtifact\}/)
  assert.match(details, /\{ id: 'flow', label: 'Tasks' \}/)
})
