import type { GroupActivity } from '@shared/models.ts'

/** What a chat is allowed to show: the Host's group plus the active task or member, when the view has one. */
export interface ActivityScope {
  groupId: string
  /** The open thread's task. Only rows for this task or with no task are shown. */
  taskId?: string | null
  /** The member whose side chat is open. Only that member's rows are shown. */
  memberId?: string | null
}

const phraseOf = (item: GroupActivity) => `${item.status}\u0000${item.title ?? ''}\u0000${item.activity}`

/** Keep only the rows belonging to the chat's group and, when present, its task or member. */
export function scopeActivities(activities: readonly GroupActivity[] | null | undefined, scope: ActivityScope): GroupActivity[] | null {
  if (activities == null) return null
  return activities.filter((item) => {
    if (item.groupId !== scope.groupId && item.botId !== scope.groupId) return false
    // In the group's own message flow, hide background worker steps and queued capsules; member turns stay.
    // A thread or member side chat still scopes to its own task or member.
    if (!scope.taskId && !scope.memberId && (item.taskId || item.status === 'queued' || item.activity === 'Working…')) return false
    if (scope.taskId && item.taskId && item.taskId !== scope.taskId) return false
    if (scope.memberId && item.botId !== scope.memberId) return false
    return true
  })
}

interface Held {
  item: GroupActivity
  at: number
}

export interface ActivityPresentation {
  /** Rows the user sees; a row with a pending phrase keeps showing its old phrase. */
  shown: GroupActivity[]
  /** The newest phrase for an id, held until a fixed deadline from the first change. */
  pending: ReadonlyMap<string, Held>
  /** Rows whose Host snapshot no longer has the id, kept for their exit grace. */
  leaving: ReadonlyMap<string, Held>
  /** The last snapshot, so a timer can tell whether a held row still exists. */
  current: ReadonlyMap<string, GroupActivity>
}

export const phraseHoldMs = 800
export const exitGraceMs = 600

export const emptyPresentation: ActivityPresentation = {
  shown: [],
  pending: new Map(),
  leaving: new Map(),
  current: new Map(),
}

/**
 * Applies one Host snapshot. `current === null` is an older host: the presentation is cleared so the legacy single
 * indicator can take over. An empty array is a real snapshot: present rows finish their 600 ms exit first.
 */
export function applySnapshot(current: GroupActivity[] | null, state: ActivityPresentation, now: number): ActivityPresentation {
  if (current === null) return emptyPresentation
  const byId = new Map(current.map((item) => [item.id, item]))
  const shown: GroupActivity[] = []
  const pending = new Map(state.pending)
  const leaving = new Map(state.leaving)

  for (const item of current) {
    leaving.delete(item.id)
    const old = state.shown.find((shownItem) => shownItem.id === item.id)
    if (!old) {
      shown.push(item)
      pending.delete(item.id)
      continue
    }
    if (phraseOf(old) === phraseOf(item)) {
      // A new timer or turn on the same phrase is not a phrase change.
      shown.push(item)
      if (pending.has(item.id) && phraseOf(pending.get(item.id)!.item) === phraseOf(item)) pending.delete(item.id)
      continue
    }
    shown.push(old)
    if (!pending.has(item.id)) pending.set(item.id, { item, at: now + phraseHoldMs })
    else pending.set(item.id, { ...pending.get(item.id)!, item })
  }

  for (const old of state.shown) {
    if (byId.has(old.id) || leaving.has(old.id)) continue
    leaving.set(old.id, { item: old, at: now + exitGraceMs })
  }
  // An id that reappeared while leaving was already removed above; keep the display order stable.
  for (const item of state.shown) {
    if (!byId.has(item.id) && leaving.has(item.id)) shown.push(item)
  }
  const ordered = current.map((item) => shown.find((s) => s.id === item.id)!).filter(Boolean)
  const gone = shown.filter((s) => !byId.has(s.id) && leaving.has(s.id))
  return { shown: [...ordered, ...gone], pending, leaving, current: byId }
}

/** Runs the two fixed deadlines. A rapid update replaces the pending phrase without moving its deadline. */
export function advancePresentation(state: ActivityPresentation, now: number): ActivityPresentation {
  if (state === emptyPresentation) return state
  let changed = false
  const shown = state.shown.filter((item) => {
    const held = state.leaving.get(item.id)
    if (held && held.at <= now) {
      changed = true
      return false
    }
    return true
  })
  const pending = new Map(state.pending)
  for (const [id, held] of pending) {
    if (held.at > now) continue
    changed = true
    pending.delete(id)
    if (!state.current.has(id)) continue
    const at = shown.findIndex((item) => item.id === id)
    if (at >= 0) shown[at] = held.item
    else shown.push(held.item)
  }
  const leaving = new Map(state.leaving)
  for (const [id, held] of leaving) if (held.at <= now) { changed = true; leaving.delete(id) }
  if (!changed) return state
  return { ...state, shown, pending, leaving }
}

/** The time the next timer must wake, or null when nothing is held. */
export function nextWake(state: ActivityPresentation): number | null {
  let next: number | null = null
  for (const held of [...state.pending.values(), ...state.leaving.values()]) next = next === null ? held.at : Math.min(next, held.at)
  return next
}
