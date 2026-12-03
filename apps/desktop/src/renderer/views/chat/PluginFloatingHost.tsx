import { useCallback, useEffect, useRef, useState, type PointerEvent } from 'react'
import type { FloatingGeometry } from '@shared/floating-window'
import { IconButton } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import { useTr } from '../../lib/use-language'
import type { BotStore } from '../../store/bot-store'
import { PluginSlotFrame } from '../PluginSlotFrame'
import { closesSideAskOnKey, startsWindowGesture } from './floating-drag'
import {
  clampSlotGeometry,
  initialSlotGeometry,
  moveGeometry,
  resizeSlotGeometry,
  type PluginFloatingWindowItem,
} from './plugin-floating-state'
import './plugin-floating.css'

interface HostProps {
  computerId: string
  botId: string
  store: BotStore | null
  items: readonly PluginFloatingWindowItem[]
  escapeDisabled?: boolean
  onClose: (id: string) => void
  onExpandFullscreen?: (item: PluginFloatingWindowItem) => void
}

export function PluginFloatingHost({
  computerId,
  botId,
  store,
  items,
  escapeDisabled = false,
  onClose,
  onExpandFullscreen,
}: HostProps) {
  useEffect(() => {
    if (items.length === 0 || escapeDisabled) return
    const onKey = (event: KeyboardEvent) => {
      if (closesSideAskOnKey(event.key, event.isComposing)) {
        const top = items[items.length - 1]
        if (top) onClose(top.id)
      }
    }
    document.addEventListener('keydown', onKey)
    return () => document.removeEventListener('keydown', onKey)
  }, [escapeDisabled, items, onClose])

  if (items.length === 0) return null
  return (
    <>
      {items.map((item, idx) => (
        <PluginFloatingWindowCard
          key={item.id}
          computerId={computerId}
          botId={botId}
          store={store}
          item={item}
          cascadeIndex={idx}
          onClose={() => onClose(item.id)}
          onExpandFullscreen={onExpandFullscreen ? () => onExpandFullscreen(item) : undefined}
        />
      ))}
    </>
  )
}

function PluginFloatingWindowCard({
  computerId,
  botId,
  store,
  item,
  cascadeIndex,
  onClose,
  onExpandFullscreen,
}: {
  computerId: string
  botId: string
  store: BotStore | null
  item: PluginFloatingWindowItem
  cascadeIndex: number
  onClose: () => void
  onExpandFullscreen?: () => void
}) {
  const tr = useTr()
  const [box, setBox] = useState<FloatingGeometry>(() =>
    initialSlotGeometry(
      item.slot,
      { width: window.innerWidth, height: window.innerHeight },
      { width: item.width, height: item.height, cascadeIndex },
    ),
  )
  const [activeGesture, setActiveGesture] = useState<'move' | 'resize' | null>(null)
  const gesture = useRef<{
    kind: 'move' | 'resize'
    start: { x: number; y: number }
    origin: FloatingGeometry
  } | null>(null)

  const clampCurrent = useCallback(() => {
    setBox((current) =>
      clampSlotGeometry(current, { width: window.innerWidth, height: window.innerHeight }, item.slot),
    )
  }, [item.slot])

  useEffect(() => {
    clampCurrent()
    window.addEventListener('resize', clampCurrent)
    return () => window.removeEventListener('resize', clampCurrent)
  }, [clampCurrent])

  const begin = useCallback(
    (kind: 'move' | 'resize', event: PointerEvent<HTMLElement>) => {
      if (event.button !== 0 || !startsWindowGesture(kind, event.target)) return
      event.preventDefault()
      event.currentTarget.setPointerCapture(event.pointerId)
      gesture.current = { kind, start: { x: event.clientX, y: event.clientY }, origin: box }
      setActiveGesture(kind)
    },
    [box],
  )

  const continueGesture = useCallback(
    (event: PointerEvent<HTMLElement>) => {
      const action = gesture.current
      if (!action) return
      const viewport = { width: window.innerWidth, height: window.innerHeight }
      const next =
        action.kind === 'move'
          ? moveGeometry(action.origin, action.start, { x: event.clientX, y: event.clientY })
          : resizeSlotGeometry(action.origin, action.start, { x: event.clientX, y: event.clientY }, viewport, item.slot)
      setBox(clampSlotGeometry(next, viewport, item.slot))
    },
    [item.slot],
  )

  const endGesture = useCallback((event: PointerEvent<HTMLElement>) => {
    if (!gesture.current) return
    gesture.current = null
    setActiveGesture(null)
    if (event.currentTarget.hasPointerCapture(event.pointerId)) {
      event.currentTarget.releasePointerCapture(event.pointerId)
    }
  }, [])

  return (
    <div
      className={`plugin-floating-window ${item.slot === 'pip' ? 'plugin-floating-pip' : ''} ${activeGesture ? 'is-gesturing' : ''}`}
      style={{ left: box.x, top: box.y, width: box.width, height: box.height }}
      role="dialog"
      aria-label={item.title}
      data-plugin-floating={item.pluginId}
      data-plugin-slot-kind={item.slot}
    >
      <div
        className="plugin-floating-titlebar"
        title={tr('Drag to move')}
        onPointerDown={(event) => begin('move', event)}
        onPointerMove={continueGesture}
        onPointerUp={endGesture}
        onPointerCancel={endGesture}
      >
        <Icon name={item.icon || 'puzzlepiece'} size={13} color="var(--secondary)" />
        <span className="plugin-floating-title">{item.title}</span>
        {item.slot === 'pip' ? <span className="plugin-floating-badge">PiP</span> : null}
        <span className="plugin-floating-space" />
        {onExpandFullscreen ? (
          <IconButton
            title={tr('Expand')}
            icon="arrow.up.left.and.arrow.down.right"
            size={24}
            onClick={onExpandFullscreen}
          />
        ) : null}
        <IconButton title={tr('Close')} icon="xmark" size={24} onClick={onClose} />
      </div>
      <div className="plugin-floating-body" data-no-drag>
        <PluginSlotFrame
          computerId={computerId}
          pluginId={item.pluginId}
          entry={item.entry}
          boundBotId={botId}
          store={store}
          toolContext={item.toolContext}
          onEscape={onClose}
          className="plugin-floating-frame"
        />
      </div>
      <div
        className="plugin-floating-resize"
        title={tr('Drag to resize')}
        onPointerDown={(event) => begin('resize', event)}
        onPointerMove={continueGesture}
        onPointerUp={endGesture}
        onPointerCancel={endGesture}
      />
    </div>
  )
}
