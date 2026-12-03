/** Global active plugin iframe budget + host-held UI state (hidden frames are destroyed). */

export const MAX_ACTIVE_FRAMES = 4
export const MAX_UI_STATE_BYTES = 64 * 1024

export type PluginFrameKey = string

export function pluginFrameKey(
  computerId: string,
  botId: string | null | undefined,
  pluginId: string,
  slotId = 'default',
): PluginFrameKey {
  return `${computerId}:${botId ?? ''}:${pluginId}:${slotId}`
}

type EvictListener = (key: PluginFrameKey) => void

class PluginFramePool {
  private readonly order: PluginFrameKey[] = []
  private readonly listeners = new Map<PluginFrameKey, Set<EvictListener>>()

  list(): readonly PluginFrameKey[] {
    return this.order
  }

  size(): number {
    return this.order.length
  }

  /** Touch / acquire a frame key. Returns keys that must destroy their iframe. */
  acquire(key: PluginFrameKey): PluginFrameKey[] {
    const idx = this.order.indexOf(key)
    if (idx >= 0) this.order.splice(idx, 1)
    this.order.push(key)
    const evicted: PluginFrameKey[] = []
    while (this.order.length > MAX_ACTIVE_FRAMES) {
      const victim = this.order.shift()
      if (!victim || victim === key) continue
      evicted.push(victim)
      this.emitEvict(victim)
    }
    return evicted
  }

  touch(key: PluginFrameKey): void {
    const idx = this.order.indexOf(key)
    if (idx < 0) return
    this.order.splice(idx, 1)
    this.order.push(key)
  }

  release(key: PluginFrameKey): void {
    const idx = this.order.indexOf(key)
    if (idx >= 0) this.order.splice(idx, 1)
  }

  onEvict(key: PluginFrameKey, listener: EvictListener): () => void {
    let set = this.listeners.get(key)
    if (!set) {
      set = new Set()
      this.listeners.set(key, set)
    }
    set.add(listener)
    return () => {
      set!.delete(listener)
      if (set!.size === 0) this.listeners.delete(key)
    }
  }

  private emitEvict(key: PluginFrameKey): void {
    const set = this.listeners.get(key)
    if (!set) return
    for (const listener of [...set]) {
      try {
        listener(key)
      // eslint-disable-next-line no-restricted-syntax -- eviction must continue even if one listener throws
      } catch {}
    }
  }
}

export const pluginFramePool = new PluginFramePool()

const uiStateStore = new Map<PluginFrameKey, unknown>()

function utf8Bytes(value: unknown): number {
  return new TextEncoder().encode(JSON.stringify(value ?? null)).byteLength
}

export function getPluginUiState(key: PluginFrameKey): unknown {
  return uiStateStore.has(key) ? uiStateStore.get(key) : null
}

export function setPluginUiState(key: PluginFrameKey, state: unknown): void {
  const bytes = utf8Bytes(state)
  if (bytes > MAX_UI_STATE_BYTES) {
    throw Object.assign(new Error(`ui state exceeds ${MAX_UI_STATE_BYTES} byte limit`), { status: 413 })
  }
  uiStateStore.set(key, state)
}

export function clearPluginUiState(key: PluginFrameKey): void {
  uiStateStore.delete(key)
}

/** Test helper — wipe pool + state between cases. */
export function resetPluginFramePoolForTests(): void {
  while (pluginFramePool.size() > 0) {
    const key = pluginFramePool.list()[0]
    if (!key) break
    pluginFramePool.release(key)
  }
  uiStateStore.clear()
}
