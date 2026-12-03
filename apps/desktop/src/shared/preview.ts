/** A workspace file the host allows the desktop preview to open. */
export interface PreviewFile {
  name: string
  relativePath: string
  kind: 'document' | 'sheet' | 'pdf' | 'docx'
  size: number
}

export interface PreviewSheet {
  name: string
  rows: string[][]
  totalRows: number
  totalColumns: number
}

/** One paragraph or table of a `.docx`, in document order; `comments` are the ids it carries inline. */
export type PreviewDocxBlock =
  | { type: 'paragraph'; text: string; heading: boolean; comments: string[] }
  | { type: 'table'; rows: string[][]; comments: string[] }

/** A comment recorded in a `.docx`: shown under its inline mark and in the panel's comment list. */
export interface PreviewDocxComment {
  id: string
  author: string
  text: string
}

/** Host responses are deliberately small: text is UTF-8, PDF is base64, sheets are paged rows, a `.docx` is text. */
export type PreviewContent =
  | { relativePath: string; kind: 'document' | 'sheet'; content: string }
  | { relativePath: string; kind: 'sheet'; sheets: PreviewSheet[] }
  | { relativePath: string; kind: 'pdf'; encoding: 'base64'; data: string }
  | { relativePath: string; kind: 'docx'; blocks: PreviewDocxBlock[]; comments: PreviewDocxComment[] }

/** An anchor carried from a chat message into this preview. */
export type PreviewFocus =
  | { relativePath: string; line: number }
  | { relativePath: string; sheet: string; row: number; column: number }
  | { relativePath: string; page: number }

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

export function isTextTab(file: PreviewFile): boolean {
  return file.kind === 'document' || /\.(tsv|csv)$/i.test(file.name)
}

/** The chat attachment types that open straight into the right-hand preview and annotation view. */
export function isPreviewableName(name: string): boolean {
  return /\.(pdf|docx|md|markdown|txt|csv|tsv|xlsx|xls)$/i.test(name)
}

/** A Word document the preview reads as paragraphs, tables and comments (a zip, parsed in this window). */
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
