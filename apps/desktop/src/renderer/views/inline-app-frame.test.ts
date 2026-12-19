import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import {
  buildInlineThemePayload,
  clampInlineFrameHeight,
  DEFAULT_INLINE_FRAME_HEIGHT,
  getInlineFramePauseReason,
  inlineFramePoolKey,
  isInlineEscapeMessage,
  isInlineFrameMounted,
  MAX_INLINE_FRAME_HEIGHT,
  MIN_INLINE_FRAME_HEIGHT,
  nextInteractionState,
  parseInlineResizeMessage,
  prepareArtifactDisplayBytes,
  sanitizeCssCustomProperties,
} from './inline-app-frame-state.ts'
import {
  MAX_ACTIVE_FRAMES,
  pluginFramePool,
  resetPluginFramePoolForTests,
} from './plugin-frame-pool.ts'

const artifactCardSource = readFileSync(new URL('./library/ArtifactCard.tsx', import.meta.url), 'utf8')
const artifactPartsSource = readFileSync(new URL('./library/ArtifactParts.tsx', import.meta.url), 'utf8')
const inlineAppFrameSource = readFileSync(new URL('./InlineAppFrame.tsx', import.meta.url), 'utf8')
const libraryCssSource = readFileSync(new URL('./library/library.css', import.meta.url), 'utf8')
const inlineCssSource = readFileSync(new URL('./inline-app-frame.css', import.meta.url), 'utf8')
const chatCssSource = readFileSync(new URL('./chat/chat.css', import.meta.url), 'utf8')

test('the expand action bar sits outside the iframe viewport', () => {
  const actionsBlock = inlineCssSource.match(/\.inline-app-frame-actions\s*\{[^}]*\}/)?.[0] ?? ''
  assert.match(actionsBlock, /flex:\s*none/)
  assert.doesNotMatch(actionsBlock, /position:\s*absolute/)
  const guardBlock = inlineCssSource.match(/\.inline-app-frame-guard\s*\{[^}]*\}/)?.[0] ?? ''
  assert.match(guardBlock, /position:\s*absolute/)

  // The bar is rendered before (and so outside) the viewport that holds the iframe and its interaction guard.
  const actionsAt = inlineAppFrameSource.indexOf('inline-app-frame-actions')
  const viewportAt = inlineAppFrameSource.indexOf('inline-app-frame-viewport')
  const guardAt = inlineAppFrameSource.indexOf('inline-app-frame-guard')
  assert.ok(actionsAt > 0 && viewportAt > actionsAt && guardAt > viewportAt)
})

test('clampInlineFrameHeight enforces default 320px, [240, 520] bounds, and 4px grid rounding', () => {
  assert.equal(DEFAULT_INLINE_FRAME_HEIGHT, 320)
  assert.equal(MIN_INLINE_FRAME_HEIGHT, 240)
  assert.equal(MAX_INLINE_FRAME_HEIGHT, 520)

  assert.equal(clampInlineFrameHeight(undefined), 320)
  assert.equal(clampInlineFrameHeight(null), 320)
  assert.equal(clampInlineFrameHeight(Number.NaN), 320)
  assert.equal(clampInlineFrameHeight(0), 320)
  assert.equal(clampInlineFrameHeight(-40), 320)
  assert.equal(clampInlineFrameHeight(120), 240)
  assert.equal(clampInlineFrameHeight(240), 240)
  assert.equal(clampInlineFrameHeight(241), 240)
  assert.equal(clampInlineFrameHeight(242), 244)
  assert.equal(clampInlineFrameHeight(323), 324)
  assert.equal(clampInlineFrameHeight(519), 520)
  assert.equal(clampInlineFrameHeight(760), 520)
})

test('parseInlineResizeMessage and isInlineEscapeMessage validate host bridge payloads', () => {
  assert.equal(parseInlineResizeMessage({ type: 'codync:resize', height: 413 }), 412)
  assert.equal(parseInlineResizeMessage({ type: 'codync:height', height: 150 }), 240)
  assert.equal(parseInlineResizeMessage({ method: 'ui/notifications/size-changed', params: { height: 700 } }), 520)
  assert.equal(parseInlineResizeMessage({ type: 'codync:resize', height: '400' }), null)
  assert.equal(parseInlineResizeMessage({ type: 'other', height: 400 }), null)
  assert.equal(parseInlineResizeMessage(null), null)

  assert.equal(isInlineEscapeMessage({ type: 'codync:escape' }), true)
  assert.equal(isInlineEscapeMessage({ type: 'codync:theme' }), false)
})

test('inline frames share MAX_ACTIVE_FRAMES=4 LRU pool, off-screen pause state, and wheel-hijack activation rules', () => {
  resetPluginFramePoolForTests()
  const evictedKeys: string[] = []
  const keys = Array.from({ length: 5 }, (_, i) => inlineFramePoolKey(`art-${i}`, `inst-${i}`))

  for (const key of keys.slice(0, 4)) {
    pluginFramePool.onEvict(key, (victim) => evictedKeys.push(victim))
    pluginFramePool.acquire(key)
  }
  assert.equal(pluginFramePool.size(), MAX_ACTIVE_FRAMES)
  assert.equal(evictedKeys.length, 0)

  // Touch oldest so second becomes LRU, then acquire 5th inline frame.
  pluginFramePool.touch(keys[0]!)
  const victims = pluginFramePool.acquire(keys[4]!)
  assert.deepEqual(victims, [keys[1]!])
  assert.deepEqual(evictedKeys, [keys[1]!])

  // Activity state transitions for pause / resume / interaction gate.
  assert.equal(getInlineFramePauseReason({ active: false, inView: true, evicted: false, interacting: false }), 'inactive')
  assert.equal(getInlineFramePauseReason({ active: true, inView: false, evicted: false, interacting: false }), 'offscreen')
  assert.equal(getInlineFramePauseReason({ active: true, inView: true, evicted: true, interacting: false }), 'evicted')
  assert.equal(getInlineFramePauseReason({ active: true, inView: true, evicted: false, interacting: false }), null)

  const offscreenState = { active: true, inView: false, evicted: false, interacting: false }
  assert.equal(isInlineFrameMounted(offscreenState), false)
  assert.equal(nextInteractionState(offscreenState, true), false)

  const liveState = { active: true, inView: true, evicted: false, interacting: false }
  assert.equal(isInlineFrameMounted(liveState), true)
  assert.equal(nextInteractionState(liveState, true), true)
  assert.equal(nextInteractionState({ ...liveState, interacting: true }, false), false)
})

test('prepareArtifactDisplayBytes injects theme, reduced-motion, CSS tokens, and Escape/resize bridge idempotently', () => {
  const tokens = sanitizeCssCustomProperties({
    '--surface': '#141414',
    '--text': '#ededed',
    '--bad-inject': '#000; } body { color: red',
    invalidKey: '#fff',
  })
  assert.deepEqual(tokens, { '--surface': '#141414', '--text': '#ededed' })

  const cleaned = sanitizeCssCustomProperties({
    '--dollar-amp': 'a$&b',
    '--dollar-dollar': 'a$$b',
    '--dollar-tick': "a$`b",
    '--dollar-quote': "a$'b",
    '--comment-open': 'a/*b',
    '--comment-close': 'a*/b',
    '--backslash': 'a\\b',
  })
  assert.deepEqual(cleaned, { '--dollar-amp': 'a$&b', '--dollar-dollar': 'a$$b', '--dollar-tick': "a$`b", '--dollar-quote': "a$'b" })

  const sample = new TextEncoder().encode('<!DOCTYPE html><html><head><meta charset="utf-8"><title>看板</title></head><body><div>Hello</div></body></html>')
  const prepared = prepareArtifactDisplayBytes(sample, {
    theme: 'dark',
    reducedMotion: true,
    tokens: { ...tokens, ...cleaned },
  })
  const text = new TextDecoder().decode(prepared)

  assert.match(text, /color-scheme:\s+dark;/)
  assert.match(text, /--surface:\s+#141414;/)
  assert.match(text, /--dollar-amp:\s+a\$&b;/)
  assert.match(text, /--dollar-dollar:\s+a\$\$b;/)
  assert.match(text, /--dollar-tick:\s+a\$`b;/)
  assert.match(text, /--dollar-quote:\s+a\$'b;/)
  assert.doesNotMatch(text, /--comment-open|--comment-close|--backslash/)
  assert.match(text, /data-codync-reduced-motion="true"/)
  assert.match(text, /data-codync-host-bridge/)
  assert.match(text, /codync:escape/)
  assert.match(text, /codync:resize/)
  assert.match(text, /<title>看板<\/title>/)

  // Idempotent if called again on already-prepared bytes.
  assert.equal(new TextDecoder().decode(prepareArtifactDisplayBytes(prepared, { theme: 'light', reducedMotion: false })), text)

  const themePayload = buildInlineThemePayload('light', false, { ...tokens, ...cleaned })
  assert.deepEqual(themePayload, {
    type: 'codync:theme',
    theme: 'light',
    colorScheme: 'light',
    reducedMotion: false,
    tokens: { '--surface': '#141414', '--text': '#ededed', ...cleaned },
  })

  const doctypeOnly = new TextEncoder().encode('<!DOCTYPE html><div>no head</div>')
  const doctypeText = new TextDecoder().decode(prepareArtifactDisplayBytes(doctypeOnly, {
    theme: 'dark',
    reducedMotion: false,
    tokens: { '--dollar-amp': 'a$&b', '--dollar-dollar': 'a$$b', '--dollar-tick': "a$`b", '--dollar-quote': "a$'b" },
  }))
  assert.match(doctypeText, /--dollar-amp:\s+a\$&b;/)
  assert.match(doctypeText, /--dollar-dollar:\s+a\$\$b;/)
  assert.match(doctypeText, /--dollar-tick:\s+a\$`b;/)
  assert.match(doctypeText, /--dollar-quote:\s+a\$'b;/)
})

test('ArtifactCard removes fake scaled button preview and renders semantic <article> with 1:1 InlineAppFrame', () => {
  assert.match(artifactCardSource, /<article className="artifact-card"/)
  assert.doesNotMatch(artifactCardSource, /<button className="artifact-card"/)
  assert.match(artifactCardSource, /<InlineAppFrame/)
  assert.match(artifactCardSource, /<button[\s\S]*?className="artifact-card-footer"[\s\S]*?onClick=\{open\}/)
  assert.match(inlineAppFrameSource, /size=\{28\}[\s\S]*?title="Expand in right panel"[\s\S]*?onClick=\{onExpand\}/)

  // Only the footer button and top-right expand button wire `open` / `onExpand`.
  assert.equal((artifactCardSource.match(/onClick=\{open\}/g) ?? []).length + (artifactCardSource.match(/onExpand=\{open\}/g) ?? []).length, 3)

  // Dead scaling / hidden-preview attributes are completely gone.
  assert.doesNotMatch(artifactPartsSource, /preview\s*=/)
  assert.doesNotMatch(artifactPartsSource, /tabIndex=\{/)
  assert.doesNotMatch(artifactPartsSource, /aria-hidden/)

  // The card itself is a quiet fill, with no border or fake 1px inset outline (fill-not-border).
  const artifactCardBlock = libraryCssSource.match(/\.artifact-card\s*\{[^}]*\}/)?.[0] ?? ''
  assert.match(artifactCardBlock, /background:\s*var\(--bubble-agent\)/)
  assert.doesNotMatch(artifactCardBlock, /(?:^|[;\s])border\s*:/)
  assert.doesNotMatch(artifactCardBlock, /box-shadow\s*:\s*inset[^;]*1px/i)
  assert.doesNotMatch(libraryCssSource, /scale\(0\.5\)|760px|440px|pointer-events:\s+none/)

  // InlineAppFrame supports SandboxedHtmlFrame reuse, IntersectionObserver, and wheel anti-hijack guard.
  assert.match(inlineAppFrameSource, /SandboxedHtmlFrame/)
  assert.match(inlineAppFrameSource, /IntersectionObserver/)
  assert.match(inlineAppFrameSource, /inline-app-frame-guard/)
  assert.match(inlineAppFrameSource, /tr\('Preview paused'\)/)
  assert.match(inlineAppFrameSource, /Resume interaction/)
  assert.doesNotMatch(inlineAppFrameSource, /\/visualize/)
  assert.doesNotMatch(artifactCardSource, /\/visualize/)
})

test('library.css, inline-app-frame.css, and chat.css adhere to column width and visual hygiene gates', () => {
  assert.match(libraryCssSource, /width:\s+min\(100%,\s*var\(--column\)\);/)
  assert.match(chatCssSource, /\.file-message:has\(>\s*\.artifact-card\)/)

  for (const [name, css] of [['library.css', libraryCssSource], ['inline-app-frame.css', inlineCssSource]]) {
    assert.doesNotMatch(css, /\bwhite\b/i, `${name} must not hardcode white`)
    assert.doesNotMatch(css, /margin[^:]*:\s+[^;]*-\d+px/, `${name} must not use negative margins`)
  }

  // The interaction outline rule must match the class the component actually sets.
  assert.match(inlineCssSource, /\.inline-app-frame-viewport\.interactive\s*\{[^}]*box-shadow:\s*inset 0 0 0 1px var\(--stroke-strong\)/)
  assert.doesNotMatch(inlineCssSource, /\.inline-app-frame-viewport\.interacting/)
  assert.match(inlineAppFrameSource, /interacting \? 'interactive' : 'resting'/)

  // Verify no border + non-transparent background fill mixing inside any rule block in our artifact card CSS.
  const blocks = `${libraryCssSource}\n${inlineCssSource}`.match(/\{[^}]*\}/g) ?? []
  for (const block of blocks) {
    const hasBorder = /(?:^|[\s;])border(?:-(?:top|right|bottom|left))?:\s+(?!none\b|0\b)[^;]+/i.test(block)
    const hasFill = /(?:^|[\s;])background(?:-color)?:\s+(?!none\b|transparent\b)[^;]+/i.test(block)
    assert.equal(hasBorder && hasFill, false, `must not mix border and background fill in one rule: ${block}`)
  }
})

test('all 10 language catalogs include the 5 inline interactive artifact keys', () => {
  const required = [
    'Expand in right panel',
    'Open in preview',
    'Interactive preview',
    'Preview paused',
    'Resume interaction',
  ]
  const languages = ['de', 'es', 'fr', 'it', 'ja', 'ko', 'pt-BR', 'ru', 'zh-Hans', 'zh-Hant']
  const dir = new URL('../../../../ios/Kit/Sources/CodyncKit/Resources/Languages/', import.meta.url)
  for (const lang of languages) {
    const catalog = JSON.parse(readFileSync(new URL(`${lang}.json`, dir), 'utf8')) as Record<string, string>
    for (const key of required) {
      assert.ok(typeof catalog[key] === 'string' && catalog[key].trim().length > 0, `${lang} missing ${key}`)
    }
  }
})
