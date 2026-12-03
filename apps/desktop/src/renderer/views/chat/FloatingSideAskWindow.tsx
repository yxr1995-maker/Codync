import { useCallback, useEffect, useRef, useState, type PointerEvent, type ReactNode } from 'react'
import { IconButton } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import { useTr } from '../../lib/use-language'
import { clampGeometry, defaultGeometry, moveGeometry, resizeGeometry, type FloatingGeometry } from '@shared/floating-window'
import { SideAskPanel } from './SideAskPanel'
import './floating-side-ask.css'

/**
 * The side question beside the chat: a small window the user can drag anywhere and resize from its bottom-right
 * corner. It floats over the conversation without touching the right workbench, so a preview or the details can
 * stay open next to it. Drag and resize use Pointer Events so a mouse, pen or trackpad all behave the same.
 */
export function FloatingSideAskWindow({ open, children, onClose }: {
  open: boolean
  children: ReactNode
  onClose: () => void
}) {
  const tr = useTr()
  const [box, setBox] = useState<FloatingGeometry | null>(null)
  const gesture = useRef<{
    kind: 'move' | 'resize'
    start: { x: number; y: number }
    origin: FloatingGeometry
  } | null>(null)

  const place = useCallback(() => {
    setBox((current) => clampGeometry(current ?? defaultGeometry({ width: window.innerWidth, height: window.innerHeight }), {
      width: window.innerWidth,
      height: window.innerHeight,
    }))
  }, [])

  useEffect(() => {
    if (!open) return
    place()
    window.addEventListener('resize', place)
    return () => window.removeEventListener('resize', place)
  }, [open, place])

  const begin = useCallback((kind: 'move' | 'resize', event: PointerEvent<HTMLElement>) => {
    if (event.button !== 0 || !box) return
    event.preventDefault()
    event.currentTarget.setPointerCapture(event.pointerId)
    gesture.current = { kind, start: { x: event.clientX, y: event.clientY }, origin: box }
  }, [box])

  const continueGesture = useCallback((event: PointerEvent<HTMLElement>) => {
    const action = gesture.current
    if (!action) return
    const viewport = { width: window.innerWidth, height: window.innerHeight }
    const next = action.kind === 'move'
      ? moveGeometry(action.origin, action.start, { x: event.clientX, y: event.clientY })
      : resizeGeometry(action.origin, action.start, { x: event.clientX, y: event.clientY }, viewport)
    setBox(clampGeometry(next, viewport))
  }, [])

  const end = useCallback((event: PointerEvent<HTMLElement>) => {
    if (!gesture.current) return
    gesture.current = null
    if (event.currentTarget.hasPointerCapture(event.pointerId)) event.currentTarget.releasePointerCapture(event.pointerId)
  }, [])

  if (!open) return null
  return (
    <div
      className="floating-side-ask"
      style={box ? { left: box.x, top: box.y, width: box.width, height: box.height } : { visibility: 'hidden' }}
      role="dialog"
      aria-label={tr('Side question')}
    >
      <div
        className="floating-side-ask-titlebar"
        onPointerDown={(event) => begin('move', event)}
        onPointerMove={continueGesture}
        onPointerUp={end}
        onPointerCancel={end}
      >
        <Icon name="bubble.left.and.bubble.right" size={14} color="var(--secondary)" />
        <span className="floating-side-ask-drag-hint">{tr('Drag to move')}</span>
        <IconButton title={tr('Close side question')} icon="xmark" size={24} onClick={onClose} />
      </div>
      <div className="floating-side-ask-body">{children}</div>
      <div
        className="floating-side-ask-resize"
        title={tr('Drag to resize')}
        onPointerDown={(event) => begin('resize', event)}
        onPointerMove={continueGesture}
        onPointerUp={end}
        onPointerCancel={end}
      />
    </div>
  )
}

/** The panel's own frame: the floating window owns the drag bar, so the panel needs only its conversation. */
export function FloatingSideAskContent(props: Parameters<typeof SideAskPanel>[0]) {
  return <SideAskPanel {...props} floating />
}
