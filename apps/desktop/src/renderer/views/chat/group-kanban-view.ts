import { checklistProgress, filterKanbanTasks, type KanbanBoard, type KanbanCriterion, type KanbanStatus, type KanbanTask } from '../../../shared/group-kanban.ts'
import type { PluginGroupDetailsTabEntry } from '../../../shared/plugin-slots.ts'

/** Fixed vertical display order for group shared tasks: review first, delivered last. */
export const KANBAN_GROUP_ORDER = ['review', 'in_progress', 'todo', 'done'] as const satisfies readonly KanbanStatus[]

export const DEFAULT_COLLAPSED_KANBAN_GROUPS: Readonly<Record<KanbanStatus, boolean>> = {
  review: false,
  in_progress: false,
  todo: false,
  done: true,
}

export interface KanbanTaskGroup {
  status: KanbanStatus
  tasks: KanbanTask[]
  showAttentionDot: boolean
  folded: boolean
}

export function createDefaultCollapsedGroups(): Record<KanbanStatus, boolean> {
  return { ...DEFAULT_COLLAPSED_KANBAN_GROUPS }
}

export function showKanbanToolbar(board: KanbanBoard): boolean {
  return board.tasks.length > 0
}

export function kanbanGoalDisplay(goal: string): { text: string; isPlaceholder: boolean } {
  const trimmed = goal.trim()
  return { text: trimmed, isPlaceholder: trimmed.length === 0 }
}

/** The goal card shows `{done}/{total}` only when there are criteria to count. */
export function checklistAccessory(board: KanbanBoard): string | null {
  const { done, total } = checklistProgress(board)
  return total === 0 ? null : `${done}/${total}`
}

export function kanbanAnnouncementSummary(announcement: string): string {
  return announcement.trim().replace(/\s+/g, ' ')
}

/** A one-line summary of the announcement, cut at a word boundary where there is one. */
export function announcementPreview(announcement: string, limit = 80): string {
  const summary = kanbanAnnouncementSummary(announcement)
  if (summary.length <= limit) return summary
  const cut = summary.slice(0, limit)
  const space = cut.lastIndexOf(' ')
  return `${space > limit / 2 ? cut.slice(0, space) : cut}…`
}

export function nextCriterionId(checklist: readonly KanbanCriterion[]): string {
  let id = `criterion-${Date.now().toString(36)}`
  let suffix = 2
  while (checklist.some((item) => item.id === id)) id = `criterion-${Date.now().toString(36)}-${suffix++}`
  return id
}

export function resolveKanbanOwnerName(
  ownerId: string,
  members: readonly { id: string; name: string }[],
  unassignedLabel: string,
  unknownLabel: string,
): string {
  if (!ownerId) return unassignedLabel
  return members.find((member) => member.id === ownerId)?.name || unknownLabel
}

export function groupKanbanTasks(
  board: KanbanBoard,
  statusFilter: KanbanStatus | 'all',
  ownerFilter: string,
  collapsed: Readonly<Record<KanbanStatus, boolean>>,
): KanbanTaskGroup[] {
  const filtered = filterKanbanTasks(board, statusFilter, ownerFilter)
  const groups: KanbanTaskGroup[] = []
  for (const status of KANBAN_GROUP_ORDER) {
    const tasks = filtered.filter((task) => task.status === status)
    if (tasks.length === 0) continue
    groups.push({
      status,
      tasks,
      showAttentionDot: status === 'review',
      folded: statusFilter === status ? false : Boolean(collapsed[status]),
    })
  }
  return groups
}

export function hasGroupExtensionViews(tabs: readonly PluginGroupDetailsTabEntry[]): boolean {
  return tabs.length > 0
}
