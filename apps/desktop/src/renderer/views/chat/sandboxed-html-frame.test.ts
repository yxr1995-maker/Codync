import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'

const frameSource = readFileSync(new URL('./SandboxedHtmlFrame.tsx', import.meta.url), 'utf8')
const hostHtml = readFileSync(new URL('../../public/sandboxed-html-host.html', import.meta.url), 'utf8')
const indexHtml = readFileSync(new URL('../../index.html', import.meta.url), 'utf8')

test('SandboxedHtmlFrame avoids parent-CSP-blocked inline srcdoc bootstrap and keeps strict sandbox attributes', () => {
  assert.doesNotMatch(frameSource, /sandbox="[^"]*allow-same-origin/)
  assert.match(frameSource, /sandbox="allow-scripts"/)
  assert.match(frameSource, /referrerPolicy="no-referrer"/)
  assert.match(frameSource, /src=\{hostUrl\}/)
  assert.doesNotMatch(frameSource, /srcDoc=\{/)
  assert.match(frameSource, /connect-src 'none'/)
  assert.match(frameSource, /frame-src 'none'/)
  assert.match(frameSource, /base-uri 'none'/)
  assert.match(frameSource, /form-action 'none'/)
})

test('sandboxed-html-host.html enforces double sandbox without allow-same-origin, strict CSP, and zero external URLs', () => {
  assert.doesNotMatch(hostHtml, /sandbox="[^"]*allow-same-origin/)
  assert.doesNotMatch(hostHtml, /https?:\/\//i)
  assert.match(hostHtml, /sandbox="allow-scripts"\s+referrerpolicy="no-referrer"/)
  assert.match(hostHtml, /default-src 'none'/)
  assert.match(hostHtml, /frame-src 'none'/)
  assert.match(hostHtml, /connect-src 'none'/)
  assert.match(hostHtml, /base-uri 'none'/)
  assert.match(hostHtml, /form-action 'none'/)
  assert.match(hostHtml, /ev\.source === window\.parent/)
  assert.match(hostHtml, /ev\.source === inner\.contentWindow/)
  assert.match(hostHtml, /inner\.srcdoc\s*=/)
})

test('renderer index.html keeps strict default-src self without unsafe-inline scripts while allowing self frames', () => {
  assert.match(indexHtml, /default-src 'self'/)
  assert.doesNotMatch(indexHtml, /script-src[^;]*'unsafe-inline'/)
  assert.match(indexHtml, /frame-src[^;]*'self'/)
})
