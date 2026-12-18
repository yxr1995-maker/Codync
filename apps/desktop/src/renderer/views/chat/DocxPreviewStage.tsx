import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import { renderAsync } from 'docx-preview'
import { decodeBase64Bytes, type PreviewDocxComment, type PreviewDocxRevision, type PreviewLayoutIssue } from '@shared/preview'
import {
  rectPtToPercent,
  rectPxToPt,
  type PreviewAnnotation,
  type PreviewPageAnchor,
  type PreviewPtRect,
} from '@shared/preview-annotations'
import { Icon } from '../../components/Icon'
import { useTr } from '../../lib/use-language'
import {
  PreviewContextMenu,
  PreviewSelectionPopover,
  type PreviewZoomMode,
  usePreviewAnnotateShortcut,
} from './PreviewToolbar'
import {
  anchorViewportRectFromPt,
  computeLazyThumbnailPages,
  extractDocxPageSummaryLines,
  type RectBoxPx,
} from './preview-doc-utils'

import {
  clientRectsToPageAnchor,
  computeFitScale,
  extractNearbyContext,
  findSubstringRanges,
  isSafePreviewHref,
  sanitizePreviewDomContainer,
} from './preview-stage-utils'
import { inspectDocxDomPages } from './docx-layout-check'

const PX_TO_PT = 72 / 96

interface RenderedDocxPage {
  page: number
  section: HTMLElement
  overlayHost: HTMLDivElement
  widthPx: number
  heightPx: number
  widthPt: number
  heightPt: number
}

interface SearchHit {
  page: number
  rectPt: PreviewPtRect
}

export interface DocxPreviewStageProps {
  relativePath: string
  dataBase64: string
  comments?: PreviewDocxComment[]
  revisions?: PreviewDocxRevision[]
  markupMode?: boolean
  proofMode?: boolean
  layoutIssues?: readonly PreviewLayoutIssue[]
  commentsOpen?: boolean
  onToggleComments?: () => void
  annotations?: readonly PreviewAnnotation[]
  activeDraftAnchor?: PreviewPageAnchor | null
  focusPage?: number | null
  focusQuery?: string | null
  zoomMode?: PreviewZoomMode
  zoomPercent?: number
  onZoomPercentChange?: (scale: number) => void
  searchQuery?: string
  activeMatchIndex?: number
  onSearchStatsChange?: (count: number) => void
  onPageCountChange?: (count: number) => void
  onCurrentPageChange?: (page: number) => void
  onLayoutIssuesChange?: (issues: PreviewLayoutIssue[]) => void
  onRenderedPrintHtml?: (html: string) => void
  onAnnotateAnchor?: (anchor: PreviewPageAnchor, anchorRectPx?: RectBoxPx) => void
  onRewriteAnchor?: (anchor: PreviewPageAnchor, anchorRectPx?: RectBoxPx) => void
  onEditAnnotation?: (note: PreviewAnnotation, anchorRectPx: RectBoxPx) => void
}

/**
 * Strips dangerous elements, `on*` handlers, remote CSS/font/image fetches, and unsafe links
 * from both `bodyEl` and `styleEl` rendered by `docx-preview`.
 */
export function sanitizeRenderedDocxDom(container: HTMLElement): void {
  sanitizePreviewDomContainer(container)
}

export function DocxPreviewStage({
  relativePath,
  dataBase64,
  comments = [],
  revisions = [],
  markupMode = true,
  proofMode = false,
  layoutIssues = [],
  commentsOpen = false,
  onToggleComments,
  annotations = [],
  activeDraftAnchor = null,
  focusPage = null,
  focusQuery = null,
  zoomMode = 'fit',
  zoomPercent = 1,
  onZoomPercentChange,
  searchQuery = '',
  activeMatchIndex = 0,
  onSearchStatsChange,
  onPageCountChange,
  onCurrentPageChange,
  onLayoutIssuesChange,
  onRenderedPrintHtml,
  onAnnotateAnchor,
  onRewriteAnchor,
  onEditAnnotation,
}: DocxPreviewStageProps) {
  const tr = useTr()
  const viewportRef = useRef<HTMLDivElement>(null)
  const thumbRailRef = useRef<HTMLElement>(null)
  const thumbButtonRefs = useRef(new Map<number, HTMLButtonElement>())
  const styleRef = useRef<HTMLDivElement>(null)
  const bodyRef = useRef<HTMLDivElement>(null)

  const [renderedPages, setRenderedPages] = useState<RenderedDocxPage[]>([])
  const [activePage, setActivePage] = useState(1)
  const [visibleThumbPages, setVisibleThumbPages] = useState<Set<number>>(() => new Set([1, 2]))
  const [thumbSummaries, setThumbSummaries] = useState<Record<number, string[]>>({})
  const [fitScale, setFitScale] = useState(1)
  const [loading, setLoading] = useState(true)
  const [renderError, setRenderError] = useState('')
  const [pendingSelection, setPendingSelection] = useState<{
    anchor: PreviewPageAnchor
    popoverX: number
    popoverY: number
    bottomY: number
    anchorRectPx: RectBoxPx
  } | null>(null)
  const [contextMenu, setContextMenu] = useState<{
    x: number
    y: number
    anchor: PreviewPageAnchor
  } | null>(null)
  const [searchHits, setSearchHits] = useState<SearchHit[]>([])
  const [proofPlaceholderHits, setProofPlaceholderHits] = useState<SearchHit[]>([])
  const [anchorHighlightHits, setAnchorHighlightHits] = useState<SearchHit[]>([])
  const activeHitRef = useRef<HTMLDivElement | null>(null)
  const anchorHitRef = useRef<HTMLDivElement | null>(null)

  const effectiveScale = zoomMode === 'fit' ? fitScale : zoomPercent

  useEffect(() => {
    const bodyEl = bodyRef.current
    const styleEl = styleRef.current
    if (!bodyEl || !styleEl) return
    let cancelled = false
    setLoading(true)
    setRenderError('')
    setRenderedPages([])
    setThumbSummaries({})
    setActivePage(1)
    setVisibleThumbPages(new Set([1, 2]))
    setPendingSelection(null)
    setContextMenu(null)
    bodyEl.innerHTML = ''
    styleEl.innerHTML = ''

    void (async () => {
      try {
        const bytes = decodeBase64Bytes(dataBase64)
        const buffer = bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength)
        await renderAsync(buffer, bodyEl, styleEl, {
          className: 'codync-docx',
          inWrapper: true,
          hideWrapperOnPrint: false,
          ignoreWidth: false,
          ignoreHeight: false,
          ignoreFonts: false,
          breakPages: true,
          useBase64URL: true,
          renderHeaders: true,
          renderFooters: true,
          renderFootnotes: true,
          renderEndnotes: true,
          renderComments: markupMode,
          renderChanges: markupMode,
        })
        if (cancelled) return
        sanitizeRenderedDocxDom(styleEl)
        sanitizeRenderedDocxDom(bodyEl)

        const sections = [...bodyEl.querySelectorAll('section.codync-docx')] as HTMLElement[]
        const pages: RenderedDocxPage[] = sections.map((section, index) => {
          const overlayHost = document.createElement('div')
          overlayHost.className = 'preview-page-overlay'
          section.appendChild(overlayHost)
          const widthPx = section.offsetWidth || 794
          const heightPx = section.offsetHeight || 1123
          return {
            page: index + 1,
            section,
            overlayHost,
            widthPx,
            heightPx,
            widthPt: Math.round(widthPx * PX_TO_PT * 100) / 100,
            heightPt: Math.round(heightPx * PX_TO_PT * 100) / 100,
          }
        })
        setRenderedPages(pages)
        setActivePage(pages.length > 0 ? 1 : 0)
        setVisibleThumbPages(new Set([1, Math.min(2, pages.length)]))
        onPageCountChange?.(pages.length)
        onCurrentPageChange?.(pages.length > 0 ? 1 : 0)
        onLayoutIssuesChange?.(inspectDocxDomPages(sections))
        if (onRenderedPrintHtml) {
          const printHtml = `<!DOCTYPE html><html><head><meta charset="utf-8"><style>@page{size:A4;margin:0}body{margin:0;background:#fff;}${styleEl.innerHTML} section.codync-docx{margin:0 auto !important;box-shadow:none !important;page-break-after:always;} section.codync-docx:last-child{page-break-after:auto;} .preview-page-overlay{display:none !important;}</style></head><body>${bodyEl.innerHTML}</body></html>`
          onRenderedPrintHtml(printHtml)
        }
        setLoading(false)
      } catch (err) {
        if (cancelled) return
        setRenderError(err instanceof Error ? err.message : String(err))
        setLoading(false)
      }
    })()

    return () => {
      cancelled = true
      bodyEl.innerHTML = ''
      styleEl.innerHTML = ''
    }
  }, [dataBase64, markupMode, onCurrentPageChange, onLayoutIssuesChange, onPageCountChange, onRenderedPrintHtml])

  // Track viewport width to recompute Fit Width scale cleanly without coordinate drift.
  useEffect(() => {
    const viewport = viewportRef.current
    if (!viewport || !renderedPages.length) return
    const firstWidth = renderedPages[0]?.widthPx ?? 794
    const updateFit = () => {
      const next = computeFitScale(viewport.clientWidth, firstWidth, 36)
      setFitScale(next)
      if (zoomMode === 'fit') onZoomPercentChange?.(next)
    }
    updateFit()
    const observer = new ResizeObserver(updateFit)
    observer.observe(viewport)
    return () => observer.disconnect()
  }, [renderedPages, zoomMode, onZoomPercentChange])

  // Track current page in scroll viewport.
  useEffect(() => {
    const viewport = viewportRef.current
    if (!viewport || !renderedPages.length) return
    const onScroll = () => {
      const viewRect = viewport.getBoundingClientRect()
      const midY = viewRect.top + viewRect.height * 0.35
      let bestPage = 1
      let bestDist = Infinity
      for (const p of renderedPages) {
        const r = p.section.getBoundingClientRect()
        const center = (r.top + r.bottom) / 2
        const dist = Math.abs(center - midY)
        if (dist < bestDist) {
          bestDist = dist
          bestPage = p.page
        }
      }
      setActivePage(bestPage)
      onCurrentPageChange?.(bestPage)
    }
    viewport.addEventListener('scroll', onScroll, { passive: true })
    return () => viewport.removeEventListener('scroll', onScroll)
  }, [renderedPages, onCurrentPageChange])

  // Lazy thumbnail visibility & summary extraction for multi-page DOCX documents
  useEffect(() => {
    const rail = thumbRailRef.current
    if (!rail || !renderedPages.length) return
    const observer = new IntersectionObserver(
      (entries) => {
        setVisibleThumbPages((prev) => {
          const next = new Set(prev)
          for (const entry of entries) {
            const pageNo = Number((entry.target as HTMLElement).dataset.thumbPage)
            if (Number.isInteger(pageNo) && pageNo > 0 && entry.isIntersecting) {
              next.add(pageNo)
            }
          }
          return next
        })
      },
      { root: rail, rootMargin: '200px 0px', threshold: 0.01 },
    )
    for (const p of renderedPages) {
      const btn = thumbButtonRefs.current.get(p.page)
      if (btn) observer.observe(btn)
    }
    return () => observer.disconnect()
  }, [renderedPages])

  useEffect(() => {
    if (!renderedPages.length) return
    const batch = computeLazyThumbnailPages(renderedPages.length, visibleThumbPages, 2)
    setThumbSummaries((prev) => {
      let changed = false
      const next = { ...prev }
      for (const pageNo of batch) {
        if (next[pageNo]) continue
        const page = renderedPages.find((p) => p.page === pageNo)
        if (!page) continue
        next[pageNo] = extractDocxPageSummaryLines(page.section.innerText || page.section.textContent || '', 4)
        changed = true
      }
      return changed ? next : prev
    })
  }, [renderedPages, visibleThumbPages])

  useEffect(() => {
    if (!focusPage || focusPage < 1 || !renderedPages.length) return
    const target = renderedPages.find((p) => p.page === focusPage)
    if (!target) return
    setActivePage(focusPage)
    target.section.scrollIntoView({ block: 'start', behavior: 'smooth' })
  }, [focusPage, renderedPages])

  const collectTextMatchHits = useCallback((needle: string): SearchHit[] => {
    const q = needle.trim()
    if (!q || !renderedPages.length) return []
    const hits: SearchHit[] = []
    for (const p of renderedPages) {
      const sectionRect = p.section.getBoundingClientRect()
      if (sectionRect.width <= 0 || sectionRect.height <= 0) continue
      const walker = document.createTreeWalker(p.section, NodeFilter.SHOW_TEXT, {
        acceptNode(node) {
          if (node.parentElement?.closest('.preview-page-overlay')) return NodeFilter.FILTER_REJECT
          return node.textContent ? NodeFilter.FILTER_ACCEPT : NodeFilter.FILTER_REJECT
        },
      })
      let node: Node | null
      while ((node = walker.nextNode())) {
        const text = node.textContent ?? ''
        const ranges = findSubstringRanges(text, q)
        for (const r of ranges) {
          const domRange = document.createRange()
          domRange.setStart(node, r.start)
          domRange.setEnd(node, r.end)
          for (const cr of domRange.getClientRects()) {
            if (cr.width <= 0.5 || cr.height <= 0.5) continue
            hits.push({
              page: p.page,
              rectPt: rectPxToPt(
                {
                  x: cr.left - sectionRect.left,
                  y: cr.top - sectionRect.top,
                  width: cr.width,
                  height: cr.height,
                },
                { width: sectionRect.width, height: sectionRect.height },
                { width: p.widthPt, height: p.heightPt },
              ),
            })
          }
        }
      }
    }
    return hits
  }, [renderedPages])

  const jumpToTextOnStage = useCallback((rawText: string) => {
    const probe = rawText.trim().slice(0, 48)
    if (!probe) return
    const hits = collectTextMatchHits(probe)
    if (hits.length > 0) {
      setAnchorHighlightHits(hits.slice(0, 8))
      const firstPage = hits[0]!.page
      setActivePage(firstPage)
      onCurrentPageChange?.(firstPage)
      requestAnimationFrame(() => {
        anchorHitRef.current?.scrollIntoView({ block: 'center', behavior: 'smooth' })
      })
    }
  }, [collectTextMatchHits, onCurrentPageChange])

  useEffect(() => {
    if (!focusQuery || !renderedPages.length) {
      setAnchorHighlightHits([])
      return
    }
    jumpToTextOnStage(focusQuery)
  }, [focusQuery, jumpToTextOnStage, renderedPages])

  // Visual proof check: highlight any unfilled template placeholders directly on rendered pages.
  useEffect(() => {
    if (!proofMode || !renderedPages.length) {
      setProofPlaceholderHits([])
      return
    }
    const placeholderRe = /\{\{[^}]+\}\}|【[^【】\r\n]+】|\{[A-Za-z0-9_.\-\u4e00-\u9fff ]{2,48}\}/g
    const hits: SearchHit[] = []
    for (const p of renderedPages) {
      const sectionRect = p.section.getBoundingClientRect()
      if (sectionRect.width <= 0 || sectionRect.height <= 0) continue
      const walker = document.createTreeWalker(p.section, NodeFilter.SHOW_TEXT, {
        acceptNode(node) {
          if (node.parentElement?.closest('.preview-page-overlay')) return NodeFilter.FILTER_REJECT
          return node.textContent ? NodeFilter.FILTER_ACCEPT : NodeFilter.FILTER_REJECT
        },
      })
      let node: Node | null
      while ((node = walker.nextNode())) {
        const text = node.textContent ?? ''
        let match: RegExpExecArray | null
        placeholderRe.lastIndex = 0
        while ((match = placeholderRe.exec(text)) !== null) {
          const domRange = document.createRange()
          domRange.setStart(node, match.index)
          domRange.setEnd(node, match.index + match[0].length)
          for (const cr of domRange.getClientRects()) {
            if (cr.width <= 0.5 || cr.height <= 0.5) continue
            hits.push({
              page: p.page,
              rectPt: rectPxToPt(
                {
                  x: cr.left - sectionRect.left,
                  y: cr.top - sectionRect.top,
                  width: cr.width,
                  height: cr.height,
                },
                { width: sectionRect.width, height: sectionRect.height },
                { width: p.widthPt, height: p.heightPt },
              ),
            })
          }
        }
      }
    }
    setProofPlaceholderHits(hits)
  }, [effectiveScale, proofMode, renderedPages])

  // Compute keyword search highlight boxes in physical pt coordinates inside each section.
  useEffect(() => {
    const hits = collectTextMatchHits(searchQuery)
    setSearchHits(hits)
    onSearchStatsChange?.(hits.length)
  }, [searchQuery, collectTextMatchHits, effectiveScale, onSearchStatsChange])

  useEffect(() => {
    if (!searchHits.length) return
    activeHitRef.current?.scrollIntoView({ block: 'center', behavior: 'smooth' })
  }, [activeMatchIndex, searchHits])

  const computeLiveAnchorRectPx = useCallback((anchor: PreviewPageAnchor, fallback?: RectBoxPx): RectBoxPx | undefined => {
    const pageMeta = renderedPages.find((p) => p.page === anchor.page)
    if (pageMeta && anchor.selectionRectsPt?.length) {
      const box = anchorViewportRectFromPt({
        rectsPt: anchor.selectionRectsPt,
        pagePt: { width: anchor.pageWidthPt ?? pageMeta.widthPt, height: anchor.pageHeightPt ?? pageMeta.heightPt },
        pageRectPx: pageMeta.section.getBoundingClientRect(),
      })
      if (box) return box
    }
    return fallback
  }, [renderedPages])

  const captureCurrentSelection = useCallback((): {
    anchor: PreviewPageAnchor
    popoverX: number
    popoverY: number
    bottomY: number
    anchorRectPx: RectBoxPx
  } | null => {
    const sel = window.getSelection()
    if (!sel || sel.rangeCount === 0 || sel.isCollapsed) return null
    const text = sel.toString().trim()
    if (!text) return null
    const range = sel.getRangeAt(0)
    const startEl = range.startContainer.nodeType === Node.ELEMENT_NODE
      ? (range.startContainer as HTMLElement)
      : range.startContainer.parentElement
    const section = startEl?.closest('section.codync-docx') as HTMLElement | null
    if (!section || !bodyRef.current?.contains(section)) return null
    const pageMeta = renderedPages.find((p) => p.section === section)
    if (!pageMeta) return null

    const pageRectPx = section.getBoundingClientRect()
    const clientRects = [...range.getClientRects()].filter((r) => r.width > 0.5 && r.height > 0.5)
    if (!clientRects.length || pageRectPx.width <= 0 || pageRectPx.height <= 0) return null

    const anchor = clientRectsToPageAnchor({
      page: pageMeta.page,
      pagePt: { width: pageMeta.widthPt, height: pageMeta.heightPt },
      pageRectPx,
      clientRects,
      selectedText: text,
      nearbyText: extractNearbyContext(section.textContent ?? '', text),
    })
    if (!anchor) return null
    const first = clientRects[0]!
    const minLeft = Math.min(...clientRects.map((r) => r.left))
    const minTop = Math.min(...clientRects.map((r) => r.top))
    const maxRight = Math.max(...clientRects.map((r) => r.right))
    const maxBottom = Math.max(...clientRects.map((r) => r.bottom))
    return {
      anchor,
      popoverX: (minLeft + maxRight) / 2,
      popoverY: first.top - 8,
      bottomY: maxBottom,
      anchorRectPx: { left: minLeft, top: minTop, right: maxRight, bottom: maxBottom },
    }
  }, [renderedPages])

  const handleMouseUp = useCallback(() => {
    const captured = captureCurrentSelection()
    setPendingSelection(captured)
  }, [captureCurrentSelection])

  useEffect(() => {
    if (!pendingSelection) return
    const clear = () => setPendingSelection(null)
    const onSelectionChange = () => {
      const sel = window.getSelection()
      if (!sel || sel.rangeCount === 0 || sel.isCollapsed || !sel.toString().trim()) {
        clear()
        return
      }
      const host = bodyRef.current
      if (!sel.anchorNode || !host || !host.contains(sel.anchorNode)) clear()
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
  }, [pendingSelection])

  const handleContextMenu = useCallback((event: React.MouseEvent) => {
    const targetEl = event.target as HTMLElement | null
    const section = targetEl?.closest('section.codync-docx') as HTMLElement | null
    if (!section || !bodyRef.current?.contains(section)) return
    event.preventDefault()

    const captured = captureCurrentSelection()
    if (captured) {
      setContextMenu({ x: event.clientX, y: event.clientY, anchor: captured.anchor })
      return
    }
    const pageMeta = renderedPages.find((p) => p.section === section)
    if (!pageMeta) return
    const pageRectPx = section.getBoundingClientRect()
    const ptPoint = rectPxToPt(
      {
        x: event.clientX - pageRectPx.left - 24,
        y: event.clientY - pageRectPx.top - 10,
        width: 48,
        height: 20,
      },
      { width: pageRectPx.width, height: pageRectPx.height },
      { width: pageMeta.widthPt, height: pageMeta.heightPt },
    )
    setContextMenu({
      x: event.clientX,
      y: event.clientY,
      anchor: {
        page: pageMeta.page,
        excerpt: '',
        pageWidthPt: pageMeta.widthPt,
        pageHeightPt: pageMeta.heightPt,
        selectionRectsPt: [ptPoint],
      },
    })
  }, [captureCurrentSelection, renderedPages])

  const triggerAnnotateFromShortcut = useCallback(() => {
    const captured = captureCurrentSelection() ?? pendingSelection
    if (captured) {
      onAnnotateAnchor?.(captured.anchor, computeLiveAnchorRectPx(captured.anchor, captured.anchorRectPx))
      setPendingSelection(null)
      return
    }
    const fallbackPage = renderedPages[0]
    if (fallbackPage) {
      onAnnotateAnchor?.({
        page: fallbackPage.page,
        excerpt: '',
        pageWidthPt: fallbackPage.widthPt,
        pageHeightPt: fallbackPage.heightPt,
      })
    }
  }, [captureCurrentSelection, pendingSelection, onAnnotateAnchor, renderedPages])

  usePreviewAnnotateShortcut(Boolean(onAnnotateAnchor), triggerAnnotateFromShortcut)

  const handleLinkClick = useCallback((event: React.MouseEvent) => {
    const anchorEl = (event.target as HTMLElement | null)?.closest('a')
    if (!anchorEl) return
    const href = anchorEl.getAttribute('href')
    if (!href || !isSafePreviewHref(href)) {
      event.preventDefault()
      return
    }
    if (href.startsWith('#')) {
      event.preventDefault()
      const rawFragment = href.slice(1)
      let targetId: string
      try {
        targetId = decodeURIComponent(rawFragment)
      } catch {
        targetId = rawFragment
      }
      const escaped = typeof CSS !== 'undefined' && typeof CSS.escape === 'function' ? CSS.escape(targetId) : targetId
      const target = bodyRef.current?.querySelector(`[id="${escaped}"], a[name="${escaped}"]`)
      target?.scrollIntoView({ behavior: 'smooth', block: 'center' })
      return
    }
    event.preventDefault()
    window.codync.app.openExternal(href)
  }, [])

  const docAnnotations = useMemo(
    () => annotations.filter((a) => a.relativePath === relativePath || a.fileId === relativePath),
    [annotations, relativePath],
  )

  const jumpToPage = useCallback((pageNo: number) => {
    const target = renderedPages.find((p) => p.page === pageNo)
    if (!target) return
    setActivePage(pageNo)
    onCurrentPageChange?.(pageNo)
    target.section.scrollIntoView({ block: 'start', behavior: 'smooth' })
  }, [renderedPages, onCurrentPageChange])

  const activeHighlightAnchor = pendingSelection?.anchor ?? activeDraftAnchor

  return (
    <div className="preview-stage-shell" data-markup-mode={markupMode ? 'on' : 'off'} data-proof-mode={proofMode ? 'on' : 'off'}>
      <div className="preview-stage-body">
        {renderedPages.length > 0 ? (
          <aside ref={thumbRailRef} className="preview-thumb-rail" aria-label="Page thumbnails">
            {renderedPages.map((p) => {
              const isActive = p.page === activePage
              const hasIssue = layoutIssues.some((issue) => issue.page === p.page)
              const lines = thumbSummaries[p.page]
              return (
                <button
                  key={p.page}
                  ref={(el) => {
                    if (el) thumbButtonRefs.current.set(p.page, el)
                    else thumbButtonRefs.current.delete(p.page)
                  }}
                  type="button"
                  data-thumb-page={p.page}
                  className={`${isActive ? 'preview-thumb active' : 'preview-thumb'} ${hasIssue ? 'has-issue' : ''}`}
                  aria-current={isActive ? 'page' : undefined}
                  onClick={() => jumpToPage(p.page)}
                >
                  <span className="preview-thumb-num">
                    {p.page}
                    {hasIssue ? <span className="doc-thumb-issue-dot" title={tr('Layout issue')} /> : null}
                  </span>
                  <span className="preview-thumb-sheet preview-thumb-sheet-docx">
                    {lines && lines.length > 0 ? (
                      lines.map((line, idx) => (
                        <span key={idx} className={idx === 0 ? 'preview-thumb-line heading' : 'preview-thumb-line'}>
                          {line}
                        </span>
                      ))
                    ) : (
                      <>
                        <i /><i /><i /><i /><i /><i />
                      </>
                    )}
                  </span>
                </button>
              )
            })}
          </aside>
        ) : null}

        <div
          ref={viewportRef}
          className="preview-stage-viewport"
          onMouseUp={handleMouseUp}
          onContextMenu={handleContextMenu}
          onClick={handleLinkClick}
        >
          {loading ? <div className="preview-stage-status">{tr('Loading…')}</div> : null}
          {renderError ? <div className="preview-error">{renderError}</div> : null}
          <div ref={styleRef} />
          <div
            ref={bodyRef}
            className="docx-stage-content"
            style={{ zoom: effectiveScale }}
          />
        </div>

        {commentsOpen && (comments.length > 0 || revisions.length > 0) ? (
          <aside className="docx-comments-drawer">
            <div className="docx-comments-drawer-head">
              <span>{tr('{count} comments & revisions').replace('{count}', String(comments.length + revisions.length))}</span>
              {onToggleComments ? (
                <button
                  type="button"
                  className="preview-tb-btn"
                  title={tr('Collapse')}
                  aria-label={tr('Collapse')}
                  onClick={onToggleComments}
                >
                  <Icon name="xmark" size={12} />
                </button>
              ) : null}
            </div>
            <div className="docx-comments-drawer-list">
              {comments.map((comment, idx) => (
                <button
                  key={`c-${comment.id}-${idx}`}
                  type="button"
                  className="docx-comment-card docx-comment-clickable"
                  onClick={() => jumpToTextOnStage(comment.text)}
                >
                  <span className="docx-comment-author">
                    {comment.author || `#${idx + 1}`}{comment.date ? ` · ${comment.date.slice(0, 10)}` : ''}
                  </span>
                  <p className="docx-comment-body">{comment.text}</p>
                </button>
              ))}
              {revisions.map((rev, idx) => (
                <button
                  key={`r-${rev.id}-${idx}`}
                  type="button"
                  className={`docx-comment-card docx-comment-clickable docx-rev-${rev.kind}`}
                  onClick={() => jumpToTextOnStage(rev.text)}
                >
                  <span className="docx-comment-author">
                    {rev.kind === 'insert' ? tr('Inserted') : tr('Deleted')} · {rev.author || `#${idx + 1}`}
                    {rev.date ? ` · ${rev.date.slice(0, 10)}` : ''}
                  </span>
                  <p className="docx-comment-body">{rev.text}</p>
                </button>
              ))}
            </div>
          </aside>
        ) : null}
      </div>

      {/* Render annotation, search, proof-check & anchor overlays inside each white paper page via React Portals */}
      {renderedPages.map((p) => {
        const pageAnnotations = docAnnotations.filter((note) => 'page' in note.anchor && note.anchor.page === p.page)
        const pageHits = searchHits
          .map((hit, idx) => ({ hit, idx }))
          .filter(({ hit }) => hit.page === p.page)
        const pageProofHits = proofPlaceholderHits.filter((hit) => hit.page === p.page)
        const pageAnchorHits = anchorHighlightHits.filter((hit) => hit.page === p.page)
        const pageLayoutIssues = proofMode ? layoutIssues.filter((issue) => issue.page === p.page) : []

        return createPortal(
          <>
            {pageLayoutIssues.length > 0 ? (
              <div className="doc-proof-page-badge" title={pageLayoutIssues.map((i) => i.message).join('\n')}>
                <Icon name="exclamationmark.triangle" size={11} />
                <span>{pageLayoutIssues[0]!.message}</span>
              </div>
            ) : null}
            {pageProofHits.map((hit, idx) => {
              const pct = rectPtToPercent(hit.rectPt, { width: p.widthPt, height: p.heightPt })
              return (
                <div
                  key={`proof-${idx}`}
                  className="doc-proof-placeholder-hit"
                  title={tr('Unfilled placeholder')}
                  style={{
                    left: `${pct.leftPct}%`,
                    top: `${pct.topPct}%`,
                    width: `${pct.widthPct}%`,
                    height: `${pct.heightPct}%`,
                  }}
                />
              )
            })}
            {pageAnchorHits.map((hit, idx) => {
              const pct = rectPtToPercent(hit.rectPt, { width: p.widthPt, height: p.heightPt })
              return (
                <div
                  key={`anchor-hit-${idx}`}
                  ref={idx === 0 ? anchorHitRef : undefined}
                  className="doc-anchor-flash-hit"
                  style={{
                    left: `${pct.leftPct}%`,
                    top: `${pct.topPct}%`,
                    width: `${pct.widthPct}%`,
                    height: `${pct.heightPct}%`,
                  }}
                />
              )
            })}
            {pageHits.map(({ hit, idx }) => {
              const pct = rectPtToPercent(hit.rectPt, { width: p.widthPt, height: p.heightPt })
              const isActive = idx === activeMatchIndex
              return (
                <div
                  key={`hit-${idx}`}
                  ref={isActive ? activeHitRef : undefined}
                  className={`preview-search-hit ${isActive ? 'active' : ''}`}
                  style={{
                    left: `${pct.leftPct}%`,
                    top: `${pct.topPct}%`,
                    width: `${pct.widthPct}%`,
                    height: `${pct.heightPct}%`,
                  }}
                />
              )
            })}
            {activeHighlightAnchor && activeHighlightAnchor.page === p.page && activeHighlightAnchor.selectionRectsPt?.length
                ? activeHighlightAnchor.selectionRectsPt.map((rect, rectIdx) => {
                    const pagePt = {
                      width: activeHighlightAnchor.pageWidthPt ?? p.widthPt,
                      height: activeHighlightAnchor.pageHeightPt ?? p.heightPt,
                    }
                    const pct = rectPtToPercent(rect, pagePt)
                    return (
                      <div
                        key={`pending-sel-${rectIdx}`}
                        className="preview-pt-highlight pending-selection"
                        style={{
                          left: `${pct.leftPct}%`,
                          top: `${pct.topPct}%`,
                          width: `${pct.widthPct}%`,
                          height: `${pct.heightPct}%`,
                        }}
                      />
                    )
                  })
                : null}
            {pageAnnotations.map((note) => {
              if (!('page' in note.anchor) || !note.anchor.selectionRectsPt?.length) return null
              const globalIdx = docAnnotations.findIndex((item) => item.id === note.id) + 1
              const pagePt = {
                width: note.anchor.pageWidthPt ?? p.widthPt,
                height: note.anchor.pageHeightPt ?? p.heightPt,
              }
              const firstRect = note.anchor.selectionRectsPt[0]
              const firstPct = firstRect ? rectPtToPercent(firstRect, pagePt) : null
              const alignRight = firstPct ? firstPct.leftPct > 52 : false
              return (
                <div key={note.id}>
                  {note.anchor.selectionRectsPt.map((rect, rectIdx) => {
                    const pct = rectPtToPercent(rect, pagePt)
                    return (
                      <div
                        key={`${note.id}-${rectIdx}`}
                        className="preview-pt-highlight"
                        style={{
                          left: `${pct.leftPct}%`,
                          top: `${pct.topPct}%`,
                          width: `${pct.widthPct}%`,
                          height: `${pct.heightPct}%`,
                        }}
                      />
                    )
                  })}
                  {firstPct ? (
                    <div
                      className={`preview-marker-wrap ${alignRight ? 'align-right' : ''}`}
                      style={{
                        left: `clamp(4px, calc(${firstPct.leftPct + firstPct.widthPct}% + 4px), calc(100% - 26px))`,
                        top: `clamp(4px, ${firstPct.topPct}%, calc(100% - 26px))`,
                      }}
                    >
                      <button
                        type="button"
                        className="preview-comment-marker"
                        data-comment-marker={note.id}
                        aria-label={tr('Comment {number}').replace('{number}', String(globalIdx))}
                        title={note.body}
                        onClick={(event) => {
                          event.stopPropagation()
                          const fallback = (event.currentTarget as HTMLElement).getBoundingClientRect()
                          const live = computeLiveAnchorRectPx(note.anchor as PreviewPageAnchor, {
                            left: fallback.left,
                            top: fallback.top,
                            right: fallback.right,
                            bottom: fallback.bottom,
                          })
                          onEditAnnotation?.(note, live ?? fallback)
                        }}
                      >
                        {globalIdx}
                      </button>
                      <div className="preview-annotation-card" role="tooltip">
                        <strong>{tr('Comment {number}').replace('{number}', String(globalIdx))}</strong>
                        <p>{note.body}</p>
                      </div>
                    </div>
                  ) : null}
                </div>
              )
            })}
          </>,
          p.overlayHost,
        )
      })}

      {pendingSelection && (onAnnotateAnchor || onRewriteAnchor) ? (
        <PreviewSelectionPopover
          x={pendingSelection.popoverX}
          y={pendingSelection.popoverY}
          bottomY={pendingSelection.bottomY}
          hasText={Boolean(pendingSelection.anchor.selectedText)}
          onAnnotate={() => {
            const picked = pendingSelection
            setPendingSelection(null)
            onAnnotateAnchor?.(picked.anchor, computeLiveAnchorRectPx(picked.anchor, picked.anchorRectPx))
          }}
          onRewrite={onRewriteAnchor && pendingSelection.anchor.selectedText ? () => {
            const picked = pendingSelection
            setPendingSelection(null)
            onRewriteAnchor(picked.anchor, computeLiveAnchorRectPx(picked.anchor, picked.anchorRectPx))
          } : undefined}
          onCopy={() => {
            if (pendingSelection.anchor.selectedText) {
              window.codync.app.copy(pendingSelection.anchor.selectedText)
            }
          }}
          onDismiss={() => { setPendingSelection(null); window.getSelection()?.removeAllRanges() }}
        />
      ) : null}

      {contextMenu && (onAnnotateAnchor || onRewriteAnchor) ? (
        <PreviewContextMenu
          x={contextMenu.x}
          y={contextMenu.y}
          hasText={Boolean(contextMenu.anchor.selectedText)}
          onAnnotate={() => onAnnotateAnchor?.(contextMenu.anchor, computeLiveAnchorRectPx(contextMenu.anchor, {
            left: contextMenu.x - 24,
            top: contextMenu.y - 10,
            right: contextMenu.x + 24,
            bottom: contextMenu.y + 10,
          }))}
          onRewrite={onRewriteAnchor && contextMenu.anchor.selectedText ? () => onRewriteAnchor(contextMenu.anchor, computeLiveAnchorRectPx(contextMenu.anchor, {
            left: contextMenu.x - 24,
            top: contextMenu.y - 10,
            right: contextMenu.x + 24,
            bottom: contextMenu.y + 10,
          })) : undefined}
          onCopy={
            contextMenu.anchor.selectedText
              ? () => window.codync.app.copy(contextMenu.anchor.selectedText ?? '')
              : undefined
          }
          onDismiss={() => setContextMenu(null)}
        />
      ) : null}
    </div>
  )
}
