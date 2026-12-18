/**
 * Shared schema, strict validator, URL sanitizer, Markdown fence extractor, and deterministic
 * plain-text fallback generator for native inline chat visual cards (`codync-visual`).
 * Mirrors `host/src/chat/visuals.rs`.
 */

export const MAX_CARD_JSON_BYTES = 24 * 1024
export const MAX_CARDS_PER_MESSAGE = 4

export interface VisualCompareColumn {
  label: string
  sub?: string
  url?: string
}

export interface VisualCompareRow {
  label: string
  values: string[]
  best?: number
  amounts?: number[]
}

export interface VisualCompareCard {
  version: 1
  type: 'compare'
  title: string
  verdict?: string
  note?: string
  winner?: number
  columns: VisualCompareColumn[]
  rows: VisualCompareRow[]
}

export interface VisualDiagramNode {
  id: string
  label: string
  detail?: string
}

export interface VisualDiagramEdge {
  from: string
  to: string
  label?: string
}

export interface VisualDiagramCard {
  version: 1
  type: 'diagram'
  title: string
  note?: string
  nodes: VisualDiagramNode[]
  edges: VisualDiagramEdge[]
}

export type VisualMetricTone = 'neutral' | 'good' | 'warn' | 'bad'

export interface VisualMetricStatus {
  label: string
  tone: VisualMetricTone
}

export interface VisualMetricStat {
  label: string
  value: string
  sub?: string
}

export interface VisualMetricItem {
  label: string
  value: string
  copy?: boolean
  strong?: boolean
}

export interface VisualMetricsCard {
  version: 1
  type: 'metrics'
  title: string
  status?: VisualMetricStatus
  stats?: VisualMetricStat[]
  items?: VisualMetricItem[]
  note?: string
}

export interface VisualPickOption {
  id: string
  label: string
  sub?: string
  badge?: string
  value?: string
}

export interface VisualPickCard {
  version: 1
  type: 'pick'
  title: string
  question?: string
  multiple?: boolean
  allowCustom?: boolean
  options: VisualPickOption[]
  note?: string
}

export type BubbleVisualCard =
  | VisualCompareCard
  | VisualDiagramCard
  | VisualMetricsCard
  | VisualPickCard

const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === 'object' && value !== null && !Array.isArray(value)

const nonEmptyTrimmed = (value: unknown): string | null => {
  if (typeof value !== 'string') return null
  const trimmed = value.trim()
  return trimmed.length > 0 ? trimmed : null
}

const optTrimmed = (value: unknown): string | undefined => {
  if (value === undefined || value === null) return undefined
  if (typeof value !== 'string') return undefined
  const trimmed = value.trim()
  return trimmed.length > 0 ? trimmed : undefined
}

const isValidOptionalString = (value: unknown): boolean =>
  value === undefined || value === null || typeof value === 'string'

/** Whitelists only `https://`, `http://`, and `codync-preview:` URLs; strips control chars, spaces, and dangerous schemes. */
export function sanitizeVisualUrl(raw: unknown): string | undefined {
  if (typeof raw !== 'string') return undefined
  const trimmed = raw.trim()
  if (!trimmed) return undefined
  for (let i = 0; i < trimmed.length; i++) {
    const code = trimmed.charCodeAt(i)
    if (code <= 0x20 || code === 0x7f) return undefined
  }
  const lower = trimmed.toLowerCase()
  if (lower.startsWith('https://')) return lower.length > 'https://'.length ? trimmed : undefined
  if (lower.startsWith('http://')) return lower.length > 'http://'.length ? trimmed : undefined
  if (lower.startsWith('codync-preview:')) return lower.length > 'codync-preview:'.length ? trimmed : undefined
  return undefined
}

export function validateVisualCard(raw: unknown): BubbleVisualCard | null {
  if (!isRecord(raw)) return null
  if (raw.version !== 1) return null
  const title = nonEmptyTrimmed(raw.title)
  if (!title) return null
  if (!isValidOptionalString(raw.note)) return null
  const note = optTrimmed(raw.note)

  switch (raw.type) {
    case 'compare': {
      if (!isValidOptionalString(raw.verdict)) return null
      const verdict = optTrimmed(raw.verdict)
      if (!Array.isArray(raw.columns) || raw.columns.length < 2 || raw.columns.length > 4) return null
      if (!Array.isArray(raw.rows) || raw.rows.length < 1 || raw.rows.length > 12) return null

      let winner: number | undefined
      if (raw.winner !== undefined && raw.winner !== null) {
        if (!Number.isInteger(raw.winner) || (raw.winner as number) < 0 || (raw.winner as number) >= raw.columns.length) {
          return null
        }
        winner = raw.winner as number
      }

      const columns: VisualCompareColumn[] = []
      for (const colRaw of raw.columns) {
        if (!isRecord(colRaw)) return null
        const label = nonEmptyTrimmed(colRaw.label)
        if (!label) return null
        if (!isValidOptionalString(colRaw.sub) || !isValidOptionalString(colRaw.url)) return null
        const sub = optTrimmed(colRaw.sub)
        const url = sanitizeVisualUrl(colRaw.url)
        columns.push({ label, ...(sub ? { sub } : {}), ...(url ? { url } : {}) })
      }

      const rows: VisualCompareRow[] = []
      for (const rowRaw of raw.rows) {
        if (!isRecord(rowRaw)) return null
        const label = nonEmptyTrimmed(rowRaw.label)
        if (!label) return null
        if (!Array.isArray(rowRaw.values) || rowRaw.values.length !== columns.length) return null
        const values: string[] = []
        for (const v of rowRaw.values) {
          if (typeof v !== 'string') return null
          values.push(v.trim())
        }
        let best: number | undefined
        if (rowRaw.best !== undefined && rowRaw.best !== null) {
          if (!Number.isInteger(rowRaw.best) || (rowRaw.best as number) < 0 || (rowRaw.best as number) >= columns.length) {
            return null
          }
          best = rowRaw.best as number
        }
        let amounts: number[] | undefined
        if (rowRaw.amounts !== undefined && rowRaw.amounts !== null) {
          if (!Array.isArray(rowRaw.amounts) || rowRaw.amounts.length !== columns.length) return null
          amounts = []
          for (const amt of rowRaw.amounts) {
            if (typeof amt !== 'number' || !Number.isFinite(amt) || amt < 0) return null
            amounts.push(amt)
          }
        }
        rows.push({
          label,
          values,
          ...(best !== undefined ? { best } : {}),
          ...(amounts !== undefined ? { amounts } : {}),
        })
      }

      return {
        version: 1,
        type: 'compare',
        title,
        ...(verdict ? { verdict } : {}),
        ...(note ? { note } : {}),
        ...(winner !== undefined ? { winner } : {}),
        columns,
        rows,
      }
    }

    case 'diagram': {
      if (!Array.isArray(raw.nodes) || raw.nodes.length < 1 || raw.nodes.length > 20) return null
      if (!Array.isArray(raw.edges) || raw.edges.length > 32) return null

      const ids = new Set<string>()
      const nodes: VisualDiagramNode[] = []
      for (const nodeRaw of raw.nodes) {
        if (!isRecord(nodeRaw)) return null
        const id = nonEmptyTrimmed(nodeRaw.id)
        const label = nonEmptyTrimmed(nodeRaw.label)
        if (!id || !label || !isValidOptionalString(nodeRaw.detail)) return null
        if (ids.has(id)) return null
        ids.add(id)
        const detail = optTrimmed(nodeRaw.detail)
        nodes.push({ id, label, ...(detail ? { detail } : {}) })
      }

      const edges: VisualDiagramEdge[] = []
      for (const edgeRaw of raw.edges) {
        if (!isRecord(edgeRaw)) return null
        const from = nonEmptyTrimmed(edgeRaw.from)
        const to = nonEmptyTrimmed(edgeRaw.to)
        if (!from || !to || !isValidOptionalString(edgeRaw.label)) return null
        if (!ids.has(from) || !ids.has(to)) return null
        const label = optTrimmed(edgeRaw.label)
        edges.push({ from, to, ...(label ? { label } : {}) })
      }

      return {
        version: 1,
        type: 'diagram',
        title,
        ...(note ? { note } : {}),
        nodes,
        edges,
      }
    }

    case 'metrics': {
      let status: VisualMetricStatus | undefined
      if (raw.status !== undefined && raw.status !== null) {
        if (!isRecord(raw.status)) return null
        const label = nonEmptyTrimmed(raw.status.label)
        const tone = raw.status.tone
        if (!label || (tone !== 'neutral' && tone !== 'good' && tone !== 'warn' && tone !== 'bad')) return null
        status = { label, tone }
      }

      let stats: VisualMetricStat[] | undefined
      if (raw.stats !== undefined && raw.stats !== null) {
        if (!Array.isArray(raw.stats) || raw.stats.length < 1 || raw.stats.length > 6) return null
        stats = []
        for (const statRaw of raw.stats) {
          if (!isRecord(statRaw)) return null
          const label = nonEmptyTrimmed(statRaw.label)
          const value = nonEmptyTrimmed(statRaw.value)
          if (!label || !value || !isValidOptionalString(statRaw.sub)) return null
          const sub = optTrimmed(statRaw.sub)
          stats.push({ label, value, ...(sub ? { sub } : {}) })
        }
      }

      let items: VisualMetricItem[] | undefined
      if (raw.items !== undefined && raw.items !== null) {
        if (!Array.isArray(raw.items) || raw.items.length < 1 || raw.items.length > 16) return null
        items = []
        for (const itemRaw of raw.items) {
          if (!isRecord(itemRaw)) return null
          const label = nonEmptyTrimmed(itemRaw.label)
          const value = nonEmptyTrimmed(itemRaw.value)
          if (!label || !value) return null
          if (itemRaw.copy !== undefined && itemRaw.copy !== null && typeof itemRaw.copy !== 'boolean') return null
          if (itemRaw.strong !== undefined && itemRaw.strong !== null && typeof itemRaw.strong !== 'boolean') return null
          items.push({
            label,
            value,
            ...(typeof itemRaw.copy === 'boolean' ? { copy: itemRaw.copy } : {}),
            ...(typeof itemRaw.strong === 'boolean' ? { strong: itemRaw.strong } : {}),
          })
        }
      }

      if (!stats && !items) return null

      return {
        version: 1,
        type: 'metrics',
        title,
        ...(status ? { status } : {}),
        ...(stats ? { stats } : {}),
        ...(items ? { items } : {}),
        ...(note ? { note } : {}),
      }
    }

    case 'pick': {
      if (!isValidOptionalString(raw.question)) return null
      const question = optTrimmed(raw.question)
      if (raw.multiple !== undefined && raw.multiple !== null && typeof raw.multiple !== 'boolean') return null
      if (raw.allowCustom !== undefined && raw.allowCustom !== null && typeof raw.allowCustom !== 'boolean') return null
      if (!Array.isArray(raw.options) || raw.options.length < 1 || raw.options.length > 12) return null

      const ids = new Set<string>()
      const options: VisualPickOption[] = []
      for (const optRaw of raw.options) {
        if (!isRecord(optRaw)) return null
        const id = nonEmptyTrimmed(optRaw.id)
        const label = nonEmptyTrimmed(optRaw.label)
        if (!id || !label) return null
        if (!isValidOptionalString(optRaw.sub) || !isValidOptionalString(optRaw.badge) || !isValidOptionalString(optRaw.value)) {
          return null
        }
        if (ids.has(id)) return null
        ids.add(id)
        const sub = optTrimmed(optRaw.sub)
        const badge = optTrimmed(optRaw.badge)
        const value = optTrimmed(optRaw.value)
        options.push({
          id,
          label,
          ...(sub ? { sub } : {}),
          ...(badge ? { badge } : {}),
          ...(value ? { value } : {}),
        })
      }

      return {
        version: 1,
        type: 'pick',
        title,
        ...(question ? { question } : {}),
        ...(typeof raw.multiple === 'boolean' ? { multiple: raw.multiple } : {}),
        ...(typeof raw.allowCustom === 'boolean' ? { allowCustom: raw.allowCustom } : {}),
        options,
        ...(note ? { note } : {}),
      }
    }

    default:
      return null
  }
}

const textEncoder = new TextEncoder()

export function parseAndValidateVisualCard(rawJson: string): BubbleVisualCard | null {
  const trimmed = rawJson.trim()
  if (!trimmed || textEncoder.encode(trimmed).byteLength > MAX_CARD_JSON_BYTES) return null
  let parsed: unknown
  try {
    parsed = JSON.parse(trimmed)
  } catch {
    return null
  }
  return validateVisualCard(parsed)
}

function escapeTableCell(raw: string): string {
  const singleLine = raw.trim().split(/\s+/).filter(Boolean).join(' ')
  const escaped = singleLine.replaceAll('|', '\\|')
  return escaped || '—'
}

/** Deterministic Markdown/plain-text representation matching `host/src/chat/visuals.rs::visual_to_plain_text`. */
export function visualToPlainText(card: BubbleVisualCard): string {
  const lines: string[] = []
  switch (card.type) {
    case 'compare': {
      lines.push(`**${card.title}**`)
      if (card.verdict) {
        lines.push('')
        lines.push(card.verdict)
      }
      lines.push('')
      const header = ['']
      card.columns.forEach((col, idx) => {
        let cell = col.label
        if (col.sub) cell += ` (${col.sub})`
        if (card.winner === idx) cell += ' ★'
        header.push(escapeTableCell(cell))
      })
      lines.push(`| ${header.join(' | ')} |`)
      lines.push(`| ${Array.from({ length: card.columns.length + 1 }, () => '---').join(' | ')} |`)
      for (const row of card.rows) {
        const cells = [escapeTableCell(row.label)]
        row.values.forEach((val, idx) => {
          let text = val
          if (row.best === idx && text) text += ' ★'
          cells.push(escapeTableCell(text))
        })
        lines.push(`| ${cells.join(' | ')} |`)
      }
      const linked = card.columns.flatMap((col) => (col.url ? [`- ${col.label}: ${col.url}`] : []))
      if (linked.length) {
        lines.push('')
        lines.push(...linked)
      }
      if (card.note) {
        lines.push('')
        lines.push(card.note)
      }
      break
    }
    case 'diagram': {
      lines.push(`**${card.title}**`)
      lines.push('')
      for (const node of card.nodes) {
        lines.push(node.detail ? `- **${node.label}** — ${node.detail}` : `- **${node.label}**`)
      }
      if (card.edges.length) {
        lines.push('')
        for (const edge of card.edges) {
          const fromLabel = card.nodes.find((n) => n.id === edge.from)?.label ?? edge.from
          const toLabel = card.nodes.find((n) => n.id === edge.to)?.label ?? edge.to
          lines.push(edge.label ? `- ${fromLabel} -> ${toLabel} (${edge.label})` : `- ${fromLabel} -> ${toLabel}`)
        }
      }
      if (card.note) {
        lines.push('')
        lines.push(card.note)
      }
      break
    }
    case 'metrics': {
      lines.push(card.status ? `**${card.title}** [${card.status.label}]` : `**${card.title}**`)
      if (card.stats) {
        lines.push('')
        for (const stat of card.stats) {
          lines.push(stat.sub ? `- ${stat.label}: **${stat.value}** (${stat.sub})` : `- ${stat.label}: **${stat.value}**`)
        }
      }
      if (card.items) {
        lines.push('')
        for (const item of card.items) {
          lines.push(item.strong ? `- **${item.label}**: **${item.value}**` : `- ${item.label}: ${item.value}`)
        }
      }
      if (card.note) {
        lines.push('')
        lines.push(card.note)
      }
      break
    }
    case 'pick': {
      lines.push(`**${card.title}**`)
      if (card.question) {
        lines.push('')
        lines.push(card.question)
      }
      lines.push('')
      card.options.forEach((opt, idx) => {
        let line = `${idx + 1}. ${opt.label}`
        if (opt.badge) line += ` [${opt.badge}]`
        if (opt.sub) line += ` — ${opt.sub}`
        lines.push(line)
      })
      if (card.note) {
        lines.push('')
        lines.push(card.note)
      }
      break
    }
  }
  return lines.join('\n')
}

interface OpenFence {
  startChar: number
  ticks: number
  isVisual: boolean
  bodyStart: number
}

/**
 * Extracts valid closed ```` ```codync-visual ```` blocks from Markdown `source` (used on Desktop when
 * connected to an older host without `entry.data.visuals`, or mid-stream once a fence closes).
 * Invalid, oversized (>24 KiB), unclosed, or >4th blocks are preserved untouched as code blocks.
 */
export function extractVisualsFromMarkdown(source: string): {
  text: string
  visuals: BubbleVisualCard[]
  fallbackOnly: boolean
} {
  const visuals: BubbleVisualCard[] = []
  const removals: Array<{ start: number; end: number }> = []
  let fence: OpenFence | null = null

  let pos = 0
  while (pos < source.length) {
    const nl = source.indexOf('\n', pos)
    const lineEnd = nl === -1 ? source.length : nl
    const lineEndWithNl = nl === -1 ? source.length : nl + 1
    const rawLine = source.slice(pos, lineEnd)
    const lineNoCr = rawLine.endsWith('\r') ? rawLine.slice(0, -1) : rawLine
    const trimmed = lineNoCr.trim()

    if (!fence) {
      if (trimmed.startsWith('```')) {
        let ticks = 0
        while (ticks < trimmed.length && trimmed[ticks] === '`') ticks++
        const info = trimmed.slice(ticks).trim()
        if (!info.includes('`')) {
          fence = {
            startChar: pos,
            ticks,
            isVisual: info === 'codync-visual',
            bodyStart: lineEndWithNl,
          }
        }
      }
    } else {
      if (trimmed.length >= fence.ticks && [...trimmed].every((c) => c === '`')) {
        const openStart = fence.startChar
        const isVisual = fence.isVisual
        const bodyStart = fence.bodyStart
        fence = null

        if (isVisual && visuals.length < MAX_CARDS_PER_MESSAGE && bodyStart <= pos) {
          const jsonSlice = source.slice(bodyStart, pos)
          const card = parseAndValidateVisualCard(jsonSlice)
          if (card) {
            removals.push({ start: openStart, end: lineEndWithNl })
            visuals.push(card)
          }
        }
      }
    }

    pos = lineEndWithNl
  }

  if (!visuals.length) {
    return { text: source, visuals: [], fallbackOnly: false }
  }

  let out = ''
  let cursor = 0
  for (const span of removals) {
    out += source.slice(cursor, span.start)
    cursor = span.end
  }
  out += source.slice(cursor)
  const cleaned = out.replace(/\n{3,}/g, '\n\n').trim()
  return {
    text: cleaned,
    visuals,
    fallbackOnly: cleaned.length === 0,
  }
}

/** Strips host-generated `visualToPlainText` fallback segments from mixed prose+visual messages on Desktop. */
export function stripVisualFallbacks(text: string, cards: BubbleVisualCard[]): string {
  let result = text
  for (const card of cards) {
    const plain = visualToPlainText(card)
    const idx = result.indexOf(plain)
    if (idx !== -1) {
      result = result.slice(0, idx) + result.slice(idx + plain.length)
    }
  }
  return result.replace(/\n{3,}/g, '\n\n').trim()
}
