import {
  rectPtToPercent,
  unionPtRects,
  type PreviewAnnotation,
  type PreviewPtRect,
} from '../../../shared/preview-annotations.ts'

export const COMMENT_EDITOR_WIDTH = 248
export const COMMENT_EDITOR_HEIGHT = 116

export interface RectBoxPx {
  left: number
  top: number
  right: number
  bottom: number
}

export interface CommentEditorPosition {
  left: number
  top: number
  width: number
  height: number
  placement: 'below' | 'above'
}

/**
 * Places the compact contextual comment editor near the active selection/marker (below by default),
 * flipping above if bottom space is tight, and shrinking/clamping within narrow containers without covering the selection.
 */
export function computeCommentEditorPosition(params: {
  anchorRect?: RectBoxPx | null
  containerRect: RectBoxPx
  width?: number
  height?: number
  margin?: number
  gap?: number
}): CommentEditorPosition {
  const margin = params.margin ?? 12
  const gap = params.gap ?? 8
  const c = params.containerRect
  const rawW = Math.max(204, c.right - c.left)
  const rawH = Math.max(140, c.bottom - c.top)
  const width = Math.min(params.width ?? COMMENT_EDITOR_WIDTH, Math.max(180, rawW - margin * 2))
  const height = Math.min(params.height ?? COMMENT_EDITOR_HEIGHT, Math.max(96, rawH - margin * 2))
  const containerW = Math.max(width + margin * 2, rawW)
  const containerH = Math.max(height + margin * 2, rawH)

  if (!params.anchorRect) {
    return {
      left: Math.round(Math.max(margin, containerW - width - 16)),
      top: Math.round(Math.max(margin, containerH - height - 68)),
      width,
      height,
      placement: 'below',
    }
  }

  const a = params.anchorRect
  const relLeft = a.left - c.left
  const relTop = a.top - c.top
  const relBottom = a.bottom - c.top

  const maxLeft = Math.max(margin, containerW - width - margin)
  const left = Math.round(Math.max(margin, Math.min(maxLeft, relLeft)))

  const spaceBelow = containerH - margin - (relBottom + gap)
  const spaceAbove = relTop - gap - margin
  const flipAbove = spaceBelow < height && spaceAbove >= spaceBelow

  let top: number
  let placement: 'below' | 'above'
  if (flipAbove) {
    placement = 'above'
    top = relTop - gap - height
  } else {
    placement = 'below'
    top = relBottom + gap
  }
  const maxTop = Math.max(margin, containerH - height - margin)
  top = Math.round(Math.max(margin, Math.min(maxTop, top)))

  return { left, top, width, height, placement }
}

/**
 * Projects a union of physical `pt` selection rects back into viewport CSS pixels for a rendered page box,
 * ensuring editor anchors stay aligned across zooms and re-renders.
 */
export function anchorViewportRectFromPt(params: {
  rectsPt: readonly PreviewPtRect[]
  pagePt: { width: number; height: number }
  pageRectPx: { left: number; top: number; width: number; height: number }
}): RectBoxPx | null {
  const bounds = unionPtRects(params.rectsPt)
  if (!bounds || params.pageRectPx.width <= 0 || params.pageRectPx.height <= 0) return null
  const pct = rectPtToPercent(bounds, params.pagePt)
  const left = params.pageRectPx.left + (pct.leftPct / 100) * params.pageRectPx.width
  const top = params.pageRectPx.top + (pct.topPct / 100) * params.pageRectPx.height
  const width = Math.max(12, (pct.widthPct / 100) * params.pageRectPx.width)
  const height = Math.max(12, (pct.heightPct / 100) * params.pageRectPx.height)
  return {
    left,
    top,
    right: left + width,
    bottom: top + height,
  }
}

/**
 * Computes which thumbnail page numbers should be rasterized immediately around the active
 * thumbnail viewport window to keep large multi-hundred-page documents responsive.
 */
export function computeLazyThumbnailPages(
  totalPages: number,
  visiblePages: Iterable<number>,
  overscan = 2,
): number[] {
  if (totalPages <= 0) return []
  const out = new Set<number>()
  for (const page of visiblePages) {
    if (!Number.isInteger(page) || page < 1 || page > totalPages) continue
    const start = Math.max(1, page - overscan)
    const end = Math.min(totalPages, page + overscan)
    for (let p = start; p <= end; p += 1) {
      out.add(p)
    }
  }
  return [...out].sort((a, b) => a - b)
}

/**
 * Extracts compact readable preview lines from a DOCX page section for lightweight page thumbnails.
 */
export function extractDocxPageSummaryLines(rawText: string, maxLines = 4): string[] {
  const lines = rawText
    .split(/\r?\n+/)
    .map((line) => line.replace(/\s+/g, ' ').trim())
    .filter(Boolean)
  if (lines.length === 0) return []
  return lines.slice(0, maxLines).map((line) => (line.length > 48 ? `${line.slice(0, 47)}…` : line))
}

export function isPreviewEscapeEvent(event: {
  key?: string
  isComposing?: boolean
  keyCode?: number
}): boolean {
  if (event.isComposing || event.keyCode === 229) return false
  return event.key === 'Escape'
}

export function isPreviewSubmitShortcutEvent(event: {
  key?: string
  metaKey?: boolean
  ctrlKey?: boolean
  isComposing?: boolean
  keyCode?: number
}): boolean {
  if (event.isComposing || event.keyCode === 229) return false
  return Boolean((event.metaKey || event.ctrlKey) && event.key === 'Enter')
}

/** Updates an existing annotation body in place or appends a new annotation cleanly. */
export function upsertPreviewAnnotation(
  annotations: readonly PreviewAnnotation[],
  nextNote: PreviewAnnotation,
): PreviewAnnotation[] {
  const index = annotations.findIndex((item) => item.id === nextNote.id)
  if (index < 0) return [...annotations, nextNote]
  return annotations.map((item, idx) => (idx === index ? nextNote : item))
}
