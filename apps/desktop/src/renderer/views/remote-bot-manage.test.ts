import assert from 'node:assert/strict'
import { existsSync, readFileSync } from 'node:fs'
import { registerHooks } from 'node:module'
import { afterEach, test } from 'node:test'
import ts from 'typescript'
import { normalizeBot } from '../../shared/models.ts'
import type { NetworkView } from '../../shared/network.ts'
import { parseRemoteAddress, remoteDirectory } from '../lib/remote-members.ts'

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier.startsWith('@shared/')) {
      return nextResolve(new URL(`../../shared/${specifier.slice(8)}.ts`, import.meta.url).href, context)
    }
    if (specifier === 'react' || specifier === 'react/jsx-runtime' || specifier === 'react-dom') {
      return { url: `stub:${specifier}`, shortCircuit: true }
    }
    if (specifier.endsWith('.css') || /\.(svg|png|webp|jpg)(\?.*)?$/.test(specifier)) {
      return { url: `css-stub:${encodeURIComponent(specifier)}`, shortCircuit: true }
    }
    if ((specifier.startsWith('./') || specifier.startsWith('../')) && !/\.[a-z]+$/i.test(specifier)) {
      for (const ext of ['.ts', '.tsx']) {
        const url = new URL(`${specifier}${ext}`, context.parentURL).href
        if (existsSync(new URL(url))) return nextResolve(url, context)
      }
    }
    return nextResolve(specifier, context)
  },
  load(url, context, nextLoad) {
    if (url === 'stub:react') {
      return {
        format: 'module',
        shortCircuit: true,
        source: `
          export const createContext = () => ({ Provider: () => null })
          export const createElement = (type, props, ...children) => ({ type, props: { ...props, children } })
          export const createRef = () => ({ current: null })
          export const Activity = Symbol('Activity')
          export const useContext = () => null
          export const useState = (v) => [typeof v === 'function' ? v() : v, () => {}]
          export const useEffect = () => {}
          export const useEffectEvent = (fn) => fn
          export const useLayoutEffect = () => {}
          export const useCallback = (fn) => fn
          export const useDebugValue = () => {}
          export const useImperativeHandle = () => {}
          export const useMemo = (fn) => fn()
          export const useRef = (v) => ({ current: v })
          export const useId = () => 'id'
          export const memo = (c) => c
          export const useSyncExternalStore = (_sub, getSnap) => getSnap()
          export const useInsertionEffect = () => {}
          export const useDeferredValue = (v) => v
          export const useTransition = () => [false, (fn) => fn()]
          export const forwardRef = (c) => c
          export const cloneElement = (el) => el
          export const isValidElement = () => false
          export const Children = { toArray: (c) => (Array.isArray(c) ? c : [c]) }
          export const Fragment = Symbol('Fragment')
        `,
      }
    }
    if (url === 'stub:react/jsx-runtime') {
      return {
        format: 'module',
        shortCircuit: true,
        source: `
          export const Fragment = Symbol('Fragment')
          export const jsx = (type, props) => ({ type, props })
          export const jsxs = (type, props) => ({ type, props })
        `,
      }
    }
    if (url === 'stub:react-dom') {
      return { format: 'module', shortCircuit: true, source: 'export const createPortal = (c) => c; export const flushSync = (fn) => fn();' }
    }
    if (url === 'stub:lucide') {
      return { format: 'module', shortCircuit: true, source: 'export default new Proxy({}, { get: () => [] })' }
    }
    if (url.startsWith('css-stub:')) {
      return { format: 'module', shortCircuit: true, source: 'export default {}' }
    }
    if ((url.endsWith('.ts') || url.endsWith('.tsx')) && url.includes('/src/')) {
      const text = readFileSync(new URL(url), 'utf8').replaceAll('import.meta.glob', '(() => ({}))')
      const out = ts.transpileModule(text, {
        compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022, jsx: url.endsWith('.tsx') ? ts.JsxEmit.ReactJSX : ts.JsxEmit.None },
      })
      return { format: 'module', shortCircuit: true, source: out.outputText }
    }
    return nextLoad(url, context)
  },
})

// Minimal global shims for importing BotStore under Node test runner.
if (!(globalThis as Record<string, unknown>).document) {
  ;(globalThis as Record<string, unknown>).document = {
    createElement: () => ({ getContext: () => ({ fillRect() {}, clearRect() {}, measureText: () => ({ width: 0 }) }) }),
    documentElement: { classList: { add() {}, remove() {} } },
    addEventListener() {},
    removeEventListener() {},
  }
}
if (!(globalThis as Record<string, unknown>).window) {
  ;(globalThis as Record<string, unknown>).window = {
    codync: { appVersion: '2.57.2' },
    matchMedia: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }),
    addEventListener() {},
    removeEventListener() {},
  }
}
{
  const mem = new Map<string, string>()
  const storage = {
    getItem: (k: string) => mem.get(k) ?? null,
    setItem: (k: string, v: string) => { mem.set(k, v) },
    removeItem: (k: string) => { mem.delete(k) },
  }
  Object.defineProperty(globalThis, 'localStorage', { value: storage, configurable: true, writable: true })
}

const { BotStore, isRemoteHostOnline, resolveRemoteBotTargetId } = await import('../store/bot-store.ts')
const { resolveBotSourceMeta } = await import('./BotRow.tsx')
const { applyRemoteSummaryToDraft } = await import('./bots/BotEditorView.tsx')
const { visibleRemoteDirectoryEntries } = await import('./BotRoster.tsx')

function networkFixture(opts: { online?: boolean; multiNetwork?: boolean } = {}): NetworkView {
  const online = opts.online ?? true
  const networks = [
    {
      id: 'net-home',
      name: 'home',
      computer: 'mac-studio',
      role: 'owner' as const,
      canInvite: true,
      canRecover: true,
      connector: 'private',
      computers: [
        { id: 'c-local', name: 'mac-studio', me: true, online: true, role: 'owner' as const, canRemove: false, canPromote: false, agents: [] },
        {
          id: 'c-sj',
          name: 'sj-node',
          me: false,
          online,
          role: 'member' as const,
          canRemove: true,
          canPromote: false,
          agents: [
            { id: 'assistant', name: 'Assistant', kind: 'codync' },
            { id: 'worker', name: 'Worker', kind: 'codync' },
          ],
        },
        {
          id: 'c-other',
          name: 'dev-box',
          me: false,
          online: true,
          role: 'member' as const,
          canRemove: true,
          canPromote: false,
          agents: [{ id: 'assistant', name: 'Assistant', kind: 'codync' }],
        },
      ],
      rules: [],
    },
  ]
  if (opts.multiNetwork) {
    networks.push({
      id: 'net-office',
      name: 'office',
      computer: 'mac-studio',
      role: 'owner' as const,
      canInvite: false,
      canRecover: false,
      connector: 'private',
      computers: [
        { id: 'c-local-2', name: 'mac-studio', me: true, online: true, role: 'owner' as const, canRemove: false, canPromote: false, agents: [] },
        {
          id: 'c-sj-office',
          name: 'sj-node',
          me: false,
          online: true,
          role: 'member' as const,
          canRemove: true,
          canPromote: false,
          agents: [{ id: 'assistant', name: 'Assistant', kind: 'codync' }],
        },
      ],
      rules: [],
    })
  }
  return { joined: true, networks, assistants: false, assistantsAvailable: false }
}

const activeStores: InstanceType<typeof BotStore>[] = []
afterEach(() => {
  while (activeStores.length) activeStores.pop()?.retire()
})

function makeStore(calls: Array<{ method: string; args: Record<string, unknown> }>, failWith?: Error) {
  const store = new BotStore(
    { id: 'comp-local', name: 'mac-studio', signKey: '', urls: [] },
    true,
    () => ({}) as never,
    '2.57.2',
  )
  activeStores.push(store)
  const mockClient = {
    async call(method: string, args: Record<string, unknown>) {
      calls.push({ method, args })
      if (failWith) throw failWith
      if (method === 'listRemoteBots') {
        return {
          targetHost: args.targetHost,
          bots: [
            {
              id: 'uuid-assistant-sj',
              handle: 'assistant',
              name: 'Assistant',
              instructions: 'Inspect PRs carefully',
              agent: 'codex',
              model: 'gpt-5',
              modelOptions: { effort: 'high' },
              fallbacks: [{ agent: 'claude', model: 'sonnet' }],
              avatarColor: 'cyan',
              avatarShape: 'hex',
              hidden: false,
              lead: false,
            },
          ],
        }
      }
      if (method === 'updateRemoteBot') {
        return {
          targetHost: args.targetHost,
          handle: 'assistant',
          bot: {
            id: 'uuid-assistant-sj',
            name: args.name,
            instructions: args.description,
            agent: 'codex',
            model: args.model,
            modelOptions: args.modelOptions ?? {},
            fallbacks: args.fallbacks ?? [],
            avatarColor: args.avatarColor,
            avatarShape: args.avatarShape,
            hidden: false,
            lead: false,
          },
        }
      }
      if (method === 'deleteRemoteBot') {
        return {
          deleted: true,
          botId: args.botId,
          handle: 'assistant',
          name: 'Assistant',
          targetHost: args.targetHost,
        }
      }
      throw new Error(`unexpected method ${method}`)
    },
  }
  ;(store as unknown as { client: unknown }).client = mockClient
  ;(store as unknown as { connection: unknown }).connection = { kind: 'online' }
  ;(store as unknown as { ready: () => Promise<unknown> }).ready = async () => mockClient
  store.setNetwork(networkFixture())
  store.bots.set(
    'local-assistant',
    normalizeBot({ id: 'local-assistant', name: 'Assistant', backend: 'claude', description: 'Local bot' }),
  )
  return store
}

test('Node Badge resolves non-local and remote bots cleanly while omitting local single-computer bots', () => {
  assert.equal(resolveBotSourceMeta({ id: 'local-1' }, { isLoopback: true, hostName: 'mac-studio' }, null, true), null)
  assert.deepEqual(resolveBotSourceMeta({ id: 'ssh-1' }, { isLoopback: true, hostName: 'sj-node' }, null, false), {
    computer: 'sj-node',
    fullLabel: 'sj-node',
    isRemote: true,
  })
  assert.deepEqual(resolveBotSourceMeta({ id: 'relay-1' }, { isLoopback: false, hostName: 'studio-b' }), {
    computer: 'studio-b',
    fullLabel: 'studio-b',
    isRemote: true,
  })
  assert.deepEqual(resolveBotSourceMeta({ id: 'assistant@my-long-workstation.office' }, { isLoopback: true, hostName: 'mac-studio' }), {
    computer: 'my-long-workstation',
    network: 'office',
    fullLabel: 'my-long-workstation.office',
    isRemote: true,
  })
  // Multi-network directory entries carry `<comp>.<net>`; badge must not duplicate `.net.net`.
  assert.deepEqual(
    resolveBotSourceMeta(
      { id: 'assistant@sj-node.office' },
      { isLoopback: true, hostName: 'mac-studio' },
      { computer: 'sj-node.office', network: 'office' },
    ),
    { computer: 'sj-node', network: 'office', fullLabel: 'sj-node.office', isRemote: true },
  )
})

test('same-named bots keep distinct targetHost + botId bindings and never mutate local bots', async () => {
  const calls: Array<{ method: string; args: Record<string, unknown> }> = []
  const store = makeStore(calls)

  const listed = await store.listRemoteBots('sj-node')
  assert.equal(listed.length, 1)
  assert.equal(listed[0]?.id, 'uuid-assistant-sj')
  assert.equal(listed[0]?.backend, 'codex')
  assert.equal(listed[0]?.fallbacks[0]?.backend, 'claude')

  assert.throws(() => resolveRemoteBotTargetId('sj-node', 'assistant@dev-box'), /does not belong/i)

  const updated = await store.updateRemoteBot('sj-node', 'assistant@sj-node', {
    id: 'uuid-assistant-sj',
    name: 'Assistant (Remote)',
    description: 'Updated remote instructions',
    backend: 'codex',
    model: 'gpt-5',
    modelOptions: { effort: 'medium' },
    fallbacks: [{ backend: 'claude', model: 'sonnet', modelOptions: {} }],
    avatarColor: 'green',
    avatarShape: 'blob',
    cwd: '',
  })
  assert.equal(updated.name, 'Assistant (Remote)')
  assert.equal(calls[1]?.method, 'updateRemoteBot')
  assert.equal(calls[1]?.args.targetHost, 'sj-node')
  assert.equal(calls[1]?.args.botId, 'uuid-assistant-sj')
  assert.equal(calls.some((c) => c.method === 'updateBot'), false)
  // Local bot with same initial name stays untouched.
  assert.equal(store.bots.get('local-assistant')?.name, 'Assistant')
})

test('remote delete only removes the target bot after remote confirmation and retains state on failure', async () => {
  const failCalls: Array<{ method: string; args: Record<string, unknown> }> = []
  const failingStore = makeStore(failCalls, new Error('Owner denied'))
  await assert.rejects(() => failingStore.deleteRemoteBot('sj-node', 'assistant@sj-node'), /Owner denied/)
  // Still present on sj-node after failure.
  assert.ok(remoteDirectory(failingStore.network).some((e) => e.id === 'assistant@sj-node'))

  const okCalls: Array<{ method: string; args: Record<string, unknown> }> = []
  const okStore = makeStore(okCalls)
  const res = await okStore.deleteRemoteBot('sj-node', 'assistant@sj-node')
  assert.equal(res.deleted, true)
  assert.equal(okCalls[0]?.method, 'deleteRemoteBot')
  assert.equal(okCalls[0]?.args.targetHost, 'sj-node')
  assert.equal(okCalls[0]?.args.botId, 'assistant')
  // Removed from sj-node only; dev-box same-named bot and local bot remain untouched.
  assert.equal(remoteDirectory(okStore.network).some((e) => e.id === 'assistant@sj-node'), false)
  assert.equal(remoteDirectory(okStore.network).some((e) => e.id === 'assistant@dev-box'), true)
  assert.equal(okStore.bots.has('local-assistant'), true)
})

test('isRemoteHostOnline validates peer status and multi-network disambiguation', () => {
  assert.equal(isRemoteHostOnline(networkFixture({ online: true }), 'sj-node'), true)
  assert.equal(isRemoteHostOnline(networkFixture({ online: false }), 'sj-node'), false)
  // Ambiguous across two networks without `.network` qualifier -> false
  assert.equal(isRemoteHostOnline(networkFixture({ multiNetwork: true }), 'sj-node'), false)
  assert.equal(isRemoteHostOnline(networkFixture({ multiNetwork: true }), 'sj-node.office'), true)
})

test('applyRemoteSummaryToDraft hydrates remote setup cleanly without autosave', () => {
  const merged = applyRemoteSummaryToDraft(
    {
      id: 'assistant',
      name: 'Assistant',
      description: '',
      backend: 'codync',
      cwd: '',
      avatarColor: 'blue',
      avatarShape: 'blob',
    },
    {
      id: 'uuid-assistant-sj',
      handle: 'assistant',
      targetHost: 'sj-node',
      name: 'Remote Assistant',
      description: 'Remote prompt',
      backend: 'codex',
      model: 'gpt-5',
      modelOptions: { effort: 'high' },
      fallbacks: [],
      avatarColor: 'orange',
      avatarShape: 'pebble',
      hidden: false,
      lead: false,
    },
  )
  assert.equal(merged.id, 'uuid-assistant-sj')
  assert.equal(merged.description, 'Remote prompt')
  assert.equal(merged.backend, 'codex')
  assert.equal(merged.avatarColor, 'orange')
})

test('Node Badge CSS obeys 4px rhythm, neutral fill, zero border+fill mixing, zero colored dots or negative margins', () => {
  const css = readFileSync(new URL('./chat-window.css', import.meta.url), 'utf8')
  const badgeBlock = css.slice(css.indexOf('.bot-node-badge {'))
  assert.ok(badgeBlock.includes('background: var(--field);'))
  assert.ok(badgeBlock.includes('padding: 4px 8px;'))
  assert.ok(badgeBlock.includes('gap: 4px;'))
  assert.ok(badgeBlock.includes('color: var(--secondary);'))
  assert.ok(badgeBlock.includes('color: var(--tertiary);'))
  assert.equal(/border\s*:/.test(badgeBlock.split('}')[0] ?? ''), false)
  assert.equal(/999px|--radius-pill/.test(badgeBlock), false)
  assert.equal(/margin[^;]*:\s*-\d/.test(badgeBlock), false)
})

test('the roster name keeps a readable floor while the whole host badge never clips and keeps its full-label tooltip', () => {
  const botRowSource = readFileSync(new URL('./BotRow.tsx', import.meta.url), 'utf8')
  const css = readFileSync(new URL('./chat-window.css', import.meta.url), 'utf8')
  const nameBlock = css.slice(css.indexOf('.bot-row-name {'))
  const badgeBlock = css.slice(css.indexOf('.bot-node-badge {'))
  const hostBlock = badgeBlock.slice(badgeBlock.indexOf('.bot-node-badge-host {'))
  const networkBlock = badgeBlock.slice(badgeBlock.indexOf('.bot-node-badge-network {'))
  assert.match(nameBlock, /\.bot-row-name\s*\{[^}]*flex:\s*1 1 auto/s)
  assert.match(nameBlock, /\.bot-row-name\s*\{[^}]*min-width:\s*2\.5em/s)
  assert.match(badgeBlock, /\.bot-node-badge\s*\{[^}]*flex:\s*0 1 auto/s)
  assert.match(hostBlock, /\.bot-node-badge-host\s*\{[^}]*flex:\s*0 0 auto/s)
  assert.equal(/text-overflow:\s*ellipsis/.test(hostBlock.split('}')[0] ?? ''), false)
  assert.equal(/overflow:\s*hidden/.test(hostBlock.split('}')[0] ?? ''), false)
  assert.match(networkBlock, /\.bot-node-badge-network\s*\{[^}]*overflow:\s*hidden/s)
  assert.match(css, /@container\s*\(max-width:\s*210px\)/)
  assert.match(botRowSource, /className="bot-row-name"[^>]*truncate/)
  assert.match(botRowSource, /className="bot-node-badge"\s+title=\{source\.fullLabel\}/)
})

test('all 10 language catalogs translate all remote bot lifecycle phrases cleanly', () => {
  const keys = [
    'Source computer',
    'Save',
    'Saving…',
    'Offline',
    "Couldn't save bot",
    'Delete {name} on {computer}?',
    'Delete bot',
    "Couldn't delete bot",
    'Cancel',
    'Remote bots',
  ]
  const locales = ['de', 'es', 'fr', 'it', 'ja', 'ko', 'pt-BR', 'ru', 'zh-Hans', 'zh-Hant']
  for (const locale of locales) {
    const json = JSON.parse(
      readFileSync(new URL(`../../../../ios/Kit/Sources/CodyncKit/Resources/Languages/${locale}.json`, import.meta.url), 'utf8'),
    ) as Record<string, string>
    for (const key of keys) {
      assert.ok(typeof json[key] === 'string' && json[key].trim().length > 0, `${locale} missing ${key}`)
    }
  }
  assert.ok(parseRemoteAddress('assistant@sj-node.office'))
})

test('visibleRemoteDirectoryEntries excludes SSH-connected hosts and keeps Codync Network peer bots', () => {
  const entries = visibleRemoteDirectoryEntries(networkFixture(), [{ hostName: 'dev-box' }])
  assert.deepEqual(entries.map((e) => e.id), ['assistant@sj-node', 'worker@sj-node'])
})

test('BotEditorView and BotRoster preserve explicit remote save, offline disablement, and post-confirm delete contracts', () => {
  const editorSrc = readFileSync(new URL('./bots/BotEditorView.tsx', import.meta.url), 'utf8')
  const rosterSrc = readFileSync(new URL('./BotRoster.tsx', import.meta.url), 'utf8')
  assert.ok(editorSrc.includes('useFollowSaved(!remote && initial.id'))
  assert.ok(editorSrc.includes('label="Source computer"'))
  assert.ok(editorSrc.includes(".updateRemoteBot(remote.targetHost"))
  assert.ok(editorSrc.includes("Couldn't save bot"))
  assert.ok(editorSrc.includes("disabled={!isValid(draft) || saving || !remoteOnline}"))
  assert.ok(rosterSrc.includes("await networkStore.deleteRemoteBot(confirmDeleteRemote.targetHost, confirmDeleteRemote.botId)"))
  assert.ok(rosterSrc.includes('setConfirmDeleteRemote(null)'))
  assert.ok(rosterSrc.includes('actions={[]}'))
  assert.ok(rosterSrc.includes('cancel={null}'))
  assert.ok(rosterSrc.includes('disabled={deletingRemote || !confirmDeleteOnline}'))
})
