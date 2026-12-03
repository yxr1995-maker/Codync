export const MAX_DRAFT_TEXT_BYTES = 64 * 1024
export const MAX_DRAFT_ATTACHMENTS = 4
export const MAX_DRAFT_ATTACHMENT_BYTES = 2 * 1024 * 1024

export interface DecodedDraftAttachment {
  name: string
  mimeType: 'image/png' | 'image/jpeg'
  data: Uint8Array
}

export type DraftAttachmentResult =
  | { ok: true; files: DecodedDraftAttachment[] }
  | { ok: false; status: number; message: string }

const PNG_MAGIC = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a] as const
const JPEG_MAGIC = [0xff, 0xd8, 0xff] as const
const BASE64_RE = /^[A-Za-z0-9+/]*={0,2}$/

export function validateDraftTextSize(text: string): { ok: true } | { ok: false; status: number; message: string } {
  const bytes = new TextEncoder().encode(text).byteLength
  if (bytes > MAX_DRAFT_TEXT_BYTES) {
    return { ok: false, status: 413, message: `Draft text exceeds ${MAX_DRAFT_TEXT_BYTES} byte limit` }
  }
  return { ok: true }
}

export function sanitizeDraftImageFilename(rawName: unknown, mimeType: 'image/png' | 'image/jpeg', index: number): string {
  const ext = mimeType === 'image/png' ? 'png' : 'jpg'
  let raw = typeof rawName === 'string' ? rawName : ''
  const leaf = raw.split(/[/\\]/).pop() ?? ''
  // Strip control characters and unsafe filename characters
  let cleaned = leaf
    .replace(/[\x00-\x1f\x7f<>:"|?*]/g, '')
    .replace(/\.\./g, '')
    .replace(/^\.+/, '')
    .trim()
  if (cleaned) {
    cleaned = cleaned.replace(/\.(png|jpe?g)$/i, '').replace(/\.+/g, '.').replace(/\.$/, '').trim()
  }
  const stem = (cleaned || `attachment-${index + 1}`).slice(0, 80)
  return `${stem}.${ext}`
}

export function decodeStrictBase64(raw: string): Uint8Array | null {
  const trimmed = raw.replace(/\s+/g, '')
  if (!trimmed || trimmed.length % 4 !== 0 || !BASE64_RE.test(trimmed)) return null
  try {
    if (typeof Buffer !== 'undefined') {
      return new Uint8Array(Buffer.from(trimmed, 'base64'))
    }
    const bin = atob(trimmed)
    const out = new Uint8Array(bin.length)
    for (let i = 0; i < bin.length; i += 1) out[i] = bin.charCodeAt(i)
    return out
  } catch {
    return null
  }
}

export function hasValidImageMagicBytes(bytes: Uint8Array, mimeType: 'image/png' | 'image/jpeg'): boolean {
  if (mimeType === 'image/png') {
    if (bytes.length < PNG_MAGIC.length) return false
    return PNG_MAGIC.every((b, i) => bytes[i] === b)
  }
  if (bytes.length < JPEG_MAGIC.length) return false
  return JPEG_MAGIC.every((b, i) => bytes[i] === b)
}

export function validateAndDecodeDraftAttachments(raw: unknown): DraftAttachmentResult {
  if (raw === undefined) return { ok: true, files: [] }
  if (!Array.isArray(raw)) {
    return { ok: false, status: 400, message: '`attachments` must be an array' }
  }
  if (raw.length > MAX_DRAFT_ATTACHMENTS) {
    return { ok: false, status: 400, message: `At most ${MAX_DRAFT_ATTACHMENTS} attachments are allowed per draft` }
  }
  const files: DecodedDraftAttachment[] = []
  for (let i = 0; i < raw.length; i += 1) {
    const item = raw[i]
    if (!item || typeof item !== 'object' || Array.isArray(item)) {
      return { ok: false, status: 400, message: `attachments[${i}] must be an object` }
    }
    const rec = item as Record<string, unknown>
    const mimeType = rec.mimeType
    if (mimeType !== 'image/png' && mimeType !== 'image/jpeg') {
      return { ok: false, status: 400, message: 'Only image/png and image/jpeg draft attachments are supported' }
    }
    const rawB64 = typeof rec.dataBase64 === 'string' ? rec.dataBase64 : typeof rec.data === 'string' ? rec.data : ''
    if (!rawB64) {
      return { ok: false, status: 400, message: `attachments[${i}].dataBase64 is required` }
    }
    // Quick upper-bound check before allocating full buffer
    if (rawB64.length > Math.ceil((MAX_DRAFT_ATTACHMENT_BYTES * 4) / 3) + 64) {
      return { ok: false, status: 413, message: `attachments[${i}] exceeds 2 MiB limit` }
    }
    const bytes = decodeStrictBase64(rawB64)
    if (!bytes || bytes.length === 0) {
      return { ok: false, status: 400, message: `attachments[${i}] is not valid base64 data` }
    }
    if (bytes.length > MAX_DRAFT_ATTACHMENT_BYTES) {
      return { ok: false, status: 413, message: `attachments[${i}] exceeds 2 MiB limit` }
    }
    if (!hasValidImageMagicBytes(bytes, mimeType)) {
      return { ok: false, status: 400, message: `attachments[${i}] failed ${mimeType} magic byte validation` }
    }
    files.push({
      name: sanitizeDraftImageFilename(rec.name, mimeType, i),
      mimeType,
      data: bytes,
    })
  }
  return { ok: true, files }
}

type DraftAttachmentsListener = (batch: { files: DecodedDraftAttachment[]; mode: 'replace' | 'append' }) => void
const listeners = new Map<string, Set<DraftAttachmentsListener>>()
const pendingBatches = new Map<string, Array<{ files: DecodedDraftAttachment[]; mode: 'replace' | 'append' }>>()

export function enqueueDraftAttachments(
  botId: string,
  files: DecodedDraftAttachment[],
  mode: 'replace' | 'append',
): void {
  const set = listeners.get(botId)
  if (!set || set.size === 0) {
    const queue = pendingBatches.get(botId) ?? []
    queue.push({ files, mode })
    pendingBatches.set(botId, queue)
    return
  }
  for (const listener of [...set]) {
    try {
      listener({ files, mode })
      // eslint-disable-next-line no-restricted-syntax -- keep delivering to listeners
    } catch {}
  }
}

export function subscribeDraftAttachments(botId: string, listener: DraftAttachmentsListener): () => void {
  let set = listeners.get(botId)
  if (!set) {
    set = new Set()
    listeners.set(botId, set)
  }
  set.add(listener)
  const queued = pendingBatches.get(botId)
  if (queued && queued.length > 0) {
    pendingBatches.delete(botId)
    for (const batch of queued) {
      try {
        listener(batch)
        // eslint-disable-next-line no-restricted-syntax -- flush pending queued attachments
      } catch {}
    }
  }
  return () => {
    set!.delete(listener)
    if (set!.size === 0) listeners.delete(botId)
  }
}

export function resetDraftAttachmentsForTests(): void {
  listeners.clear()
  pendingBatches.clear()
}
