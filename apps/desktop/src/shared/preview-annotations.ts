import { systemLanguage, translate, usesChinese, type AppLanguage } from './l10n.ts'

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

/** Supported visual / chart / image annotation kinds. */
export type PreviewVisualKind = 'compare' | 'diagram' | 'metrics' | 'pick' | 'chart' | 'image'

/** A visual card, HTML chart, or image target anchor. */
export interface PreviewVisualAnchor {
  visual: PreviewVisualKind
  target: string
  label: string
  excerpt: string
}

/** A precise place in a workspace file or visual card that an annotation refers to. */
export type PreviewAnchor =
  | { line: number; excerpt: string }
  | { sheet: string; row: number; column: number; header: string; value: string }
  | PreviewPageAnchor
  | PreviewVisualAnchor

export function isPreviewVisualKind(value: unknown): value is PreviewVisualKind {
  return (
    value === 'compare' ||
    value === 'diagram' ||
    value === 'metrics' ||
    value === 'pick' ||
    value === 'chart' ||
    value === 'image'
  )
}

const VISUAL_KIND_ZH: Record<PreviewVisualKind, string> = {
  compare: '对比卡',
  diagram: '流程图',
  metrics: '指标卡',
  pick: '选择卡',
  chart: '图表',
  image: '图片',
}

const VISUAL_KIND_EN: Record<PreviewVisualKind, string> = {
  compare: 'Compare',
  diagram: 'Diagram',
  metrics: 'Metrics',
  pick: 'Pick',
  chart: 'Chart',
  image: 'Image',
}

export function visualKindLabel(
  kind: PreviewVisualKind,
  language: AppLanguage = 'en',
  system: string | boolean = systemLanguage(),
): string {
  if (usesChinese(language, system)) return VISUAL_KIND_ZH[kind]
  return translate(VISUAL_KIND_EN[kind], language, system)
}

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

export function annotationLocation(
  annotation: PreviewAnnotation,
  language: AppLanguage = 'en',
  system: string | boolean = systemLanguage(),
): string {
  const anchor = annotation.anchor
  const chinese = usesChinese(language, system)
  if ('line' in anchor) {
    return chinese ? `第 ${anchor.line} 行` : `${translate('Line', language, system)} ${anchor.line}`
  }
  if ('sheet' in anchor) {
    return chinese
      ? `${anchor.sheet}!${anchor.row} 行 ${anchor.column} 列`
      : `${anchor.sheet}!Row ${anchor.row} Col ${anchor.column}`
  }
  if ('visual' in anchor) return anchor.label || visualKindLabel(anchor.visual, language, system)
  return translate('Page {page}', language, system).replace('{page}', String(anchor.page))
}

export function annotationMarkdown(annotation: PreviewAnnotation, index: number): string {
  const anchor = annotation.anchor
  const selectedText = 'selectedText' in anchor && anchor.selectedText ? anchor.selectedText : ''
  const excerptText = 'excerpt' in anchor && anchor.excerpt ? anchor.excerpt : ''
  const quoteText = selectedText || excerptText
  const excerpt = quoteText ? `「${quoteText}」` : ''
  const zhLocation = annotationLocation(annotation, 'zh', false)
  let detail = 'sheet' in anchor ? `表头 ${anchor.header}，原值 ${anchor.value}` : excerpt
  if ('visual' in anchor && quoteText && quoteText.trim() === zhLocation.trim()) {
    detail = ''
  }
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
  return `${index + 1}. [批注 ${index + 1}](${anchorHref(annotation)}) \`${annotation.fileName}\` ${zhLocation}${detail ? ` ${detail}` : ''}${screenshotTag}：${annotation.body}`
}

/** A stable, clickable anchor on both sides: the message finds the file and the exact row/cell/page/pt-box/visual target. */
export function anchorHref(annotation: PreviewAnnotation): string {
  const anchor = annotation.anchor
  let query: string
  if ('line' in anchor) {
    query = `line=${anchor.line}`
  } else if ('sheet' in anchor) {
    query = `sheet=${encodeURIComponent(anchor.sheet)}&row=${anchor.row}&column=${anchor.column}`
  } else if ('visual' in anchor) {
    query = `visual=${encodeURIComponent(anchor.visual)}&target=${encodeURIComponent(anchor.target)}`
    if (anchor.label) query += `&label=${encodeURIComponent(anchor.label)}`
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
 * Builds the Markdown reflow text and in-memory PNG screenshot attachments for a batch of notes.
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

/** `codync-preview:<path>?<anchor>` from a chat message, or null for unrelated text. */
export function parsePreviewAnchor(href: string): {
  relativePath: string
  line?: number
  paragraph?: number
  query?: string
  sheet?: string
  row?: number
  column?: number
  page?: number
  selectionRectsPt?: PreviewPtRect[]
  visual?: PreviewVisualKind
  target?: string
  label?: string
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
  const paragraph = Number(params.get('para'))
  const query = params.get('q')?.trim() || undefined
  const row = Number(params.get('row'))
  const column = Number(params.get('column'))
  const page = Number(params.get('page'))
  const selectionRectsPt = parseSerializedPtRects(params.get('rects'))
  const rawVisual = params.get('visual')
  const visual = isPreviewVisualKind(rawVisual) ? rawVisual : undefined
  const target = visual ? (params.get('target') ?? 'card') : undefined
  const label = visual ? (params.get('label') ?? undefined) : undefined
  return {
    relativePath,
    ...(Number.isSafeInteger(line) && line > 0 ? { line } : {}),
    ...(Number.isSafeInteger(paragraph) && paragraph > 0 ? { paragraph } : {}),
    ...(query ? { query } : {}),
    ...(params.has('sheet') ? { sheet: params.get('sheet') ?? '', row, column } : {}),
    ...(Number.isSafeInteger(page) && page > 0 ? { page } : {}),
    ...(selectionRectsPt ? { selectionRectsPt } : {}),
    ...(visual ? { visual, target, ...(label ? { label } : {}) } : {}),
  }
}

/**
 * Serializes a PreviewAnchor using only fields whitelisted by host `validate_annotation_anchor`.
 * Visual/chart/image anchors encode `visual:<kind>:<target>` into `quote`, label into `header`, and excerpt into `excerpt`.
 */
export function encodeAnchorForWire(anchor: PreviewAnchor): Record<string, unknown> {
  if ('visual' in anchor) {
    return {
      quote: `visual:${anchor.visual}:${anchor.target}`.slice(0, 512),
      header: anchor.label.slice(0, 200),
      excerpt: anchor.excerpt.slice(0, 400),
    }
  }
  return { ...anchor }
}

/** Decodes a persisted host KV anchor object back into a strongly-typed `PreviewAnchor`. */
export function decodeWireAnchor(raw: unknown): PreviewAnchor | null {
  if (!raw || typeof raw !== 'object') return null
  const obj = raw as Record<string, unknown>

  if (isPreviewVisualKind(obj.visual)) {
    return {
      visual: obj.visual,
      target: typeof obj.target === 'string' && obj.target ? obj.target : 'card',
      label: typeof obj.label === 'string' && obj.label ? obj.label : visualKindLabel(obj.visual),
      excerpt: typeof obj.excerpt === 'string' ? obj.excerpt : '',
    }
  }

  if (typeof obj.line === 'number' && Number.isFinite(obj.line)) {
    return {
      line: obj.line,
      excerpt: typeof obj.excerpt === 'string' ? obj.excerpt : '',
    }
  }

  if (typeof obj.sheet === 'string') {
    return {
      sheet: obj.sheet,
      row: typeof obj.row === 'number' ? obj.row : 1,
      column: typeof obj.column === 'number' ? obj.column : 1,
      header: typeof obj.header === 'string' ? obj.header : '',
      value: typeof obj.value === 'string' ? obj.value : '',
    }
  }

  if (typeof obj.page === 'number' && Number.isFinite(obj.page)) {
    const anchor: PreviewPageAnchor = {
      page: obj.page,
      excerpt: typeof obj.excerpt === 'string' ? obj.excerpt : '',
    }
    if (typeof obj.pageWidthPt === 'number') anchor.pageWidthPt = obj.pageWidthPt
    if (typeof obj.pageHeightPt === 'number') anchor.pageHeightPt = obj.pageHeightPt
    if (typeof obj.selectedText === 'string') anchor.selectedText = obj.selectedText
    if (typeof obj.nearbyText === 'string') anchor.nearbyText = obj.nearbyText
    if (Array.isArray(obj.selectionRectsPt)) {
      const rects: PreviewPtRect[] = []
      for (const r of obj.selectionRectsPt) {
        if (!r || typeof r !== 'object') continue
        const rec = r as Record<string, unknown>
        const x = typeof rec.x === 'number' ? rec.x : NaN
        const y = typeof rec.y === 'number' ? rec.y : NaN
        const width = typeof rec.width === 'number' ? rec.width : (typeof rec.w === 'number' ? rec.w : NaN)
        const height = typeof rec.height === 'number' ? rec.height : (typeof rec.h === 'number' ? rec.h : NaN)
        if (Number.isFinite(x) && Number.isFinite(y) && Number.isFinite(width) && Number.isFinite(height) && width > 0 && height > 0) {
          rects.push({ x, y, width, height })
        }
      }
      if (rects.length) anchor.selectionRectsPt = rects
    }
    return anchor
  }

  if (typeof obj.quote === 'string' && obj.quote.startsWith('visual:')) {
    const rest = obj.quote.slice('visual:'.length)
    const sep = rest.indexOf(':')
    const kind = sep >= 0 ? rest.slice(0, sep) : rest
    const target = sep >= 0 ? rest.slice(sep + 1) : 'card'
    if (isPreviewVisualKind(kind)) {
      const label = typeof obj.header === 'string' && obj.header ? obj.header : visualKindLabel(kind)
      const excerpt = typeof obj.excerpt === 'string' ? obj.excerpt : ''
      return { visual: kind, target: target || 'card', label, excerpt }
    }
  }

  return null
}
