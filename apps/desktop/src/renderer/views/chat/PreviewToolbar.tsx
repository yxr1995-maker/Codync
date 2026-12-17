import { useEffect, useRef, useState } from 'react'
import { Icon } from '../../components/Icon'
import { useTr } from '../../lib/use-language'
import { formatZoomButtonLabel, isSpreadsheetFileName, PREVIEW_ZOOM_PRESETS } from './file-preview-snippet'
import { isPreviewEscapeEvent } from './preview-doc-utils'
import { isPreviewAnnotateShortcutEvent } from './preview-stage-utils'
import './preview-stage.css'

export type PreviewZoomMode = 'fit' | 'percent'

export interface PreviewToolbarProps {
  filename: string
  fileIconName?: string
  statusChip?: string
  pageCount?: number
  currentPage?: number
  zoomMode?: PreviewZoomMode
  zoomPercent?: number
  onZoomModeChange?: (mode: PreviewZoomMode) => void
  onZoomPercentChange?: (percent: number) => void
  onLocate?: () => void
  searchQuery?: string
  onSearchQueryChange?: (q: string) => void
  searchMatchIndex?: number
  searchMatchCount?: number
  onSearchStep?: (delta: -1 | 1) => void
  onDownload?: () => void
  onClose?: () => void
  roleBadge?: React.ReactNode
  extraControls?: React.ReactNode
}

function toolbarFileIcon(filename: string): string {
  if (isSpreadsheetFileName(filename)) return 'tablecells'
  if (/\.pdf$/i.test(filename)) return 'doc.richtext'
  return 'doc.text'
}

function FitCornersIcon() {
  return (
    <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <path d="M9 4H4v5M15 4h5v5M9 20H4v-5M15 20h5v-5" />
    </svg>
  )
}

function LocateTargetIcon() {
  return (
    <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <circle cx="12" cy="12" r="6" />
      <path d="M12 2v4M12 18v4M2 12h4M18 12h4" />
    </svg>
  )
}

export function PreviewToolbar({
  filename,
  fileIconName,
  statusChip,
  pageCount,
  currentPage,
  zoomMode = 'fit',
  zoomPercent = 1,
  onZoomModeChange,
  onZoomPercentChange,
  onLocate,
  searchQuery = '',
  onSearchQueryChange,
  searchMatchIndex = 0,
  searchMatchCount = 0,
  onSearchStep,
  onDownload,
  onClose,
  roleBadge,
  extraControls,
}: PreviewToolbarProps) {
  const tr = useTr()
  const [searchOpen, setSearchOpen] = useState(false)
  const [zoomMenuOpen, setZoomMenuOpen] = useState(false)
  const searchInputRef = useRef<HTMLInputElement>(null)
  const zoomWrapRef = useRef<HTMLDivElement>(null)

  useEffect(() => {
    if (searchOpen) searchInputRef.current?.focus()
  }, [searchOpen])

  useEffect(() => {
    if (!zoomMenuOpen) return
    const onPointerDown = (event: PointerEvent) => {
      if (zoomWrapRef.current?.contains(event.target as Node)) return
      setZoomMenuOpen(false)
    }
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') setZoomMenuOpen(false)
    }
    window.addEventListener('pointerdown', onPointerDown, true)
    window.addEventListener('keydown', onKeyDown)
    return () => {
      window.removeEventListener('pointerdown', onPointerDown, true)
      window.removeEventListener('keydown', onKeyDown)
    }
  }, [zoomMenuOpen])

  const chipText = statusChip ?? (pageCount && pageCount > 0 ? `${currentPage ?? 1} / ${pageCount}` : '')
  const zoomLabel = formatZoomButtonLabel(zoomMode, zoomPercent, 'Fit')

  return (
    <>
      <div className="preview-toolbar">
        <div className="preview-toolbar-left">
          <Icon name={fileIconName ?? toolbarFileIcon(filename)} size={14} color="var(--secondary)" />
          <span className="preview-toolbar-filename" title={filename}>{filename}</span>
          {roleBadge}
          {chipText ? (
            <span className="preview-toolbar-page preview-tb-optional">{chipText}</span>
          ) : null}
        </div>
        <div className="preview-toolbar-controls">
          {extraControls}
          {onZoomPercentChange ? (
            <>
              <button
                type="button"
                className={`preview-tb-btn preview-tb-fit ${zoomMode === 'fit' ? 'active' : ''}`}
                title={tr('Zoom to fit')}
                aria-label={tr('Zoom to fit')}
                aria-pressed={zoomMode === 'fit'}
                onClick={() => onZoomModeChange?.(zoomMode === 'fit' ? 'percent' : 'fit')}
              >
                <FitCornersIcon />
              </button>

              <div ref={zoomWrapRef} className="preview-zoom-wrap">
                <button
                  type="button"
                  className={`preview-tb-btn preview-zoom-btn ${zoomMenuOpen ? 'active' : ''}`}
                  title={tr('Zoom')}
                  aria-label={tr('Zoom')}
                  aria-haspopup="menu"
                  aria-expanded={zoomMenuOpen}
                  onClick={() => setZoomMenuOpen((open) => !open)}
                >
                  <span>{zoomLabel}</span>
                  <Icon name="chevron.down" size={11} />
                </button>
                {zoomMenuOpen ? (
                  <div className="preview-zoom-menu" role="menu" aria-label={tr('Zoom')}>
                    {PREVIEW_ZOOM_PRESETS.map((preset) => {
                      const pct = Math.round(preset * 100)
                      const isCurrent = zoomMode === 'percent' && Math.round(zoomPercent * 100) === pct
                      return (
                        <button
                          key={pct}
                          type="button"
                          role="menuitem"
                          aria-current={isCurrent ? 'true' : undefined}
                          onClick={() => {
                            onZoomModeChange?.('percent')
                            onZoomPercentChange(preset)
                            setZoomMenuOpen(false)
                          }}
                        >
                          <span>{`${pct}%`}</span>
                          {isCurrent ? <Icon name="checkmark" size={11} /> : null}
                        </button>
                      )
                    })}
                    <div className="preview-zoom-menu-sep" />
                    <button
                      type="button"
                      role="menuitem"
                      className="fit-item"
                      aria-current={zoomMode === 'fit' ? 'true' : undefined}
                      onClick={() => {
                        onZoomModeChange?.('fit')
                        setZoomMenuOpen(false)
                      }}
                    >
                      <FitCornersIcon />
                      <span>{tr('Zoom to fit')}</span>
                    </button>
                  </div>
                ) : null}
              </div>

              {(onLocate || onSearchQueryChange) ? (
                <span className="preview-tb-divider preview-tb-optional" />
              ) : null}
            </>
          ) : null}

          {onLocate ? (
            <button
              type="button"
              className="preview-tb-btn preview-tb-optional"
              title={tr('Locate')}
              aria-label={tr('Locate')}
              onClick={onLocate}
            >
              <LocateTargetIcon />
            </button>
          ) : null}

          {onSearchQueryChange ? (
            <button
              type="button"
              className={`preview-tb-btn preview-tb-optional ${searchOpen ? 'active' : ''}`}
              title={tr('Search')}
              aria-label={tr('Search')}
              onClick={() => {
                if (searchOpen && !searchQuery) setSearchOpen(false)
                else setSearchOpen((v) => !v)
              }}
            >
              <Icon name="magnifyingglass" size={13} />
            </button>
          ) : null}

          {onDownload ? (
            <button
              type="button"
              className="preview-tb-btn"
              title={tr('Download')}
              aria-label={tr('Download')}
              onClick={onDownload}
            >
              <Icon name="arrow.down.circle" size={14} />
            </button>
          ) : null}

          {onClose ? (
            <button
              type="button"
              className="preview-tb-btn"
              title={tr('Close preview')}
              aria-label={tr('Close preview')}
              onClick={onClose}
            >
              <Icon name="xmark" size={13} />
            </button>
          ) : null}
        </div>
      </div>

      {searchOpen && onSearchQueryChange ? (
        <div className="preview-search-bar">
          <Icon name="magnifyingglass" size={12} color="var(--tertiary)" />
          <input
            ref={searchInputRef}
            className="preview-search-input"
            value={searchQuery}
            placeholder={tr('Search')}
            aria-label={tr('Search')}
            onChange={(event) => onSearchQueryChange(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === 'Enter') {
                event.preventDefault()
                onSearchStep?.(event.shiftKey ? -1 : 1)
              } else if (event.key === 'Escape') {
                onSearchQueryChange('')
                setSearchOpen(false)
              }
            }}
          />
          {searchQuery.trim() ? (
            <span className="preview-search-count">
              {searchMatchCount > 0 ? `${searchMatchIndex + 1} / ${searchMatchCount}` : tr('No matches')}
            </span>
          ) : null}
          <button
            type="button"
            className="preview-tb-btn"
            title={tr('Previous match')}
            aria-label={tr('Previous match')}
            disabled={searchMatchCount <= 0}
            onClick={() => onSearchStep?.(-1)}
          >
            <Icon name="chevron.up" size={12} />
          </button>
          <button
            type="button"
            className="preview-tb-btn"
            title={tr('Next match')}
            aria-label={tr('Next match')}
            disabled={searchMatchCount <= 0}
            onClick={() => onSearchStep?.(1)}
          >
            <Icon name="chevron.down" size={12} />
          </button>
          <button
            type="button"
            className="preview-tb-btn"
            title={tr('Close')}
            aria-label={tr('Close')}
            onClick={() => {
              onSearchQueryChange('')
              setSearchOpen(false)
            }}
          >
            <Icon name="xmark" size={12} />
          </button>
        </div>
      ) : null}
    </>
  )
}

export function PreviewSelectionPopover({
  x,
  y,
  bottomY,
  hasText,
  onAnnotate,
  onRewrite,
  onCopy,
  onDismiss,
}: {
  x: number
  y: number
  bottomY?: number
  hasText: boolean
  onAnnotate: () => void
  onRewrite?: () => void
  onCopy?: () => void
  onDismiss?: () => void
}) {
  const tr = useTr()
  const ref = useRef<HTMLDivElement>(null)
  const [popSize, setPopSize] = useState<{ width: number; height: number }>({ width: 176, height: 30 })

  useEffect(() => {
    const el = ref.current
    if (!el) return
    const sync = () => {
      const r = el.getBoundingClientRect()
      if (r.width > 0 && r.height > 0) setPopSize({ width: r.width, height: r.height })
    }
    sync()
    if (typeof ResizeObserver === 'undefined') return
    const ro = new ResizeObserver(sync)
    ro.observe(el)
    return () => ro.disconnect()
  }, [hasText, Boolean(onRewrite), Boolean(onCopy)])

  useEffect(() => {
    if (!onDismiss) return
    const onKeyDown = (event: KeyboardEvent) => {
      if (isPreviewEscapeEvent(event)) {
        event.preventDefault()
        onDismiss()
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [onDismiss])

  const winW = typeof window !== 'undefined' ? window.innerWidth : 1200
  const winH = typeof window !== 'undefined' ? window.innerHeight : 800
  const toolbarBottom = typeof document !== 'undefined'
    ? document.querySelector('.preview-toolbar')?.getBoundingClientRect().bottom ?? 44
    : 44
  const panelRect = ref.current?.closest('.preview-panel')?.getBoundingClientRect()
  const boundLeft = (panelRect?.left ?? 0) + 8
  const boundRight = (panelRect?.right ?? winW) - 8
  const boundTop = Math.max(toolbarBottom + 6, (panelRect?.top ?? 0) + 8)
  const boundBottom = Math.min(winH - 8, (panelRect?.bottom ?? winH) - 8)
  const halfW = Math.min(popSize.width / 2, Math.max(48, (boundRight - boundLeft) / 2))
  const minX = boundLeft + halfW
  const maxX = Math.max(minX, boundRight - halfW)
  const clampedX = Math.round(Math.max(minX, Math.min(maxX, x)))
  const minAboveY = boundTop + popSize.height
  const flipBelow = typeof bottomY === 'number' && y < minAboveY && (bottomY + 8 + popSize.height <= boundBottom || y < boundTop)
  const rawY = flipBelow ? (bottomY ?? y) + 8 : y
  const clampedY = flipBelow
    ? Math.round(Math.max(boundTop, Math.min(Math.max(boundTop, boundBottom - popSize.height), rawY)))
    : Math.round(Math.max(minAboveY, Math.min(boundBottom, rawY)))
  return (
    <div
      ref={ref}
      className="preview-selection-popover"
      role="toolbar"
      aria-label={tr('Annotation')}
      data-placement={flipBelow ? 'below' : 'above'}
      style={{ left: `${clampedX}px`, top: `${clampedY}px` }}
      onMouseDown={(event) => event.preventDefault()}
    >
      <button
        type="button"
        title={`${tr('Annotation')} (⇧⌘X)`}
        onClick={onAnnotate}
      >
        {tr('Annotation')}
      </button>
      {hasText && onRewrite ? (
        <button type="button" onClick={onRewrite}>{tr('Rewrite')}</button>
      ) : null}
      {hasText && onCopy ? (
        <button type="button" onClick={onCopy}>{tr('Copy')}</button>
      ) : null}
    </div>
  )
}

export function PreviewContextMenu({
  x,
  y,
  hasText,
  onAnnotate,
  onRewrite,
  onCopy,
  onDismiss,
}: {
  x: number
  y: number
  hasText: boolean
  onAnnotate: () => void
  onRewrite?: () => void
  onCopy?: () => void
  onDismiss: () => void
}) {
  const tr = useTr()
  const menuRef = useRef<HTMLDivElement>(null)

  useEffect(() => {
    const onPointerDown = (event: PointerEvent) => {
      if (menuRef.current && menuRef.current.contains(event.target as Node)) return
      onDismiss()
    }
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') onDismiss()
    }
    window.addEventListener('pointerdown', onPointerDown, true)
    window.addEventListener('keydown', onKeyDown)
    return () => {
      window.removeEventListener('pointerdown', onPointerDown, true)
      window.removeEventListener('keydown', onKeyDown)
    }
  }, [onDismiss])

  const clampedX = Math.max(8, Math.min(typeof window !== 'undefined' ? window.innerWidth - 190 : x, x))
  const clampedY = Math.max(8, Math.min(typeof window !== 'undefined' ? window.innerHeight - 96 : y, y))

  return (
    <div
      ref={menuRef}
      className="preview-context-menu"
      style={{ left: `${clampedX}px`, top: `${clampedY}px` }}
      onContextMenu={(event) => event.preventDefault()}
    >
      <button
        type="button"
        onClick={() => {
          onDismiss()
          onAnnotate()
        }}
      >
        <span>{tr('Annotation')}</span>
        <span className="preview-context-shortcut">⇧⌘X</span>
      </button>
      {hasText && onRewrite ? (
        <button
          type="button"
          onClick={() => {
            onDismiss()
            onRewrite()
          }}
        >
          <span>{tr('Rewrite')}</span>
        </button>
      ) : null}
      {hasText && onCopy ? (
        <button
          type="button"
          onClick={() => {
            onDismiss()
            onCopy()
          }}
        >
          <span>{tr('Copy')}</span>
        </button>
      ) : null}
    </div>
  )
}

/** Binds global `Shift+CmdOrCtrl+X` to trigger preview annotation while active. */
export function usePreviewAnnotateShortcut(active: boolean, onTrigger: () => void): void {
  const latest = useRef(onTrigger)
  latest.current = onTrigger
  useEffect(() => {
    if (!active) return
    const onKeyDown = (event: KeyboardEvent) => {
      if (isPreviewAnnotateShortcutEvent(event)) {
        event.preventDefault()
        latest.current()
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [active])
}
