import type { Entry } from '../../shared/models.ts'
import type { WorkTask } from '../../shared/work.ts'
import type { RunSummary } from './workflows/workflow.ts'

/** Presentation only: the host's two identities stay separate. Never a scheduling input. */
export type TaskRecord = {
  key: string
  computerId: string
  computerName: string
  botId: string | null
  botName: string | null
  title: string
  status: string
  bucket: TaskBucket
  /** A run started for a task, or a task that started a run: one record, one machine, no name guessing. */
  taskId: string | null
  source: string
  routine: boolean
  time: number
} & ({ kind: 'work'; task: WorkTask } | { kind: 'run'; workflowId: string; run: RunSummary })

export const TASK_BUCKETS = ['decision', 'review', 'active', 'attention', 'done'] as const
export type TaskBucket = typeof TASK_BUCKETS[number]
export const TASK_BUCKET_TITLES: Record<TaskBucket, string> = {
  decision: 'Needs your decision', review: 'Awaiting review', active: 'In progress', attention: 'Failed / needs attention', done: 'Completed',
}

export function taskBucket(status: string): TaskBucket {
  switch (status) {
    case 'needsYou': case 'approval': return 'decision'
    case 'awaitingReview': return 'review'
    case 'waiting': case 'working': case 'running': case 'stopping': return 'active'
    case 'done': return 'done'
    // Unknown states need attention, never silently "done".
    default: return 'attention'
  }
}

export const workRecordKey = (computerId: string, botId: string, taskId: string) => JSON.stringify(['work', computerId, botId, taskId])
export const runRecordKey = (computerId: string, runId: string) => JSON.stringify(['run', computerId, runId])

export function workRecord(computerId: string, computerName: string, bot: { id: string; name: string; plain?: boolean }, task: WorkTask): TaskRecord {
  const routine = task.source?.kind === 'routine'
  return {
    kind: 'work', key: workRecordKey(computerId, bot.id, task.id), computerId, computerName,
    botId: bot.id, botName: bot.plain ? null : bot.name, title: task.title, status: task.status, bucket: taskBucket(task.status), taskId: task.id,
    source: routine ? 'Routine' : task.source?.kind === 'request' ? 'Bot request' : task.startedBy ? 'External app' : task.origin === 'user' ? 'Manual' : 'Bot task',
    routine, time: task.endedAt ?? task.startedAt ?? task.createdAt, task,
  }
}

export type TaskRunRecord = Extract<TaskRecord, { kind: 'run' }>

export function runRecord(computerId: string, computerName: string, workflowId: string, run: RunSummary): TaskRunRecord {
  return {
    kind: 'run', key: runRecordKey(computerId, run.id), computerId, computerName, botId: null, botName: null,
    title: `${run.workflowTitle || workflowId} · #${run.number}`, status: run.status, bucket: taskBucket(run.status), taskId: run.taskId ?? null,
    source: ({ manual: 'Manual', schedule: 'Schedule', webhook: 'Webhook' } as Record<string, string>)[run.source] ?? run.source,
    routine: run.source === 'schedule', time: run.endedAt ?? run.startedAt, workflowId, run,
  }
}

export interface TaskFilter { query: string; bot: string | null; scope: 'all' | 'local' | 'remote'; view: 'all' | 'decision' | 'review' | 'active' | 'routine' }
export const taskBotKey = (computerId: string, botId: string) => JSON.stringify([computerId, botId])

export function filterTaskRecords(records: readonly TaskRecord[], filter: TaskFilter, localId: string | null): TaskRecord[] {
  const query = filter.query.trim().toLocaleLowerCase()
  return records.filter((r) =>
    (!filter.bot || (r.botId !== null && taskBotKey(r.computerId, r.botId) === filter.bot))
    && (filter.scope === 'all' || (filter.scope === 'local' ? r.computerId === localId : r.computerId !== localId))
    && (filter.view === 'all' || (filter.view === 'routine' ? r.routine : r.bucket === filter.view))
    && (!query || [r.title, r.botName, r.computerName, r.source, r.status, r.kind === 'run' ? `Workflow ${r.taskId ?? ''}` : ''].join(' ').toLocaleLowerCase().includes(query)),
  ).sort((a, b) => b.time - a.time || a.key.localeCompare(b.key))
}

/** The loaded current session only; no timestamp/turn-number guessing. */
export function conversationEntries(entries: readonly Entry[]): Entry[] {
  const boundary = entries.findLastIndex((e) => e.data.newSession === true)
  return entries.slice(boundary + 1).filter((e) => !e.data.removed)
}

/** Only explicit links; a WorkTask id is not its worker thread id. */
export function conversationWork(work: readonly WorkTask[], entries: readonly Entry[], threadTaskId?: string): WorkTask[] {
  if (threadTaskId) return work.filter((t) => t.id === threadTaskId)
  const ids = new Set<string>()
  const threads = new Set<string>()
  for (const e of conversationEntries(entries)) {
    if (e.data.task) ids.add(e.data.task)
    if (e.data.fromThread) ids.add(e.data.fromThread.taskId)
    if (e.data.thread) threads.add(e.data.thread.id)
  }
  return work.filter((t) => ids.has(t.id) || (t.thread !== null && threads.has(t.thread)))
}
