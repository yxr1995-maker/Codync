import assert from 'node:assert/strict'
import ts from 'typescript'
import { existsSync, readFileSync } from 'node:fs'
import { registerHooks } from 'node:module'
import { test } from 'node:test'
import type { HostEvent, HostTransport } from '../client/host-client'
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

const storage = new Map<string, string>()
const calls = {
  list: [] as Array<{ computerId: string; sinceRev?: number }>,
  invalidated: [] as Array<{ computerId: string; pluginId?: string }>,
  noted: [] as Array<{ computerId: string; count: number }>,
  registered: [] as Array<{ computerId: string }>,
}

let listResponse: { unchanged: true } | { rev: number; plugins: PluginSummary[] } = { rev: 1, plugins: [] }

Object.assign(globalThis, {
  localStorage: {
    getItem: (k: string) => storage.get(k) ?? null,
    setItem: (k: string, v: string) => void storage.set(k, v),
    removeItem: (k: string) => void storage.delete(k),
  },
  window: {
    codync: {
      appVersion: '2.56.0',
      plugins: {
        registerTarget: (computerId: string) => void calls.registered.push({ computerId }),
        unregisterTarget: () => {},
        noteSnapshot: (computerId: string, plugins: PluginSummary[]) =>
          void calls.noted.push({ computerId, count: plugins.length }),
        activateFrame: () => {},
        invalidateSession: (computerId: string, pluginId?: string) =>
          void calls.invalidated.push({ computerId, pluginId }),
        list: async (computerId: string, sinceRev?: number) => {
          calls.list.push({ computerId, sinceRev })
          return listResponse
        },
        action: async () => ({}),
        bridgeCall: async () => ({}),
        openExternal: () => {},
      },
    },
  },
})

const { BotSync } = await import('./bot-sync.ts')
const { parseEvent } = await import('../client/host-client.ts')

const samplePlugin = (overrides: Partial<PluginSummary> = {}): PluginSummary => ({
  id: 'org-chart',
  name: 'Org Chart',
  version: '0.1.0',
  apiVersion: '1.0',
  state: 'running',
  enabled: true,
  scopes: ['bots:read'],
  slots: [{ slot: 'main-nav', title: 'Org Chart', icon: 'flowchart', entry: 'index.html' }],
  ui: { entry: 'index.html', bundleHash: 'hash-v1', slots: ['main-nav'] },
  crashCount: 0,
  lastError: null,
  ...overrides,
})

function makeSync() {
  const transport: HostTransport = {
    route: 'loopback',
    pluginTarget: () => ({ kind: 'loopback', baseURL: 'http://127.0.0.1:19999', token: 'tok' }),
    call: () => new Promise(() => {}),
    stream: () => () => {},
  }
  const store = new BotSync({ id: 'c1', name: 'Mac', signKey: '', urls: [] }, true, () => transport, '2.56.0')
  Object.defineProperty(store, 'client', { value: { transport } })
  const receive = (event: HostEvent) => (store as unknown as { apply(e: HostEvent): void }).apply(event)
  return { store, receive }
}

test('parseEvent parses hello.pluginsRev, plugins.snapshot, and plugins.changed', () => {
  const hello = parseEvent(
    JSON.stringify({
      type: 'hello',
      hostId: 'h1',
      rev: 5,
      pluginsRev: 4,
      pluginCapabilities: ['bridge/v1'],
      usage: { providers: [] },
    }),
  )
  assert.equal(hello?.type, 'hello')
  if (hello?.type === 'hello') {
    assert.equal(hello.pluginsRev, 4)
    assert.deepEqual(hello.pluginCapabilities, ['bridge/v1'])
  }

  const snap = parseEvent(
    JSON.stringify({
      type: 'plugins.snapshot',
      rev: 7,
      plugins: [samplePlugin()],
    }),
  )
  assert.equal(snap?.type, 'pluginsSnapshot')
  if (snap?.type === 'pluginsSnapshot') {
    assert.equal(snap.rev, 7)
    assert.equal(snap.plugins[0]?.id, 'org-chart')
  }

  const changed = parseEvent(
    JSON.stringify({
      type: 'plugins.changed',
      rev: 8,
      pluginId: 'org-chart',
      state: 'disabled',
    }),
  )
  assert.equal(changed?.type, 'pluginsChanged')
  if (changed?.type === 'pluginsChanged') {
    assert.equal(changed.rev, 8)
    assert.equal(changed.pluginId, 'org-chart')
    assert.equal(changed.state, 'disabled')
  }
})

test('BotSync incremental syncPlugins handles 304 unchanged and invalidates sessions on disable or hash change', async () => {
  calls.list.length = 0
  calls.invalidated.length = 0
  calls.noted.length = 0

  const { store, receive } = makeSync()
  listResponse = { rev: 2, plugins: [samplePlugin()] }
  await store.syncPlugins()
  assert.equal(store.pluginsLoaded, true)
  assert.equal(store.pluginsRev, 2)
  assert.equal(store.plugins.length, 1)
  assert.equal(calls.list[0]?.sinceRev, undefined)

  // Subsequent sync passes `sinceRev: 2` and preserves plugins when 304 unchanged.
  listResponse = { unchanged: true }
  await store.syncPlugins()
  assert.equal(calls.list[1]?.sinceRev, 2)
  assert.equal(store.plugins.length, 1)

  // SSE plugins.changed -> disabled immediately invalidates bridge session.
  const disabledEvent = parseEvent(
    JSON.stringify({ type: 'plugins.changed', rev: 3, pluginId: 'org-chart', state: 'disabled', plugin: samplePlugin({ state: 'disabled' }) }),
  )
  assert.ok(disabledEvent)
  receive(disabledEvent)
  assert.equal(store.plugins[0]?.state, 'disabled')
  assert.ok(calls.invalidated.some((i) => i.computerId === 'c1' && i.pluginId === 'org-chart'))

  // SSE plugins.snapshot with new bundleHash also invalidates prior session.
  calls.invalidated.length = 0
  receive({ type: 'pluginsSnapshot', rev: 4, plugins: [samplePlugin({ state: 'running', ui: { entry: 'index.html', bundleHash: 'hash-v2', slots: ['main-nav'] } })] })
  receive({ type: 'pluginsSnapshot', rev: 5, plugins: [samplePlugin({ state: 'running', ui: { entry: 'index.html', bundleHash: 'hash-v3', slots: ['main-nav'] } })] })
  assert.ok(calls.invalidated.some((i) => i.computerId === 'c1' && i.pluginId === 'org-chart'))
})
