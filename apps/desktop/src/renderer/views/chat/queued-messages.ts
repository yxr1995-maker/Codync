import type { Entry } from '../../../shared/models.ts'
import { isTold } from '../../../shared/threads.ts'

/**
 * One of the user's messages queued behind the bot's work that Send now may steer. The host writes `from`, `relay`
 * and `fromThread` on words it produced or passed on, and `mcp` on an outside app's words; none is the user's own
 * queue row, even when the host left it waiting.
 */
export function isUserQueuedForSteer(e: Entry): boolean {
  return e.kind === 'user'
    && e.data.status === 'queued'
    && !isTold(e)
    && e.data.relay !== true
    && !e.data.fromThread
    && e.data.task == null
}

/**
 * The user's messages waiting while the bot works, oldest first: the queue above the composer shows them instead of
 * the chat. An idle bot takes its next message at once, so the chat keeps showing that one (no flicker).
 */
export function waitingMessages(entries: Entry[], botWorking: boolean): Entry[] {
  return botWorking ? entries.filter(isUserQueuedForSteer) : []
}

/** The last of the user's own messages queued in `entries`: never one a thread was told, which isn't theirs to edit. */
export function lastQueued(entries: Entry[]): Entry | undefined {
  return entries.filter(isUserQueuedForSteer).at(-1)
}

/** The chat's entries without the ones the queue shows; a passed-on row stays where the host put it. */
export function outsideQueue(entries: Entry[], botWorking: boolean): Entry[] {
  return botWorking ? entries.filter((e) => !isUserQueuedForSteer(e)) : entries
}
