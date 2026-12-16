import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import { injectStrictCspAndMonitor, sanitizeSandboxThemeTokens, STRICT_INNER_CSP } from './sandboxed-html-state.ts'

const frameSource = readFileSync(new URL('./SandboxedHtmlFrame.tsx', import.meta.url), 'utf8')
const stateSource = readFileSync(new URL('./sandboxed-html-state.ts', import.meta.url), 'utf8')
const hostHtml = readFileSync(new URL('../../public/sandboxed-html-host.html', import.meta.url), 'utf8')
const indexHtml = readFileSync(new URL('../../index.html', import.meta.url), 'utf8')

test('SandboxedHtmlFrame avoids parent-CSP-blocked inline srcdoc bootstrap and keeps strict sandbox attributes', () => {
  assert.doesNotMatch(frameSource, /sandbox="[^"]*allow-same-origin/)
  assert.match(frameSource, /sandbox="allow-scripts"/)
  assert.match(frameSource, /referrerPolicy="no-referrer"/)
  assert.match(frameSource, /src=\{hostUrl\}/)
  assert.doesNotMatch(frameSource, /srcDoc=\{/)
  assert.match(stateSource, /connect-src 'none'/)
  assert.match(stateSource, /frame-src 'none'/)
  assert.match(stateSource, /base-uri 'none'/)
  assert.match(stateSource, /form-action 'none'/)
  assert.match(STRICT_INNER_CSP, /connect-src 'none'/)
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

test('injectStrictCspAndMonitor injects sanitized theme tokens while preserving strict CSP', () => {
  const tokens = sanitizeSandboxThemeTokens({
    '--surface': '#141414',
    '--chart-1': '#6b9fd4',
    '--font': "-apple-system, 'Segoe UI', sans-serif",
    '--radius-m': '8px',
    '--panel': 'rgba(0, 0, 0, 0.5)',
    '--evil': '#000; } body { display: none',
    notACustomProp: 'red',
  })
  assert.deepEqual(tokens, {
    '--surface': '#141414',
    '--chart-1': '#6b9fd4',
    '--font': "-apple-system, 'Segoe UI', sans-serif",
    '--radius-m': '8px',
    '--panel': 'rgba(0, 0, 0, 0.5)',
  })

  const out = injectStrictCspAndMonitor('<html><head></head><body><div id="c"></div></body></html>', 'ch-1', {
    mode: 'dark',
    tokens,
  })
  assert.match(out, new RegExp(STRICT_INNER_CSP.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')))
  assert.match(out, /data-codync-sandbox-theme/)
  assert.match(out, /color-scheme:dark;/)
  assert.match(out, /--surface: #141414;/)
  assert.match(out, /--chart-1: #6b9fd4;/)
  assert.doesNotMatch(out, /--evil|notACustomProp/)
})

test('sanitizeSandboxThemeTokens rejects dangerous CSS constructs, control characters, and coerces invalid mode', () => {
  const filtered = sanitizeSandboxThemeTokens({
    '--background': '#ffffff',
    '--bad-url-1': 'url(https://evil.example/x.png)',
    '--bad-url-2': "URL ( 'data:image/png;base64,AA' )",
    '--bad-import-1': '@import "evil.css"',
    '--bad-import-2': '@IMPORT url(https://evil.example/a.css)',
    '--bad-expr-1': 'expression(alert(1))',
    '--bad-expr-2': 'EXPRESSION (1)',
    '--bad-nul': '#141414\u0000',
    '--bad-esc': '\u001b[31m#fff',
    '--bad-del': '#fff\u007f',
    '--bad-lf': '#fff\n',
    '--bad-cr': '#fff\r',
    '--bad-tab': '#fff\t',
  })
  assert.deepEqual(filtered, { '--background': '#ffffff' })

  const out = injectStrictCspAndMonitor('<html><head></head><body></body></html>', 'ch-2', {
    mode: 'dark; } body { background: red' as unknown as 'dark',
    tokens: filtered,
  })
  assert.match(out, /color-scheme:light;/)
  assert.doesNotMatch(out, /background:\s*red/)
})
