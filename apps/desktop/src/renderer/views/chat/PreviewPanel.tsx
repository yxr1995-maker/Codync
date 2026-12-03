import { memo, useCallback, useEffect, useMemo, useRef, useState, type DragEvent } from 'react'
import {
  decodeBase64Bytes,
  isDocxName,
  isPreviewableName,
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
import type { Entry, SharedFile } from '@shared/models'
import { Icon } from '../../components/Icon'
import { useTr } from '../../lib/use-language'
import { useStore } from '../../store/context'
import { DocxPreviewStage } from './DocxPreviewStage'
import { PdfPreviewCanvas } from './PdfPreviewCanvas'
import { PreviewToolbar, type PreviewZoomMode } from './PreviewToolbar'
import { SandboxedHtmlFrame } from './SandboxedHtmlFrame'
import { attachmentPreviewFromBytes, loadAttachmentPreview } from './attachment-preview'
import { enqueueDraftAttachments, validateAndDecodeDraftAttachments } from './draft-attachments'
import {
  canonicalAnnotationFileId,
  prepareAndStartFileDrag,
  prepareSharedDragSource,
  prepareWorkspaceDragSource,
} from './drag-out.ts'
import {
  collectGalleryItems,
  shouldYieldGalleryArrowKey,
  stepGalleryIndex,
  type GalleryAttachmentInput,
  type GalleryItem,
  type GallerySharedFileInput,
  type GalleryVisualInput,
  type VerifiedFileInput,
} from './gallery-items.ts'
import { attachmentKeyOf, chatPreviewTargets, isUnknownMethodError, shownPreview, shownSheet } from './preview-panel'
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

function collectEntryGalleryItems(entries: readonly Entry[], botId: string): GalleryItem[] {
  const verifiedFiles: VerifiedFileInput[] = []
  const attachments: GalleryAttachmentInput[] = []
  const files: GallerySharedFileInput[] = []
  const visuals: GalleryVisualInput[] = []

  for (const entry of entries) {
    if (entry.kind === 'user') {
      for (const att of entry.data.attachments ?? []) {
        if (!isPreviewableName(att.name)) continue
        attachments.push({
          id: att.id,
          name: att.name,
          size: att.size,
          botId: entry.botId,
          entryId: entry.id,
          createdAt: entry.createdAt,
        })
      }
    } else if (entry.kind === 'agent') {
      for (const vf of entry.data.verifiedFiles ?? []) {
        verifiedFiles.push({
          ...vf,
          botId: entry.data.author || entry.botId,
          entryId: entry.id,
          createdAt: entry.createdAt,
        })
      }
      for (const sf of entry.data.files ?? []) {
        if (!isPreviewableName(sf.name)) continue
        files.push({
          id: sf.id,
          name: sf.name,
          size: sf.size,
          sha256: sf.sha256,
          botId: entry.botId,
          entryId: entry.id,
          createdAt: entry.createdAt,
        })
      }
      const rawVisuals = entry.data.visuals ?? []
      for (let i = 0; i < rawVisuals.length; i += 1) {
        const card = rawVisuals[i] as { title?: string; kind?: string; html?: string } | undefined
        if (!card || typeof card.html !== 'string' || !card.html.trim()) continue
        visuals.push({
          id: `${entry.id}:vis:${i}`,
          title: card.title || `${card.kind || 'visual'} #${i + 1}`,
          kind: card.kind || 'html',
          html: card.html,
          botId: entry.botId,
          entryId: entry.id,
          createdAt: entry.createdAt,
        })
      }
    }
  }

  return collectGalleryItems({
    botId,
    verifiedFiles,
    attachments,
    files,
    visuals,
    order: 'desc',
  })
}

/** The unified right-hand preview workbench: Files & Visuals switcher, native stages, annotations, and chat draft reflow. */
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
  const galleryStripRef = useRef<HTMLDivElement>(null)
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
  const [chatTargets, setChatTargets] = useState<AttachmentPreviewTarget[] | null>(null)
  const [picked, setPicked] = useState<AttachmentPreviewTarget | null>(null)
  const [overrideAttachment, setOverrideAttachment] = useState(false)
  const [activeVisual, setActiveVisual] = useState<{ key: string; title: string; html: string } | null>(null)
  const [galleryOpen, setGalleryOpen] = useState(true)

  const entries = store.allEntries(botId)
  const entryGalleryItems = useMemo(() => collectEntryGalleryItems(entries, botId), [entries, botId])

  const shownTarget = picked ?? (overrideAttachment ? null : attachment)
  const attachmentKey = attachmentKeyOf(shownTarget)

  useEffect(() => {
    setPicked(null)
    setOverrideAttachment(false)
    setActiveVisual(null)
  }, [attachment])

  useEffect(() => {
    if (!initialPath) return
    setPicked(null)
    setOverrideAttachment(true)
    setActiveVisual(null)
    setActivePath(initialPath)
  }, [initialPath])

  useEffect(() => {
    if (!focus) return
    setPicked(null)
    setOverrideAttachment(true)
    setActiveVisual(null)
    setFocused(focus)
    setActivePath(focus.relativePath)
    if ('sheet' in focus) setError('')
  }, [focus])

  // Load workspace previewable files (falls back to chat targets when host has no bound workspace view).
  useEffect(() => {
    if (shownTarget && !files.length) {
      // Keep workspace files populated in the background when possible so the Files switcher works smoothly.
    }
    let alive = true
    store.ready().then((client) => client.previewFiles(botId)).then((result) => {
      if (!alive) return
      setChatTargets(null)
      setFiles(result.files)
      if (!shownTarget && !activeVisual) {
        setActivePath((current) => current ?? result.files[0]?.relativePath ?? null)
      }
    }).catch((reason: unknown) => {
      if (!alive) return
      if (!isUnknownMethodError(reason)) {
        if (!shownTarget) setError(String(reason))
        return
      }
      setFiles([])
      if (!shownTarget) {
        setError('')
        setActivePath(null)
        setContent(null)
      }
      setChatTargets(chatPreviewTargets(store.allEntries(botId), botId))
    })
    return () => { alive = false }
  }, [shownTarget, activeVisual, botId, store])

  useEffect(() => {
    if (shownTarget || activeVisual) return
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
      setChatTargets((current) => current ?? chatPreviewTargets(store.allEntries(botId), botId))
    })
    return () => { alive = false }
  }, [shownTarget, activeVisual, activePath, botId, store])

  useEffect(() => {
    if (!shownTarget || activeVisual) {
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
  }, [shownTarget, activeVisual, attachmentKey, store])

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

  const shown = activeVisual ? null : shownPreview(shownTarget, attachmentKey, attachmentContent, content)
  const shownFile: PreviewFile | undefined = activeVisual
    ? { name: activeVisual.title, relativePath: activeVisual.key, kind: 'html', size: activeVisual.html.length }
    : shownTarget
      ? (shown ? { name: shownTarget.name, relativePath: shownTarget.name, kind: shown.kind, size: 0 } : undefined)
      : workspaceFile

  const activeFileId = useMemo(
    () => (shownFile ? canonicalAnnotationFileId(shownTarget ? attachmentKey : shownFile.relativePath) : ''),
    [shownFile, shownTarget, attachmentKey],
  )

  // Hydrate persisted annotations for the active file from host KV (`chat.annotations.list`).
  useEffect(() => {
    if (!activeFileId || activeVisual) return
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
  }, [activeFileId, activeVisual, botId, shownFile?.relativePath, store])

  const openFile = useCallback((path: string) => {
    setPicked(null)
    setOverrideAttachment(true)
    setActiveVisual(null)
    setActivePath(path)
  }, [])

  // Merge entry gallery items with workspace files into one unified Files & Visuals switcher list.
  const galleryItems = useMemo(() => {
    const merged: GalleryItem[] = [...entryGalleryItems]
    const seenWorkspace = new Set(
      merged
        .filter((item) => item.relativePath)
        .map((item) => item.relativePath!),
    )
    for (const wf of files) {
      if (seenWorkspace.has(wf.relativePath)) continue
      seenWorkspace.add(wf.relativePath)
      merged.push({
        key: `workspace:${wf.relativePath}`,
        source: 'verifiedFile',
        kind: wf.kind,
        name: wf.name,
        botId,
        createdAt: 0,
        size: wf.size,
        relativePath: wf.relativePath,
      })
    }
    return merged
  }, [botId, entryGalleryItems, files])

  const activeGalleryKey = useMemo(() => {
    if (activeVisual) return activeVisual.key
    if (shownTarget) {
      const bySha = shownTarget.shared?.sha256
        ? galleryItems.find((g) => g.source === 'sharedFile' && g.sha256 === shownTarget.shared!.sha256)
        : undefined
      if (bySha) return bySha.key
      const byUpload = galleryItems.find((g) => g.uploadId === shownTarget.uploadId)
      if (byUpload) return byUpload.key
    }
    if (activePath) {
      const byPath = galleryItems.find((g) => g.relativePath === activePath)
      if (byPath) return byPath.key
    }
    return galleryItems[0]?.key ?? null
  }, [activePath, activeVisual, galleryItems, shownTarget])

  const openGalleryItem = useCallback((item: GalleryItem) => {
    setError('')
    if (item.source === 'visual' && item.html) {
      setPicked(null)
      setOverrideAttachment(true)
      setActiveVisual({ key: item.key, title: item.name, html: item.html })
      return
    }
    if (item.source === 'verifiedFile' && item.relativePath) {
      setActiveVisual(null)
      setPicked(null)
      setOverrideAttachment(true)
      setActivePath(item.relativePath)
      if (item.line || item.page || item.sheet) {
        if (item.line) setFocused({ relativePath: item.relativePath, line: item.line })
        else if (item.page) setFocused({ relativePath: item.relativePath, page: item.page })
        else if (item.sheet) setFocused({ relativePath: item.relativePath, sheet: item.sheet, row: 1, column: 1 })
      }
      return
    }
    if (item.source === 'attachment' && item.uploadId) {
      setActiveVisual(null)
      setPicked({ botId: item.botId, uploadId: item.uploadId, name: item.name, entryId: item.entryId })
      return
    }
    if (item.source === 'sharedFile' && item.uploadId && item.entryId && item.sha256) {
      setActiveVisual(null)
      setPicked({
        botId: item.botId,
        uploadId: item.uploadId,
        name: item.name,
        entryId: item.entryId,
        shared: { entryId: item.entryId, size: item.size ?? 0, sha256: item.sha256 },
        source: 'shared-files',
      })
    }
  }, [])

  const dragGalleryItem = useCallback((item: GalleryItem, event: DragEvent<HTMLElement>) => {
    if (item.source === 'verifiedFile' && item.relativePath) {
      event.preventDefault()
      event.dataTransfer.effectAllowed = 'copy'
      void prepareAndStartFileDrag(`ws:${botId}:${item.relativePath}`, async () => {
        const client = await store.ready()
        return prepareWorkspaceDragSource((bId, rel) => client.previewRaw(bId, rel), botId, item.relativePath!, item.name)
      }).catch(() => undefined)
      return
    }
    if (item.source === 'sharedFile' && item.uploadId && item.entryId && item.sha256) {
      event.preventDefault()
      event.dataTransfer.effectAllowed = 'copy'
      const shared: SharedFile = {
        id: item.uploadId,
        name: item.name,
        size: item.size ?? 0,
        sha256: item.sha256,
      }
      void prepareAndStartFileDrag(`shared:${item.sha256}`, () =>
        prepareSharedDragSource((f, eid) => store.sharedFileData(f, eid), shared, item.entryId!),
      ).catch(() => undefined)
    }
  }, [botId, store])

  const stepGallery = useCallback((direction: -1 | 1) => {
    if (!galleryItems.length) return
    const currentIdx = activeGalleryKey ? galleryItems.findIndex((item) => item.key === activeGalleryKey) : 0
    const nextIdx = stepGalleryIndex(currentIdx < 0 ? 0 : currentIdx, direction, galleryItems.length)
    const nextItem = galleryItems[nextIdx]
    if (nextItem) openGalleryItem(nextItem)
  }, [activeGalleryKey, galleryItems, openGalleryItem])

  // Keyboard ArrowLeft/ArrowRight navigation gated by `shouldYieldGalleryArrowKey`.
  useEffect(() => {
    const el = panelRef.current
    if (!el || galleryItems.length <= 1) return
    const onKeyDown = (event: KeyboardEvent) => {
      const sel = typeof window !== 'undefined' ? window.getSelection()?.toString() ?? '' : ''
      const activeEl = document.activeElement as HTMLElement | null
      const strip = galleryStripRef.current
      if (shouldYieldGalleryArrowKey({
        key: event.key,
        altKey: event.altKey,
        ctrlKey: event.ctrlKey,
        metaKey: event.metaKey,
        shiftKey: event.shiftKey,
        defaultPrevented: event.defaultPrevented,
        selectionText: sel,
        activeElement: activeEl
          ? {
              tagName: activeEl.tagName,
              isContentEditable: activeEl.isContentEditable,
              contentEditable: activeEl.getAttribute('contenteditable'),
            }
          : null,
        horizontalScrollContainer: strip
          ? { scrollWidth: strip.scrollWidth, clientWidth: strip.clientWidth }
          : null,
      })) {
        return
      }
      event.preventDefault()
      stepGallery(event.key === 'ArrowLeft' ? -1 : 1)
    }
    el.addEventListener('keydown', onKeyDown)
    return () => el.removeEventListener('keydown', onKeyDown)
  }, [galleryItems.length, stepGallery])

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
    if (activeVisual) {
      blob = new Blob([activeVisual.html], { type: 'text/html;charset=utf-8' })
    } else if (shown?.kind === 'pdf') {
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
  }, [activeVisual, shown, shownFile])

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
    const htmlContent = activeVisual?.html ?? (shown?.kind === 'html' ? shown.content : null)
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
        onDownload={shown || activeVisual ? handleDownload : undefined}
        onClose={onClose}
      />

      {galleryItems.length > 0 || (chatTargets && chatTargets.length > 0) ? (
        <div className="preview-tabs-row">
          <button
            type="button"
            className={`preview-gallery-toggle ${galleryOpen ? 'active' : ''}`}
            title={tr('Files')}
            onClick={() => setGalleryOpen((v) => !v)}
          >
            <Icon name="folder" size={12} />
            <span>{tr('{count} files').replace('{count}', String(galleryItems.length || chatTargets?.length || 0))}</span>
          </button>
          {galleryOpen ? (
            <>
              <div ref={galleryStripRef} className="preview-tabs">
                {galleryItems.length
                  ? galleryItems.map((item) => (
                    <button
                      key={item.key}
                      type="button"
                      draggable={item.source === 'verifiedFile' || item.source === 'sharedFile'}
                      className={item.key === activeGalleryKey ? 'active' : ''}
                      title={item.relativePath ?? item.name}
                      onClick={() => openGalleryItem(item)}
                      onDragStart={(e) => dragGalleryItem(item, e)}
                    >
                      <Icon
                        name={item.kind === 'sheet' ? 'tablecells' : item.kind === 'html' ? 'globe' : 'doc.text'}
                        size={12}
                      />
                      <span>{item.name}</span>
                    </button>
                  ))
                  : chatTargets?.map((item) => (
                    <button key={attachmentKeyOf(item)} type="button" className={item === picked ? 'active' : ''} onClick={() => setPicked(item)}>
                      <Icon name={/\.(xlsx|xls|csv|tsv)$/i.test(item.name) ? 'tablecells' : 'doc.text'} size={12} />
                      <span>{item.name}</span>
                    </button>
                  ))}
              </div>
              {galleryItems.length > 1 ? (
                <div className="preview-gallery-nav">
                  <button type="button" className="preview-tb-btn" aria-label="‹" onClick={() => stepGallery(-1)}>
                    <Icon name="chevron.left" size={11} />
                  </button>
                  <button type="button" className="preview-tb-btn" aria-label="›" onClick={() => stepGallery(1)}>
                    <Icon name="chevron.right" size={11} />
                  </button>
                </div>
              ) : null}
            </>
          ) : null}
        </div>
      ) : null}

      {error ? <div className="preview-error">{error}</div> : null}

      <div className={`preview-scroll ${isPagedStage || shownFile?.kind === 'html' ? 'preview-scroll-stage' : ''}`}>
        {!shownTarget && !shownFile && !activeVisual ? (
          <div className="preview-empty">{chatTargets?.length ? tr('Choose a file from this chat to preview it.') : chatTargets ? tr('No files in this chat to preview.') : tr('No previewable files in this workspace')}</div>
        ) : null}
        {shownTarget && !shown && !error && !activeVisual ? <div className="preview-empty">{tr('Loading…')}</div> : null}
        {!activeVisual && shownFile && isTextTab(shownFile) && !(shown && 'content' in shown && /\.(csv|tsv)$/i.test(shownFile.name)) ? renderDocument() : null}
        {!activeVisual && shownFile && ((isTextTab(shownFile) && shown && 'content' in shown && /\.(csv|tsv)$/i.test(shownFile.name)) || shownFile.kind === 'sheet') ? renderSheet() : null}
        {!activeVisual && shown?.kind === 'docx' ? renderDocx() : null}
        {!activeVisual && shown?.kind === 'pdf' ? renderPdf() : null}
        {(activeVisual || shown?.kind === 'html') ? renderHtml() : null}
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
