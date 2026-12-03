import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import { renderAsync } from 'docx-preview'
import { decodeBase64Bytes, type PreviewDocxComment } from '@shared/preview'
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
  clientRectsToPageAnchor,
  computeFitScale,
  extractNearbyContext,
  findSubstringRanges,
  isSafePreviewHref,
} from './preview-stage-utils'
import './preview-stage.css'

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
  commentsOpen?: boolean
  onToggleComments?: () => void
  annotations?: readonly PreviewAnnotation[]
  zoomMode?: PreviewZoomMode
  zoomPercent?: number
  onZoomPercentChange?: (scale: number) => void
  searchQuery?: string
  activeMatchIndex?: number
  onSearchStatsChange?: (count: number) => void
  onPageCountChange?: (count: number) => void
  onCurrentPageChange?: (page: number) => void
  onAnnotateAnchor?: (anchor: PreviewPageAnchor) => void
}

/**
 * Strips potentially dangerous elements/protocols from docx-preview's rendered HTML tree:
 * keeps only external `http:` / `https:` / `mailto:` or internal `#fragment` links and strips `javascript:` / `file:`.
 */
export function sanitizeRenderedDocxDom(container: HTMLElement): void {
  for (const dangerous of container.querySelectorAll('script, iframe, object, embed, meta, base')) {
    dangerous.remove()
  }
  for (const el of container.querySelectorAll('*')) {
    for (const attr of [...el.attributes]) {
      if (attr.name.toLowerCase().startsWith('on')) {
        el.removeAttribute(attr.name)
      }
    }
  }
  for (const link of container.querySelectorAll('a')) {
    const href = link.getAttribute('href')
    if (!href) continue
    if (!isSafePreviewHref(href)) {
      link.removeAttribute('href')
      link.removeAttribute('target')
    } else if (/^https?:/i.test(href.trim())) {
      link.setAttribute('rel', 'noopener noreferrer')
      link.setAttribute('target', '_blank')
    }
  }
}

export function DocxPreviewStage({
  relativePath,
  dataBase64,
  comments = [],
  commentsOpen = false,
  onToggleComments,
  annotations = [],
  zoomMode = 'fit',
  zoomPercent = 1,
  onZoomPercentChange,
  searchQuery = '',
  activeMatchIndex = 0,
  onSearchStatsChange,
  onPageCountChange,
  onCurrentPageChange,
  onAnnotateAnchor,
}: DocxPreviewStageProps) {
  const tr = useTr()
  const viewportRef = useRef<HTMLDivElement>(null)
  const styleRef = useRef<HTMLDivElement>(null)
  const bodyRef = useRef<HTMLDivElement>(null)

  const [renderedPages, setRenderedPages] = useState<RenderedDocxPage[]>([])
  const [fitScale, setFitScale] = useState(1)
  const [loading, setLoading] = useState(true)
  const [renderError, setRenderError] = useState('')
  const [pendingSelection, setPendingSelection] = useState<{
    anchor: PreviewPageAnchor
    popoverX: number
    popoverY: number
  } | null>(null)
  const [contextMenu, setContextMenu] = useState<{
    x: number
    y: number
    anchor: PreviewPageAnchor
  } | null>(null)
  const [searchHits, setSearchHits] = useState<SearchHit[]>([])
  const activeHitRef = useRef<HTMLDivElement | null>(null)

  const effectiveScale = zoomMode === 'fit' ? fitScale : zoomPercent

  useEffect(() => {
    const bodyEl = bodyRef.current
    const styleEl = styleRef.current
    if (!bodyEl || !styleEl) return
    let cancelled = false
    setLoading(true)
    setRenderError('')
    setRenderedPages([])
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
          renderComments: false,
          renderChanges: false,
        })
        if (cancelled) return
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
        onPageCountChange?.(pages.length)
        onCurrentPageChange?.(pages.length > 0 ? 1 : 0)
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
  }, [dataBase64, onCurrentPageChange, onPageCountChange])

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
      onCurrentPageChange?.(bestPage)
    }
    viewport.addEventListener('scroll', onScroll, { passive: true })
    return () => viewport.removeEventListener('scroll', onScroll)
  }, [renderedPages, onCurrentPageChange])

  // Compute keyword search highlight boxes in physical pt coordinates inside each section.
  useEffect(() => {
    const q = searchQuery.trim()
    if (!q || !renderedPages.length) {
      setSearchHits([])
      onSearchStatsChange?.(0)
      return
    }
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
    setSearchHits(hits)
    onSearchStatsChange?.(hits.length)
  }, [searchQuery, renderedPages, effectiveScale, onSearchStatsChange])

  useEffect(() => {
    if (!searchHits.length) return
    activeHitRef.current?.scrollIntoView({ block: 'center', behavior: 'smooth' })
  }, [activeMatchIndex, searchHits])

  const captureCurrentSelection = useCallback((): {
    anchor: PreviewPageAnchor
    popoverX: number
    popoverY: number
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
    const clientRects = [...range.getClientRects()]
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
    const first = clientRects[0]
    return {
      anchor,
      popoverX: first.left + first.width / 2,
      popoverY: first.top - 8,
    }
  }, [renderedPages])

  const handleMouseUp = useCallback(() => {
    const captured = captureCurrentSelection()
    setPendingSelection(captured)
  }, [captureCurrentSelection])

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
      onAnnotateAnchor?.(captured.anchor)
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
      const targetId = decodeURIComponent(href.slice(1))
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

  return (
    <div className="preview-stage-shell">
      <div className="preview-stage-body">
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

        {commentsOpen && comments.length > 0 ? (
          <aside className="docx-comments-drawer">
            <div className="docx-comments-drawer-head">
              <span>{tr('{count} comments').replace('{count}', String(comments.length))}</span>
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
                <div key={`${comment.id}-${idx}`} className="docx-comment-card">
                  <span className="docx-comment-author">
                    {comment.author || `#${idx + 1}`}
                  </span>
                  <p className="docx-comment-body">{comment.text}</p>
                </div>
              ))}
            </div>
          </aside>
        ) : null}
      </div>

      {/* Render annotation & search overlays inside each white paper page via React Portals */}
      {renderedPages.map((p) => {
        const pageAnnotations = docAnnotations.filter((note) => 'page' in note.anchor && note.anchor.page === p.page)
        const pageHits = searchHits
          .map((hit, idx) => ({ hit, idx }))
          .filter(({ hit }) => hit.page === p.page)

        return createPortal(
          <>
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
            {pageAnnotations.map((note, annIdx) => {
              if (!('page' in note.anchor) || !note.anchor.selectionRectsPt?.length) return null
              const pagePt = {
                width: note.anchor.pageWidthPt ?? p.widthPt,
                height: note.anchor.pageHeightPt ?? p.heightPt,
              }
              return note.anchor.selectionRectsPt.map((rect, rectIdx) => {
                const pct = rectPtToPercent(rect, pagePt)
                return (
                  <div
                    key={`${note.id}-${rectIdx}`}
                    className={`preview-pt-highlight ${rectIdx === 0 ? 'badge' : ''}`}
                    data-badge={rectIdx === 0 ? String(annIdx + 1) : undefined}
                    style={{
                      left: `${pct.leftPct}%`,
                      top: `${pct.topPct}%`,
                      width: `${pct.widthPct}%`,
                      height: `${pct.heightPct}%`,
                    }}
                  />
                )
              })
            })}
          </>,
          p.overlayHost,
        )
      })}

      {pendingSelection && onAnnotateAnchor ? (
        <PreviewSelectionPopover
          x={pendingSelection.popoverX}
          y={pendingSelection.popoverY}
          hasText={Boolean(pendingSelection.anchor.selectedText)}
          onAnnotate={() => {
            onAnnotateAnchor(pendingSelection.anchor)
            setPendingSelection(null)
          }}
          onCopy={() => {
            if (pendingSelection.anchor.selectedText) {
              window.codync.app.copy(pendingSelection.anchor.selectedText)
            }
          }}
        />
      ) : null}

      {contextMenu && onAnnotateAnchor ? (
        <PreviewContextMenu
          x={contextMenu.x}
          y={contextMenu.y}
          hasText={Boolean(contextMenu.anchor.selectedText)}
          onAnnotate={() => onAnnotateAnchor(contextMenu.anchor)}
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
