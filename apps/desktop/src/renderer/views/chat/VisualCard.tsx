import { useEffect, useId, useMemo, useRef, useState } from 'react'
import type { PreviewVisualAnchor } from '../../../shared/preview-annotations'
import { Button, IconButton } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import { HStack, VStack } from '../../components/Stack'
import { Text } from '../../components/Text'
import { useCopied } from '../../lib/use-copied'
import { useTr } from '../../lib/use-language'
import type { RectBoxPx } from './preview-doc-utils'
import {
  compareCellAnchor,
  compareColumnAnchor,
  compareRowAnchor,
  diagramNodeAnchor,
  metricItemAnchor,
  metricStatAnchor,
  pickOptionAnchor,
  visualCardWholeAnchor,
} from './visual-preview-adapter'
import {
  formatPickResponse,
  layoutDiagram,
  sanitizeVisualUrl,
  submitPickReply,
  visualToPlainText,
  type BubbleVisualCard,
  type PickSendFn,
  type VisualCompareCard,
  type VisualDiagramCard,
  type VisualMetricsCard,
  type VisualPickCard,
} from './visual-cards'
import './visual-card.css'

export interface VisualCardProps {
  card: BubbleVisualCard
  zoomed?: boolean
  onExpand?: () => void
  onOpenPreview?: (target: string) => void
  onDraft?: (text: string) => void
  onSend?: PickSendFn
  pickSent?: boolean
  onMarkPickSent?: () => void
  onAnnotate?: () => void
  onAnnotateTarget?: (anchor: PreviewVisualAnchor, anchorRect?: RectBoxPx) => void
  annotatedTargets?: ReadonlyMap<string, number>
  activeTarget?: string | null
}

function rectOf(el: Element): RectBoxPx {
  const r = el.getBoundingClientRect()
  return { left: r.left, top: r.top, right: r.right, bottom: r.bottom }
}

const CHART_PALETTE = [
  'var(--chart-1)',
  'var(--chart-2)',
  'var(--chart-3)',
  'var(--chart-4)',
  'var(--chart-5)',
  'var(--chart-6)',
  'var(--chart-7)',
  'var(--chart-8)',
]

function chartColor(index: number): string {
  return CHART_PALETTE[index % CHART_PALETTE.length]!
}

function wrapDiagramLabel(label: string, maxChars = 18): string[] {
  const clean = label.trim()
  if (clean.length <= maxChars) return [clean]
  const words = clean.split(/\s+/)
  if (words.length === 1) {
    return [clean.slice(0, maxChars - 1) + '…']
  }
  const line1: string[] = []
  const line2: string[] = []
  let onFirst = true
  for (const word of words) {
    if (onFirst && (line1.join(' ').length + word.length + (line1.length ? 1 : 0)) <= maxChars) {
      line1.push(word)
    } else {
      onFirst = false
      line2.push(word)
    }
  }
  if (!line1.length) return [clean.slice(0, maxChars - 1) + '…']
  const second = line2.join(' ')
  if (!second) return [line1.join(' ')]
  return [line1.join(' '), second.length > maxChars ? second.slice(0, maxChars - 1) + '…' : second]
}

export function VisualCard({
  card,
  zoomed = false,
  onExpand,
  onOpenPreview,
  onDraft,
  onSend,
  pickSent = false,
  onMarkPickSent,
  onAnnotate,
  onAnnotateTarget,
  annotatedTargets,
  activeTarget = null,
}: VisualCardProps) {
  const tr = useTr()
  const openLink = (rawUrl: string) => {
    const safe = sanitizeVisualUrl(rawUrl)
    if (!safe) return
    if (safe.toLowerCase().startsWith('codync-preview:')) {
      onOpenPreview?.(safe)
      return
    }
    window.codync.app.openExternal(safe)
  }

  const annotatable = Boolean(onAnnotateTarget)
  const cardAnnotatedCount = annotatedTargets?.get('card') ?? 0

  return (
    <section
      className={`visual-card${zoomed ? ' zoomed' : ''}${annotatable ? ' annotatable' : ''}`}
      aria-label={card.title}
      data-visual-target="card"
    >
      <header className="visual-card-header">
        <div className="visual-card-title-row">
          <Text as="h3" size="subheadline" weight="semibold" tone="text" className="selectable">
            {card.title}
          </Text>
          {card.type === 'metrics' && card.status ? (
            <span className={`visual-badge tone-${card.status.tone}`}>{card.status.label}</span>
          ) : null}
          {cardAnnotatedCount > 0 ? <span className="visual-target-dot">{cardAnnotatedCount}</span> : null}
        </div>
        <div className="visual-card-header-actions">
          {onAnnotate ? (
            <Button kind="secondary" onClick={onAnnotate}>{tr('Annotate')}</Button>
          ) : onAnnotateTarget ? (
            <Button
              kind="secondary"
              onClick={() => onAnnotateTarget(visualCardWholeAnchor(card))}
            >
              {tr('Annotate')}
            </Button>
          ) : null}
          {!zoomed && onExpand ? (
            <IconButton
              title="Expand"
              icon="arrow.up.left.and.arrow.down.right"
              size={24}
              className="visual-card-expand"
              onClick={onExpand}
            />
          ) : null}
        </div>
      </header>

      {card.type === 'compare' ? (
        <CompareBody
          card={card}
          onOpenLink={openLink}
          onAnnotateTarget={onAnnotateTarget}
          annotatedTargets={annotatedTargets}
          activeTarget={activeTarget}
          tr={tr}
        />
      ) : card.type === 'diagram' ? (
        <DiagramBody
          card={card}
          zoomed={zoomed}
          onAnnotateTarget={onAnnotateTarget}
          annotatedTargets={annotatedTargets}
          activeTarget={activeTarget}
          tr={tr}
        />
      ) : card.type === 'metrics' ? (
        <MetricsBody
          card={card}
          onAnnotateTarget={onAnnotateTarget}
          annotatedTargets={annotatedTargets}
          activeTarget={activeTarget}
        />
      ) : (
        <PickBody
          card={card}
          onDraft={onDraft}
          onSend={onSend}
          pickSent={pickSent}
          onMarkPickSent={onMarkPickSent}
          onAnnotateTarget={onAnnotateTarget}
          annotatedTargets={annotatedTargets}
          activeTarget={activeTarget}
          tr={tr}
        />
      )}

      {card.note ? <p className="visual-card-note selectable">{card.note}</p> : null}
    </section>
  )
}

function CompareBody({
  card,
  onOpenLink,
  onAnnotateTarget,
  annotatedTargets,
  activeTarget,
  tr,
}: {
  card: VisualCompareCard
  onOpenLink: (url: string) => void
  onAnnotateTarget?: (anchor: PreviewVisualAnchor, anchorRect?: RectBoxPx) => void
  annotatedTargets?: ReadonlyMap<string, number>
  activeTarget?: string | null
  tr: (text: string) => string
}) {
  return (
    <>
      {card.verdict ? <p className="visual-card-verdict selectable">{card.verdict}</p> : null}
      <div className="visual-compare-scroll">
        <table className="visual-compare-table">
          <thead>
            <tr>
              <th aria-label="Metric" />
              {card.columns.map((col, idx) => {
                const target = `col:${idx}`
                const count = annotatedTargets?.get(target) ?? 0
                const cls = [
                  card.winner === idx ? 'winner' : '',
                  onAnnotateTarget ? 'annotatable' : '',
                  count > 0 ? 'annotated' : '',
                  activeTarget === target ? 'active-target' : '',
                ].filter(Boolean).join(' ')
                return (
                  <th
                    key={`${idx}-${col.label}`}
                    data-visual-target={target}
                    className={cls || undefined}
                    onClick={onAnnotateTarget ? (event) => onAnnotateTarget(compareColumnAnchor(card, idx), rectOf(event.currentTarget)) : undefined}
                  >
                    <div className="visual-col-head">
                      <div className="visual-col-title-line">
                        {col.url ? (
                          <button
                            type="button"
                            className="visual-col-link"
                            onClick={(event) => {
                              event.stopPropagation()
                              onOpenLink(col.url!)
                            }}
                          >
                            <span>{col.label}</span>
                            <Icon name="arrow.up.right.square" size={11} />
                          </button>
                        ) : (
                          <span className="selectable">{col.label}</span>
                        )}
                        {card.winner === idx ? (
                          <span className="visual-badge winner">{tr('Recommended')}</span>
                        ) : null}
                        {count > 0 ? <span className="visual-target-dot">{count}</span> : null}
                      </div>
                      {col.sub ? <span className="visual-col-sub selectable">{col.sub}</span> : null}
                    </div>
                  </th>
                )
              })}
            </tr>
          </thead>
          <tbody>
            {card.rows.map((row, rIdx) => {
              const maxAmount = row.amounts ? Math.max(...row.amounts, 0) : 0
              const rowTarget = `row:${rIdx}`
              const rowCount = annotatedTargets?.get(rowTarget) ?? 0
              const rowCls = [
                'visual-compare-row-label',
                'selectable',
                onAnnotateTarget ? 'annotatable' : '',
                rowCount > 0 ? 'annotated' : '',
                activeTarget === rowTarget ? 'active-target' : '',
              ].filter(Boolean).join(' ')
              return (
                <tr key={`${rIdx}-${row.label}`}>
                  <td
                    data-visual-target={rowTarget}
                    className={rowCls}
                    onClick={onAnnotateTarget ? (event) => onAnnotateTarget(compareRowAnchor(card, rIdx), rectOf(event.currentTarget)) : undefined}
                  >
                    <span className="visual-col-title-line">
                      <span>{row.label}</span>
                      {rowCount > 0 ? <span className="visual-target-dot">{rowCount}</span> : null}
                    </span>
                  </td>
                  {row.values.map((val, cIdx) => {
                    const amount = row.amounts?.[cIdx]
                    const pct = amount !== undefined && maxAmount > 0 ? Math.max(4, Math.round((amount / maxAmount) * 100)) : 0
                    const cellTarget = `cell:${rIdx}:${cIdx}`
                    const cellCount = annotatedTargets?.get(cellTarget) ?? 0
                    const cellCls = [
                      card.winner === cIdx ? 'winner' : '',
                      onAnnotateTarget ? 'annotatable' : '',
                      cellCount > 0 ? 'annotated' : '',
                      activeTarget === cellTarget ? 'active-target' : '',
                    ].filter(Boolean).join(' ')
                    return (
                      <td
                        key={cIdx}
                        data-visual-target={cellTarget}
                        className={cellCls || undefined}
                        onClick={onAnnotateTarget ? (event) => onAnnotateTarget(compareCellAnchor(card, rIdx, cIdx), rectOf(event.currentTarget)) : undefined}
                      >
                        <div className="visual-compare-cell">
                          <span className="visual-col-title-line">
                            <span className={`visual-compare-val selectable${row.best === cIdx ? ' best' : ''}`}>
                              {val || '—'}
                            </span>
                            {cellCount > 0 ? <span className="visual-target-dot">{cellCount}</span> : null}
                          </span>
                          {amount !== undefined ? (
                            <div className="visual-bar-track" aria-hidden>
                              <div
                                className="visual-bar-fill"
                                style={{
                                  width: `${amount === 0 ? 0 : pct}%`,
                                  backgroundColor: row.best === cIdx || card.winner === cIdx ? 'var(--chart-2)' : chartColor(cIdx),
                                }}
                              />
                            </div>
                          ) : null}
                        </div>
                      </td>
                    )
                  })}
                </tr>
              )
            })}
          </tbody>
        </table>
      </div>
    </>
  )
}

function DiagramBody({
  card,
  zoomed,
  onAnnotateTarget,
  annotatedTargets,
  activeTarget,
  tr,
}: {
  card: VisualDiagramCard
  zoomed: boolean
  onAnnotateTarget?: (anchor: PreviewVisualAnchor, anchorRect?: RectBoxPx) => void
  annotatedTargets?: ReadonlyMap<string, number>
  activeTarget?: string | null
  tr: (text: string) => string
}) {
  const stageRef = useRef<HTMLDivElement>(null)
  const [stageWidth, setStageWidth] = useState(zoomed ? 560 : 420)
  const [selectedId, setSelectedId] = useState<string | null>(null)
  const rawId = useId()
  const markerPrefix = rawId.replace(/[^a-zA-Z0-9_-]/g, '')

  useEffect(() => {
    const el = stageRef.current
    if (!el || typeof ResizeObserver === 'undefined') return
    const update = () => {
      const w = Math.floor(el.getBoundingClientRect().width)
      if (w >= 220) setStageWidth(w)
    }
    update()
    const observer = new ResizeObserver(update)
    observer.observe(el)
    return () => observer.disconnect()
  }, [])

  const layout = useMemo(
    () => layoutDiagram(card.nodes, card.edges, stageWidth),
    [card.nodes, card.edges, stageWidth],
  )

  const selectedNode = useMemo(
    () => (selectedId ? card.nodes.find((n) => n.id === selectedId) ?? null : null),
    [card.nodes, selectedId],
  )

  const { activeEdges, activeNodes } = useMemo(() => {
    const eSet = new Set<number>()
    const nSet = new Set<string>()
    if (!selectedId) return { activeEdges: eSet, activeNodes: nSet }
    nSet.add(selectedId)
    for (const edge of layout.edges) {
      if (edge.from === selectedId || edge.to === selectedId) {
        eSet.add(edge.index)
        nSet.add(edge.from)
        nSet.add(edge.to)
      }
    }
    return { activeEdges: eSet, activeNodes: nSet }
  }, [layout.edges, selectedId])

  return (
    <>
      <div className="visual-diagram-stage" ref={stageRef}>
        <svg
          className="visual-diagram-svg"
          width={layout.width}
          height={layout.height}
          viewBox={`0 0 ${layout.width} ${layout.height}`}
          role="img"
          aria-label={card.title}
        >
          <defs>
            <marker id={`${markerPrefix}-arrow`} viewBox="0 0 10 10" refX="8.5" refY="5" markerWidth="6" markerHeight="6" orient="auto-start-reverse">
              <path d="M 1 1.5 L 9 5 L 1 8.5 z" fill="var(--chart-line-1)" />
            </marker>
            <marker id={`${markerPrefix}-arrow-active`} viewBox="0 0 10 10" refX="8.5" refY="5" markerWidth="6" markerHeight="6" orient="auto-start-reverse">
              <path d="M 1 1.5 L 9 5 L 1 8.5 z" fill="var(--chart-line-2)" />
            </marker>
            <marker id={`${markerPrefix}-arrow-back`} viewBox="0 0 10 10" refX="8.5" refY="5" markerWidth="6" markerHeight="6" orient="auto-start-reverse">
              <path d="M 1 1.5 L 9 5 L 1 8.5 z" fill="var(--chart-line-3)" />
            </marker>
          </defs>

          {layout.edges.map((edge) => {
            const isActive = activeEdges.has(edge.index)
            const isDimmed = selectedId !== null && !isActive
            const markerId = isActive
              ? `${markerPrefix}-arrow-active`
              : edge.isBackEdge
                ? `${markerPrefix}-arrow-back`
                : `${markerPrefix}-arrow`
            const cls = [
              'visual-diagram-edge',
              edge.isBackEdge ? 'back' : '',
              isActive ? 'active' : '',
              isDimmed ? 'dimmed' : '',
            ].filter(Boolean).join(' ')
            return (
              <g key={`e-${edge.index}`} className={cls}>
                <path className="visual-diagram-edge-path" d={edge.path} markerEnd={`url(#${markerId})`} />
                {edge.label ? (
                  <text className="visual-diagram-edge-label" x={edge.labelX} y={edge.labelY}>
                    {edge.label}
                  </text>
                ) : null}
              </g>
            )
          })}

          {layout.nodes.map((node) => {
            const isSelected = selectedId === node.id
            const isDimmed = selectedId !== null && !activeNodes.has(node.id)
            const target = `node:${node.id}`
            const noteCount = annotatedTargets?.get(target) ?? 0
            const isActiveTarget = activeTarget === target
            const lines = wrapDiagramLabel(node.label)
            const cls = [
              'visual-diagram-node',
              isSelected ? 'selected' : '',
              isDimmed ? 'dimmed' : '',
              noteCount > 0 ? 'annotated' : '',
              isActiveTarget ? 'active-target' : '',
            ].filter(Boolean).join(' ')
            return (
              <g
                key={node.id}
                data-visual-target={target}
                className={cls}
                role="button"
                tabIndex={0}
                aria-pressed={isSelected}
                aria-label={node.label}
                onClick={() => setSelectedId((cur) => (cur === node.id ? null : node.id))}
                onDoubleClick={onAnnotateTarget ? (event) => {
                  setSelectedId(node.id)
                  onAnnotateTarget(diagramNodeAnchor(card, node.id), rectOf(event.currentTarget))
                } : undefined}
                onContextMenu={onAnnotateTarget ? (event) => {
                  event.preventDefault()
                  setSelectedId(node.id)
                  onAnnotateTarget(diagramNodeAnchor(card, node.id), rectOf(event.currentTarget))
                } : undefined}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' || e.key === ' ') {
                    e.preventDefault()
                    setSelectedId((cur) => (cur === node.id ? null : node.id))
                  }
                }}
              >
                <title>{node.detail ? `${node.label} — ${node.detail}` : node.label}</title>
                <rect className="visual-diagram-node-rect" x={node.x} y={node.y} width={node.w} height={node.h} rx={10} ry={10} />
                {noteCount > 0 ? (
                  <circle className="visual-diagram-annot-dot" cx={node.x + node.w - 8} cy={node.y + 8} r={4} />
                ) : null}
                {lines.length === 1 ? (
                  <text className="visual-diagram-node-label" x={node.cx} y={node.cy}>
                    {lines[0]}
                  </text>
                ) : (
                  <text className="visual-diagram-node-label" x={node.cx} y={node.cy - 7}>
                    <tspan x={node.cx} dy="0">{lines[0]}</tspan>
                    <tspan x={node.cx} dy="14">{lines[1]}</tspan>
                  </text>
                )}
              </g>
            )
          })}
        </svg>
      </div>

      {selectedNode ? (
        <div className="visual-diagram-detail">
          <VStack gap={2} grow>
            <Text size="caption" weight="semibold" tone="text" className="selectable">{selectedNode.label}</Text>
            <Text size="caption" tone="secondary" className="selectable">
              {selectedNode.detail ?? tr('No additional details')}
            </Text>
          </VStack>
          {onAnnotateTarget ? (
            <Button
              kind="secondary"
              onClick={() => onAnnotateTarget(diagramNodeAnchor(card, selectedNode.id))}
            >
              {tr('Annotate')}
            </Button>
          ) : null}
          <IconButton title="Clear selection" icon="xmark" size={22} onClick={() => setSelectedId(null)} />
        </div>
      ) : null}
    </>
  )
}

function MetricsBody({
  card,
  onAnnotateTarget,
  annotatedTargets,
  activeTarget,
}: {
  card: VisualMetricsCard
  onAnnotateTarget?: (anchor: PreviewVisualAnchor, anchorRect?: RectBoxPx) => void
  annotatedTargets?: ReadonlyMap<string, number>
  activeTarget?: string | null
}) {
  const [copiedIndex, setCopiedIndex] = useState<number | null>(null)

  const copyValue = (index: number, value: string) => {
    window.codync.app.copy(value)
    setCopiedIndex(index)
    setTimeout(() => {
      setCopiedIndex((cur) => (cur === index ? null : cur))
    }, 1500)
  }

  return (
    <>
      {card.stats?.length ? (
        <div className="visual-stats-grid">
          {card.stats.map((stat, idx) => {
            const target = `stat:${idx}`
            const count = annotatedTargets?.get(target) ?? 0
            const cls = [
              'visual-stat-tile',
              onAnnotateTarget ? 'annotatable' : '',
              count > 0 ? 'annotated' : '',
              activeTarget === target ? 'active-target' : '',
            ].filter(Boolean).join(' ')
            return (
              <div
                key={`${idx}-${stat.label}`}
                data-visual-target={target}
                className={cls}
                role={onAnnotateTarget ? 'button' : undefined}
                tabIndex={onAnnotateTarget ? 0 : undefined}
                onClick={onAnnotateTarget ? (event) => onAnnotateTarget(metricStatAnchor(card, idx), rectOf(event.currentTarget)) : undefined}
                onKeyDown={onAnnotateTarget ? (event) => {
                  if (event.key === 'Enter' || event.key === ' ') {
                    event.preventDefault()
                    onAnnotateTarget(metricStatAnchor(card, idx), rectOf(event.currentTarget))
                  }
                } : undefined}
              >
                <HStack gap={4} align="center" justify="space-between">
                  <Text size="caption" tone="secondary" truncate>{stat.label}</Text>
                  {count > 0 ? <span className="visual-target-dot">{count}</span> : null}
                </HStack>
                <span className="visual-stat-value selectable">{stat.value}</span>
                {stat.sub ? <Text size="caption2" tone="tertiary" className="selectable">{stat.sub}</Text> : null}
              </div>
            )
          })}
        </div>
      ) : null}

      {card.items?.length ? (
        <div className="visual-items-list">
          {card.items.map((item, idx) => {
            const target = `item:${idx}`
            const count = annotatedTargets?.get(target) ?? 0
            const cls = [
              'visual-item-row',
              onAnnotateTarget ? 'annotatable' : '',
              count > 0 ? 'annotated' : '',
              activeTarget === target ? 'active-target' : '',
            ].filter(Boolean).join(' ')
            return (
              <div
                key={`${idx}-${item.label}`}
                data-visual-target={target}
                className={cls}
                role={onAnnotateTarget ? 'button' : undefined}
                tabIndex={onAnnotateTarget ? 0 : undefined}
                onClick={onAnnotateTarget ? (event) => onAnnotateTarget(metricItemAnchor(card, idx), rectOf(event.currentTarget)) : undefined}
                onKeyDown={onAnnotateTarget ? (event) => {
                  if (event.key === 'Enter' || event.key === ' ') {
                    event.preventDefault()
                    onAnnotateTarget(metricItemAnchor(card, idx), rectOf(event.currentTarget))
                  }
                } : undefined}
              >
                <Text size="callout" weight={item.strong ? 'semibold' : 'regular'} tone="secondary" className="selectable">
                  {item.label}
                </Text>
                <div className="visual-item-right">
                  {count > 0 ? <span className="visual-target-dot">{count}</span> : null}
                  <Text
                    size="callout"
                    weight={item.strong ? 'semibold' : 'medium'}
                    tone="text"
                    tabular
                    className="selectable"
                  >
                    {item.value}
                  </Text>
                  {item.copy ? (
                    <IconButton
                      title={copiedIndex === idx ? 'Copied' : 'Copy'}
                      icon={copiedIndex === idx ? 'checkmark' : 'square.on.square'}
                      size={22}
                      onClick={(event) => {
                        event.stopPropagation()
                        copyValue(idx, item.value)
                      }}
                    />
                  ) : null}
                </div>
              </div>
            )
          })}
        </div>
      ) : null}
    </>
  )
}

function PickBody({
  card,
  onDraft,
  onSend,
  pickSent,
  onMarkPickSent,
  onAnnotateTarget,
  annotatedTargets,
  activeTarget,
  tr,
}: {
  card: VisualPickCard
  onDraft?: (text: string) => void
  onSend?: PickSendFn
  pickSent: boolean
  onMarkPickSent?: () => void
  onAnnotateTarget?: (anchor: PreviewVisualAnchor, anchorRect?: RectBoxPx) => void
  annotatedTargets?: ReadonlyMap<string, number>
  activeTarget?: string | null
  tr: (text: string) => string
}) {
  const [selectedIds, setSelectedIds] = useState<string[]>([])
  const [customText, setCustomText] = useState('')
  const [sending, setSending] = useState(false)
  const [localSent, setLocalSent] = useState(false)
  const mountedRef = useRef(true)
  const sendingRef = useRef(false)
  useEffect(() => {
    mountedRef.current = true
    return () => {
      mountedRef.current = false
    }
  }, [])
  const locked = pickSent || localSent
  const busy = locked || sending
  const multi = Boolean(card.multiple)

  const toggleOption = (id: string) => {
    if (busy) return
    if (multi) {
      setSelectedIds((prev) => (prev.includes(id) ? prev.filter((item) => item !== id) : [...prev, id]))
    } else {
      setSelectedIds((prev) => (prev[0] === id ? [] : [id]))
    }
  }

  const replyText = formatPickResponse(card, selectedIds, customText)

  return (
    <>
      {card.question ? <p className="visual-pick-question selectable">{card.question}</p> : null}
      <div className="visual-pick-options" role={multi ? 'group' : 'radiogroup'} aria-label={card.title}>
        {card.options.map((opt) => {
          const isSelected = selectedIds.includes(opt.id)
          const target = `option:${opt.id}`
          const count = annotatedTargets?.get(target) ?? 0
          const cls = [
            'visual-pick-option',
            isSelected ? 'selected' : '',
            count > 0 ? 'annotated' : '',
            activeTarget === target ? 'active-target' : '',
          ].filter(Boolean).join(' ')
          const optionButton = (
            <button
              key={onAnnotateTarget ? undefined : opt.id}
              type="button"
              disabled={busy}
              data-visual-target={target}
              role={multi ? 'checkbox' : 'radio'}
              aria-checked={isSelected}
              className={cls}
              onClick={() => toggleOption(opt.id)}
            >
              <span className={`visual-pick-indicator${multi ? ' multi' : ''}`} aria-hidden>
                {isSelected ? <Icon name="checkmark" size={10} weight="bold" /> : null}
              </span>
              <VStack gap={2} grow>
                <HStack gap={6} align="center">
                  <Text size="callout" weight="medium" tone="text">{opt.label}</Text>
                  {opt.badge ? <span className="visual-badge tone-neutral">{opt.badge}</span> : null}
                  {count > 0 ? <span className="visual-target-dot">{count}</span> : null}
                </HStack>
                {opt.sub ? <Text size="caption" tone="secondary">{opt.sub}</Text> : null}
              </VStack>
            </button>
          )
          if (!onAnnotateTarget) return optionButton
          return (
            <div key={opt.id} className="visual-pick-option-row">
              {optionButton}
              <IconButton
                title="Annotate"
                icon="text.bubble"
                size={22}
                className="visual-pick-annotate-btn"
                onClick={(event) => {
                  event.stopPropagation()
                  onAnnotateTarget(pickOptionAnchor(card, opt.id), rectOf(event.currentTarget))
                }}
              />
            </div>
          )
        })}
      </div>

      {card.allowCustom ? (
        <input
          type="text"
          className="visual-pick-custom"
          value={customText}
          disabled={busy}
          placeholder={tr('Add a note or custom option…')}
          aria-label={tr('Add a note or custom option…')}
          onChange={(e) => setCustomText(e.target.value)}
        />
      ) : null}

      {onDraft || onSend ? (
        <div className="visual-pick-actions">
          {locked ? (
            <span className="visual-pick-sent">
              <Icon name="checkmark" size={12} weight="semibold" />
              <span>{tr('Sent')}</span>
            </span>
          ) : (
            <>
              {onDraft ? (
                <Button kind="secondary" disabled={!replyText || sending} onClick={() => onDraft(replyText)}>
                  Fill draft
                </Button>
              ) : null}
              {onSend ? (
                <Button
                  kind="primary"
                  disabled={!replyText || sending}
                  onClick={() => {
                    if (locked || sendingRef.current || !replyText) return
                    sendingRef.current = true
                    void submitPickReply(replyText, onSend, {
                      isMounted: () => mountedRef.current,
                      setSending: (next) => {
                        if (!next) sendingRef.current = false
                        setSending(next)
                      },
                      markSent: () => {
                        setLocalSent(true)
                        onMarkPickSent?.()
                      },
                    })
                  }}
                >
                  {sending ? 'Sending…' : 'Send'}
                </Button>
              ) : null}
            </>
          )}
        </div>
      ) : null}
    </>
  )
}

export function VisualZoomPanel({
  card,
  onClose,
  onOpenPreview,
  onDraft,
  onSend,
  pickSent = false,
  onMarkPickSent,
  onAnnotate,
}: {
  card: BubbleVisualCard
  onClose: () => void
  onOpenPreview?: (target: string) => void
  onDraft?: (text: string) => void
  onSend?: PickSendFn
  pickSent?: boolean
  onMarkPickSent?: () => void
  onAnnotate?: () => void
}) {
  const tr = useTr()
  const [copied, copyPlain] = useCopied()

  return (
    <div className="visual-zoom-panel">
      <header className="visual-zoom-header">
        <Text size="headline" weight="semibold" tone="text" truncate>
          {card.title}
        </Text>
        <div className="visual-zoom-actions">
          {onAnnotate ? <Button kind="secondary" onClick={onAnnotate}>{tr('Annotate')}</Button> : null}
          <Button
            kind="secondary"
            onClick={() => copyPlain(visualToPlainText(card))}
          >
            {tr(copied ? 'Copied' : 'Copy plain text')}
          </Button>
          <IconButton title="Close" icon="xmark" size={26} onClick={onClose} />
        </div>
      </header>
      <div className="visual-zoom-body">
        <VisualCard
          card={card}
          zoomed
          onOpenPreview={onOpenPreview}
          onDraft={onDraft}
          onSend={onSend}
          pickSent={pickSent}
          onMarkPickSent={onMarkPickSent}
        />
      </div>
    </div>
  )
}
