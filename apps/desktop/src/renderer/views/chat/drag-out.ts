import { encodeBase64Bytes } from '../../../shared/preview.ts'
import type { DragFileSource, PreparedDragFile } from '../../../shared/ipc.ts'
import type { SharedFile, VerifiedWorkspaceFile } from '../../../shared/models.ts'
import { GalleryCacheLru } from './gallery-items.ts'
import { parseMarkdown } from './markdown-blocks.ts'
import { parseInline, type Inline } from './markdown-inline.ts'

const ANNOTATION_FILE_ID_RE = /^[A-Za-z0-9._:/-]{1,256}$/
export const DRAG_CACHE_MAX_ITEMS = 8
export const DRAG_CACHE_MAX_BYTES = 90 * 1024 * 1024

/** Shared bounded LRU cache (<= 8 files, <= 90 MiB) for Finder/desktop drag-out raw payloads. */
export const dragBytesCache = new GalleryCacheLru<{ bytes: Uint8Array; sha256: string; name: string }>(
  DRAG_CACHE_MAX_ITEMS,
  DRAG_CACHE_MAX_BYTES,
)

const preparedDragCache = new GalleryCacheLru<PreparedDragFile>(DRAG_CACHE_MAX_ITEMS, DRAG_CACHE_MAX_BYTES)

function fnv1a32(bytes: Uint8Array, seed = 0x811c9dc5): string {
  let hash = seed >>> 0
  for (let i = 0; i < bytes.length; i += 1) {
    hash ^= bytes[i]!
    hash = Math.imul(hash, 0x01000193) >>> 0
  }
  return hash.toString(16).padStart(8, '0')
}

/**
 * Normalizes any workspace relativePath or attachment key into an ASCII-safe `fileId`
 * matching host `ANNOTATION_FILE_ID_RE` (`^[A-Za-z0-9._:/-]{1,256}$`).
 */
export function canonicalAnnotationFileId(rawId: string): string {
  const trimmed = rawId.trim()
  if (trimmed && ANNOTATION_FILE_ID_RE.test(trimmed)) return trimmed
  const bytes = new TextEncoder().encode(trimmed || 'untitled')
  const b64url = encodeBase64Bytes(bytes).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/g, '')
  const direct = `b64:${b64url}`
  if (direct.length <= 256) return direct
  const h1 = fnv1a32(bytes, 0x811c9dc5)
  const h2 = fnv1a32(bytes, 0x9e3779b1)
  return `h:${h1}${h2}:${b64url.slice(0, 220)}`
}

/** Builds a `codync-preview:` URL when an anchor is present, or plain relativePath otherwise. */
export function buildVerifiedFilePreviewTarget(file: {
  relativePath: string
  line?: number
  paragraph?: number
  page?: number
  sheet?: string
}): string {
  const params = new URLSearchParams()
  if (typeof file.line === 'number' && file.line > 0) params.set('line', String(file.line))
  if (typeof file.paragraph === 'number' && file.paragraph > 0) params.set('para', String(file.paragraph))
  if (typeof file.page === 'number' && file.page > 0) params.set('page', String(file.page))
  if (file.sheet) params.set('sheet', file.sheet)
  const query = params.toString()
  return query ? `codync-preview:${encodeURIComponent(file.relativePath)}?${query}` : file.relativePath
}

/** Matches an inline Markdown code span or link URL against `entry.data.verifiedFiles`. */
export function findVerifiedFileForToken(
  rawText: string,
  verifiedFiles?: readonly VerifiedWorkspaceFile[],
): VerifiedWorkspaceFile | undefined {
  if (!verifiedFiles?.length || !rawText) return undefined
  return verifiedFiles.find((vf) => vf.raw === rawText || vf.relativePath === rawText)
}

function collectInlineMatches(
  tokens: readonly Inline[],
  verifiedFiles: readonly VerifiedWorkspaceFile[],
  matched: Set<string>,
): void {
  for (const token of tokens) {
    if (typeof token === 'string') continue
    if (token.kind === 'code') {
      const hit = findVerifiedFileForToken(token.text, verifiedFiles)
      if (hit) matched.add(hit.relativePath)
    } else if (token.kind === 'link') {
      const hit = findVerifiedFileForToken(token.url, verifiedFiles)
      if (hit) matched.add(hit.relativePath)
      collectInlineMatches(token.children, verifiedFiles, matched)
    } else {
      collectInlineMatches(token.children, verifiedFiles, matched)
    }
  }
}

/**
 * Returns deduplicated `verifiedFiles` that do not already render inline as `<FileChip>` inside `markdown`.
 */
export function unrenderedVerifiedFiles(
  markdown: string,
  verifiedFiles?: readonly VerifiedWorkspaceFile[],
): VerifiedWorkspaceFile[] {
  if (!verifiedFiles?.length) return []
  const matched = new Set<string>()
  if (markdown) {
    for (const block of parseMarkdown(markdown)) {
      switch (block.kind) {
        case 'paragraph':
        case 'heading':
        case 'bullet':
        case 'quote':
          collectInlineMatches(parseInline(block.text), verifiedFiles, matched)
          break
        case 'table':
          for (const h of block.header) collectInlineMatches(parseInline(h), verifiedFiles, matched)
          for (const row of block.rows) {
            for (const cell of row) collectInlineMatches(parseInline(cell), verifiedFiles, matched)
          }
          break
        default:
          break
      }
    }
  }
  const out: VerifiedWorkspaceFile[] = []
  const seen = new Set<string>()
  for (const vf of verifiedFiles) {
    if (matched.has(vf.relativePath) || seen.has(vf.relativePath)) continue
    seen.add(vf.relativePath)
    out.push(vf)
  }
  return out
}

export async function prepareAndStartFileDrag(
  cacheKey: string,
  loadSource: () => Promise<DragFileSource | null>,
): Promise<boolean> {
  const filesApi = typeof window !== 'undefined' ? window.codync?.files : undefined
  if (!filesApi?.prepareTempForDrag || !filesApi?.startDrag) return false
  let prepared = preparedDragCache.get(cacheKey)
  if (!prepared) {
    const source = await loadSource()
    if (!source) return false
    prepared = await filesApi.prepareTempForDrag(source)
    preparedDragCache.set(cacheKey, prepared, Math.max(1, prepared.size))
  }
  const started = await filesApi.startDrag(prepared.dragId)
  if (!started) {
    preparedDragCache.delete(cacheKey)
    const source = await loadSource()
    if (!source) return false
    prepared = await filesApi.prepareTempForDrag(source)
    preparedDragCache.set(cacheKey, prepared, Math.max(1, prepared.size))
    return filesApi.startDrag(prepared.dragId)
  }
  return true
}

export async function prepareWorkspaceDragSource(
  previewRaw: (botId: string, relativePath: string) => Promise<{ relativePath: string; sha256: string; encoding: 'base64'; data: string }>,
  botId: string,
  relativePath: string,
  filename: string,
): Promise<DragFileSource> {
  const cacheKey = `ws:${botId}:${relativePath}`
  let cached = dragBytesCache.get(cacheKey)
  if (!cached) {
    const res = await previewRaw(botId, relativePath)
    const clean = res.data.replace(/\s+/g, '')
    const binary = atob(clean)
    const bytes = new Uint8Array(binary.length)
    for (let i = 0; i < binary.length; i += 1) bytes[i] = binary.charCodeAt(i)
    cached = { bytes, sha256: res.sha256, name: filename }
    dragBytesCache.set(cacheKey, cached, bytes.byteLength)
  }
  return {
    kind: 'workspace',
    relativePath,
    filename,
    sha256: cached.sha256,
    bytes: cached.bytes,
  }
}

export async function prepareSharedDragSource(
  readSharedBytes: (file: SharedFile, entryId: string) => Promise<Uint8Array | null>,
  file: SharedFile,
  entryId: string,
): Promise<DragFileSource | null> {
  const cacheKey = `shared:${file.sha256}`
  let cached = dragBytesCache.get(cacheKey)
  if (!cached) {
    const bytes = await readSharedBytes(file, entryId)
    if (!bytes) return null
    cached = { bytes, sha256: file.sha256, name: file.name }
    dragBytesCache.set(cacheKey, cached, bytes.byteLength)
  }
  return {
    kind: 'shared',
    file,
    bytes: cached.bytes,
  }
}
