import assert from 'node:assert/strict'
import test from 'node:test'
import {
  buildPluginFrameURL,
  extractMainNavSlots,
  generateBridgeSdkJs,
  injectBridgeScriptTag,
  isAllowedBridgeMethod,
  isBridgeEscapePayload,
  validateBridgeEscapeMessage,
  PLUGIN_BRIDGE_API_VERSION,
  PLUGIN_BRIDGE_MESSAGE_KIND,
  PLUGIN_FRAME_CSP,
  PLUGIN_MCP_APPS_PROTOCOL_VERSION,
  pluginOrigin,
  validateBridgePostMessage,
  validateMcpAppsPayload,
} from './plugin-bridge.ts'
import type { PluginSummary } from './models.ts'

test('extractMainNavSlots returns running plugins declaring main-nav slots', () => {
  const plugins: PluginSummary[] = [
    {
      id: 'org-chart',
      name: 'Org Chart',
      version: '0.1.0',
      apiVersion: 'codync/plugin/v1',
      state: 'running',
      enabled: true,
      crashCount: 0,
      slots: [{ slot: 'main-nav', title: 'Org Chart', icon: 'flowchart', entry: 'index.html' }],
      ui: { bundleHash: 'abc123', entry: 'index.html', slots: ['main-nav'] },
    },
    {
      id: 'disabled-plugin',
      name: 'Disabled',
      version: '0.1.0',
      apiVersion: 'codync/plugin/v1',
      state: 'disabled',
      enabled: false,
      crashCount: 0,
      slots: [{ slot: 'main-nav', title: 'Hidden' }],
      ui: { bundleHash: 'def456', entry: 'index.html', slots: ['main-nav'] },
    },
    {
      id: 'legacy-slot',
      name: 'Legacy',
      version: '0.1.0',
      apiVersion: 'codync/plugin/v1',
      state: 'running',
      enabled: true,
      crashCount: 0,
      ui: { bundleHash: 'ghi789', entry: 'home.html', slots: ['main-nav'] },
    },
  ]

  const slots = extractMainNavSlots('comp-1', plugins)
  assert.equal(slots.length, 2)
  assert.deepEqual(slots[0], {
    key: 'plugin:comp-1:org-chart',
    computerId: 'comp-1',
    pluginId: 'org-chart',
    bundleHash: 'abc123',
    entry: 'index.html',
    title: 'Org Chart',
    icon: 'flowchart',
  })
  assert.equal(slots[1]?.pluginId, 'legacy-slot')
  assert.equal(slots[1]?.icon, 'puzzlepiece')
  assert.equal(buildPluginFrameURL('org-chart', 'abc123', 'index.html'), 'codync-plugin://org-chart/abc123/index.html')
})

test('validateBridgePostMessage rejects mismatched source, origin, apiVersion, or non-allowlisted method', () => {
  const frameWin = { id: 'iframe-window' }
  const otherWin = { id: 'attacker-window' }
  const expectedOrigin = pluginOrigin('org-chart')

  const validData = {
    kind: PLUGIN_BRIDGE_MESSAGE_KIND,
    apiVersion: PLUGIN_BRIDGE_API_VERSION,
    id: 'req-1',
    method: 'host.getBots',
    params: {},
  }

  assert.ok(validateBridgePostMessage({ source: frameWin, origin: expectedOrigin, data: validData }, frameWin, expectedOrigin))
  assert.equal(validateBridgePostMessage({ source: otherWin, origin: expectedOrigin, data: validData }, frameWin, expectedOrigin), null)
  assert.equal(validateBridgePostMessage({ source: frameWin, origin: 'codync-plugin://other-plugin', data: validData }, frameWin, expectedOrigin), null)
  assert.equal(validateBridgePostMessage({ source: frameWin, origin: 'https://evil.example', data: validData }, frameWin, expectedOrigin), null)
  assert.equal(validateBridgePostMessage({ source: frameWin, origin: expectedOrigin, data: { ...validData, apiVersion: 'v0' } }, frameWin, expectedOrigin), null)
  assert.equal(validateBridgePostMessage({ source: frameWin, origin: expectedOrigin, data: { ...validData, method: 'shell.exec' } }, frameWin, expectedOrigin), null)
  assert.equal(validateBridgePostMessage({ source: frameWin, origin: expectedOrigin, data: { ...validData, method: 'host.call' } }, frameWin, expectedOrigin), null)
  assert.equal(validateBridgePostMessage({ source: frameWin, origin: expectedOrigin, data: { ...validData, params: ['bad'] } }, frameWin, expectedOrigin), null)
})

test('injectBridgeScriptTag and generateBridgeSdkJs never embed secrets or wildcard postMessage', () => {
  const html = '<!doctype html><html><head><title>Org</title></head><body></body></html>'
  const injected = injectBridgeScriptTag(html, 'deadbeef')
  assert.match(injected, /<script src="\/deadbeef\/_codync\/bridge\.js"><\/script>/)

  const sdk = generateBridgeSdkJs('org-chart', 'deadbeef')
  assert.match(sdk, /codync\/bridge\/v1/)
  assert.doesNotMatch(sdk, /postMessage\([^)]*['"]\*['"]/)
  assert.doesNotMatch(sdk, /bridgeToken|hubToken|ipcRenderer/)
})

test('PLUGIN_FRAME_CSP permits self workers, wasm, and self fetch while blocking external networks', () => {
  assert.match(PLUGIN_FRAME_CSP, /connect-src 'self'/)
  assert.match(PLUGIN_FRAME_CSP, /worker-src 'self' blob:/)
  assert.match(PLUGIN_FRAME_CSP, /script-src 'self' 'wasm-unsafe-eval'/)
  assert.doesNotMatch(PLUGIN_FRAME_CSP, /https:|http:|ws:|wss:|\*/)
})

test('PLUGIN_BRIDGE_METHODS allows new L4 workspace, rpc, context, and ui methods', () => {
  for (const method of [
    'host.getActiveContext',
    'workspaces.list',
    'workspace.listFiles',
    'workspace.readText',
    'workspace.readBinary',
    'workspace.writeText',
    'plugin.call',
    'ui.draftMessage',
    'ui.sendMessage',
    'ui.openWorkspaceFile',
  ]) {
    assert.equal(isAllowedBridgeMethod(method), true, `expected allowlisted method: ${method}`)
  }

  const sdk = generateBridgeSdkJs('fixture-plugin-a', 'deadbeef')
  assert.match(sdk, /getActiveContext/)
  assert.match(sdk, /workspaces:/)
  assert.match(sdk, /workspace:/)
  assert.match(sdk, /readBinary/)
  assert.match(sdk, /writeText/)
  assert.match(sdk, /plugin:/)
  assert.match(sdk, /draftMessage/)
  assert.match(sdk, /sendMessage/)
  assert.match(sdk, /openWorkspaceFile/)
})

test('MCP Apps ui/* payload validation accepts message and rejects unknown methods', () => {
  assert.equal(PLUGIN_MCP_APPS_PROTOCOL_VERSION, '2026-01-26')
  const ok = validateMcpAppsPayload({
    jsonrpc: '2.0',
    id: 1,
    method: 'ui/message',
    params: { text: 'draft me' },
  })
  assert.ok(ok)
  assert.equal(ok?.method, 'ui/message')
  assert.equal(validateMcpAppsPayload({ jsonrpc: '2.0', id: 1, method: 'ui/send-silent', params: {} }), null)
  assert.equal(validateMcpAppsPayload({ kind: 'codync-plugin-bridge', method: 'ui/message' }), null)
})

test('v2 capability methods are allowlisted for bridge postMessage', () => {
  for (const method of [
    'chat.getContext',
    'chat.setDraft',
    'attachment.listRecent',
    'attachment.getHandle',
    'settings.get',
    'settings.set',
    'ui.getState',
    'ui.setState',
    'events.on',
  ]) {
    assert.equal(isAllowedBridgeMethod(method), true, method)
  }
  const sdk = generateBridgeSdkJs('fixture-plugin-b', 'deadbeef')
  assert.match(sdk, /chat:/)
  assert.match(sdk, /attachment:/)
  assert.match(sdk, /getHandle/)
  assert.match(sdk, /getState/)
})

test('v2.1 capability methods are allowlisted and exposed on window.codync SDK', () => {
  for (const method of [
    'ui.expandToPreview',
    'ui.openPreview',
    'chat.searchMessages',
    'chat.jumpToMessage',
    'chat.annotations.list',
    'chat.annotations.save',
    'chat.annotations.delete',
    'group.getContext',
    'group.listMembers',
    'group.listSharedFiles',
    'workspace.stat',
    'workspace.watch',
    'workspace.unwatch',
  ]) {
    assert.equal(isAllowedBridgeMethod(method), true, method)
  }
  const sdk = generateBridgeSdkJs('pdf-tools', 'cafebabe')
  assert.match(sdk, /expandToPreview/)
  assert.match(sdk, /openPreview/)
  assert.match(sdk, /searchMessages/)
  assert.match(sdk, /jumpToMessage/)
  assert.match(sdk, /annotations:/)
  assert.match(sdk, /group:/)
  assert.match(sdk, /listSharedFiles/)
  assert.match(sdk, /unwatch/)
})

test('Slice 5-5B v2.1 methods and escape bridge helpers work cleanly', () => {
  for (const method of [
    'ui.showContextMenu',
    'ui.openSlot',
    'ui.closeSlot',
    'clipboard.writeText',
    'clipboard.writeImage',
    'attachment.exportFile',
    'routines.list',
    'routines.getLastRun',
  ]) {
    assert.equal(isAllowedBridgeMethod(method), true, method)
  }

  const sdk = generateBridgeSdkJs('v21-extra', 'deadbeef')
  assert.match(sdk, /showContextMenu/)
  assert.match(sdk, /openSlot/)
  assert.match(sdk, /closeSlot/)
  assert.match(sdk, /clipboard:/)
  assert.match(sdk, /writeImage/)
  assert.match(sdk, /exportFile/)
  assert.match(sdk, /routines:/)
  assert.match(sdk, /getLastRun/)
  assert.match(sdk, /ui:escape/)
  assert.match(sdk, /ev\.isTrusted !== true/)
  assert.match(sdk, /rejectUntrustedGesture/)

  const frameWin = { id: 'f1' }
  const origin = pluginOrigin('v21-extra')
  const esc = {
    kind: PLUGIN_BRIDGE_MESSAGE_KIND,
    apiVersion: PLUGIN_BRIDGE_API_VERSION,
    type: 'ui:escape',
    isComposing: false,
  }
  assert.equal(isBridgeEscapePayload(esc), true)
  assert.equal(validateBridgeEscapeMessage({ source: frameWin, origin, data: esc }, frameWin, origin), true)
  assert.equal(
    validateBridgeEscapeMessage({ source: frameWin, origin, data: { ...esc, isComposing: true } }, frameWin, origin),
    false,
  )
  assert.equal(validateBridgeEscapeMessage({ source: { id: 'other' }, origin, data: esc }, frameWin, origin), false)
})
