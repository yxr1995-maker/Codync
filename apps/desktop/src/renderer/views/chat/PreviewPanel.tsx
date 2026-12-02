import { useCallback, useEffect, useMemo, useState } from 'react'
import { IconButton } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import { useTr } from '../../lib/use-language'
import { useStore } from '../../store/context'
import type { PreviewContent, PreviewFile, PreviewFocus, PreviewSheet } from '@shared/preview'
import { isTextTab, parseDelimited } from '@shared/preview'
import {
  addAnnotation,
  annotationLocation,
  draftWithAnnotations,
  type PreviewAnnotation,
} from '@shared/preview-annotations'
import './preview-panel.css'

interface PreviewPanelProps {
  botId: string
  initialPath?: string | null
  focus?: PreviewFocus | null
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
export function PreviewPanel({ botId, initialPath = null, focus = null, onClose, onDraft }: PreviewPanelProps) {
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

  useEffect(() => {
    if (!focus) return
    setFocused(focus)
    setActivePath(focus.relativePath)
    if ('sheet' in focus) setError('')
  }, [focus])

  useEffect(() => {
    let alive = true
    store.ready().then((client) => client.previewFiles(botId)).then((result) => {
      if (!alive) return
      setFiles(result.files)
      setActivePath((current) => current ?? result.files[0]?.relativePath ?? null)
    }).catch((reason: unknown) => {
      if (alive) setError(String(reason))
    })
    return () => { alive = false }
  }, [botId, store])

  useEffect(() => {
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
  }, [activePath, botId, store])

  useEffect(() => {
    const url = content?.kind === 'pdf' ? previewUrl(content.data) : null
    setPdfUrl(url)
    return () => {
      if (url) URL.revokeObjectURL(url)
    }
  }, [content])

  const activeFile = useMemo(
    () => files.find((file) => file.relativePath === activePath) ?? (
      activePath ? { name: activePath.split('/').at(-1) ?? activePath, relativePath: activePath, kind: 'document' as const, size: 0 } : undefined
    ),
    [activePath, files],
  )
  const openFile = useCallback((path: string) => setActivePath(path), [])

  useEffect(() => {
    if (!focused || focused.relativePath !== activePath) return
    let target: Element | null = null
    if ('line' in focused) {
      target = document.querySelector(`[data-preview-line="${focused.line}"]`)
    } else if ('sheet' in focused) {
      const index = ('sheets' in (content ?? {}) ? (content as { sheets?: PreviewSheet[] }).sheets ?? [] : [])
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
  }, [activePath, content, focused, sheetIndex])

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
    if (content?.kind !== 'document') return null
    const excerpt = content.content.slice(0, 80)
    const rows = content.content.split('\n')
    return (
      <div className="preview-card">
        <div className="preview-card-header">
          <span className="preview-card-title">{activeFile?.name ?? ''}</span>
          <span className="preview-card-meta">{tr('{count} lines · {bytes} bytes').replace('{count}', String(rows.length)).replace('{bytes}', String(content.content.length))}</span>
        </div>
        <div className="preview-document">
          {rows.map((line, index) => {
            const lineNumber = index + 1
            const notes = annotations.filter((note) => note.fileId === activePath && 'line' in note.anchor && note.anchor.line === lineNumber)
            return (
              <button
                key={lineNumber}
                type="button"
                data-preview-line={lineNumber}
                className={`preview-line ${notes.length ? 'annotated' : ''}`}
                onClick={() => setPending({
                  file: activeFile!,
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
    let name = activeFile?.name ?? ''
    if (content?.kind === 'sheet' && 'sheets' in content) {
      sheets = content.sheets
    } else if (content && 'content' in content && isTextTab(activeFile ?? { name: '', relativePath: '', kind: 'document', size: 0 })) {
      rows = parseDelimited(content.content, activeFile?.name.toLowerCase().endsWith('.tsv') ? '\t' : ',')
    }
    const sheet = sheets[sheetIndex]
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
                    const annotated = annotations.some((note) => note.fileId === activePath && 'sheet' in note.anchor && note.anchor.sheet === name && note.anchor.row === rowIndex + 1 && note.anchor.column === columnIndex + 1)
                    return (
                      <td key={columnIndex} className={`${rowIndex === 0 ? 'header' : ''} ${annotated ? 'annotated' : ''}`}>
                        <button
                          type="button"
                          data-preview-cell={`${rowIndex + 1}-${columnIndex + 1}`}
                          className="preview-cell"
                          onClick={() => setPending({
                            file: activeFile!,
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

  const renderPdf = () => (
    <div className="preview-card">
      <div className="preview-card-header">
        <span className="preview-card-title">{activeFile?.name ?? ''}</span>
        <span className="preview-card-meta">{tr('Page annotation')}</span>
      </div>
      {pdfUrl ? <object className="preview-pdf" data={pdfUrl} type="application/pdf" /> : null}
      <button
        type="button"
        className="preview-page-annotate"
        onClick={() => setPending({ file: activeFile!, body: '', anchor: { page: 1, excerpt: activeFile?.name ?? '' } })}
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

  return (
    <div className="preview-panel">
      <div className="preview-header">
        <div className="preview-heading">
          <span className="preview-title">{tr('Preview and annotate')}</span>
          <span className="preview-subtitle">{tr('{count} files').replace('{count}', String(files.length))} · {tr('{count} annotations').replace('{count}', String(annotations.length))}</span>
        </div>
        <IconButton title={tr('Close preview')} icon="xmark" size={28} onClick={onClose} />
      </div>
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
      {error ? <div className="preview-error">{error}</div> : null}
      <div className="preview-scroll">
        {activePath === null ? <div className="preview-empty">{tr('No previewable files in this workspace')}</div> : null}
        {activeFile && isTextTab(activeFile) && !(content && 'content' in content && /\.(csv|tsv)$/i.test(activeFile.name)) ? renderDocument() : null}
        {activeFile && (isTextTab(activeFile) && content && 'content' in content && /\.(csv|tsv)$/i.test(activeFile.name) || activeFile.kind === 'sheet') ? renderSheet() : null}
        {activeFile?.kind === 'pdf' ? renderPdf() : null}
      </div>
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
