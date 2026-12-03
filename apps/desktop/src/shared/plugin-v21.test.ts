import assert from 'node:assert/strict'
import { describe, it } from 'node:test'
import {
  GESTURE_TOKEN_TTL_MS,
  GestureTokenGate,
  MAX_CLIPBOARD_IMAGE_BYTES,
  MAX_CLIPBOARD_TEXT_BYTES,
  MAX_EXPORT_BASE64_BYTES,
  sanitizeContextMenuItems,
  sanitizeContextMenuPoint,
  sanitizeExportFilename,
  validateAndDecodeExportBase64,
  validateAndDecodePngBase64,
  validateClipboardText,
} from './plugin-v21.ts'

const VALID_PNG_BYTES = Uint8Array.from([
  0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a,
  0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
])
const VALID_PNG_BASE64 = Buffer.from(VALID_PNG_BYTES).toString('base64')

describe('GestureTokenGate', () => {
  it('enforces gesture kind, TTL, and single-use replay', () => {
    const gate = new GestureTokenGate()
    const now = 1_000_000

    assert.equal(gate.consumeContextMenuGesture(null, now).ok, false)
    assert.equal(gate.consumeContextMenuGesture({ kind: 'click', token: 'tok-1', issuedAt: now }, now).ok, false)
    assert.equal(
      gate.consumeContextMenuGesture({ kind: 'contextmenu', token: 'tok-old', issuedAt: now - GESTURE_TOKEN_TTL_MS - 1 }, now).ok,
      false,
    )

    const ok1 = gate.consumeContextMenuGesture({ kind: 'contextmenu', token: 'tok-ctx-1', issuedAt: now - 200 }, now)
    assert.equal(ok1.ok, true)

    // Replay same token fails
    const replay = gate.consumeContextMenuGesture({ kind: 'contextmenu', token: 'tok-ctx-1', issuedAt: now - 100 }, now)
    assert.equal(replay.ok, false)

    // Interaction gesture accepts pointerup/click/keydown, rejects contextmenu
    assert.equal(gate.consumeInteractionGesture({ kind: 'pointerup', token: 'tok-int-1', issuedAt: now }, now).ok, true)
    assert.equal(gate.consumeInteractionGesture({ kind: 'click', token: 'tok-int-2', issuedAt: now }, now).ok, true)
    assert.equal(gate.consumeInteractionGesture({ kind: 'keydown', token: 'tok-int-3', issuedAt: now }, now).ok, true)
  })
})

describe('sanitizeContextMenuItems & sanitizeContextMenuPoint', () => {
  it('allows valid items up to 2 levels and strips unsafe keys / control chars', () => {
    const res = sanitizeContextMenuItems([
      { id: 'copy', label: 'Copy\x00 text', role: 'quit', click: 'hack', submenu: [{ id: 'sub1', label: 'Sub item' }] },
      { type: 'separator' },
      { id: 'chk', type: 'checkbox', label: 'Toggle', checked: true, enabled: false },
    ])
    assert.equal(res.ok, true)
    if (res.ok) {
      assert.equal(res.value[0]?.type, 'normal')
      if (res.value[0]?.type === 'normal') {
        assert.equal(res.value[0].label, 'Copy text')
        assert.equal('role' in res.value[0], false)
        assert.equal(res.value[0].submenu?.[0]?.type, 'normal')
      }
      assert.equal(res.value[1]?.type, 'separator')
      assert.equal(res.value[2]?.type, 'checkbox')
    }
  })

  it('rejects empty, >32 items, or depth > 2', () => {
    assert.equal(sanitizeContextMenuItems([]).ok, false)
    const tooMany = Array.from({ length: 33 }, (_, i) => ({ id: `i${i}`, label: `Item ${i}` }))
    assert.equal(sanitizeContextMenuItems(tooMany).ok, false)
    const tooDeep = [{ id: 'a', label: 'A', submenu: [{ id: 'b', label: 'B', submenu: [{ id: 'c', label: 'C' }] }] }]
    assert.equal(sanitizeContextMenuItems(tooDeep).ok, false)
  })

  it('adjusts iframe-relative points by frame bounds and rejects invalid values', () => {
    assert.deepEqual(sanitizeContextMenuPoint(undefined), { ok: true, value: null })
    assert.deepEqual(
      sanitizeContextMenuPoint({ x: 10.4, y: 20.6 }, { left: 100, top: 200, width: 300, height: 400 }),
      { ok: true, value: { x: 110, y: 221 } },
    )
    assert.equal(sanitizeContextMenuPoint({ x: '10', y: 20 }).ok, false)
  })
})

describe('clipboard & attachment export validators', () => {
  it('enforces 256 KiB clipboard text limit', () => {
    assert.equal(validateClipboardText('hello').ok, true)
    assert.equal(validateClipboardText(123).ok, false)
    const tooBig = validateClipboardText('a'.repeat(MAX_CLIPBOARD_TEXT_BYTES + 1))
    assert.equal(tooBig.ok, false)
    if (!tooBig.ok) assert.equal(tooBig.status, 413)
  })

  it('enforces PNG magic bytes and 4 MiB image limit', () => {
    assert.equal(validateAndDecodePngBase64(VALID_PNG_BASE64).ok, true)
    assert.equal(validateAndDecodePngBase64(`data:image/png;base64,${VALID_PNG_BASE64}`).ok, true)
    assert.equal(validateAndDecodePngBase64(Buffer.from('<html>bad</html>').toString('base64')).ok, false)
    assert.equal(validateAndDecodePngBase64('data:image/svg+xml;base64,AAAA').ok, false)

    const oversizedB64 = Buffer.alloc(MAX_CLIPBOARD_IMAGE_BYTES + 16, 0x41).toString('base64')
    const tooBig = validateAndDecodePngBase64(oversizedB64)
    assert.equal(tooBig.ok, false)
    if (!tooBig.ok) assert.equal(tooBig.status, 413)
  })

  it('sanitizes export filenames and enforces 16 MiB base64 limit', () => {
    assert.equal(sanitizeExportFilename('../../etc/passwd\x00.txt'), 'passwd.txt')
    assert.equal(sanitizeExportFilename('C:\\Windows\\CON.txt'), '_CON.txt')
    assert.equal(sanitizeExportFilename('...'), 'export')
    assert.equal(sanitizeExportFilename(null), 'export')
    const longName = sanitizeExportFilename(`${'a'.repeat(240)}.json`)
    assert.equal(longName.endsWith('.json'), true)
    assert.equal(longName.length <= 180, true)

    assert.equal(validateAndDecodeExportBase64(Buffer.from('hello').toString('base64')).ok, true)
    const huge = Buffer.alloc(MAX_EXPORT_BASE64_BYTES + 16, 0x42).toString('base64')
    const res = validateAndDecodeExportBase64(huge)
    assert.equal(res.ok, false)
    if (!res.ok) assert.equal(res.status, 413)
  })
})
