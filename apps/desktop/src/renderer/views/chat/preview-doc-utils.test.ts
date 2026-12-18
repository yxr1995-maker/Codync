import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { PreviewAnnotation } from '../../../shared/preview-annotations.ts'
import {
  COMMENT_EDITOR_HEIGHT,
  COMMENT_EDITOR_WIDTH,
  anchorViewportRectFromPt,
  computeCommentEditorPosition,
  computeLazyThumbnailPages,
  extractDocxPageSummaryLines,
  isPreviewEscapeEvent,
  isPreviewSubmitShortcutEvent,
  upsertPreviewAnnotation,
} from './preview-doc-utils.ts'

test('294x208 comment editor places below selection when room allows and flips above near bottom edge', () => {
  assert.equal(COMMENT_EDITOR_WIDTH, 294)
  assert.equal(COMMENT_EDITOR_HEIGHT, 208)
  const container = { left: 100, top: 80, right: 720, bottom: 780 }

  const below = computeCommentEditorPosition({
    anchorRect: { left: 180, top: 160, right: 420, bottom: 196 },
    containerRect: container,
  })
  assert.equal(below.width, 294)
  assert.equal(below.height, 208)
  assert.equal(below.placement, 'below')
  assert.equal(below.top, 196 - 80 + 8)
  assert.equal(below.left, 180 - 100)

  const flipped = computeCommentEditorPosition({
    anchorRect: { left: 520, top: 620, right: 680, bottom: 660 },
    containerRect: container,
  })
  assert.equal(flipped.placement, 'above')
  assert.equal(flipped.top, 620 - 80 - 8 - 208)
  assert.ok(flipped.left <= (720 - 100) - 294 - 12)
})

test('anchorViewportRectFromPt scales accurately across zoom factors', () => {
  const pagePt = { width: 612, height: 792 }
  const rectsPt = [
    { x: 72, y: 144, width: 180, height: 14 },
    { x: 72, y: 162, width: 120, height: 14 },
  ]
  const at100 = anchorViewportRectFromPt({
    rectsPt,
    pagePt,
    pageRectPx: { left: 50, top: 100, width: 612, height: 792 },
  })
  const at150 = anchorViewportRectFromPt({
    rectsPt,
    pagePt,
    pageRectPx: { left: 50, top: 100, width: 612 * 1.5, height: 792 * 1.5 },
  })
  assert.ok(at100 && at150)
  assert.ok(Math.abs((at150.left - 50) - (at100.left - 50) * 1.5) < 0.01)
  assert.ok(Math.abs((at150.top - 100) - (at100.top - 100) * 1.5) < 0.01)
  assert.ok(Math.abs((at150.bottom - at150.top) - (at100.bottom - at100.top) * 1.5) < 0.01)
})

test('computeLazyThumbnailPages limits rendering to visible window plus overscan', () => {
  assert.deepEqual(computeLazyThumbnailPages(120, [1], 2), [1, 2, 3])
  assert.deepEqual(computeLazyThumbnailPages(120, [48, 49], 1), [47, 48, 49, 50])
  assert.deepEqual(computeLazyThumbnailPages(0, [1], 2), [])
})

test('extractDocxPageSummaryLines trims whitespace and truncates long lines cleanly', () => {
  const lines = extractDocxPageSummaryLines('  First   Heading  \n\n' + 'x'.repeat(60) + '\nThird line')
  assert.equal(lines.length, 3)
  assert.equal(lines[0], 'First Heading')
  assert.equal(lines[1]?.length, 48)
  assert.ok(lines[1]?.endsWith('…'))
  assert.equal(lines[2], 'Third line')
})

test('IME composition protects Esc and Cmd/Ctrl+Enter shortcuts', () => {
  assert.equal(isPreviewEscapeEvent({ key: 'Escape', isComposing: false }), true)
  assert.equal(isPreviewEscapeEvent({ key: 'Escape', isComposing: true }), false)
  assert.equal(isPreviewEscapeEvent({ key: 'Escape', keyCode: 229 }), false)
  assert.equal(isPreviewSubmitShortcutEvent({ key: 'Enter', metaKey: true, isComposing: false }), true)
  assert.equal(isPreviewSubmitShortcutEvent({ key: 'Enter', ctrlKey: true, isComposing: false }), true)
  assert.equal(isPreviewSubmitShortcutEvent({ key: 'Enter', metaKey: true, isComposing: true }), false)
  assert.equal(isPreviewSubmitShortcutEvent({ key: 'Enter', ctrlKey: true, keyCode: 229 }), false)
})

test('upsertPreviewAnnotation edits existing annotation in place and preserves order', () => {
  const base: PreviewAnnotation = {
    id: 'n1',
    fileId: 'contract.pdf',
    fileName: 'contract.pdf',
    relativePath: 'contract.pdf',
    anchor: { page: 1, excerpt: 'Section 1' },
    body: 'Initial note',
  }
  const second: PreviewAnnotation = { ...base, id: 'n2', anchor: { page: 2, excerpt: 'Section 2' }, body: 'Second' }
  const list = upsertPreviewAnnotation([base], second)
  assert.equal(list.length, 2)
  const updated = upsertPreviewAnnotation(list, { ...base, body: 'Edited note' })
  assert.equal(updated.length, 2)
  assert.equal(updated[0]?.id, 'n1')
  assert.equal(updated[0]?.body, 'Edited note')
  assert.equal(updated[1]?.body, 'Second')
})
