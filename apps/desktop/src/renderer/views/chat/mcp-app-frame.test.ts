import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import { validateMcpAppFramePayload } from '../../../shared/plugin-bridge.ts'

const here = new URL('.', import.meta.url)
const component = readFileSync(new URL('./McpAppFrame.tsx', here), 'utf8')
const logic = readFileSync(new URL('./mcp-app-confirm.ts', here), 'utf8')
const chatRows = readFileSync(new URL('./ChatRows.tsx', here), 'utf8')
const css = readFileSync(new URL('./mcp-app-frame.css', here), 'utf8')
const cardCss = readFileSync(new URL('./plugin-message-card.css', here), 'utf8')

test('McpAppFrame uses strict single-permission sandbox and never imports PluginSlotFrame', () => {
  assert.doesNotMatch(component, /PluginSlotFrame/)
  assert.equal((component.match(/sandbox="allow-scripts"/g) ?? []).length, 2)
  assert.doesNotMatch(component, /allow-same-origin|allow-top-navigation|allow-forms|allow-popups/)
  assert.equal((component.match(/referrerPolicy="no-referrer"/g) ?? []).length, 1)
  assert.equal((component.match(/referrerpolicy="no-referrer"/g) ?? []).length, 1)
})

test('inner CSP is strict and every bridge validates source and channel', () => {
  for (const pattern of [
    /default-src 'none'/,
    /script-src 'unsafe-inline'/,
    /style-src 'unsafe-inline'/,
    /img-src data: blob:/,
    /connect-src 'none'/,
    /frame-src 'none'/,
    /base-uri 'none'/,
    /form-action 'none'/,
  ]) {
    assert.match(component, pattern)
  }
  assert.match(component, /event\.source !== outer/)
  assert.match(component, /payload\.channelId !== channelId/)
  assert.match(component, /ev\.source!==window\.parent/)
  assert.match(component, /ev\.source!==inner\.contentWindow/)
  assert.match(component, /inner\.srcdoc=p\.html/)
  assert.match(component, /payload\.type === 'csp' \|\| payload\.type === 'navigation'/)
  assert.match(component, /setFailure\('safety'\)/)
  assert.match(component, /tr\('MCP app was stopped for safety'\)/)
})

test('all inbound RPC is validated against the narrow method whitelist', () => {
  assert.equal(validateMcpAppFramePayload({ jsonrpc: '2.0', id: 1, method: 'ui/initialize' })?.method, 'ui/initialize')
  assert.equal(validateMcpAppFramePayload({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: {} })?.method, 'tools/call')
  assert.equal(validateMcpAppFramePayload({ jsonrpc: '2.0', id: 1, method: 'plugin.call' }), null)
  assert.equal(validateMcpAppFramePayload({ jsonrpc: '2.0', id: 1, method: 'storage.set' }), null)
  assert.equal(validateMcpAppFramePayload({ jsonrpc: '2.0', id: 1, method: 'ui/call-tool' }), null)
  assert.match(component, /rpcError\(req\.id, 405, 'Unsupported MCP App method'\)/)
  assert.match(logic, /error: \{ code, message \}/)
})

test('initialize leaks no token, path or home directory', () => {
  assert.match(logic, /protocolVersion: PLUGIN_MCP_APPS_PROTOCOL_VERSION/)
  assert.match(logic, /capabilities: \{ sizeChange: true, toolCall: true \}/)
  assert.match(logic, /hostInfo: \{ name: 'Codync Desktop' \}/)
  assert.doesNotMatch(logic, /token|CODYNC_HOME|\/Users\/|\/home\//i)
})

test('size-change clamps height to 180-360px', () => {
  assert.match(logic, /MCP_APP_MIN_HEIGHT = 180/)
  assert.match(logic, /MCP_APP_MAX_HEIGHT = 360/)
  assert.match(logic, /Math\.max\(MCP_APP_MIN_HEIGHT, Math\.min\(MCP_APP_MAX_HEIGHT, Math\.round\(n\)\)\)/)
})

test('MCP UI resource rejects invalid MIME and oversized documents', () => {
  assert.match(component, /mcpUiResourceText\(raw\)/)
  assert.match(logic, /MCP_APP_MAX_UI_BYTES = 2 \* 1024 \* 1024/)
  assert.match(logic, /entry\.mimeType === 'text\/html' \|\| entry\.mimeType === 'text\/html\+mcp'/)
  assert.match(logic, /byteLength > MCP_APP_MAX_UI_BYTES/)
})

test('tool confirmation contract: first call, allow-once, deny, 409 and cleanup', () => {
  assert.match(component, /const confirmationId = null/)
  assert.match(component, /confirmations\.set\(result\.confirmationId/)
  assert.match(component, /activeConfirmation\)/)
  assert.match(component, /rpcError\(req\.id, 409, 'Another tool confirmation is already open'\)/)
  assert.match(component, /\{ \.\.\.pending\.args, confirmationId: id \}/)
  assert.match(component, /confirmations\.delete\(id\)/)
  assert.match(component, /rpcError\(pending\.rpcId, 403, 'Tool call denied'\)/)
  assert.match(component, /rpcError\(id, 408, 'Tool confirmation expired'\)/)
  assert.match(logic, /confirmationRequired === true/)
  assert.match(component, /isConfirmationRequired\(result\)/)
})

test('LRU eviction cleans pending confirmation and unloads the document', () => {
  assert.match(component, /pluginFrameKey\(computerId, botId, `mcp-app:\$\{serverId \?\? ''\}`, `\$\{entryId\}:\$\{resourceUri\}`\)/)
  assert.match(component, /pluginFramePool\.onEvict\(frameKey/)
  assert.match(component, /pluginFramePool\.acquire\(frameKey\)/)
  assert.match(component, /pluginFramePool\.release\(frameKey\)/)
  assert.match(component, /tr\('Plugin paused to free memory'\)/)
})

test('ChatRows renders McpAppFrame for ui:// resources, with no PluginSlotFrame fallback', () => {
  assert.match(chatRows, /<McpAppFrame/)
  assert.match(chatRows, /serverId=\{serverId\}/)
  assert.match(chatRows, /resourceUri=\{resourceUri\}/)
  assert.match(chatRows, /entryId=\{entry\.id\}/)
  assert.match(chatRows, /botId=\{entry\.botId\}/)
  assert.match(chatRows, /computerId=\{store\.computer\.id\}/)
  assert.doesNotMatch(chatRows, /<PluginSlotFrame/)
})

test('CSS keeps the 4px grid and avoids border + fill overlap', () => {
  for (const sheet of [css, cardCss]) {
    assert.doesNotMatch(sheet, /margin:\s*-/)
    assert.doesNotMatch(sheet, /\b(?:6|10|14)px\b/)
  }
  assert.doesNotMatch(css, /border:\s*1px solid[\s\S]{0,120}background:/)
})

test('all ten language catalogs contain non-English Step 4B keys', () => {
  const languages = ['de', 'es', 'fr', 'it', 'ja', 'ko', 'pt-BR', 'ru', 'zh-Hans', 'zh-Hant']
  const keys = [
    'Allow once', 'Deny', 'Plugin paused to free memory', 'Allow {name} to call {tool} once?',
    'This tool may change data. It is allowed for this call only.', 'Another tool confirmation is already open',
    'MCP app could not load', 'MCP app is too large to display', 'MCP app was stopped for safety',
  ]
  const catalogs = languages.map((language) => {
    const raw = readFileSync(new URL(`../../../../../ios/Kit/Sources/CodyncKit/Resources/Languages/${language}.json`, import.meta.url), 'utf8')
    return JSON.parse(raw) as Record<string, string>
  })
  const keySets = catalogs.map((catalog) => Object.keys(catalog).sort().join('\n'))
  assert.equal(new Set(keySets).size, 1)
  for (const catalog of catalogs) {
    for (const key of keys) {
      assert.equal(typeof catalog[key], 'string', key)
      assert.ok(catalog[key].length > 0, key)
    }
  }
  const english = catalogs[0]
  for (const key of keys) {
    assert.notEqual(english[key], key)
  }
})
