import { encodeBase64Bytes, parseDelimited, type PreviewContent, type PreviewDocxComment, type PreviewDocxRevision, type PreviewSheet } from '../../../shared/preview.ts'
import { buildMiniSheetPreview, buildTextSnippet, estimatePdfPageCount, extractDocxTextFromXml, fileFormatBadge, stripHtmlForSnippet, type FileCardSnippet } from './file-preview-snippet.ts'

/** The host's preview caps, mirrored so a fallback read cannot grow past them. */
export const ATTACHMENT_PDF_LIMIT = 16 * 1024 * 1024
export const ATTACHMENT_TEXT_LIMIT = 16 * 1024 * 1024
export const ATTACHMENT_SHEET_LIMIT = 16 * 1024 * 1024
export const ATTACHMENT_IMAGE_LIMIT = 16 * 1024 * 1024
export const ATTACHMENT_UNCOMPRESSED_LIMIT = 32 * 1024 * 1024
export const SHEET_MAX_ROWS = 500
export const SHEET_MAX_COLUMNS = 64

export type AttachmentKind = 'pdf' | 'document' | 'sheet' | 'docx' | 'html' | 'image'

const IMAGE_MIME_BY_EXT: Record<string, string> = {
  png: 'image/png',
  jpg: 'image/jpeg',
  jpeg: 'image/jpeg',
  gif: 'image/gif',
  webp: 'image/webp',
  svg: 'image/svg+xml',
  bmp: 'image/bmp',
  ico: 'image/x-icon',
  avif: 'image/avif',
}

export function imageMimeType(name: string): string {
  return IMAGE_MIME_BY_EXT[extensionOf(name)] ?? 'application/octet-stream'
}

function extensionOf(name: string): string {
  return name.split('.').pop()?.toLowerCase() ?? ''
}

/** What a chat attachment shows as, or null when this preview cannot open it. */
export function attachmentPreviewKind(name: string): AttachmentKind | null {
  const extension = extensionOf(name)
  if (extension === 'pdf') return 'pdf'
  if (extension === 'docx') return 'docx'
  if (extension === 'html' || extension === 'htm') return 'html'
  if (Object.hasOwn(IMAGE_MIME_BY_EXT, extension)) return 'image'
  if (['md', 'markdown', 'txt'].includes(extension)) return 'document'
  if (['csv', 'tsv', 'xlsx', 'xls'].includes(extension)) return 'sheet'
  return null
}

/** A PDF as a blob URL the Electron PDF viewer can open; call `URL.revokeObjectURL` when it closes. */
export function pdfBlobUrl(base64: string): string {
  const binary = atob(base64)
  const bytes = new Uint8Array(binary.length)
  for (let index = 0; index < binary.length; index += 1) bytes[index] = binary.charCodeAt(index)
  return URL.createObjectURL(new Blob([bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength)], { type: 'application/pdf' }))
}

function base64Of(bytes: Uint8Array): string {
  let binary = ''
  const chunk = 0x8000
  for (let index = 0; index < bytes.length; index += chunk) {
    binary += String.fromCharCode(...bytes.subarray(index, index + chunk))
  }
  return btoa(binary)
}

function cappedRows(rows: string[][]): string[][] {
  return rows.slice(0, SHEET_MAX_ROWS).map((row) => row.slice(0, SHEET_MAX_COLUMNS))
}

/** One sheet from parsed rows, with the host's totals (before capping the drawn cells). */
function sheetFromRows(name: string, rows: string[][]): PreviewSheet {
  return {
    name,
    rows: cappedRows(rows),
    totalRows: rows.length,
    totalColumns: Math.max(0, ...rows.map((row) => row.length)),
  }
}

/**
 * Reads a chat attachment's raw bytes into the preview shape the right pane already draws. This is the fallback
 * for a computer whose host predates `previewAttachment`: PDF, Markdown/text and CSV/TSV are parsed here, and an
 * `.xlsx` workbook through the dependency-free reader below. Every path keeps the host's size and zip-bomb caps.
 */
export async function attachmentPreviewFromBytes(name: string, bytes: Uint8Array): Promise<PreviewContent> {
  const kind = attachmentPreviewKind(name)
  if (!kind) throw new Error('This file cannot be previewed here.')
  if (kind === 'pdf') {
    if (bytes.length > ATTACHMENT_PDF_LIMIT) throw new Error('This PDF is larger than the 16 MB preview limit.')
    return { relativePath: name, kind: 'pdf', encoding: 'base64', data: base64Of(bytes) }
  }
  if (kind === 'document' || kind === 'html') {
    if (bytes.length > ATTACHMENT_TEXT_LIMIT) throw new Error('This file is larger than the 16 MB preview limit.')
    return { relativePath: name, kind, content: new TextDecoder().decode(bytes) }
  }
  if (kind === 'image') {
    if (bytes.length > ATTACHMENT_IMAGE_LIMIT) throw new Error('This image is larger than the 16 MB preview limit.')
    return {
      relativePath: name,
      kind: 'image',
      encoding: 'base64',
      data: encodeBase64Bytes(bytes),
      mimeType: imageMimeType(name),
    }
  }
  if (bytes.length > ATTACHMENT_SHEET_LIMIT) throw new Error('This file is larger than the 16 MB preview limit.')
  if (kind === 'docx') {
    const { comments, revisions } = await extractDocxCommentsAndRevisions(bytes)
    return {
      relativePath: name,
      kind: 'docx',
      encoding: 'base64',
      data: encodeBase64Bytes(bytes),
      ...(comments.length ? { comments } : {}),
      ...(revisions.length ? { revisions } : {}),
    }
  }
  const extension = extensionOf(name)
  if (extension === 'csv' || extension === 'tsv') {
    const rows = parseDelimited(new TextDecoder().decode(bytes), extension === 'tsv' ? '\t' : ',')
    return { relativePath: name, kind: 'sheet', sheets: [sheetFromRows(name, rows)] }
  }
  if (extension === 'xlsx') {
    return { relativePath: name, kind: 'sheet', sheets: await parseXlsx(bytes) }
  }
  throw new Error('Update that computer to preview .xls files here.')
}

/** Only a host that doesn't know this method or doesn't own this bot is a reason to read the raw upload bytes. */
export function shouldFallbackAttachmentPreview(error: unknown): boolean {
  const status = typeof error === 'object' && error !== null && 'status' in error ? (error as { status?: unknown }).status : null
  if (status === 404) return true
  const message = error instanceof Error ? error.message : String(error)
  return /unknown method|unknown bot/i.test(message)
}

/**
 * The right pane's attachment read: the host's own parser first, then the universal upload bytes (`readUpload`
 * already serves local, SSH-managed and network chats) parsed in this window. A compatibility or routing miss
 * falls through; a real failure (permissions, server error, timeout) reaches the user instead of being hidden.
 */
export async function loadAttachmentPreview(
  name: string,
  attempt: () => Promise<PreviewContent>,
  bytes: () => Promise<Uint8Array | null>,
): Promise<PreviewContent> {
  try {
    return await attempt()
  } catch (error) {
    if (!shouldFallbackAttachmentPreview(error)) throw error
  }
  const data = await bytes()
  if (!data) throw new Error('Could not read this attachment from its computer.')
  return attachmentPreviewFromBytes(name, data)
}

// MARK: - A dependency-free XLSX reader

const EOCD = 0x06054b50
const CENTRAL = 0x02014b50
const LOCAL = 0x04034b50
const ZIP64_U16 = 0xffff
const ZIP64_U32 = 0xffffffff

/** A controlled error for a malformed or over-budget workbook, never a raw `RangeError`. */
function invalidWorkbook(): Error {
  return new Error('invalid workbook')
}

function overBudget(): Error {
  return new Error('This file expands beyond the 32 MB preview limit.')
}

function u16(view: DataView, at: number): number {
  if (at < 0 || at + 2 > view.byteLength) throw invalidWorkbook()
  return view.getUint16(at, true)
}

function u32(view: DataView, at: number): number {
  if (at < 0 || at + 4 > view.byteLength) throw invalidWorkbook()
  return view.getUint32(at, true)
}

/**
 * Inflates one entry while counting the bytes that actually come out. The declared size in a zip header is
 * untrusted: the readable stream is cancelled as soon as the next chunk would cross the remaining budget, so a
 * spoofed one-byte header cannot grow a workbook past the cap.
 */
async function inflateRaw(data: Uint8Array, remainingBudget: number): Promise<Uint8Array> {
  const copy = new ArrayBuffer(data.byteLength)
  new Uint8Array(copy).set(data)
  const source = new Response(copy).body
  if (!source) throw invalidWorkbook()
  const reader = source.pipeThrough(new DecompressionStream('deflate-raw')).getReader()
  const chunks: Uint8Array[] = []
  let total = 0
  let over = false
  try {
    for (;;) {
      const { done, value } = await reader.read()
      if (done) break
      if (!value) continue
      if (total + value.byteLength > remainingBudget) {
        over = true
        break
      }
      chunks.push(value)
      total += value.byteLength
    }
  } catch (error) {
    // A stream that errored because it was cancelled mid-read, or a corrupt payload.
    if (over) throw overBudget()
    throw invalidWorkbook()
  } finally {
    await reader.cancel().catch(() => undefined)
  }
  if (over) throw overBudget()
  const output = new Uint8Array(total)
  let at = 0
  for (const chunk of chunks) {
    output.set(chunk, at)
    at += chunk.byteLength
  }
  return output
}

/** The entries of a stored or deflated zip, refusing anything past the 32 MiB inflated budget. */
async function unzip(bytes: Uint8Array): Promise<Map<string, Uint8Array>> {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength)
  let end = -1
  for (let at = bytes.length - 22; at >= Math.max(0, bytes.length - 22 - ZIP64_U16); at -= 1) {
    if (at + 22 <= bytes.length && u32(view, at) === EOCD) {
      end = at
      break
    }
  }
  if (end < 0) throw invalidWorkbook()
  const count = u16(view, end + 10)
  const centralSize = u32(view, end + 12)
  const centralOffset = u32(view, end + 16)
  if (count === ZIP64_U16 || centralSize === ZIP64_U32 || centralOffset === ZIP64_U32) throw invalidWorkbook()
  let offset = centralOffset
  const files = new Map<string, Uint8Array>()
  let actualTotal = 0
  for (let index = 0; index < count; index += 1) {
    if (u32(view, offset) !== CENTRAL) throw invalidWorkbook()
    const method = u16(view, offset + 10)
    const compressed = u32(view, offset + 20)
    const plain = u32(view, offset + 24)
    const nameLength = u16(view, offset + 28)
    const extraLength = u16(view, offset + 30)
    const commentLength = u16(view, offset + 32)
    const localAt = u32(view, offset + 42)
    if (
      compressed === ZIP64_U32 || plain === ZIP64_U32 || localAt === ZIP64_U32 ||
      offset + 46 + nameLength + extraLength + commentLength > bytes.length
    ) throw invalidWorkbook()
    const name = new TextDecoder().decode(bytes.subarray(offset + 46, offset + 46 + nameLength))
    if (u32(view, localAt) !== LOCAL) throw invalidWorkbook()
    const localName = u16(view, localAt + 26)
    const localExtra = u16(view, localAt + 28)
    const dataAt = localAt + 30 + localName + localExtra
    if (localAt + 30 > bytes.length || dataAt + compressed > bytes.length) throw invalidWorkbook()
    const data = bytes.subarray(dataAt, dataAt + compressed)
    // Declared sizes are a fast rejection only; the real count below decides, for stored and deflated entries.
    if (plain > ATTACHMENT_UNCOMPRESSED_LIMIT - actualTotal) throw overBudget()
    const remaining = ATTACHMENT_UNCOMPRESSED_LIMIT - actualTotal
    if (method === 0) {
      if (compressed > remaining) throw overBudget()
      files.set(name, data)
      actualTotal += compressed
    } else if (method === 8) {
      const inflated = await inflateRaw(data, remaining)
      actualTotal += inflated.byteLength
      files.set(name, inflated)
    } else throw invalidWorkbook()
    offset += 46 + nameLength + extraLength + commentLength
  }
  return files
}

function attribute(attrs: string, name: string): string | undefined {
  return new RegExp(`(?:^|\\s)${name}="([^"]*)"`).exec(attrs)?.[1]
}

/** A numeric entity becomes a character only when it is a valid Unicode scalar; otherwise it stays literal. */
function numericEntity(source: string, codePoint: number): string {
  return Number.isInteger(codePoint) && codePoint >= 0 && codePoint <= 0x10ffff && !(codePoint >= 0xd800 && codePoint <= 0xdfff)
    ? String.fromCodePoint(codePoint)
    : source
}

function decodeXml(text: string): string {
  return text
    .replace(/&#x([0-9a-f]+);/gi, (source, hex: string) => numericEntity(source, Number.parseInt(hex, 16)))
    .replace(/&#(\d+);/g, (source, digits: string) => numericEntity(source, Number.parseInt(digits, 10)))
    .replace(/&lt;/g, '<')
    .replace(/&gt;/g, '>')
    .replace(/&quot;/g, '"')
    .replace(/&apos;/g, "'")
    .replace(/&amp;/g, '&')
}

function textOf(xml: string): string {
  return decodeXml([...xml.matchAll(/<t\b[^>]*>([\s\S]*?)<\/t>/g)].map((match) => match[1] ?? '').join(''))
}

function columnOf(reference: string): number {
  const letters = /^[A-Z]+/i.exec(reference)?.[0]?.toUpperCase() ?? ''
  let column = 0
  for (const letter of letters) column = column * 26 + (letter.charCodeAt(0) - 64)
  return column - 1
}

function sheetEntries(files: Map<string, Uint8Array>): { name: string; path: string }[] {
  const text = (path: string) => new TextDecoder().decode(files.get(path) ?? new Uint8Array())
  const workbook = text('xl/workbook.xml')
  const relationships = text('xl/_rels/workbook.xml.rels')
  const targets = new Map<string, string>()
  for (const match of relationships.matchAll(/<Relationship\b([^>]*)\/?>/g)) {
    const attrs = match[1] ?? ''
    const id = attribute(attrs, 'Id')
    const target = attribute(attrs, 'Target')
    if (id && target) targets.set(id, target)
  }
  const sheets: { name: string; path: string }[] = []
  for (const match of workbook.matchAll(/<sheet\b([^>]*)\/?>/g)) {
    const attrs = match[1] ?? ''
    const name = attribute(attrs, 'name')
    const id = attribute(attrs, 'r:id')
    const target = id ? targets.get(id) : undefined
    if (!name || !target) continue
    const normalized = target.startsWith('/') ? target.slice(1) : target.startsWith('xl/') ? target : `xl/${target}`
    if (files.has(normalized)) sheets.push({ name, path: normalized })
  }
  return sheets
}

function rowsOf(xml: string, shared: string[]): string[][] {
  const rows: string[][] = []
  for (const rowMatch of xml.matchAll(/<row\b[^>]*>([\s\S]*?)<\/row>/g)) {
    const cells: string[] = []
    for (const cell of (rowMatch[1] ?? '').matchAll(/<c\b([^>]*?)(?:\/>|>([\s\S]*?)<\/c>)/g)) {
      const attrs = cell[1] ?? ''
      const body = cell[2] ?? ''
      const reference = attribute(attrs, 'r') ?? ''
      const type = attribute(attrs, 't')
      const raw = /<v\b[^>]*>([\s\S]*?)<\/v>/.exec(body)?.[1] ?? ''
      const inline = /<is\b[^>]*>([\s\S]*?)<\/is>/.exec(body)?.[1]
      let value = inline !== undefined ? textOf(inline) : decodeXml(raw)
      if (type === 's') value = shared[Number(value)] ?? ''
      else if (type === 'b') value = value === '1' ? 'TRUE' : 'FALSE'
      const column = columnOf(reference)
      if (column >= 0 && column < SHEET_MAX_COLUMNS) cells[column] = value
    }
    if (cells.length) rows.push(cells)
    if (rows.length >= SHEET_MAX_ROWS) break
  }
  return rows
}

/** A stored or deflated `.xlsx` workbook as the preview's sheets, within the host's row, column and size caps. */
export async function parseXlsx(bytes: Uint8Array): Promise<PreviewSheet[]> {
  const files = await unzip(bytes)
  const sharedXml = new TextDecoder().decode(files.get('xl/sharedStrings.xml') ?? new Uint8Array())
  const shared = [...sharedXml.matchAll(/<si\b[^>]*>([\s\S]*?)<\/si>/g)].map((match) => textOf(match[1] ?? ''))
  return sheetEntries(files).slice(0, 32).map(({ name, path }) => {
    const rows = rowsOf(new TextDecoder().decode(files.get(path) ?? new Uint8Array()), shared)
    return sheetFromRows(name, rows)
  })
}

// MARK: - Lightweight DOCX zip validation & comments.xml extraction

/** Comments listed in the collapsible original-comments drawer, past which the rest are capped. */
const DOCX_MAX_COMMENTS = 200

function wordTextOf(xml: string): string {
  return decodeXml([...xml.matchAll(/<w:t\b[^>]*>([\s\S]*?)<\/w:t>/g)].map((match) => match[1] ?? '').join(''))
}

function paragraphText(xml: string): string {
  const withBreaks = xml.replace(/<w:tab\b[^>]*\/>/g, '<w:t>\t</w:t>').replace(/<w:br\b[^>]*\/>/g, '<w:t>\n</w:t>')
  return wordTextOf(withBreaks)
}

function commentsOf(xml: string): PreviewDocxComment[] {
  const comments: PreviewDocxComment[] = []
  for (const match of xml.matchAll(/<w:comment\b([^>]*)>([\s\S]*?)<\/w:comment>/g)) {
    const attributes = match[1] ?? ''
    const id = attribute(attributes, 'w:id') ?? attribute(attributes, 'id')
    const date = attribute(attributes, 'w:date')
    const text = paragraphText(match[2] ?? '').trim()
    if (!id || !text) continue
    comments.push({ id, author: decodeXml(attribute(attributes, 'w:author') ?? ''), ...(date ? { date } : {}), text })
    if (comments.length >= DOCX_MAX_COMMENTS) break
  }
  return comments
}

function revisionsOf(xml: string): PreviewDocxRevision[] {
  const revisions: Array<{ index: number; item: PreviewDocxRevision }> = []
  for (const match of xml.matchAll(/<w:ins\b([^>]*)>([\s\S]*?)<\/w:ins>/g)) {
    const attributes = match[1] ?? ''
    const id = attribute(attributes, 'w:id') ?? String(match.index ?? revisions.length)
    const author = decodeXml(attribute(attributes, 'w:author') ?? '')
    const date = attribute(attributes, 'w:date')
    const text = paragraphText(match[2] ?? '').trim()
    if (text) revisions.push({ index: match.index ?? 0, item: { id, kind: 'insert', author, ...(date ? { date } : {}), text } })
  }
  for (const match of xml.matchAll(/<w:del\b([^>]*)>([\s\S]*?)<\/w:del>/g)) {
    const attributes = match[1] ?? ''
    const id = attribute(attributes, 'w:id') ?? String(match.index ?? revisions.length)
    const author = decodeXml(attribute(attributes, 'w:author') ?? '')
    const date = attribute(attributes, 'w:date')
    const text = decodeXml([...(match[2] ?? '').matchAll(/<w:delText\b[^>]*>([\s\S]*?)<\/w:delText>/g)].map((m) => m[1] ?? '').join('')).trim()
    if (text) revisions.push({ index: match.index ?? 0, item: { id, kind: 'delete', author, ...(date ? { date } : {}), text } })
  }
  revisions.sort((a, b) => a.index - b.index)
  return revisions.slice(0, DOCX_MAX_COMMENTS).map((entry) => entry.item)
}

/**
 * Validates that a `.docx` archive is well-formed (and passes the 32 MB uncompressed cap) and extracts
 * `word/comments.xml` plus tracked changes (`w:ins`/`w:del`) for the collapsible comments & revisions drawer.
 */
export async function extractDocxCommentsAndRevisions(bytes: Uint8Array): Promise<{
  comments: PreviewDocxComment[]
  revisions: PreviewDocxRevision[]
}> {
  let files: Map<string, Uint8Array>
  try {
    files = await unzip(bytes)
  } catch (error) {
    if (error instanceof Error && /expands beyond/.test(error.message)) throw error
    throw new Error('This Word document could not be read.')
  }
  const document = new TextDecoder().decode(files.get('word/document.xml') ?? new Uint8Array())
  if (!document) throw new Error('This Word document could not be read.')
  const commentsXml = new TextDecoder().decode(files.get('word/comments.xml') ?? new Uint8Array())
  return {
    comments: commentsXml ? commentsOf(commentsXml) : [],
    revisions: revisionsOf(document),
  }
}

export async function extractDocxComments(bytes: Uint8Array): Promise<PreviewDocxComment[]> {
  const { comments } = await extractDocxCommentsAndRevisions(bytes)
  return comments
}

/** Extracts up to `maxParagraphs` readable paragraphs from a `.docx` archive for chat card thumbnails. */
export async function extractDocxSnippet(bytes: Uint8Array, maxParagraphs = 5): Promise<string[]> {
  const files = await unzip(bytes)
  const document = new TextDecoder().decode(files.get('word/document.xml') ?? new Uint8Array())
  if (!document) return []
  return extractDocxTextFromXml(document, maxParagraphs)
}

/** Builds a lightweight bubble card preview snippet from raw attachment or shared-file bytes. */
export async function buildFileCardSnippetFromBytes(fileName: string, bytes: Uint8Array): Promise<FileCardSnippet | null> {
  const kind = attachmentPreviewKind(fileName)
  if (!kind || kind === 'image') return null
  const badge = fileFormatBadge(fileName)
  const ext = extensionOf(fileName)
  if (kind === 'pdf') {
    const pageCount = estimatePdfPageCount(bytes)
    return {
      kind: 'doc',
      badge: 'PDF',
      heading: fileName,
      lines: ['Portable Document Format'],
      ...(pageCount ? { pageCount } : {}),
    }
  }
  if (kind === 'docx') {
    const paragraphs = await extractDocxSnippet(bytes, 5)
    return {
      kind: 'doc',
      badge: 'DOCX',
      heading: paragraphs[0] ?? fileName,
      lines: paragraphs.slice(1),
    }
  }
  if (kind === 'html') {
    return buildTextSnippet(stripHtmlForSnippet(new TextDecoder().decode(bytes)), 'HTML')
  }
  if (kind === 'document') {
    return buildTextSnippet(new TextDecoder().decode(bytes), badge)
  }
  if (ext === 'csv' || ext === 'tsv') {
    const rows = parseDelimited(new TextDecoder().decode(bytes), ext === 'tsv' ? '\t' : ',')
    return buildMiniSheetPreview([sheetFromRows(fileName.replace(/\.(csv|tsv)$/i, '') || 'Sheet1', rows)])
  }
  if (ext === 'xlsx') {
    const sheets = await parseXlsx(bytes)
    return buildMiniSheetPreview(sheets)
  }
  // Legacy binary `.xls` has no in-browser fallback parser; show a crisp spreadsheet card skeleton.
  return {
    kind: 'sheet',
    sheetNames: ['Sheet1'],
    activeSheet: 'Sheet1',
    rows: [],
    totalRows: 0,
    totalColumns: 4,
  }
}
