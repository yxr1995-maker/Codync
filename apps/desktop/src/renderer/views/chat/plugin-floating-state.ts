import {
  clampGeometry,
  defaultGeometry,
  moveGeometry,
  resizeGeometry,
  type FloatingGeometry,
} from '../../../shared/floating-window.ts'

export const MAX_FLOATING_AND_PIP_WINDOWS = 2
export const MAX_FULLSCREEN_OVERLAYS = 1

export type PluginFloatingSlotKind = 'floating-window' | 'pip'

export interface PluginFloatingWindowItem {
  id: string
  slot: PluginFloatingSlotKind
  pluginId: string
  entry: string
  title: string
  icon?: string
  toolContext?: unknown
  width?: number
  height?: number
  openedAt: number
}

export interface PluginFullscreenItem {
  id: string
  pluginId: string
  entry: string
  title: string
  icon?: string
  toolContext?: unknown
}

export function floatingSlotKey(slot: PluginFloatingSlotKind, pluginId: string, entry: string): string {
  return `${slot}:${pluginId}:${entry}`
}

export function upsertFloatingOrPipSlot(
  list: readonly PluginFloatingWindowItem[],
  candidate: Omit<PluginFloatingWindowItem, 'id' | 'openedAt'> & { openedAt?: number },
): PluginFloatingWindowItem[] {
  const id = floatingSlotKey(candidate.slot, candidate.pluginId, candidate.entry)
  const openedAt = candidate.openedAt ?? Date.now()
  const filtered = list.filter((item) => item.id !== id)
  const next: PluginFloatingWindowItem = {
    ...candidate,
    id,
    openedAt,
  }
  const combined = [...filtered, next]
  if (combined.length <= MAX_FLOATING_AND_PIP_WINDOWS) return combined
  return combined.slice(combined.length - MAX_FLOATING_AND_PIP_WINDOWS)
}

export function removeFloatingOrPipById(
  list: readonly PluginFloatingWindowItem[],
  id: string,
): PluginFloatingWindowItem[] {
  return list.filter((item) => item.id !== id)
}

export function removeFloatingOrPipByPlugin(
  list: readonly PluginFloatingWindowItem[],
  pluginId: string,
  slot?: PluginFloatingSlotKind,
): PluginFloatingWindowItem[] {
  return list.filter((item) => item.pluginId !== pluginId || (slot !== undefined && item.slot !== slot))
}

export function popTopFloatingOrPipSlot(
  list: readonly PluginFloatingWindowItem[],
): { nextList: PluginFloatingWindowItem[]; closed: PluginFloatingWindowItem | null } {
  if (list.length === 0) return { nextList: [], closed: null }
  const closed = list[list.length - 1] ?? null
  return {
    nextList: list.slice(0, -1),
    closed,
  }
}

export const PIP_MIN_WIDTH = 260
export const PIP_MIN_HEIGHT = 180
export const PIP_DEFAULT_WIDTH = 320
export const PIP_DEFAULT_HEIGHT = 220

export function clampSlotGeometry(
  box: FloatingGeometry,
  viewport: { width: number; height: number },
  slot: PluginFloatingSlotKind,
): FloatingGeometry {
  if (slot === 'floating-window') {
    return clampGeometry(box, viewport)
  }
  const edge = 12
  const width = Math.max(PIP_MIN_WIDTH, Math.min(Math.round(box.width), Math.max(PIP_MIN_WIDTH, viewport.width - edge * 2)))
  const height = Math.max(PIP_MIN_HEIGHT, Math.min(Math.round(box.height), Math.max(PIP_MIN_HEIGHT, viewport.height - edge * 2)))
  return {
    width,
    height,
    x: Math.round(Math.max(edge, Math.min(box.x, Math.max(edge, viewport.width - width - edge)))),
    y: Math.round(Math.max(edge, Math.min(box.y, Math.max(edge, viewport.height - height - edge)))),
  }
}

export function resizeSlotGeometry(
  box: FloatingGeometry,
  start: { x: number; y: number },
  pointer: { x: number; y: number },
  viewport: { width: number; height: number },
  slot: PluginFloatingSlotKind,
): FloatingGeometry {
  if (slot === 'floating-window') {
    return resizeGeometry(box, start, pointer, viewport)
  }
  const edge = 12
  return {
    ...box,
    width: Math.max(PIP_MIN_WIDTH, Math.min(box.width + pointer.x - start.x, viewport.width - box.x - edge)),
    height: Math.max(PIP_MIN_HEIGHT, Math.min(box.height + pointer.y - start.y, viewport.height - box.y - edge)),
  }
}

export { moveGeometry }

export function initialSlotGeometry(
  slot: PluginFloatingSlotKind,
  viewport: { width: number; height: number },
  preferred?: { width?: number; height?: number; cascadeIndex?: number },
): FloatingGeometry {
  const cascadeOffset = (preferred?.cascadeIndex ?? 0) * 28
  if (slot === 'pip') {
    const w = preferred?.width ?? PIP_DEFAULT_WIDTH
    const h = preferred?.height ?? PIP_DEFAULT_HEIGHT
    return clampSlotGeometry(
      {
        x: Math.max(12, viewport.width - w - 20 - cascadeOffset),
        y: Math.max(60, viewport.height - h - 108 - cascadeOffset),
        width: w,
        height: h,
      },
      viewport,
      'pip',
    )
  }
  const base = defaultGeometry(viewport)
  const w = preferred?.width ?? Math.max(base.width, 420)
  const h = preferred?.height ?? Math.max(base.height, 420)
  return clampSlotGeometry(
    {
      x: Math.max(12, base.x - 24 - cascadeOffset),
      y: Math.max(60, base.y - 36 - cascadeOffset),
      width: w,
      height: h,
    },
    viewport,
    'floating-window',
  )
}
