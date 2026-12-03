import { rectPxToPt, unionPtRects, type PreviewPageAnchor, type PreviewPtRect } from '../../../shared/preview-annotations.ts'

export const MIN_PREVIEW_ZOOM = 0.4
export const MAX_PREVIEW_ZOOM = 2.5
export const DEFAULT_PDF_CSS_UNITS = 96 / 72
export const DEFAULT_CROP_PADDING_PT = 18

export interface CropGeometry {
  cropPt: PreviewPtRect
  sourcePx: { x: number; y: number; width: number; height: number }
  targetPx: { x: number; y: number; width: number; height: number }
  badgeCenterPx: { x: number; y: number }
}

/** Allows only external http(s), mailto, or local #fragment links inside rendered documents. */
export function isSafePreviewHref(rawHref: string): boolean {
  const trimmed = rawHref.trim()
  if (!trimmed) return false
  if (trimmed.startsWith('#')) return true
  try {
    const parsed = new URL(trimmed, 'https://invalid.local')
    // Relative paths without scheme resolve to invalid.local; disallow them unless fragment-only.
    if (!/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(trimmed)) return false
    return parsed.protocol === 'http:' || parsed.protocol === 'https:' || parsed.protocol === 'mailto:'
  } catch {
    return false
  }
}

export function clampZoom(scale: number): number {
  if (!Number.isFinite(scale)) return 1
  return Math.max(MIN_PREVIEW_ZOOM, Math.min(MAX_PREVIEW_ZOOM, Math.round(scale * 100) / 100))
}

export function computeFitScale(containerWidthPx: number, pageWidthPx: number, horizontalPadding = 32): number {
  const usable = Math.max(120, containerWidthPx - horizontalPadding)
  const base = pageWidthPx > 0 ? pageWidthPx : 794
  return clampZoom(usable / base)
}

/**
 * Computes source-canvas crop pixels, target highlight rectangle inside the crop, and corner badge `#N`
 * placement (all strictly clamped within page/canvas bounds so edge selections never clip).
 */
export function computeCropGeometry(
  rectPt: PreviewPtRect,
  pagePt: { width: number; height: number },
  canvasPx: { width: number; height: number },
  paddingPt = DEFAULT_CROP_PADDING_PT,
): CropGeometry {
  const safePageW = pagePt.width > 0 ? pagePt.width : 1
  const safePageH = pagePt.height > 0 ? pagePt.height : 1
  const safeCanvasW = canvasPx.width > 0 ? canvasPx.width : 1
  const safeCanvasH = canvasPx.height > 0 ? canvasPx.height : 1

  const x1 = Math.max(0, Math.min(safePageW, rectPt.x))
  const y1 = Math.max(0, Math.min(safePageH, rectPt.y))
  const x2 = Math.max(x1 + 1, Math.min(safePageW, rectPt.x + Math.max(1, rectPt.width)))
  const y2 = Math.max(y1 + 1, Math.min(safePageH, rectPt.y + Math.max(1, rectPt.height)))

  const cropXPt = Math.max(0, x1 - paddingPt)
  const cropYPt = Math.max(0, y1 - paddingPt)
  const cropRightPt = Math.min(safePageW, x2 + paddingPt)
  const cropBottomPt = Math.min(safePageH, y2 + paddingPt)
  const cropWPt = Math.max(1, cropRightPt - cropXPt)
  const cropHPt = Math.max(1, cropBottomPt - cropYPt)

  const scaleX = safeCanvasW / safePageW
  const scaleY = safeCanvasH / safePageH

  const sx = Math.max(0, Math.floor(cropXPt * scaleX))
  const sy = Math.max(0, Math.floor(cropYPt * scaleY))
  const sw = Math.max(1, Math.min(safeCanvasW - sx, Math.ceil(cropWPt * scaleX)))
  const sh = Math.max(1, Math.min(safeCanvasH - sy, Math.ceil(cropHPt * scaleY)))

  const tx = Math.max(0, x1 * scaleX - sx)
  const ty = Math.max(0, y1 * scaleY - sy)
  const tw = Math.max(2, (x2 - x1) * scaleX)
  const th = Math.max(2, (y2 - y1) * scaleY)

  const badgeX = Math.max(12, Math.min(sw - 14, tx))
  const badgeY = ty >= 20 ? ty - 10 : Math.min(sh - 12, ty + 10)

  return {
    cropPt: { x: cropXPt, y: cropYPt, width: cropWPt, height: cropHPt },
    sourcePx: { x: sx, y: sy, width: sw, height: sh },
    targetPx: { x: tx, y: ty, width: tw, height: th },
    badgeCenterPx: { x: badgeX, y: badgeY },
  }
}

export function extractNearbyContext(fullText: string, selected: string, maxChars = 120): string {
  const cleanFull = fullText.replace(/\s+/g, ' ').trim()
  const cleanSel = selected.replace(/\s+/g, ' ').trim()
  if (!cleanFull) return ''
  if (!cleanSel) return cleanFull.slice(0, maxChars)
  const at = cleanFull.indexOf(cleanSel)
  if (at < 0) return cleanFull.slice(0, maxChars)
  const pad = Math.max(16, Math.floor((maxChars - cleanSel.length) / 2))
  const start = Math.max(0, at - pad)
  const end = Math.min(cleanFull.length, at + cleanSel.length + pad)
  return cleanFull.slice(start, end).trim()
}

export function mergeLineRectsPt(rects: readonly PreviewPtRect[]): PreviewPtRect[] {
  const valid = rects.filter((r) => Number.isFinite(r.width) && Number.isFinite(r.height) && r.width > 0.5 && r.height > 0.5)
  if (valid.length <= 1) return valid
  const sorted = [...valid].sort((a, b) => a.y - b.y || a.x - b.x)
  const merged: PreviewPtRect[] = []
  for (const r of sorted) {
    const prev = merged.at(-1)
    if (
      prev
      && Math.abs(prev.y - r.y) <= Math.max(prev.height, r.height) * 0.45
      && r.x <= prev.x + prev.width + 4
    ) {
      const right = Math.max(prev.x + prev.width, r.x + r.width)
      const bottom = Math.max(prev.y + prev.height, r.y + r.height)
      prev.x = Math.min(prev.x, r.x)
      prev.y = Math.min(prev.y, r.y)
      prev.width = Math.round((right - prev.x) * 100) / 100
      prev.height = Math.round((bottom - prev.y) * 100) / 100
    } else {
      merged.push({ ...r })
    }
  }
  return merged
}

export function clientRectsToPageAnchor(params: {
  page: number
  pagePt: { width: number; height: number }
  pageRectPx: { left: number; top: number; width: number; height: number }
  clientRects: readonly { left: number; top: number; width: number; height: number }[]
  selectedText: string
  nearbyText?: string
}): PreviewPageAnchor | null {
  const { page, pagePt, pageRectPx, clientRects, selectedText, nearbyText } = params
  const ptRects = mergeLineRectsPt(
    clientRects
      .filter((r) => r.width > 0.5 && r.height > 0.5)
      .map((r) =>
        rectPxToPt(
          {
            x: r.left - pageRectPx.left,
            y: r.top - pageRectPx.top,
            width: r.width,
            height: r.height,
          },
          { width: pageRectPx.width, height: pageRectPx.height },
          pagePt,
        ),
      ),
  )
  const cleanText = selectedText.replace(/\s+/g, ' ').trim()
  if (!ptRects.length && !cleanText) return null
  return {
    page,
    excerpt: cleanText.slice(0, 120),
    pageWidthPt: Math.round(pagePt.width * 100) / 100,
    pageHeightPt: Math.round(pagePt.height * 100) / 100,
    ...(ptRects.length ? { selectionRectsPt: ptRects } : {}),
    ...(cleanText ? { selectedText: cleanText } : {}),
    ...(nearbyText ? { nearbyText } : {}),
  }
}

export function findSubstringRanges(text: string, query: string): Array<{ start: number; end: number }> {
  const needle = query.trim().toLowerCase()
  if (!needle) return []
  const haystack = text.toLowerCase()
  const out: Array<{ start: number; end: number }> = []
  let pos = 0
  while (pos <= haystack.length - needle.length) {
    const hit = haystack.indexOf(needle, pos)
    if (hit < 0) break
    out.push({ start: hit, end: hit + needle.length })
    pos = hit + needle.length
  }
  return out
}

export function boundsOfAnchor(anchor: PreviewPageAnchor): PreviewPtRect | null {
  return anchor.selectionRectsPt?.length ? unionPtRects(anchor.selectionRectsPt) : null
}
