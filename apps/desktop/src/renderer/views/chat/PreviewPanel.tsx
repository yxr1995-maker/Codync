import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react'
import {
  decodeBase64Bytes,
  isDocxName,
  isTextTab,
  parseDelimited,
  type AttachmentPreviewTarget,
  type PreviewContent,
  type PreviewFile,
  type PreviewFocus,
  type PreviewSheet,
} from '@shared/preview'
import {
  addAnnotation,
  annotationLocation,
  buildAnnotationReflow,
  type PreviewAnnotation,
  type PreviewAnnotationScreenshot,
} from '@shared/preview-annotations'
import type { SharedFile } from '@shared/models'
import { useTr } from '../../lib/use-language'
import { useStore } from '../../store/context'
import { DocxPreviewStage } from './DocxPreviewStage'
import { PdfPreviewCanvas } from './PdfPreviewCanvas'
import { PreviewToolbar, type PreviewZoomMode } from './PreviewToolbar'
import { SandboxedHtmlFrame } from './SandboxedHtmlFrame'
import { attachmentPreviewFromBytes, loadAttachmentPreview } from './attachment-preview'
import { enqueueDraftAttachments, validateAndDecodeDraftAttachments } from './draft-attachments'
import { canonicalAnnotationFileId } from './drag-out.ts'
import { attachmentKeyOf, isUnknownMethodError, shownPreview, shownSheet } from './preview-panel'
import './preview-panel.css'

interface PreviewPanelProps {
  botId: string
  initialPath?: string | null
  focus?: PreviewFocus | null
  attachment?: AttachmentPreviewTarget | null
  onClose?: () => void
  onDraft: (text: string) => void
}

interface PendingAnnotation {
  file: PreviewFile
  body: string
  anchor: PreviewAnnotation['anchor']
  screenshotPng?: PreviewAnnotationScreenshot
}

function cellName(column: number, row: number): string {
  let name = ''
  let value = column + 1
  while (value > 0) {
    const remainder = (value - 1) % 26
    name = String.fromCharCode(65 + remainder) + name
    value = Math.floor((value - 1) / 26)
  }
  return `${name}${row}`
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
  initialPath = null,
  focus = null,
  attachment = null,
  onClose,
  onDraft,
}: PreviewPanelProps) {
  const tr = useTr()
  const store = useStore()
  const panelRef = useRef<HTMLDivElement>(null)
  const screenshotsRef = useRef(new Map<string, PreviewAnnotationScreenshot>())

  const [files, setFiles] = useState<PreviewFile[]>([])
  const [activePath, setActivePath] = useState<string | null>(initialPath)
  const [content, setContent] = useState<PreviewContent | null>(null)
  const [sheetIndex, setSheetIndex] = useState(0)
  const [error, setError] = useState('')
  const [pending, setPending] = useState<PendingAnnotation | null>(null)
  const [annotations, setAnnotations] = useState<PreviewAnnotation[]>([])
  const [collapsed, setCollapsed] = useState(false)
  const [focused, setFocused] = useState<PreviewFocus | null>(focus)
  const [notice, setNotice] = useState('')

  /** Unified stage toolbar states for PDF / DOCX */
  const [zoomMode, setZoomMode] = useState<PreviewZoomMode>('fit')
  const [zoomPercent, setZoomPercent] = useState(1)
  const [searchQuery, setSearchQuery] = useState('')
  const [searchMatchIndex, setSearchMatchIndex] = useState(0)
  const [searchMatchCount, setSearchMatchCount] = useState(0)
  const [selectionMode, setSelectionMode] = useState<'select' | 'area'>('select')
  const [pageCount, setPageCount] = useState(0)
  const [currentPage, setCurrentPage] = useState(1)
  const [docxCommentsOpen, setDocxCommentsOpen] = useState(false)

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
    setActivePath(initialPath)
  }, [initialPath])

  useEffect(() => {
    if (!focus) return
    setFocused(focus)
    setActivePath(focus.relativePath)
    if ('sheet' in focus) setError('')
  }, [focus])

  // Load workspace previewable files only when preview opens without a specific attachment or initial path.
  useEffect(() => {
    if (shownTarget || activePath) return
    let alive = true
    store.ready().then((client) => client.previewFiles(botId)).then((result) => {
      if (!alive) return
      setFiles(result.files)
      setActivePath((current) => current ?? result.files[0]?.relativePath ?? null)
    }).catch((reason: unknown) => {
      if (!alive) return
      if (!isUnknownMethodError(reason)) {
        setError(String(reason))
        return
      }
      setFiles([])
      setError('')
      setActivePath(null)
      setContent(null)
    })
    return () => { alive = false }
  }, [shownTarget, activePath, botId, store])

  useEffect(() => {
    if (shownTarget) return
    if (!activePath) {
      setContent(null)
      return
    }
    let alive = true
    setError('')
    setPending(null)
    setSheetIndex(0)
    setSearchQuery('')
    setSearchMatchIndex(0)
    setSearchMatchCount(0)
    setPageCount(0)
    setCurrentPage(1)
    setDocxCommentsOpen(false)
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
  }, [shownTarget, activePath, botId, store])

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
    setSheetIndex(0)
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
  }, [shownTarget, attachmentKey, store])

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
    setActivePath(path)
  }, [])

  useEffect(() => {
    if (!focused || focused.relativePath !== activePath) return
    let target: Element | null = null
    if ('line' in focused) {
      target = document.querySelector(`[data-preview-line="${focused.line}"]`)
    } else if ('sheet' in focused) {
      const index = ('sheets' in (shown ?? {}) ? (shown as { sheets?: PreviewSheet[] }).sheets ?? [] : [])
        .findIndex((sheet) => sheet.name === focused.sheet)
      if (index >= 0 && index !== sheetIndex) {
        setSheetIndex(index)
        return
      }
      target = document.querySelector(`[data-preview-cell="${focused.row}-${focused.column}"]`)
    } else {
      return
    }
    if (!target) return
    target.scrollIntoView({ block: 'center' })
    setFocused(null)
  }, [activePath, shown, focused, sheetIndex])

  const saveAnnotation = useCallback(() => {
    if (!pending?.body.trim()) return
    setNotice('')
    const id = crypto.randomUUID()
    const fileId = canonicalAnnotationFileId(shownTarget ? attachmentKey : pending.file.relativePath)
    const body = pending.body.trim()
    const note: PreviewAnnotation = {
      id,
      fileId,
      fileName: pending.file.name,
      relativePath: pending.file.relativePath,
      anchor: pending.anchor,
      body,
      ...(pending.screenshotPng ? { screenshotPng: pending.screenshotPng } : {}),
    }
    if (pending.screenshotPng) {
      screenshotsRef.current.set(id, pending.screenshotPng)
    }
    setAnnotations((current) => addAnnotation(current, note))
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
  }, [attachmentKey, botId, pending, shownTarget, store])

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
    const existingDraft = store.composerDrafts.get(botId) ?? ''
    const withShots = annotations.map((note) => {
      const shot = note.screenshotPng ?? screenshotsRef.current.get(note.id)
      return shot ? { ...note, screenshotPng: shot } : note
    })
    const reflow = buildAnnotationReflow(existingDraft, withShots)
    onDraft(reflow.text)
    if (reflow.attachments.length > 0) {
      const decoded = validateAndDecodeDraftAttachments(reflow.attachments)
      if (decoded.ok && decoded.files.length > 0) {
        enqueueDraftAttachments(botId, decoded.files, 'append')
      }
    }
    const flushed = [...annotations]
    screenshotsRef.current.clear()
    setAnnotations([])
    setNotice(tr('Review notes are in the chat draft'))
    void store.ready()
      .then(async (client) => {
        await Promise.allSettled(
          flushed.map((note) => client.chatAnnotationsDelete(botId, note.fileId, note.id)),
        )
      })
      .catch(() => undefined)
  }, [annotations, botId, onDraft, store, tr])

  const handleDownload = useCallback(() => {
    if (!shownFile) return
    let blob: Blob | null = null
    if (shown?.kind === 'pdf') {
      const bytes = decodeBase64Bytes(shown.data)
      blob = new Blob([bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer], { type: 'application/pdf' })
    } else if (shown?.kind === 'docx') {
      const bytes = decodeBase64Bytes(shown.data)
      blob = new Blob([bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer], { type: 'application/vnd.openxmlformats-officedocument.wordprocessingml.document' })
    } else if (shown && 'content' in shown) {
      blob = new Blob([shown.content], { type: shown.kind === 'html' ? 'text/html;charset=utf-8' : 'text/plain;charset=utf-8' })
    }
    if (!blob) return
    const url = URL.createObjectURL(blob)
    const link = document.createElement('a')
    link.href = url
    link.download = shownFile.name
    document.body.appendChild(link)
    link.click()
    link.remove()
    setTimeout(() => URL.revokeObjectURL(url), 1000)
  }, [shown, shownFile])

  const fileAnnotations = useMemo(
    () => annotations.filter((note) => note.fileId === activeFileId || note.relativePath === shownFile?.relativePath),
    [activeFileId, annotations, shownFile?.relativePath],
  )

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
    let rows: string[][] = []
    let sheets: PreviewSheet[] = []
    let name = shownFile?.name ?? ''
    if (shown?.kind === 'sheet' && 'sheets' in shown) {
      sheets = shown.sheets
    } else if (shown && 'content' in shown && isTextTab(shownFile ?? { name: '', relativePath: '', kind: 'document', size: 0 })) {
      rows = parseDelimited(shown.content, shownFile?.name.toLowerCase().endsWith('.tsv') ? '\t' : ',')
    }
    const sheet = shownSheet(sheets, sheetIndex)
    if (sheet) {
      rows = sheet.rows
      name = sheet.name
    }
    const header = rows[0] ?? []
    return (
      <div className="preview-card">
        <div className="preview-stage-meta-bar">
          <span>{tr('{rows} rows × {columns} columns').replace('{rows}', String(sheet?.totalRows ?? rows.length)).replace('{columns}', String(sheet?.totalColumns ?? Math.max(...rows.map((row) => row.length), 0)))}</span>
        </div>
        {sheets.length > 1 ? (
          <div className="preview-sheet-tabs">
            {sheets.map((item, index) => (
              <button key={item.name} type="button" className={index === sheetIndex ? 'active' : ''} onClick={() => setSheetIndex(index)}>{item.name}</button>
            ))}
          </div>
        ) : null}
        <div className="preview-table-wrap">
          <table className="preview-table">
            <tbody>
              {rows.map((row, rowIndex) => (
                <tr key={rowIndex}>
                  {row.map((value, columnIndex) => {
                    const annotated = fileAnnotations.some((note) => 'sheet' in note.anchor && note.anchor.sheet === name && note.anchor.row === rowIndex + 1 && note.anchor.column === columnIndex + 1)
                    return (
                      <td key={columnIndex} className={`${rowIndex === 0 ? 'header' : ''} ${annotated ? 'annotated' : ''}`}>
                        <button
                          type="button"
                          data-preview-cell={`${rowIndex + 1}-${columnIndex + 1}`}
                          className="preview-cell"
                          onClick={() => setPending({
                            file: shownFile!,
                            body: '',
                            anchor: {
                              sheet: name,
                              row: rowIndex + 1,
                              column: columnIndex + 1,
                              header: header[columnIndex] ?? cellName(columnIndex, 1),
                              value,
                            },
                          })}
                        >{value}</button>
                      </td>
                    )
                  })}
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </div>
    )
  }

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
          onAnnotateAnchor={(anchor) => setPending({ file: shownFile, body: '', anchor })}
        />
      </div>
    )
  }

  const renderPdf = () => {
    if (shown?.kind !== 'pdf' || !shownFile) return null
    const focusPage = focused && 'page' in focused && focused.relativePath === activePath ? focused.page : null
    return (
      <div className="preview-stage-host">
        <PdfPreviewCanvas
          relativePath={shown.relativePath}
          dataBase64={shown.data}
          annotations={fileAnnotations}
          zoomMode={zoomMode}
          zoomPercent={zoomPercent}
          onZoomPercentChange={setZoomPercent}
          selectionMode={selectionMode}
          focusPage={focusPage}
          searchQuery={searchQuery}
          activeMatchIndex={searchMatchIndex}
          onSearchStatsChange={(count) => {
            setSearchMatchCount(count)
            setSearchMatchIndex((idx) => (count > 0 ? Math.min(idx, count - 1) : 0))
          }}
          onPageCountChange={setPageCount}
          onCurrentPageChange={setCurrentPage}
          onAnnotateAnchor={(anchor, screenshotPng) => setPending({ file: shownFile, body: '', anchor, screenshotPng })}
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

  const isPagedStage = shown?.kind === 'pdf' || shown?.kind === 'docx'
  const commentsCount = shown?.kind === 'docx' ? (shown.comments?.length ?? 0) : 0
  const toolbarFilename = shownFile?.name ?? shownTarget?.name ?? tr('Preview and annotate')

  return (
    <div ref={panelRef} className="preview-panel" tabIndex={-1}>
      <PreviewToolbar
        filename={toolbarFilename}
        pageCount={isPagedStage ? pageCount : undefined}
        currentPage={isPagedStage ? currentPage : undefined}
        zoomMode={isPagedStage ? zoomMode : undefined}
        zoomPercent={isPagedStage ? zoomPercent : undefined}
        onZoomModeChange={isPagedStage ? setZoomMode : undefined}
        onZoomPercentChange={isPagedStage ? setZoomPercent : undefined}
        searchQuery={isPagedStage ? searchQuery : undefined}
        onSearchQueryChange={isPagedStage ? (q) => {
          setSearchQuery(q)
          setSearchMatchIndex(0)
        } : undefined}
        searchMatchIndex={isPagedStage ? searchMatchIndex : undefined}
        searchMatchCount={isPagedStage ? searchMatchCount : undefined}
        onSearchStep={isPagedStage ? (delta) => {
          if (searchMatchCount <= 0) return
          setSearchMatchIndex((idx) => (idx + delta + searchMatchCount) % searchMatchCount)
        } : undefined}
        selectionMode={shown?.kind === 'pdf' ? selectionMode : undefined}
        onSelectionModeChange={shown?.kind === 'pdf' ? setSelectionMode : undefined}
        commentsCount={commentsCount}
        commentsOpen={docxCommentsOpen}
        onToggleComments={commentsCount > 0 ? () => setDocxCommentsOpen((v) => !v) : undefined}
        onDownload={shown ? handleDownload : undefined}
        onClose={onClose}
      />

      {error ? <div className="preview-error">{error}</div> : null}

      <div className={`preview-scroll ${isPagedStage || shownFile?.kind === 'html' ? 'preview-scroll-stage' : ''}`}>
        {!shownTarget && !shownFile ? (
          <div className="preview-empty">{tr('No previewable files in this workspace')}</div>
        ) : null}
        {shownTarget && !shown && !error ? <div className="preview-empty">{tr('Loading…')}</div> : null}
        {shownFile && isTextTab(shownFile) && !(shown && 'content' in shown && /\.(csv|tsv)$/i.test(shownFile.name)) ? renderDocument() : null}
        {shownFile && ((isTextTab(shownFile) && shown && 'content' in shown && /\.(csv|tsv)$/i.test(shownFile.name)) || shownFile.kind === 'sheet') ? renderSheet() : null}
        {shown?.kind === 'docx' ? renderDocx() : null}
        {shown?.kind === 'pdf' ? renderPdf() : null}
        {shown?.kind === 'html' ? renderHtml() : null}
      </div>

      {pending ? (
        <div className="preview-popover">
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
          />
          <div className="preview-popover-actions">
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
              <button type="button" onClick={() => openFile(note.relativePath)}>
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
