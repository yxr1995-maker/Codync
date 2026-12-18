/** Physical PDF point rectangle relative to a page's top-left origin. */
export interface NormalizedRectPt {
  left: number
  top: number
  width: number
  height: number
}

/** Zoom-invariant selection anchor stored in PDF point coordinates. */
export interface SelectionAnchorPt {
  page: number
  pageWidthPt: number
  pageHeightPt: number
  selectionRectsPt: NormalizedRectPt[]
  selectedText: string
  nearbyText: string
}

/** Minimal rectangle shape compatible with DOMRect / DOMRectReadOnly. */
export interface ClientRectLike {
  left: number
  top: number
  width: number
  height: number
}

/** Page bounding box in viewport CSS pixels. */
export interface PageBoxPx {
  left: number
  top: number
  width: number
  height?: number
}

export interface MergeLineRectsOptions {
  /** Maximum top-edge delta (in the rect's coordinate unit) considered on the same line. */
  yThreshold?: number
  /** Maximum horizontal gap allowed when merging rects on the same line (defaults to Infinity). */
  maxHorizontalGap?: number
}

const DEFAULT_Y_THRESHOLD = 2
const DEFAULT_NEARBY_MAX_BYTES = 512
const textEncoder = new TextEncoder()

function isPositiveFiniteRect(rect: ClientRectLike): boolean {
  return (
    Number.isFinite(rect.left) &&
    Number.isFinite(rect.top) &&
    Number.isFinite(rect.width) &&
    Number.isFinite(rect.height) &&
    rect.width > 0 &&
    rect.height > 0
  )
}

function sameVisualLine(a: NormalizedRectPt, b: NormalizedRectPt, yThreshold: number): boolean {
  const aBottom = a.top + a.height
  const bBottom = b.top + b.height
  const overlap = Math.min(aBottom, bBottom) - Math.max(a.top, b.top)
  const minHeight = Math.min(a.height, b.height)
  if (overlap >= minHeight * 0.5) return true

  const aCenter = a.top + a.height / 2
  const bCenter = b.top + b.height / 2
  return Math.abs(a.top - b.top) <= yThreshold && Math.abs(aCenter - bCenter) <= Math.max(yThreshold, minHeight * 0.5)
}

/**
 * Filters empty/degenerate rectangles (`width <= 0 || height <= 0`) and merges rects lying on the
 * same visual line into min-left / max-right spans.
 */
export function mergeLineRects(
  rects: readonly ClientRectLike[],
  optionsOrThreshold: number | MergeLineRectsOptions = DEFAULT_Y_THRESHOLD,
): NormalizedRectPt[] {
  const yThreshold = typeof optionsOrThreshold === 'number'
    ? optionsOrThreshold
    : (optionsOrThreshold.yThreshold ?? DEFAULT_Y_THRESHOLD)
  const maxHorizontalGap = typeof optionsOrThreshold === 'number'
    ? Number.POSITIVE_INFINITY
    : (optionsOrThreshold.maxHorizontalGap ?? Number.POSITIVE_INFINITY)

  const valid: NormalizedRectPt[] = rects
    .filter(isPositiveFiniteRect)
    .map((r) => ({ left: r.left, top: r.top, width: r.width, height: r.height }))

  if (valid.length === 0) return []

  // Group into visual lines by vertical proximity/overlap first, then merge horizontally.
  const sortedByY = [...valid].sort((a, b) => (a.top !== b.top ? a.top - b.top : a.left - b.left))
  const lines: NormalizedRectPt[][] = []

  for (const rect of sortedByY) {
    let matchedLine: NormalizedRectPt[] | undefined
    for (let i = lines.length - 1; i >= 0; i -= 1) {
      const rep = lines[i]![0]!
      if (sameVisualLine(rep, rect, yThreshold)) {
        matchedLine = lines[i]
        break
      }
    }
    if (matchedLine) {
      matchedLine.push(rect)
    } else {
      lines.push([rect])
    }
  }

  const merged: NormalizedRectPt[] = []
  for (const line of lines) {
    line.sort((a, b) => a.left - b.left)
    let cur = { ...line[0]! }
    for (let i = 1; i < line.length; i += 1) {
      const next = line[i]!
      const curRight = cur.left + cur.width
      const nextRight = next.left + next.width
      const gap = next.left - curRight
      if (gap <= maxHorizontalGap) {
        const minLeft = Math.min(cur.left, next.left)
        const minTop = Math.min(cur.top, next.top)
        const maxRight = Math.max(curRight, nextRight)
        const maxBottom = Math.max(cur.top + cur.height, next.top + next.height)
        cur = {
          left: minLeft,
          top: minTop,
          width: maxRight - minLeft,
          height: maxBottom - minTop,
        }
      } else {
        merged.push(cur)
        cur = { ...next }
      }
    }
    merged.push(cur)
  }

  return merged.sort((a, b) => (a.top !== b.top ? a.top - b.top : a.left - b.left))
}

function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value))
}

/**
 * Normalizes DOM client rectangles (viewport CSS pixels) into PDF physical `pt` coordinates
 * relative to the page, preserving accuracy across `fit-width` / `100%` / `125%` / `150%` zooms.
 */
export function normalizeClientRectsToPt(
  clientRects: readonly ClientRectLike[],
  pageBox: PageBoxPx,
  pageWidthPt: number,
  pageHeightPt: number,
): NormalizedRectPt[] {
  if (
    !Number.isFinite(pageBox.width) ||
    pageBox.width <= 0 ||
    !Number.isFinite(pageWidthPt) ||
    pageWidthPt <= 0 ||
    !Number.isFinite(pageHeightPt) ||
    pageHeightPt <= 0
  ) {
    return []
  }

  const boxHeightPx =
    typeof pageBox.height === 'number' && Number.isFinite(pageBox.height) && pageBox.height > 0
      ? pageBox.height
      : pageBox.width * (pageHeightPt / pageWidthPt)

  const scaleX = pageWidthPt / pageBox.width
  const scaleY = pageHeightPt / boxHeightPx

  const ptRects: NormalizedRectPt[] = []
  for (const rect of clientRects) {
    if (!isPositiveFiniteRect(rect)) continue
    const relLeftPx = rect.left - pageBox.left
    const relTopPx = rect.top - pageBox.top
    const relRightPx = relLeftPx + rect.width
    const relBottomPx = relTopPx + rect.height

    if (relRightPx <= 0 || relLeftPx >= pageBox.width || relBottomPx <= 0 || relTopPx >= boxHeightPx) {
      continue
    }

    const left = clamp(relLeftPx * scaleX, 0, pageWidthPt)
    const top = clamp(relTopPx * scaleY, 0, pageHeightPt)
    const right = clamp(relRightPx * scaleX, 0, pageWidthPt)
    const bottom = clamp(relBottomPx * scaleY, 0, pageHeightPt)

    if (right > left && bottom > top) {
      ptRects.push({
        left,
        top,
        width: right - left,
        height: bottom - top,
      })
    }
  }

  return mergeLineRects(ptRects, DEFAULT_Y_THRESHOLD)
}

/**
 * Projects stored physical `pt` selection rectangles back into CSS pixels for a rendered page box.
 */
export function denormalizePtRectsToPx(
  rectsPt: readonly NormalizedRectPt[],
  pageBox: { left?: number; top?: number; width: number; height?: number },
  pageWidthPt: number,
  pageHeightPt: number,
): NormalizedRectPt[] {
  if (
    !Number.isFinite(pageBox.width) ||
    pageBox.width <= 0 ||
    !Number.isFinite(pageWidthPt) ||
    pageWidthPt <= 0 ||
    !Number.isFinite(pageHeightPt) ||
    pageHeightPt <= 0
  ) {
    return []
  }

  const boxHeightPx =
    typeof pageBox.height === 'number' && Number.isFinite(pageBox.height) && pageBox.height > 0
      ? pageBox.height
      : pageBox.width * (pageHeightPt / pageWidthPt)

  const scaleX = pageBox.width / pageWidthPt
  const scaleY = boxHeightPx / pageHeightPt
  const offsetLeft = pageBox.left ?? 0
  const offsetTop = pageBox.top ?? 0

  return rectsPt
    .filter(isPositiveFiniteRect)
    .map((rect) => ({
      left: offsetLeft + rect.left * scaleX,
      top: offsetTop + rect.top * scaleY,
      width: rect.width * scaleX,
      height: rect.height * scaleY,
    }))
}

function utf8ByteLength(text: string): number {
  return textEncoder.encode(text).byteLength
}

function truncateUtf8Start(text: string, maxBytes: number): string {
  if (maxBytes <= 0 || !text) return ''
  if (utf8ByteLength(text) <= maxBytes) return text
  const chars = Array.from(text)
  let bytes = 0
  let end = 0
  for (const ch of chars) {
    const chBytes = utf8ByteLength(ch)
    if (bytes + chBytes > maxBytes) break
    bytes += chBytes
    end += ch.length
  }
  return text.slice(0, end)
}

function truncateUtf8End(text: string, maxBytes: number): string {
  if (maxBytes <= 0 || !text) return ''
  if (utf8ByteLength(text) <= maxBytes) return text
  const chars = Array.from(text)
  let bytes = 0
  let start = text.length
  for (let i = chars.length - 1; i >= 0; i -= 1) {
    const ch = chars[i]!
    const chBytes = utf8ByteLength(ch)
    if (bytes + chBytes > maxBytes) break
    bytes += chBytes
    start -= ch.length
  }
  return text.slice(start)
}

/**
 * Extracts before/after context around `matchOrRange` from `fullText`, bounded to `maxBytes` UTF-8 bytes
 * (default 512 B) without splitting multi-byte code points or UTF-16 surrogate pairs.
 */
export function extractNearbyText(
  fullText: string,
  matchOrRange: string | { start: number; end: number },
  maxBytes = DEFAULT_NEARBY_MAX_BYTES,
): string {
  if (!fullText || maxBytes <= 0) return ''
  if (utf8ByteLength(fullText) <= maxBytes) return fullText

  let start = 0
  let end = 0
  if (typeof matchOrRange === 'string') {
    if (matchOrRange.length > 0) {
      const idx = fullText.indexOf(matchOrRange)
      if (idx >= 0) {
        start = idx
        end = idx + matchOrRange.length
      }
    }
  } else {
    start = clamp(Math.floor(matchOrRange.start), 0, fullText.length)
    end = clamp(Math.floor(matchOrRange.end), start, fullText.length)
  }

  const selected = fullText.slice(start, end)
  const selectedBytes = utf8ByteLength(selected)
  if (selectedBytes >= maxBytes) {
    return truncateUtf8Start(selected, maxBytes)
  }

  const remaining = maxBytes - selectedBytes
  const beforeBudget = Math.floor(remaining / 2)
  const afterBudget = remaining - beforeBudget

  let beforePart = truncateUtf8End(fullText.slice(0, start), beforeBudget)
  const usedBefore = utf8ByteLength(beforePart)
  let afterPart = truncateUtf8Start(fullText.slice(end), afterBudget + (beforeBudget - usedBefore))
  const usedAfter = utf8ByteLength(afterPart)

  if (usedAfter < afterBudget) {
    beforePart = truncateUtf8End(fullText.slice(0, start), remaining - usedAfter)
  }

  return `${beforePart}${selected}${afterPart}`
}
