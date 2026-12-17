export interface ScrollAnchorItem {
  id: string
  top: number
}

export interface SavedChatScroll {
  following: boolean
  scrollTop: number
  anchorId: string | null
  anchorOffset: number
}

/**
 * Picks the first visible row `[data-entry-id]` inside a viewport as the stable scroll anchor
 * so returning from preview / panel resize lands back on the exact message the user was reading.
 */
export function selectScrollAnchor(
  viewportTop: number,
  viewportBottom: number,
  items: readonly ScrollAnchorItem[],
): { anchorId: string | null; anchorOffset: number } {
  for (const item of items) {
    if (item.top >= viewportTop - 48 && item.top <= viewportBottom) {
      return { anchorId: item.id, anchorOffset: item.top - viewportTop }
    }
  }
  const lastAbove = [...items].reverse().find((item) => item.top <= viewportBottom)
  if (lastAbove) {
    return { anchorId: lastAbove.id, anchorOffset: lastAbove.top - viewportTop }
  }
  return { anchorId: null, anchorOffset: 0 }
}

/**
 * Restores a scroll position using the saved entry anchor when present (surviving width reflows),
 * or falls back to the saved `scrollTop` clamped within the current scroll container bounds.
 */
export function resolveRestoredScrollTop(params: {
  saved: SavedChatScroll
  scrollTop: number
  scrollHeight: number
  clientHeight: number
  viewportTop: number
  anchorCurrentTop: number | null
}): number {
  const maxTop = Math.max(0, params.scrollHeight - params.clientHeight)
  if (params.saved.following) return maxTop
  if (params.saved.anchorId && params.anchorCurrentTop !== null) {
    const delta = params.anchorCurrentTop - params.viewportTop - params.saved.anchorOffset
    return Math.max(0, Math.min(maxTop, Math.round(params.scrollTop + delta)))
  }
  return Math.max(0, Math.min(maxTop, Math.round(params.saved.scrollTop)))
}

export function captureDomChatScroll(scroller: HTMLElement, following: boolean): SavedChatScroll {
  const rect = scroller.getBoundingClientRect()
  const rows: ScrollAnchorItem[] = []
  scroller.querySelectorAll<HTMLElement>('[data-entry-id]').forEach((node) => {
    const id = node.getAttribute('data-entry-id')
    if (!id) return
    rows.push({ id, top: node.getBoundingClientRect().top })
  })
  const { anchorId, anchorOffset } = selectScrollAnchor(rect.top, rect.bottom, rows)
  return {
    following,
    scrollTop: scroller.scrollTop,
    anchorId,
    anchorOffset,
  }
}

export function applySavedDomChatScroll(scroller: HTMLElement, saved: SavedChatScroll): void {
  const rect = scroller.getBoundingClientRect()
  let anchorCurrentTop: number | null = null
  if (saved.anchorId) {
    const escaped = typeof CSS !== 'undefined' && typeof CSS.escape === 'function'
      ? CSS.escape(saved.anchorId)
      : saved.anchorId.replace(/["\\]/g, '\\$&')
    const anchorEl = scroller.querySelector<HTMLElement>(`[data-entry-id="${escaped}"]`)
    if (anchorEl) anchorCurrentTop = anchorEl.getBoundingClientRect().top
  }
  scroller.scrollTop = resolveRestoredScrollTop({
    saved,
    scrollTop: scroller.scrollTop,
    scrollHeight: scroller.scrollHeight,
    clientHeight: scroller.clientHeight,
    viewportTop: rect.top,
    anchorCurrentTop,
  })
}
