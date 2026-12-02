import assert from 'node:assert/strict'
import { test } from 'node:test'
import { generateBridgeSdkJs } from '../../shared/plugin-bridge.ts'
import { collectThemeTokens, PLUGIN_THEME_TOKENS } from './plugin-theme.ts'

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
