import { useSyncExternalStore } from 'react'
/** Only the Bot type is needed here. A relative import keeps the external store testable under plain Node. */
import type { Bot } from '../../shared/models.ts'

/** Frame scheduler: the browser supplies rAF; tests inject one to advance frames deterministically. */
export type FrameScheduler = (callback: () => void) => () => void
export type WorkProcessSnapshot = ReadonlyMap<string, Bot>

const browserFrame: FrameScheduler = (callback) => {
  const frame = globalThis.requestAnimationFrame?.(callback)
  if (frame !== undefined) return () => globalThis.cancelAnimationFrame?.(frame)
  let done = false
  queueMicrotask(() => {
    if (!done) callback()
  })
  return () => { done = true }
}

/** Holds the next process snapshot and announces it at most once per frame. */
export class WorkProcessStore {
  private snapshot: WorkProcessSnapshot = new Map()
  private next: WorkProcessSnapshot | null = null
  private frame: (() => void) | null = null
  private listeners = new Set<() => void>()

  private readonly schedule: FrameScheduler

  constructor(schedule: FrameScheduler = browserFrame) {
    this.schedule = schedule
  }

  /** Entry/clientNonce handling stays on the mirror's synchronous path; this sees only whole bot snapshots. */
  put(bot: Bot) {
    const next = new Map(this.next ?? this.snapshot)
    next.set(bot.id, bot)
    this.next = next
    this.scheduleFrame()
  }

  remove(id: string) {
    const base = this.next ?? this.snapshot
    if (!base.has(id)) return
    const next = new Map(base)
    next.delete(id)
    this.next = next
    this.scheduleFrame()
  }

  clear() {
    if ((this.next ?? this.snapshot).size === 0) return
    this.next = new Map()
    this.scheduleFrame()
  }

  /** The update is visible to a render that happens before the frame, but listeners run once in that frame. */
  flush() {
    if (!this.next) return
    this.snapshot = this.next
    this.next = null
    for (const listener of [...this.listeners]) listener()
  }

  private scheduleFrame() {
    if (this.frame) return
    const cancel = this.schedule(() => {
      this.frame = null
      this.flush()
    })
    this.frame = cancel
  }

  subscribe = (listener: () => void) => {
    this.listeners.add(listener)
    return () => void this.listeners.delete(listener)
  }

  getSnapshot = (): WorkProcessSnapshot => this.snapshot
}

export function useWorkProcess(store: WorkProcessStore): WorkProcessSnapshot {
  return useSyncExternalStore(store.subscribe, store.getSnapshot)
}
