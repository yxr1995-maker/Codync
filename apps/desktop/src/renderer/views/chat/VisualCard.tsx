import { useEffect, useId, useMemo, useRef, useState } from 'react'
import { Button, IconButton } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import { HStack, VStack } from '../../components/Stack'
import { Text } from '../../components/Text'
import { useCopied } from '../../lib/use-copied'
import { useTr } from '../../lib/use-language'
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

  return (
    <section className={`visual-card${zoomed ? ' zoomed' : ''}`} aria-label={card.title}>
      <header className="visual-card-header">
        <div className="visual-card-title-row">
          <Text as="h3" size="subheadline" weight="semibold" tone="text" className="selectable">
            {card.title}
          </Text>
          {card.type === 'metrics' && card.status ? (
            <span className={`visual-badge tone-${card.status.tone}`}>{card.status.label}</span>
          ) : null}
        </div>
        <div className="visual-card-header-actions">
          {onAnnotate ? <Button kind="secondary" onClick={onAnnotate}>{tr('Annotate')}</Button> : null}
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
        <CompareBody card={card} onOpenLink={openLink} tr={tr} />
      ) : card.type === 'diagram' ? (
        <DiagramBody card={card} zoomed={zoomed} tr={tr} />
      ) : card.type === 'metrics' ? (
        <MetricsBody card={card} />
      ) : (
        <PickBody
          card={card}
          onDraft={onDraft}
          onSend={onSend}
          pickSent={pickSent}
          onMarkPickSent={onMarkPickSent}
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
  tr,
}: {
  card: VisualCompareCard
  onOpenLink: (url: string) => void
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
              {card.columns.map((col, idx) => (
                <th key={`${idx}-${col.label}`}>
                  <div className="visual-col-head">
                    <div className="visual-col-title-line">
                      {col.url ? (
                        <button type="button" className="visual-col-link" onClick={() => onOpenLink(col.url!)}>
                          <span>{col.label}</span>
                          <Icon name="arrow.up.right.square" size={11} />
                        </button>
                      ) : (
                        <span className="selectable">{col.label}</span>
                      )}
                      {card.winner === idx ? (
                        <span className="visual-badge winner">{tr('Recommended')}</span>
                      ) : null}
                    </div>
                    {col.sub ? <span className="visual-col-sub selectable">{col.sub}</span> : null}
                  </div>
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {card.rows.map((row, rIdx) => {
              const maxAmount = row.amounts ? Math.max(...row.amounts, 0) : 0
              return (
                <tr key={`${rIdx}-${row.label}`}>
                  <td className="visual-compare-row-label selectable">{row.label}</td>
                  {row.values.map((val, cIdx) => {
                    const amount = row.amounts?.[cIdx]
                    const pct = amount !== undefined && maxAmount > 0 ? Math.max(4, Math.round((amount / maxAmount) * 100)) : 0
                    return (
                      <td key={cIdx}>
                        <div className="visual-compare-cell">
                          <span className={`visual-compare-val selectable${row.best === cIdx ? ' best' : ''}`}>
                            {val || '—'}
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
  tr,
}: {
  card: VisualDiagramCard
  zoomed: boolean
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
            const lines = wrapDiagramLabel(node.label)
            const cls = [
              'visual-diagram-node',
              isSelected ? 'selected' : '',
              isDimmed ? 'dimmed' : '',
            ].filter(Boolean).join(' ')
            return (
              <g
                key={node.id}
                className={cls}
                role="button"
                tabIndex={0}
                aria-pressed={isSelected}
                aria-label={node.label}
                onClick={() => setSelectedId((cur) => (cur === node.id ? null : node.id))}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' || e.key === ' ') {
                    e.preventDefault()
                    setSelectedId((cur) => (cur === node.id ? null : node.id))
                  }
                }}
              >
                <title>{node.detail ? `${node.label} — ${node.detail}` : node.label}</title>
                <rect className="visual-diagram-node-rect" x={node.x} y={node.y} width={node.w} height={node.h} rx={10} ry={10} />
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
          <IconButton title="Clear selection" icon="xmark" size={22} onClick={() => setSelectedId(null)} />
        </div>
      ) : null}
    </>
  )
}

function MetricsBody({ card }: { card: VisualMetricsCard }) {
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
          {card.stats.map((stat, idx) => (
            <div key={`${idx}-${stat.label}`} className="visual-stat-tile">
              <Text size="caption" tone="secondary" truncate>{stat.label}</Text>
              <span className="visual-stat-value selectable">{stat.value}</span>
              {stat.sub ? <Text size="caption2" tone="tertiary" className="selectable">{stat.sub}</Text> : null}
            </div>
          ))}
        </div>
      ) : null}

      {card.items?.length ? (
        <div className="visual-items-list">
          {card.items.map((item, idx) => (
            <div key={`${idx}-${item.label}`} className="visual-item-row">
              <Text size="callout" weight={item.strong ? 'semibold' : 'regular'} tone="secondary" className="selectable">
                {item.label}
              </Text>
              <div className="visual-item-right">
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
                    onClick={() => copyValue(idx, item.value)}
                  />
                ) : null}
              </div>
            </div>
          ))}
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
  tr,
}: {
  card: VisualPickCard
  onDraft?: (text: string) => void
  onSend?: PickSendFn
  pickSent: boolean
  onMarkPickSent?: () => void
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
          return (
            <button
              key={opt.id}
              type="button"
              disabled={busy}
              role={multi ? 'checkbox' : 'radio'}
              aria-checked={isSelected}
              className={`visual-pick-option${isSelected ? ' selected' : ''}`}
              onClick={() => toggleOption(opt.id)}
            >
              <span className={`visual-pick-indicator${multi ? ' multi' : ''}`} aria-hidden>
                {isSelected ? <Icon name="checkmark" size={10} weight="bold" /> : null}
              </span>
              <VStack gap={2} grow>
                <HStack gap={6} align="center">
                  <Text size="callout" weight="medium" tone="text">{opt.label}</Text>
                  {opt.badge ? <span className="visual-badge tone-neutral">{opt.badge}</span> : null}
                </HStack>
                {opt.sub ? <Text size="caption" tone="secondary">{opt.sub}</Text> : null}
              </VStack>
            </button>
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
