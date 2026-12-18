/** A workspace file the host allows the desktop preview to open. */
export interface PreviewFile {
  name: string
  relativePath: string
  kind: 'document' | 'sheet' | 'pdf' | 'docx' | 'html' | 'image' | 'code'
  size: number
}

export interface PreviewSheet {
  name: string
  rows: string[][]
  totalRows: number
  totalColumns: number
}

/** A comment recorded in a `.docx`: shown in the collapsible original comments panel. */
export interface PreviewDocxComment {
  id: string
  author: string
  date?: string
  text: string
}

/** A tracked insertion or deletion (`w:ins` / `w:del`) recorded in a `.docx`. */
export interface PreviewDocxRevision {
  id: string
  kind: 'insert' | 'delete'
  author: string
  date?: string
  text: string
}

/** An editable paragraph entry extracted from a `.docx`. */
export interface PreviewDocxParagraph {
  index: number
  text: string
  style?: string
  inTable: boolean
}

/** A structural or rendered pagination warning detected on a document. */
export interface PreviewLayoutIssue {
  severity: 'warning' | 'error' | 'info'
  page?: number
  code: string
  message: string
}

/** A saved baseline/revision snapshot for Redline Diff and restore. */
export interface DocRevisionRecord {
  id: string
  label: string
  source: string
  createdAt: number
  sha256: string
  bytes: number
  pinned: boolean
  text: string
}

/** Discovered placeholders and structural stats of a `.docx` template. */
export interface DocTemplateInspectResult {
  relativePath: string
  placeholders: string[]
  paragraphCount: number
  tableCount: number
  headerCount: number
  footerCount: number
}

/** Layout self-check result from Host (OOXML + optional soffice PDF pass). */
export interface DocLayoutCheckResult {
  relativePath: string
  pageCount: number
  sofficeUsed: boolean
  issues: PreviewLayoutIssue[]
}

/** Host & fallback preview payloads: text is UTF-8, sheets are paged rows, PDF and DOCX pass raw base64 bytes. */
export type PreviewContent =
  | { relativePath: string; kind: 'document' | 'sheet' | 'html'; content: string; sha256?: string }
  | { relativePath: string; kind: 'sheet'; sheets: PreviewSheet[] }
  | { relativePath: string; kind: 'pdf'; encoding: 'base64'; data: string }
  | {
      relativePath: string
      kind: 'docx'
      encoding: 'base64'
      data: string
      sha256?: string
      comments?: PreviewDocxComment[]
      revisions?: PreviewDocxRevision[]
      paragraphs?: PreviewDocxParagraph[]
      placeholders?: string[]
      layoutIssues?: PreviewLayoutIssue[]
    }
  | { relativePath: string; kind: 'image'; encoding: 'base64'; data: string; mimeType: string }

/** An anchor carried from a chat message into this preview. */
export type PreviewFocus =
  | { relativePath: string; line: number; query?: string }
  | { relativePath: string; paragraph: number; query?: string }
  | { relativePath: string; sheet: string; row: number; column: number }
  | {
      relativePath: string
      page: number
      selectionRectsPt?: Array<{ x: number; y: number; width: number; height: number }>
      pageWidthPt?: number
      pageHeightPt?: number
      query?: string
    }
  | {
      relativePath: string
      visual: 'compare' | 'diagram' | 'metrics' | 'pick' | 'chart' | 'image'
      target: string
      label?: string
    }

/** A chat attachment opened directly in the right-hand preview, without a file-list detour. */
export interface AttachmentPreviewTarget {
  botId: string
  uploadId: string
  name: string
  taskId?: string
  /**
   * A file a bot shared in its message: its bytes come over the message's own `readFile` channel (verified against
   * `sha256`), not the upload store, so local and remote computers read it the same way.
   */
  shared?: { entryId: string; size: number; sha256: string }
  /** Message / tool entry that owns the attachment (required to issue a plugin handle). */
  entryId?: string
  source?: 'uploads' | 'shared-files' | string
}

export function decodeBase64Bytes(base64: string): Uint8Array {
  const clean = base64.replace(/\s+/g, '')
  if (!clean) return new Uint8Array(0)
  if (typeof Buffer !== 'undefined') {
    return new Uint8Array(Buffer.from(clean, 'base64'))
  }
  const binary = atob(clean)
  const bytes = new Uint8Array(binary.length)
  for (let index = 0; index < binary.length; index += 1) {
    bytes[index] = binary.charCodeAt(index)
  }
  return bytes
}

export function encodeBase64Bytes(bytes: Uint8Array): string {
  if (typeof Buffer !== 'undefined') {
    return Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength).toString('base64')
  }
  let binary = ''
  const chunk = 0x8000
  for (let index = 0; index < bytes.length; index += chunk) {
    binary += String.fromCharCode(...bytes.subarray(index, index + chunk))
  }
  return btoa(binary)
}

export function isTextTab(file: PreviewFile): boolean {
  return file.kind === 'document' || /\.(tsv|csv)$/i.test(file.name)
}

/** The chat attachment types that open straight into the right-hand preview and annotation view. */
export function isPreviewableName(name: string): boolean {
  return /\.(pdf|docx|html|htm|md|markdown|txt|csv|tsv|xlsx|xls)$/i.test(name)
}

/** A Word document the preview renders as white-paper pages via docx-preview. */
export function isDocxName(name: string): boolean {
  return /\.docx$/i.test(name)
}

/** CSV/TSV with quoted cells, doubled quotes and CRLF; blank lines are dropped. */
export function parseDelimited(text: string, delimiter: string): string[][] {
  const rows: string[][] = []
  let row: string[] = []
  let cell = ''
  let quoted = false
  for (let index = 0; index < text.length; index += 1) {
    const char = text[index]
    if (quoted) {
      if (char === '"' && text[index + 1] === '"') {
        cell += '"'
        index += 1
      } else if (char === '"') {
        quoted = false
      } else {
        cell += char
      }
    } else if (char === '"' && cell.length === 0) {
      quoted = true
    } else if (char === delimiter) {
      row.push(cell)
      cell = ''
    } else if (char === '\n' || char === '\r') {
      if (char === '\r' && text[index + 1] === '\n') index += 1
      row.push(cell)
      if (row.some((value) => value.length > 0)) rows.push(row)
      row = []
      cell = ''
    } else {
      cell += char
    }
  }
  row.push(cell)
  if (row.some((value) => value.length > 0)) rows.push(row)
  return rows
}
