import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import { validateMcpAppFramePayload, validateMcpAppRpcEnvelope } from '../../../shared/plugin-bridge.ts'
import { resetPluginFramePoolForTests, pluginFramePool } from '../plugin-frame-pool.ts'
import {
  MCP_APP_INNER_CSP,
  buildMcpAppDoc,
  clampMcpAppHeight,
  mcpUiResourceText,
  resolveMcpAppHostUrl,
  safeMcpAppInitialize,
  serializeForInlineScript,
  type McpAppsRpcResponse,
  type McpCallToolArgs,
} from './mcp-app-confirm.ts'
import {
  McpAppConfirmationController,
  consumeConfirmation,
  dispatchMcpAppMessage,
  type McpAppDispatcherOptions,
} from './mcp-app-rpc.ts'

const here = new URL('.', import.meta.url)
const component = readFileSync(new URL('./McpAppFrame.tsx', here), 'utf8')
const css = readFileSync(new URL('./mcp-app-frame.css', here), 'utf8')
const cardCss = readFileSync(new URL('./plugin-message-card.css', here), 'utf8')
const hostHtml = readFileSync(new URL('../../public/mcp-app-host.html', here), 'utf8')
const languages = ['de', 'es', 'fr', 'it', 'ja', 'ko', 'pt-BR', 'ru', 'zh-Hans', 'zh-Hant']

function dispatcher(overrides: Partial<McpAppDispatcherOptions> = {}) {
  const heights: number[] = []
  const confirmations: Array<{ id: string; rpcId: string | number | null }> = []
  const controller = new McpAppConfirmationController()
  const options: McpAppDispatcherOptions = {
    serverId: 'server-1',
    computerId: 'computer-1',
    botId: 'bot-1',
    resourceUri: 'ui://server/app',
    callTool: async () => ({ ok: true }),
    isAlive: () => true,
    onHeight: (height: number) => heights.push(height),
    onConfirmation: (result, _args, rpcId) => confirmations.push({ id: result.confirmationId, rpcId }),
    getActiveConfirmationId: () => controller.getActiveId(),
    ...overrides,
  }
  return { options, controller, heights, confirmations }
}

function tick(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0))
}

test('static host shell loads through a static URL with both sandboxes and no forbidden permissions', () => {
  assert.match(hostHtml, /<iframe id="mcp-app-inner" sandbox="allow-scripts" referrerpolicy="no-referrer"/)
  assert.match(hostHtml, /default-src 'none'/)
  assert.match(hostHtml, /script-src 'unsafe-inline'/)
  assert.match(hostHtml, /frame-src 'none'/)
  assert.match(hostHtml, /connect-src 'none'/)
  assert.match(hostHtml, /ev\.source === inner\.contentWindow/)
  assert.match(hostHtml, /ev\.source !== window\.parent/)
  assert.match(hostHtml, /window\.parent\.postMessage\(forwarded, '\*'\)/)
  assert.match(hostHtml, /inner\.contentWindow\.postMessage\(message\.response, '\*'\)/)
  assert.doesNotMatch(hostHtml, /allow-same-origin|allow-top-navigation|allow-forms|allow-popups/)
  assert.equal((component.match(/sandbox="allow-scripts"/g) ?? []).length, 1)
  assert.equal((component.match(/referrerPolicy="no-referrer"/g) ?? []).length, 1)
  assert.doesNotMatch(component, /allow-same-origin|allow-top-navigation|allow-forms|allow-popups/)
  assert.match(component, /src=\{hostUrl\}/)
  assert.doesNotMatch(component, /buildOuterShellDoc|srcDoc=\{/)
  assert.equal(resolveMcpAppHostUrl('file:///app/index.html'), 'file:///app/mcp-app-host.html')
  assert.equal(resolveMcpAppHostUrl('https://example.test/index.html'), 'https://example.test/mcp-app-host.html')
})

test('buildMcpAppDoc injects the strict CSP and monitors into the executable third-party HTML', () => {
  const doc = buildMcpAppDoc('<!doctype html><html><head><title>App</title></head><body><h1>Hello</h1></body></html>', '</script><img src=x>')
  assert.match(doc, /<h1>Hello<\/h1>/)
  assert.match(doc, /<title>App<\/title>/)
  assert.ok(doc.includes(`content="${MCP_APP_INNER_CSP}"`))
  assert.match(doc, /securitypolicyviolation/)
  assert.doesNotMatch(doc, /<\/script><img src=x>/)
  assert.equal(serializeForInlineScript('</script>'), '"\\u003c/script\\u003e"')
  assert.match(buildMcpAppDoc('<div>fragment</div>', 'c'), /<!DOCTYPE html><html><head>/)
  assert.match(buildMcpAppDoc('<html><body>no head</body></html>', 'c'), /<html><head><meta http-equiv="Content-Security-Policy"/)
})

test('initialize, size-change, clamp, and UI resource validation behave for real inputs', async () => {
  const info = JSON.stringify(safeMcpAppInitialize())
  assert.match(info, /2026-01-26/)
  assert.doesNotMatch(info, /token|CODYNC_HOME|\/Users\/|\/home\//i)
  const { options, heights } = dispatcher()
  assert.deepEqual(await dispatchMcpAppMessage({ jsonrpc: '2.0', id: 1, method: 'ui/initialize', params: {} }, options), {
    jsonrpc: '2.0',
    id: 1,
    result: { protocolVersion: '2026-01-26', capabilities: { sizeChange: true, toolCall: true }, hostInfo: { name: 'Codync Desktop' } },
  })
  assert.deepEqual(await dispatchMcpAppMessage({ jsonrpc: '2.0', id: 2, method: 'ui/size-change', params: { height: 999 } }, options), {
    jsonrpc: '2.0',
    id: 2,
    result: { ok: true, height: 360 },
  })
  assert.deepEqual(heights, [360])
  assert.equal(clampMcpAppHeight(-10), 180)
  assert.equal(clampMcpAppHeight(240), 240)
  assert.equal(clampMcpAppHeight(999), 360)
  assert.equal(clampMcpAppHeight(NaN), 180)
  assert.deepEqual(mcpUiResourceText({ contents: [] }), { ok: false, reason: 'load' })
  assert.deepEqual(mcpUiResourceText({ contents: [{ mimeType: 'text/plain', text: '<html></html>' }] }), { ok: false, reason: 'load' })
  assert.deepEqual(mcpUiResourceText({ contents: [{ mimeType: 'text/html', text: '<html>' + 'x'.repeat(2 * 1024 * 1024 + 1) }] }), { ok: false, reason: 'large' })
  assert.deepEqual(mcpUiResourceText({ contents: [{ mimeType: 'text/html', text: '  \n<!doctype html><html></html>' }] }), { ok: true, html: '  \n<!doctype html><html></html>' })
  assert.deepEqual(mcpUiResourceText({ contents: [{ mimeType: 'text/html+mcp', text: '<!-- fragment -->' }] }), { ok: true, html: '<!-- fragment -->' })
  assert.deepEqual(mcpUiResourceText({ contents: [{ mimeType: 'text/html', text: '<!doctype html>' }] }), { ok: false, reason: 'load' })
})

test('JSON-RPC envelope and method allowlist are separate gates; unknown methods return 405', async () => {
  for (const method of ['plugin.call', 'storage.set', 'ui/call-tool']) {
    const request = { jsonrpc: '2.0', id: 7, method, params: {} }
    const envelope = validateMcpAppRpcEnvelope(request)
    assert.equal(envelope?.method, method)
    assert.equal(envelope?.isNotification, false)
    assert.equal(validateMcpAppFramePayload(request), null)
    const { options } = dispatcher()
    assert.deepEqual(await dispatchMcpAppMessage(request as never, options), {
      jsonrpc: '2.0',
      id: 7,
      error: { code: 405, message: 'Unsupported MCP App method' },
    })
  }
  assert.equal(validateMcpAppRpcEnvelope({ jsonrpc: '1.0', id: 1, method: 'ui/initialize' }), null)
  assert.equal(validateMcpAppRpcEnvelope({ jsonrpc: '2.0', id: {}, method: 'ui/initialize' }), null)
  const notification = { jsonrpc: '2.0', method: 'plugin.call', params: {} }
  const validated = validateMcpAppRpcEnvelope(notification)!
  assert.equal(validated.isNotification, true)
  assert.equal(validated.id, null)
  const { options } = dispatcher()
  assert.equal(await dispatchMcpAppMessage(validated, options), undefined)
  const explicitNullId = await dispatchMcpAppMessage({ jsonrpc: '2.0', id: null, method: 'plugin.call', params: {} } as never, options)
  assert.equal(explicitNullId?.error?.code, 405)
})

test('tools/call supports params.name and params.tool; readonly calls pass through', async () => {
  for (const field of ['name', 'tool']) {
    const seen: unknown[] = []
    const { options } = dispatcher({
      callTool: async (args) => { seen.push(args); return { content: [{ type: 'text', text: 'ok' }] } },
    })
    const response = await dispatchMcpAppMessage({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { [field]: 'read_file', arguments: { path: '/tmp/a' } } }, options)
    assert.equal((response?.result as { content?: Array<{ text?: string }> } | undefined)?.content?.[0]?.text, 'ok')
    assert.equal((seen[0] as { tool: string }).tool, 'read_file')
    assert.deepEqual((seen[0] as { arguments: unknown }).arguments, { path: '/tmp/a' })
  }
})

test('write tool first call suspends, concurrent second gets 409, allow-once is single-use', async () => {
  const calls: Array<Record<string, unknown>> = []
  const responses: McpAppsRpcResponse[] = []
  const controller = new McpAppConfirmationController()
  const request = { jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name: 'write_file', arguments: { path: '/tmp/a' } } }
  const options: McpAppDispatcherOptions = {
    serverId: 'server-1', computerId: 'c', botId: 'b', resourceUri: 'ui://s/app',
    callTool: async (args: McpCallToolArgs) => { calls.push(args as unknown as Record<string, unknown>); return { confirmationRequired: true, confirmationId: 'confirm-1', serverId: 'server-1', expiresInSec: 60 } },
    isAlive: () => true,
    onHeight: () => {},
    onConfirmation: (result, args, rpcId) => {
      controller.add(result, args, rpcId, (response) => responses.push(response), 'frame')
    },
    getActiveConfirmationId: () => controller.getActiveId(),
  }
  const first = await dispatchMcpAppMessage(request as never, options)
  assert.equal(first, undefined)
  assert.equal(controller.getActive()?.id, 'confirm-1')
  const second = await dispatchMcpAppMessage(request as never, options)
  assert.equal(second?.error?.code, 409)
  assert.equal(calls.length, 1)
  const callTool = async (args: McpCallToolArgs) => { calls.push(args as unknown as Record<string, unknown>); return { ok: true } }
  controller.allowOnce('confirm-1', callTool, () => true)
  await tick()
  assert.equal(calls.length, 2)
  assert.equal(calls[1]?.confirmationId, 'confirm-1')
  assert.equal(responses.length, 1)
  controller.allowOnce('confirm-1', callTool, () => true)
  await tick()
  assert.equal(calls.length, 2)
  assert.equal(responses.length, 1)
})

test('deny, timeout, LRU eviction, and dead frames never call Host again', async () => {
  const calls: unknown[] = []
  const responses: Array<McpAppsRpcResponse & { error?: { code: number } }> = []
  const mk = () => {
    const controller = new McpAppConfirmationController()
    const add = (id: string, expiresAt: number) => {
      controller.add(
        { confirmationRequired: true, confirmationId: id },
        { serverId: 's', tool: 'write', arguments: {}, confirmationId: null, origin: { botId: 'b', resourceUri: 'ui://s/a' } },
        1,
        (response) => responses.push(response),
        'frame',
      )
      const pending = controller.getPending(id)!
      pending.expiresAt = expiresAt
    }
    return { controller, add }
  }
  let state = mk()
  state.add('deny', Date.now() + 60000)
  state.controller.deny('deny')
  assert.equal(responses.at(-1)?.error?.code, 403)
  state = mk()
  state.add('timeout', Date.now() - 1)
  state.controller.expire(Date.now())
  assert.equal(responses.at(-1)?.error?.code, 408)
  state = mk()
  state.add('evict', Date.now() + 60000)
  state.controller.clearFrame('frame', 409, 'MCP app was paused')
  assert.equal(responses.at(-1)?.error?.code, 409)
  state = mk()
  state.add('dead', Date.now() + 60000)
  state.controller.allowOnce('dead', async (args) => { calls.push(args); return {} }, () => false)
  await tick()
  assert.equal(calls.length, 0)
  const { options } = dispatcher({ callTool: async () => ({ ok: true }), isAlive: () => false })
  assert.equal(await dispatchMcpAppMessage({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { tool: 'read' } }, options), undefined)
})

test('a confirmation opened in one frame blocks tool calls in every frame', async () => {
  const controller = new McpAppConfirmationController()
  const args: McpCallToolArgs = { serverId: 's', tool: 'write', arguments: {}, confirmationId: null, origin: { botId: 'b', resourceUri: 'ui://s/a' } }
  const responses: McpAppsRpcResponse[] = []
  controller.add({ confirmationRequired: true, confirmationId: 'global' }, args, 1, (response) => responses.push(response), 'frame-a')
  assert.equal(controller.getActiveForFrame('frame-b'), null)
  const { options } = dispatcher({ getActiveConfirmationId: () => controller.getActiveId() })
  const blocked = await dispatchMcpAppMessage({ jsonrpc: '2.0', id: 2, method: 'tools/call', params: { tool: 'write' } }, options)
  assert.equal(blocked?.error?.code, 409)
  controller.clearFrame('frame-a', 409, 'MCP app was paused')
  assert.equal(responses.at(-1)?.error?.code, 409)
  assert.equal(controller.getActiveId(), null)
})

test('consuming a confirmation twice or after eviction can never reach Host twice', () => {
  const controller = new McpAppConfirmationController()
  const responses: McpAppsRpcResponse[] = []
  const args: McpCallToolArgs = { serverId: 's', tool: 'write', arguments: {}, confirmationId: null, origin: { botId: 'b', resourceUri: 'ui://s/a' } }
  const add = (id: string) => controller.add({ confirmationRequired: true, confirmationId: id }, args, 1, (response) => responses.push(response), 'frame')
  add('once')
  assert.ok(consumeConfirmation('once', controller))
  assert.equal(consumeConfirmation('once', controller), undefined)
  add('evicted')
  controller.clearFrame('frame', 409, 'MCP app was paused')
  assert.equal(consumeConfirmation('evicted', controller), undefined)
})

test('frame pool eviction unmounts the iframe and restore reacquires the LRU budget', () => {
  resetPluginFramePoolForTests()
  const key = 'computer:bot:mcp-app:s:entry:ui://s/app'
  pluginFramePool.acquire(key)
  assert.equal(pluginFramePool.list().includes(key), true)
  assert.match(component, /pluginFramePool\.onEvict\(frameKey/)
  assert.match(component, /setSuspended\(true\)/)
  assert.match(component, /pluginFramePool\.acquire\(frameKey\)[\s\S]*setRendering/)
  assert.match(component, /: !suspended \? \(/)
  assert.match(component, /generationRef\.current \+= 1/)
  assert.match(component, /generation !== generationRef\.current \|\| !aliveRef\.current/)
  assert.match(component, /if \(generation !== frame\.current\) throw new Error\('MCP app frame is no longer active'\)/)
  resetPluginFramePoolForTests()
})

test('CSS keeps confirmation visible and uses no filled primary action', () => {
  assert.match(css, /\.mcp-app-frame\.plugin-message-card-frame\s*\{\s*max-height:\s*none;\s*overflow:\s*visible;/)
  assert.match(css, /\.mcp-app-iframe\s*\{[^}]*max-height:\s*360px;[^}]*overflow:\s*hidden;/)
  assert.doesNotMatch(css, /\.mcp-app-confirm[^{]*\{[^}]*max-height:/)
  assert.doesNotMatch(component, /kind="primary"/)
  assert.doesNotMatch(css, /accent-fill/)
  assert.match(css, /\.mcp-app-confirm-actions\s*\{[^}]*display:\s*flex;/)
  for (const sheet of [css, cardCss]) {
    assert.doesNotMatch(sheet, /margin:\s*-/)
    assert.doesNotMatch(sheet, /\b(?:6|10|14)px\b/)
  }
})

test('ten language catalogs agree on keys and all Step 4B keys are translated', () => {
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
    for (const [key, value] of Object.entries(catalog)) {
      assert.ok(value.length > 0, `${key} is empty`)
    }
    for (const key of keys) {
      assert.equal(typeof catalog[key], 'string', key)
      assert.ok(catalog[key].length > 0, key)
      assert.notEqual(catalog[key], key)
    }
  }
})
