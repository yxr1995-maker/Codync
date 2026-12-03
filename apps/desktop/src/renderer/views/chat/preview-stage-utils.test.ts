import assert from 'node:assert/strict'
import { test } from 'node:test'
import {
  boundsOfAnchor,
  clampZoom,
  clientRectsToPageAnchor,
  computeCropGeometry,
  computeFitScale,
  extractNearbyContext,
  findSubstringRanges,
  isSafePreviewHref,
  mergeLineRectsPt,
} from './preview-stage-utils.ts'

test('isSafePreviewHref allows http(s), mailto, and #fragments but blocks scripts and local files', () => {
  assert.equal(isSafePreviewHref('https://codync.dev/docs'), true)
  assert.equal(isSafePreviewHref('http://localhost:3000'), true)
  assert.equal(isSafePreviewHref('mailto:team@example.com'), true)
  assert.equal(isSafePreviewHref('#section-2'), true)
  assert.equal(isSafePreviewHref('javascript:alert(1)'), false)
  assert.equal(isSafePreviewHref('file:///etc/passwd'), false)
  assert.equal(isSafePreviewHref('data:text/html,<script>'), false)
  assert.equal(isSafePreviewHref('relative/path.html'), false)
  assert.equal(isSafePreviewHref('   '), false)
})

test('clampZoom and computeFitScale stay within supported bounds', () => {
  assert.equal(clampZoom(0.1), 0.4)
  assert.equal(clampZoom(5), 2.5)
  assert.equal(clampZoom(Number.NaN), 1)
  assert.equal(clampZoom(1.234), 1.23)
  assert.equal(computeFitScale(826, 794, 32), 1)
  assert.equal(computeFitScale(50, 1000, 32), 0.4)
})

test('computeCropGeometry clamps edge selections inside page and canvas bounds', () => {
  const geo = computeCropGeometry(
    { x: 2, y: 4, width: 120, height: 14 },
    { width: 612, height: 792 },
    { width: 1224, height: 1584 },
    18,
  )
  assert.equal(geo.cropPt.x, 0)
  assert.equal(geo.cropPt.y, 0)
  assert.ok(geo.sourcePx.x >= 0)
  assert.ok(geo.sourcePx.y >= 0)
  assert.ok(geo.sourcePx.x + geo.sourcePx.width <= 1224)
  assert.ok(geo.sourcePx.y + geo.sourcePx.height <= 1584)
  assert.ok(geo.badgeCenterPx.x >= 12 && geo.badgeCenterPx.x <= geo.sourcePx.width - 14)
  assert.ok(geo.badgeCenterPx.y >= 0 && geo.badgeCenterPx.y <= geo.sourcePx.height)
})

test('mergeLineRectsPt merges adjacent same-line spans and keeps distinct lines separate', () => {
  const merged = mergeLineRectsPt([
    { x: 50, y: 100, width: 40, height: 12 },
    { x: 92, y: 101, width: 30, height: 12 },
    { x: 50, y: 120, width: 80, height: 12 },
    { x: 10, y: 10, width: 0.2, height: 12 },
  ])
  assert.equal(merged.length, 2)
  assert.equal(merged[0].x, 50)
  assert.equal(merged[0].width, 72)
  assert.equal(merged[1].y, 120)
})

test('clientRectsToPageAnchor converts DOM client rects into pt anchor and boundsOfAnchor', () => {
  const anchor = clientRectsToPageAnchor({
    page: 3,
    pagePt: { width: 600, height: 800 },
    pageRectPx: { left: 100, top: 200, width: 1200, height: 1600 },
    clientRects: [
      { left: 200, top: 400, width: 200, height: 24 },
      { left: 200, top: 440, width: 300, height: 24 },
    ],
    selectedText: '  Total   revenue  ',
    nearbyText: 'Q4 Total revenue grew 18%',
  })
  assert.ok(anchor)
  assert.equal(anchor.page, 3)
  assert.equal(anchor.selectedText, 'Total revenue')
  assert.equal(anchor.selectionRectsPt?.length, 2)
  assert.deepEqual(anchor.selectionRectsPt?.[0], { x: 50, y: 100, width: 100, height: 12 })
  const bounds = boundsOfAnchor(anchor)
  assert.deepEqual(bounds, { x: 50, y: 100, width: 150, height: 32 })
})

test('findSubstringRanges and extractNearbyContext locate case-insensitive matches', () => {
  const hits = findSubstringRanges('Alpha beta ALPHA', 'alpha')
  assert.deepEqual(hits, [
    { start: 0, end: 5 },
    { start: 11, end: 16 },
  ])
  const ctx = extractNearbyContext('Prefix text around Total Revenue in Q4 report suffix text.', 'Total Revenue', 40)
  assert.ok(ctx.includes('Total Revenue'))
})
