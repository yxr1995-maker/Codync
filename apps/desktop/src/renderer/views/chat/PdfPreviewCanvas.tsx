import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { decodeBase64Bytes, encodeBase64Bytes } from '@shared/preview'
import {
  rectPtToPercent,
  rectPxToPt,
  unionPtRects,
  type PreviewAnnotation,
  type PreviewAnnotationScreenshot,
  type PreviewPageAnchor,
  type PreviewPtRect,
} from '@shared/preview-annotations'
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
  type RectBoxPx,
} from './preview-doc-utils'
import {
  boundsOfAnchor,
  clientRectsToPageAnchor,
  computeCropGeometry,
  computeFitScale,
  DEFAULT_CROP_PADDING_PT,
  DEFAULT_PDF_CSS_UNITS,
  extractNearbyContext,
  findSubstringRanges,
} from './preview-stage-utils'
import './preview-stage.css'

interface PdfViewport {
  width: number
  height: number
  scale: number
}

interface PdfTextContentItem {
  str?: string
}

interface PdfPageProxy {
  getViewport(params: { scale: number }): PdfViewport
  render(params: {
    canvasContext: CanvasRenderingContext2D
    viewport: PdfViewport
    transform?: number[]
  }): { promise: Promise<void>; cancel(): void }
  streamTextContent(): ReadableStream<unknown>
  getTextContent(): Promise<{ items: PdfTextContentItem[] }>
}

interface PdfDocumentProxy {
  numPages: number
  getPage(pageNumber: number): Promise<PdfPageProxy>
  destroy(): Promise<void>
}

interface PdfTextLayerInstance {
  render(): Promise<void>
  cancel(): void
}

interface PdfJsModule {
  GlobalWorkerOptions?: { workerSrc: string }
  getDocument(params: {
    data: Uint8Array
    cMapUrl: string
    cMapPacked: boolean
    standardFontDataUrl: string
    verbosity?: number
  }): { promise: Promise<PdfDocumentProxy>; destroy(): Promise<void> }
  TextLayer: new (params: {
    textContentSource: ReadableStream<unknown>
    container: HTMLElement
    viewport: PdfViewport
  }) => PdfTextLayerInstance
}

interface PageDimension {
  page: number
  widthPt: number
  heightPt: number
}

interface PdfSearchHit {
  page: number
  rectPt?: PreviewPtRect
  queryIndexOnPage: number
}

export interface CroppedRegionPng extends PreviewAnnotationScreenshot {
  bytes: Uint8Array
}

let cachedPdfjsPromise: Promise<PdfJsModule> | null = null

export function pdfjsVendorBaseUrl(): string {
  if (typeof document !== 'undefined' && document.baseURI) {
    return new URL('./vendor/pdfjs/', document.baseURI).href
  }
  return './vendor/pdfjs/'
}

async function loadOfflinePdfjs(): Promise<PdfJsModule> {
  if (!cachedPdfjsPromise) {
    cachedPdfjsPromise = (async () => {
      const base = pdfjsVendorBaseUrl()
      const mod = (await import(/* @vite-ignore */ `${base}pdf.min.mjs`)) as PdfJsModule
      if (mod.GlobalWorkerOptions) {
        mod.GlobalWorkerOptions.workerSrc = `${base}pdf.worker.min.mjs`
      }
      return mod
    })().catch((err) => {
      cachedPdfjsPromise = null
      throw err
    })
  }
  return cachedPdfjsPromise
}

/**
 * Offscreen `<canvas>` crop utility: extracts a padded high-DPI PNG around `rectPt` with a crisp
 * `#2563eb` bounding frame and numbered corner badge (`#1`, `#2`, ...), ready to attach to chat draft.
 */
export async function cropCanvasRegionToPng(params: {
  canvas: HTMLCanvasElement
  rectPt: PreviewPtRect
  pagePt: { width: number; height: number }
  badgeNumber?: number
  filename?: string
  paddingPt?: number
}): Promise<CroppedRegionPng> {
  const {
    canvas,
    rectPt,
    pagePt,
    badgeNumber = 1,
    filename = `annotation-${badgeNumber}.png`,
    paddingPt = DEFAULT_CROP_PADDING_PT,
  } = params
  const geom = computeCropGeometry(
    rectPt,
    pagePt,
    { width: canvas.width, height: canvas.height },
    paddingPt,
  )

  const offscreen = document.createElement('canvas')
  offscreen.width = geom.sourcePx.width
  offscreen.height = geom.sourcePx.height
  const ctx = offscreen.getContext('2d')
  if (!ctx) throw new Error('Unable to acquire 2D context for offscreen PNG crop')

  ctx.fillStyle = '#ffffff'
  ctx.fillRect(0, 0, offscreen.width, offscreen.height)
  ctx.drawImage(
    canvas,
    geom.sourcePx.x,
    geom.sourcePx.y,
    geom.sourcePx.width,
    geom.sourcePx.height,
    0,
    0,
    offscreen.width,
    offscreen.height,
  )

  // Translucent blue tint + crisp bounding stroke
  ctx.save()
  ctx.fillStyle = 'rgba(37, 99, 235, 0.10)'
  ctx.strokeStyle = '#2563eb'
  ctx.lineWidth = Math.max(2, Math.round(offscreen.width / 320) * 1.5)
  ctx.fillRect(geom.targetPx.x, geom.targetPx.y, geom.targetPx.width, geom.targetPx.height)
  ctx.strokeRect(geom.targetPx.x, geom.targetPx.y, geom.targetPx.width, geom.targetPx.height)

  // Corner badge `#N`
  const label = `#${badgeNumber}`
  ctx.font = 'bold 12px -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif'
  const textWidth = ctx.measureText(label).width
  const pillW = Math.max(22, Math.ceil(textWidth + 10))
  const pillH = 18
  const pillX = Math.max(2, Math.min(offscreen.width - pillW - 2, geom.badgeCenterPx.x))
  const pillY = Math.max(2, Math.min(offscreen.height - pillH - 2, geom.badgeCenterPx.y - pillH / 2))

  ctx.fillStyle = '#2563eb'
  ctx.beginPath()
  if (typeof ctx.roundRect === 'function') {
    ctx.roundRect(pillX, pillY, pillW, pillH, 4)
  } else {
    ctx.rect(pillX, pillY, pillW, pillH)
  }
  ctx.fill()

  ctx.fillStyle = '#ffffff'
  ctx.textBaseline = 'middle'
  ctx.fillText(label, pillX + 5, pillY + pillH / 2 + 0.5)
  ctx.restore()

  const blob = await new Promise<Blob>((resolve, reject) => {
    offscreen.toBlob((out) => (out ? resolve(out) : reject(new Error('Failed to encode PNG crop'))), 'image/png')
  })
  const bytes = new Uint8Array(await blob.arrayBuffer())
  return {
    mimeType: 'image/png',
    name: filename,
    dataBase64: encodeBase64Bytes(bytes),
    bytes,
    width: offscreen.width,
    height: offscreen.height,
  }
}

export async function cropPdfPageRegionToPng(params: {
  pdfDoc: PdfDocumentProxy
  pageNumber: number
  rectPt: PreviewPtRect
  badgeNumber?: number
  filename?: string
  existingCanvas?: HTMLCanvasElement | null
}): Promise<CroppedRegionPng> {
  const page = await params.pdfDoc.getPage(params.pageNumber)
  const baseVp = page.getViewport({ scale: 1 })
  if (params.existingCanvas && params.existingCanvas.width > 0 && params.existingCanvas.height > 0) {
    return cropCanvasRegionToPng({
      canvas: params.existingCanvas,
      rectPt: params.rectPt,
      pagePt: { width: baseVp.width, height: baseVp.height },
      badgeNumber: params.badgeNumber,
      filename: params.filename,
    })
  }
  const hiScale = 2 * DEFAULT_PDF_CSS_UNITS
  const vp = page.getViewport({ scale: hiScale })
  const canvas = document.createElement('canvas')
  canvas.width = Math.max(1, Math.floor(vp.width))
  canvas.height = Math.max(1, Math.floor(vp.height))
  const ctx = canvas.getContext('2d')
  if (!ctx) throw new Error('Unable to acquire 2D context')
  const task = page.render({ canvasContext: ctx, viewport: vp })
  await task.promise
  return cropCanvasRegionToPng({
    canvas,
    rectPt: params.rectPt,
    pagePt: { width: baseVp.width, height: baseVp.height },
    badgeNumber: params.badgeNumber,
    filename: params.filename,
  })
}

export interface PdfPreviewCanvasProps {
  relativePath: string
  dataBase64: string
  annotations?: readonly PreviewAnnotation[]
  zoomMode?: PreviewZoomMode
  zoomPercent?: number
  onZoomPercentChange?: (scale: number) => void
  selectionMode?: 'select' | 'area'
  focusPage?: number | null
  searchQuery?: string
  activeMatchIndex?: number
  onSearchStatsChange?: (count: number) => void
  activeDraftAnchor?: PreviewPageAnchor | null
  onPageCountChange?: (count: number) => void
  onCurrentPageChange?: (page: number) => void
  onAnnotateAnchor?: (anchor: PreviewPageAnchor, screenshotPng?: PreviewAnnotationScreenshot, anchorRectPx?: RectBoxPx) => void
  onEditAnnotation?: (note: PreviewAnnotation, anchorRectPx: RectBoxPx) => void
}

export function PdfPreviewCanvas({
  relativePath,
  dataBase64,
  annotations = [],
  zoomMode = 'fit',
  zoomPercent = 1,
  onZoomPercentChange,
  selectionMode = 'select',
  focusPage = null,
  searchQuery = '',
  activeMatchIndex = 0,
  onSearchStatsChange,
  activeDraftAnchor = null,
  onPageCountChange,
  onCurrentPageChange,
  onAnnotateAnchor,
  onEditAnnotation,
}: PdfPreviewCanvasProps) {
  const tr = useTr()
  const viewportRef = useRef<HTMLDivElement>(null)
  const thumbRailRef = useRef<HTMLElement>(null)
  const pdfjsRef = useRef<PdfJsModule | null>(null)
  const pageFrameRefs = useRef(new Map<number, HTMLDivElement>())
  const canvasRefs = useRef(new Map<number, HTMLCanvasElement>())
  const textLayerRefs = useRef(new Map<number, HTMLDivElement>())
  const thumbButtonRefs = useRef(new Map<number, HTMLButtonElement>())
  const thumbCanvasRefs = useRef(new Map<number, HTMLCanvasElement>())
  const renderedThumbPagesRef = useRef(new Set<number>())
  const renderGenerationRef = useRef(0)

  const [pdfDoc, setPdfDoc] = useState<PdfDocumentProxy | null>(null)
  const [dimensions, setDimensions] = useState<PageDimension[]>([])
  const [fitScale, setFitScale] = useState(1)
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState('')
  const [activePage, setActivePage] = useState(1)
  const [visiblePages, setVisiblePages] = useState<Set<number>>(() => new Set([1]))
  const [visibleThumbPages, setVisibleThumbPages] = useState<Set<number>>(() => new Set([1, 2]))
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
  const [dragBox, setDragBox] = useState<{
    page: number
    startX: number
    startY: number
    currentX: number
    currentY: number
  } | null>(null)
  const [searchHits, setSearchHits] = useState<PdfSearchHit[]>([])
  const pageTextCacheRef = useRef(new Map<number, string>())

  const effectiveZoom = zoomMode === 'fit' ? fitScale : zoomPercent
  const cssScale = effectiveZoom * DEFAULT_PDF_CSS_UNITS

  // Load PDF bytes through offline pdfjs-dist@4.10.38
  useEffect(() => {
    let cancelled = false
    let activeTask: { promise: Promise<PdfDocumentProxy>; destroy(): Promise<void> } | null = null
    let activeDoc: PdfDocumentProxy | null = null

    setLoading(true)
    setError('')
    setPdfDoc(null)
    setDimensions([])
    setPendingSelection(null)
    setContextMenu(null)
    setSearchHits([])
    pageTextCacheRef.current.clear()

    void (async () => {
      try {
        const pdfjs = await loadOfflinePdfjs()
        if (cancelled) return
        pdfjsRef.current = pdfjs
        const base = pdfjsVendorBaseUrl()
        const rawBytes = decodeBase64Bytes(dataBase64)
        const task = pdfjs.getDocument({
          data: rawBytes.slice(),
          cMapUrl: `${base}cmaps/`,
          cMapPacked: true,
          standardFontDataUrl: `${base}standard_fonts/`,
          verbosity: 0,
        })
        activeTask = task
        const doc = await task.promise
        if (cancelled) {
          void doc.destroy()
          return
        }
        activeDoc = doc
        const dims: PageDimension[] = []
        for (let pageNo = 1; pageNo <= doc.numPages; pageNo += 1) {
          const p = await doc.getPage(pageNo)
          const vp = p.getViewport({ scale: 1 })
          dims.push({ page: pageNo, widthPt: vp.width, heightPt: vp.height })
        }
        if (cancelled) return
        setDimensions(dims)
        renderedThumbPagesRef.current.clear()
        setActivePage(doc.numPages > 0 ? 1 : 0)
        setVisiblePages(new Set([1, Math.min(2, doc.numPages)]))
        setVisibleThumbPages(new Set([1, Math.min(2, doc.numPages)]))
        setPdfDoc(doc)
        onPageCountChange?.(doc.numPages)
        onCurrentPageChange?.(doc.numPages > 0 ? 1 : 0)
        setLoading(false)
      } catch (err) {
        if (cancelled) return
        setError(err instanceof Error ? err.message : String(err))
        setLoading(false)
      }
    })()

    return () => {
      cancelled = true
      if (activeDoc) void activeDoc.destroy()
      else if (activeTask) void activeTask.destroy()
    }
  }, [dataBase64, onCurrentPageChange, onPageCountChange])

  // Compute Fit Width cleanly on viewport resize
  useEffect(() => {
    const viewport = viewportRef.current
    if (!viewport || !dimensions.length) return
    const maxWidthPx = Math.max(...dimensions.map((d) => d.widthPt * DEFAULT_PDF_CSS_UNITS))
    const updateFit = () => {
      const next = computeFitScale(viewport.clientWidth, maxWidthPx, 36)
      setFitScale(next)
      if (zoomMode === 'fit') onZoomPercentChange?.(next)
    }
    updateFit()
    const observer = new ResizeObserver(updateFit)
    observer.observe(viewport)
    return () => observer.disconnect()
  }, [dimensions, zoomMode, onZoomPercentChange])

  // Track visible pages using IntersectionObserver
  useEffect(() => {
    const viewport = viewportRef.current
    if (!viewport || !dimensions.length) return
    const observer = new IntersectionObserver(
      (entries) => {
        setVisiblePages((prev) => {
          const next = new Set(prev)
          for (const entry of entries) {
            const pageNo = Number((entry.target as HTMLElement).dataset.pdfPage)
            if (Number.isInteger(pageNo) && pageNo > 0) {
              if (entry.isIntersecting) next.add(pageNo)
            }
          }
          return next
        })
      },
      { root: viewport, rootMargin: '450px 0px', threshold: 0.01 },
    )
    for (const dim of dimensions) {
      const frame = pageFrameRefs.current.get(dim.page)
      if (frame) observer.observe(frame)
    }
    return () => observer.disconnect()
  }, [dimensions])

  // Scroll page tracking
  useEffect(() => {
    const viewport = viewportRef.current
    if (!viewport || !dimensions.length) return
    const onScroll = () => {
      const viewRect = viewport.getBoundingClientRect()
      const midY = viewRect.top + viewRect.height * 0.35
      let bestPage = 1
      let bestDist = Infinity
      for (const dim of dimensions) {
        const frame = pageFrameRefs.current.get(dim.page)
        if (!frame) continue
        const r = frame.getBoundingClientRect()
        const center = (r.top + r.bottom) / 2
        const dist = Math.abs(center - midY)
        if (dist < bestDist) {
          bestDist = dist
          bestPage = dim.page
        }
      }
      setActivePage(bestPage)
      onCurrentPageChange?.(bestPage)
    }
    viewport.addEventListener('scroll', onScroll, { passive: true })
    return () => viewport.removeEventListener('scroll', onScroll)
  }, [dimensions, onCurrentPageChange])

  // Jump to requested focusPage
  useEffect(() => {
    if (!focusPage || focusPage < 1) return
    setActivePage(focusPage)
    setVisiblePages((prev) => {
      const next = new Set(prev)
      next.add(focusPage)
      return next
    })
    const frame = pageFrameRefs.current.get(focusPage)
    frame?.scrollIntoView({ block: 'center', behavior: 'smooth' })
  }, [focusPage, dimensions.length])

  // Render visible PDF pages + TextLayer
  useEffect(() => {
    if (!pdfDoc || !pdfjsRef.current || !dimensions.length) return
    const pdfjs = pdfjsRef.current
    const gen = ++renderGenerationRef.current
    const activeRenders: Array<{ cancel(): void }> = []
    const activeLayers: PdfTextLayerInstance[] = []
    const dpr = Math.min(typeof window !== 'undefined' ? window.devicePixelRatio || 1 : 1, 2)

    void (async () => {
      for (const pageNo of [...visiblePages].sort((a, b) => a - b)) {
        if (renderGenerationRef.current !== gen) return
        const canvas = canvasRefs.current.get(pageNo)
        const textLayerEl = textLayerRefs.current.get(pageNo)
        if (!canvas || !textLayerEl) continue

        try {
          const page = await pdfDoc.getPage(pageNo)
          if (renderGenerationRef.current !== gen) return
          const viewport = page.getViewport({ scale: cssScale })

          canvas.width = Math.max(1, Math.floor(viewport.width * dpr))
          canvas.height = Math.max(1, Math.floor(viewport.height * dpr))
          canvas.style.width = `${Math.round(viewport.width)}px`
          canvas.style.height = `${Math.round(viewport.height)}px`

          const ctx = canvas.getContext('2d')
          if (!ctx) continue
          const renderTask = page.render({
            canvasContext: ctx,
            viewport,
            transform: dpr !== 1 ? [dpr, 0, 0, dpr, 0, 0] : undefined,
          })
          activeRenders.push(renderTask)
          await renderTask.promise
          if (renderGenerationRef.current !== gen) return

          textLayerEl.innerHTML = ''
          textLayerEl.style.setProperty('--scale-factor', String(viewport.scale))
          const tl = new pdfjs.TextLayer({
            textContentSource: page.streamTextContent(),
            container: textLayerEl,
            viewport,
          })
          activeLayers.push(tl)
          await tl.render()
        } catch (err) {
          if (renderGenerationRef.current !== gen) return
          const name = err instanceof Error ? err.name : ''
          if (name === 'RenderingCancelledException') continue
        }
      }
    })()

    return () => {
      renderGenerationRef.current += 1
      for (const tl of activeLayers) {
        // eslint-disable-next-line no-restricted-syntax -- Pdf.js TextLayer cancel during zoom/unmount teardown
        try { tl.cancel() } catch {}
      }
      for (const task of activeRenders) {
        // eslint-disable-next-line no-restricted-syntax -- Pdf.js renderTask cancel during zoom/unmount teardown
        try { task.cancel() } catch {}
      }
    }
  }, [pdfDoc, dimensions, visiblePages, cssScale])

  // Track visible thumbnails inside the left rail so large PDFs rasterize thumbnails lazily.
  useEffect(() => {
    const rail = thumbRailRef.current
    if (!rail || !dimensions.length) return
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
    for (const dim of dimensions) {
      const btn = thumbButtonRefs.current.get(dim.page)
      if (btn) observer.observe(btn)
    }
    return () => observer.disconnect()
  }, [dimensions])

  useEffect(() => {
    if (!pdfDoc || !dimensions.length) return
    let cancelled = false
    const activeThumbRenders: Array<{ cancel(): void }> = []
    const dpr = Math.min(typeof window !== 'undefined' ? window.devicePixelRatio || 1 : 1, 1.5)
    const batch = computeLazyThumbnailPages(dimensions.length, visibleThumbPages, 2)

    void (async () => {
      for (const pageNo of batch) {
        if (cancelled) return
        if (renderedThumbPagesRef.current.has(pageNo)) continue
        const canvas = thumbCanvasRefs.current.get(pageNo)
        const dim = dimensions.find((d) => d.page === pageNo)
        if (!canvas || !dim) continue
        try {
          const page = await pdfDoc.getPage(pageNo)
          if (cancelled) return
          const targetWidth = 108
          const thumbScale = targetWidth / Math.max(1, dim.widthPt)
          const vp = page.getViewport({ scale: thumbScale })
          canvas.width = Math.max(1, Math.floor(vp.width * dpr))
          canvas.height = Math.max(1, Math.floor(vp.height * dpr))
          const ctx = canvas.getContext('2d')
          if (!ctx) continue
          const task = page.render({
            canvasContext: ctx,
            viewport: vp,
            transform: dpr !== 1 ? [dpr, 0, 0, dpr, 0, 0] : undefined,
          })
          activeThumbRenders.push(task)
          await task.promise
          if (cancelled) return
          renderedThumbPagesRef.current.add(pageNo)
        // eslint-disable-next-line no-restricted-syntax -- thumbnail render cancel/failure falls back cleanly to paper skeleton
        } catch {}
      }
    })()

    return () => {
      cancelled = true
      for (const task of activeThumbRenders) {
        // eslint-disable-next-line no-restricted-syntax -- Pdf.js thumbnail renderTask cancel
        try { task.cancel() } catch {}
      }
    }
  }, [pdfDoc, dimensions, visibleThumbPages])

  // Search across all PDF pages using getTextContent (cached)
  useEffect(() => {
    const q = searchQuery.trim()
    if (!q || !pdfDoc || !dimensions.length) {
      setSearchHits([])
      onSearchStatsChange?.(0)
      return
    }
    let cancelled = false
    void (async () => {
      const hits: PdfSearchHit[] = []
      for (const dim of dimensions) {
        if (cancelled) return
        let text = pageTextCacheRef.current.get(dim.page)
        if (text === undefined) {
          const p = await pdfDoc.getPage(dim.page)
          const content = await p.getTextContent()
          text = content.items.map((item) => item.str ?? '').join(' ')
          pageTextCacheRef.current.set(dim.page, text)
        }
        const ranges = findSubstringRanges(text, q)
        ranges.forEach((_range, idx) => {
          hits.push({ page: dim.page, queryIndexOnPage: idx })
        })
      }
      if (cancelled) return
      setSearchHits(hits)
      onSearchStatsChange?.(hits.length)
    })()
    return () => {
      cancelled = true
    }
  }, [searchQuery, pdfDoc, dimensions, onSearchStatsChange])

  useEffect(() => {
    const hit = searchHits[activeMatchIndex]
    if (!hit) return
    setVisiblePages((prev) => {
      if (prev.has(hit.page)) return prev
      const next = new Set(prev)
      next.add(hit.page)
      return next
    })
    pageFrameRefs.current.get(hit.page)?.scrollIntoView({ block: 'center', behavior: 'smooth' })
  }, [activeMatchIndex, searchHits])

  const computeLiveAnchorRectPx = useCallback((anchor: PreviewPageAnchor, fallback?: RectBoxPx): RectBoxPx | undefined => {
    const frame = pageFrameRefs.current.get(anchor.page)
    const dim = dimensions.find((d) => d.page === anchor.page)
    if (frame && dim && anchor.selectionRectsPt?.length) {
      const box = anchorViewportRectFromPt({
        rectsPt: anchor.selectionRectsPt,
        pagePt: { width: anchor.pageWidthPt ?? dim.widthPt, height: anchor.pageHeightPt ?? dim.heightPt },
        pageRectPx: frame.getBoundingClientRect(),
      })
      if (box) return box
    }
    return fallback
  }, [dimensions])

  const emitWithCrop = useCallback(async (
    anchor: PreviewPageAnchor,
    fallbackRectPx?: RectBoxPx,
  ) => {
    if (!onAnnotateAnchor) return
    const liveRect = computeLiveAnchorRectPx(anchor, fallbackRectPx)
    const bounds = boundsOfAnchor(anchor)
    let cropped: PreviewAnnotationScreenshot | undefined
    if (pdfDoc && bounds) {
      try {
        const badgeNumber = annotations.length + 1
        cropped = await cropPdfPageRegionToPng({
          pdfDoc,
          pageNumber: anchor.page,
          rectPt: bounds,
          badgeNumber,
          filename: `${relativePath.split('/').pop() ?? 'page'}-p${anchor.page}-${badgeNumber}.png`,
          existingCanvas: canvasRefs.current.get(anchor.page) ?? null,
        })
      // eslint-disable-next-line no-restricted-syntax -- crop failure degrades gracefully to anchor-only annotation
      } catch {}
    }
    onAnnotateAnchor?.(anchor, cropped, liveRect)
  }, [annotations.length, computeLiveAnchorRectPx, onAnnotateAnchor, pdfDoc, relativePath])

  const captureTextSelection = useCallback((): {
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
    const frame = startEl?.closest('.pdf-page-frame') as HTMLElement | null
    if (!frame) return null
    const pageNo = Number(frame.dataset.pdfPage)
    const dim = dimensions.find((d) => d.page === pageNo)
    if (!dim) return null

    const pageRectPx = frame.getBoundingClientRect()
    const clientRects = [...range.getClientRects()].filter((r) => r.width > 0.5 && r.height > 0.5)
    if (!clientRects.length || pageRectPx.width <= 0 || pageRectPx.height <= 0) return null

    const anchor = clientRectsToPageAnchor({
      page: pageNo,
      pagePt: { width: dim.widthPt, height: dim.heightPt },
      pageRectPx,
      clientRects,
      selectedText: text,
      nearbyText: extractNearbyContext(textLayerRefs.current.get(pageNo)?.textContent ?? '', text),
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
  }, [dimensions])

  const handleMouseUp = useCallback(() => {
    if (selectionMode !== 'select') return
    const captured = captureTextSelection()
    setPendingSelection(captured)
  }, [selectionMode, captureTextSelection])

  useEffect(() => {
    if (!pendingSelection) return
    const clear = () => setPendingSelection(null)
    const onSelectionChange = () => {
      const sel = window.getSelection()
      if (!sel || sel.rangeCount === 0 || sel.isCollapsed || !sel.toString().trim()) {
        clear()
      }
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

  const handlePointerDown = useCallback((pageNo: number, event: React.PointerEvent<HTMLDivElement>) => {
    if (selectionMode !== 'area' || event.button !== 0) return
    const frame = pageFrameRefs.current.get(pageNo)
    if (!frame) return
    const rect = frame.getBoundingClientRect()
    const x = Math.max(0, Math.min(rect.width, event.clientX - rect.left))
    const y = Math.max(0, Math.min(rect.height, event.clientY - rect.top))
    setDragBox({ page: pageNo, startX: x, startY: y, currentX: x, currentY: y })
    setPendingSelection(null)
  }, [selectionMode])

  const handlePointerMove = useCallback((pageNo: number, event: React.PointerEvent<HTMLDivElement>) => {
    if (!dragBox || dragBox.page !== pageNo) return
    const frame = pageFrameRefs.current.get(pageNo)
    if (!frame) return
    const rect = frame.getBoundingClientRect()
    const x = Math.max(0, Math.min(rect.width, event.clientX - rect.left))
    const y = Math.max(0, Math.min(rect.height, event.clientY - rect.top))
    setDragBox((prev) => (prev ? { ...prev, currentX: x, currentY: y } : null))
  }, [dragBox])

  const handlePointerUp = useCallback((pageNo: number) => {
    if (!dragBox || dragBox.page !== pageNo) return
    const frame = pageFrameRefs.current.get(pageNo)
    const dim = dimensions.find((d) => d.page === pageNo)
    const finished = dragBox
    setDragBox(null)
    if (!frame || !dim) return

    const left = Math.min(finished.startX, finished.currentX)
    const top = Math.min(finished.startY, finished.currentY)
    const width = Math.abs(finished.currentX - finished.startX)
    const height = Math.abs(finished.currentY - finished.startY)
    if (width < 8 || height < 8) return

    const pageRectPx = frame.getBoundingClientRect()
    const rectPt = rectPxToPt(
      { x: left, y: top, width, height },
      { width: pageRectPx.width, height: pageRectPx.height },
      { width: dim.widthPt, height: dim.heightPt },
    )
    const anchor: PreviewPageAnchor = {
      page: pageNo,
      excerpt: '',
      pageWidthPt: dim.widthPt,
      pageHeightPt: dim.heightPt,
      selectionRectsPt: [rectPt],
    }
    const anchorRectPx: RectBoxPx = {
      left: pageRectPx.left + left,
      top: pageRectPx.top + top,
      right: pageRectPx.left + left + width,
      bottom: pageRectPx.top + top + height,
    }
    void emitWithCrop(anchor, anchorRectPx)
  }, [dragBox, dimensions, emitWithCrop])

  const handleContextMenu = useCallback((pageNo: number, event: React.MouseEvent<HTMLDivElement>) => {
    event.preventDefault()
    const captured = captureTextSelection()
    if (captured) {
      setContextMenu({ x: event.clientX, y: event.clientY, anchor: captured.anchor })
      return
    }
    const frame = pageFrameRefs.current.get(pageNo)
    const dim = dimensions.find((d) => d.page === pageNo)
    if (!frame || !dim) return
    const rect = frame.getBoundingClientRect()
    const boxPt = rectPxToPt(
      {
        x: Math.max(0, event.clientX - rect.left - 36),
        y: Math.max(0, event.clientY - rect.top - 16),
        width: 72,
        height: 32,
      },
      { width: rect.width, height: rect.height },
      { width: dim.widthPt, height: dim.heightPt },
    )
    setContextMenu({
      x: event.clientX,
      y: event.clientY,
      anchor: {
        page: pageNo,
        excerpt: '',
        pageWidthPt: dim.widthPt,
        pageHeightPt: dim.heightPt,
        selectionRectsPt: [boxPt],
      },
    })
  }, [captureTextSelection, dimensions])

  const triggerShortcut = useCallback(() => {
    const captured = captureTextSelection() ?? pendingSelection
    if (captured) {
      void emitWithCrop(captured.anchor, captured.anchorRectPx)
      setPendingSelection(null)
      return
    }
    const dim = dimensions[0]
    if (dim) {
      onAnnotateAnchor?.({
        page: dim.page,
        excerpt: '',
        pageWidthPt: dim.widthPt,
        pageHeightPt: dim.heightPt,
      })
    }
  }, [captureTextSelection, pendingSelection, emitWithCrop, onAnnotateAnchor, dimensions])

  usePreviewAnnotateShortcut(Boolean(onAnnotateAnchor), triggerShortcut)

  const docAnnotations = useMemo(
    () => annotations.filter((a) => a.relativePath === relativePath || a.fileId === relativePath),
    [annotations, relativePath],
  )

  const jumpToPage = useCallback((pageNo: number) => {
    setActivePage(pageNo)
    onCurrentPageChange?.(pageNo)
    setVisiblePages((prev) => {
      if (prev.has(pageNo)) return prev
      const next = new Set(prev)
      next.add(pageNo)
      return next
    })
    pageFrameRefs.current.get(pageNo)?.scrollIntoView({ block: 'start', behavior: 'smooth' })
  }, [onCurrentPageChange])

  const activeHighlightAnchor = pendingSelection?.anchor ?? activeDraftAnchor

  return (
    <div className="preview-stage-shell">
      <div className="preview-stage-body">
        {dimensions.length > 0 ? (
          <aside ref={thumbRailRef} className="preview-thumb-rail" aria-label="Page thumbnails">
            {dimensions.map((dim) => {
              const isActive = dim.page === activePage
              return (
                <button
                  key={dim.page}
                  ref={(el) => {
                    if (el) thumbButtonRefs.current.set(dim.page, el)
                    else thumbButtonRefs.current.delete(dim.page)
                  }}
                  type="button"
                  data-thumb-page={dim.page}
                  className={isActive ? 'preview-thumb active' : 'preview-thumb'}
                  aria-current={isActive ? 'page' : undefined}
                  onClick={() => jumpToPage(dim.page)}
                >
                  <span className="preview-thumb-num">{dim.page}</span>
                  <span
                    className="preview-thumb-sheet preview-thumb-sheet-pdf"
                    style={{ aspectRatio: `${dim.widthPt} / ${dim.heightPt}` }}
                  >
                    <canvas
                      ref={(el) => {
                        if (el) thumbCanvasRefs.current.set(dim.page, el)
                        else thumbCanvasRefs.current.delete(dim.page)
                      }}
                      className="preview-thumb-canvas"
                    />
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
        >
          {loading ? <div className="preview-stage-status">{tr('Loading…')}</div> : null}
          {error ? <div className="preview-error">{error}</div> : null}

          <div className="pdf-pages-stack">
          {dimensions.map((dim) => {
            const frameW = Math.round(dim.widthPt * cssScale)
            const frameH = Math.round(dim.heightPt * cssScale)
            const pageAnnotations = docAnnotations.filter((note) => 'page' in note.anchor && note.anchor.page === dim.page)
            const activeDrag = dragBox && dragBox.page === dim.page ? dragBox : null

            return (
              <div
                key={dim.page}
                ref={(el) => {
                  if (el) pageFrameRefs.current.set(dim.page, el)
                  else pageFrameRefs.current.delete(dim.page)
                }}
                data-pdf-page={dim.page}
                data-tool={selectionMode}
                className="pdf-page-frame"
                style={{ width: `${frameW}px`, height: `${frameH}px` }}
                onPointerDown={(event) => handlePointerDown(dim.page, event)}
                onPointerMove={(event) => handlePointerMove(dim.page, event)}
                onPointerUp={() => handlePointerUp(dim.page)}
                onContextMenu={(event) => handleContextMenu(dim.page, event)}
              >
                <canvas
                  ref={(el) => {
                    if (el) canvasRefs.current.set(dim.page, el)
                    else canvasRefs.current.delete(dim.page)
                  }}
                  className="pdf-page-canvas"
                />
                <div
                  ref={(el) => {
                    if (el) textLayerRefs.current.set(dim.page, el)
                    else textLayerRefs.current.delete(dim.page)
                  }}
                  className="textLayer"
                />
                <div className="preview-page-overlay">
                  {activeHighlightAnchor && activeHighlightAnchor.page === dim.page && activeHighlightAnchor.selectionRectsPt?.length
                    ? activeHighlightAnchor.selectionRectsPt.map((rect, rectIdx) => {
                        const pagePt = {
                          width: activeHighlightAnchor.pageWidthPt ?? dim.widthPt,
                          height: activeHighlightAnchor.pageHeightPt ?? dim.heightPt,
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
                      width: note.anchor.pageWidthPt ?? dim.widthPt,
                      height: note.anchor.pageHeightPt ?? dim.heightPt,
                    }
                    const isArea = !note.anchor.selectedText
                    const union = isArea ? unionPtRects(note.anchor.selectionRectsPt) : null
                    const rects = union ? [union] : note.anchor.selectionRectsPt
                    const firstRect = rects[0]
                    const firstPct = firstRect ? rectPtToPercent(firstRect, pagePt) : null
                    const alignRight = firstPct ? firstPct.leftPct > 52 : false
                    return (
                      <div key={note.id}>
                        {rects.map((rect, rectIdx) => {
                          const pct = rectPtToPercent(rect, pagePt)
                          return (
                            <div
                              key={`${note.id}-${rectIdx}`}
                              className={`preview-pt-highlight ${isArea ? 'area' : ''}`}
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
                </div>
                {activeDrag ? (
                  <div
                    className="pdf-drag-box"
                    style={{
                      left: `${Math.min(activeDrag.startX, activeDrag.currentX)}px`,
                      top: `${Math.min(activeDrag.startY, activeDrag.currentY)}px`,
                      width: `${Math.abs(activeDrag.currentX - activeDrag.startX)}px`,
                      height: `${Math.abs(activeDrag.currentY - activeDrag.startY)}px`,
                    }}
                  />
                ) : null}
              </div>
            )
          })}
          </div>
        </div>
      </div>

      {pendingSelection && onAnnotateAnchor ? (
        <PreviewSelectionPopover
          x={pendingSelection.popoverX}
          y={pendingSelection.popoverY}
          bottomY={pendingSelection.bottomY}
          hasText={Boolean(pendingSelection.anchor.selectedText)}
          onAnnotate={() => {
            const picked = pendingSelection
            setPendingSelection(null)
            void emitWithCrop(picked.anchor, picked.anchorRectPx)
          }}
          onCopy={() => {
            if (pendingSelection.anchor.selectedText) {
              window.codync.app.copy(pendingSelection.anchor.selectedText)
            }
          }}
          onDismiss={() => { setPendingSelection(null); window.getSelection()?.removeAllRanges() }}
        />
      ) : null}

      {contextMenu && onAnnotateAnchor ? (
        <PreviewContextMenu
          x={contextMenu.x}
          y={contextMenu.y}
          hasText={Boolean(contextMenu.anchor.selectedText)}
          onAnnotate={() => void emitWithCrop(contextMenu.anchor)}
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
