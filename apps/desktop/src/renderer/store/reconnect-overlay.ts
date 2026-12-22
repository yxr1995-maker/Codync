import type { Connection } from './bot-mirror.ts'

/** The overlay follows raw transport changes, not the 5-second grace the rest of the app shows. */
export const reconnectOverlayMs = 1500

export interface ReconnectTimeline {
  shown: boolean
  dropAt: number | null
}

const live = (connection: Connection | null) => !!connection && (connection.kind === 'online' || connection.kind === 'connecting')

/**
 * `previous` and `next` are raw connections. Every drop waits 1500 ms before the overlay appears; recovery clears
 * both the overlay and its timer immediately. `shown` latches on so polling keeps it visible until recovery.
 */
export function reconnectOverlay(_previous: Connection | null, next: Connection, state: ReconnectTimeline, now = Date.now()): ReconnectTimeline {
  if (live(next)) return { shown: false, dropAt: null }
  if (state.dropAt !== null) {
    return { shown: state.shown || now - state.dropAt >= reconnectOverlayMs, dropAt: state.dropAt }
  }
  // Without a live previous state this is a first failure; it still gets the same fixed delay.
  return { shown: false, dropAt: now }
}
