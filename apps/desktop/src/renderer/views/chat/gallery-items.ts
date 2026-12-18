export type GalleryItemSource = 'verifiedFile' | 'attachment' | 'sharedFile' | 'visual'

export type GalleryItemKind =
  | 'pdf'
  | 'docx'
  | 'sheet'
  | 'image'
  | 'document'
  | 'code'
  | 'html'
  | 'chart'
  | 'other'

export interface GalleryItem {
  key: string
  source: GalleryItemSource
  kind: GalleryItemKind
  name: string
  botId: string
  entryId?: string
  createdAt: number
  size?: number
  relativePath?: string
  uploadId?: string
  sha256?: string
  line?: number
  page?: number
  sheet?: string
  html?: string
  visualIndex?: number
  visualType?: 'compare' | 'diagram' | 'metrics' | 'pick'
}

export interface VerifiedFileInput {
  raw?: string
  relativePath: string
  name: string
  kind: string
  size: number
  line?: number
  sheet?: string
  page?: number
  botId?: string
  entryId?: string
  createdAt?: number
}

export interface GalleryAttachmentInput {
  id: string
  name: string
  size: number
  botId?: string
  entryId?: string
  createdAt?: number
}

export interface GallerySharedFileInput extends GalleryAttachmentInput {
  sha256: string
}

export interface GalleryVisualInput {
  id: string
  title?: string
  kind?: string
  html?: string
  botId?: string
  entryId?: string
  createdAt?: number
  size?: number
  visualIndex?: number
  visualType?: 'compare' | 'diagram' | 'metrics' | 'pick'
}

export interface CollectGalleryInput {
  botId: string
  verifiedFiles?: readonly VerifiedFileInput[]
  attachments?: readonly GalleryAttachmentInput[]
  files?: readonly GallerySharedFileInput[]
  visuals?: readonly GalleryVisualInput[]
  order?: 'desc' | 'asc'
}

export interface GalleryArrowKeyContext {
  key: string
  altKey?: boolean
  ctrlKey?: boolean
  metaKey?: boolean
  shiftKey?: boolean
  defaultPrevented?: boolean
  selectionText?: string
  activeElement?: {
    tagName?: string
    isContentEditable?: boolean
    contentEditable?: string | null
  } | null
  horizontalScrollContainer?: {
    scrollWidth: number
    clientWidth: number
  } | null
}

export const DEFAULT_GALLERY_CACHE_MAX_ITEMS = 8
export const DEFAULT_GALLERY_CACHE_MAX_BYTES = 90 * 1024 * 1024

function normalizeKind(rawKind: string | undefined, name: string): GalleryItemKind {
  if (
    rawKind === 'pdf' ||
    rawKind === 'docx' ||
    rawKind === 'sheet' ||
    rawKind === 'image' ||
    rawKind === 'document' ||
    rawKind === 'code' ||
    rawKind === 'html' ||
    rawKind === 'chart'
  ) {
    return rawKind
  }
  const ext = name.split('.').pop()?.toLowerCase() ?? ''
  if (ext === 'pdf') return 'pdf'
  if (ext === 'docx') return 'docx'
  if (['csv', 'tsv', 'xlsx', 'xls', 'ods'].includes(ext)) return 'sheet'
  if (['png', 'jpg', 'jpeg', 'gif', 'webp', 'svg', 'bmp', 'ico', 'avif'].includes(ext)) return 'image'
  if (['md', 'markdown', 'txt', 'rst', 'rtf', 'doc', 'log'].includes(ext)) return 'document'
  if (['html', 'htm'].includes(ext)) return 'html'
  if (['rs', 'ts', 'tsx', 'js', 'jsx', 'py', 'go', 'java', 'json', 'yaml', 'yml', 'toml', 'css'].includes(ext)) {
    return 'code'
  }
  return 'other'
}

const SOURCE_ORDER: Record<GalleryItemSource, number> = {
  visual: 0,
  sharedFile: 1,
  attachment: 2,
  verifiedFile: 3,
}

/**
 * Aggregates `verifiedFiles`, `attachments`, `files`, and `visuals` into a deduplicated,
 * stably sorted list of unified gallery items (newest first by default).
 */
export function collectGalleryItems(input: CollectGalleryInput): GalleryItem[] {
  const order = input.order ?? 'desc'
  const rawItems: Array<{ item: GalleryItem; seq: number }> = []
  let seq = 0

  for (const vf of input.verifiedFiles ?? []) {
    const key = `verified:${vf.relativePath}`
    rawItems.push({
      seq: seq++,
      item: {
        key,
        source: 'verifiedFile',
        kind: normalizeKind(vf.kind, vf.name),
        name: vf.name,
        botId: vf.botId ?? input.botId,
        entryId: vf.entryId,
        createdAt: vf.createdAt ?? 0,
        size: vf.size,
        relativePath: vf.relativePath,
        line: vf.line,
        page: vf.page,
        sheet: vf.sheet,
      },
    })
  }

  for (const att of input.attachments ?? []) {
    const key = `attachment:${att.id}`
    rawItems.push({
      seq: seq++,
      item: {
        key,
        source: 'attachment',
        kind: normalizeKind(undefined, att.name),
        name: att.name,
        botId: att.botId ?? input.botId,
        entryId: att.entryId,
        createdAt: att.createdAt ?? 0,
        size: att.size,
        uploadId: att.id,
      },
    })
  }

  for (const sf of input.files ?? []) {
    const key = sf.sha256 ? `shared:${sf.sha256}` : `shared:${sf.id}`
    rawItems.push({
      seq: seq++,
      item: {
        key,
        source: 'sharedFile',
        kind: normalizeKind(undefined, sf.name),
        name: sf.name,
        botId: sf.botId ?? input.botId,
        entryId: sf.entryId,
        createdAt: sf.createdAt ?? 0,
        size: sf.size,
        uploadId: sf.id,
        sha256: sf.sha256,
      },
    })
  }

  for (const vis of input.visuals ?? []) {
    const key = `visual:${vis.id}`
    rawItems.push({
      seq: seq++,
      item: {
        key,
        source: 'visual',
        kind: normalizeKind(vis.kind ?? 'html', vis.title ?? vis.id),
        name: vis.title?.trim() || vis.id,
        botId: vis.botId ?? input.botId,
        entryId: vis.entryId,
        createdAt: vis.createdAt ?? 0,
        size: vis.size ?? (vis.html ? vis.html.length : undefined),
        html: vis.html,
        ...(vis.visualIndex !== undefined ? { visualIndex: vis.visualIndex } : {}),
        ...(vis.visualType ? { visualType: vis.visualType } : {}),
      },
    })
  }

  // Sort first so deduplication preserves the winning (newest / earliest-seen) entry deterministically.
  rawItems.sort((a, b) => {
    if (a.item.createdAt !== b.item.createdAt) {
      return order === 'desc' ? b.item.createdAt - a.item.createdAt : a.item.createdAt - b.item.createdAt
    }
    if (SOURCE_ORDER[a.item.source] !== SOURCE_ORDER[b.item.source]) {
      return SOURCE_ORDER[a.item.source] - SOURCE_ORDER[b.item.source]
    }
    return a.seq - b.seq
  })

  const deduped: GalleryItem[] = []
  const seenKeys = new Set<string>()
  for (const { item } of rawItems) {
    if (seenKeys.has(item.key)) continue
    seenKeys.add(item.key)
    deduped.push(item)
  }
  return deduped
}

/**
 * Steps the active gallery index left/right with safe boundary clamping (or optional wrapping).
 */
export function stepGalleryIndex(
  currentIndex: number,
  direction: 'prev' | 'next' | 'ArrowLeft' | 'ArrowRight' | -1 | 1,
  total: number,
  wrap = false,
): number {
  if (!Number.isFinite(total) || total <= 0) return -1
  const safeTotal = Math.floor(total)
  const clampedCurrent = Number.isFinite(currentIndex)
    ? Math.max(0, Math.min(safeTotal - 1, Math.floor(currentIndex)))
    : 0
  const delta = direction === 'prev' || direction === 'ArrowLeft' || direction === -1 ? -1 : 1
  if (wrap) {
    return (clampedCurrent + delta + safeTotal) % safeTotal
  }
  return Math.max(0, Math.min(safeTotal - 1, clampedCurrent + delta))
}

const EDITABLE_TAGS = new Set(['INPUT', 'TEXTAREA', 'SELECT'])

/**
 * Returns true when gallery `ArrowLeft`/`ArrowRight` navigation must yield to native browser/editor behavior:
 * non-empty text selection, focus inside an editable control, modifier keys, or horizontal scroll overflow.
 */
export function shouldYieldGalleryArrowKey(ctx: GalleryArrowKeyContext): boolean {
  if (ctx.defaultPrevented) return true
  if (ctx.key !== 'ArrowLeft' && ctx.key !== 'ArrowRight') return true
  if (ctx.altKey || ctx.ctrlKey || ctx.metaKey || ctx.shiftKey) return true

  if (typeof ctx.selectionText === 'string' && ctx.selectionText.length > 0) {
    return true
  }

  const active = ctx.activeElement
  if (active) {
    const tag = active.tagName?.toUpperCase() ?? ''
    if (EDITABLE_TAGS.has(tag)) return true
    if (active.isContentEditable === true) return true
    if (active.contentEditable === 'true' || active.contentEditable === '' || active.contentEditable === 'plaintext-only') {
      return true
    }
  }

  const scroller = ctx.horizontalScrollContainer
  if (scroller && scroller.scrollWidth > scroller.clientWidth) {
    return true
  }

  return false
}

interface CacheEntry<T> {
  value: T
  sizeBytes: number
}

function inferByteSize(value: unknown): number {
  if (value instanceof Uint8Array || value instanceof ArrayBuffer) {
    return value.byteLength
  }
  if (typeof value === 'string') {
    return new TextEncoder().encode(value).byteLength
  }
  return 0
}

/**
 * Bounded LRU cache enforcing both item count (`<= 8` files) and total byte budget (`<= 90 MiB`).
 */
export class GalleryCacheLru<T = Uint8Array> {
  readonly maxItems: number
  readonly maxBytes: number
  private readonly entries = new Map<string, CacheEntry<T>>()
  private totalBytes = 0

  constructor(
    maxItems = DEFAULT_GALLERY_CACHE_MAX_ITEMS,
    maxBytes = DEFAULT_GALLERY_CACHE_MAX_BYTES,
  ) {
    this.maxItems = Math.max(1, Math.floor(maxItems))
    this.maxBytes = Math.max(1, Math.floor(maxBytes))
  }

  get size(): number {
    return this.entries.size
  }

  get bytes(): number {
    return this.totalBytes
  }

  keys(): string[] {
    return Array.from(this.entries.keys())
  }

  has(key: string): boolean {
    return this.entries.has(key)
  }

  get(key: string): T | undefined {
    const entry = this.entries.get(key)
    if (!entry) return undefined
    // Refresh recency: delete and re-insert at the MRU tail.
    this.entries.delete(key)
    this.entries.set(key, entry)
    return entry.value
  }

  set(key: string, value: T, sizeBytes?: number): boolean {
    const resolvedBytes = sizeBytes !== undefined ? Math.max(0, Math.floor(sizeBytes)) : inferByteSize(value)
    if (resolvedBytes > this.maxBytes) {
      this.delete(key)
      return false
    }

    if (this.entries.has(key)) {
      this.delete(key)
    }

    while (
      this.entries.size >= this.maxItems ||
      (this.entries.size > 0 && this.totalBytes + resolvedBytes > this.maxBytes)
    ) {
      const oldestKey = this.entries.keys().next().value
      if (oldestKey === undefined) break
      this.delete(oldestKey)
    }

    this.entries.set(key, { value, sizeBytes: resolvedBytes })
    this.totalBytes += resolvedBytes
    return true
  }

  delete(key: string): boolean {
    const existing = this.entries.get(key)
    if (!existing) return false
    this.entries.delete(key)
    this.totalBytes -= existing.sizeBytes
    return true
  }

  clear(): void {
    this.entries.clear()
    this.totalBytes = 0
  }
}
