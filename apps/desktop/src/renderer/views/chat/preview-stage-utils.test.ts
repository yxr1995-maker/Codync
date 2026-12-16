import assert from 'node:assert/strict'
import { test } from 'node:test'
import { readFileSync } from 'node:fs'
import {
  boundsOfAnchor,
  clampZoom,
  clientRectsToPageAnchor,
  computeCropGeometry,
  computeFitScale,
  extractNearbyContext,
  findSubstringRanges,
  isPreviewAnnotateShortcutEvent,
  isSafePreviewHref,
  isSafePreviewMediaUrl,
  mergeLineRectsPt,
  sanitizeInlineStyle,
  sanitizePreviewCssText,
  sanitizePreviewDomContainer,
  type SanitizableContainerLike,
  type SanitizableElementLike,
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
  assert.equal(clampZoom(0.1), 0.25)
  assert.equal(clampZoom(5), 2.5)
  assert.equal(clampZoom(Number.NaN), 1)
  assert.equal(clampZoom(1.234), 1.23)
  assert.equal(computeFitScale(826, 794, 32), 1)
  assert.equal(computeFitScale(50, 1000, 32), 0.25)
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

function makeMockElement(
  tagName: string,
  attrs: Record<string, string> = {},
  textContent: string | null = null,
): SanitizableElementLike & { removed: boolean } {
  const map = new Map(Object.entries(attrs))
  return {
    tagName,
    textContent,
    removed: false,
    get attributes() {
      return [...map.entries()].map(([name, value]) => ({ name, value }))
    },
    getAttribute(name: string) {
      return map.get(name) ?? null
    },
    setAttribute(name: string, value: string) {
      map.set(name, value)
    },
    removeAttribute(name: string) {
      map.delete(name)
    },
    remove() {
      this.removed = true
    },
  }
}

test('sanitizePreviewDomContainer strips remote images, @import, remote @font-face, and unsafe inline styles while preserving data: images and https: links', () => {
  const trackingImg = makeMockElement('IMG', { src: 'https://evil.com/t.png', onclick: 'evil()' })
  const embeddedImg = makeMockElement('IMG', { src: 'data:image/png;base64,iVBORw0KGgo=' })
  const bgDiv = makeMockElement('DIV', { style: 'background:url(//evil.com/bg.png); color: red', background: 'https://evil.com/b.jpg' })
  const onlyEvilStyleDiv = makeMockElement('DIV', { style: 'background-image: url("https://evil.com/px.gif")' })
  const safeLink = makeMockElement('A', { href: 'https://codync.dev/docs' })
  const badLink = makeMockElement('A', { href: 'javascript:alert(1)', target: '_blank' })
  const svgUse = makeMockElement('USE', { 'xlink:href': 'https://evil.com/s.svg#icon' })
  const linkTag = makeMockElement('LINK', { rel: 'stylesheet', href: 'https://evil.com/s.css' })
  const styleTag = makeMockElement(
    'STYLE',
    {},
    '@import url("https://evil.com/a.css"); @font-face { font-family: Evil; src: url("https://evil.com/f.woff2"); } p { color: #222; background: url(https://evil.com/bg.png); }',
  )

  const all = [trackingImg, embeddedImg, bgDiv, onlyEvilStyleDiv, safeLink, badLink, svgUse, linkTag, styleTag]
  const container: SanitizableContainerLike = {
    querySelectorAll(selector: string) {
      if (selector === '*') return all.filter((el) => !el.removed)
      if (selector === 'style') return all.filter((el) => !el.removed && el.tagName === 'STYLE')
      const tags = new Set(selector.split(',').map((s) => s.trim().toUpperCase()))
      return all.filter((el) => tags.has(el.tagName))
    },
  }

  sanitizePreviewDomContainer(container)

  assert.equal(linkTag.removed, true)
  assert.equal(trackingImg.getAttribute('src'), null)
  assert.equal(trackingImg.getAttribute('onclick'), null)
  assert.equal(embeddedImg.getAttribute('src'), 'data:image/png;base64,iVBORw0KGgo=')
  assert.equal(bgDiv.getAttribute('background'), null)
  assert.equal(bgDiv.getAttribute('style'), 'color: red')
  assert.equal(onlyEvilStyleDiv.getAttribute('style'), null)
  assert.equal(safeLink.getAttribute('href'), 'https://codync.dev/docs')
  assert.equal(safeLink.getAttribute('rel'), 'noopener noreferrer')
  assert.equal(badLink.getAttribute('href'), null)
  assert.equal(svgUse.getAttribute('xlink:href'), null)

  const cssOut = styleTag.textContent ?? ''
  assert.equal(cssOut.includes('evil.com'), false)
  assert.equal(/@import/i.test(cssOut), false)
  assert.equal(/@font-face/i.test(cssOut), false)
  assert.ok(cssOut.includes('color: #222'))

  assert.equal(isSafePreviewMediaUrl('data:image/png;base64,AAA='), true)
  assert.equal(isSafePreviewMediaUrl('https://evil.com/t.png'), false)
  assert.equal(sanitizeInlineStyle('background:url(//evil.com/bg.png)'), '')
  assert.equal(sanitizePreviewCssText('@import "https://evil.com/a.css"; .a { background: url(data:image/png;base64,AA==); }').includes('evil.com'), false)

  const docxSrc = readFileSync(new URL('./DocxPreviewStage.tsx', import.meta.url), 'utf8')
  assert.match(docxSrc, /sanitizeRenderedDocxDom\(styleEl\)/)
  assert.match(docxSrc, /sanitizeRenderedDocxDom\(bodyEl\)/)
})

test('isPreviewAnnotateShortcutEvent triggers on Shift+CmdOrCtrl+X unless IME is composing', () => {
  assert.equal(isPreviewAnnotateShortcutEvent({ metaKey: true, shiftKey: true, key: 'x', isComposing: false }), true)
  assert.equal(isPreviewAnnotateShortcutEvent({ ctrlKey: true, shiftKey: true, key: 'X', isComposing: false }), true)
  assert.equal(isPreviewAnnotateShortcutEvent({ metaKey: true, shiftKey: true, key: 'x', isComposing: true }), false)
  assert.equal(isPreviewAnnotateShortcutEvent({ metaKey: true, shiftKey: true, key: 'x', keyCode: 229 }), false)
  assert.equal(isPreviewAnnotateShortcutEvent({ metaKey: true, shiftKey: false, key: 'x' }), false)
})
