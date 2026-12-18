import type { PreviewContent, PreviewSheet } from '../../../shared/preview.ts'

export const PREVIEW_ZOOM_PRESETS = [0.25, 0.5, 1, 1.5, 2] as const

export type SheetCellKind = 'number' | 'boolean' | 'date' | 'text'

export interface MiniSheetSnippet {
  kind: 'sheet'
  sheetNames: string[]
  activeSheet: string
  rows: string[][]
  totalRows: number
  totalColumns: number
}

export interface DocSnippet {
  kind: 'doc'
  badge: string
  heading: string | null
  lines: string[]
  pageCount?: number
}

export type FileCardSnippet = MiniSheetSnippet | DocSnippet

/** 0-indexed spreadsheet column -> Excel column header (`A`..`Z`, `AA`..). */
export function colLetter(column: number): string {
  if (!Number.isFinite(column) || column < 0) return 'A'
  let name = ''
  let value = Math.floor(column) + 1
  while (value > 0) {
    const remainder = (value - 1) % 26
    name = String.fromCharCode(65 + remainder) + name
    value = Math.floor((value - 1) / 26)
  }
  return name
}

/** 0-indexed column + 1-indexed row -> `B2` style spreadsheet cell reference. */
export function cellRef(column: number, row: number): string {
  const safeRow = Math.max(1, Math.floor(Number.isFinite(row) ? row : 1))
  return `${colLetter(column)}${safeRow}`
}

const NUMERIC_CELL = /^-?(?:\d+|\d{1,3}(?:,\d{3})+)(?:\.\d+)?%?$/
const DATE_CELL = /^\d{4}[-/]\d{1,2}[-/]\d{1,2}(?:[T\s]\d{1,2}:\d{2}(?::\d{2})?)?$/

/** Semantic classification used for spreadsheet alignment and monospace styling. */
export function classifySheetCell(value: string): SheetCellKind {
  const trimmed = value.trim()
  if (!trimmed) return 'text'
  if (/^(?:true|false)$/i.test(trimmed)) return 'boolean'
  if (NUMERIC_CELL.test(trimmed)) return 'number'
  if (DATE_CELL.test(trimmed)) return 'date'
  return 'text'
}

/** Strips internal parser/implementation error names before surfacing to users. */
export function sanitizePreviewError(reason: unknown): string {
  const raw = reason instanceof Error ? reason.message : String(reason ?? '')
  const cleaned = raw.replace(/^Error:\s*/i, '').trim()
  if (!cleaned) return 'Unable to load preview.'
  if (/xlsx\.js|table parser.*not loaded|sheet parser.*unavailable/i.test(cleaned)) {
    return 'Table parser is not ready'
  }
  return cleaned
}

export function formatZoomButtonLabel(zoomMode: 'fit' | 'percent', zoomPercent: number, fitLabel: string): string {
  if (zoomMode === 'fit') return fitLabel
  return `${Math.round(zoomPercent * 100)}%`
}

export function isSpreadsheetFileName(name: string): boolean {
  return /\.(xlsx|xls|csv|tsv)$/i.test(name)
}

export function fileFormatBadge(name: string): string {
  const ext = name.split('.').pop()?.toLowerCase() ?? ''
  if (!ext) return 'FILE'
  if (ext === 'markdown') return 'MD'
  if (ext === 'htm') return 'HTML'
  return ext.toUpperCase()
}

export function serializeSheetToCsv(rows: readonly (readonly string[])[]): string {
  return rows
    .map((row) => row.map((cell) => {
      if (/[",\r\n]/.test(cell)) return `"${cell.replaceAll('"', '""')}"`
      return cell
    }).join(','))
    .join('\n')
}

export function buildMiniSheetPreview(sheets: readonly PreviewSheet[], maxRows = 3, maxCols = 4): MiniSheetSnippet | null {
  if (!sheets.length) return null
  const first = sheets[0]!
  const colCount = Math.min(maxCols, Math.max(first.totalColumns, ...first.rows.slice(0, maxRows).map((r) => r.length), 1))
  const rows = first.rows.slice(0, maxRows).map((row) =>
    Array.from({ length: colCount }, (_, colIndex) => row[colIndex] ?? ''),
  )
  return {
    kind: 'sheet',
    sheetNames: sheets.map((s) => s.name),
    activeSheet: first.name,
    rows,
    totalRows: first.totalRows,
    totalColumns: Math.max(first.totalColumns, colCount),
  }
}

export function buildTextSnippet(text: string, badge: string, maxLines = 4): DocSnippet {
  const rawLines = text
    .replace(/\r\n?/g, '\n')
    .split('\n')
    .map((line) => line.trim())
    .filter(Boolean)

  let heading: string | null = null
  const lines: string[] = []
  for (const line of rawLines) {
    const clean = line.replace(/^#{1,6}\s+/, '').replace(/^[-*+]\s+/, '').trim()
    if (!clean) continue
    if (!heading && /^#{1,6}\s+/.test(line)) {
      heading = clean
      continue
    }
    if (!heading && lines.length === 0) {
      heading = clean
      continue
    }
    lines.push(clean)
    if (lines.length >= maxLines) break
  }

  return { kind: 'doc', badge, heading, lines }
}

export function stripHtmlForSnippet(html: string): string {
  return html
    .replace(/<style\b[^>]*>[\s\S]*?<\/style>/gi, ' ')
    .replace(/<script\b[^>]*>[\s\S]*?<\/script>/gi, ' ')
    .replace(/<\/?(?:h[1-6]|p|div|li|tr|br|section|article)[^>]*>/gi, '\n')
    .replace(/<[^>]+>/g, ' ')
    .replace(/&nbsp;/gi, ' ')
    .replace(/&lt;/gi, '<')
    .replace(/&gt;/gi, '>')
    .replace(/&amp;/gi, '&')
    .replace(/&quot;/gi, '"')
    .replace(/[ \t]+/g, ' ')
}

function decodeBasicXmlEntities(text: string): string {
  return text
    .replace(/&#x([0-9a-f]+);/gi, (source, hex: string) => {
      const code = Number.parseInt(hex, 16)
      return Number.isInteger(code) && code >= 0 && code <= 0x10ffff && !(code >= 0xd800 && code <= 0xdfff)
        ? String.fromCodePoint(code)
        : source
    })
    .replace(/&#(\d+);/g, (source, digits: string) => {
      const code = Number.parseInt(digits, 10)
      return Number.isInteger(code) && code >= 0 && code <= 0x10ffff && !(code >= 0xd800 && code <= 0xdfff)
        ? String.fromCodePoint(code)
        : source
    })
    .replace(/&lt;/g, '<')
    .replace(/&gt;/g, '>')
    .replace(/&quot;/g, '"')
    .replace(/&apos;/g, "'")
    .replace(/&amp;/g, '&')
}

/** Extracts readable paragraphs from `word/document.xml` for chat bubble `.docx` card snippets. */
export function extractDocxTextFromXml(xml: string, maxParagraphs = 6): string[] {
  const paragraphs: string[] = []
  for (const match of xml.matchAll(/<w:p\b[^>]*>([\s\S]*?)<\/w:p>/g)) {
    const inner = (match[1] ?? '').replace(/<w:tab\b[^>]*\/>/g, ' ').replace(/<w:br\b[^>]*\/>/g, ' ')
    const text = decodeBasicXmlEntities([...inner.matchAll(/<w:t\b[^>]*>([\s\S]*?)<\/w:t>/g)].map((m) => m[1] ?? '').join('')).trim()
    if (!text) continue
    paragraphs.push(text)
    if (paragraphs.length >= maxParagraphs) break
  }
  return paragraphs
}

/** Fast heuristic page count scan for raw PDF bytes without booting pdf.js in chat bubbles. */
export function estimatePdfPageCount(bytes: Uint8Array): number | undefined {
  const sample = new TextDecoder('latin1').decode(bytes.subarray(0, Math.min(bytes.length, 256 * 1024)))
  let maxCount = 0
  for (const match of sample.matchAll(/\/Type\s*\/Pages\b[^>]*\/Count\s+(\d+)/g)) {
    const count = Number(match[1])
    if (Number.isFinite(count) && count > maxCount) maxCount = count
  }
  if (maxCount > 0) return maxCount
  const singleCount = sample.match(/\/Type\s*\/Page\b(?!s)/g)?.length ?? 0
  return singleCount > 0 ? singleCount : undefined
}

/** Concise one-line metadata for chat bubble file cards (`89 KB · DOCX · 12 pages` / `6 KB · XLSX · 2 sheets · 42 rows`). */
export function formatFileCardMeta(params: {
  sizeLabel: string
  fileName: string
  detail?: string
  snippet?: FileCardSnippet | null
}): string {
  const { sizeLabel, fileName, detail, snippet } = params
  const badge = fileFormatBadge(fileName)
  if (detail && detail !== sizeLabel) return detail
  const parts = [sizeLabel, badge]
  if (snippet?.kind === 'sheet') {
    if (snippet.sheetNames.length > 1) {
      parts.push(`${snippet.sheetNames.length} sheets`)
    }
    if (snippet.totalRows > 0) {
      parts.push(`${snippet.totalRows} ${snippet.totalRows === 1 ? 'row' : 'rows'}`)
    }
  } else if (snippet?.kind === 'doc' && snippet.pageCount && snippet.pageCount > 0) {
    parts.push(`${snippet.pageCount} ${snippet.pageCount === 1 ? 'page' : 'pages'}`)
  }
  return parts.join(' · ')
}

export function snippetFromPreviewContent(fileName: string, content: PreviewContent): FileCardSnippet | null {
  if (content.kind === 'sheet' && 'sheets' in content) {
    return buildMiniSheetPreview(content.sheets)
  }
  if (content.kind === 'document') {
    return buildTextSnippet(content.content, fileFormatBadge(fileName))
  }
  if (content.kind === 'html') {
    return buildTextSnippet(stripHtmlForSnippet(content.content), 'HTML')
  }
  return null
}
