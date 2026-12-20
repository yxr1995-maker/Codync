import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { Entry } from '../../shared/models.ts'
import { type WorkTask } from '../../shared/work.ts'
import type { RunSummary } from './workflows/workflow.ts'
import { TASK_BUCKETS, conversationEntries, conversationWork, filterTaskRecords, runRecord, taskBotKey, taskBucket, workRecord, type TaskFilter } from './task-records.ts'

const task = (id: string, patch: Partial<WorkTask> = {}): WorkTask => ({
  id, title: id, status: 'working', activity: '', thread: null, wait: null, cutIn: false, createdAt: 100,
  startedAt: null, endedAt: null, result: '', source: null, worktree: null, folder: null, ownFolder: false,
  talk: false, agent: null, talkFiles: false, seat: null, runsOn: null, background: [], pr: null, origin: 'bot', dot: null, ...patch,
})
const run = (patch: Partial<RunSummary> = {}): RunSummary => ({ id: 'shared', number: 1, source: 'manual', status: 'running', startedAt: 200, ...patch })
const bot = { id: 'b', name: 'Writer' }
const filter: TaskFilter = { query: '', bot: null, scope: 'all', view: 'all' }
const entry = (id: string, data: Entry['data']): Entry => ({ id, botId: 'b', kind: 'notice', seq: 1, turn: 1, createdAt: 100, updatedAt: 100, rev: 1, data })

test('buckets follow real wire states and preserve review as a distinct state', () => {
  assert.deepEqual(TASK_BUCKETS, ['decision', 'review', 'active', 'attention', 'done'])
  for (const status of ['needsYou', 'approval']) assert.equal(taskBucket(status), 'decision')
  assert.equal(taskBucket('awaitingReview'), 'review')
  for (const status of ['waiting', 'working', 'running', 'stopping']) assert.equal(taskBucket(status), 'active')
  assert.equal(taskBucket('done'), 'done')
  for (const status of ['failed', 'stopped', 'future-state', 'review']) assert.equal(taskBucket(status), 'attention')
})

test('a run record shows the workflow title and falls back to its id', () => {
  const named = runRecord('local', 'Mac', 'wf-1', run({ workflowTitle: 'Deploy' }))
  assert.equal(named.title, 'Deploy · #1')
  assert.equal(named.workflowId, 'wf-1')
  assert.equal(runRecord('local', 'Mac', 'wf-2', run()).title, 'wf-2 · #1')
})

test('a legacy awaiting-review run keeps its state and originating task id', () => {
  const linked = runRecord('local', 'Mac', 'flow', run({ status: 'awaitingReview', taskId: 'task-42' }))
  assert.equal(linked.taskId, 'task-42')
  assert.equal(linked.bucket, 'review')
  assert.equal(filterTaskRecords([linked], { ...filter, query: 'task-42' }, 'local').length, 1)
  assert.equal(filterTaskRecords([linked], { ...filter, query: 'task-42' }, 'local')[0].taskId, 'task-42')
})

test('work and runs retain distinct namespaced identities across bots and computers', () => {
  const records = [workRecord('local', 'Mac', bot, task('shared', { thread: null })), workRecord('remote', 'Cloud', bot, task('shared')), workRecord('local', 'Mac', { id: 'other', name: 'Other' }, task('shared')), runRecord('local', 'Mac', 'flow', run())]
  assert.equal(new Set(records.map((r) => r.key)).size, 4)
  assert.equal(filterTaskRecords(records, filter, 'local').length, 4)
  assert.equal(records[0].kind, 'work')
  assert.equal(records[3].kind, 'run')
})

test('sources remain metadata and routine runs stay discoverable', () => {
  assert.equal(workRecord('local', 'Mac', bot, task('r', { source: { kind: 'routine', id: 'r' } })).source, 'Routine')
  assert.equal(workRecord('local', 'Mac', bot, task('q', { source: { kind: 'request', id: 'peer' } })).source, 'Bot request')
  assert.equal(workRecord('local', 'Mac', bot, task('a', { startedBy: 'tool' })).source, 'External app')
  assert.equal(workRecord('local', 'Mac', bot, task('u', { origin: 'user' })).source, 'Manual')
  for (const [source, label] of [['manual', 'Manual'], ['schedule', 'Schedule'], ['webhook', 'Webhook'], ['future', 'future']]) {
    assert.equal(runRecord('local', 'Mac', 'flow', run({ source })).source, label)
  }
})

test('scope, bot, search and routine filters do not relabel or duplicate records', () => {
  const work = workRecord('local', 'Mac', bot, task('Current task', { status: 'needsYou' }))
  const scheduled = runRecord('cloud', 'Cloud', 'flow', run({ source: 'schedule' }))
  const records = [work, scheduled]
  const apply = (patch: Partial<TaskFilter>) => filterTaskRecords(records, { ...filter, ...patch }, 'local')
  assert.deepEqual(apply({ scope: 'local' }), [work])
  assert.deepEqual(apply({ scope: 'remote' }), [scheduled])
  assert.deepEqual(apply({ bot: taskBotKey('local', bot.id) }), [work])
  assert.deepEqual(apply({ query: '  WORKFLOW  ' }), [scheduled])
  assert.deepEqual(apply({ query: 'writer' }), [work])
  assert.deepEqual(apply({ view: 'routine' }), [scheduled])
  assert.deepEqual(apply({ view: 'decision' }), [work])
  assert.deepEqual(apply({ view: 'active' }), [scheduled])
  assert.deepEqual(apply({}), [scheduled, work])
})

test('current session tasks require explicit links, not matching time or bot ownership', () => {
  const work = [task('old'), task('direct'), task('reply'), task('worker', { thread: 'th-worker' }), task('unrelated'), task('removed')]
  const entries = [entry('old', { task: 'old' }), entry('boundary', { newSession: true }), entry('direct', { task: 'direct' }), entry('reply', { fromThread: { taskId: 'reply', title: 'Reply' } }), entry('thread', { thread: { id: 'th-worker', title: 'Worker' } }), entry('removed', { task: 'removed', removed: true })]
  assert.deepEqual(conversationWork(work, entries).map((t) => t.id), ['direct', 'reply', 'worker'])
  assert.equal(conversationEntries(entries).length, 3)
  assert.deepEqual(conversationWork(work, [], 'worker').map((t) => t.id), ['worker'])
  assert.deepEqual(conversationWork(work, [], 'th-worker'), [])
  assert.deepEqual(conversationWork(work, []), [])
})
