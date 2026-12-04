import { useLayoutEffect, useRef, useState, type ReactNode, type RefObject } from 'react'
import { ResizeHandle } from '../../components/Controls'
import { usePresence } from '../../components/Overlay'
import { useTr } from '../../lib/use-language'
import { fitPanel, fitsBeside, PANEL_MIN } from './side-panel-width'

/**
 * The panel beside the conversation. The conversation takes its new width at once (one layout,
 * however long the chat), then the panel slides in or out over it; its edge drags the width. The
 * slide moves `right`, not a transform: window drag regions (the panel's top band) follow layout,
 * and a transform would leave them where the slide started, over the corner buttons. `filled`: the panel covers
 * the conversation (which keeps its layout under it) until it is restored.
 */
export function ChatSidePanel({ open, filled, overlay = false, width, min = PANEL_MIN, max, step, onResize, children }: {
  open: boolean
  filled: boolean
  /** No room to split: the panel covers the conversation's trailing edge without taking layout width. */
  overlay?: boolean
  width: number
  min?: number
  max: number
  step?: number
  onResize: (width: number) => void
  children: ReactNode
}) {
  const tr = useTr()
  // Animate explicit open/close actions without animating the initial mount.
  const { mounted, shown } = usePresence(open, 300, false)
  const last = useRef({ width, children })
  if (open) last.current = { width, children }
  const content = open ? { width, children } : last.current
  // The content plus the edge's hairline.
  const panelWidth = content.width + 1
  return (
    <>
      <div className="side-panel-slot" style={{ width: open && !overlay ? panelWidth : 0 }} />
      {mounted ? (
        <div className="side-panel" inert={!open} style={{ width: filled ? '100%' : panelWidth, right: shown ? 0 : -panelWidth }}>
          {filled ? null : <ResizeHandle label={tr('Resize panel')} width={content.width} min={min} max={max} edge="leading" step={step} onResize={onResize} />}
          <div className="side-panel-content" style={{ width: filled ? '100%' : content.width }}>{content.children}</div>
        </div>
      ) : null}
    </>
  )
}

/**
 * The panel's width beside the view `view` measures, which keeps `keep` of its width. The width is measured, not
 * rendered: a resize re-renders the view only when what the panel shows changes. Not `beside`: the panel covers the view.
 */
export function useSidePanelWidth(view: RefObject<HTMLElement | null>, keep: number, wanted: number, minWidth = PANEL_MIN, maxWidth = Infinity) {
  const room = useRef(1200)
  const want = useRef(wanted)
  want.current = wanted
  const [, setShown] = useState('')
  useLayoutEffect(() => {
    const el = view.current
    if (!el) return
    const observer = new ResizeObserver(([e]) => {
      room.current = e!.contentRect.width
      setShown(`${fitsBeside(room.current, keep, minWidth)} ${fitPanel(want.current, room.current, keep + 1, minWidth, maxWidth)}`)
    })
    observer.observe(el)
    return () => observer.disconnect()
  }, [view, keep, minWidth, maxWidth])
  const fit = (w: number) => fitPanel(w, room.current, keep + 1, minWidth, maxWidth)
  return { beside: fitsBeside(room.current, keep, minWidth), width: fit(wanted), max: fit(maxWidth), fit }
}
