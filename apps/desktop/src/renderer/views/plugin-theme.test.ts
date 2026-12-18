import assert from 'node:assert/strict'
import { test } from 'node:test'
import { generateBridgeSdkJs } from '../../shared/plugin-bridge.ts'
import { generatePluginBaseCss } from '../../shared/plugin-base-css.ts'
import { collectThemeTokens, CODYNC_THEME_ALIAS, PLUGIN_THEME_TOKENS } from './plugin-theme.ts'

test('the theme snapshot reads the native tokens and skips ones the appearance does not set', () => {
  const values: Record<string, string> = {
    '--background': '#181818',
    '--surface': ' #141414 ',
    '--text': '#dfdfdf',
    '--attention': '#ecaf52',
  }
  const tokens = collectThemeTokens((name) => values[name] ?? '')
  assert.deepEqual(tokens, {
    '--background': '#181818',
    '--surface': '#141414',
    '--text': '#dfdfdf',
    '--attention': '#ecaf52',
    '--codync-color-bg': '#181818',
    '--codync-color-surface': '#141414',
    '--codync-color-text': '#dfdfdf',
  })
  assert.ok(PLUGIN_THEME_TOKENS.includes('--chat-agent'))
  assert.ok(PLUGIN_THEME_TOKENS.includes('--radius-l'))
})

test('the bridge SDK applies the host theme tokens to the plugin document', () => {
  const sdk = generateBridgeSdkJs('org-chart', 'deadbeef')
  assert.match(sdk, /function applyTheme\(theme\)/)
  assert.match(sdk, /data-theme/)
  assert.match(sdk, /style\.setProperty/)
  assert.match(sdk, /data\.theme/)
  assert.match(sdk, /data\.event === 'theme'/)
})

test('codync semantic aliases and base.css are available', () => {
  assert.ok(Object.keys(CODYNC_THEME_ALIAS).length >= 10)
  const tokens = collectThemeTokens((name) => (name === '--text' ? '#111' : name === '--background' ? '#fff' : ''))
  assert.equal(tokens['--codync-color-text'], '#111')
  assert.equal(tokens['--codync-color-bg'], '#fff')
  assert.match(generatePluginBaseCss(), /--codync-color-accent/)
})
