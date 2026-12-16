import assert from 'node:assert/strict'
import { test } from 'node:test'
import {
  collectGalleryItems,
  DEFAULT_GALLERY_CACHE_MAX_BYTES,
  DEFAULT_GALLERY_CACHE_MAX_ITEMS,
  GalleryCacheLru,
  shouldYieldGalleryArrowKey,
  stepGalleryIndex,
} from './gallery-items.ts'

test('collectGalleryItems aggregates, deduplicates, and stably sorts newest first', () => {
  const items = collectGalleryItems({
    botId: 'bot-1',
    verifiedFiles: [
      { relativePath: 'docs/spec.pdf', name: 'spec.pdf', kind: 'pdf', size: 1200, page: 3, createdAt: 100 },
      { relativePath: 'docs/spec.pdf', name: 'spec.pdf', kind: 'pdf', size: 1200, page: 3, createdAt: 100 },
    ],
    attachments: [
      { id: 'att-1', name: 'data.xlsx', size: 4096, createdAt: 200 },
      { id: 'att-1', name: 'data.xlsx', size: 4096, createdAt: 150 },
    ],
    files: [
      { id: 'sf-1', name: 'report.docx', size: 2048, sha256: 'abc123', createdAt: 300 },
      { id: 'sf-2', name: 'report-copy.docx', size: 2048, sha256: 'abc123', createdAt: 250 },
    ],
    visuals: [
      { id: 'vis-1', title: 'Sales Chart', kind: 'html', html: '<div>chart</div>', createdAt: 300 },
    ],
  })

  assert.equal(items.length, 4)
  // At createdAt=300, visual comes before sharedFile stably.
  assert.deepEqual(
    items.map((item) => item.key),
    ['visual:vis-1', 'shared:abc123', 'attachment:att-1', 'verified:docs/spec.pdf'],
  )
  assert.equal(items[1]!.name, 'report.docx')
  assert.equal(items[2]!.kind, 'sheet')
  assert.equal(items[3]!.page, 3)
})

test('stepGalleryIndex respects clamped boundaries and optional wrapping', () => {
  assert.equal(stepGalleryIndex(0, 'ArrowLeft', 0), -1)
  assert.equal(stepGalleryIndex(0, 'ArrowLeft', 4), 0)
  assert.equal(stepGalleryIndex(3, 'ArrowRight', 4), 3)
  assert.equal(stepGalleryIndex(1, 'ArrowRight', 4), 2)
  assert.equal(stepGalleryIndex(2, 'ArrowLeft', 4), 1)

  assert.equal(stepGalleryIndex(0, 'ArrowLeft', 4, true), 3)
  assert.equal(stepGalleryIndex(3, 'ArrowRight', 4, true), 0)
})

test('shouldYieldGalleryArrowKey yields for text selection, editable focus, horizontal scroll, and modifiers', () => {
  assert.equal(shouldYieldGalleryArrowKey({ key: 'ArrowLeft' }), false)
  assert.equal(shouldYieldGalleryArrowKey({ key: 'ArrowRight' }), false)
  assert.equal(shouldYieldGalleryArrowKey({ key: 'Enter' }), true)
  assert.equal(shouldYieldGalleryArrowKey({ key: 'ArrowLeft', shiftKey: true }), true)
  assert.equal(shouldYieldGalleryArrowKey({ key: 'ArrowLeft', selectionText: 'selected' }), true)
  assert.equal(shouldYieldGalleryArrowKey({ key: 'ArrowRight', activeElement: { tagName: 'INPUT' } }), true)
  assert.equal(shouldYieldGalleryArrowKey({ key: 'ArrowRight', activeElement: { tagName: 'TEXTAREA' } }), true)
  assert.equal(shouldYieldGalleryArrowKey({ key: 'ArrowRight', activeElement: { tagName: 'SELECT' } }), true)
  assert.equal(shouldYieldGalleryArrowKey({ key: 'ArrowLeft', activeElement: { tagName: 'DIV', isContentEditable: true } }), true)
  assert.equal(shouldYieldGalleryArrowKey({ key: 'ArrowLeft', activeElement: { tagName: 'DIV', contentEditable: 'true' } }), true)
  assert.equal(
    shouldYieldGalleryArrowKey({
      key: 'ArrowRight',
      horizontalScrollContainer: { scrollWidth: 1200, clientWidth: 800 },
    }),
    true,
  )
  assert.equal(
    shouldYieldGalleryArrowKey({
      key: 'ArrowRight',
      horizontalScrollContainer: { scrollWidth: 800, clientWidth: 800 },
    }),
    false,
  )
})

test('GalleryCacheLru evicts beyond 8 files and refreshes order on hit', () => {
  const cache = new GalleryCacheLru<string>()
  assert.equal(cache.maxItems, DEFAULT_GALLERY_CACHE_MAX_ITEMS)
  assert.equal(cache.maxBytes, DEFAULT_GALLERY_CACHE_MAX_BYTES)

  for (let i = 0; i < 8; i += 1) {
    assert.equal(cache.set(`f${i}`, `v${i}`, 100), true)
  }
  assert.equal(cache.size, 8)
  // Hit f0 so it becomes most-recently-used; f1 is now oldest.
  assert.equal(cache.get('f0'), 'v0')

  assert.equal(cache.set('f8', 'v8', 100), true)
  assert.equal(cache.size, 8)
  assert.equal(cache.has('f0'), true)
  assert.equal(cache.has('f1'), false)
  assert.deepEqual(cache.keys(), ['f2', 'f3', 'f4', 'f5', 'f6', 'f7', 'f0', 'f8'])
})

test('GalleryCacheLru evicts oldest entries when byte budget (90 MiB) is exceeded', () => {
  const cache = new GalleryCacheLru<Uint8Array>()
  const mib35 = 35 * 1024 * 1024

  assert.equal(cache.set('a', new Uint8Array(1), mib35), true)
  assert.equal(cache.set('b', new Uint8Array(1), mib35), true)
  assert.equal(cache.bytes, 70 * 1024 * 1024)

  // Refresh 'a' so 'b' is oldest, then insert 35 MiB 'c' -> total 105 MiB > 90 MiB -> 'b' evicted.
  assert.ok(cache.get('a'))
  assert.equal(cache.set('c', new Uint8Array(1), mib35), true)
  assert.equal(cache.has('b'), false)
  assert.equal(cache.has('a'), true)
  assert.equal(cache.has('c'), true)
  assert.equal(cache.bytes, 70 * 1024 * 1024)

  // Item larger than maxBytes (90 MiB) is rejected without corrupting existing entries.
  assert.equal(cache.set('huge', new Uint8Array(1), 91 * 1024 * 1024), false)
  assert.equal(cache.has('huge'), false)
  assert.equal(cache.size, 2)
})
