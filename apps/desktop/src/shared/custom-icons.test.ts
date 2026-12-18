import assert from 'node:assert/strict'
import { test } from 'node:test'
import {
  MAX_AVATAR_UPLOAD_BYTES,
  detectSafeBitmapMime,
  encodeBytesToBase64,
  resolveUserAvatarSrc,
  safeAvatarImageSrc,
  validIcon,
  validateAvatarUploadBytes,
} from './custom-icons.ts'

const PNG_HEADER = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00])
const JPEG_HEADER = new Uint8Array([0xff, 0xd8, 0xff, 0xe0, 0x00])
const WEBP_HEADER = new Uint8Array([0x52, 0x49, 0x46, 0x46, 0x24, 0x00, 0x00, 0x00, 0x57, 0x45, 0x42, 0x50])

test('custom icons accept only bounded PNG data, never remote or active content', () => {
  assert.ok(validIcon({ dataUrl: 'data:image/png;base64,iVBORw0KGgo=', tinted: false }))
  for (const dataUrl of ['https://example.com/icon.png', 'data:image/svg+xml,<svg/>', 'data:image/png;base64,!', `data:image/png;base64,${'A'.repeat(65559)}`]) {
    assert.equal(validIcon({ dataUrl, tinted: false }), false)
  }
  assert.equal(validIcon(undefined), false)
})

test('detectSafeBitmapMime and validateAvatarUploadBytes accept PNG/JPEG/WebP and block SVG/HTML/spoofing', () => {
  assert.equal(detectSafeBitmapMime(PNG_HEADER), 'image/png')
  assert.equal(detectSafeBitmapMime(JPEG_HEADER), 'image/jpeg')
  assert.equal(detectSafeBitmapMime(WEBP_HEADER), 'image/webp')

  assert.deepEqual(validateAvatarUploadBytes(PNG_HEADER, 'image/png'), { ok: true, mime: 'image/png' })
  assert.deepEqual(validateAvatarUploadBytes(JPEG_HEADER, 'image/jpg'), { ok: true, mime: 'image/jpeg' })
  assert.deepEqual(validateAvatarUploadBytes(WEBP_HEADER, 'image/webp'), { ok: true, mime: 'image/webp' })
  assert.deepEqual(validateAvatarUploadBytes(PNG_HEADER), { ok: true, mime: 'image/png' })

  const svg = new TextEncoder().encode('<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>')
  const html = new TextEncoder().encode('<!DOCTYPE html><script>alert(1)</script>')
  assert.equal(detectSafeBitmapMime(svg), null)
  assert.equal(detectSafeBitmapMime(html), null)
  assert.deepEqual(validateAvatarUploadBytes(svg, 'image/svg+xml'), { ok: false, error: 'Choose a PNG, JPEG, or WebP image.' })
  assert.deepEqual(validateAvatarUploadBytes(html, 'text/html'), { ok: false, error: 'Choose a PNG, JPEG, or WebP image.' })
  assert.deepEqual(validateAvatarUploadBytes(svg, 'image/png'), { ok: false, error: 'Choose a PNG, JPEG, or WebP image.' })
  assert.deepEqual(validateAvatarUploadBytes(JPEG_HEADER, 'image/png'), { ok: false, error: 'Choose a PNG, JPEG, or WebP image.' })
  assert.deepEqual(validateAvatarUploadBytes(new Uint8Array(0), 'image/png'), { ok: false, error: 'Choose an image up to 5 MiB.' })
  assert.deepEqual(validateAvatarUploadBytes(new Uint8Array(MAX_AVATAR_UPLOAD_BYTES + 1), 'image/png'), { ok: false, error: 'Choose an image up to 5 MiB.' })

  assert.equal(encodeBytesToBase64(new Uint8Array([1, 2, 3])), 'AQID')
})

test('safeAvatarImageSrc and resolveUserAvatarSrc allow only normalized PNGs or credential-free HTTPS URLs', () => {
  const pngData = 'data:image/png;base64,iVBORw0KGgo='
  assert.equal(safeAvatarImageSrc(pngData), pngData)
  assert.equal(safeAvatarImageSrc('https://cdn.example.com/u.png'), 'https://cdn.example.com/u.png')
  for (const unsafe of [
    null,
    undefined,
    '',
    '   ',
    'http://cdn.example.com/u.png',
    'https://user:pass@cdn.example.com/u.png',
    'javascript:alert(1)',
    'file:///etc/passwd',
    'blob:https://example.com/123',
    'data:image/svg+xml;base64,PHN2Zy8+',
    'data:text/html,<script>alert(1)</script>',
  ]) {
    assert.equal(safeAvatarImageSrc(unsafe), null, `should reject ${String(unsafe)}`)
  }

  assert.equal(resolveUserAvatarSrc({ dataUrl: pngData, tinted: false }, 'https://cdn.example.com/u.png'), pngData)
  assert.equal(resolveUserAvatarSrc({ dataUrl: 'data:image/svg+xml,<svg/>', tinted: false }, 'https://cdn.example.com/u.png'), 'https://cdn.example.com/u.png')
  assert.equal(resolveUserAvatarSrc(undefined, 'javascript:alert(1)'), null)
  assert.equal(validIcon({ dataUrl: 'DATA:image/png;base64,iVBORw0KGgo=', tinted: false }), false)
  assert.equal(safeAvatarImageSrc('DATA:image/png;base64,iVBORw0KGgo='), null)
})
