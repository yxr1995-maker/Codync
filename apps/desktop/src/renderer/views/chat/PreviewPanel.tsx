import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type CSSProperties } from 'react'
import { decodeBase64Bytes, isDocxName, isTextTab, parseDelimited, type AttachmentPreviewTarget, type PreviewContent, type PreviewFile, type PreviewFocus, type PreviewSheet } from '@shared/preview'
import {
  annotationLocation,
  type PreviewAnnotation,
  type PreviewAnnotationScreenshot,
  type PreviewPageAnchor,
} from '@shared/preview-annotations'
import { type SharedFile } from '@shared/models'
import { useTr } from '../../lib/use-language'
import { useStore } from '../../store/context'
import { addPendingReviewNotes } from './review-note-drafts'
import { DocxPreviewStage } from './DocxPreviewStage'
import { PdfPreviewCanvas } from './PdfPreviewCanvas'
import { PreviewToolbar, type PreviewZoomMode } from './PreviewToolbar'
import { SandboxedHtmlFrame } from './SandboxedHtmlFrame'
import { attachmentPreviewFromBytes, loadAttachmentPreview } from './attachment-preview'
import { canonicalAnnotationFileId } from './drag-out.ts'
import {
  cellRef,
  classifySheetCell,
  colLetter,
  isSpreadsheetFileName,
  sanitizePreviewError,
  serializeSheetToCsv,
  type SheetCellKind,
} from './file-preview-snippet'
import { attachmentKeyOf, emptyPreviewBodyState, initialPreviewFilesLoading, isUnknownMethodError, shownPreview, shownSheet } from './preview-panel'
import {
  computeCommentEditorPosition,
  isPreviewEscapeEvent,
  isPreviewSubmitShortcutEvent,
  upsertPreviewAnnotation,
  type RectBoxPx,
} from './preview-doc-utils'
import { clampZoom } from './preview-stage-utils'
import './preview-panel.css'

interface PreviewPanelProps {
  botId: string
  tabId?: string | null
  initialPath?: string | null
  focus?: PreviewFocus | null
  attachment?: AttachmentPreviewTarget | null
  onSelectFile?: (path: string) => void
  onClose?: () => void
}

interface PendingAnnotation {
  editingId?: string
  file: PreviewFile
  body: string
  anchor: PreviewAnnotation['anchor']
  anchorRect?: RectBoxPx
  screenshotPng?: PreviewAnnotationScreenshot
}

function toWireAnchor(anchor: PreviewAnnotation['anchor']): Record<string, unknown> {
  return { ...anchor }
}

function parsePersistedAnnotation(raw: Record<string, unknown>): PreviewAnnotation | null {
  const id = typeof raw.id === 'string' ? raw.id : ''
  const fileId = typeof raw.fileId === 'string' ? raw.fileId : ''
  const fileName = typeof raw.fileName === 'string' ? raw.fileName : fileId
  const relativePath = typeof raw.relativePath === 'string' ? raw.relativePath : fileName
  const body = typeof raw.body === 'string' ? raw.body : ''
  const anchor = raw.anchor && typeof raw.anchor === 'object' ? (raw.anchor as PreviewAnnotation['anchor']) : null
  if (!id || !fileId || !body || !anchor) return null
  return { id, fileId, fileName, relativePath, anchor, body }
}

/** Single-instance right-hand preview workbench: native stages, annotations, and chat draft reflow. */
export const PreviewPanel = memo(function PreviewPanel({
  botId,
  tabId = null,
  initialPath = null,
  focus = null,
  attachment = null,
  onSelectFile,
  onClose,
}: PreviewPanelProps) {
  const tr = useTr()
  const store = useStore()
  const panelRef = useRef<HTMLDivElement>(null)
  const sheetStageRef = useRef<HTMLDivElement>(null)
  const screenshotsRef = useRef(new Map<string, PreviewAnnotationScreenshot>())

  const [files, setFiles] = useState<PreviewFile[]>([])
  const [filesTruncated, setFilesTruncated] = useState(false)
  const [filesLoading, setFilesLoading] = useState(() => initialPreviewFilesLoading({ attachment, initialPath }))
  const [activePath, setActivePath] = useState<string | null>(initialPath)
  const [content, setContent] = useState<PreviewContent | null>(null)
  const [sheetIndex, setSheetIndex] = useState(0)
  const [selectedCell, setSelectedCell] = useState<{ row: number; column: number }>({ row: 1, column: 0 })
  const [sheetFitScale, setSheetFitScale] = useState(1)
  const [error, setError] = useState('')
  const [reloadNonce, setReloadNonce] = useState(0)
  const [pending, setPending] = useState<PendingAnnotation | null>(null)
  const [annotations, setAnnotations] = useState<PreviewAnnotation[]>([])
  const [collapsed, setCollapsed] = useState(false)
  const [focused, setFocused] = useState<PreviewFocus | null>(focus)
  const [notice, setNotice] = useState('')

  /** Unified stage toolbar states for PDF / DOCX / Spreadsheet */
  const [zoomMode, setZoomMode] = useState<PreviewZoomMode>('fit')
  const [zoomPercent, setZoomPercent] = useState(1)
  const [searchQuery, setSearchQuery] = useState('')
  const [searchMatchIndex, setSearchMatchIndex] = useState(0)
  const [searchMatchCount, setSearchMatchCount] = useState(0)
  const [selectionMode] = useState<'select' | 'area'>('select')
  const [pageCount, setPageCount] = useState(0)
  const [currentPage, setCurrentPage] = useState(1)
  const [docxCommentsOpen, setDocxCommentsOpen] = useState(false)
  const [jumpTarget, setJumpTarget] = useState<{ page: number; nonce: number } | null>(null)
  const [panelBox, setPanelBox] = useState<RectBoxPx>({ left: 0, top: 0, right: 560, bottom: 720 })

  /** Read for one attachment, tagged with that attachment's key: a previous file never shows under a new one. */
  const [attachmentContent, setAttachmentContent] = useState<{ key: string; content: PreviewContent } | null>(null)

  const shownTarget = attachment
  const attachmentKey = attachmentKeyOf(shownTarget)

  useEffect(() => {
    if (!attachment) return
    setActivePath(null)
    setContent(null)
  }, [attachment])

  useEffect(() => {
    if (!initialPath) return
    setFocused(null)
    setActivePath(initialPath)
  }, [initialPath])

  useEffect(() => {
    if (!focus) return
    setFocused(focus)
    setActivePath(focus.relativePath)
    if ('sheet' in focus) {
      setError('')
      setSelectedCell({ row: Math.max(1, focus.row), column: Math.max(0, focus.column - 1) })
    }
  }, [focus])

  // Load workspace previewable files only when preview opens without a specific attachment or initial path.
  useEffect(() => {
    if (shownTarget || activePath) {
      setFilesLoading(false)
      return
    }
    let alive = true
    setFiles([])
    setFilesTruncated(false)
    setFilesLoading(true)
    store.ready().then((client) => client.previewFiles(botId)).then((result) => {
      if (!alive) return
      setFiles(result.files)
      setFilesTruncated(Boolean(result.truncated))
      setError('')
      if (!tabId) setActivePath((current) => current ?? result.files[0]?.relativePath ?? null)
    }).catch((reason: unknown) => {
      if (!alive) return
      setFiles([])
      setFilesTruncated(false)
      if (!isUnknownMethodError(reason)) {
        setError(String(reason))
        return
      }
      setError('')
      setActivePath(null)
      setContent(null)
    }).finally(() => {
      if (alive) setFilesLoading(false)
    })
    return () => { alive = false }
  }, [shownTarget, activePath, botId, store, reloadNonce, tabId])

  useEffect(() => {
    if (shownTarget) return
    if (!activePath) {
      setContent(null)
      setError('')
      return
    }
    let alive = true
    setError('')
    setPending(null)
    setSheetIndex(0)
    setSelectedCell({ row: 1, column: 0 })
    setSearchQuery('')
    setSearchMatchIndex(0)
    setSearchMatchCount(0)
    setPageCount(0)
    setCurrentPage(1)
    setDocxCommentsOpen(false)
    setJumpTarget(null)
    store.ready().then((client) => client.previewRead(botId, activePath)).then((result) => {
      if (alive) setContent(result)
    }).catch((reason: unknown) => {
      if (!alive) return
      if (!isUnknownMethodError(reason)) {
        setError(String(reason))
        return
      }
      setError('')
      setActivePath(null)
      setContent(null)
    })
    return () => { alive = false }
  }, [shownTarget, activePath, botId, store, reloadNonce])

  useEffect(() => {
    if (!shownTarget) {
      setAttachmentContent(null)
      return
    }
    let alive = true
    const target = shownTarget
    const key = attachmentKey
    setError('')
    setPending(null)
    setDocxCommentsOpen(false)
    setJumpTarget(null)
    setSheetIndex(0)
    setSelectedCell({ row: 1, column: 0 })
    setSearchQuery('')
    setSearchMatchIndex(0)
    setSearchMatchCount(0)
    setPageCount(0)
    setCurrentPage(1)
    const bytes = async () => {
      if (!target.shared) return store.attachmentData(target.uploadId, target.botId)
      const file: SharedFile = { id: target.uploadId, name: target.name, size: target.shared.size, sha256: target.shared.sha256 }
      return store.sharedFileData(file, target.shared.entryId)
    }
    const bytesPreview = async () => {
      const data = await bytes()
      if (!data) throw new Error('Could not read this attachment from its computer.')
      return attachmentPreviewFromBytes(target.name, data)
    }
    void (async () => {
      if (target.shared && /\.xls$/i.test(target.name)) {
        const client = await store.ready()
        try {
          return await client.previewAttachment(target.botId, target.uploadId, target.taskId, target.shared.entryId)
        } catch {
          return bytesPreview()
        }
      }
      if (target.shared || isDocxName(target.name)) return bytesPreview()
      const client = await store.ready()
      return loadAttachmentPreview(
        target.name,
        () => client.previewAttachment(target.botId, target.uploadId, target.taskId),
        bytes,
      )
    })().then((result) => {
      if (alive) setAttachmentContent({ key, content: result })
    }).catch((reason: unknown) => {
      if (alive) setError(String(reason))
    })
    return () => { alive = false }
  }, [shownTarget, attachmentKey, store, reloadNonce])

  const workspaceFile = useMemo(
    () => files.find((file) => file.relativePath === activePath) ?? (
      activePath
        ? {
            name: activePath.split('/').at(-1) ?? activePath,
            relativePath: activePath,
            kind: (/\.pdf$/i.test(activePath)
              ? 'pdf'
              : /\.docx$/i.test(activePath)
                ? 'docx'
                : /\.(html|htm)$/i.test(activePath)
                  ? 'html'
                  : /\.(xlsx|xls|csv|tsv)$/i.test(activePath)
                    ? 'sheet'
                    : 'document') as PreviewFile['kind'],
            size: 0,
          }
        : undefined
    ),
    [activePath, files],
  )

  const shown = shownPreview(shownTarget, attachmentKey, attachmentContent, content)
  const shownFile: PreviewFile | undefined = shownTarget
    ? (shown ? { name: shownTarget.name, relativePath: shownTarget.name, kind: shown.kind, size: 0 } : undefined)
    : workspaceFile

  const activeFileId = useMemo(
    () => (shownFile ? canonicalAnnotationFileId(shownTarget ? attachmentKey : shownFile.relativePath) : ''),
    [shownFile, shownTarget, attachmentKey],
  )

  // Hydrate persisted annotations for the active file from host KV (`chat.annotations.list`).
  useEffect(() => {
    if (!activeFileId) return
    let alive = true
    store.ready()
      .then((client) => client.chatAnnotationsList(botId, activeFileId))
      .then((res) => {
        if (!alive) return
        const loaded = (res.annotations ?? [])
          .map(parsePersistedAnnotation)
          .filter((item): item is PreviewAnnotation => item !== null)
          .map((item) => {
            const shot = screenshotsRef.current.get(item.id)
            return shot ? { ...item, screenshotPng: shot } : item
          })
        setAnnotations((prev) => {
          const others = prev.filter((item) => item.fileId !== activeFileId && item.relativePath !== shownFile?.relativePath)
          return [...others, ...loaded]
        })
      })
      .catch((reason: unknown) => {
        if (!isUnknownMethodError(reason)) console.warn('[preview] chat.annotations.list failed', reason)
      })
    return () => { alive = false }
  }, [activeFileId, botId, shownFile?.relativePath, store])

  const openFile = useCallback((path: string) => {
    if (tabId && onSelectFile) onSelectFile(path)
    else setActivePath(path)
  }, [tabId, onSelectFile])

  useEffect(() => {
    if (!focused || focused.relativePath !== activePath) return
    let target: Element | null = null
    if ('line' in focused) {
      target = panelRef.current?.querySelector(`[data-preview-line="${focused.line}"]`) ?? null
    } else if ('sheet' in focused) {
      const index = ('sheets' in (shown ?? {}) ? (shown as { sheets?: PreviewSheet[] }).sheets ?? [] : [])
        .findIndex((sheet) => sheet.name === focused.sheet)
      if (index >= 0 && index !== sheetIndex) {
        setSheetIndex(index)
        return
      }
      setSelectedCell({ row: Math.max(1, focused.row), column: Math.max(0, focused.column - 1) })
      target = panelRef.current?.querySelector(`[data-preview-cell="${focused.row}-${focused.column}"]`) ?? null
    } else {
      return
    }
    if (!target) return
    target.scrollIntoView({ block: 'center' })
    setFocused(null)
  }, [activePath, shown, focused, sheetIndex])

  const isSpreadsheet = Boolean(
    shownFile && (
      shownFile.kind === 'sheet'
      || shown?.kind === 'sheet'
      || isSpreadsheetFileName(shownFile.name)
    ),
  )

  const sheetList: PreviewSheet[] = useMemo(() => {
    if (!isSpreadsheet || !shownFile) return []
    if (shown?.kind === 'sheet' && 'sheets' in shown) {
      return shown.sheets.length
        ? shown.sheets
        : [{ name: shownFile.name, rows: [], totalRows: 0, totalColumns: 0 }]
    }
    if (shown && 'content' in shown) {
      const rows = parseDelimited(shown.content, shownFile.name.toLowerCase().endsWith('.tsv') ? '\t' : ',')
      return [{
        name: shownFile.name.replace(/\.(csv|tsv)$/i, '') || 'Sheet1',
        rows,
        totalRows: rows.length,
        totalColumns: Math.max(...rows.map((r) => r.length), 0),
      }]
    }
    return []
  }, [isSpreadsheet, shown, shownFile])

  const activeSheetIndex = sheetList.length ? Math.min(sheetIndex, sheetList.length - 1) : 0
  const activeSheet = shownSheet(sheetList, activeSheetIndex)
  const activeSheetRows = activeSheet?.rows ?? []
  const activeSheetCols = useMemo(
    () => Math.max(activeSheet?.totalColumns ?? 0, ...activeSheetRows.map((row) => row.length), 0),
    [activeSheet?.totalColumns, activeSheetRows],
  )

  // Fit-width computation for spreadsheets when zoomMode === 'fit'.
  useEffect(() => {
    const el = sheetStageRef.current
    if (!el || !isSpreadsheet || activeSheetCols <= 0) return
    const updateFit = () => {
      const naturalWidth = 44 + activeSheetCols * 88
      const usable = Math.max(180, el.clientWidth - 2)
      const next = naturalWidth > usable ? clampZoom(usable / naturalWidth) : 1
      setSheetFitScale(next)
      if (zoomMode === 'fit') setZoomPercent(next)
    }
    updateFit()
    const observer = new ResizeObserver(updateFit)
    observer.observe(el)
    return () => observer.disconnect()
  }, [isSpreadsheet, activeSheetCols, zoomMode])

  const sheetSearchHits = useMemo(() => {
    const q = searchQuery.trim().toLowerCase()
    if (!isSpreadsheet || !q) return [] as { row: number; column: number }[]
    const hits: { row: number; column: number }[] = []
    for (let r = 0; r < activeSheetRows.length; r += 1) {
      const row = activeSheetRows[r] ?? []
      for (let c = 0; c < activeSheetCols; c += 1) {
        const val = row[c] ?? ''
        if (val.toLowerCase().includes(q)) hits.push({ row: r + 1, column: c })
      }
    }
    return hits
  }, [isSpreadsheet, searchQuery, activeSheetRows, activeSheetCols])

  useEffect(() => {
    if (!isSpreadsheet) return
    setSearchMatchCount(sheetSearchHits.length)
    setSearchMatchIndex((idx) => (sheetSearchHits.length > 0 ? Math.min(idx, sheetSearchHits.length - 1) : 0))
  }, [isSpreadsheet, sheetSearchHits])

  useEffect(() => {
    if (!isSpreadsheet || !sheetSearchHits.length) return
    const hit = sheetSearchHits[Math.min(searchMatchIndex, sheetSearchHits.length - 1)]
    if (!hit) return
    setSelectedCell({ row: hit.row, column: hit.column })
    const el = panelRef.current?.querySelector(`[data-preview-cell="${hit.row}-${hit.column + 1}"]`)
    el?.scrollIntoView({ block: 'center', inline: 'center' })
  }, [isSpreadsheet, sheetSearchHits, searchMatchIndex])

  useLayoutEffect(() => {
    const el = panelRef.current
    if (!el) return
    const sync = () => {
      const r = el.getBoundingClientRect()
      if (r.width > 0 && r.height > 0) {
        setPanelBox({ left: r.left, top: r.top, right: r.right, bottom: r.bottom })
      }
    }
    sync()
    if (typeof ResizeObserver === 'undefined') return
    const ro = new ResizeObserver(sync)
    ro.observe(el)
    return () => ro.disconnect()
  }, [pending])

  useEffect(() => {
    if (!pending) return
    const onKeyDown = (event: KeyboardEvent) => {
      if (isPreviewEscapeEvent(event)) {
        event.preventDefault()
        setPending(null)
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [pending])

  const saveAnnotation = useCallback(() => {
    if (!pending?.body.trim()) return
    setNotice('')
    const existing = pending.editingId
      ? annotations.find((item) => item.id === pending.editingId)
      : undefined
    const id = pending.editingId ?? crypto.randomUUID()
    const fileId = existing?.fileId ?? canonicalAnnotationFileId(shownTarget ? attachmentKey : pending.file.relativePath)
    const body = pending.body.trim()
    const shot = pending.screenshotPng ?? existing?.screenshotPng ?? screenshotsRef.current.get(id)
    const note: PreviewAnnotation = {
      id,
      fileId,
      fileName: pending.file.name,
      relativePath: pending.file.relativePath,
      anchor: pending.anchor,
      body,
      ...(shot ? { screenshotPng: shot } : {}),
    }
    if (shot) {
      screenshotsRef.current.set(id, shot)
    }
    setAnnotations((current) => upsertPreviewAnnotation(current, note))
    setPending(null)
    void store.ready()
      .then((client) => client.chatAnnotationsSave(botId, {
        fileId,
        id,
        fileName: note.fileName,
        relativePath: note.relativePath,
        anchor: toWireAnchor(note.anchor),
        body,
      }))
      .catch(() => undefined)
  }, [annotations, attachmentKey, botId, pending, shownTarget, store])

  const deleteAnnotation = useCallback((note: PreviewAnnotation) => {
    screenshotsRef.current.delete(note.id)
    setAnnotations((current) => current.filter((item) => item.id !== note.id))
    void store.ready()
      .then((client) => client.chatAnnotationsDelete(botId, note.fileId, note.id))
      .catch(() => undefined)
  }, [botId, store])

  const clearAnnotations = useCallback(() => {
    const toDelete = [...annotations]
    screenshotsRef.current.clear()
    setAnnotations([])
    void store.ready()
      .then(async (client) => {
        await Promise.allSettled(
          toDelete.map((note) => client.chatAnnotationsDelete(botId, note.fileId, note.id)),
        )
      })
      .catch(() => undefined)
  }, [annotations, botId, store])

  const sendToChat = useCallback(() => {
    if (!annotations.length) return
    const withShots = annotations.map((note) => {
      const shot = note.screenshotPng ?? screenshotsRef.current.get(note.id)
      return shot ? { ...note, screenshotPng: shot } : note
    })
    addPendingReviewNotes(botId, withShots)
    const flushed = [...annotations]
    screenshotsRef.current.clear()
    setAnnotations([])
    setNotice(tr('{count} review notes ready to send').replace('{count}', String(withShots.length)))
    void store.ready()
      .then(async (client) => {
        await Promise.allSettled(
          flushed.map((note) => client.chatAnnotationsDelete(botId, note.fileId, note.id)),
        )
      })
      .catch(() => undefined)
  }, [annotations, botId, store, tr])

  const openEditAnnotation = useCallback((note: PreviewAnnotation, anchorRect?: RectBoxPx) => {
    const targetFile: PreviewFile = shownFile ?? {
      name: note.fileName,
      relativePath: note.relativePath,
      kind: /.(pdf)$/i.test(note.fileName) ? 'pdf' : /.(docx)$/i.test(note.fileName) ? 'docx' : 'document',
      size: 0,
    }
    if ('page' in note.anchor) {
      setJumpTarget((prev) => ({ page: (note.anchor as PreviewPageAnchor).page, nonce: (prev?.nonce ?? 0) + 1 }))
    }
    const shot = note.screenshotPng ?? screenshotsRef.current.get(note.id)
    setPending({
      editingId: note.id,
      file: targetFile,
      body: note.body,
      anchor: note.anchor,
      ...(anchorRect ? { anchorRect } : {}),
      ...(shot ? { screenshotPng: shot } : {}),
    })
  }, [shownFile])

  const handleDownload = useCallback(() => {
    if (!shownFile) return
    let blob: Blob | null = null
    let downloadName = shownFile.name
    if (shown?.kind === 'pdf') {
      const bytes = decodeBase64Bytes(shown.data)
      blob = new Blob([bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer], { type: 'application/pdf' })
    } else if (shown?.kind === 'docx') {
      const bytes = decodeBase64Bytes(shown.data)
      blob = new Blob([bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer], { type: 'application/vnd.openxmlformats-officedocument.wordprocessingml.document' })
    } else if (shown && 'content' in shown) {
      blob = new Blob([shown.content], { type: shown.kind === 'html' ? 'text/html;charset=utf-8' : 'text/plain;charset=utf-8' })
    } else if (shown?.kind === 'sheet' && 'sheets' in shown) {
      const csv = serializeSheetToCsv(activeSheet?.rows ?? [])
      blob = new Blob([csv], { type: 'text/csv;charset=utf-8' })
      if (/\.(xlsx|xls)$/i.test(downloadName)) downloadName = downloadName.replace(/\.(xlsx|xls)$/i, '.csv')
    }
    if (!blob) return
    const url = URL.createObjectURL(blob)
    const link = document.createElement('a')
    link.href = url
    link.download = downloadName
    document.body.appendChild(link)
    link.click()
    link.remove()
    setTimeout(() => URL.revokeObjectURL(url), 1000)
  }, [shown, shownFile, activeSheet?.rows])

  const fileAnnotations = useMemo(
    () => annotations.filter((note) => note.fileId === activeFileId || note.relativePath === shownFile?.relativePath),
    [activeFileId, annotations, shownFile?.relativePath],
  )

  const handleLocate = useCallback(() => {
    if (isSpreadsheet) {
      const selector = `[data-preview-cell="${selectedCell.row}-${selectedCell.column + 1}"]`
      const el = panelRef.current?.querySelector(selector) ?? panelRef.current?.querySelector('[data-preview-cell="1-1"]')
      el?.scrollIntoView({ block: 'center', inline: 'center', behavior: 'smooth' })
      return
    }
    const pages = panelRef.current?.querySelectorAll('.pdf-page-frame, section.codync-docx')
    const target = pages?.[Math.max(0, currentPage - 1)]
    target?.scrollIntoView({ block: 'start', behavior: 'smooth' })
  }, [isSpreadsheet, selectedCell.row, selectedCell.column, currentPage])

  const renderDocument = () => {
    if (shown?.kind !== 'document') return null
    const excerpt = shown.content.slice(0, 80)
    const rows = shown.content.split('\n')
    return (
      <div className="preview-card">
        <div className="preview-stage-meta-bar">
          <span>{tr('{count} lines · {bytes} bytes').replace('{count}', String(rows.length)).replace('{bytes}', String(shown.content.length))}</span>
        </div>
        <div className="preview-document">
          {rows.map((line, index) => {
            const lineNumber = index + 1
            const notes = fileAnnotations.filter((note) => 'line' in note.anchor && note.anchor.line === lineNumber)
            return (
              <button
                key={lineNumber}
                type="button"
                data-preview-line={lineNumber}
                className={`preview-line ${notes.length ? 'annotated' : ''}`}
                onClick={() => setPending({
                  file: shownFile!,
                  body: '',
                  anchor: { line: lineNumber, excerpt: line.slice(0, 80) || excerpt },
                })}
              >
                <span className="preview-line-number">{lineNumber}</span>
                <span className="preview-line-text">{line || '\u00a0'}</span>
                {notes.length ? <span className="preview-line-dot">{notes.length}</span> : null}
              </button>
            )
          })}
        </div>
      </div>
    )
  }

  const renderSheet = () => {
    if (!shownFile || !activeSheet) return null
    const rows = activeSheet.rows
    const sheetName = activeSheet.name
    const header = rows[0] ?? []
    const colCount = activeSheetCols
    const selectedValue = rows[selectedCell.row - 1]?.[selectedCell.column] ?? ''
    const sheetScale = zoomMode === 'fit' ? sheetFitScale : zoomPercent
    const activeSearchHit = sheetSearchHits[searchMatchIndex]

    return (
      <div
        ref={sheetStageRef}
        className="preview-sheet-stage"
        style={{ '--sheet-scale': String(sheetScale) } as CSSProperties}
      >
        <div className="preview-sheet-tabs" role="tablist" aria-label="Sheets">
          {sheetList.map((item, index) => (
            <button
              key={`${item.name}-${index}`}
              type="button"
              role="tab"
              aria-selected={index === activeSheetIndex}
              className={index === activeSheetIndex ? 'active' : ''}
              onClick={() => {
                setSheetIndex(index)
                setSelectedCell({ row: 1, column: 0 })
                setSearchMatchIndex(0)
              }}
            >
              {item.name}
            </button>
          ))}
        </div>

        <div className="preview-formula-bar">
          <span className="preview-cell-ref" data-testid="preview-cell-ref">
            {cellRef(selectedCell.column, selectedCell.row)}
          </span>
          <span className="preview-formula-value" title={selectedValue}>
            {selectedValue || '\u00a0'}
          </span>
          <span className="preview-sheet-dims">
            {`${activeSheet.totalRows || rows.length} × ${activeSheet.totalColumns || colCount}`}
          </span>
        </div>

        <div className="preview-table-wrap">
          {rows.length === 0 ? (
            <div className="preview-sheet-empty">No data in this sheet</div>
          ) : (
            <table className="preview-table preview-sheet-grid" role="grid" aria-label={shownFile.name}>
              <thead>
                <tr>
                  <th className="preview-sheet-corner" aria-hidden="true" />
                  {Array.from({ length: colCount }, (_, colIndex) => (
                    <th key={colIndex} scope="col" className="preview-sheet-col">
                      {colLetter(colIndex)}
                    </th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {rows.map((row, rowIndex) => (
                  <tr key={rowIndex}>
                    <th scope="row" className="preview-sheet-rownum">{rowIndex + 1}</th>
                    {Array.from({ length: colCount }, (_, columnIndex) => {
                      const value = row[columnIndex] ?? ''
                      const cellKind: SheetCellKind = classifySheetCell(value)
                      const isSelected = selectedCell.row === rowIndex + 1 && selectedCell.column === columnIndex
                      const annotated = fileAnnotations.some((note) =>
                        'sheet' in note.anchor
                        && note.anchor.sheet === sheetName
                        && note.anchor.row === rowIndex + 1
                        && note.anchor.column === columnIndex + 1,
                      )
                      const isSearchHit = Boolean(
                        searchQuery.trim() && value.toLowerCase().includes(searchQuery.trim().toLowerCase()),
                      )
                      const isActiveSearchHit = Boolean(
                        activeSearchHit
                        && activeSearchHit.row === rowIndex + 1
                        && activeSearchHit.column === columnIndex,
                      )
                      const classes = [
                        rowIndex === 0 ? 'header' : '',
                        isSelected ? 'selected' : '',
                        annotated ? 'annotated' : '',
                        isSearchHit ? 'search-hit' : '',
                        isActiveSearchHit ? 'search-hit-active' : '',
                        `cell-${cellKind}`,
                      ].filter(Boolean).join(' ')
                      return (
                        <td key={columnIndex} className={classes}>
                          <button
                            type="button"
                            data-preview-cell={`${rowIndex + 1}-${columnIndex + 1}`}
                            className="preview-cell"
                            onClick={() => {
                              setSelectedCell({ row: rowIndex + 1, column: columnIndex })
                              setPending({
                                file: shownFile,
                                body: '',
                                anchor: {
                                  sheet: sheetName,
                                  row: rowIndex + 1,
                                  column: columnIndex + 1,
                                  header: header[columnIndex] ?? cellRef(columnIndex, 1),
                                  value,
                                },
                              })
                            }}
                          >
                            {value}
                          </button>
                        </td>
                      )
                    })}
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </div>
      </div>
    )
  }

  const focusAnchor: PreviewPageAnchor | null = focused && 'page' in focused && focused.relativePath === shownFile?.relativePath && focused.selectionRectsPt?.length
    ? {
        page: focused.page,
        excerpt: '',
        selectionRectsPt: focused.selectionRectsPt,
        ...(focused.pageWidthPt ? { pageWidthPt: focused.pageWidthPt } : {}),
        ...(focused.pageHeightPt ? { pageHeightPt: focused.pageHeightPt } : {}),
      }
    : null
  const activeDraftAnchor: PreviewPageAnchor | null =
    pending && 'page' in pending.anchor ? pending.anchor : focusAnchor

  const activeFocusPage = jumpTarget?.page
    ?? (focused && 'page' in focused && focused.relativePath === activePath ? focused.page : null)

  const renderDocx = () => {
    if (shown?.kind !== 'docx' || !shownFile) return null
    return (
      <div className="preview-stage-host">
        <DocxPreviewStage
          relativePath={shown.relativePath}
          dataBase64={shown.data}
          comments={shown.comments}
          commentsOpen={docxCommentsOpen}
          onToggleComments={() => setDocxCommentsOpen((open) => !open)}
          annotations={fileAnnotations}
          activeDraftAnchor={activeDraftAnchor}
          focusPage={activeFocusPage}
          zoomMode={zoomMode}
          zoomPercent={zoomPercent}
          onZoomPercentChange={setZoomPercent}
          searchQuery={searchQuery}
          activeMatchIndex={searchMatchIndex}
          onSearchStatsChange={(count) => {
            setSearchMatchCount(count)
            setSearchMatchIndex((idx) => (count > 0 ? Math.min(idx, count - 1) : 0))
          }}
          onPageCountChange={setPageCount}
          onCurrentPageChange={setCurrentPage}
          onAnnotateAnchor={(anchor, anchorRect) => setPending({
            file: shownFile,
            body: '',
            anchor,
            ...(anchorRect ? { anchorRect } : {}),
          })}
          onEditAnnotation={(note, anchorRect) => openEditAnnotation(note, anchorRect)}
        />
      </div>
    )
  }

  const renderPdf = () => {
    if (shown?.kind !== 'pdf' || !shownFile) return null
    return (
      <div className="preview-stage-host">
        <PdfPreviewCanvas
          relativePath={shown.relativePath}
          dataBase64={shown.data}
          annotations={fileAnnotations}
          activeDraftAnchor={activeDraftAnchor}
          zoomMode={zoomMode}
          zoomPercent={zoomPercent}
          onZoomPercentChange={setZoomPercent}
          selectionMode={selectionMode}
          focusPage={activeFocusPage}
          searchQuery={searchQuery}
          activeMatchIndex={searchMatchIndex}
          onSearchStatsChange={(count) => {
            setSearchMatchCount(count)
            setSearchMatchIndex((idx) => (count > 0 ? Math.min(idx, count - 1) : 0))
          }}
          onPageCountChange={setPageCount}
          onCurrentPageChange={setCurrentPage}
          onAnnotateAnchor={(anchor, screenshotPng, anchorRect) => setPending({
            file: shownFile,
            body: '',
            anchor,
            ...(screenshotPng ? { screenshotPng } : {}),
            ...(anchorRect ? { anchorRect } : {}),
          })}
          onEditAnnotation={(note, anchorRect) => openEditAnnotation(note, anchorRect)}
        />
      </div>
    )
  }

  const renderHtml = () => {
    const htmlContent = shown?.kind === 'html' ? shown.content : null
    if (!htmlContent || !shownFile) return null
    return (
      <div className="preview-stage-host preview-html-host">
        <SandboxedHtmlFrame html={htmlContent} title={shownFile.name} />
      </div>
    )
  }

  const pendingLocation = pending ? annotationLocation({
    id: '',
    body: '',
    fileId: pending.file.relativePath,
    fileName: pending.file.name,
    relativePath: pending.file.relativePath,
    anchor: pending.anchor,
  }) : ''

  const editorPos = computeCommentEditorPosition({
    anchorRect: pending?.anchorRect,
    containerRect: panelBox,
  })

  const isPagedStage = shown?.kind === 'pdf' || shown?.kind === 'docx'
  const hasStageToolbar = isPagedStage || isSpreadsheet
  const pickingFile = Boolean(tabId && !shownTarget && !shownFile)
  const emptyBody = emptyPreviewBodyState({
    hasTarget: Boolean(shownTarget),
    hasFile: Boolean(shownFile),
    error,
    loading: filesLoading,
    canPickFile: Boolean(tabId && onSelectFile),
    fileCount: files.length,
  })
  const toolbarFilename = shownFile?.name ?? shownTarget?.name ?? tr('Preview and annotate')
  const sheetStatusChip = isSpreadsheet && sheetList.length > 0
    ? (sheetList.length > 1
        ? `${sheetList.length} sheets`
        : `${activeSheet?.totalRows ?? activeSheetRows.length} rows`)
    : undefined

  return (
    <div ref={panelRef} className="preview-panel" tabIndex={-1}>
      {pickingFile ? null : <PreviewToolbar
        filename={toolbarFilename}
        statusChip={sheetStatusChip}
        pageCount={isPagedStage ? pageCount : undefined}
        currentPage={isPagedStage ? currentPage : undefined}
        zoomMode={hasStageToolbar ? zoomMode : undefined}
        zoomPercent={hasStageToolbar ? zoomPercent : undefined}
        onZoomModeChange={hasStageToolbar ? setZoomMode : undefined}
        onZoomPercentChange={hasStageToolbar ? setZoomPercent : undefined}
        onLocate={hasStageToolbar ? handleLocate : undefined}
        searchQuery={hasStageToolbar ? searchQuery : undefined}
        onSearchQueryChange={hasStageToolbar ? (q) => {
          setSearchQuery(q)
          setSearchMatchIndex(0)
        } : undefined}
        searchMatchIndex={hasStageToolbar ? searchMatchIndex : undefined}
        searchMatchCount={hasStageToolbar ? searchMatchCount : undefined}
        onSearchStep={hasStageToolbar ? (delta) => {
          if (searchMatchCount <= 0) return
          setSearchMatchIndex((idx) => (idx + delta + searchMatchCount) % searchMatchCount)
        } : undefined}
        onDownload={shown ? handleDownload : undefined}
        onClose={onClose}
      />}

      {error ? (
        <div className="preview-error-strip" role="alert">
          <span className="preview-error-text">{sanitizePreviewError(error)}</span>
          <button
            type="button"
            className="preview-error-retry"
            onClick={() => {
              setError('')
              setReloadNonce((n) => n + 1)
            }}
          >
            {tr('Retry')}
          </button>
        </div>
      ) : null}

      <div className={`preview-scroll ${isPagedStage || isSpreadsheet || shownFile?.kind === 'html' ? 'preview-scroll-stage' : ''}`}>
        {emptyBody === 'picker' && onSelectFile ? (
          <div className="preview-file-picker" role="list" aria-label={tr('Preview')}>
            <div className="preview-picker-title">{tr('Choose a file from this chat to preview it.')}</div>
            {filesTruncated ? (
              <div className="preview-picker-notice" role="status">
                {tr('Showing first {count} previewable files.').replace('{count}', String(files.length))}
              </div>
            ) : null}
            {files.map((file) => (
              <button
                key={file.relativePath}
                type="button"
                role="listitem"
                className="preview-file-choice"
                title={file.relativePath}
                onClick={() => onSelectFile(file.relativePath)}
              >
                <span>{file.name}</span>
                <span className="preview-file-path">{file.relativePath}</span>
              </button>
            ))}
          </div>
        ) : emptyBody === 'loading' ? (
          <div className="preview-empty">{tr('Loading…')}</div>
        ) : emptyBody === 'empty' ? (
          <div className="preview-empty">{tr('No previewable files in this workspace')}</div>
        ) : null}
        {shownTarget && !shown && !error ? <div className="preview-empty">{tr('Loading…')}</div> : null}
        {shownFile && isTextTab(shownFile) && !isSpreadsheet ? renderDocument() : null}
        {shownFile && isSpreadsheet && activeSheet ? renderSheet() : null}
        {shown?.kind === 'docx' ? renderDocx() : null}
        {shown?.kind === 'pdf' ? renderPdf() : null}
        {shown?.kind === 'html' ? renderHtml() : null}
      </div>

      {pending ? (
        <div
          className="preview-comment-editor preview-popover"
          role="dialog"
          aria-label={tr('Annotation')}
          data-placement={editorPos.placement}
          style={{ left: `${editorPos.left}px`, top: `${editorPos.top}px` }}
        >
          <div className="preview-popover-head">
            <strong>{tr('Annotation')}</strong>
            <span>{pendingLocation}</span>
            <button type="button" onClick={() => setPending(null)} aria-label={tr('Close annotation')}>×</button>
          </div>
          {pending.screenshotPng ? (
            <div className="preview-popover-shot">
              <img
                src={`data:image/png;base64,${pending.screenshotPng.dataBase64}`}
                alt={pending.screenshotPng.name}
              />
            </div>
          ) : null}
          <textarea
            autoFocus
            value={pending.body}
            placeholder={tr('Type a review note…')}
            onChange={(event) => setPending({ ...pending, body: event.target.value })}
            onKeyDown={(event) => {
              if (isPreviewSubmitShortcutEvent(event)) {
                event.preventDefault()
                saveAnnotation()
              }
            }}
          />
          <div className="preview-popover-actions">
            {pending.editingId ? (
              <button
                type="button"
                className="preview-popover-delete"
                onClick={() => {
                  const existing = annotations.find((item) => item.id === pending.editingId)
                  if (existing) deleteAnnotation(existing)
                  setPending(null)
                }}
              >
                {tr('Delete')}
              </button>
            ) : null}
            <button type="button" onClick={() => setPending(null)}>{tr('Cancel')}</button>
            <button type="button" className="primary" onClick={saveAnnotation}>{tr('Save')}</button>
          </div>
        </div>
      ) : null}

      {annotations.length || notice ? (
        <div className="preview-footer">
          <span>{notice || tr('{count} review notes ready to send').replace('{count}', String(annotations.length))}</span>
          {annotations.length ? (
            <div className="preview-footer-actions">
              <button type="button" onClick={() => setCollapsed((value) => !value)}>{collapsed ? tr('Collapse all') : tr('Expand all')}</button>
              <button type="button" onClick={clearAnnotations}>{tr('Clear')}</button>
              <button type="button" className="primary" onClick={sendToChat}>
                {tr('Send {count} review notes to chat').replace('{count}', String(annotations.length))}
              </button>
            </div>
          ) : null}
        </div>
      ) : null}

      {collapsed && annotations.length ? (
        <div className="preview-summary">
          {annotations.map((note, index) => (
            <div key={note.id} className="preview-summary-row">
              <button
                type="button"
                onClick={() => {
                  if (note.relativePath !== activePath && !shownTarget) openFile(note.relativePath)
                  openEditAnnotation(note)
                }}
              >
                {tr('Annotation')} {index + 1} · {note.fileName} · {annotationLocation(note)}
              </button>
              <span>{note.body}</span>
              <button type="button" className="preview-summary-delete" onClick={() => deleteAnnotation(note)}>
                {tr('Delete')}
              </button>
            </div>
          ))}
        </div>
      ) : null}
    </div>
  )
})
