/** The floating side question window's geometry: a viewport-bound, resizable box. */
export interface FloatingGeometry {
  x: number
  y: number
  width: number
  height: number
}

export const FLOAT_MIN_WIDTH = 320
export const FLOAT_MIN_HEIGHT = 300
export const FLOAT_DEFAULT_WIDTH = 380
/** An empty side question is a few lines, not a hole: it opens compact and grows with its turns. */
export const FLOAT_DEFAULT_HEIGHT = 340
const EDGE = 12
/** Space kept clear under the window: the chat's own message box. */
const COMPOSER_CLEARANCE = 96
/** Nothing sits above the window bar. */
const TOP_CLEARANCE = 60

/** A box fully inside the viewport, allowing for a little breathing room at each edge. */
export function clampGeometry(box: FloatingGeometry, viewport: { width: number; height: number }): FloatingGeometry {
  const width = Math.max(FLOAT_MIN_WIDTH, Math.min(Math.round(box.width), viewport.width - EDGE * 2))
  const height = Math.max(FLOAT_MIN_HEIGHT, Math.min(Math.round(box.height), viewport.height - EDGE * 2))
  return {
    width,
    height,
    x: Math.round(Math.max(EDGE, Math.min(box.x, Math.max(EDGE, viewport.width - width - EDGE)))),
    y: Math.round(Math.max(EDGE, Math.min(box.y, Math.max(EDGE, viewport.height - height - EDGE)))),
  }
}

/** Where a drag from `start` to `pointer` leaves the window, before clamping to the viewport. */
export function moveGeometry(box: FloatingGeometry, start: { x: number; y: number }, pointer: { x: number; y: number }): FloatingGeometry {
  return { ...box, x: box.x + pointer.x - start.x, y: box.y + pointer.y - start.y }
}

/** Where a bottom-right resize from `start` to `pointer` leaves the window, before clamping. */
export function resizeGeometry(
  box: FloatingGeometry,
  start: { x: number; y: number },
  pointer: { x: number; y: number },
  viewport: { width: number; height: number },
): FloatingGeometry {
  return {
    ...box,
    width: Math.max(FLOAT_MIN_WIDTH, Math.min(box.width + pointer.x - start.x, viewport.width - box.x - EDGE)),
    height: Math.max(FLOAT_MIN_HEIGHT, Math.min(box.height + pointer.y - start.y, viewport.height - box.y - EDGE)),
  }
}

/** A fresh window at the chat's lower right, above its message box and below the window bar. */
export function defaultGeometry(viewport: { width: number; height: number }): FloatingGeometry {
  const box = clampGeometry(
    {
      x: Math.max(EDGE, viewport.width - FLOAT_DEFAULT_WIDTH - 24),
      y: Math.max(TOP_CLEARANCE, viewport.height - FLOAT_DEFAULT_HEIGHT - COMPOSER_CLEARANCE),
      width: FLOAT_DEFAULT_WIDTH,
      height: FLOAT_DEFAULT_HEIGHT,
    },
    viewport,
  )
  return { ...box, y: Math.max(TOP_CLEARANCE, box.y) }
}
