import assert from 'node:assert/strict'
import { test } from 'node:test'
import { resolveRestoredScrollTop, selectScrollAnchor } from './scroll-restore.ts'

test('selectScrollAnchor picks the first message near the top of the viewport and tracks its offset', () => {
  const anchor = selectScrollAnchor(100, 600, [
    { id: 'e1', top: 10 },
    { id: 'e2', top: 140 },
    { id: 'e3', top: 280 },
  ])
  assert.deepEqual(anchor, { anchorId: 'e2', anchorOffset: 40 })
})

test('resolveRestoredScrollTop preserves anchored reading position even after layout reflow', () => {
  // User scrolled up to message e2 (40px below viewport top), panel closed and widened conversation
  // causing e2 to shift from current top 210 to desired offset 40.
  const nextTop = resolveRestoredScrollTop({
    saved: { following: false, scrollTop: 320, anchorId: 'e2', anchorOffset: 40 },
    scrollTop: 500,
    scrollHeight: 1600,
    clientHeight: 600,
    viewportTop: 100,
    anchorCurrentTop: 210,
  })
  // delta = (210 - 100) - 40 = 70 -> 500 + 70 = 570
  assert.equal(nextTop, 570)

  // Missing anchor falls back cleanly to clamped saved scrollTop.
  const fallbackTop = resolveRestoredScrollTop({
    saved: { following: false, scrollTop: 320, anchorId: 'missing', anchorOffset: 40 },
    scrollTop: 0,
    scrollHeight: 800,
    clientHeight: 600,
    viewportTop: 100,
    anchorCurrentTop: null,
  })
  assert.equal(fallbackTop, 200)
})
