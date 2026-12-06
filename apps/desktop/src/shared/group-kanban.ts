/** The group details board. Columns map to the plugin's four states, without touching its workspace SSOT. */
export const KANBAN_COLUMNS = ['todo', 'in_progress', 'review', 'done'] as const
export type KanbanStatus = (typeof KANBAN_COLUMNS)[number]
export const KANBAN_PRIORITIES = ['low', 'normal', 'high'] as const
export type KanbanPriority = (typeof KANBAN_PRIORITIES)[number]

export interface KanbanTask {
  id: string
  title: string
  description: string
  status: KanbanStatus
  owner: string
  priority: KanbanPriority
}

export interface KanbanCriterion {
  id: string
  title: string
  done: boolean
}

export interface KanbanBoard {
  /** Incremented by the host on every save; the client sends it back for a compare-and-set write. */
  revision: number
  goal: string
  announcement: string
  checklist: KanbanCriterion[]
  tasks: KanbanTask[]
}

export const emptyKanbanBoard = (): KanbanBoard => ({ revision: 1, goal: '', announcement: '', checklist: [], tasks: [] })

export type KanbanTab = 'members' | 'board'

/** Only one group-details tab is ever selected; an unknown request leaves the current one alone. */
export function selectGroupTab(current: KanbanTab, requested: string): KanbanTab {
  return requested === 'members' || requested === 'board' ? requested : current
}

/** A card's id binds it to one board; callers never pass an id from another conversation. */
export function upsertKanbanTask(board: KanbanBoard, task: KanbanTask): KanbanBoard {
  const exists = board.tasks.some((item) => item.id === task.id)
  return { ...board, tasks: exists ? board.tasks.map((item) => item.id === task.id ? task : item) : [...board.tasks, task] }
}

export function removeKanbanTask(board: KanbanBoard, id: string): KanbanBoard {
  return { ...board, tasks: board.tasks.filter((task) => task.id !== id) }
}

export function moveKanbanTask(board: KanbanBoard, id: string, status: KanbanStatus): KanbanBoard {
  return { ...board, tasks: board.tasks.map((task) => task.id === id ? { ...task, status } : task) }
}

export function filterKanbanTasks(board: KanbanBoard, status: KanbanStatus | 'all', owner: string): KanbanTask[] {
  return board.tasks.filter((task) => (status === 'all' || task.status === status) && (owner === 'all' || task.owner === owner))
}

function asString(value: unknown): string {
  return typeof value === 'string' ? value : ''
}

/** A host answer is data, not trusted UI state: drop malformed cards rather than rendering them. Records written
 * before revisions, the announcement and the acceptance criteria existed read with their defaults. */
export function parseKanbanBoard(value: unknown): KanbanBoard {
  if (!value || typeof value !== 'object') return emptyKanbanBoard()
  const raw = value as Record<string, unknown>
  const tasks = Array.isArray(raw.tasks) ? raw.tasks : []
  const checklist = Array.isArray(raw.checklist) ? raw.checklist : []
  return {
    revision: typeof raw.revision === 'number' && Number.isSafeInteger(raw.revision) && raw.revision >= 1 ? raw.revision : 1,
    goal: asString(raw.goal),
    announcement: asString(raw.announcement),
    checklist: checklist.flatMap((entry: unknown): KanbanCriterion[] => {
      if (!entry || typeof entry !== 'object') return []
      const criterion = entry as Record<string, unknown>
      const id = asString(criterion.id)
      const title = asString(criterion.title)
      if (!id || !title) return []
      return [{ id, title, done: criterion.done === true }]
    }),
    tasks: tasks.flatMap((entry: unknown): KanbanTask[] => {
      if (!entry || typeof entry !== 'object') return []
      const task = entry as Record<string, unknown>
      const id = asString(task.id)
      const title = asString(task.title)
      if (!id || !title) return []
      const status = asString(task.status)
      const priority = asString(task.priority)
      return [{
        id,
        title,
        description: asString(task.description),
        status: (KANBAN_COLUMNS as readonly string[]).includes(status) ? status as KanbanStatus : 'todo',
        owner: asString(task.owner),
        priority: (KANBAN_PRIORITIES as readonly string[]).includes(priority) ? priority as KanbanPriority : 'normal',
      }]
    }),
  }
}

/** How many acceptance criteria are ticked off, for the goal card's compact accessory. */
export function checklistProgress(board: KanbanBoard): { done: number; total: number } {
  return { done: board.checklist.filter((item) => item.done).length, total: board.checklist.length }
}

export function upsertKanbanCriterion(board: KanbanBoard, item: KanbanCriterion): KanbanBoard {
  const exists = board.checklist.some((entry) => entry.id === item.id)
  return {
    ...board,
    checklist: exists
      ? board.checklist.map((entry) => entry.id === item.id ? item : entry)
      : [...board.checklist, item],
  }
}

export function removeKanbanCriterion(board: KanbanBoard, id: string): KanbanBoard {
  return { ...board, checklist: board.checklist.filter((item) => item.id !== id) }
}

/** The quote only fills the composer; sending stays the user's own action. */
export function quoteKanbanTask(draft: string, task: KanbanTask, statusLabel: string): string {
  const lines = [`【项目看板】${task.title}`, `状态：${statusLabel}`]
  if (task.description.trim()) lines.push(task.description.trim())
  const text = lines.join('\n')
  return draft.trim() ? `${draft.replace(/\s+$/, '')}\n${text}` : text
}
