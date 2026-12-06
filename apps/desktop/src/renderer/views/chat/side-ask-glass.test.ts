import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'

const floatingCss = readFileSync(new URL('./floating-side-ask.css', import.meta.url), 'utf8')
const sideCss = readFileSync(new URL('./side-ask.css', import.meta.url), 'utf8')
const windowTsx = readFileSync(new URL('./FloatingSideAskWindow.tsx', import.meta.url), 'utf8')
const e2eSpec = readFileSync(new URL('../../../../e2e/side-ask.spec.ts', import.meta.url), 'utf8')

test('floating side-ask shell uses Apple frosted glass tokens and reduced-transparency fallback', () => {
  assert.match(floatingCss, /\.floating-side-ask\s*\{[^}]*background:\s*var\(--frosted\);/s)
  assert.match(floatingCss, /\.floating-side-ask\s*\{[^}]*-webkit-backdrop-filter:\s*blur\(20px\)\s+saturate\(160%\);/s)
  assert.match(floatingCss, /\.floating-side-ask\s*\{[^}]*backdrop-filter:\s*blur\(20px\)\s+saturate\(160%\);/s)
  assert.match(floatingCss, /\.floating-side-ask\s*\{[^}]*box-shadow:\s*var\(--shadow-xl\);/s)
  assert.match(floatingCss, /\.floating-side-ask\s*\{[^}]*border:\s*1px\s+solid\s+color-mix\(in\s+srgb,\s*var\(--outline\)\s+72%,\s*transparent\);/s)

  // Only the floating shell owns backdrop-filter (plus its reduced-transparency override).
  const backdropLines = floatingCss.split('\n').filter((line) => line.includes('backdrop-filter:'))
  assert.equal(backdropLines.length, 4)
  assert.doesNotMatch(sideCss, /backdrop-filter:/)

  // Inner containers keep transparent ground so frosted backdrop remains visible end to end.
  assert.match(
    floatingCss,
    /\.floating-side-ask-body \.side-ask,\s*\.floating-side-ask \.side-ask-turns,\s*\.floating-side-ask \.side-ask-footer\s*\{\s*background:\s*transparent;\s*\}/s,
  )
  assert.match(
    floatingCss,
    /@media\s*\(prefers-reduced-transparency:\s*reduce\)\s*\{\s*\.floating-side-ask\s*\{[^}]*background:\s*var\(--panel\);[^}]*-webkit-backdrop-filter:\s*none;[^}]*backdrop-filter:\s*none;/s,
  )
})

test('floating side-ask removes resize-hover and active-resize border highlight lines', () => {
  assert.doesNotMatch(floatingCss, /--side-ask-resize-line/)
  assert.doesNotMatch(floatingCss, /\.floating-side-ask:hover\b/)
  assert.doesNotMatch(floatingCss, /\.floating-side-ask\.is-resizing\b/)
  assert.doesNotMatch(floatingCss, /:has\(\.floating-side-ask-resize:hover\)/)
  assert.doesNotMatch(floatingCss, /@supports\s+not\s+selector\(:has\(\*\)\)/)
  assert.match(e2eSpec, /expect\(await panel\.evaluate\(\(el\) => getComputedStyle\(el\)\.borderColor\)\)\.toBe\(idleBorder\)/)
})

test('side-ask CSS aligns spacing to the 4px grid with zero negative margins and clean glass surfaces', () => {
  assert.match(floatingCss, /--side-ask-corner-hit:\s*16px;/)
  assert.match(floatingCss, /\.floating-side-ask-titlebar\s*\{[^}]*gap:\s*8px;[^}]*padding:\s*0\s+8px\s+0\s+12px;[^}]*background:\s*color-mix\(in\s+srgb,\s*var\(--window-chrome\)\s+64%,\s*transparent\);/s)
  assert.doesNotMatch(floatingCss, /\.floating-side-ask-titlebar\s*\{[^}]*border-bottom:/s)
  assert.match(floatingCss, /\.floating-side-ask-back\s*\{[^}]*border-radius:\s*8px;/s)

  assert.match(sideCss, /\.side-ask-context-chip\s*\{[^}]*padding:\s*4px\s+8px;/s)
  assert.match(sideCss, /\.side-ask-quote\s*\{[^}]*padding:\s*4px\s+8px\s+4px\s+12px;[^}]*background:\s*var\(--field\);/s)
  assert.doesNotMatch(sideCss, /border-left:\s*3px/)
  assert.match(sideCss, /\.side-ask-turns\s*\{[^}]*gap:\s*12px;/s)
  assert.match(sideCss, /\.side-ask-bubble\s*\{[^}]*padding:\s*8px\s+12px;/s)
  assert.match(sideCss, /\.side-ask-bubble\.asking\s*\{[^}]*gap:\s*8px;/s)
  assert.match(sideCss, /\.side-ask-secondary\s*\{[^}]*padding:\s*0\s+12px;/s)
  assert.match(
    sideCss,
    /\.side-ask-composer\s*\{[^}]*padding:\s*8px\s+8px\s+8px\s+12px;[^}]*background:\s*color-mix\(in\s+srgb,\s*var\(--composer-fill\)\s+88%,\s*transparent\);[^}]*box-shadow:\s*var\(--shadow-s\);[^}]*outline:\s*1px\s+solid\s+var\(--outline\);/s,
  )

  for (const css of [floatingCss, sideCss]) {
    assert.doesNotMatch(css, /\b(?:margin|padding|gap|border-radius|corner-hit)[^;]*\b(?:3|5|6|7|10|14)px\b/)
    assert.doesNotMatch(css, /\bmargin-right:\s*1px\b/)
    assert.doesNotMatch(css, /\bmargin(?:-(?:top|right|bottom|left))?\s*:[^;]*-\d/)
  }
})

test('FloatingSideAskWindow translates main conversation back control labels', () => {
  assert.match(windowTsx, /aria-label=\{tr\('Back to main conversation'\)\}/)
  assert.match(windowTsx, /title=\{tr\('Back to main conversation'\)\}/)
  assert.match(windowTsx, /<span className="floating-side-ask-back-text">\{tr\('Main conversation'\)\}<\/span>/)
})
