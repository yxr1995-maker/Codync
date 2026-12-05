/** Physical rectangle in typographic points (72 pt = 1 in), origin top-left of page. */
export interface PreviewPtRect {
  x: number
  y: number
  width: number
  height: number
}

/** A page-level anchor supporting both simple page notes and zoom-invariant physical `pt` selection boxes. */
export interface PreviewPageAnchor {
  page: number
  excerpt: string
  pageWidthPt?: number
  pageHeightPt?: number
  selectionRectsPt?: PreviewPtRect[]
  selectedText?: string
  nearbyText?: string
}

/** A precise place in a workspace file that an annotation refers to. */
export type PreviewAnchor =
  | { line: number; excerpt: string }
  | { sheet: string; row: number; column: number; header: string; value: string }
  | PreviewPageAnchor

/** Optional in-memory PNG crop attached when reflowing annotations to chat draft. Source files are never mutated. */
export interface PreviewAnnotationScreenshot {
  mimeType: 'image/png'
  name: string
  dataBase64: string
  width?: number
  height?: number
}

/** A user's review note. It stays in this client until the user sends the summary to the chat. */
export interface PreviewAnnotation {
  id: string
  fileId: string
  fileName: string
  relativePath: string
  anchor: PreviewAnchor
  body: string
  screenshotPng?: PreviewAnnotationScreenshot
}

export interface AnnotationReflowAttachment {
  name: string
  mimeType: 'image/png'
  dataBase64: string
}

export interface AnnotationReflowPayload {
  text: string
  attachments: AnnotationReflowAttachment[]
}

const MAX_REFLOW_ATTACHMENTS = 4

function roundPt(value: number): number {
  return Math.round(value * 100) / 100
}

/** Converts a CSS/layout pixel rectangle inside a page container into physical `pt` coordinates. */
export function rectPxToPt(
  rectPx: PreviewPtRect,
  containerPx: { width: number; height: number },
  pagePt: { width: number; height: number },
): PreviewPtRect {
  const safeW = containerPx.width > 0 ? containerPx.width : 1
  const safeH = containerPx.height > 0 ? containerPx.height : 1
  return {
    x: roundPt((rectPx.x / safeW) * pagePt.width),
    y: roundPt((rectPx.y / safeH) * pagePt.height),
    width: roundPt((rectPx.width / safeW) * pagePt.width),
    height: roundPt((rectPx.height / safeH) * pagePt.height),
  }
}

/** Converts a physical `pt` rectangle into percentage coordinates relative to its page container (zoom-invariant). */
export function rectPtToPercent(
  rectPt: PreviewPtRect,
  pagePt: { width: number; height: number },
): { leftPct: number; topPct: number; widthPct: number; heightPct: number } {
  const safeW = pagePt.width > 0 ? pagePt.width : 1
  const safeH = pagePt.height > 0 ? pagePt.height : 1
  return {
    leftPct: Math.max(0, Math.min(100, (rectPt.x / safeW) * 100)),
    topPct: Math.max(0, Math.min(100, (rectPt.y / safeH) * 100)),
    widthPct: Math.max(0, Math.min(100, (rectPt.width / safeW) * 100)),
    heightPct: Math.max(0, Math.min(100, (rectPt.height / safeH) * 100)),
  }
}

/** Computes the union bounding box of one or more `pt` rectangles. */
export function unionPtRects(rects: readonly PreviewPtRect[]): PreviewPtRect | null {
  let minX = Infinity
  let minY = Infinity
  let maxX = -Infinity
  let maxY = -Infinity
  for (const r of rects) {
    if (!Number.isFinite(r.x) || !Number.isFinite(r.y) || !Number.isFinite(r.width) || !Number.isFinite(r.height)) continue
    if (r.width <= 0 || r.height <= 0) continue
    minX = Math.min(minX, r.x)
    minY = Math.min(minY, r.y)
    maxX = Math.max(maxX, r.x + r.width)
    maxY = Math.max(maxY, r.y + r.height)
  }
  if (!Number.isFinite(minX) || !Number.isFinite(minY)) return null
  return {
    x: roundPt(minX),
    y: roundPt(minY),
    width: roundPt(maxX - minX),
    height: roundPt(maxY - minY),
  }
}

function serializePtRects(rects: readonly PreviewPtRect[]): string {
  return rects
    .filter((r) => Number.isFinite(r.x) && Number.isFinite(r.y) && r.width > 0 && r.height > 0)
    .slice(0, 24)
    .map((r) => `${roundPt(r.x)},${roundPt(r.y)},${roundPt(r.width)},${roundPt(r.height)}`)
    .join(';')
}

function parseSerializedPtRects(raw: string | null): PreviewPtRect[] | undefined {
  if (!raw) return undefined
  const out: PreviewPtRect[] = []
  for (const part of raw.split(';')) {
    const nums = part.split(',').map(Number)
    if (nums.length !== 4 || nums.some((n) => !Number.isFinite(n))) continue
    const [x, y, width, height] = nums
    if (width > 0 && height > 0) out.push({ x, y, width, height })
  }
  return out.length ? out : undefined
}

export function annotationLocation(annotation: PreviewAnnotation): string {
  const anchor = annotation.anchor
  if ('line' in anchor) return `第 ${anchor.line} 行`
  if ('sheet' in anchor) return `${anchor.sheet}!${anchor.row} 行 ${anchor.column} 列`
  return `第 ${anchor.page} 页`
}

export function annotationMarkdown(annotation: PreviewAnnotation, index: number): string {
  const anchor = annotation.anchor
  const selectedText = 'selectedText' in anchor && anchor.selectedText ? anchor.selectedText : ''
  const excerptText = 'excerpt' in anchor && anchor.excerpt ? anchor.excerpt : ''
  const quoteText = selectedText || excerptText
  const excerpt = quoteText ? `「${quoteText}」` : ''
  let detail = 'sheet' in anchor ? `表头 ${anchor.header}，原值 ${anchor.value}` : excerpt
  if ('page' in anchor) {
    const bounds = anchor.selectionRectsPt?.length ? unionPtRects(anchor.selectionRectsPt) : null
    if (!detail && bounds) {
      detail = `框选区域 (${Math.round(bounds.width)}×${Math.round(bounds.height)}pt)`
    }
    if (anchor.nearbyText && anchor.nearbyText !== quoteText) {
      detail = `${detail ? `${detail} ` : ''}（邻近上下文：「${anchor.nearbyText.slice(0, 80)}」）`
    }
  }
  const screenshotTag = annotation.screenshotPng ? ` [附图 #${index + 1}: ${annotation.screenshotPng.name}]` : ''
  return `${index + 1}. [批注 ${index + 1}](${anchorHref(annotation)}) \`${annotation.fileName}\` ${annotationLocation(annotation)}${detail ? ` ${detail}` : ''}${screenshotTag}：${annotation.body}`
}

/** A stable, clickable anchor on both sides: the message finds the file and the exact row/cell/page/pt-box. */
export function anchorHref(annotation: PreviewAnnotation): string {
  const anchor = annotation.anchor
  let query: string
  if ('line' in anchor) {
    query = `line=${anchor.line}`
  } else if ('sheet' in anchor) {
    query = `sheet=${encodeURIComponent(anchor.sheet)}&row=${anchor.row}&column=${anchor.column}`
  } else {
    query = `page=${anchor.page}`
    const encodedRects = anchor.selectionRectsPt?.length ? serializePtRects(anchor.selectionRectsPt) : ''
    if (encodedRects) query += `&rects=${encodeURIComponent(encodedRects)}`
  }
  return `codync-preview:${encodeURIComponent(annotation.relativePath)}?${query}`
}

/** Adds a note without ever sending it; the user stays in control of the composer and the send button. */
export function addAnnotation(annotations: readonly PreviewAnnotation[], annotation: PreviewAnnotation): PreviewAnnotation[] {
  return [...annotations, annotation]
}

/** How a batch of notes reads when it is placed into the main chat's draft. */
export function draftWithAnnotations(existing: string, annotations: readonly PreviewAnnotation[]): string {
  if (!annotations.length) return existing
  const lines = annotations.map(annotationMarkdown)
  const message = ['请在当前工作区的预览中处理以下修改意见：', ...lines].join('\n')
  const before = existing.trimEnd()
  return before ? `${before}\n\n${message}` : message
}

/**
 * Builds both Markdown reflow text and in-memory PNG screenshot attachments. `existing` is kept for callers that
 * deliberately assemble a whole draft; the composer's pending-note path uses `annotationReflowAttachments` instead.
 */
export function buildAnnotationReflow(existing: string, annotations: readonly PreviewAnnotation[]): AnnotationReflowPayload {
  const text = draftWithAnnotations(existing, annotations)
  const attachments: AnnotationReflowAttachment[] = []
  const seen = new Set<string>()
  for (let index = 0; index < annotations.length; index += 1) {
    if (attachments.length >= MAX_REFLOW_ATTACHMENTS) break
    const shot = annotations[index]?.screenshotPng
    if (!shot || !shot.dataBase64 || shot.mimeType !== 'image/png') continue
    if (seen.has(shot.dataBase64)) continue
    seen.add(shot.dataBase64)
    attachments.push({
      name: shot.name || `annotation-${index + 1}.png`,
      mimeType: 'image/png',
      dataBase64: shot.dataBase64,
    })
  }
  return { text, attachments }
}

/** Separates Markdown reflow text from its in-memory PNG attachments, without touching the composer draft. */
export function annotationReflowAttachments(annotations: readonly PreviewAnnotation[]): AnnotationReflowPayload {
  const text = draftWithAnnotations('', annotations)
  const attachments: AnnotationReflowAttachment[] = []
  const seen = new Set<string>()
  for (const [index, note] of annotations.entries()) {
    if (attachments.length >= MAX_REFLOW_ATTACHMENTS) break
    const shot = note.screenshotPng
    if (!shot || !shot.dataBase64 || shot.mimeType !== 'image/png') continue
    if (seen.has(shot.dataBase64)) continue
    seen.add(shot.dataBase64)
    attachments.push({
      name: shot.name || `annotation-${index + 1}.png`,
      mimeType: 'image/png',
      dataBase64: shot.dataBase64,
    })
  }
  return { text, attachments }
}

/** `codync-preview:<path>?<anchor>` from a chat message, or null for unrelated text. */
export function parsePreviewAnchor(href: string): {
  relativePath: string
  line?: number
  sheet?: string
  row?: number
  column?: number
  page?: number
  selectionRectsPt?: PreviewPtRect[]
} | null {
  const match = /^codync-preview:([^?\s]+)\?([^\s)]+)$/.exec(href)
  if (!match) return null
  let relativePath: string
  try {
    relativePath = decodeURIComponent(match[1])
  } catch {
    return null
  }
  const params = new URLSearchParams(match[2])
  const line = Number(params.get('line'))
  const row = Number(params.get('row'))
  const column = Number(params.get('column'))
  const page = Number(params.get('page'))
  const selectionRectsPt = parseSerializedPtRects(params.get('rects'))
  return {
    relativePath,
    ...(Number.isSafeInteger(line) && line > 0 ? { line } : {}),
    ...(params.has('sheet') ? { sheet: params.get('sheet') ?? '', row, column } : {}),
    ...(Number.isSafeInteger(page) && page > 0 ? { page } : {}),
    ...(selectionRectsPt ? { selectionRectsPt } : {}),
  }
}
