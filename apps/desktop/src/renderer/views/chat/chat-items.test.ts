import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { Entry } from '@shared/models'
import { buildChat, groupTaskFoldHead, showingRoutineRuns, type GroupTaskFold } from './chat-items.ts'

let seq = 0
const notice = (text: string, routineId: string, data: object = {}, after = 0) => {
  seq += 1
  return { id: `e${seq}`, seq, kind: 'notice', createdAt: seq * 1000 + after, data: { text, routineId, ...data } } as unknown as Entry
}
const run = (routineId: string, name: string, after = 0) => notice(`Routine · ${name}`, routineId, { runId: 'r' }, after)
const lines = (entries: Entry[]) =>
  buildChat(entries).map((item) => (item.kind === 'separator' ? '—' : item.kind === 'routineRuns' ? `${item.entry.data.text} (${item.count})` : item.entry.data.text))

test("a routine's runs in a row are one counted line under its latest name", () => {
  const scouts = [...Array.from({ length: 12 }, () => run('a', 'Scout')), run('a', 'Scout triage')]
  assert.deepEqual(lines(scouts), ['—', 'Routine · Scout triage (13)'])
  assert.equal(buildChat(scouts).at(-1)!.id, scouts[0]!.id)
})

test('anything between them starts a new line, and a pause alone does not', () => {
  const entries = [
    run('a', 'A'), run('a', 'A'), run('b', 'B'), run('a', 'A'),
    notice('Routine could not finish: no', 'a', { runId: 'r', retry: false }), run('a', 'A'),
    notice('Updated routine: A', 'a'), run('a', 'A'),
    run('a', 'A', 4_000_000),
  ]
  assert.deepEqual(lines(entries), ['—', 'Routine · A (2)', 'Routine · B', 'Routine · A', 'Routine could not finish: no', 'Routine · A', 'Updated routine: A', '—', 'Routine · A (2)'])
  assert.equal(buildChat(entries).at(-2)!.id, `sep-${entries[7]!.id}`)
})

const checkIn = (i: number, createdAt: number) =>
  ({ id: `c${i}`, seq: i, kind: 'notice', createdAt, data: { text: 'Routine · Check in', routineId: 'c', runId: `r${i}` } }) as unknown as Entry

test("a twice-daily routine's runs, days apart, are one line under the latest run's separator", () => {
  // 5 PM and 2 AM, from Dec 10 5 PM to Dec 16 5 PM.
  const start = Date.UTC(2026, 11, 10, 17)
  const runs = Array.from({ length: 13 }, (_, i) => checkIn(i, start + Math.ceil(i / 2) * 9 * 3_600_000 + Math.floor(i / 2) * 15 * 3_600_000))
  const latest = runs.at(-1)!
  assert.deepEqual(buildChat(runs), [
    { id: 'sep-c0', kind: 'separator', date: latest.createdAt },
    { id: 'c0', kind: 'routineRuns', entry: latest, count: 13 },
  ])
  // A reply right after the latest run is no new section.
  const reply = { id: 'reply', seq: 99, kind: 'agent', createdAt: latest.createdAt + 60_000, data: { text: 'All good', final: true } } as unknown as Entry
  assert.deepEqual(lines([...runs, reply]), ['—', 'Routine · Check in (13)', 'All good'])
})

test('a line that starts within the hour of a message gets its own separator once a later run joins it', () => {
  const said = { id: 'said', seq: 0, kind: 'user', createdAt: 0, data: { text: 'hi' } } as unknown as Entry
  const later = checkIn(1, 9 * 3_600_000)
  assert.deepEqual(lines([said, checkIn(0, 60_000)]), ['—', 'hi', 'Routine · Check in'])
  const items = buildChat([said, checkIn(0, 60_000), later])
  assert.deepEqual(items.map((item) => item.kind), ['separator', 'entry', 'separator', 'routineRuns'])
  assert.deepEqual(items[2], { id: 'sep-c0', kind: 'separator', date: later.createdAt })
})

test("an older host's failure notice, which has no retry key, stays its own line", () => {
  const failed = notice('Routine could not finish: old', 'a', { runId: 'r', style: 'error' })
  assert.deepEqual(lines([run('a', 'A'), failed]), ['—', 'Routine · A', 'Routine could not finish: old'])
})

test('with routine runs hidden, only what the user needs from a routine stays: its reply, a failure to retry, Created routine', () => {
  const reply = { id: 'reply', seq: 99, kind: 'agent', createdAt: 99_000, data: { text: 'Cleaned 3 worktrees', final: true } } as unknown as Entry
  const entries = [
    notice('Created routine: A', 'a'),
    run('a', 'A'),
    notice('Routine could not finish: limit. Trying again in 5 minutes.', 'a', { runId: 'r', retry: false, style: 'info' }),
    notice('Routine could not finish: timed out', 'a', { runId: 'r', retry: true, style: 'error' }),
    reply,
  ]
  assert.deepEqual(lines(showingRoutineRuns(entries, false)), ['—', 'Created routine: A', 'Routine could not finish: timed out', 'Cleaned 3 worktrees'])
  assert.equal(showingRoutineRuns(entries, true), entries)
})

test("with routine runs hidden, a workflow's lines stay: they carry a runId too, but no routine", () => {
  const workflow = (text: string, kind: string) =>
    ({ id: `w${++seq}`, seq, kind: 'notice', createdAt: seq * 1000, data: { text, workflowId: 'w', runId: 'wr', stepId: 's', notice: kind } }) as unknown as Entry
  const entries = [workflow('Workflow · Release', 'workflow'), workflow('Shipped 2.61.1', 'workflow-output')]
  assert.deepEqual(showingRoutineRuns(entries, false), entries)
})

test('requests in a row in one conversation between bots are one line', () => {
  const asked = (conversation: string) => notice('Review it', '', { conversation: { id: conversation } })
  const entries = [asked('dex'), asked('dex'), asked('owen'), asked('dex')]
  assert.deepEqual(buildChat(entries).flatMap((item) => (item.kind === 'conversation' ? [item.entries.length] : [])), [2, 1, 1])
})

test('workflow approval and handoff cards stay visible individually in chat', () => {
  const approval = {
    id: 'wa-1', seq: ++seq, kind: 'notice', createdAt: 1000,
    data: {
      text: 'Workflow · Deploy',
      notice: 'workflow-approval',
      workflowId: 'w',
      runId: 'r1',
      stepId: 's1',
      workflowApproval: { workflowId: 'w', workflowTitle: 'Deploy', runId: 'r1', stepId: 's1', question: 'Ship?', status: 'pending' },
    },
  } as unknown as Entry
  const handoff = {
    id: 'wh-1', seq: ++seq, kind: 'notice', createdAt: 2000,
    data: {
      text: 'Workflow · Deploy · Done',
      notice: 'workflow-handoff',
      workflowId: 'w',
      runId: 'r1',
      workflowHandoff: { workflowId: 'w', workflowTitle: 'Deploy', runId: 'r1', runNumber: 1, status: 'done', output: 'OK' },
    },
  } as unknown as Entry
  assert.deepEqual(showingRoutineRuns([approval, handoff], false), [approval, handoff])
  const items = buildChat([approval, handoff])
  assert.equal(items.filter((i) => i.kind === 'entry').length, 2)
})
const groupTask = (id: string, bot: string, status: string, createdAt: number, title = `Task ${id}`) =>
  ({ id, seq: createdAt, kind: 'agent', botId: 'room', createdAt, data: {
    text: `${status}: ${title}`, author: bot, final: true,
    groupTask: { bot, task: `t-${id}`, title, status },
  } }) as unknown as Entry

test('consecutive groupTask lines from one bot fold into a compact counted summary with failures called out', () => {
  const events = [
    groupTask('s1', 'ada', 'stopped', 1000),
    groupTask('s2', 'ada', 'stopped', 1100),
    groupTask('s3', 'ada', 'stopped', 1200),
    groupTask('a1', 'ada', 'started', 1300),
    groupTask('a2', 'ada', 'started', 1400),
    groupTask('a3', 'ada', 'started', 1500),
  ]
  const items = buildChat(events)
  assert.equal(items.length, 1)
  const fold = items[0] as GroupTaskFold
  assert.equal(fold.kind, 'groupTaskFold')
  assert.equal(fold.bot, 'ada')
  assert.equal(fold.entries.length, 6)
  assert.deepEqual(fold.counts, [{ status: 'stopped', count: 3 }, { status: 'started', count: 3 }])
  assert.equal(fold.failed, 0)
  assert.equal(groupTaskFoldHead(fold, (text) => text), '3 stopped · 3 started')

  const failed = buildChat([...events, groupTask('f1', 'ada', 'failed', 1600)])[0] as GroupTaskFold
  assert.equal(failed.failed, 1)
  assert.equal(groupTaskFoldHead(failed, (text) => text), '3 stopped · 3 started · 1 failed · Show task events')
  const zh: Record<string, string> = {
    '%d stopped · %d started · %d failed · Show task events': '%d 项已停止 · %d 项已开始 · %d 个失败 · 显示任务事件',
    '%d stopped · %d started': '%d 项已停止 · %d 项已开始',
    '%d stopped': '%d 项已停止',
    '%d started': '%d 项已开始',
    '{count} failed': '{count} 个失败',
    'Show task events': '显示任务事件',
  }
  assert.equal(groupTaskFoldHead(failed, (text) => zh[text] ?? text), '3 项已停止 · 3 项已开始 · 1 个失败 · 显示任务事件', 'the composite key wins')
  const combined = buildChat([groupTask('a1', 'ada', 'started', 1000), groupTask('d1', 'ada', 'done', 1100), groupTask('s1', 'ada', 'stopped', 1200)])[0] as GroupTaskFold
  assert.equal(groupTaskFoldHead(combined, (text) => text), '1 started · 1 done · 1 stopped')
  const partial: Record<string, string> = {
    '%d stopped': '%d 项已停止',
    '%d started': '%d 项已开始',
    '%d done': '%d 项已完成',
    '{count} failed': '{count} 个失败',
    'Show task events': '显示任务事件',
  }
  assert.equal(groupTaskFoldHead(failed, (text) => partial[text] ?? text), '3 项已停止 · 3 项已开始 · 1 个失败 · 显示任务事件', 'falls back to per-status keys plus the failure callout')
  assert.equal(groupTaskFoldHead(combined, (text) => partial[text] ?? text), '1 项已开始 · 1 项已完成 · 1 项已停止')
})

test('a different bot or an ordinary message breaks the groupTask fold', () => {
  const first = groupTask('s1', 'ada', 'stopped', 1000)
  const second = groupTask('s2', 'ada', 'stopped', 1100)
  const other = groupTask('s3', 'bob', 'started', 1200)
  const reply = { id: 'reply', seq: 1250, kind: 'agent', botId: 'room', createdAt: 1250, data: { text: 'On it', author: 'ada', final: true } } as unknown as Entry
  assert.deepEqual(buildChat([first, other]).map((item) => item.kind), ['entry', 'entry'])
  assert.deepEqual(buildChat([first, second, reply, groupTask('s4', 'ada', 'done', 1300)]).map((item) => item.kind), ['groupTaskFold', 'entry', 'entry'])
  const fold = buildChat([first, second, reply, groupTask('s4', 'ada', 'done', 1300)])[0] as GroupTaskFold
  assert.equal(fold.entries.length, 2)
})

test('a single groupTask line stays its own compact entry', () => {
  const items = buildChat([groupTask('s1', 'ada', 'stopped', 1000)])
  assert.equal(items.length, 1)
  assert.equal(items[0].kind, 'entry')
})
