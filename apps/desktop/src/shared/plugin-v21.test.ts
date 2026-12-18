import assert from 'node:assert/strict'
import { describe, it } from 'node:test'
import {
  classifyChromiumBeforeInputEvent,
  classifyChromiumInputEvent,
  GESTURE_TOKEN_TTL_MS,
  NATIVE_GESTURE_TTL_MS,
  NativeGestureLedger,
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

describe('NativeGestureLedger', () => {
  it('rejects forged client timestamps and tokens with 403 when Main has no native gesture', () => {
    const ledger = new NativeGestureLedger()
    const now = 1_000_000
    assert.equal(NATIVE_GESTURE_TTL_MS, 2000)
    assert.equal(GESTURE_TOKEN_TTL_MS, 2000)

    const forgedClientPayloads = [
      null,
      { kind: 'contextmenu', token: 'forged-fresh-tok', issuedAt: now },
      { kind: 'click', token: 'forged-click-tok', issuedAt: now },
      { kind: 'pointerup', trusted: true, capturedAt: now },
    ]
    for (const payload of forgedClientPayloads) {
      const ctxRes = ledger.consumeContextMenu(101, payload, now)
      assert.equal(ctxRes.ok, false)
      if (!ctxRes.ok) assert.equal(ctxRes.status, 403)

      const actRes = ledger.consumeActivation(101, payload, now)
      assert.equal(actRes.ok, false)
      if (!actRes.ok) assert.equal(actRes.status, 403)
    }
  })

  it('allows single consumption within 2000ms, blocks replay with 403, and expires past 2000ms', () => {
    const ledger = new NativeGestureLedger()
    const base = 2_000_000

    const rec = ledger.record(42, 'contextmenu', 'input-event:mouseDown', base)
    assert.ok(rec)
    assert.equal(rec.remaining, 1)

    // Different webContents.id cannot borrow the gesture
    const wrongWc = ledger.consumeContextMenu(99, { kind: 'contextmenu', issuedAt: base }, base + 50)
    assert.equal(wrongWc.ok, false)
    if (!wrongWc.ok) assert.equal(wrongWc.status, 403)

    // Single consumption within <= 2000ms succeeds even without client token
    const ok1 = ledger.consumeContextMenu(42, undefined, base + NATIVE_GESTURE_TTL_MS)
    assert.equal(ok1.ok, true)

    // Second replay (even with freshly forged client timestamp/token) returns 403
    const replay = ledger.consumeContextMenu(
      42,
      { kind: 'contextmenu', token: 'forged-replay', issuedAt: base + NATIVE_GESTURE_TTL_MS },
      base + NATIVE_GESTURE_TTL_MS,
    )
    assert.equal(replay.ok, false)
    if (!replay.ok) assert.equal(replay.status, 403)

    // Fresh native activation expires strictly after 2000ms -> 403
    ledger.record(42, 'activation', 'before-input-event:keyDown', base)
    const expired = ledger.consumeActivation(
      42,
      { kind: 'click', token: 'forged-fresh', issuedAt: base + NATIVE_GESTURE_TTL_MS + 1 },
      base + NATIVE_GESTURE_TTL_MS + 1,
    )
    assert.equal(expired.ok, false)
    if (!expired.ok) assert.equal(expired.status, 403)

    // Recording twice before consume keeps remaining = 1 (never accumulates credits)
    ledger.record(42, 'activation', 'input-event:mouseDown', base)
    ledger.record(42, 'activation', 'input-event:mouseUp', base + 10)
    assert.equal(ledger.consumeActivation(42, undefined, base + 20).ok, true)
    const second = ledger.consumeActivation(42, undefined, base + 25)
    assert.equal(second.ok, false)
    if (!second.ok) assert.equal(second.status, 403)

    // Destroying webContents clears unconsumed entries
    ledger.record(42, 'contextmenu', 'context-menu', base + 100)
    ledger.clearWebContents(42)
    const afterClear = ledger.consumeContextMenu(42, undefined, base + 110)
    assert.equal(afterClear.ok, false)
    if (!afterClear.ok) assert.equal(afterClear.status, 403)
  })

  it('classifies Chromium input-event and before-input-event streams accurately', () => {
    assert.deepEqual(classifyChromiumInputEvent({ type: 'mouseMove' }), [])
    assert.deepEqual(classifyChromiumInputEvent({ type: 'mouseWheel' }), [])
    assert.deepEqual(classifyChromiumInputEvent({ type: 'mouseUp', button: 'left' }), ['activation'])
    assert.deepEqual(classifyChromiumInputEvent({ type: 'mouseDown', button: 'right' }), ['contextmenu', 'activation'])
    assert.deepEqual(
      classifyChromiumInputEvent({ type: 'mouseDown', button: 'left', modifiers: ['control'] }),
      ['contextmenu', 'activation'],
    )
    assert.deepEqual(classifyChromiumInputEvent({ type: 'keyDown', modifiers: ['isautorepeat'] }), [])

    assert.deepEqual(classifyChromiumBeforeInputEvent({ type: 'keyDown', key: 'c' }), ['activation'])
    assert.deepEqual(classifyChromiumBeforeInputEvent({ type: 'keyDown', key: 'ContextMenu' }), ['contextmenu', 'activation'])
    assert.deepEqual(classifyChromiumBeforeInputEvent({ type: 'keyDown', key: 'F10', shift: true }), ['contextmenu', 'activation'])
    assert.deepEqual(classifyChromiumBeforeInputEvent({ type: 'keyDown', key: 'F10', shift: false }), ['activation'])
    assert.deepEqual(classifyChromiumBeforeInputEvent({ type: 'keyDown', key: 'a', isAutoRepeat: true }), [])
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
