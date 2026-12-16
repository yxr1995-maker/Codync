import type { Entry } from '../../../shared/models.ts'
import {
  extractVisualsFromMarkdown,
  MAX_CARDS_PER_MESSAGE,
  parseAndValidateVisualCard,
  sanitizeVisualUrl,
  stripVisualFallbacks,
  validateVisualCard,
  visualToPlainText,
  type BubbleVisualCard,
  type VisualCompareCard,
  type VisualDiagramCard,
  type VisualDiagramEdge,
  type VisualDiagramNode,
  type VisualMetricsCard,
  type VisualPickCard,
} from '../../../shared/visuals.ts'

export {
  extractVisualsFromMarkdown,
  MAX_CARDS_PER_MESSAGE,
  parseAndValidateVisualCard,
  sanitizeVisualUrl,
  stripVisualFallbacks,
  validateVisualCard,
  visualToPlainText,
  type BubbleVisualCard,
  type VisualCompareCard,
  type VisualDiagramCard,
  type VisualDiagramEdge,
  type VisualDiagramNode,
  type VisualMetricsCard,
  type VisualPickCard,
}

export interface ResolvedEntryVisuals {
  cards: BubbleVisualCard[]
  displayText: string
}

/**
 * Resolves native visual cards for an entry:
 * 1. Prefers host-populated `entry.data.visuals` (validating defensively), hiding `text` if `visualFallbackOnly`
 *    or stripping matched `visualToPlainText` fallbacks from mixed prose messages.
 * 2. Falls back to client-side extraction of valid closed ```` ```codync-visual ```` blocks when connected
 *    to older hosts (e.g. 2.55) that do not populate `entry.data.visuals`.
 */
export function resolveEntryVisuals(entry: Pick<Entry, 'data'>): ResolvedEntryVisuals {
  const rawText = entry.data.text ?? ''
  if (Array.isArray(entry.data.visuals) && entry.data.visuals.length > 0) {
    const cards: BubbleVisualCard[] = []
    for (const candidate of entry.data.visuals) {
      if (cards.length >= MAX_CARDS_PER_MESSAGE) break
      const validated = validateVisualCard(candidate)
      if (validated) cards.push(validated)
    }
    if (cards.length > 0) {
      const displayText = entry.data.visualFallbackOnly ? '' : stripVisualFallbacks(rawText, cards)
      return { cards, displayText }
    }
  }

  const extracted = extractVisualsFromMarkdown(rawText)
  if (extracted.visuals.length > 0) {
    return {
      cards: extracted.visuals,
      displayText: extracted.fallbackOnly ? '' : extracted.text,
    }
  }

  return { cards: [], displayText: rawText }
}

export function pickCardKey(entryId: string, index: number): string {
  return `${entryId}#${index}`
}

/** Formats selected options (+ optional custom note) from a `pick` card into a clean chat reply. */
export function formatPickResponse(
  card: VisualPickCard,
  selectedIds: readonly string[],
  customText = '',
): string {
  const selected = new Set(selectedIds)
  const chosen = card.options
    .filter((opt) => selected.has(opt.id))
    .map((opt) => (opt.value ?? opt.label).trim())
    .filter(Boolean)
  const note = customText.trim()

  if (chosen.length === 0 && !note) return ''
  if (chosen.length === 0) return note
  if (chosen.length === 1 && !note) return chosen[0]!
  if (chosen.length === 1 && note) return `${chosen[0]}\n${note}`

  const lines = chosen.map((item) => `- ${item}`)
  if (note) lines.push(`- ${note}`)
  return lines.join('\n')
}

export interface DiagramNodeBox {
  id: string
  label: string
  detail?: string
  layer: number
  x: number
  y: number
  w: number
  h: number
  cx: number
  cy: number
}

export interface DiagramEdgeRoute {
  index: number
  from: string
  to: string
  label?: string
  isBackEdge: boolean
  path: string
  labelX: number
  labelY: number
}

export interface DiagramLayout {
  width: number
  height: number
  nodes: DiagramNodeBox[]
  edges: DiagramEdgeRoute[]
}

/**
 * Computes a layered topological layout for a `diagram` card, automatically detecting cycles and
 * routing back-edges / self-loops along a dedicated right-hand rail so lines never collide with nodes.
 */
export function layoutDiagram(
  nodes: readonly VisualDiagramNode[],
  edges: readonly VisualDiagramEdge[],
  containerWidth = 480,
): DiagramLayout {
  if (nodes.length === 0) {
    return { width: Math.max(240, containerWidth), height: 80, nodes: [], edges: [] }
  }

  const adj = new Map<string, Array<{ to: string; edgeIndex: number }>>()
  for (const node of nodes) adj.set(node.id, [])
  edges.forEach((edge, edgeIndex) => {
    adj.get(edge.from)?.push({ to: edge.to, edgeIndex })
  })

  // DFS cycle detection: mark back-edges (including self-loops) so the remaining graph is a strict DAG.
  const state = new Map<string, 0 | 1 | 2>()
  for (const node of nodes) state.set(node.id, 0)
  const isBackEdge = new Array<boolean>(edges.length).fill(false)

  const dfs = (u: string) => {
    state.set(u, 1)
    for (const { to, edgeIndex } of adj.get(u) ?? []) {
      if (to === u || state.get(to) === 1) {
        isBackEdge[edgeIndex] = true
      } else if (state.get(to) === 0) {
        dfs(to)
      }
    }
    state.set(u, 2)
  }
  for (const node of nodes) {
    if (state.get(node.id) === 0) dfs(node.id)
  }

  // Kahn's topological sort on the acyclic subgraph to compute longest-path layers.
  const inDegree = new Map<string, number>()
  const dagOut = new Map<string, string[]>()
  const layerMap = new Map<string, number>()
  for (const node of nodes) {
    inDegree.set(node.id, 0)
    dagOut.set(node.id, [])
    layerMap.set(node.id, 0)
  }
  edges.forEach((edge, i) => {
    if (isBackEdge[i]) return
    dagOut.get(edge.from)?.push(edge.to)
    inDegree.set(edge.to, (inDegree.get(edge.to) ?? 0) + 1)
  })

  const queue: string[] = []
  for (const node of nodes) {
    if ((inDegree.get(node.id) ?? 0) === 0) queue.push(node.id)
  }

  let qHead = 0
  while (qHead < queue.length) {
    const u = queue[qHead++]!
    const uLayer = layerMap.get(u) ?? 0
    for (const v of dagOut.get(u) ?? []) {
      if ((layerMap.get(v) ?? 0) < uLayer + 1) {
        layerMap.set(v, uLayer + 1)
      }
      const nextDeg = (inDegree.get(v) ?? 0) - 1
      inDegree.set(v, nextDeg)
      if (nextDeg === 0) queue.push(v)
    }
  }

  const maxLayer = Math.max(0, ...layerMap.values())
  const layers: VisualDiagramNode[][] = Array.from({ length: maxLayer + 1 }, () => [])
  for (const node of nodes) {
    layers[layerMap.get(node.id) ?? 0]!.push(node)
  }

  const backEdgeIndices = edges.map((_, i) => i).filter((i) => isBackEdge[i])
  const hasBackLabels = backEdgeIndices.some((i) => Boolean(edges[i]?.label))
  const railCount = backEdgeIndices.length
  const railBand = railCount > 0 ? 24 + railCount * 18 + (hasBackLabels ? 48 : 0) : 0

  const padX = 16
  const padY = 16
  const gapX = 14
  const gapY = 44
  const nodeH = 44
  const minNodeW = 112
  const maxNodeW = 184

  const targetInnerW = Math.max(220, containerWidth - padX * 2 - railBand)
  const layerWidths = layers.map((row) => {
    const cols = row.length
    const fitW = Math.floor((targetInnerW - gapX * Math.max(0, cols - 1)) / Math.max(1, cols))
    const nodeW = Math.max(minNodeW, Math.min(maxNodeW, fitW))
    return { nodeW, rowW: cols * nodeW + Math.max(0, cols - 1) * gapX }
  })
  const contentW = Math.max(targetInnerW, ...layerWidths.map((l) => l.rowW))

  const boxById = new Map<string, DiagramNodeBox>()
  const laidOutNodes: DiagramNodeBox[] = []
  layers.forEach((row, layerIdx) => {
    const { nodeW, rowW } = layerWidths[layerIdx]!
    const startX = padX + Math.max(0, (contentW - rowW) / 2)
    const y = padY + layerIdx * (nodeH + gapY)
    row.forEach((node, colIdx) => {
      const x = Math.round(startX + colIdx * (nodeW + gapX))
      const box: DiagramNodeBox = {
        id: node.id,
        label: node.label,
        ...(node.detail ? { detail: node.detail } : {}),
        layer: layerIdx,
        x,
        y,
        w: nodeW,
        h: nodeH,
        cx: x + nodeW / 2,
        cy: y + nodeH / 2,
      }
      boxById.set(node.id, box)
      laidOutNodes.push(box)
    })
  })

  const railBaseX = padX + contentW + 20
  let railSlot = 0
  const routedEdges: DiagramEdgeRoute[] = []

  edges.forEach((edge, index) => {
    const fromBox = boxById.get(edge.from)
    const toBox = boxById.get(edge.to)
    if (!fromBox || !toBox) return

    const back = isBackEdge[index] || fromBox.layer >= toBox.layer
    if (back) {
      const railX = railBaseX + railSlot * 18
      railSlot++
      const selfLoop = edge.from === edge.to
      const startX = fromBox.x + fromBox.w
      const startY = selfLoop ? fromBox.cy - 9 : fromBox.cy
      const endX = toBox.x + toBox.w
      const endY = selfLoop ? toBox.cy + 9 : toBox.cy
      const r = 10
      const dy = endY >= startY ? r : -r
      const path =
        Math.abs(endY - startY) < r * 2
          ? `M ${startX} ${startY} C ${railX} ${startY}, ${railX} ${endY}, ${endX} ${endY}`
          : `M ${startX} ${startY} L ${railX - r} ${startY} Q ${railX} ${startY} ${railX} ${startY + dy} L ${railX} ${endY - dy} Q ${railX} ${endY} ${railX - r} ${endY} L ${endX} ${endY}`
      routedEdges.push({
        index,
        from: edge.from,
        to: edge.to,
        ...(edge.label ? { label: edge.label } : {}),
        isBackEdge: true,
        path,
        labelX: railX + 6,
        labelY: (startY + endY) / 2,
      })
    } else {
      const startX = fromBox.cx
      const startY = fromBox.y + fromBox.h
      const endX = toBox.cx
      const endY = toBox.y
      const layerSpan = toBox.layer - fromBox.layer
      const straightThrough = layerSpan > 1 && Math.abs(startX - endX) < 16
      const midY = (startY + endY) / 2
      if (straightThrough) {
        const dir = index % 2 === 0 ? 1 : -1
        const bow = dir * Math.min(64, 28 + layerSpan * 12)
        const c1x = startX + bow
        const c2x = endX + bow
        const path = `M ${startX} ${startY} C ${c1x} ${midY}, ${c2x} ${midY}, ${endX} ${endY}`
        routedEdges.push({
          index,
          from: edge.from,
          to: edge.to,
          ...(edge.label ? { label: edge.label } : {}),
          isBackEdge: false,
          path,
          labelX: 0.125 * startX + 0.375 * c1x + 0.375 * c2x + 0.125 * endX,
          labelY: midY,
        })
      } else {
        const path = `M ${startX} ${startY} C ${startX} ${midY}, ${endX} ${midY}, ${endX} ${endY}`
        routedEdges.push({
          index,
          from: edge.from,
          to: edge.to,
          ...(edge.label ? { label: edge.label } : {}),
          isBackEdge: false,
          path,
          labelX: (startX + endX) / 2,
          labelY: midY,
        })
      }
    }
  })

  const totalWidth = Math.round(padX * 2 + contentW + railBand)
  const totalHeight = Math.round(padY * 2 + layers.length * nodeH + Math.max(0, layers.length - 1) * gapY)

  return {
    width: totalWidth,
    height: totalHeight,
    nodes: laidOutNodes,
    edges: routedEdges,
  }
}

export type PickSendFn = (text: string) => Promise<boolean | void> | boolean | void

export interface PickSubmitCallbacks {
  isMounted?: () => boolean
  setSending: (sending: boolean) => void
  markSent: () => void
}

/**
 * Dispatches a pick card reply and marks the card sent only after delivery succeeds.
 * Returns `true` when sent and locked, or `false` when rejected/failed so the user can retry.
 */
export async function submitPickReply(
  replyText: string,
  onSend: PickSendFn | undefined,
  callbacks: PickSubmitCallbacks,
): Promise<boolean> {
  if (!replyText || !onSend) return false
  const isMounted = callbacks.isMounted ?? (() => true)
  callbacks.setSending(true)
  try {
    const result = await onSend(replyText)
    const succeeded = result !== false
    if (!succeeded) {
      if (isMounted()) callbacks.setSending(false)
      return false
    }
    if (isMounted()) {
      callbacks.setSending(false)
      callbacks.markSent()
    }
    return true
  } catch {
    if (isMounted()) callbacks.setSending(false)
    return false
  }
}
