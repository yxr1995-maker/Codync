import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type CSSProperties } from 'react'
import {
  decodeBase64Bytes,
  isDocxName,
  isTextTab,
  parseDelimited,
  type AttachmentPreviewTarget,
  type DocLayoutCheckResult,
  type DocRevisionRecord,
  type PreviewContent,
  type PreviewFile,
  type PreviewFocus,
  type PreviewLayoutIssue,
  type PreviewSheet,
} from '@shared/preview'
import {
  annotationLocation,
  decodeWireAnchor,
  encodeAnchorForWire,
  type PreviewAnnotation,
  type PreviewAnnotationScreenshot,
  type PreviewPageAnchor,
  type PreviewVisualAnchor,
} from '@shared/preview-annotations'
import { type SharedFile } from '@shared/models'
import { canOpenAttachmentPreview } from '@shared/plugin-slots'
import { Button, DropdownMenu, TabChoice } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import { Dialog, DialogField } from '../../components/Overlay'
import { Text } from '../../components/Text'
import { useCopied } from '../../lib/use-copied'
import { useAppLanguage, useTr } from '../../lib/use-language'
import { useStore } from '../../store/context'
import { addPendingReviewNotes } from './review-note-drafts'
import { DocxPreviewStage } from './DocxPreviewStage'
import { PdfPreviewCanvas } from './PdfPreviewCanvas'
import { PreviewSelectionPopover, PreviewToolbar, type PreviewZoomMode, usePreviewAnnotateShortcut } from './PreviewToolbar'
import { SandboxedHtmlFrame } from './SandboxedHtmlFrame'
import { VisualCard } from './VisualCard'
import { attachmentPreviewFromBytes, attachmentPreviewKind, loadAttachmentPreview } from './attachment-preview'
import { canonicalAnnotationFileId } from './drag-out.ts'
import type { GalleryItem } from './gallery-items'
import { collectPreviewGalleryItems, galleryItemDetail } from './preview-document-menu'
import {
  attachmentDocumentId,
  isDocumentReadOnly,
  isTemplateWorkspacePath,
  usePreviewWorkbench,
  workspaceDocumentId,
  type DocumentRole,
  type PreviewDocument,
  type VisualPreviewTarget,
} from './preview-workbench'
import { DocContextRail, DocDiffView, DocLayoutCheckPanel, DocRewritePopover, DocTemplateFillSheet } from './DocWorkbenchPanels'
import {
  applyDocxSelectionReplacement,
  applyLocalTextRewrite,
  buildSourceAnchorLink,
  findMatchingDocxParagraphIndex,
  findReferenceComparePartner,
  isTemplateImportConflictError,
  sanitizeDocxLeafName,
  suggestUniqueTemplateName,
} from './doc-workbench-utils'
import { buildPagedDocumentPages, buildPrintableDocumentHtml } from './paged-document'
import {
  countVisualTargetAnnotations,
  htmlChartAnchor,
  imagePreviewAnchor,
  sanitizeAnnotationFileName,
  sanitizeAnnotationRelativePath,
  visualCardFileId,
  visualCardTypeLabelKey,
  visualCardWholeAnchor,
} from './visual-preview-adapter'
import { visualToPlainText, type PickSendFn } from './visual-cards'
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
  documentId?: string | null
  initialPath?: string | null
  focus?: PreviewFocus | null
  attachment?: AttachmentPreviewTarget | null
  visual?: VisualPreviewTarget | null
  onSelectFile?: (path: string) => void
  onSelectGalleryItem?: (item: GalleryItem) => void
  onOpenPreview?: (target: string) => void
  onSendToSideAsk?: (quoteText: string) => void
  onDraft?: (text: string) => void
  onSend?: PickSendFn
  pickSent?: boolean
  onMarkPickSent?: () => void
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
  return encodeAnchorForWire(anchor)
}

function parsePersistedAnnotation(raw: Record<string, unknown>): PreviewAnnotation | null {
  const id = typeof raw.id === 'string' ? raw.id : ''
  const fileId = typeof raw.fileId === 'string' ? raw.fileId : ''
  const fileName = typeof raw.fileName === 'string' ? raw.fileName : fileId
  const relativePath = typeof raw.relativePath === 'string' ? raw.relativePath : fileName
  const body = typeof raw.body === 'string' ? raw.body : ''
  const anchor = decodeWireAnchor(raw.anchor)
  if (!id || !fileId || !body || !anchor) return null
  return { id, fileId, fileName, relativePath, anchor, body }
}

/** Single-instance right-hand preview workbench: native stages, annotations, and chat draft reflow. */
export const PreviewPanel = memo(function PreviewPanel({
  botId,
  tabId = null,
  documentId = null,
  initialPath = null,
  focus = null,
  attachment = null,
  visual = null,
  onSelectFile,
  onSelectGalleryItem,
  onOpenPreview,
  onSendToSideAsk,
  onDraft,
  onSend,
  pickSent = false,
  onMarkPickSent,
  onClose,
}: PreviewPanelProps) {
  const tr = useTr()
  const language = useAppLanguage()
  const [copiedVisual, copyVisualPlain] = useCopied()
  const store = useStore()
  const workbench = usePreviewWorkbench()
  const panelRef = useRef<HTMLDivElement>(null)
  const sheetStageRef = useRef<HTMLDivElement>(null)
  const screenshotsRef = useRef(new Map<string, PreviewAnnotationScreenshot>())

  const [files, setFiles] = useState<PreviewFile[]>([])
  const [workspaceExpanded, setWorkspaceExpanded] = useState(false)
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
  const [highlightedVisualTarget, setHighlightedVisualTarget] = useState<string | null>(null)
  const visualHighlightTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null)
  const [notice, setNotice] = useState('')

  const clearVisualHighlight = useCallback(() => {
    if (visualHighlightTimerRef.current !== null) {
      clearTimeout(visualHighlightTimerRef.current)
      visualHighlightTimerRef.current = null
    }
    setHighlightedVisualTarget(null)
  }, [])

  useEffect(() => () => {
    if (visualHighlightTimerRef.current !== null) {
      clearTimeout(visualHighlightTimerRef.current)
      visualHighlightTimerRef.current = null
    }
  }, [])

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

  /** Document workbench state: view mode, direct editing, redline revisions, template fill, layout check, and compare. */
  const [docMode, setDocMode] = useState<'preview' | 'paged' | 'edit' | 'diff'>('preview')
  const [editorText, setEditorText] = useState('')
  const [editorDirty, setEditorDirty] = useState(false)
  const [savingEdit, setSavingEdit] = useState(false)
  const [docxParagraphEdits, setDocxParagraphEdits] = useState<Record<number, string>>({})
  const [docxMarkupMode, setDocxMarkupMode] = useState(true)
  const [revisions, setRevisions] = useState<DocRevisionRecord[]>([])
  const [selectedRevisionId, setSelectedRevisionId] = useState('')
  const [savingBaseline, setSavingBaseline] = useState(false)
  const [restoringRevision, setRestoringRevision] = useState(false)
  const [templateSheetOpen, setTemplateSheetOpen] = useState(false)
  const [layoutDrawerOpen, setLayoutDrawerOpen] = useState(false)
  const [docxDomIssues, setDocxDomIssues] = useState<PreviewLayoutIssue[]>([])
  const [hostLayoutResult, setHostLayoutResult] = useState<DocLayoutCheckResult | null>(null)
  const [checkingLayout, setCheckingLayout] = useState(false)
  const [exporting, setExporting] = useState(false)
  const [templateRenamePrompt, setTemplateRenamePrompt] = useState<{
    originalLeaf: string
    nextName: string
    dataBase64: string
    error: string
  } | null>(null)
  const [importingTemplate, setImportingTemplate] = useState(false)
  const [compareOpen, setCompareOpen] = useState(false)
  const [selectedCompareId, setSelectedCompareId] = useState<string | null>(null)
  const [compareContent, setCompareContent] = useState<PreviewContent | null>(null)
  const docxPrintHtmlRef = useRef('')
  const pagedViewportRef = useRef<HTMLDivElement>(null)
  const docContentRef = useRef<HTMLDivElement>(null)
  const docMouseDownInsideRef = useRef(false)
  const autoCheckLayoutPathRef = useRef<string | null>(null)
  const [highlightedLine, setHighlightedLine] = useState<number | null>(null)
  const [docTextSelection, setDocTextSelection] = useState<{
    selectedText: string
    lineNumber?: number
    popoverX: number
    popoverY: number
    bottomY: number
    anchorRect: RectBoxPx
  } | null>(null)
  const [rewriteTarget, setRewriteTarget] = useState<{
    selectedText: string
    lineNumber?: number
    paragraphIndex?: number
    anchorRect?: RectBoxPx
  } | null>(null)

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
    if (!visual) return
    setActivePath(null)
    setContent(null)
    setError('')
    setPending(null)
  }, [visual])

  useEffect(() => {
    if (!initialPath) return
    setFocused(null)
    setActivePath(initialPath)
  }, [initialPath])

  useEffect(() => {
    if (!focus) return
    setFocused(focus)
    if (!('visual' in focus)) setActivePath(focus.relativePath)
    if ('sheet' in focus) {
      setError('')
      setSelectedCell({ row: Math.max(1, focus.row), column: Math.max(0, focus.column - 1) })
    }
  }, [focus])

  useEffect(() => {
    const onReload = (event: Event) => {
      const detail = (event as CustomEvent<{ botId?: string; relativePath?: string }>).detail
      if (detail?.botId === botId && detail?.relativePath === activePath) {
        setReloadNonce((n) => n + 1)
      }
    }
    window.addEventListener('codync:preview-reload', onReload)
    return () => window.removeEventListener('codync:preview-reload', onReload)
  }, [activePath, botId])

  useEffect(() => {
    clearVisualHighlight()
  }, [activePath, attachment, visual, clearVisualHighlight])

  useEffect(() => {
    setWorkspaceExpanded(false)
  }, [botId, tabId])

  useEffect(() => {
    let alive = true
    void store.ready().then((client) => client.previewRoles(botId)).then((res) => {
      if (alive && res?.roles) workbench.hydrateHostRoles(botId, res.roles)
    }).catch(() => undefined)
    return () => { alive = false }
  }, [botId, store, workbench])

  // Load workspace previewable files only when preview opens without a specific attachment, visual, or initial path.
  useEffect(() => {
    if (shownTarget || activePath || visual) {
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
    if (shownTarget || visual) return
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
    setDocMode('preview')
    setEditorDirty(false)
    setDocxParagraphEdits({})
    setHostLayoutResult(null)
    setDocxDomIssues([])
    setLayoutDrawerOpen(false)
    setRewriteTarget(null)
    setDocTextSelection(null)
    setHighlightedLine(null)
    store.ready().then((client) => client.previewRead(botId, activePath)).then((result) => {
      if (!alive) return
      setContent(result)
      if (result.kind === 'document') {
        setEditorText(result.content)
        setEditorDirty(false)
      }
      if (result.kind === 'docx' && autoCheckLayoutPathRef.current === activePath) {
        autoCheckLayoutPathRef.current = null
        setCheckingLayout(true)
        if ((result.placeholders?.length ?? 0) > 0 || (result.layoutIssues?.length ?? 0) > 0) {
          setLayoutDrawerOpen(true)
        }
        void store.ready().then((c) => c.previewLayoutCheck(botId, activePath)).then((checkRes) => {
          if (!alive) return
          setHostLayoutResult(checkRes)
          if (checkRes.issues.length > 0) setLayoutDrawerOpen(true)
        }).catch(() => undefined).finally(() => {
          if (alive) setCheckingLayout(false)
        })
      }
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
      if (target.shared || isDocxName(target.name) || attachmentPreviewKind(target.name) === 'image') return bytesPreview()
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
                    : attachmentPreviewKind(activePath) === 'image'
                      ? 'image'
                      : 'document') as PreviewFile['kind'],
            size: 0,
          }
        : undefined
    ),
    [activePath, files],
  )

  const shown = visual ? null : shownPreview(shownTarget, attachmentKey, attachmentContent, content)
  const visualFileId = visual ? visualCardFileId(botId, visual.card) : ''
  const shownFile: PreviewFile | undefined = visual
    ? { name: visual.card.title, relativePath: visualFileId, kind: 'html', size: 0 }
    : shownTarget
      ? (shown ? { name: shownTarget.name, relativePath: shownTarget.name, kind: shown.kind, size: 0 } : undefined)
      : workspaceFile

  const activeFileId = useMemo(
    () => (visual ? visualFileId : shownFile ? canonicalAnnotationFileId(shownTarget ? attachmentKey : shownFile.relativePath) : ''),
    [visual, visualFileId, shownFile, shownTarget, attachmentKey],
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
    if (!focused) return
    if ('visual' in focused) {
      const escaped = typeof CSS !== 'undefined' && typeof CSS.escape === 'function'
        ? CSS.escape(focused.target)
        : focused.target.replace(/["\\]/g, '\\$&')
      const visualTarget = panelRef.current?.querySelector(`[data-visual-target="${escaped}"]`) ?? null
      if (!visualTarget) return
      visualTarget.scrollIntoView({ block: 'center' })
      const targetId = focused.target
      if (visualHighlightTimerRef.current !== null) {
        clearTimeout(visualHighlightTimerRef.current)
      }
      setHighlightedVisualTarget(targetId)
      visualHighlightTimerRef.current = setTimeout(() => {
        visualHighlightTimerRef.current = null
        setHighlightedVisualTarget((current) => (current === targetId ? null : current))
      }, 2000)
      setFocused(null)
      return
    }
    if (focused.relativePath !== activePath) return
    let target: Element | null = null
    if ('line' in focused) {
      setHighlightedLine(focused.line)
      target = panelRef.current?.querySelector(`[data-preview-line="${focused.line}"]`) ?? null
    } else if ('paragraph' in focused) {
      if (docMode === 'edit') {
        target = panelRef.current?.querySelector(`[data-docx-paragraph="${focused.paragraph - 1}"]`) ?? null
      } else {
        setFocused(null)
        return
      }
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
  }, [activePath, docMode, shown, focused, sheetIndex, visual])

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
    const fileId = existing?.fileId ?? (visual ? visualFileId : canonicalAnnotationFileId(shownTarget ? attachmentKey : pending.file.relativePath))
    const body = pending.body.trim()
    const shot = pending.screenshotPng ?? existing?.screenshotPng ?? screenshotsRef.current.get(id)
    const wireFileName = sanitizeAnnotationFileName(pending.file.name, fileId)
    const wireRelativePath = sanitizeAnnotationRelativePath(pending.file.relativePath, fileId)
    const note: PreviewAnnotation = {
      id,
      fileId,
      fileName: wireFileName,
      relativePath: wireRelativePath,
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
        fileName: wireFileName,
        relativePath: wireRelativePath,
        anchor: toWireAnchor(note.anchor),
        body,
      }))
      .catch(() => undefined)
  }, [annotations, attachmentKey, botId, pending, shownTarget, store, visual, visualFileId])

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
    clearVisualHighlight()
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
  }, [clearVisualHighlight, shownFile])

  const handleDownload = useCallback(() => {
    if (!shownFile) return
    let blob: Blob | null = null
    let downloadName = shownFile.name
    if (visual) {
      blob = new Blob([visualToPlainText(visual.card)], { type: 'text/markdown;charset=utf-8' })
      downloadName = `${visual.card.title || 'visual-card'}.md`
    } else if (shown?.kind === 'pdf') {
      const bytes = decodeBase64Bytes(shown.data)
      blob = new Blob([bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer], { type: 'application/pdf' })
    } else if (shown?.kind === 'docx') {
      const bytes = decodeBase64Bytes(shown.data)
      blob = new Blob([bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer], { type: 'application/vnd.openxmlformats-officedocument.wordprocessingml.document' })
    } else if (shown?.kind === 'image') {
      const bytes = decodeBase64Bytes(shown.data)
      blob = new Blob([bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer], { type: shown.mimeType })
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
  }, [shown, shownFile, activeSheet?.rows, visual])

  const fileAnnotations = useMemo(
    () => annotations.filter((note) => note.fileId === activeFileId || note.relativePath === shownFile?.relativePath),
    [activeFileId, annotations, shownFile?.relativePath],
  )

  const visualAnnotatedTargets = useMemo(
    () => countVisualTargetAnnotations(fileAnnotations),
    [fileAnnotations],
  )

  const activeVisualTarget = pending && 'visual' in pending.anchor
    ? pending.anchor.target
    : highlightedVisualTarget
      ?? (focused && 'visual' in focused ? focused.target : null)

  const openVisualTargetAnnotation = useCallback((anchor: PreviewVisualAnchor, anchorRect?: RectBoxPx) => {
    if (!shownFile) return
    clearVisualHighlight()
    setPending({
      file: shownFile,
      body: '',
      anchor,
      ...(anchorRect ? { anchorRect } : {}),
    })
  }, [clearVisualHighlight, shownFile])

  const canShortcutAnnotate = Boolean(visual || shown?.kind === 'html' || shown?.kind === 'image')
  const triggerVisualOrHtmlShortcut = useCallback(() => {
    if (!shownFile) return
    if (visual) {
      openVisualTargetAnnotation(visualCardWholeAnchor(visual.card))
    } else if (shown?.kind === 'html') {
      openVisualTargetAnnotation(htmlChartAnchor(shownFile.name))
    } else if (shown?.kind === 'image') {
      openVisualTargetAnnotation(imagePreviewAnchor(shownFile.name))
    }
  }, [openVisualTargetAnnotation, shown?.kind, shownFile, visual])
  usePreviewAnnotateShortcut(canShortcutAnnotate, triggerVisualOrHtmlShortcut)

  const handleLocate = useCallback(() => {
    if (isSpreadsheet) {
      const selector = `[data-preview-cell="${selectedCell.row}-${selectedCell.column + 1}"]`
      const el = panelRef.current?.querySelector(selector) ?? panelRef.current?.querySelector('[data-preview-cell="1-1"]')
      el?.scrollIntoView({ block: 'center', inline: 'center', behavior: 'smooth' })
      return
    }
    const pages = panelRef.current?.querySelectorAll('.pdf-page-frame, section.codync-docx, .paged-doc-sheet')
    const target = pages?.[Math.max(0, currentPage - 1)]
    target?.scrollIntoView({ block: 'start', behavior: 'smooth' })
  }, [isSpreadsheet, selectedCell.row, selectedCell.column, currentPage])

  const effectiveDocId = documentId ?? (shownTarget ? attachmentDocumentId(botId, shownTarget) : activePath ? workspaceDocumentId(botId, activePath) : null)
  const docRole: DocumentRole | null = effectiveDocId ? workbench.documentRole(botId, effectiveDocId) : null
  const activeDocObj = effectiveDocId
    ? workbench.documentsFor(botId).find((d) => d.id === effectiveDocId) ?? {
        id: effectiveDocId,
        source: shownTarget ? ('attachment' as const) : visual ? ('visual' as const) : ('workspace' as const),
        path: shownTarget ? shownTarget.name : (activePath ?? ''),
      }
    : null
  const docReadOnly = isDocumentReadOnly(activeDocObj, docRole)
  const canEditWorkspaceDoc = Boolean(!shownTarget && !visual && activePath && shown && (shown.kind === 'document' || shown.kind === 'docx'))
  const isTextDocument = Boolean(!visual && shownFile && isTextTab(shownFile) && !isSpreadsheet && shown?.kind === 'document')
  const isDocxDocument = Boolean(!visual && shown?.kind === 'docx')
  const hasDocWorkbenchBar = Boolean(!visual && (isTextDocument || isDocxDocument))

  const openDocs = workbench.documentsFor(botId)
  const roleSignature = [...(workbench.roles.get(botId)?.entries() ?? [])]
    .map(([docId, role]) => `${docId}=${role}`)
    .sort()
    .join('|')
  const knownDocs = useMemo(() => {
    const byId = new Map(openDocs.map((d) => [d.id, d]))
    const prefix = `workspace:${botId}:`
    for (const [docId] of workbench.roles.get(botId) ?? []) {
      if (byId.has(docId) || !docId.startsWith(prefix)) continue
      const path = docId.slice(prefix.length)
      byId.set(docId, { id: docId, source: 'workspace', path })
    }
    for (const file of files) {
      if (!isTemplateWorkspacePath(file.relativePath)) continue
      const docId = workspaceDocumentId(botId, file.relativePath)
      if (!byId.has(docId)) byId.set(docId, { id: docId, source: 'workspace', path: file.relativePath })
    }
    return [...byId.values()]
  }, [botId, files, openDocs, roleSignature, workbench.roles])
  const comparePartner = useMemo(
    () => findReferenceComparePartner(knownDocs, effectiveDocId, (id) => workbench.documentRole(botId, id), selectedCompareId),
    [botId, effectiveDocId, knownDocs, roleSignature, selectedCompareId, workbench],
  )
  const activeDraftDoc = useMemo(
    () => knownDocs.find((d) => workbench.documentRole(botId, d.id) === 'draft') ?? workbench.activeDraftDocument(botId),
    [botId, knownDocs, roleSignature, workbench],
  )
  const referenceDocs = useMemo(
    () => knownDocs.filter((d) => d.id !== activeDraftDoc?.id && (d.source !== 'workspace' || workbench.documentRole(botId, d.id) === 'reference')),
    [activeDraftDoc?.id, botId, knownDocs, roleSignature, workbench],
  )
  const templateDocs = useMemo(
    () => knownDocs.filter((d) => workbench.documentRole(botId, d.id) === 'template'),
    [botId, knownDocs, roleSignature, workbench],
  )

  const assignWorkspaceRole = useCallback((docId: string, relPath: string | null, role: DocumentRole | null) => {
    const prev = workbench.documentRole(botId, docId)
    workbench.setDocumentRole(botId, docId, role)
    if (!relPath) return
    void store.ready().then((client) => client.previewSetRole(botId, relPath, role)).then((res) => {
      if (res?.roles) workbench.hydrateHostRoles(botId, res.roles)
    }).catch((err) => {
      workbench.setDocumentRole(botId, docId, prev)
      if (!isUnknownMethodError(err)) setError(err instanceof Error ? err.message : String(err))
    })
  }, [botId, store, workbench])

  const openWorkbenchDoc = useCallback((doc: PreviewDocument) => {
    if (doc.source === 'workspace') {
      if (tabId && onSelectFile) onSelectFile(doc.path)
      else {
        workbench.openDocument(botId, doc)
        setActivePath(doc.path)
      }
    } else {
      workbench.openDocument(botId, doc)
    }
  }, [botId, onSelectFile, tabId, workbench])

  const completeTemplateImport = useCallback((rel: string) => {
    workbench.setDocumentRole(botId, workspaceDocumentId(botId, rel), 'template')
    void store.ready().then((c) => c.previewSetRole(botId, rel, 'template')).catch(() => undefined)
    openFile(rel)
    setTemplateSheetOpen(true)
    setNotice(tr('Imported template {name}').replace('{name}', rel))
  }, [botId, openFile, store, tr, workbench])

  const collectKnownTemplatePaths = useCallback(async (extraConflictLeaf?: string): Promise<string[]> => {
    const paths = new Set<string>(files.map((f) => f.relativePath))
    for (const doc of workbench.documentsFor(botId)) paths.add(doc.path)
    for (const doc of workbench.tabs.get(botId)?.values() ?? []) {
      if (doc) paths.add(doc.path)
    }
    if (extraConflictLeaf) paths.add(`templates/${extraConflictLeaf}`)
    try {
      const client = await store.ready()
      const listed = await client.previewFiles(botId)
      for (const f of listed.files) paths.add(f.relativePath)
    } catch (err) {
      console.warn('PreviewPanel: failed to list workspace files before template rename', err)
    }
    return [...paths]
  }, [botId, files, store, workbench])

  const handleImportTemplate = useCallback(async () => {
    try {
      const picked = await window.codync.previews.pickDocx()
      if (!picked) return
      const client = await store.ready()
      const cleanLeaf = sanitizeDocxLeafName(picked.filename) ?? 'template.docx'
      try {
        const imported = await client.previewImportDocx(botId, cleanLeaf, picked.dataBase64, `templates/${cleanLeaf}`)
        completeTemplateImport(imported.relativePath)
      } catch (err) {
        if (!isTemplateImportConflictError(err)) throw err
        const knownPaths = await collectKnownTemplatePaths(cleanLeaf)
        const suggested = suggestUniqueTemplateName(cleanLeaf, knownPaths)
        setError('')
        setTemplateRenamePrompt({
          originalLeaf: cleanLeaf,
          nextName: suggested,
          dataBase64: picked.dataBase64,
          error: '',
        })
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    }
  }, [botId, collectKnownTemplatePaths, completeTemplateImport, store])

  const confirmTemplateRename = useCallback(async (snapshot: {
    originalLeaf: string
    nextName: string
    dataBase64: string
  }) => {
    const sanitized = sanitizeDocxLeafName(snapshot.nextName)
    if (!sanitized) {
      setTemplateRenamePrompt({
        ...snapshot,
        error: tr('Enter a valid .docx file name.'),
      })
      return
    }
    setImportingTemplate(true)
    try {
      const client = await store.ready()
      const imported = await client.previewImportDocx(botId, sanitized, snapshot.dataBase64, `templates/${sanitized}`)
      setTemplateRenamePrompt(null)
      completeTemplateImport(imported.relativePath)
    } catch (err) {
      if (isTemplateImportConflictError(err)) {
        const knownPaths = await collectKnownTemplatePaths(sanitized)
        const suggested = suggestUniqueTemplateName(sanitized, knownPaths)
        setTemplateRenamePrompt({
          originalLeaf: snapshot.originalLeaf,
          nextName: suggested,
          dataBase64: snapshot.dataBase64,
          error: tr('"{name}" already exists. Try a different file name.').replace('{name}', sanitized),
        })
      } else {
        setTemplateRenamePrompt({
          ...snapshot,
          error: err instanceof Error ? err.message : String(err),
        })
      }
    } finally {
      setImportingTemplate(false)
    }
  }, [botId, collectKnownTemplatePaths, completeTemplateImport, store, tr])

  useEffect(() => {
    if (!compareOpen || !comparePartner || comparePartner.source !== 'workspace') {
      setCompareContent(null)
      return
    }
    let alive = true
    void store.ready().then((client) => client.previewRead(botId, comparePartner.path)).then((res) => {
      if (alive) setCompareContent(res)
    }).catch(() => {
      if (alive) setCompareContent(null)
    })
    return () => { alive = false }
  }, [botId, compareOpen, comparePartner, store])

  const loadRevisions = useCallback(async () => {
    if (!activePath || shownTarget || visual) return
    try {
      const client = await store.ready()
      const res = await client.previewRevisions(botId, activePath)
      setRevisions(res.revisions)
      setSelectedRevisionId((prev) => (res.revisions.some((r) => r.id === prev) ? prev : (res.revisions[0]?.id ?? '')))
    } catch (err) {
      if (!isUnknownMethodError(err)) setError(String(err))
    }
  }, [activePath, botId, shownTarget, store, visual])

  useEffect(() => {
    if (docMode === 'diff' && activePath && !shownTarget && !visual) {
      void loadRevisions()
    }
  }, [activePath, docMode, loadRevisions, shownTarget, visual])

  const saveTextDocument = useCallback(async (nextContent: string, label?: string) => {
    if (!activePath || docReadOnly || shown?.kind !== 'document') return
    setSavingEdit(true)
    setError('')
    try {
      const client = await store.ready()
      const res = await client.previewWrite(botId, activePath, nextContent, {
        ...(shown.sha256 ? { baseSha256: shown.sha256 } : {}),
        ...(label ? { revisionLabel: label } : {}),
      })
      setContent({ relativePath: activePath, kind: 'document', content: nextContent, sha256: res.sha256 })
      setEditorText(nextContent)
      setEditorDirty(false)
      setNotice(tr('Saved'))
      void loadRevisions()
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    } finally {
      setSavingEdit(false)
    }
  }, [activePath, botId, docReadOnly, loadRevisions, shown, store, tr])

  const saveDocxParagraphEdits = useCallback(async () => {
    if (!activePath || docReadOnly || shown?.kind !== 'docx') return
    const paragraphs = shown.paragraphs ?? []
    const patches = Object.entries(docxParagraphEdits)
      .map(([idxStr, newText]) => {
        const paragraphIndex = Number(idxStr)
        const original = paragraphs.find((p) => p.index === paragraphIndex)
        if (!original || original.text === newText) return null
        return { paragraphIndex, expectedOldText: original.text, newText }
      })
      .filter((item): item is { paragraphIndex: number; expectedOldText: string; newText: string } => item !== null)
    if (!patches.length) return
    setSavingEdit(true)
    setError('')
    try {
      const client = await store.ready()
      const updated = await client.previewPatchDocx(botId, activePath, patches, {
        ...(shown.sha256 ? { baseSha256: shown.sha256 } : {}),
        revisionLabel: 'Paragraph edit',
      })
      setContent(updated)
      setDocxParagraphEdits({})
      setNotice(tr('Saved'))
      void loadRevisions()
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    } finally {
      setSavingEdit(false)
    }
  }, [activePath, botId, docReadOnly, docxParagraphEdits, loadRevisions, shown, store, tr])

  const handleSaveBaseline = useCallback(async () => {
    if (!activePath || shownTarget || visual) return
    setSavingBaseline(true)
    try {
      const client = await store.ready()
      await client.previewRevisionSave(botId, activePath, `Baseline ${new Date().toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })}`)
      await loadRevisions()
      setNotice(tr('Baseline saved'))
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    } finally {
      setSavingBaseline(false)
    }
  }, [activePath, botId, loadRevisions, shownTarget, store, tr, visual])

  const handleRestoreRevision = useCallback(async (revisionId: string) => {
    if (!activePath || docReadOnly || (shown?.kind !== 'document' && shown?.kind !== 'docx')) return
    setRestoringRevision(true)
    try {
      const client = await store.ready()
      const res = await client.previewRevisionRestore(botId, activePath, revisionId)
      if ('kind' in res && res.kind === 'docx') {
        setContent(res)
        setDocxParagraphEdits({})
      } else if ('content' in res) {
        setContent({ relativePath: activePath, kind: 'document', content: res.content, sha256: res.sha256 })
        setEditorText(res.content)
        setEditorDirty(false)
      }
      await loadRevisions()
      setNotice(tr('Restored baseline'))
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    } finally {
      setRestoringRevision(false)
    }
  }, [activePath, botId, docReadOnly, loadRevisions, shown?.kind, store, tr])

  const handleRunLayoutCheck = useCallback(async () => {
    setDocMode('preview')
    setLayoutDrawerOpen(true)
    if (!activePath || shown?.kind !== 'docx') return
    setCheckingLayout(true)
    try {
      const client = await store.ready()
      const res = await client.previewLayoutCheck(botId, activePath)
      setHostLayoutResult(res)
    } catch (err) {
      if (!isUnknownMethodError(err)) setError(String(err))
    } finally {
      setCheckingLayout(false)
    }
  }, [activePath, botId, shown?.kind, store])

  const handleExportDocx = useCallback(async () => {
    if (!shownFile || !shown) return
    setExporting(true)
    setError('')
    try {
      const client = await store.ready()
      const res = shown.kind === 'docx'
        ? { filename: shownFile.name, data: shown.data }
        : shown.kind === 'document'
          ? await client.previewExportDocx({ content: shown.content, title: shownFile.name, filename: shownFile.name })
          : activePath
            ? await client.previewExportDocx({ botId, relativePath: activePath })
            : null
      if (!res) return
      const bytes = decodeBase64Bytes(res.data)
      const saved = await window.codync.previews.saveBytes(res.filename, bytes)
      if (saved.saved) setNotice(tr('Exported {name}').replace('{name}', saved.filename ?? res.filename))
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    } finally {
      setExporting(false)
    }
  }, [activePath, botId, shown, shownFile, store, tr])

  const handleExportPdf = useCallback(async () => {
    if (!shownFile || !shown) return
    setExporting(true)
    setError('')
    try {
      if (shown.kind === 'docx') {
        const client = await store.ready()
        const hostPdf = await client.previewExportPdf(
          activePath && !shownTarget
            ? { botId, relativePath: activePath }
            : { dataBase64: shown.data, filename: shownFile.name },
        )
        if (hostPdf.supported) {
          const bytes = decodeBase64Bytes(hostPdf.data)
          const saved = await window.codync.previews.saveBytes(hostPdf.filename, bytes)
          if (saved.saved) setNotice(tr('Exported {name}').replace('{name}', saved.filename ?? hostPdf.filename))
          return
        }
        if (docxPrintHtmlRef.current) {
          const saved = await window.codync.previews.exportPdf(shownFile.name, docxPrintHtmlRef.current)
          if (saved.saved) {
            setNotice(
              tr('Exported {name} via preview print fallback (install LibreOffice for native DOCX PDF export)')
                .replace('{name}', saved.filename ?? shownFile.name),
            )
          }
          return
        }
        setError(
          hostPdf.message
            ? tr(hostPdf.message)
            : tr('LibreOffice is required to export .docx to PDF. Install LibreOffice or switch to Preview mode to use print fallback.'),
        )
        return
      }
      if (shown.kind === 'document') {
        const pages = buildPagedDocumentPages(shown.content)
        const html = buildPrintableDocumentHtml({ title: shownFile.name, pages })
        const saved = await window.codync.previews.exportPdf(shownFile.name, html)
        if (saved.saved) setNotice(tr('Exported {name}').replace('{name}', saved.filename ?? shownFile.name))
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    } finally {
      setExporting(false)
    }
  }, [activePath, botId, shown, shownFile, shownTarget, store, tr])

  const applyRewriteReplacement = useCallback(async (replacement: string) => {
    if (!rewriteTarget || docReadOnly || !activePath) return
    if (shown?.kind === 'document') {
      const next = applyLocalTextRewrite({
        content: shown.content,
        lineNumber: rewriteTarget.lineNumber,
        selectedText: rewriteTarget.selectedText,
        replacement,
      })
      if (next === null) throw new Error(tr('Could not locate selected excerpt in draft.'))
      await saveTextDocument(next, 'AI local rewrite')
      return
    }
    if (shown?.kind === 'docx') {
      const pIdx = rewriteTarget.paragraphIndex
      if (pIdx === undefined) throw new Error(tr('Could not match a single paragraph in .docx; switch to Edit paragraphs mode to adjust directly.'))
      const targetPara = (shown.paragraphs ?? []).find((p) => p.index === pIdx)
      if (!targetPara) throw new Error(tr('Paragraph not found.'))
      const nextParaText = applyDocxSelectionReplacement(targetPara.text, rewriteTarget.selectedText, replacement)
      const client = await store.ready()
      const updated = await client.previewPatchDocx(
        botId,
        activePath,
        [{ paragraphIndex: pIdx, expectedOldText: targetPara.text, newText: nextParaText }],
        { ...(shown.sha256 ? { baseSha256: shown.sha256 } : {}), revisionLabel: 'AI local rewrite' },
      )
      setContent(updated)
      setNotice(tr('Applied rewrite to draft'))
      void loadRevisions()
    }
  }, [activePath, botId, docReadOnly, loadRevisions, rewriteTarget, saveTextDocument, shown, store, tr])

  const pagedDocPages = useMemo(
    () => (shown?.kind === 'document' && docMode === 'paged' ? buildPagedDocumentPages(shown.content) : []),
    [docMode, shown],
  )

  const captureDocumentTextSelection = useCallback((containerEl: HTMLElement | null) => {
    if (!containerEl) return
    const sel = window.getSelection()
    if (!sel || sel.rangeCount === 0 || sel.isCollapsed) {
      setDocTextSelection(null)
      return
    }
    const text = sel.toString().trim()
    if (!text) {
      setDocTextSelection(null)
      return
    }
    const range = sel.getRangeAt(0)
    const startEl = range.startContainer.nodeType === Node.ELEMENT_NODE
      ? (range.startContainer as HTMLElement)
      : range.startContainer.parentElement
    const endEl = range.endContainer.nodeType === Node.ELEMENT_NODE
      ? (range.endContainer as HTMLElement)
      : range.endContainer.parentElement
    if (!startEl || !endEl || !containerEl.contains(startEl) || !containerEl.contains(endEl)) {
      setDocTextSelection(null)
      return
    }
    const lineRow = startEl.closest('[data-preview-line]') as HTMLElement | null
    const lineNumber = lineRow ? Number(lineRow.dataset.previewLine) : undefined
    const clientRects = [...range.getClientRects()].filter((r) => r.width > 0.5 && r.height > 0.5)
    if (!clientRects.length) {
      setDocTextSelection(null)
      return
    }
    const first = clientRects[0]!
    const minLeft = Math.min(...clientRects.map((r) => r.left))
    const minTop = Math.min(...clientRects.map((r) => r.top))
    const maxRight = Math.max(...clientRects.map((r) => r.right))
    const maxBottom = Math.max(...clientRects.map((r) => r.bottom))
    setDocTextSelection({
      selectedText: text,
      ...(lineNumber && Number.isFinite(lineNumber) ? { lineNumber } : {}),
      popoverX: (minLeft + maxRight) / 2,
      popoverY: first.top - 8,
      bottomY: maxBottom,
      anchorRect: { left: minLeft, top: minTop, right: maxRight, bottom: maxBottom },
    })
  }, [])

  // Handle mouse releases slightly outside the text container if selection drag started inside it.
  useEffect(() => {
    const onWindowMouseUp = () => {
      if (!docMouseDownInsideRef.current) return
      docMouseDownInsideRef.current = false
      const target = docContentRef.current
      if (!target) return
      captureDocumentTextSelection(target)
      requestAnimationFrame(() => captureDocumentTextSelection(docContentRef.current))
    }
    window.addEventListener('mouseup', onWindowMouseUp)
    return () => window.removeEventListener('mouseup', onWindowMouseUp)
  }, [captureDocumentTextSelection])

  // Dismiss stale selection action popover immediately when selection collapses, focus leaves,
  // user clicks outside the popover, or document/tab/mode switches.
  useEffect(() => {
    setDocTextSelection(null)
    setPending(null)
  }, [activePath, attachmentKey, docMode, tabId])

  useEffect(() => {
    if (!docTextSelection) return
    const clear = () => setDocTextSelection(null)
    const onSelectionChange = () => {
      const sel = window.getSelection()
      if (!sel || sel.rangeCount === 0 || sel.isCollapsed || !sel.toString().trim()) {
        clear()
        return
      }
      const anchorNode = sel.anchorNode
      const host = panelRef.current
      if (!anchorNode || !host || !host.contains(anchorNode)) clear()
    }
    const onPointerDown = (event: PointerEvent) => {
      const target = event.target as HTMLElement | null
      if (target?.closest('.preview-selection-popover')) return
      clear()
    }
    document.addEventListener('selectionchange', onSelectionChange)
    document.addEventListener('pointerdown', onPointerDown)
    window.addEventListener('blur', clear)
    return () => {
      document.removeEventListener('selectionchange', onSelectionChange)
      document.removeEventListener('pointerdown', onPointerDown)
      window.removeEventListener('blur', clear)
    }
  }, [docTextSelection])

  const renderDocument = () => {
    if (shown?.kind !== 'document') return null
    if (docMode === 'diff') {
      return (
        <DocDiffView
          revisions={revisions}
          selectedRevisionId={selectedRevisionId}
          onSelectRevision={setSelectedRevisionId}
          currentText={shown.content}
          canRestore={!docReadOnly}
          restoring={restoringRevision}
          savingBaseline={savingBaseline}
          onSaveBaseline={() => void handleSaveBaseline()}
          onRestoreRevision={(id) => void handleRestoreRevision(id)}
        />
      )
    }
    if (docMode === 'edit') {
      return (
        <div className="doc-editor-wrap">
          {docReadOnly ? (
            <div className="doc-readonly-banner">
              <span>{docRole === 'template' ? tr('Locked template — fill into a new document.') : tr('Reference material is read-only.')}</span>
              {canEditWorkspaceDoc && effectiveDocId && !(activePath && isTemplateWorkspacePath(activePath)) ? (
                <Button kind="secondary" onClick={() => assignWorkspaceRole(effectiveDocId, activePath, 'draft')}>
                  {tr('Set as Active Draft')}
                </Button>
              ) : null}
            </div>
          ) : (
            <div className="doc-editor-bar">
              <span className="doc-editor-status">
                {editorDirty ? tr('Unsaved changes') : tr('Saved')}
              </span>
              <div className="doc-editor-actions">
                <Button
                  kind="secondary"
                  disabled={!editorDirty || savingEdit}
                  onClick={() => {
                    setEditorText(shown.content)
                    setEditorDirty(false)
                  }}
                >
                  {tr('Discard')}
                </Button>
                <Button
                  kind="primary"
                  disabled={!editorDirty || savingEdit}
                  onClick={() => void saveTextDocument(editorText)}
                >
                  {savingEdit ? tr('Saving…') : tr('Save')}
                </Button>
              </div>
            </div>
          )}
          <textarea
            className="doc-editor-textarea"
            value={docReadOnly ? shown.content : editorText}
            readOnly={docReadOnly}
            onChange={(e) => {
              setEditorText(e.target.value)
              setEditorDirty(e.target.value !== shown.content)
            }}
            onKeyDown={(e) => {
              if (!docReadOnly && (e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 's') {
                e.preventDefault()
                if (editorDirty) void saveTextDocument(editorText)
              }
            }}
          />
        </div>
      )
    }
    if (docMode === 'paged') {
      const pagedScale = zoomMode === 'fit' ? 1 : zoomPercent
      return (
        <div className="preview-stage-shell">
          <div
            ref={(el) => {
              pagedViewportRef.current = el
              docContentRef.current = el
            }}
            className="preview-stage-viewport"
            onScroll={() => {
              const vp = pagedViewportRef.current
              if (!vp) return
              const mid = vp.getBoundingClientRect().top + vp.clientHeight * 0.35
              const sheets = [...vp.querySelectorAll('.paged-doc-sheet')]
              let best = 1
              let bestDist = Infinity
              sheets.forEach((sheet, idx) => {
                const r = sheet.getBoundingClientRect()
                const dist = Math.abs((r.top + r.bottom) / 2 - mid)
                if (dist < bestDist) {
                  bestDist = dist
                  best = idx + 1
                }
              })
              setCurrentPage(best)
            }}
            onMouseDown={() => { docMouseDownInsideRef.current = true }}
            onMouseUp={(e) => {
              docMouseDownInsideRef.current = false
              captureDocumentTextSelection(e.currentTarget)
            }}
          >
            <div className="docx-stage-content" style={{ zoom: pagedScale }}>
              {pagedDocPages.map((page) => (
                <section key={page.page} className="paged-doc-sheet">
                  <div
                    className="paged-doc-sheet-body"
                    dangerouslySetInnerHTML={{ __html: page.blocksHtml }}
                  />
                  <footer className="paged-doc-sheet-footer">
                    <span>{shownFile?.name ?? ''}</span>
                    <span>{`${page.page} / ${pagedDocPages.length}`}</span>
                  </footer>
                </section>
              ))}
            </div>
          </div>
        </div>
      )
    }

    const rows = shown.content.split('\n')
    return (
      <div className="preview-card">
        <div className="preview-stage-meta-bar">
          <span>{tr('{count} lines · {bytes} bytes').replace('{count}', String(rows.length)).replace('{bytes}', String(shown.content.length))}</span>
        </div>
        <div
          ref={docContentRef}
          className="preview-document"
          onMouseDown={() => { docMouseDownInsideRef.current = true }}
          onMouseUp={(e) => {
            docMouseDownInsideRef.current = false
            captureDocumentTextSelection(e.currentTarget)
          }}
        >
          {rows.map((line, index) => {
            const lineNumber = index + 1
            const notes = fileAnnotations.filter((note) => 'line' in note.anchor && note.anchor.line === lineNumber)
            const isHighlighted = highlightedLine === lineNumber
            return (
              <div key={lineNumber} className={`preview-line-row ${notes.length ? 'annotated' : ''} ${isHighlighted ? 'anchor-highlighted' : ''}`}>
                <div
                  data-preview-line={lineNumber}
                  className={`preview-line ${notes.length ? 'annotated' : ''}`}
                >
                  <span className="preview-line-number">{lineNumber}</span>
                  <span className="preview-line-text">{line || '\u00a0'}</span>
                  {notes.length ? <span className="preview-line-dot">{notes.length}</span> : null}
                </div>
                {line.trim() && !docReadOnly ? (
                  <button
                    type="button"
                    className="preview-line-rewrite"
                    title={tr('Rewrite')}
                    aria-label={tr('Rewrite')}
                    onClick={(event) => {
                      const rect = event.currentTarget.getBoundingClientRect()
                      setRewriteTarget({
                        selectedText: line,
                        lineNumber,
                        anchorRect: { left: rect.left, top: rect.top, right: rect.right, bottom: rect.bottom },
                      })
                    }}
                  >
                    <Icon name="sparkles" size={11} />
                  </button>
                ) : null}
              </div>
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

  const activeDocxFocusQuery = useMemo(() => {
    if (!focused || focused.relativePath !== activePath) return null
    if ('paragraph' in focused && shown?.kind === 'docx') {
      const targetPara = (shown.paragraphs ?? []).find((p) => p.index === focused.paragraph - 1)
      return focused.query ?? targetPara?.text ?? null
    }
    if ('query' in focused && focused.query) return focused.query
    return null
  }, [activePath, focused, shown])

  const renderDocx = () => {
    if (shown?.kind !== 'docx' || !shownFile) return null
    if (docMode === 'diff') {
      const currentSnap = (shown.paragraphs ?? []).map((p) => p.text).join('\n')
      return (
        <DocDiffView
          revisions={revisions}
          selectedRevisionId={selectedRevisionId}
          onSelectRevision={setSelectedRevisionId}
          currentText={currentSnap}
          docxComments={shown.comments}
          docxRevisions={shown.revisions}
          canRestore={!docReadOnly}
          restoring={restoringRevision}
          savingBaseline={savingBaseline}
          onSaveBaseline={() => void handleSaveBaseline()}
          onRestoreRevision={(id) => void handleRestoreRevision(id)}
        />
      )
    }
    if (docMode === 'edit') {
      const paragraphs = shown.paragraphs ?? []
      const dirtyCount = Object.entries(docxParagraphEdits).filter(([idx, val]) => {
        const orig = paragraphs.find((p) => p.index === Number(idx))
        return orig && orig.text !== val
      }).length
      return (
        <div className="doc-editor-wrap">
          {docReadOnly ? (
            <div className="doc-readonly-banner">
              <span>
                {docRole === 'template'
                  ? tr('Locked template — fill placeholders into a new document.')
                  : tr('Reference material is read-only.')}
              </span>
              {canEditWorkspaceDoc && effectiveDocId ? (
                <div className="doc-editor-actions">
                  {docRole === 'template' ? (
                    <Button kind="primary" onClick={() => setTemplateSheetOpen(true)}>
                      {tr('Fill template')}
                    </Button>
                  ) : null}
                  {!(activePath && isTemplateWorkspacePath(activePath)) ? (
                    <Button kind="secondary" onClick={() => assignWorkspaceRole(effectiveDocId, activePath, 'draft')}>
                      {tr('Set as Active Draft')}
                    </Button>
                  ) : null}
                </div>
              ) : null}
            </div>
          ) : (
            <div className="doc-editor-bar">
              <span className="doc-editor-status">
                {dirtyCount > 0
                  ? tr('{count} paragraphs modified · Preserves styles & tables').replace('{count}', String(dirtyCount))
                  : tr('Edit paragraphs directly · Styles, headers & tables stay intact')}
              </span>
              <div className="doc-editor-actions">
                <Button kind="secondary" disabled={dirtyCount === 0 || savingEdit} onClick={() => setDocxParagraphEdits({})}>
                  {tr('Discard')}
                </Button>
                <Button kind="primary" disabled={dirtyCount === 0 || savingEdit} onClick={() => void saveDocxParagraphEdits()}>
                  {savingEdit ? tr('Saving…') : tr('Save')}
                </Button>
              </div>
            </div>
          )}
          <div className="docx-paragraph-list">
            {paragraphs.map((para) => {
              const value = docxParagraphEdits[para.index] ?? para.text
              const modified = value !== para.text
              const isFocusedPara = Boolean(focused && 'paragraph' in focused && focused.paragraph - 1 === para.index)
              return (
                <div key={para.index} data-docx-paragraph={para.index} className={`docx-para-row ${modified ? 'modified' : ''} ${isFocusedPara ? 'anchor-highlighted' : ''}`}>
                  <div className="docx-para-meta">
                    <span>{`P${para.index + 1}`}</span>
                    {para.style ? <span className="docx-para-tag">{para.style}</span> : null}
                    {para.inTable ? <span className="docx-para-tag">{tr('Table')}</span> : null}
                    {!docReadOnly && para.text.trim() ? (
                      <button
                        type="button"
                        className="docx-para-rewrite-btn"
                        onClick={(event) => {
                          const rect = event.currentTarget.getBoundingClientRect()
                          setRewriteTarget({
                            selectedText: value,
                            paragraphIndex: para.index,
                            anchorRect: { left: rect.left, top: rect.top, right: rect.right, bottom: rect.bottom },
                          })
                        }}
                      >
                        <Icon name="sparkles" size={11} />
                        <span>{tr('Rewrite')}</span>
                      </button>
                    ) : null}
                  </div>
                  <textarea
                    className="docx-para-input"
                    rows={Math.max(1, Math.min(6, Math.ceil(value.length / 56)))}
                    value={value}
                    readOnly={docReadOnly}
                    onChange={(e) => {
                      const nextVal = e.target.value
                      setDocxParagraphEdits((prev) => ({ ...prev, [para.index]: nextVal }))
                    }}
                    onKeyDown={(e) => {
                      if (!docReadOnly && (e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 's') {
                        e.preventDefault()
                        if (dirtyCount > 0 && !savingEdit) void saveDocxParagraphEdits()
                      }
                    }}
                  />
                </div>
              )
            })}
          </div>
        </div>
      )
    }

    const mergedLayoutIssues = hostLayoutResult?.issues?.length
      ? hostLayoutResult.issues
      : [...(shown.layoutIssues ?? []), ...docxDomIssues]

    return (
      <div className="preview-stage-host">
        <DocxPreviewStage
          relativePath={shown.relativePath}
          dataBase64={shown.data}
          comments={shown.comments}
          revisions={shown.revisions}
          markupMode={docxMarkupMode}
          proofMode={layoutDrawerOpen}
          layoutIssues={mergedLayoutIssues}
          commentsOpen={docxCommentsOpen}
          onToggleComments={() => setDocxCommentsOpen((open) => !open)}
          annotations={fileAnnotations}
          activeDraftAnchor={activeDraftAnchor}
          focusPage={activeFocusPage}
          focusQuery={activeDocxFocusQuery}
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
          onLayoutIssuesChange={setDocxDomIssues}
          onRenderedPrintHtml={(html) => { docxPrintHtmlRef.current = html }}
          onAnnotateAnchor={(anchor, anchorRect) => setPending({
            file: shownFile,
            body: '',
            anchor,
            ...(anchorRect ? { anchorRect } : {}),
          })}
          onRewriteAnchor={!docReadOnly ? (anchor, anchorRect) => {
            const sel = anchor.selectedText?.trim()
            if (!sel) return
            const pIdx = findMatchingDocxParagraphIndex(shown.paragraphs ?? [], sel, anchor.nearbyText)
            setRewriteTarget({
              selectedText: sel,
              ...(pIdx !== null ? { paragraphIndex: pIdx } : {}),
              ...(anchorRect ? { anchorRect } : {}),
            })
          } : undefined}
          onEditAnnotation={(note, anchorRect) => openEditAnnotation(note, anchorRect)}
        />
        {layoutDrawerOpen ? (
          <DocLayoutCheckPanel
            issues={shown.layoutIssues ?? docxDomIssues}
            hostResult={hostLayoutResult}
            checking={checkingLayout}
            onRecheck={() => void handleRunLayoutCheck()}
            onJumpToPage={(page) => setJumpTarget((prev) => ({ page, nonce: (prev?.nonce ?? 0) + 1 }))}
            onClose={() => setLayoutDrawerOpen(false)}
          />
        ) : null}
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
        <div className="preview-chart-bar">
          <Text size="caption" tone="secondary">
            {fileAnnotations.length
              ? tr('{count} review notes ready to send').replace('{count}', String(fileAnnotations.length))
              : tr('Click an element to annotate')}
          </Text>
          <Button
            kind="secondary"
            onClick={() => openVisualTargetAnnotation(htmlChartAnchor(shownFile.name))}
          >
            {tr('Annotate chart')}
          </Button>
        </div>
        <SandboxedHtmlFrame html={htmlContent} title={shownFile.name} />
      </div>
    )
  }

  const renderImage = () => {
    if (shown?.kind !== 'image' || !shownFile) return null
    return (
      <div className="preview-stage-host preview-image-host">
        <div className="preview-chart-bar">
          <Text size="caption" tone="secondary">{shownFile.name}</Text>
          <Button
            kind="secondary"
            onClick={() => openVisualTargetAnnotation(imagePreviewAnchor(shownFile.name))}
          >
            {tr('Annotate image')}
          </Button>
        </div>
        <div className="preview-image-stage">
          <img
            src={`data:${shown.mimeType};base64,${shown.data}`}
            alt={shownFile.name}
            draggable={false}
          />
        </div>
      </div>
    )
  }

  const renderVisual = () => {
    if (!visual || !shownFile) return null
    return (
      <div className="preview-visual-host">
        <div className="preview-chart-bar">
          <Text size="caption" tone="secondary">{tr('Click an element to annotate')}</Text>
          <div className="preview-chart-bar-actions">
            <Button kind="secondary" onClick={() => copyVisualPlain(visualToPlainText(visual.card))}>
              {tr(copiedVisual ? 'Copied' : 'Copy plain text')}
            </Button>
            <Button
              kind="secondary"
              onClick={() => openVisualTargetAnnotation(visualCardWholeAnchor(visual.card))}
            >
              {tr('Annotate')}
            </Button>
          </div>
        </div>
        <VisualCard
          card={visual.card}
          zoomed
          onOpenPreview={onOpenPreview}
          onDraft={onDraft}
          onSend={onSend}
          pickSent={pickSent}
          onMarkPickSent={onMarkPickSent}
          onAnnotateTarget={openVisualTargetAnnotation}
          annotatedTargets={visualAnnotatedTargets}
          activeTarget={activeVisualTarget}
        />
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
  }, language) : ''

  const editorPos = computeCommentEditorPosition({
    anchorRect: pending?.anchorRect,
    containerRect: panelBox,
  })

  const chatEntries = store.allEntries(botId)
  const pickerGalleryItems = useMemo(() => {
    if (!onSelectGalleryItem) return [] as GalleryItem[]
    return collectPreviewGalleryItems(chatEntries, botId, (fileName) =>
      canOpenAttachmentPreview({ plugins: store.plugins, computerId: store.computer.id, fileName }),
    )
  }, [botId, chatEntries, onSelectGalleryItem, store.computer.id, store.plugins])
  const pickerWorkspaceFiles = useMemo(() => {
    const galleryPaths = new Set(
      pickerGalleryItems
        .filter((item) => item.source === 'verifiedFile' && item.relativePath)
        .map((item) => item.relativePath),
    )
    return files.filter((file) => !galleryPaths.has(file.relativePath))
  }, [files, pickerGalleryItems])

  const isPagedStage = !visual && (shown?.kind === 'pdf' || shown?.kind === 'docx' || (shown?.kind === 'document' && docMode === 'paged'))
  const effectivePageCount = shown?.kind === 'document' && docMode === 'paged' ? pagedDocPages.length : pageCount
  const hasStageToolbar = !visual && (shown?.kind === 'pdf' || (shown?.kind === 'docx' && docMode === 'preview') || (shown?.kind === 'document' && docMode === 'paged') || isSpreadsheet)
  const pickingFile = Boolean(tabId && !shownTarget && !shownFile && !visual)
  const emptyBody = emptyPreviewBodyState({
    hasTarget: Boolean(shownTarget || visual),
    hasFile: Boolean(shownFile),
    error,
    loading: filesLoading,
    canPickFile: Boolean(tabId && (onSelectFile || onSelectGalleryItem)),
    fileCount: files.length + (onSelectGalleryItem ? pickerGalleryItems.length : 0),
  })
  const toolbarFilename = visual?.card.title ?? shownFile?.name ?? shownTarget?.name ?? tr('Preview and annotate')
  const toolbarIcon = visual ? 'chart.bar' : shown?.kind === 'image' ? 'photo' : shown?.kind === 'html' ? 'globe' : undefined
  const sheetStatusChip = visual
    ? tr(visualCardTypeLabelKey(visual.card.type))
    : isSpreadsheet && sheetList.length > 0
      ? (sheetList.length > 1
          ? `${sheetList.length} sheets`
          : `${activeSheet?.totalRows ?? activeSheetRows.length} rows`)
      : undefined

  const docxCommentsAndRevsCount = shown?.kind === 'docx'
    ? (shown.comments?.length ?? 0) + (shown.revisions?.length ?? 0)
    : 0
  const layoutIssueCount = shown?.kind === 'docx'
    ? (hostLayoutResult?.issues.length ?? shown.layoutIssues?.length ?? docxDomIssues.length)
    : 0

  const roleBadge = !visual && !pickingFile && effectiveDocId && shown ? (
    <DropdownMenu
      className={`doc-role-pill ${docRole ?? (shownTarget ? 'reference' : 'neutral')}`}
      title={tr('Document role')}
      disabled={Boolean(shownTarget)}
      items={() => {
        if (!effectiveDocId) return []
        const pathLockedTemplate = Boolean(activePath && isTemplateWorkspacePath(activePath))
        if (pathLockedTemplate) {
          return [{
            title: tr('Locked as Fixed Template'),
            icon: 'lock',
            selected: true,
            action: () => undefined,
          }]
        }
        return [
          {
            title: tr('Set as Active Draft'),
            icon: 'pencil',
            selected: docRole === 'draft',
            action: () => assignWorkspaceRole(effectiveDocId, activePath, 'draft'),
          },
          {
            title: tr('Mark as Reference (Read-only)'),
            icon: 'book',
            selected: docRole === 'reference',
            action: () => assignWorkspaceRole(effectiveDocId, activePath, 'reference'),
          },
          ...(isDocxDocument
            ? [{
                title: tr('Lock as Fixed Template'),
                icon: 'lock',
                selected: docRole === 'template',
                action: () => assignWorkspaceRole(effectiveDocId, activePath, 'template'),
              }]
            : []),
          ...(docRole
            ? [{
                title: tr('Clear role'),
                icon: 'xmark',
                divider: true,
                action: () => assignWorkspaceRole(effectiveDocId, activePath, null),
              }]
            : []),
        ]
      }}
    >
      <span>
        {shownTarget || docRole === 'reference'
          ? tr('Reference')
          : docRole === 'template'
            ? tr('Locked template')
            : docRole === 'draft'
              ? tr('Active Draft')
              : tr('Workspace')}
      </span>
      {!shownTarget ? <Icon name="chevron.down" size={9} /> : null}
    </DropdownMenu>
  ) : null

  return (
    <div ref={panelRef} className="preview-panel" tabIndex={-1}>
      {pickingFile ? null : <PreviewToolbar
        filename={toolbarFilename}
        fileIconName={toolbarIcon}
        roleBadge={roleBadge}
        statusChip={sheetStatusChip}
        pageCount={isPagedStage ? effectivePageCount : undefined}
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
        onDownload={shown || visual ? handleDownload : undefined}
        onClose={onClose}
      />}

      {hasDocWorkbenchBar && !pickingFile ? (
        <div className="doc-workbench-bar">
          <TabChoice
            label="Document mode"
            selection={docMode}
            options={[
              { id: 'preview', label: isDocxDocument ? 'Pages' : 'Preview' },
              ...(isTextDocument ? [{ id: 'paged' as const, label: 'Paged' }] : []),
              ...(canEditWorkspaceDoc ? [
                { id: 'edit' as const, label: isDocxDocument ? 'Edit paragraphs' : 'Edit' },
                { id: 'diff' as const, label: 'Diff' },
              ] : []),
            ]}
            onChange={(nextMode) => {
              if (nextMode === 'edit' && shown?.kind === 'document' && !editorDirty) {
                setEditorText(shown.content)
              }
              setDocMode(nextMode)
            }}
          />

          <div className="doc-workbench-actions">
            {isDocxDocument && docMode === 'preview' ? (
              <button
                type="button"
                className={`doc-wb-btn ${docxMarkupMode ? 'active' : ''}`}
                title={tr('Toggle Word markup & comments')}
                onClick={() => setDocxMarkupMode((v) => !v)}
              >
                <Icon name="eye" size={12} />
                <span>{docxMarkupMode ? tr('Markup') : tr('Clean')}</span>
              </button>
            ) : null}
            {isDocxDocument && docxCommentsAndRevsCount > 0 ? (
              <button
                type="button"
                className={`doc-wb-btn ${docxCommentsOpen ? 'active' : ''}`}
                title={tr('Comments & revisions')}
                onClick={() => setDocxCommentsOpen((v) => !v)}
              >
                <Icon name="text.bubble" size={12} />
                <span>{docxCommentsAndRevsCount}</span>
              </button>
            ) : null}
            {isDocxDocument && canEditWorkspaceDoc ? (
              <button
                type="button"
                className="doc-wb-btn"
                title={tr('Fill template')}
                onClick={() => setTemplateSheetOpen(true)}
              >
                <Icon name="doc.badge.plus" size={12} />
                <span>{tr('Template')}</span>
                {shown?.kind === 'docx' && shown.placeholders?.length ? (
                  <span className="doc-wb-badge">{shown.placeholders.length}</span>
                ) : null}
              </button>
            ) : null}
            {isDocxDocument && canEditWorkspaceDoc ? (
              <button
                type="button"
                className={`doc-wb-btn ${layoutDrawerOpen ? 'active' : ''}`}
                title={tr('Layout check')}
                onClick={() => {
                  if (layoutDrawerOpen) setLayoutDrawerOpen(false)
                  else void handleRunLayoutCheck()
                }}
              >
                <Icon name="checklist" size={12} />
                <span>{tr('Layout')}</span>
                {layoutIssueCount > 0 ? <span className="doc-wb-badge warn">{layoutIssueCount}</span> : null}
              </button>
            ) : null}
            {comparePartner ? (
              <button
                type="button"
                className={`doc-wb-btn ${compareOpen ? 'active' : ''}`}
                title={tr('Compare reference')}
                onClick={() => setCompareOpen((v) => !v)}
              >
                <Icon name="rectangle.split.1x2" size={12} />
                <span>{tr('Compare')}</span>
              </button>
            ) : null}
            <DropdownMenu
              className="doc-wb-btn"
              title={tr('Export')}
              disabled={exporting}
              items={() => [
                {
                  title: tr('Export as .docx'),
                  icon: 'doc.text',
                  action: () => void handleExportDocx(),
                },
                {
                  title: tr('Export as .pdf'),
                  icon: 'doc.richtext',
                  action: () => void handleExportPdf(),
                },
              ]}
            >
              <Icon name="square.and.arrow.up" size={12} />
              <span>{exporting ? tr('Exporting…') : tr('Export')}</span>
            </DropdownMenu>
          </div>
        </div>
      ) : null}

      {!visual && !pickingFile ? (
        <DocContextRail
          activeDraft={activeDraftDoc}
          currentDocId={effectiveDocId}
          canPinCurrentAsDraft={Boolean(canEditWorkspaceDoc && effectiveDocId && docRole !== 'draft')}
          references={referenceDocs}
          templates={templateDocs}
          comparePartnerId={comparePartner?.id ?? null}
          compareOpen={compareOpen}
          onSelectDoc={openWorkbenchDoc}
          onCompareDoc={(doc) => {
            if (compareOpen && comparePartner?.id === doc.id) {
              setCompareOpen(false)
            } else {
              setSelectedCompareId(doc.id)
              setCompareOpen(true)
            }
          }}
          onPinCurrentAsDraft={() => {
            if (effectiveDocId && !(activePath && isTemplateWorkspacePath(activePath))) {
              assignWorkspaceRole(effectiveDocId, activePath, 'draft')
            }
          }}
          onImportTemplate={canEditWorkspaceDoc ? () => void handleImportTemplate() : undefined}
          getRole={(id) => workbench.documentRole(botId, id)}
        />
      ) : null}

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

      <div className={`preview-scroll ${isPagedStage || isSpreadsheet || docMode === 'edit' || docMode === 'diff' || (!visual && (shownFile?.kind === 'html' || shown?.kind === 'image')) ? 'preview-scroll-stage' : ''} ${compareOpen && comparePartner ? 'doc-compare-split' : ''}`}>
        <div className="doc-primary-pane">
          {emptyBody === 'picker' && (onSelectFile || onSelectGalleryItem) ? (
            <div className="preview-file-picker" role="list" aria-label={tr('Preview')}>
              <div className="preview-picker-title">{tr('Choose a file from this chat to preview it.')}</div>
              {pickerGalleryItems.length > 0 && onSelectGalleryItem ? (
                <>
                  <div className="preview-picker-section">{tr('Chat gallery')}</div>
                  {pickerGalleryItems.map((item) => (
                    <button
                      key={item.key}
                      type="button"
                      role="listitem"
                      className="preview-file-choice"
                      title={item.name}
                      onClick={() => onSelectGalleryItem(item)}
                    >
                      <span>{item.name}</span>
                      <span className="preview-file-path">{tr(galleryItemDetail(item))}</span>
                    </button>
                  ))}
                </>
              ) : null}
              {pickerWorkspaceFiles.length > 0 && onSelectFile ? (
                <>
                  <button
                    type="button"
                    className="preview-picker-section preview-picker-toggle"
                    aria-expanded={workspaceExpanded}
                    onClick={() => setWorkspaceExpanded((open) => !open)}
                  >
                    <Icon name={workspaceExpanded ? 'chevron.down' : 'chevron.right'} size={10} />
                    <span>{tr('Workspace files')} ({pickerWorkspaceFiles.length})</span>
                  </button>
                  {workspaceExpanded ? (
                    <>
                      {filesTruncated ? (
                        <div className="preview-picker-notice" role="status">
                          {tr('Showing first {count} previewable files.').replace('{count}', String(files.length))}
                        </div>
                      ) : null}
                      {pickerWorkspaceFiles.map((file) => (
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
                    </>
                  ) : null}
                </>
              ) : null}
            </div>
          ) : emptyBody === 'loading' ? (
            <div className="preview-empty">{tr('Loading…')}</div>
          ) : emptyBody === 'empty' ? (
            <div className="preview-empty">{tr('No previewable files in this workspace')}</div>
          ) : null}
          {shownTarget && !shown && !error ? <div className="preview-empty">{tr('Loading…')}</div> : null}
          {visual ? renderVisual() : null}
          {!visual && shownFile && isTextTab(shownFile) && !isSpreadsheet ? renderDocument() : null}
          {!visual && shownFile && isSpreadsheet && activeSheet ? renderSheet() : null}
          {!visual && shown?.kind === 'docx' ? renderDocx() : null}
          {!visual && shown?.kind === 'pdf' ? renderPdf() : null}
          {!visual && shown?.kind === 'html' ? renderHtml() : null}
          {!visual && shown?.kind === 'image' ? renderImage() : null}
        </div>
        {compareOpen && comparePartner ? (
          <aside className="doc-compare-pane" aria-label={tr('Reference comparison')}>
            <div className="doc-compare-pane-head">
              <span className="doc-role-pill reference">{workbench.documentRole(botId, comparePartner.id) === 'draft' ? tr('Active Draft') : tr('Reference')}</span>
              <span className="doc-compare-pane-name" title={comparePartner.path}>{comparePartner.path.split(/[\\/]/).at(-1) ?? comparePartner.path}</span>
              <button type="button" className="preview-tb-btn" onClick={() => setCompareOpen(false)} aria-label={tr('Close')}>
                <Icon name="xmark" size={12} />
              </button>
            </div>
            <div className="doc-compare-pane-body">
              {compareContent?.kind === 'document' ? (
                <div className="doc-compare-lines">
                  {compareContent.content.split('\n').map((lineText, idx) => {
                    const ln = idx + 1
                    return (
                      <div key={ln} className="doc-compare-line-row">
                        <span className="doc-compare-ln">{ln}</span>
                        <span className="doc-compare-line-text">{lineText || '\u00a0'}</span>
                        {lineText.trim() && onDraft ? (
                          <button
                            type="button"
                            className="doc-compare-cite-btn"
                            title={tr('Cite source anchor')}
                            onClick={() => {
                              const cite = buildSourceAnchorLink({ relativePath: comparePartner.path, line: ln, query: lineText.trim().slice(0, 40) })
                              onDraft(cite)
                              setNotice(tr('Inserted source anchor'))
                            }}
                          >
                            <Icon name="link" size={11} />
                          </button>
                        ) : null}
                      </div>
                    )
                  })}
                </div>
              ) : compareContent?.kind === 'docx' ? (
                <div className="doc-compare-paragraphs">
                  {(compareContent.paragraphs ?? []).map((p) => (
                    <div key={p.index} className="doc-compare-line-row">
                      <span className="doc-compare-ln">{`P${p.index + 1}`}</span>
                      <p>{p.text || '\u00a0'}</p>
                      {p.text.trim() && onDraft ? (
                        <button
                          type="button"
                          className="doc-compare-cite-btn"
                          title={tr('Cite source anchor')}
                          onClick={() => {
                            const cite = buildSourceAnchorLink({ relativePath: comparePartner.path, paragraph: p.index + 1, query: p.text.trim().slice(0, 40) })
                            onDraft(cite)
                            setNotice(tr('Inserted source anchor'))
                          }}
                        >
                          <Icon name="link" size={11} />
                        </button>
                      ) : null}
                    </div>
                  ))}
                </div>
              ) : (
                <div className="preview-empty">{tr('Open workspace text or .docx reference to compare side by side.')}</div>
              )}
            </div>
          </aside>
        ) : null}
      </div>

      {pending ? (
        <div
          className="preview-comment-editor preview-popover"
          role="dialog"
          aria-label={tr('Annotation')}
          data-placement={editorPos.placement}
          style={{ left: `${editorPos.left}px`, top: `${editorPos.top}px`, width: `${editorPos.width}px` }}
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
            rows={2}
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
                  if (note.relativePath !== activePath && !shownTarget && !visual) openFile(note.relativePath)
                  openEditAnnotation(note)
                }}
              >
                {tr('Annotation')} {index + 1} · {note.fileName} · {annotationLocation(note, language)}
              </button>
              <span>{note.body}</span>
              <button type="button" className="preview-summary-delete" onClick={() => deleteAnnotation(note)}>
                {tr('Delete')}
              </button>
            </div>
          ))}
        </div>
      ) : null}
      {docTextSelection && shownFile ? (
        <PreviewSelectionPopover
          x={docTextSelection.popoverX}
          y={docTextSelection.popoverY}
          bottomY={docTextSelection.bottomY}
          hasText={Boolean(docTextSelection.selectedText)}
          onAnnotate={() => {
            const picked = docTextSelection
            setDocTextSelection(null)
            setPending({
              file: shownFile,
              body: '',
              anchor: { line: picked.lineNumber ?? 1, excerpt: picked.selectedText.slice(0, 80) },
              anchorRect: picked.anchorRect,
            })
          }}
          onRewrite={!docReadOnly && canEditWorkspaceDoc ? () => {
            const picked = docTextSelection
            setDocTextSelection(null)
            setRewriteTarget({
              selectedText: picked.selectedText,
              ...(picked.lineNumber ? { lineNumber: picked.lineNumber } : {}),
              anchorRect: picked.anchorRect,
            })
          } : undefined}
          onCopy={() => {
            window.codync.app.copy(docTextSelection.selectedText)
          }}
          onDismiss={() => {
            setDocTextSelection(null)
            window.getSelection()?.removeAllRanges()
          }}
        />
      ) : null}

      {rewriteTarget ? (
        <DocRewritePopover
          botId={botId}
          selectedText={rewriteTarget.selectedText}
          anchorRect={rewriteTarget.anchorRect}
          containerRect={panelBox}
          readOnly={docReadOnly}
          onApply={applyRewriteReplacement}
          onSendToSideAsk={onSendToSideAsk}
          onClose={() => setRewriteTarget(null)}
        />
      ) : null}

      {activePath && isDocxDocument ? (
        <DocTemplateFillSheet
          open={templateSheetOpen}
          botId={botId}
          templatePath={activePath}
          lockedTemplate={docRole === 'template'}
          onClose={() => setTemplateSheetOpen(false)}
          onFilled={(outputPath) => {
            autoCheckLayoutPathRef.current = outputPath
            assignWorkspaceRole(workspaceDocumentId(botId, outputPath), outputPath, 'draft')
            setNotice(tr('Generated {name}').replace('{name}', outputPath))
            if (onSelectFile) onSelectFile(outputPath)
            else if (onOpenPreview) onOpenPreview(outputPath)
            else setActivePath(outputPath)
          }}
        />
      ) : null}

      <Dialog
        open={templateRenamePrompt !== null}
        title={tr('Template already exists')}
        message={templateRenamePrompt
          ? tr('A locked template named "{name}" already exists. Enter a new file name to import without overwriting it.')
              .replace('{name}', templateRenamePrompt.originalLeaf)
          : undefined}
        actions={[{
          title: 'Import',
          disabled: importingTemplate || !templateRenamePrompt || sanitizeDocxLeafName(templateRenamePrompt.nextName) === null,
          action: () => {
            if (templateRenamePrompt) void confirmTemplateRename(templateRenamePrompt)
          },
        }]}
        onClose={() => setTemplateRenamePrompt(null)}
      >
        {templateRenamePrompt ? (
          <>
            <DialogField
              value={templateRenamePrompt.nextName}
              placeholder={tr('New template file name (.docx)')}
              label={tr('New template file name (.docx)')}
              onChange={(value) => setTemplateRenamePrompt((prev) => (prev ? { ...prev, nextName: value, error: '' } : prev))}
              onSubmit={() => {
                if (importingTemplate) return
                const snapshot = templateRenamePrompt
                setTemplateRenamePrompt(null)
                void confirmTemplateRename(snapshot)
              }}
            />
            {templateRenamePrompt.error ? (
              <div className="doc-rewrite-error">{templateRenamePrompt.error}</div>
            ) : null}
          </>
        ) : null}
      </Dialog>
    </div>
  )
})
