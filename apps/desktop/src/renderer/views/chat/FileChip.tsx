import type { DragEvent } from 'react'
import './file-chip.css'

export type FileChipKind = 'pdf' | 'docx' | 'sheet' | 'image' | 'document' | 'code' | 'html'

export interface FileChipTarget {
  relativePath: string
  name: string
  kind: FileChipKind | string
  size?: number
  line?: number
  paragraph?: number
  page?: number
  sheet?: string
}

export interface FileChipProps {
  file: FileChipTarget
  onOpen?: (file: FileChipTarget) => void
  onDragStart?: (file: FileChipTarget, event: DragEvent<HTMLButtonElement>) => void
  draggable?: boolean
  title?: string
  className?: string
}

function normalizeChipKind(kind: string): FileChipKind {
  if (kind === 'pdf' || kind === 'docx' || kind === 'sheet' || kind === 'image' || kind === 'code' || kind === 'html') {
    return kind
  }
  return 'document'
}

function formatAnchor(file: FileChipTarget): string | null {
  if (typeof file.line === 'number' && file.line > 0) return `:L${file.line}`
  if (typeof file.paragraph === 'number' && file.paragraph > 0) return `#P${file.paragraph}`
  if (typeof file.page === 'number' && file.page > 0) return `P.${file.page}`
  if (file.sheet) return file.sheet
  return null
}

function KindGlyph({ kind }: { kind: FileChipKind }) {
  switch (kind) {
    case 'image':
      return (
        <svg viewBox="0 0 16 16" width="11" height="11" fill="none" aria-hidden="true">
          <rect x="2" y="3" width="12" height="10" rx="1.8" stroke="currentColor" strokeWidth="1.4" />
          <circle cx="5.5" cy="6.2" r="1" fill="currentColor" />
          <path d="M3.5 11.5L6.8 8.3L9.2 10.6L11 9L13 11.5" stroke="currentColor" strokeWidth="1.3" strokeLinecap="round" strokeLinejoin="round" />
        </svg>
      )
    case 'sheet':
      return (
        <svg viewBox="0 0 16 16" width="11" height="11" fill="none" aria-hidden="true">
          <rect x="2.5" y="2.5" width="11" height="11" rx="1.5" stroke="currentColor" strokeWidth="1.4" />
          <path d="M2.5 6.2H13.5M2.5 9.8H13.5M6.5 6.2V13.5" stroke="currentColor" strokeWidth="1.3" />
        </svg>
      )
    case 'code':
    case 'html':
      return (
        <svg viewBox="0 0 16 16" width="11" height="11" fill="none" aria-hidden="true">
          <path d="M5.5 4.8L2.5 8L5.5 11.2M10.5 4.8L13.5 8L10.5 11.2M8.8 3.5L7.2 12.5" stroke="currentColor" strokeWidth="1.4" strokeLinecap="round" strokeLinejoin="round" />
        </svg>
      )
    case 'pdf':
    case 'docx':
    case 'document':
    default:
      return (
        <svg viewBox="0 0 16 16" width="11" height="11" fill="none" aria-hidden="true">
          <path d="M4 2.5H9.5L12.5 5.5V13.5H4V2.5Z" stroke="currentColor" strokeWidth="1.4" strokeLinejoin="round" />
          <path d="M9.2 2.5V5.8H12.5M6 8.5H10M6 10.8H9" stroke="currentColor" strokeWidth="1.3" strokeLinecap="round" />
        </svg>
      )
  }
}

/**
 * Codex-style inline rounded pill chip for verified workspace file references.
 */
export function FileChip({ file, onOpen, onDragStart, draggable = false, title, className }: FileChipProps) {
  const kind = normalizeChipKind(file.kind)
  const anchor = formatAnchor(file)
  const classes = className ? `md-file-chip ${className}` : 'md-file-chip'

  return (
    <button
      type="button"
      className={classes}
      data-kind={kind}
      draggable={draggable || Boolean(onDragStart)}
      title={title ?? file.relativePath}
      onClick={() => onOpen?.(file)}
      onDragStart={onDragStart ? (event) => onDragStart(file, event) : undefined}
    >
      <span className="md-file-chip-badge" aria-hidden="true">
        <KindGlyph kind={kind} />
      </span>
      <span className="md-file-chip-name">{file.name}</span>
      {anchor ? <span className="md-file-chip-anchor">{anchor}</span> : null}
    </button>
  )
}
