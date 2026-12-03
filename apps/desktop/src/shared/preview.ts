/** A workspace file the host allows the desktop preview to open. */
export interface PreviewFile {
  name: string
  relativePath: string
  kind: 'document' | 'sheet' | 'pdf'
  size: number
}

export interface PreviewSheet {
  name: string
  rows: string[][]
  totalRows: number
  totalColumns: number
}

/** Host responses are deliberately small: text is UTF-8, PDF is base64, sheets are paged rows. */
export type PreviewContent =
  | { relativePath: string; kind: 'document' | 'sheet'; content: string }
  | { relativePath: string; kind: 'sheet'; sheets: PreviewSheet[] }
  | { relativePath: string; kind: 'pdf'; encoding: 'base64'; data: string }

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
  /** Message / tool entry that owns the attachment (required to issue a plugin handle). */
  entryId?: string
  source?: 'uploads' | 'shared-files' | string
}

export function isTextTab(file: PreviewFile): boolean {
  return file.kind === 'document' || /\.(tsv|csv)$/i.test(file.name)
}

/** The chat attachment types that open straight into the right-hand preview and annotation view. */
export function isPreviewableName(name: string): boolean {
  return /\.(pdf|md|markdown|txt|csv|tsv|xlsx|xls)$/i.test(name)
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
