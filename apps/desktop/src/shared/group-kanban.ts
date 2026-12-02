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

export interface KanbanBoard {
  goal: string
  tasks: KanbanTask[]
}

export const emptyKanbanBoard = (): KanbanBoard => ({ goal: '', tasks: [] })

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

/** A host answer is data, not trusted UI state: drop malformed cards rather than rendering them. */
export function parseKanbanBoard(value: unknown): KanbanBoard {
  if (!value || typeof value !== 'object') return emptyKanbanBoard()
  const raw = value as Record<string, unknown>
  const tasks = Array.isArray(raw.tasks) ? raw.tasks : []
  return {
    goal: asString(raw.goal),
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

/** The quote only fills the composer; sending stays the user's own action. */
export function quoteKanbanTask(draft: string, task: KanbanTask, statusLabel: string): string {
  const lines = [`【项目看板】${task.title}`, `状态：${statusLabel}`]
  if (task.description.trim()) lines.push(task.description.trim())
  const text = lines.join('\n')
  return draft.trim() ? `${draft.replace(/\s+$/, '')}\n${text}` : text
}
