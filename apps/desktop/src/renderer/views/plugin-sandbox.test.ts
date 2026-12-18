import assert from 'node:assert/strict'
import ts from 'typescript'
import { existsSync, readFileSync } from 'node:fs'
import { registerHooks } from 'node:module'
import { test } from 'node:test'
import type { PluginSummary } from '@shared/models'

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier.startsWith('@shared/')) return nextResolve(new URL(`../../shared/${specifier.slice(8)}.ts`, import.meta.url).href, context)
    if (specifier.startsWith('.') && context.parentURL && !/\.[a-z]+$/.test(specifier)) {
      const url = new URL(`${specifier}.ts`, context.parentURL)
      if (existsSync(url)) return nextResolve(url.href, context)
    }
    return nextResolve(specifier, context)
  },
  load(url, context, nextLoad) {
    if (url.endsWith('.ts')) {
      return {
        format: 'module',
        shortCircuit: true,
        source: ts.transpileModule(readFileSync(new URL(url), 'utf8'), {
          compilerOptions: { target: ts.ScriptTarget.ESNext, module: ts.ModuleKind.ESNext },
        }).outputText,
      }
    }
    return nextLoad(url, context)
  },
})

const {
  assertBoundBotId,
  emitPluginSettingsChanged,
  emitPluginWorkspaceChanged,
  resolvePluginResourceTarget,
  subscribePluginSettingsChanged,
  subscribePluginWorkspaceChanged,
  hasBundleUpdate,
  hasDraftWriteScope,
  isExternalHttpOrMailto,
  isPluginApiV2,
  isPluginPage,
  MAX_ACTIVE_FRAMES,
  parsePluginPageKey,
  pluginPageKey,
  resolvePluginSandboxState,
  sanitizeWatchTopic,
  SCOPE_CHAT_ATTACHMENTS_EXPORT,
  SCOPE_CLIPBOARD_WRITE,
  SCOPE_ROUTINES_READ,
  SCOPE_UI_CONTEXT_MENU,
  shouldDeliverWorkspaceChangedEvent,
} = await import('./plugin-sandbox.ts')

const makePlugin = (overrides: Partial<PluginSummary> = {}): PluginSummary => ({
  id: 'org-chart',
  name: 'Org Chart',
  version: '0.1.0',
  apiVersion: '1.0',
  state: 'running',
  enabled: true,
  scopes: ['bots:read'],
  slots: [{ slot: 'main-nav', title: 'Org Chart', icon: 'flowchart', entry: 'index.html' }],
  ui: { entry: 'index.html', bundleHash: 'abc123', slots: ['main-nav'] },
  crashCount: 0,
  lastError: null,
  ...overrides,
})

test('pluginPageKey roundtrips computerId and pluginId', () => {
  const key = pluginPageKey('comp_1', 'org-chart')
  assert.equal(key, 'plugin:comp_1:org-chart')
  assert.equal(isPluginPage(key), true)
  assert.equal(isPluginPage('bots'), false)
  assert.deepEqual(parsePluginPageKey(key), { computerId: 'comp_1', pluginId: 'org-chart' })
})

test('resolvePluginSandboxState handles running, hot-unplug disabled/degraded, and offline host', () => {
  const ready = resolvePluginSandboxState(true, makePlugin(), 'app.html')
  assert.deepEqual(ready, { status: 'ready', bundleHash: 'abc123', entry: 'app.html' })

  const disabled = resolvePluginSandboxState(true, makePlugin({ state: 'disabled' }))
  assert.equal(disabled.status, 'unavailable')
  if (disabled.status === 'unavailable') assert.match(disabled.reason, /disabled/i)

  const degraded = resolvePluginSandboxState(true, makePlugin({ state: 'degraded', lastError: 'crashed 3 times' }))
  assert.equal(degraded.status, 'unavailable')
  if (degraded.status === 'unavailable') assert.match(degraded.reason, /crashed 3 times/)

  const offline = resolvePluginSandboxState(false, makePlugin())
  assert.equal(offline.status, 'unavailable')
  if (offline.status === 'unavailable') assert.match(offline.reason, /offline/i)
})

test('hasBundleUpdate detects bundleHash mismatch cleanly', () => {
  assert.equal(hasBundleUpdate('hash1', 'hash1'), false)
  assert.equal(hasBundleUpdate('hash1', 'hash2'), true)
  assert.equal(hasBundleUpdate(null, 'hash2'), false)
})

test('watch topics and external link checks reject unsafe inputs', () => {
  assert.equal(sanitizeWatchTopic('bots'), 'bots')
  assert.equal(sanitizeWatchTopic('theme'), 'theme')
  assert.equal(sanitizeWatchTopic('secrets'), null)

  assert.equal(isExternalHttpOrMailto('https://example.com'), true)
  assert.equal(isExternalHttpOrMailto('mailto:team@example.com'), true)
  assert.equal(isExternalHttpOrMailto('javascript:alert(1)'), false)
  assert.equal(isExternalHttpOrMailto('file:///etc/passwd'), false)
})

test('draft scope and v2 detection helpers', () => {
  assert.equal(hasDraftWriteScope(makePlugin({ scopes: ['chat:draft:write'] })), true)
  assert.equal(hasDraftWriteScope(makePlugin({ scopes: ['chat:draft'] })), true)
  assert.equal(hasDraftWriteScope(makePlugin({ scopes: ['bots:read'] })), false)
  assert.equal(isPluginApiV2(makePlugin({ apiVersion: 'codync/plugin/v2' })), true)
  assert.equal(isPluginApiV2(makePlugin({ apiVersion: 'codync/plugin/v1' })), false)
})

test('assertBoundBotId blocks cross-conversation access', () => {
  assert.deepEqual(assertBoundBotId('botA', 'botA'), { ok: true, botId: 'botA' })
  assert.equal(assertBoundBotId('botA', 'botB').ok, false)
  assert.equal(assertBoundBotId(null, 'botA').ok, false)
})

test('watch topics include conversation and attachment events', () => {
  assert.equal(sanitizeWatchTopic('conversation:changed'), 'conversation:changed')
  assert.equal(sanitizeWatchTopic('attachment:selected'), 'attachment:selected')
  assert.equal(sanitizeWatchTopic('theme:changed'), 'theme:changed')
  assert.equal(MAX_ACTIVE_FRAMES, 4)
})


test('watch topics and event bus support settings:changed and command:invoked', () => {
  assert.equal(sanitizeWatchTopic('settings:changed'), 'settings:changed')
  assert.equal(sanitizeWatchTopic('command:invoked'), 'command:invoked')

  const seen: Array<{ computerId: string; pluginId: string; value: Record<string, unknown> }> = []
  const unsub = subscribePluginSettingsChanged('comp_1', 'org.demo', (value) => seen.push({ computerId: 'comp_1', pluginId: 'org.demo', value }))
  emitPluginSettingsChanged('comp_1', 'org.demo', { limit: 5 })
  unsub()
  emitPluginSettingsChanged('comp_1', 'org.demo', { limit: 6 })
  assert.deepEqual(seen, [{ computerId: 'comp_1', pluginId: 'org.demo', value: { limit: 5 } }])
})

test('resolvePluginResourceTarget enforces own plugin ui:// URI and blocks traversal', () => {
  assert.deepEqual(
    resolvePluginResourceTarget('my.plugin', 'ui://my.plugin/preview.html?v=1', undefined, 'index.html'),
    { ok: true, entry: 'preview.html' },
  )
  assert.equal(resolvePluginResourceTarget('my.plugin', 'ui://other.plugin/evil.html', undefined, 'index.html').ok, false)
  assert.equal(resolvePluginResourceTarget('my.plugin', undefined, '../secret.html', 'index.html').ok, false)
})

test('workspace:changed bus delivers events scoped per computer and plugin', () => {
  const got: string[] = []
  const unsub = subscribePluginWorkspaceChanged('comp_1', 'org.demo', (ev) => got.push(`${ev.botId}:${ev.watchId}`))
  emitPluginWorkspaceChanged({
    computerId: 'comp_1',
    pluginId: 'org.demo',
    botId: 'bot_1',
    watchId: 'w1',
    events: [{ relativePath: 'a.txt', kind: 'file', change: 'created' }],
  })
  emitPluginWorkspaceChanged({
    computerId: 'comp_1',
    pluginId: 'other.plugin',
    botId: 'bot_1',
    watchId: 'w2',
    events: [{ relativePath: 'b.txt', kind: 'file', change: 'created' }],
  })
  unsub()
  assert.deepEqual(got, ['bot_1:w1'])
})

test('shouldDeliverWorkspaceChangedEvent enforces bound botId and active watchId', () => {
  const active = new Set(['w_active'])
  assert.equal(
    shouldDeliverWorkspaceChangedEvent('bot_1', active, { botId: 'bot_1', watchId: 'w_active' }),
    true,
  )
  // Unbound frame or mismatched botId must be dropped
  assert.equal(
    shouldDeliverWorkspaceChangedEvent(null, active, { botId: 'bot_1', watchId: 'w_active' }),
    false,
  )
  assert.equal(
    shouldDeliverWorkspaceChangedEvent('', active, { botId: 'bot_1', watchId: 'w_active' }),
    false,
  )
  assert.equal(
    shouldDeliverWorkspaceChangedEvent('bot_2', active, { botId: 'bot_1', watchId: 'w_active' }),
    false,
  )
  // Stale, unwatched, or empty watchId must be dropped
  assert.equal(
    shouldDeliverWorkspaceChangedEvent('bot_1', active, { botId: 'bot_1', watchId: 'w_other' }),
    false,
  )
  assert.equal(
    shouldDeliverWorkspaceChangedEvent('bot_1', active, { botId: 'bot_1', watchId: '' }),
    false,
  )
})

test('PluginSandboxView tracks watchIdsRef, cleans up watchers, and validates SSE delivery', () => {
  const src = readFileSync(new URL('./PluginSandboxView.tsx', import.meta.url), 'utf8')
  assert.match(src, /watchIdsRef\s*=\s*useRef\(new Set<string>\(\)\)/)
  assert.match(src, /unwatchAllActive/)
  assert.match(src, /shouldDeliverWorkspaceChangedEvent\(activeBotId,\s*watchIdsRef\.current,\s*payload\)/)
  const slotSrc = readFileSync(new URL('./PluginSlotFrame.tsx', import.meta.url), 'utf8')
  assert.match(slotSrc, /watchIdsRef\s*=\s*useRef\(new Set<string>\(\)\)/)
  assert.match(slotSrc, /shouldDeliverWorkspaceChangedEvent\(boundBotId,\s*watchIdsRef\.current,\s*payload\)/)
})

test('Slice 5-5B scopes and PluginSlotFrame/PluginSandboxView handlers are wired cleanly', () => {
  assert.equal(SCOPE_UI_CONTEXT_MENU, 'ui:context-menu')
  assert.equal(SCOPE_CLIPBOARD_WRITE, 'clipboard:write')
  assert.equal(SCOPE_CHAT_ATTACHMENTS_EXPORT, 'chat:attachments:export')
  assert.equal(SCOPE_ROUTINES_READ, 'routines:read')

  const slotSrc = readFileSync(new URL('./PluginSlotFrame.tsx', import.meta.url), 'utf8')
  const sandboxSrc = readFileSync(new URL('./PluginSandboxView.tsx', import.meta.url), 'utf8')
  for (const method of [
    'ui.showContextMenu',
    'clipboard.writeText',
    'clipboard.writeImage',
    'attachment.exportFile',
    'routines.list',
    'routines.getLastRun',
  ]) {
    assert.match(slotSrc, new RegExp(method.replace('.', '\\.')))
    assert.match(sandboxSrc, new RegExp(method.replace('.', '\\.')))
  }
  assert.match(slotSrc, /ui\.openSlot/)
  assert.match(slotSrc, /ui\.closeSlot/)
  assert.match(slotSrc, /isBridgeEscapePayload/)
  assert.match(slotSrc, /validateBridgeEscapeMessage/)
})
