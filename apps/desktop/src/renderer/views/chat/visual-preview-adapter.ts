import type { Entry } from '../../../shared/models.ts'
import { encodeBase64Bytes } from '../../../shared/preview.ts'
import type { PreviewAnnotation, PreviewVisualAnchor } from '../../../shared/preview-annotations.ts'
import type {
  BubbleVisualCard,
  VisualCompareCard,
  VisualDiagramCard,
  VisualMetricsCard,
  VisualPickCard,
} from '../../../shared/visuals.ts'
import { canonicalAnnotationFileId } from './drag-out.ts'
import { resolveEntryVisuals } from './visual-cards.ts'

export const MAX_WIRE_FILE_NAME_CHARS = 256
export const MAX_WIRE_RELATIVE_PATH_BYTES = 512

function fnv1a32(bytes: Uint8Array, seed = 0x811c9dc5): string {
  let hash = seed >>> 0
  for (let i = 0; i < bytes.length; i += 1) {
    hash ^= bytes[i]!
    hash = Math.imul(hash, 0x01000193) >>> 0
  }
  return hash.toString(16).padStart(8, '0')
}

function encodeBase64FileId(raw: string): string {
  const bytes = new TextEncoder().encode(raw.trim() || 'untitled')
  const b64url = encodeBase64Bytes(bytes).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/g, '')
  const direct = `b64:${b64url}`
  if (direct.length <= MAX_WIRE_FILE_NAME_CHARS) return direct
  const h1 = fnv1a32(bytes, 0x811c9dc5)
  const h2 = fnv1a32(bytes, 0x9e3779b1)
  return `h:${h1}${h2}:${b64url.slice(0, 220)}`
}

function stripControlChars(raw: string): string {
  let out = ''
  for (const ch of raw) {
    const code = ch.codePointAt(0) ?? 0
    if (code <= 0x1f || (code >= 0x7f && code <= 0x9f)) continue
    out += ch
  }
  return out
}

export function sanitizeAnnotationFileName(raw: string, fallback = 'untitled'): string {
  const clean = stripControlChars(raw).trim()
  if (clean) return [...clean].slice(0, MAX_WIRE_FILE_NAME_CHARS).join('').trim() || 'untitled'
  const cleanFallback = stripControlChars(fallback).trim()
  return [...(cleanFallback || 'untitled')].slice(0, MAX_WIRE_FILE_NAME_CHARS).join('').trim() || 'untitled'
}

export function sanitizeAnnotationRelativePath(raw: string, fallbackFileId: string): string {
  const encoder = new TextEncoder()
  const isSafeWirePath = (value: string) =>
    Boolean(value) && !value.includes('\0') && !value.includes('..') && encoder.encode(value).byteLength <= MAX_WIRE_RELATIVE_PATH_BYTES
  const trimmed = raw.trim()
  if (isSafeWirePath(trimmed)) return trimmed
  const safeFallback = fallbackFileId.trim()
  if (isSafeWirePath(safeFallback)) return safeFallback
  return encodeBase64FileId(trimmed || safeFallback || 'untitled')
}

export function visualCardFileId(botId: string, card: Pick<BubbleVisualCard, 'type' | 'title'>): string {
  const raw = `${botId}:${card.type}:${card.title}`.trim()
  // Rust host `chat.annotations.save` also uses `relativePath = fileId` and rejects `..`.
  if (raw.includes('..')) return encodeBase64FileId(raw)
  return canonicalAnnotationFileId(raw)
}

export function visualCardTypeLabelKey(type: BubbleVisualCard['type']): 'Compare' | 'Diagram' | 'Metrics' | 'Pick' {
  switch (type) {
    case 'compare':
      return 'Compare'
    case 'diagram':
      return 'Diagram'
    case 'metrics':
      return 'Metrics'
    case 'pick':
      return 'Pick'
  }
}

function summarizeCard(card: BubbleVisualCard): string {
  if (card.type === 'compare') return card.verdict ?? card.note ?? card.title
  if (card.type === 'diagram') return card.note ?? `${card.nodes.length} nodes`
  if (card.type === 'metrics') return card.note ?? card.title
  return card.question ?? card.note ?? card.title
}

export function visualCardWholeAnchor(card: BubbleVisualCard): PreviewVisualAnchor {
  return {
    visual: card.type,
    target: 'card',
    label: card.title,
    excerpt: summarizeCard(card),
  }
}

export function compareColumnAnchor(card: VisualCompareCard, colIndex: number): PreviewVisualAnchor {
  const col = card.columns[colIndex]
  const label = col?.label ?? `Column ${colIndex + 1}`
  return {
    visual: 'compare',
    target: `col:${colIndex}`,
    label,
    excerpt: col?.sub ? `${label} (${col.sub})` : label,
  }
}

export function compareRowAnchor(card: VisualCompareCard, rowIndex: number): PreviewVisualAnchor {
  const row = card.rows[rowIndex]
  const label = row?.label ?? `Row ${rowIndex + 1}`
  return {
    visual: 'compare',
    target: `row:${rowIndex}`,
    label,
    excerpt: row ? `${label}: ${row.values.join(' / ')}` : label,
  }
}

export function compareCellAnchor(card: VisualCompareCard, rowIndex: number, colIndex: number): PreviewVisualAnchor {
  const col = card.columns[colIndex]?.label ?? `Col ${colIndex + 1}`
  const row = card.rows[rowIndex]
  const rowLabel = row?.label ?? `Row ${rowIndex + 1}`
  const val = row?.values[colIndex] ?? '—'
  return {
    visual: 'compare',
    target: `cell:${rowIndex}:${colIndex}`,
    label: `${col} · ${rowLabel}`,
    excerpt: `${rowLabel} (${col}): ${val}`,
  }
}

export function diagramNodeAnchor(card: VisualDiagramCard, nodeId: string): PreviewVisualAnchor {
  const node = card.nodes.find((item) => item.id === nodeId)
  const label = node?.label ?? nodeId
  return {
    visual: 'diagram',
    target: `node:${nodeId}`,
    label,
    excerpt: node?.detail ? `${label} — ${node.detail}` : label,
  }
}

export function metricStatAnchor(card: VisualMetricsCard, statIndex: number): PreviewVisualAnchor {
  const stat = card.stats?.[statIndex]
  const label = stat?.label ?? `Metric ${statIndex + 1}`
  const val = stat?.value ?? ''
  return {
    visual: 'metrics',
    target: `stat:${statIndex}`,
    label,
    excerpt: stat?.sub ? `${label}: ${val} (${stat.sub})` : val ? `${label}: ${val}` : label,
  }
}

export function metricItemAnchor(card: VisualMetricsCard, itemIndex: number): PreviewVisualAnchor {
  const item = card.items?.[itemIndex]
  const label = item?.label ?? `Item ${itemIndex + 1}`
  const val = item?.value ?? ''
  return {
    visual: 'metrics',
    target: `item:${itemIndex}`,
    label,
    excerpt: val ? `${label}: ${val}` : label,
  }
}

export function pickOptionAnchor(card: VisualPickCard, optionId: string): PreviewVisualAnchor {
  const option = card.options.find((item) => item.id === optionId)
  const label = option?.label ?? optionId
  return {
    visual: 'pick',
    target: `option:${optionId}`,
    label,
    excerpt: option?.sub ? `${label} — ${option.sub}` : label,
  }
}

export function htmlChartAnchor(fileName: string, sectionLabel = '', excerpt = ''): PreviewVisualAnchor {
  const cleanLabel = sectionLabel.trim() || fileName
  return {
    visual: 'chart',
    target: sectionLabel.trim() ? `section:${sectionLabel.trim()}` : 'chart',
    label: cleanLabel,
    excerpt: excerpt.trim() || cleanLabel,
  }
}

export function imagePreviewAnchor(fileName: string, regionLabel = ''): PreviewVisualAnchor {
  const cleanLabel = regionLabel.trim() || fileName
  return {
    visual: 'image',
    target: regionLabel.trim() ? `region:${regionLabel.trim()}` : 'image',
    label: cleanLabel,
    excerpt: cleanLabel,
  }
}

/** Counts annotations per visual target id (`card`, `col:0`, `node:a`, `stat:0`, `option:id`, etc.). */
export function countVisualTargetAnnotations(annotations: readonly PreviewAnnotation[]): Map<string, number> {
  const counts = new Map<string, number>()
  for (const note of annotations) {
    if (!('visual' in note.anchor)) continue
    const key = note.anchor.target
    counts.set(key, (counts.get(key) ?? 0) + 1)
  }
  return counts
}

/** Resolves a `codync-preview:<visualFileId>?visual=...` link back to the visual card in chat history. */
export function findVisualCardInEntries(
  entries: readonly Entry[],
  botId: string,
  relativePath: string,
): { card: BubbleVisualCard; entryId: string; index: number } | null {
  for (let i = entries.length - 1; i >= 0; i -= 1) {
    const entry = entries[i]!
    const { cards } = resolveEntryVisuals(entry)
    for (let idx = 0; idx < cards.length; idx += 1) {
      const card = cards[idx]!
      if (visualCardFileId(botId, card) === relativePath) {
        return { card, entryId: entry.id, index: idx }
      }
    }
  }
  return null
}
