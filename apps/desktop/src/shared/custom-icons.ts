export interface CustomIcon {
  dataUrl: string
  tinted: boolean
}

export type CustomIcons = Record<string, CustomIcon>

export const USER_ICON_TARGET = 'user'
export const MAX_AVATAR_UPLOAD_BYTES = 5 * 1024 * 1024
export const ALLOWED_AVATAR_MIME_TYPES = ['image/png', 'image/jpeg', 'image/webp'] as const
export type AllowedAvatarMimeType = (typeof ALLOWED_AVATAR_MIME_TYPES)[number]
export const AVATAR_FILE_ACCEPT = ALLOWED_AVATAR_MIME_TYPES.join(',')

const PNG_MAGIC = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a] as const

/** Only host-normalized PNGs are rendered, never URLs supplied by another device. */
export function validIcon(icon: CustomIcon | undefined): icon is CustomIcon {
  return !!icon && typeof icon.dataUrl === 'string' && icon.dataUrl.length <= 65558
    && /^data:image\/png;base64,[A-Za-z0-9+/]+={0,2}$/.test(icon.dataUrl)
}

function hasBytesAt(bytes: Uint8Array, offset: number, expected: readonly number[]): boolean {
  if (bytes.byteLength < offset + expected.length) return false
  for (let i = 0; i < expected.length; i++) {
    if (bytes[offset + i] !== expected[i]) return false
  }
  return true
}

/** Sniffs magic bytes for safe raster avatar formats (PNG, JPEG, WebP); never accepts SVG or HTML. */
export function detectSafeBitmapMime(bytes: Uint8Array): AllowedAvatarMimeType | null {
  if (hasBytesAt(bytes, 0, PNG_MAGIC)) return 'image/png'
  if (hasBytesAt(bytes, 0, [0xff, 0xd8, 0xff])) return 'image/jpeg'
  if (
    hasBytesAt(bytes, 0, [0x52, 0x49, 0x46, 0x46])
    && hasBytesAt(bytes, 8, [0x57, 0x45, 0x42, 0x50])
  ) {
    return 'image/webp'
  }
  return null
}

function normalizeDeclaredMime(declaredMime: string | undefined): string {
  const clean = declaredMime?.trim().toLowerCase() ?? ''
  return clean === 'image/jpg' ? 'image/jpeg' : clean
}

function isAllowedAvatarMime(mime: string): mime is AllowedAvatarMimeType {
  return (ALLOWED_AVATAR_MIME_TYPES as readonly string[]).includes(mime)
}

export type AvatarUploadValidation =
  | { ok: true; mime: AllowedAvatarMimeType }
  | { ok: false; error: string }

/** Validates uploaded avatar bytes and optional browser MIME type before sending to the host. */
export function validateAvatarUploadBytes(bytes: Uint8Array, declaredMime?: string): AvatarUploadValidation {
  if (!bytes.byteLength || bytes.byteLength > MAX_AVATAR_UPLOAD_BYTES) {
    return { ok: false, error: 'Choose an image up to 5 MiB.' }
  }
  const declared = normalizeDeclaredMime(declaredMime)
  if (declared && !isAllowedAvatarMime(declared)) {
    return { ok: false, error: 'Choose a PNG, JPEG, or WebP image.' }
  }
  const detected = detectSafeBitmapMime(bytes)
  if (!detected || (declared && detected !== declared)) {
    return { ok: false, error: 'Choose a PNG, JPEG, or WebP image.' }
  }
  return { ok: true, mime: detected }
}

/** Chunked base64 encoding safe up to MAX_AVATAR_UPLOAD_BYTES. */
export function encodeBytesToBase64(bytes: Uint8Array): string {
  let binary = ''
  for (let at = 0; at < bytes.length; at += 8192) {
    binary += String.fromCharCode(...bytes.subarray(at, at + 8192))
  }
  return btoa(binary)
}

/** Accepts only a host-normalized PNG data URL or an HTTPS URL without embedded credentials. */
export function safeAvatarImageSrc(src: string | null | undefined): string | null {
  if (typeof src !== 'string') return null
  const trimmed = src.trim()
  if (!trimmed) return null
  if (validIcon({ dataUrl: trimmed, tinted: false })) return trimmed
  if (trimmed.length > 2048) return null
  try {
    const parsed = new URL(trimmed)
    if (parsed.protocol !== 'https:') return null
    if (parsed.username || parsed.password) return null
    return trimmed
  } catch {
    return null
  }
}

/** Resolves the rendered user avatar URL, prioritizing the local/host custom PNG over account URL. */
export function resolveUserAvatarSrc(
  customIcon: CustomIcon | undefined,
  accountAvatarURL: string | null | undefined,
): string | null {
  if (validIcon(customIcon)) return customIcon.dataUrl
  return safeAvatarImageSrc(accountAvatarURL)
}
