import assert from 'node:assert/strict'
import { test } from 'node:test'
import {
  denormalizePtRectsToPx,
  extractNearbyText,
  mergeLineRects,
  normalizeClientRectsToPt,
  type SelectionAnchorPt,
} from './selection-rects.ts'

test('mergeLineRects drops degenerate rects and merges adjacent same-line spans', () => {
  const merged = mergeLineRects([
    { left: 0, top: 0, width: 0, height: 12 },
    { left: 5, top: 5, width: 10, height: -2 },
    { left: 10, top: 20, width: 30, height: 12 },
    { left: 42, top: 21, width: 28, height: 11 },
    { left: 12, top: 38, width: 50, height: 12 },
  ])

  assert.equal(merged.length, 2)
  assert.deepEqual(merged[0], { left: 10, top: 20, width: 60, height: 12 })
  assert.deepEqual(merged[1], { left: 12, top: 38, width: 50, height: 12 })
})

test('mergeLineRects keeps tightly spaced separate lines distinct', () => {
  const merged = mergeLineRects([
    { left: 10, top: 10, width: 80, height: 14 },
    { left: 10, top: 23, width: 80, height: 14 },
  ])
  assert.equal(merged.length, 2)
})

test('normalizeClientRectsToPt and denormalizePtRectsToPx stay invariant across zoom levels', () => {
  const pageWidthPt = 612
  const pageHeightPt = 792
  const expectedPt = { left: 72, top: 144, width: 180, height: 14 }

  const zooms = [0.75, 1.0, 1.25, 1.5] // fit-width, 100%, 125%, 150%
  const normalizedResults = zooms.map((zoom) => {
    const pageBox = {
      left: 40,
      top: 120,
      width: pageWidthPt * zoom,
      height: pageHeightPt * zoom,
    }
    const clientRect = {
      left: pageBox.left + expectedPt.left * zoom,
      top: pageBox.top + expectedPt.top * zoom,
      width: expectedPt.width * zoom,
      height: expectedPt.height * zoom,
    }
    const rectsPt = normalizeClientRectsToPt([clientRect], pageBox, pageWidthPt, pageHeightPt)
    assert.equal(rectsPt.length, 1)
    assert.ok(Math.abs(rectsPt[0]!.left - expectedPt.left) < 1e-6)
    assert.ok(Math.abs(rectsPt[0]!.top - expectedPt.top) < 1e-6)
    assert.ok(Math.abs(rectsPt[0]!.width - expectedPt.width) < 1e-6)
    assert.ok(Math.abs(rectsPt[0]!.height - expectedPt.height) < 1e-6)

    const roundTripPx = denormalizePtRectsToPx(rectsPt, pageBox, pageWidthPt, pageHeightPt)
    assert.equal(roundTripPx.length, 1)
    assert.ok(Math.abs(roundTripPx[0]!.left - clientRect.left) < 1e-6)
    assert.ok(Math.abs(roundTripPx[0]!.top - clientRect.top) < 1e-6)
    assert.ok(Math.abs(roundTripPx[0]!.width - clientRect.width) < 1e-6)
    assert.ok(Math.abs(roundTripPx[0]!.height - clientRect.height) < 1e-6)

    return rectsPt[0]!
  })

  for (let i = 1; i < normalizedResults.length; i += 1) {
    assert.ok(Math.abs(normalizedResults[i]!.left - normalizedResults[0]!.left) < 1e-6)
    assert.ok(Math.abs(normalizedResults[i]!.top - normalizedResults[0]!.top) < 1e-6)
    assert.ok(Math.abs(normalizedResults[i]!.width - normalizedResults[0]!.width) < 1e-6)
    assert.ok(Math.abs(normalizedResults[i]!.height - normalizedResults[0]!.height) < 1e-6)
  }

  const anchor: SelectionAnchorPt = {
    page: 3,
    pageWidthPt,
    pageHeightPt,
    selectionRectsPt: normalizedResults.slice(0, 1),
    selectedText: 'Payment terms',
    nearbyText: 'Section 4 Payment terms within 30 days.',
  }
  assert.equal(anchor.page, 3)
})

test('extractNearbyText enforces <= 512 B UTF-8 boundary without splitting multi-byte chars', () => {
  const prefix = '前'.repeat(120) // 360 bytes
  const target = '核心条款ABC'
  const suffix = '🚀'.repeat(80) // 320 bytes (4-byte surrogate pairs)
  const full = `${prefix}${target}${suffix}`

  const nearby = extractNearbyText(full, target)
  const byteLen = Buffer.byteLength(nearby, 'utf8')
  assert.ok(byteLen <= 512, `expected <= 512 bytes, got ${byteLen}`)
  assert.ok(nearby.includes(target))
  // Verify valid UTF-8 round-trip (no broken surrogate pairs -> U+FFFD).
  assert.equal(Buffer.from(nearby, 'utf8').toString('utf8'), nearby)
  assert.equal(nearby.includes('\uFFFD'), false)

  const shortText = 'short context'
  assert.equal(extractNearbyText(shortText, 'context'), shortText)
  assert.equal(extractNearbyText('', 'x'), '')
  assert.equal(extractNearbyText('abcdef', 'x', 3), 'abc')
})
