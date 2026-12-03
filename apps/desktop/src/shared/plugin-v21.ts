export const GESTURE_TOKEN_TTL_MS = 2000
export const MAX_CONTEXT_MENU_ITEMS = 32
export const MAX_CONTEXT_MENU_DEPTH = 2
export const MAX_CONTEXT_MENU_LABEL_LEN = 120
export const MAX_CONTEXT_MENU_ID_LEN = 64
export const MAX_CLIPBOARD_TEXT_BYTES = 256 * 1024
export const MAX_CLIPBOARD_IMAGE_BYTES = 4 * 1024 * 1024
export const MAX_EXPORT_BASE64_BYTES = 16 * 1024 * 1024
export const MAX_EXPORT_FILENAME_LEN = 180

export type GestureKind = 'contextmenu' | 'pointerup' | 'click' | 'keydown'

export interface PluginGestureToken {
  kind: GestureKind
  token: string
  issuedAt: number
}

export type ValidationResult<T> =
  | { ok: true; value: T }
  | { ok: false; status: number; message: string }

const CONTEXT_MENU_GESTURE_KINDS = new Set<GestureKind>(['contextmenu'])
const INTERACTION_GESTURE_KINDS = new Set<GestureKind>(['pointerup', 'click', 'keydown'])

export class GestureTokenGate {
  private readonly usedTokens = new Map<string, number>()

  private prune(now: number): void {
    const cutoff = now - GESTURE_TOKEN_TTL_MS * 2
    for (const [token, ts] of this.usedTokens) {
      if (ts < cutoff) this.usedTokens.delete(token)
    }
  }

  consume(
    raw: unknown,
    allowedKinds: ReadonlySet<GestureKind>,
    errorMessage: string,
    now = Date.now(),
  ): ValidationResult<PluginGestureToken> {
    this.prune(now)
    if (!raw || typeof raw !== 'object' || Array.isArray(raw)) {
      return { ok: false, status: 403, message: errorMessage }
    }
    const rec = raw as Record<string, unknown>
    const kind = rec.kind
    const token = typeof rec.token === 'string' ? rec.token.trim() : ''
    const issuedAt = typeof rec.issuedAt === 'number' && Number.isFinite(rec.issuedAt) ? rec.issuedAt : NaN

    if (typeof kind !== 'string' || !allowedKinds.has(kind as GestureKind)) {
      return { ok: false, status: 403, message: errorMessage }
    }
    if (!token || token.length < 4 || token.length > 128) {
      return { ok: false, status: 403, message: errorMessage }
    }
    if (!Number.isFinite(issuedAt) || now - issuedAt > GESTURE_TOKEN_TTL_MS || issuedAt > now + 5000) {
      return { ok: false, status: 403, message: errorMessage }
    }
    if (this.usedTokens.has(token)) {
      return { ok: false, status: 403, message: `${errorMessage} (token already used)` }
    }
    this.usedTokens.set(token, now)
    return {
      ok: true,
      value: { kind: kind as GestureKind, token, issuedAt },
    }
  }

  consumeContextMenuGesture(raw: unknown, now = Date.now()): ValidationResult<PluginGestureToken> {
    return this.consume(raw, CONTEXT_MENU_GESTURE_KINDS, 'User contextmenu gesture required', now)
  }

  consumeInteractionGesture(raw: unknown, now = Date.now()): ValidationResult<PluginGestureToken> {
    return this.consume(raw, INTERACTION_GESTURE_KINDS, 'User interaction gesture required', now)
  }
}

export type SanitizedContextMenuItem =
  | { type: 'separator'; id?: string }
  | {
      type: 'normal' | 'checkbox'
      id: string
      label: string
      enabled: boolean
      checked?: boolean
      submenu?: SanitizedContextMenuItem[]
    }

function stripControlChars(input: string): string {
  let out = ''
  for (let i = 0; i < input.length; i += 1) {
    const code = input.charCodeAt(i)
    if (code < 0x20 || code === 0x7f) continue
    out += input[i]
  }
  return out
}

export function sanitizeContextMenuItems(rawItems: unknown): ValidationResult<SanitizedContextMenuItem[]> {
  if (!Array.isArray(rawItems) || rawItems.length === 0) {
    return { ok: false, status: 400, message: '`items` must be a non-empty array' }
  }
  let totalCount = 0

  const walk = (list: unknown[], depth: number): ValidationResult<SanitizedContextMenuItem[]> => {
    if (depth > MAX_CONTEXT_MENU_DEPTH) {
      return { ok: false, status: 400, message: `Context menu submenu depth cannot exceed ${MAX_CONTEXT_MENU_DEPTH}` }
    }
    const result: SanitizedContextMenuItem[] = []
    for (const raw of list) {
      totalCount += 1
      if (totalCount > MAX_CONTEXT_MENU_ITEMS) {
        return { ok: false, status: 400, message: `Context menu cannot exceed ${MAX_CONTEXT_MENU_ITEMS} items` }
      }
      if (!raw || typeof raw !== 'object' || Array.isArray(raw)) {
        return { ok: false, status: 400, message: 'Context menu item must be an object' }
      }
      const obj = raw as Record<string, unknown>
      const itemType = obj.type === undefined ? 'normal' : obj.type
      if (itemType !== 'normal' && itemType !== 'separator' && itemType !== 'checkbox') {
        return { ok: false, status: 400, message: `Unsupported menu item type: ${String(itemType)}` }
      }
      if (itemType === 'separator') {
        const cleanId = typeof obj.id === 'string' ? stripControlChars(obj.id).trim().slice(0, MAX_CONTEXT_MENU_ID_LEN) : ''
        result.push(cleanId ? { type: 'separator', id: cleanId } : { type: 'separator' })
        continue
      }

      const rawId = typeof obj.id === 'string' ? stripControlChars(obj.id).trim() : ''
      if (!rawId || rawId.length > MAX_CONTEXT_MENU_ID_LEN) {
        return { ok: false, status: 400, message: 'Each menu item must have a valid `id` (1..64 chars)' }
      }
      const rawLabel = typeof obj.label === 'string' ? stripControlChars(obj.label).trim() : ''
      if (!rawLabel || rawLabel.length > MAX_CONTEXT_MENU_LABEL_LEN) {
        return { ok: false, status: 400, message: `Menu item label must be 1..${MAX_CONTEXT_MENU_LABEL_LEN} chars` }
      }
      const enabled = obj.enabled === undefined ? true : Boolean(obj.enabled)
      const sanitized: SanitizedContextMenuItem = {
        type: itemType,
        id: rawId,
        label: rawLabel,
        enabled,
        ...(itemType === 'checkbox' ? { checked: Boolean(obj.checked) } : {}),
      }
      if (obj.submenu !== undefined) {
        if (!Array.isArray(obj.submenu) || obj.submenu.length === 0) {
          return { ok: false, status: 400, message: 'Submenu must be a non-empty array' }
        }
        const sub = walk(obj.submenu, depth + 1)
        if (!sub.ok) return sub
        sanitized.submenu = sub.value
      }
      result.push(sanitized)
    }
    return { ok: true, value: result }
  }

  return walk(rawItems, 1)
}

export function sanitizeContextMenuPoint(
  rawPoint: unknown,
  frameBounds?: { left: number; top: number; width?: number; height?: number },
): ValidationResult<{ x: number; y: number } | null> {
  if (rawPoint === undefined || rawPoint === null) {
    return { ok: true, value: null }
  }
  if (typeof rawPoint !== 'object' || Array.isArray(rawPoint)) {
    return { ok: false, status: 400, message: '`point` must be an object `{ x, y }`' }
  }
  const obj = rawPoint as Record<string, unknown>
  if (typeof obj.x !== 'number' || !Number.isFinite(obj.x) || typeof obj.y !== 'number' || !Number.isFinite(obj.y)) {
    return { ok: false, status: 400, message: '`point.x` and `point.y` must be finite numbers' }
  }
  let x = obj.x
  let y = obj.y
  if (frameBounds) {
    const localX =
      typeof frameBounds.width === 'number' && frameBounds.width > 0
        ? Math.max(0, Math.min(x, frameBounds.width))
        : Math.max(0, x)
    const localY =
      typeof frameBounds.height === 'number' && frameBounds.height > 0
        ? Math.max(0, Math.min(y, frameBounds.height))
        : Math.max(0, y)
    x = frameBounds.left + localX
    y = frameBounds.top + localY
  }
  if (x < 0 || y < 0 || x > 16384 || y > 16384) {
    return { ok: false, status: 400, message: '`point` is outside valid viewport bounds' }
  }
  return { ok: true, value: { x: Math.round(x), y: Math.round(y) } }
}

const textEncoder = new TextEncoder()

export function validateClipboardText(text: unknown): ValidationResult<string> {
  if (typeof text !== 'string') {
    return { ok: false, status: 400, message: '`text` must be a string' }
  }
  const byteLength = textEncoder.encode(text).byteLength
  if (byteLength > MAX_CLIPBOARD_TEXT_BYTES) {
    return { ok: false, status: 413, message: 'Clipboard text exceeds 256 KiB limit' }
  }
  return { ok: true, value: text }
}

function decodeStrictBase64(clean: string, maxBytes: number, tooLargeMessage: string): ValidationResult<Uint8Array> {
  if (!clean || clean.length % 4 !== 0 || !/^[A-Za-z0-9+/]+={0,2}$/.test(clean)) {
    return { ok: false, status: 400, message: 'Invalid base64 payload' }
  }
  const pad = clean.endsWith('==') ? 2 : clean.endsWith('=') ? 1 : 0
  const estimated = (clean.length * 3) / 4 - pad
  if (estimated > maxBytes) {
    return { ok: false, status: 413, message: tooLargeMessage }
  }
  const buf = Buffer.from(clean, 'base64')
  if (buf.byteLength > maxBytes) {
    return { ok: false, status: 413, message: tooLargeMessage }
  }
  return { ok: true, value: new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength) }
}

const PNG_MAGIC = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]

export function validateAndDecodePngBase64(raw: unknown): ValidationResult<Uint8Array> {
  if (typeof raw !== 'string' || !raw.trim()) {
    return { ok: false, status: 400, message: '`pngBase64` is required' }
  }
  let payload = raw.trim()
  if (payload.startsWith('data:')) {
    const match = /^data:image\/png;base64,/i.exec(payload)
    if (!match) {
      return { ok: false, status: 400, message: 'Only PNG data URLs or raw PNG base64 are supported' }
    }
    payload = payload.slice(match[0].length)
  }
  const clean = payload.replace(/\s+/g, '')
  const decoded = decodeStrictBase64(clean, MAX_CLIPBOARD_IMAGE_BYTES, 'Clipboard image exceeds 4 MiB limit')
  if (!decoded.ok) return decoded
  const bytes = decoded.value
  if (bytes.byteLength < PNG_MAGIC.length) {
    return { ok: false, status: 400, message: 'Invalid PNG image header' }
  }
  for (let i = 0; i < PNG_MAGIC.length; i += 1) {
    if (bytes[i] !== PNG_MAGIC[i]) {
      return { ok: false, status: 400, message: 'Invalid PNG magic bytes' }
    }
  }
  return { ok: true, value: bytes }
}

const WINDOWS_RESERVED_NAMES = new Set([
  'CON', 'PRN', 'AUX', 'NUL',
  'COM1', 'COM2', 'COM3', 'COM4', 'COM5', 'COM6', 'COM7', 'COM8', 'COM9',
  'LPT1', 'LPT2', 'LPT3', 'LPT4', 'LPT5', 'LPT6', 'LPT7', 'LPT8', 'LPT9',
])

export function sanitizeExportFilename(rawFilename: unknown): string {
  const input = typeof rawFilename === 'string' ? rawFilename : ''
  const afterSlash = input.slice(Math.max(input.lastIndexOf('/'), input.lastIndexOf('\\')) + 1)
  const noControl = stripControlChars(afterSlash)
  const safeChars = noControl.replace(/[<>:"/\\|?*]/g, '_').trim().replace(/^\.+|\.+$/g, '').trim()
  if (!safeChars || safeChars === '.' || safeChars === '..') return 'export'

  const dotIdx = safeChars.lastIndexOf('.')
  let stem = dotIdx > 0 ? safeChars.slice(0, dotIdx) : safeChars
  let ext = dotIdx > 0 ? safeChars.slice(dotIdx) : ''
  if (ext.length > 32) {
    stem = safeChars
    ext = ''
  }
  if (WINDOWS_RESERVED_NAMES.has(stem.toUpperCase())) {
    stem = `_${stem}`
  }
  const maxStem = Math.max(1, MAX_EXPORT_FILENAME_LEN - ext.length)
  if (stem.length > maxStem) {
    stem = stem.slice(0, maxStem)
  }
  const combined = `${stem}${ext}`.replace(/^\.+|\.+$/g, '').trim()
  return combined || 'export'
}

export function validateAndDecodeExportBase64(raw: unknown): ValidationResult<Uint8Array> {
  if (typeof raw !== 'string' || !raw.trim()) {
    return { ok: false, status: 400, message: '`bytesBase64` must be a non-empty base64 string' }
  }
  const clean = raw.trim().replace(/\s+/g, '')
  return decodeStrictBase64(clean, MAX_EXPORT_BASE64_BYTES, 'Export payload exceeds 16 MiB base64 limit')
}
