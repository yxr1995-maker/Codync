/** Keep scheme literal here to avoid a circular import with plugin-bridge. */
const PLUGIN_SCHEME = 'codync-plugin'

export const ATTACHMENT_CHUNK_BYTES = 384 * 1024
export const MAX_ATTACHMENT_BYTES = 32 * 1024 * 1024
export const ATTACHMENT_HANDLE_TTL_MS = 5 * 60 * 1000
export const PLUGIN_ATTACHMENT_PATH_PREFIX = '_codync/attachment/'
export const PLUGIN_BASE_CSS_PATH = '_codync/base.css'
/** Hardened headers for `/_codync/attachment/<token>` — never reflect record.mimeType. */
export const ATTACHMENT_PROXY_CSP = "default-src 'none'; sandbox"
export const ATTACHMENT_PROXY_CONTENT_TYPE = 'application/octet-stream'

function toBase64Url(bytes: Uint8Array): string {
  let binary = ''
  for (const byte of bytes) binary += String.fromCharCode(byte)
  const btoaFn = globalThis.btoa?.bind(globalThis)
  const base64 = btoaFn
    ? btoaFn(binary)
    : Buffer.from(bytes).toString('base64')
  return base64.replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/g, '')
}

export interface AttachmentHandleRecord {
  token: string
  pluginId: string
  computerId: string
  botId: string
  source: string
  id: string
  entryId: string
  name: string
  size: number
  mimeType: string
  expiresAt: number
}

export function bridgeSessionKey(computerId: string, pluginId: string, botId?: string | null): string {
  return `${computerId}:${pluginId}:${botId ?? ''}`
}

export function matchBridgeSessionPrefix(computerId: string, pluginId?: string): (key: string) => boolean {
  if (pluginId) {
    const prefix = `${computerId}:${pluginId}:`
    return (key) => key.startsWith(prefix)
  }
  const prefix = `${computerId}:`
  return (key) => key.startsWith(prefix)
}

export function mintAttachmentToken(): string {
  const bytes = new Uint8Array(24)
  globalThis.crypto.getRandomValues(bytes)
  return toBase64Url(bytes)
}

export function buildAttachmentHandleUrl(pluginId: string, token: string): string {
  return `${PLUGIN_SCHEME}://${pluginId}/${PLUGIN_ATTACHMENT_PATH_PREFIX}${encodeURIComponent(token)}`
}

export function buildBaseCssUrl(pluginId: string): string {
  return `${PLUGIN_SCHEME}://${pluginId}/${PLUGIN_BASE_CSS_PATH}`
}

/** Parse `codync-plugin://<pluginId>/_codync/...` virtual routes (no bundle hash). */
export function parseCodyncVirtualPath(
  pathname: string,
):
  | { kind: 'attachment'; token: string }
  | { kind: 'baseCss' }
  | null {
  const raw = pathname.replace(/^\/+/, '')
  if (raw === PLUGIN_BASE_CSS_PATH || raw === `${PLUGIN_BASE_CSS_PATH}/`) return { kind: 'baseCss' }
  if (raw.startsWith(PLUGIN_ATTACHMENT_PATH_PREFIX)) {
    let token = ''
    try {
      token = decodeURIComponent(raw.slice(PLUGIN_ATTACHMENT_PATH_PREFIX.length).split('/')[0] ?? '')
    } catch {
      return null
    }
    if (!token || token.includes('/') || token.includes('..')) return null
    return { kind: 'attachment', token }
  }
  return null
}

export function assertAttachmentHandleAccess(
  record: AttachmentHandleRecord | undefined,
  pluginId: string,
  now = Date.now(),
): { ok: true; record: AttachmentHandleRecord } | { ok: false; status: number; message: string } {
  if (!record) return { ok: false, status: 404, message: 'Attachment handle not found' }
  if (record.pluginId !== pluginId) {
    return { ok: false, status: 403, message: 'Cross-plugin attachment access denied' }
  }
  if (now >= record.expiresAt) {
    return { ok: false, status: 403, message: 'Attachment handle expired' }
  }
  if (record.size > MAX_ATTACHMENT_BYTES) {
    return { ok: false, status: 403, message: 'Attachment exceeds 32 MiB limit' }
  }
  return { ok: true, record }
}

export interface AttachmentChunk {
  /** The host's `attachment.readChunk` field. */
  dataBase64?: string
  /** Older hosts' field name. */
  data?: string
  offset?: number
  length?: number
  eof?: boolean
  /** The host's `attachment.readChunk` field. */
  totalSize?: number
  /** Older hosts' field name. */
  size?: number
  mimeType?: string
  name?: string
}

/** A chunk's base64 bytes, whichever field the host used. */
export function attachmentChunkBase64(chunk: { dataBase64?: unknown; data?: unknown }): string | undefined {
  if (typeof chunk.dataBase64 === 'string') return chunk.dataBase64
  return typeof chunk.data === 'string' ? chunk.data : undefined
}

/** The attachment's full size from a probe chunk, whichever field the host used. */
export function attachmentChunkTotalSize(chunk: { totalSize?: unknown; size?: unknown }): number {
  if (typeof chunk.totalSize === 'number') return chunk.totalSize
  return typeof chunk.size === 'number' ? chunk.size : 0
}

/** Assemble sequential 384 KiB base64 chunks into a Uint8Array (for tests / non-stream callers). */
function decodeBase64(data: string): Uint8Array {
  if (typeof Buffer !== 'undefined') return new Uint8Array(Buffer.from(data, 'base64'))
  const binary = globalThis.atob(data)
  const out = new Uint8Array(binary.length)
  for (let i = 0; i < binary.length; i += 1) out[i] = binary.charCodeAt(i)
  return out
}

export function assembleAttachmentChunks(chunks: readonly AttachmentChunk[], maxBytes = MAX_ATTACHMENT_BYTES): Uint8Array {
  const parts: Uint8Array[] = []
  let total = 0
  for (const chunk of chunks) {
    const data = attachmentChunkBase64(chunk)
    if (typeof data !== 'string') continue
    const bytes = decodeBase64(data)
    total += bytes.byteLength
    if (total > maxBytes) throw new Error(`attachment exceeds the ${maxBytes} byte limit`)
    parts.push(bytes)
  }
  const out = new Uint8Array(total)
  let offset = 0
  for (const part of parts) {
    out.set(part, offset)
    offset += part.byteLength
  }
  return out
}

export function guessMimeType(name: string): string {
  const lower = name.toLowerCase()
  if (lower.endsWith('.png')) return 'image/png'
  if (lower.endsWith('.jpg') || lower.endsWith('.jpeg')) return 'image/jpeg'
  if (lower.endsWith('.gif')) return 'image/gif'
  if (lower.endsWith('.webp')) return 'image/webp'
  if (lower.endsWith('.pdf')) return 'application/pdf'
  if (lower.endsWith('.csv') || lower.endsWith('.tsv')) return 'text/csv'
  if (lower.endsWith('.json')) return 'application/json'
  if (lower.endsWith('.txt') || lower.endsWith('.md')) return 'text/plain; charset=utf-8'
  if (lower.endsWith('.xlsx')) return 'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet'
  if (lower.endsWith('.xls')) return 'application/vnd.ms-excel'
  return 'application/octet-stream'
}

/**
 * Response headers for attachment proxy streams.
 * Ignores stored mimeType on purpose so `text/html` / `image/svg+xml` cannot execute
 * as same-origin documents inside `codync-plugin://`.
 */
export function attachmentProxyResponseHeaders(_mimeType?: string): Record<string, string> {
  return {
    'content-type': ATTACHMENT_PROXY_CONTENT_TYPE,
    'content-disposition': 'attachment',
    'x-content-type-options': 'nosniff',
    'content-security-policy': ATTACHMENT_PROXY_CSP,
    'cache-control': 'no-store',
  }
}

const MAX_PATH_DECODE_ROUNDS = 3

function decodePathnameBounded(raw: string): string {
  let current = raw
  for (let round = 0; round < MAX_PATH_DECODE_ROUNDS; round += 1) {
    let next = current
    try {
      next = decodeURIComponent(current)
    } catch {
      next = current.replace(/%[0-9A-Fa-f]{2}/g, (hex) => String.fromCharCode(Number.parseInt(hex.slice(1), 16)))
    }
    if (next === current) break
    current = next
  }
  return current
}

function normalizeVirtualCandidatePath(pathname: string): string {
  const decoded = decodePathnameBounded(pathname).replace(/\\/g, '/').replace(/\/{2,}/g, '/')
  const parts: string[] = []
  for (const segment of decoded.split('/')) {
    if (!segment || segment === '.') continue
    if (segment === '..') {
      parts.pop()
      continue
    }
    parts.push(segment)
  }
  return parts.join('/').toLowerCase()
}

/** True when a URL path targets any `/_codync/...` virtual route (must not be navigated). */
export function isCodyncVirtualNavigation(url: string): boolean {
  try {
    const path = normalizeVirtualCandidatePath(new URL(url).pathname)
    return path === '_codync' || path.startsWith('_codync/')
  } catch {
    return false
  }
}

/**
 * Same-plugin frame navigations are allowed only to real bundle assets —
 * never to `/_codync/` virtual routes (attachment/base.css must be fetch-only).
 * Compare protocol+hostname (not `origin`): custom schemes often report origin `"null"`.
 */
export function shouldAllowPluginFrameNavigation(currentUrl: string, nextUrl: string): boolean {
  try {
    const cur = new URL(currentUrl)
    const next = new URL(nextUrl)
    if (cur.protocol !== next.protocol || cur.hostname !== next.hostname) return false
    if (isCodyncVirtualNavigation(nextUrl)) return false
    return true
  } catch {
    return false
  }
}

export type AttachmentStreamAdvance =
  | { kind: 'enqueue'; nextOffset: number; totalBytes: number; done: boolean }
  | { kind: 'done'; nextOffset: number; totalBytes: number }
  | { kind: 'error'; message: string }

/**
 * Advance a streamed attachment pull using only decoded byte lengths.
 * Host-reported `chunk.length` is intentionally ignored (negatives must not rewind offset).
 * Zero-byte non-progress ends the stream; actual bytes are capped at 32 MiB.
 */
export function advanceAttachmentStream(args: {
  offset: number
  totalBytes: number
  decoded: Uint8Array
  recordSize: number
  /** Intentionally unused — never trust host-reported length. */
  reportedLength?: number
  eof?: boolean
  maxBytes?: number
}): AttachmentStreamAdvance {
  void args.reportedLength
  const maxBytes = args.maxBytes ?? MAX_ATTACHMENT_BYTES
  const n = args.decoded.byteLength
  if (n === 0) {
    return { kind: 'done', nextOffset: args.offset, totalBytes: args.totalBytes }
  }
  if (args.totalBytes + n > maxBytes) {
    return { kind: 'error', message: `attachment exceeds the ${maxBytes} byte limit` }
  }
  const nextOffset = args.offset + n
  const totalBytes = args.totalBytes + n
  const done = args.eof === true || nextOffset >= args.recordSize || totalBytes >= maxBytes
  return { kind: 'enqueue', nextOffset, totalBytes, done }
}
