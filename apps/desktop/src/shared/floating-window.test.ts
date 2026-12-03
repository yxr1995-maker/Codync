import assert from 'node:assert/strict'
import { test } from 'node:test'
import { clampGeometry, defaultGeometry, FLOAT_MIN_HEIGHT, FLOAT_MIN_WIDTH, moveGeometry, resizeGeometry } from './floating-window.ts'

const viewport = { width: 900, height: 600 }

test('a dragged floating window stays inside the visible viewport', () => {
  const box = defaultGeometry(viewport)
  const far = clampGeometry(moveGeometry(box, { x: 0, y: 0 }, { x: 10_000, y: 10_000 }), viewport)
  assert.equal(far.x + far.width, viewport.width - 12)
  assert.equal(far.y + far.height, viewport.height - 12)
  const near = clampGeometry(moveGeometry(box, { x: 0, y: 0 }, { x: -10_000, y: -10_000 }), viewport)
  assert.deepEqual([near.x, near.y], [12, 12])
})

test('resize has minimum dimensions and never pushes the window off-screen', () => {
  const box = defaultGeometry(viewport)
  const tiny = resizeGeometry(box, { x: 0, y: 0 }, { x: -10_000, y: -10_000 }, viewport)
  assert.equal(tiny.width, FLOAT_MIN_WIDTH)
  assert.equal(tiny.height, FLOAT_MIN_HEIGHT)
  const big = clampGeometry(resizeGeometry(box, { x: 0, y: 0 }, { x: 10_000, y: 10_000 }, viewport), viewport)
  assert.ok(big.x + big.width <= viewport.width - 12)
  assert.ok(big.y + big.height <= viewport.height - 12)
})

test('a floating window starts near the top right with the documented size', () => {
  const box = defaultGeometry({ width: 1600, height: 1000 })
  assert.deepEqual([box.width, box.height], [380, 480])
  assert.equal(box.x + box.width, 1600 - 48)
  assert.equal(box.y, 64)
})
