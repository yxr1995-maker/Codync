import { useCallback, useEffect, useMemo, useState } from 'react'
import { IconButton } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import { useTr } from '../../lib/use-language'
import { useStore } from '../../store/context'
import type { PreviewContent, PreviewFile, PreviewFocus, PreviewSheet } from '@shared/preview'
import { isDocxName, isTextTab, parseDelimited, type AttachmentPreviewTarget } from '@shared/preview'
import type { SharedFile } from '@shared/models'
import {
  addAnnotation,
  annotationLocation,
  draftWithAnnotations,
  type PreviewAnnotation,
} from '@shared/preview-annotations'
import { attachmentPreviewFromBytes, loadAttachmentPreview } from './attachment-preview'
import { attachmentKeyOf, shownPreview, shownSheet } from './preview-panel'
import './preview-panel.css'

interface PreviewPanelProps {
  botId: string
  initialPath?: string | null
  focus?: PreviewFocus | null
  attachment?: AttachmentPreviewTarget | null
  onClose: () => void
  onDraft: (text: string) => void
}

interface PendingAnnotation {
  file: PreviewFile
  body: string
  anchor: PreviewAnnotation['anchor']
}

function previewUrl(data: string): string {
  const bytes = atob(data)
  const buffer = new Uint8Array(bytes.length)
  for (let index = 0; index < bytes.length; index += 1) buffer[index] = bytes.charCodeAt(index)
  return URL.createObjectURL(new Blob([buffer], { type: 'application/pdf' }))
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

/** The one right-hand preview workbench: files, three native views, inline notes and a chat hand-off. */
export function PreviewPanel({ botId, initialPath = null, focus = null, attachment = null, onClose, onDraft }: PreviewPanelProps) {
  const tr = useTr()
  const store = useStore()
  const [files, setFiles] = useState<PreviewFile[]>([])
  const [activePath, setActivePath] = useState<string | null>(initialPath)
  const [content, setContent] = useState<PreviewContent | null>(null)
  const [sheetIndex, setSheetIndex] = useState(0)
  const [error, setError] = useState('')
  const [pending, setPending] = useState<PendingAnnotation | null>(null)
  const [annotations, setAnnotations] = useState<PreviewAnnotation[]>([])
  const [collapsed, setCollapsed] = useState(false)
  const [focused, setFocused] = useState<PreviewFocus | null>(focus)
  const [pdfUrl, setPdfUrl] = useState<string | null>(null)
  const [notice, setNotice] = useState('')
  /** Read for one attachment, tagged with that attachment's key: a previous file never shows under a new one. */
  const [attachmentContent, setAttachmentContent] = useState<{ key: string; content: PreviewContent } | null>(null)
  /** The docx comment whose text is open below the document. */
  const [selectedComment, setSelectedComment] = useState<string | null>(null)
  const attachmentKey = attachmentKeyOf(attachment)

  useEffect(() => {
    if (!focus) return
    setFocused(focus)
    setActivePath(focus.relativePath)
    if ('sheet' in focus) setError('')
  }, [focus])

  // A chat attachment is its own document: the workspace file list stays untouched (and never fails into the
  // attachment's error line).
  useEffect(() => {
    if (attachment) return
    let alive = true
    store.ready().then((client) => client.previewFiles(botId)).then((result) => {
      if (!alive) return
      setFiles(result.files)
      setActivePath((current) => current ?? result.files[0]?.relativePath ?? null)
    }).catch((reason: unknown) => {
      if (alive) setError(String(reason))
    })
    return () => { alive = false }
  }, [attachment, botId, store])

  useEffect(() => {
    // While an attachment is open the workspace file is not read at all, so its failure cannot land in the attachment's error line.
    if (attachment) return
    if (!activePath) {
      setContent(null)
      return
    }
    let alive = true
    setError('')
    setPending(null)
    setSheetIndex(0)
    store.ready().then((client) => client.previewRead(botId, activePath)).then((result) => {
      if (alive) setContent(result)
    }).catch((reason: unknown) => {
      if (alive) setError(String(reason))
    })
    return () => { alive = false }
  }, [attachment, activePath, botId, store])

  // A chat attachment bypasses the workspace file list. The current host parses it; an older computer, or a
  // network bot this host doesn't own, falls back to the universal bytes path the image viewer uses. A file a bot
  // shared, and a `.docx`, are read as bytes here: their two channels are `readFile` for a shared file and
  // `readUpload` for a user's own, and Word is parsed in this window. A shared legacy `.xls` asks the host, which
  // can read that format; only a host that can't falls back to the bytes path.
  useEffect(() => {
    if (!attachment) {
      setAttachmentContent(null)
      return
    }
    let alive = true
    const target = attachment
    const key = attachmentKey
    setError('')
    setPending(null)
    setSelectedComment(null)
    setSheetIndex(0)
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
  }, [attachment, attachmentKey, store])

  const workspaceFile = useMemo(
    () => files.find((file) => file.relativePath === activePath) ?? (
      activePath ? { name: activePath.split('/').at(-1) ?? activePath, relativePath: activePath, kind: 'document' as const, size: 0 } : undefined
    ),
    [activePath, files],
  )
  // A chat attachment owns the body: until *its* bytes arrive nothing else is drawn, so a workspace document or a
  // previously opened attachment never appears under the new file's title.
  const shown = shownPreview(attachment, attachmentKey, attachmentContent, content)
  const shownFile: PreviewFile | undefined = attachment
    ? (shown ? { name: attachment.name, relativePath: attachment.name, kind: shown.kind, size: 0 } : undefined)
    : workspaceFile
  const openFile = useCallback((path: string) => setActivePath(path), [])

  useEffect(() => {
    const url = shown?.kind === 'pdf' ? previewUrl(shown.data) : null
    setPdfUrl(url)
    return () => {
      if (url) URL.revokeObjectURL(url)
    }
  }, [shown])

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
      target = document.querySelector('.preview-pdf')
    }
    if (!target) return
    target.scrollIntoView({ block: 'center' })
    setFocused(null)
  }, [activePath, shown, focused, sheetIndex])

  const saveAnnotation = useCallback(() => {
    if (!pending?.body.trim()) return
    setNotice('')
    setAnnotations((current) => addAnnotation(current, {
      id: crypto.randomUUID(),
      fileId: pending.file.relativePath,
      fileName: pending.file.name,
      relativePath: pending.file.relativePath,
      anchor: pending.anchor,
      body: pending.body.trim(),
    }))
    setPending(null)
  }, [pending])

  const sendToChat = useCallback(() => {
    if (!annotations.length) return
    onDraft(draftWithAnnotations(store.composerDrafts.get(botId) ?? '', annotations))
    setAnnotations([])
    setNotice(tr('Review notes are in the chat draft'))
  }, [annotations, botId, onDraft, store, tr])

  const renderDocument = () => {
    if (shown?.kind !== 'document') return null
    const excerpt = shown.content.slice(0, 80)
    const rows = shown.content.split('\n')
    return (
      <div className="preview-card">
        <div className="preview-card-header">
          <span className="preview-card-title">{shownFile?.name ?? ''}</span>
          <span className="preview-card-meta">{tr('{count} lines · {bytes} bytes').replace('{count}', String(rows.length)).replace('{bytes}', String(shown.content.length))}</span>
        </div>
        <div className="preview-document">
          {rows.map((line, index) => {
            const lineNumber = index + 1
            const notes = annotations.filter((note) => note.fileId === shownFile?.relativePath && 'line' in note.anchor && note.anchor.line === lineNumber)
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
        <div className="preview-card-header">
          <span className="preview-card-title">{name}</span>
          <span className="preview-card-meta">{tr('{rows} rows × {columns} columns').replace('{rows}', String(sheet?.totalRows ?? rows.length)).replace('{columns}', String(sheet?.totalColumns ?? Math.max(...rows.map((row) => row.length), 0)))}</span>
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
                    const annotated = annotations.some((note) => note.fileId === shownFile?.relativePath && 'sheet' in note.anchor && note.anchor.sheet === name && note.anchor.row === rowIndex + 1 && note.anchor.column === columnIndex + 1)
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
    if (shown?.kind !== 'docx') return null
    const byId = new Map(shown.comments.map((comment, index) => [comment.id, { ...comment, number: index + 1 }]))
    return (
      <div className="preview-card preview-docx">
        <div className="preview-card-header">
          <span className="preview-card-title">{shownFile?.name ?? ''}</span>
          <span className="preview-card-meta">{tr('{count} comments').replace('{count}', String(shown.comments.length))}</span>
        </div>
        <div className="preview-docx-body">
          {shown.blocks.map((block, index) => block.type === 'table' ? (
            <div key={index} className="preview-table-wrap">
              <table className="preview-table">
                <tbody>
                  {block.rows.map((row, rowIndex) => (
                    <tr key={rowIndex}>{row.map((cell, columnIndex) => <td key={columnIndex} className={rowIndex === 0 ? 'header' : ''}>{cell}</td>)}</tr>
                  ))}
                </tbody>
              </table>
            </div>
          ) : (
            <p key={index} className={block.heading ? 'preview-docx-heading' : 'preview-docx-paragraph'}>
              {block.text}
              {block.comments.map((id) => {
                const comment = byId.get(id)
                if (!comment) return null
                return (
                  <button
                    key={id}
                    type="button"
                    className={selectedComment === id ? 'preview-docx-comment active' : 'preview-docx-comment'}
                    title={comment.text}
                    aria-label={tr('Comment {number}').replace('{number}', String(comment.number))}
                    onClick={() => setSelectedComment((current) => current === id ? null : id)}
                  >{comment.number}</button>
                )
              })}
            </p>
          ))}
          {!shown.blocks.length ? <div className="preview-empty">{tr('This document has no text to show.')}</div> : null}
        </div>
      </div>
    )
  }

  const renderPdf = () => (
    <div className="preview-card preview-pdf-card">
      <div className="preview-card-header">
        <span className="preview-card-title">{shownFile?.name ?? ''}</span>
        <span className="preview-card-meta">{tr('Page annotation')}</span>
      </div>
      {pdfUrl ? (
        <iframe className="preview-pdf" src={pdfUrl} title={shownFile?.name ?? 'PDF'} />
      ) : (
        <div className="preview-pdf-fallback">{tr('PDF could not be loaded in this window.')}</div>
      )}
      <button
        type="button"
        className="preview-page-annotate"
        onClick={() => setPending({ file: shownFile!, body: '', anchor: { page: 1, excerpt: shownFile?.name ?? '' } })}
      >{tr('Add page annotation')}</button>
    </div>
  )

  const pendingLocation = pending ? annotationLocation({
    id: '',
    body: '',
    fileId: pending.file.relativePath,
    fileName: pending.file.name,
    relativePath: pending.file.relativePath,
    anchor: pending.anchor,
  }) : ''

  const attachmentName = attachment?.name ?? ''
  const comments = shown?.kind === 'docx' ? shown.comments.length : 0
  const openComment = selectedComment && shown?.kind === 'docx' ? shown.comments.find((comment) => comment.id === selectedComment) : undefined
  return (
    <div className="preview-panel">
      <div className="preview-header">
        <div className="preview-heading">
          <span className="preview-title">{attachment ? attachmentName : tr('Preview and annotate')}</span>
          {attachment ? (
            shown?.kind === 'docx'
              ? <span className="preview-subtitle">{tr('{count} comments').replace('{count}', String(comments))}</span>
              : null
          ) : (
            <span className="preview-subtitle">{`${tr('{count} files').replace('{count}', String(files.length))} · ${tr('{count} annotations').replace('{count}', String(annotations.length))}`}</span>
          )}
        </div>
        <IconButton title={tr('Close preview')} icon="xmark" size={28} onClick={onClose} />
      </div>
      {attachment ? null : (
        <div className="preview-tabs-row">
          <div className="preview-tabs">
            {files.map((file) => (
              <button key={file.relativePath} type="button" className={file.relativePath === activePath ? 'active' : ''} onClick={() => openFile(file.relativePath)}>
                <Icon name={file.kind === 'sheet' ? 'tablecells' : 'doc.text'} size={13} />
                {file.name}
              </button>
            ))}
          </div>
        </div>
      )}
      {error ? <div className="preview-error">{error}</div> : null}
      <div className="preview-scroll">
        {!attachment && !shownFile ? <div className="preview-empty">{tr('No previewable files in this workspace')}</div> : null}
        {attachment && !shown && !error ? <div className="preview-empty">{tr('Loading…')}</div> : null}
        {shownFile && isTextTab(shownFile) && !(shown && 'content' in shown && /\.(csv|tsv)$/i.test(shownFile.name)) ? renderDocument() : null}
        {shownFile && (isTextTab(shownFile) && shown && 'content' in shown && /\.(csv|tsv)$/i.test(shownFile.name) || shownFile.kind === 'sheet') ? renderSheet() : null}
        {shownFile?.kind === 'docx' ? renderDocx() : null}
        {shownFile?.kind === 'pdf' ? renderPdf() : null}
      </div>
      {openComment ? (
        <div className="preview-popover preview-comment-popover">
          <div className="preview-popover-head">
            <strong>{openComment.author || tr('Comment {number}').replace('{number}', String(shown?.kind === 'docx' ? shown.comments.indexOf(openComment) + 1 : 1))}</strong>
            <span />
            <button type="button" onClick={() => setSelectedComment(null)} aria-label={tr('Close annotation')}>×</button>
          </div>
          <p className="preview-comment-text">{openComment.text}</p>
        </div>
      ) : null}
      {pending ? (
        <div className="preview-popover">
          <div className="preview-popover-head">
            <strong>{tr('Annotation')}</strong>
            <span>{pendingLocation}</span>
            <button type="button" onClick={() => setPending(null)} aria-label={tr('Close annotation')}>×</button>
          </div>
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
      <div className="preview-footer">
        <span>{notice || tr('{count} review notes ready to send').replace('{count}', String(annotations.length))}</span>
        <div className="preview-footer-actions">
          <button type="button" onClick={() => setCollapsed((value) => !value)}>{collapsed ? tr('Expand all') : tr('Collapse all')}</button>
          <button type="button" className="primary" disabled={!annotations.length} onClick={sendToChat}>
            {tr('Send {count} review notes to chat').replace('{count}', String(annotations.length))}
          </button>
        </div>
      </div>
      {collapsed || !annotations.length ? (
        <div className="preview-summary">
          {annotations.map((note, index) => (
            <div key={note.id} className="preview-summary-row">
              <button type="button" onClick={() => openFile(note.relativePath)}>
                {tr('Annotation')} {index + 1} · {note.fileName} · {annotationLocation(note)}
              </button>
              <span>{note.body}</span>
            </div>
          ))}
        </div>
      ) : null}
    </div>
  )
}
