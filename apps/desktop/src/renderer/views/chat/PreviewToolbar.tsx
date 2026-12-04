import { useEffect, useRef, useState } from 'react'
import { Icon } from '../../components/Icon'
import { useTr } from '../../lib/use-language'
import { isPreviewAnnotateShortcutEvent } from './preview-stage-utils'
import './preview-stage.css'

export type PreviewZoomMode = 'fit' | 'percent'

export interface PreviewToolbarProps {
  filename: string
  pageCount?: number
  currentPage?: number
  zoomMode?: PreviewZoomMode
  zoomPercent?: number
  onZoomModeChange?: (mode: PreviewZoomMode) => void
  onZoomPercentChange?: (percent: number) => void
  searchQuery?: string
  onSearchQueryChange?: (query: string) => void
  searchMatchIndex?: number
  searchMatchCount?: number
  onSearchStep?: (delta: 1 | -1) => void
  selectionMode?: 'select' | 'area'
  onSelectionModeChange?: (mode: 'select' | 'area') => void
  commentsCount?: number
  commentsOpen?: boolean
  onToggleComments?: () => void
  onDownload?: () => void
  onClose?: () => void
}

export function PreviewToolbar({
  filename,
  pageCount,
  currentPage,
  zoomMode = 'fit',
  zoomPercent = 1,
  onZoomModeChange,
  onZoomPercentChange,
  searchQuery = '',
  onSearchQueryChange,
  searchMatchIndex = 0,
  searchMatchCount = 0,
  onSearchStep,
  selectionMode,
  onSelectionModeChange,
  commentsCount = 0,
  commentsOpen = false,
  onToggleComments,
  onDownload,
  onClose,
}: PreviewToolbarProps) {
  const tr = useTr()
  const [searchOpen, setSearchOpen] = useState(false)
  const searchInputRef = useRef<HTMLInputElement>(null)

  useEffect(() => {
    if (searchOpen) searchInputRef.current?.focus()
  }, [searchOpen])

  const stepZoom = (delta: number) => {
    const next = Math.max(0.4, Math.min(2.5, Math.round((zoomPercent + delta) * 100) / 100))
    onZoomModeChange?.('percent')
    onZoomPercentChange?.(next)
  }

  return (
    <>
      <div className="preview-toolbar">
        <div className="preview-toolbar-left">
          <Icon name="doc.text" size={14} color="var(--secondary)" />
          <span className="preview-toolbar-filename" title={filename}>{filename}</span>
          {pageCount && pageCount > 0 ? (
            <span className="preview-toolbar-page">{`${currentPage ?? 1} / ${pageCount}`}</span>
          ) : null}
        </div>
        <div className="preview-toolbar-controls">
          {onZoomPercentChange ? (
            <>
              <button
                type="button"
                className={`preview-tb-btn ${zoomMode === 'fit' ? 'active' : ''}`}
                title={tr('Zoom to fit')}
                onClick={() => onZoomModeChange?.(zoomMode === 'fit' ? 'percent' : 'fit')}
              >
                {tr('Zoom to fit')}
              </button>
              <button
                type="button"
                className="preview-tb-btn"
                title={tr('Zoom out')}
                aria-label={tr('Zoom out')}
                onClick={() => stepZoom(-0.15)}
              >
                <Icon name="minus.circle" size={12} />
              </button>
              <button
                type="button"
                className="preview-tb-btn"
                title={tr('Zoom')}
                onClick={() => {
                  onZoomModeChange?.('percent')
                  onZoomPercentChange(1)
                }}
              >
                {`${Math.round(zoomPercent * 100)}%`}
              </button>
              <button
                type="button"
                className="preview-tb-btn"
                title={tr('Zoom in')}
                aria-label={tr('Zoom in')}
                onClick={() => stepZoom(0.15)}
              >
                <Icon name="plus.circle" size={12} />
              </button>
              <span className="preview-tb-divider" />
            </>
          ) : null}

          {onSelectionModeChange && selectionMode ? (
            <>
              <button
                type="button"
                className={`preview-tb-btn ${selectionMode === 'area' ? 'active' : ''}`}
                title={tr('Select')}
                aria-label={tr('Select')}
                onClick={() => onSelectionModeChange(selectionMode === 'select' ? 'area' : 'select')}
              >
                <Icon name="viewfinder" size={12} />
              </button>
              <span className="preview-tb-divider" />
            </>
          ) : null}

          {onSearchQueryChange ? (
            <button
              type="button"
              className={`preview-tb-btn ${searchOpen ? 'active' : ''}`}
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

          {commentsCount > 0 && onToggleComments ? (
            <button
              type="button"
              className={`preview-tb-btn ${commentsOpen ? 'active' : ''}`}
              title={tr('{count} comments').replace('{count}', String(commentsCount))}
              onClick={onToggleComments}
            >
              <Icon name="bubble.left" size={12} />
              <span>{commentsCount}</span>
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
  hasText,
  onAnnotate,
  onCopy,
}: {
  x: number
  y: number
  hasText: boolean
  onAnnotate: () => void
  onCopy?: () => void
}) {
  const tr = useTr()
  const clampedX = Math.max(110, Math.min(typeof window !== 'undefined' ? window.innerWidth - 110 : x, x))
  const clampedY = Math.max(48, y)
  return (
    <div
      className="preview-selection-popover"
      style={{ left: `${clampedX}px`, top: `${clampedY}px` }}
      onMouseDown={(event) => event.preventDefault()}
    >
      <button type="button" className="primary" onClick={onAnnotate}>
        <span>{`${tr('Annotation')} / ${tr('Ask')}`}</span>
        <span className="preview-context-shortcut">⇧⌘X</span>
      </button>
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
  onCopy,
  onDismiss,
}: {
  x: number
  y: number
  hasText: boolean
  onAnnotate: () => void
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
