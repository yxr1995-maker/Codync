import assert from 'node:assert/strict'
import { existsSync, readFileSync } from 'node:fs'
import { registerHooks } from 'node:module'
import { test } from 'node:test'
import ts from 'typescript'
import {
  DEFAULT_BROWSER_VIEWPORT,
  MAX_BROWSER_FRAME_DATA_LEN,
  MAX_BROWSER_PASTE_LEN,
  MAX_BROWSER_TEXT_LEN,
  MAX_BROWSER_URL_LEN,
  MOUSE_MOVE_MIN_INTERVAL_MS,
  clampBrowserViewport,
  createMoveRateGate,
  isValidBrowserSessionId,
  mapBrowserKeyEvent,
  mapCanvasPointToViewport,
  normalizeRemoteBrowserUrl,
  parseBrowserCloseResponse,
  parseBrowserFrameAckResponse,
  parseBrowserInputResponse,
  parseBrowserNavigateResponse,
  parseBrowserOpenResponse,
  parseBrowserResizeResponse,
  parseBrowserStatusResponse,
  parseBrowserStreamEvent,
  parseBrowserStreamLine,
  parseBrowserTakeoverResponse,
  usesIsolatedBrowser,
  sanitizeBrowserPasteInput,
  sanitizeBrowserTextInput,
} from './bot-browser.ts'
import { isUnknownMethodError } from './host-error.ts'
import { keyInput, type KeyPress } from '../renderer/lib/screen-input.ts'
import type { HostError, HostTransport } from '../renderer/client/host-client.ts'

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier.startsWith('@shared/')) {
      return nextResolve(new URL(`./${specifier.slice(8)}.ts`, import.meta.url).href, context)
    }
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

const press = (key: string, code: string, keys: Partial<KeyPress> = {}): KeyPress => ({
  key,
  code,
  metaKey: false,
  altKey: false,
  ctrlKey: false,
  shiftKey: false,
  ...keys,
})

test('sessionId validation blocks empty, slashes, traversal, whitespace, and control chars', () => {
  assert.equal(isValidBrowserSessionId('sess-123_abc'), true)
  assert.equal(isValidBrowserSessionId(''), false)
  assert.equal(isValidBrowserSessionId(' sess-1 '), false)
  assert.equal(isValidBrowserSessionId('sess/1'), false)
  assert.equal(isValidBrowserSessionId('sess\\1'), false)
  assert.equal(isValidBrowserSessionId('..'), false)
  assert.equal(isValidBrowserSessionId('a..b'), false)
  assert.equal(isValidBrowserSessionId('sess\u00001'), false)
  assert.equal(isValidBrowserSessionId('sess\n1'), false)
  assert.equal(isValidBrowserSessionId(123), false)
})

test('RPC response parsers validate all 8 frozen contract shapes and reject malformed data', () => {
  assert.deepEqual(
    parseBrowserStatusResponse({
      available: true,
      binary: '/usr/bin/chromium',
      running: true,
      state: 'botActive',
      sessionId: 'sess-1',
      url: 'https://example.com',
      title: 'Example',
    }),
    {
      available: true,
      binary: '/usr/bin/chromium',
      running: true,
      state: 'botActive',
      sessionId: 'sess-1',
      url: 'https://example.com',
      title: 'Example',
    },
  )
  assert.deepEqual(parseBrowserStatusResponse({ available: false, running: false, state: 'idle', sessionId: null }), {
    available: false,
    running: false,
    state: 'idle',
  })
  assert.equal(parseBrowserStatusResponse({ available: true, running: false, state: 'invalidState' }), null)
  assert.equal(parseBrowserStatusResponse({ available: true, running: false, state: 'idle', sessionId: 'bad/id' }), null)
  assert.equal(parseBrowserStatusResponse(null), null)

  assert.deepEqual(
    parseBrowserOpenResponse({
      sessionId: 'sess-2',
      url: 'about:blank',
      title: '',
      state: 'idle',
      viewport: { width: 1280, height: 800 },
    }),
    {
      sessionId: 'sess-2',
      url: 'about:blank',
      title: '',
      state: 'idle',
      viewport: { width: 1280, height: 800 },
    },
  )
  assert.equal(
    parseBrowserOpenResponse({
      sessionId: 'sess-2',
      url: 'about:blank',
      title: '',
      state: 'idle',
      viewport: { width: 0, height: 800 },
    }),
    null,
  )

  assert.deepEqual(parseBrowserNavigateResponse({ url: 'https://example.com', title: 'Example' }), {
    url: 'https://example.com',
    title: 'Example',
  })
  assert.equal(parseBrowserNavigateResponse({ url: 123, title: 'Example' }), null)

  assert.deepEqual(parseBrowserInputResponse({}), {})
  assert.equal(parseBrowserInputResponse('ok'), null)

  assert.deepEqual(parseBrowserResizeResponse({ viewport: { width: 1024, height: 768 } }), {
    viewport: { width: 1024, height: 768 },
  })
  assert.equal(parseBrowserResizeResponse({ viewport: { width: 1024, height: -1 } }), null)

  assert.deepEqual(parseBrowserFrameAckResponse({}), {})
  assert.equal(parseBrowserFrameAckResponse([]), null)

  assert.deepEqual(parseBrowserTakeoverResponse({ state: 'humanTakeover' }), { state: 'humanTakeover' })
  assert.equal(parseBrowserTakeoverResponse({ state: 'other' }), null)

  assert.deepEqual(parseBrowserCloseResponse({}), {})
  assert.equal(parseBrowserCloseResponse(null), null)
})

test('stream event parser accepts valid JPEG frames, meta, closed and rejects non-JPEG or bad lines', () => {
  const validFrame = {
    type: 'frame',
    seq: 42,
    mime: 'image/jpeg',
    data: '/9j/4AAQSkZJRg==',
    w: 1280,
    h: 800,
    ts: 1700000000,
  }
  assert.deepEqual(parseBrowserStreamEvent(validFrame), validFrame)
  assert.deepEqual(parseBrowserStreamLine(JSON.stringify(validFrame)), validFrame)

  assert.equal(parseBrowserStreamEvent({ ...validFrame, mime: 'image/png' }), null)
  assert.equal(parseBrowserStreamEvent({ ...validFrame, mime: 'image/svg+xml' }), null)
  assert.equal(parseBrowserStreamEvent({ ...validFrame, data: '<svg onload=alert(1)>' }), null)
  assert.equal(parseBrowserStreamEvent({ ...validFrame, data: '' }), null)
  assert.equal(
    parseBrowserStreamEvent({ ...validFrame, data: 'A'.repeat(MAX_BROWSER_FRAME_DATA_LEN + 1) }),
    null,
  )
  assert.equal(parseBrowserStreamEvent({ ...validFrame, seq: -1 }), null)
  assert.equal(parseBrowserStreamEvent({ ...validFrame, w: 0 }), null)

  const validMeta = {
    type: 'meta',
    url: 'https://example.com',
    title: 'Example',
    loading: false,
    canGoBack: true,
    canGoForward: false,
    state: 'humanTakeover',
  }
  assert.deepEqual(parseBrowserStreamEvent(validMeta), validMeta)
  assert.equal(parseBrowserStreamEvent({ ...validMeta, loading: 'yes' }), null)

  assert.deepEqual(parseBrowserStreamEvent({ type: 'closed', reason: 'idle_timeout' }), {
    type: 'closed',
    reason: 'idle_timeout',
  })
  assert.equal(parseBrowserStreamEvent({ type: 'closed', reason: 404 }), null)
  assert.equal(parseBrowserStreamEvent({ type: 'unknown' }), null)
  assert.equal(parseBrowserStreamLine('{not-json'), null)
})

test('URL validation enforces http/https/about:blank, auto-upgrades bare domains, and blocks unsafe schemes', () => {
  assert.equal(normalizeRemoteBrowserUrl('https://example.com/login?a=1'), 'https://example.com/login?a=1')
  assert.equal(normalizeRemoteBrowserUrl('http://localhost:3000/app'), 'http://localhost:3000/app')
  assert.equal(normalizeRemoteBrowserUrl('ABOUT:BLANK'), 'about:blank')
  assert.equal(normalizeRemoteBrowserUrl('example.com'), 'https://example.com/')
  assert.equal(normalizeRemoteBrowserUrl('sub.example.com:8443/path?x=1'), 'https://sub.example.com:8443/path?x=1')

  const blocked = [
    '',
    '   ',
    'javascript:alert(1)',
    'JAVASCRIPT:alert(document.cookie)',
    'file:///etc/passwd',
    'chrome://settings',
    'chrome-extension://abcdef/popup.html',
    'data:text/html,<script>alert(1)</script>',
    'blob:https://example.com/123',
    'about:config',
    'about:srcdoc',
    'ftp://example.com/file',
    'view-source:https://example.com',
    'mailto:user@example.com',
    'https://example.com/a b',
    'https://example.com/\u0007',
    'foo..bar.com',
    `https://example.com/${'a'.repeat(MAX_BROWSER_URL_LEN)}`,
  ]
  for (const url of blocked) {
    assert.equal(normalizeRemoteBrowserUrl(url), null, `expected blocked URL: ${url}`)
  }
})

test('viewport clamping and letterboxed canvas coordinate mapping clamp cleanly to [0, w] x [0, h]', () => {
  assert.deepEqual(clampBrowserViewport(100, 8000), { width: 320, height: 800 })
  assert.deepEqual(clampBrowserViewport(1280, 100), { width: 1280, height: 240 })
  assert.deepEqual(clampBrowserViewport(NaN, 800), DEFAULT_BROWSER_VIEWPORT)

  const rect = { left: 100, top: 50, width: 1000, height: 1000 }
  const viewport = { width: 1280, height: 800 }
  // 16:10 image inside 1000x1000 box sits at top 50 + 187.5 = 237.5, height 625
  assert.deepEqual(mapCanvasPointToViewport(600, 550, rect, viewport), { x: 640, y: 400 })
  assert.equal(mapCanvasPointToViewport(600, 100, rect, viewport), null)
  assert.deepEqual(mapCanvasPointToViewport(600, 100, rect, viewport, viewport, { clampOutside: true }), {
    x: 640,
    y: 0,
  })
  assert.deepEqual(mapCanvasPointToViewport(2000, 2000, rect, viewport, viewport, { clampOutside: true }), {
    x: 1280,
    y: 800,
  })
  assert.equal(mapCanvasPointToViewport(100, 100, { left: 0, top: 0, width: 0, height: 500 }, viewport), null)
})

test('input text and paste sanitization strips NUL bytes and caps length without splitting surrogate pairs', () => {
  assert.equal(sanitizeBrowserTextInput('\u0000'), null)
  assert.equal(sanitizeBrowserTextInput('hi\u0000!'), 'hi!')

  const longText = `${'a'.repeat(MAX_BROWSER_TEXT_LEN - 1)}😀tail`
  const sanitized = sanitizeBrowserTextInput(longText)
  assert.ok(sanitized)
  assert.equal(sanitized.length, MAX_BROWSER_TEXT_LEN - 1)
  assert.equal(sanitized.endsWith('a'), true)

  const longPaste = 'x'.repeat(MAX_BROWSER_PASTE_LEN + 50)
  assert.equal(sanitizeBrowserPasteInput(longPaste)?.length, MAX_BROWSER_PASTE_LEN)
})

test('mouse move rate gate throttles 120Hz bursts strictly below 60 req/s', () => {
  const gate = createMoveRateGate(MOUSE_MOVE_MIN_INTERVAL_MS)
  let sent = 0
  for (let t = 0; t < 1000; t += 8) {
    if (gate.canSend(t)) {
      gate.markSent(t)
      sent += 1
    }
  }
  assert.ok(sent < 60 && sent >= 40, `expected < 60 req/s, got ${sent}`)
})

test('keyboard mapping adapts screen-input.ts keys and filters out plain characters / IME', () => {
  assert.deepEqual(mapBrowserKeyEvent({ key: 'Enter', code: 'Enter' }, keyInput(press('Enter', 'Enter'), 'darwin', 'linux')), {
    key: 'Enter',
    code: 'Enter',
    modifiers: [],
  })
  assert.deepEqual(
    mapBrowserKeyEvent(
      { key: 'c', code: 'KeyC' },
      keyInput(press('c', 'KeyC', { metaKey: true }), 'darwin', 'linux'),
    ),
    {
      key: 'c',
      code: 'KeyC',
      modifiers: ['ctrl'],
    },
  )
  assert.equal(mapBrowserKeyEvent({ key: 'a', code: 'KeyA' }, keyInput(press('a', 'KeyA'), 'darwin', 'linux')), null)
  assert.equal(
    mapBrowserKeyEvent({ key: 'Process', code: 'KeyA' }, keyInput(press('Process', 'KeyA', { isComposing: true }), 'darwin', 'linux')),
    null,
  )
})

test('usesIsolatedBrowser selects cloud and remote bots without a user mode switch', () => {
  assert.equal(usesIsolatedBrowser({ isLocalComputer: false, hasCloudPlacement: false, cloudDevice: false, hasRemoteBotAddress: false }), true)
  assert.equal(usesIsolatedBrowser({ isLocalComputer: true, hasCloudPlacement: true, cloudDevice: false, hasRemoteBotAddress: false }), true)
  assert.equal(usesIsolatedBrowser({ isLocalComputer: true, hasCloudPlacement: false, cloudDevice: true, hasRemoteBotAddress: false }), true)
  assert.equal(usesIsolatedBrowser({ isLocalComputer: true, hasCloudPlacement: false, cloudDevice: false, hasRemoteBotAddress: true }), true)
  assert.equal(usesIsolatedBrowser({ isLocalComputer: true, hasCloudPlacement: false, cloudDevice: false, hasRemoteBotAddress: false }), false)
})

test('HostClient browser RPCs and browserStream enforce frozen contract and degrade cleanly on 404', async () => {
  const { HostClient, HostError } = await import('../renderer/client/host-client.ts')

  const calls: { method: string; body: unknown; timeoutMs: number }[] = []
  const streamPaths: string[] = []
  const streamHooks: { onData: ((line: string) => void) | null; onEnd: ((err: HostError | null) => void) | null } = {
    onData: null,
    onEnd: null,
  }

  const transport: HostTransport = {
    async call(method, body, timeoutMs) {
      calls.push({ method, body, timeoutMs })
      switch (method) {
        case 'browserStatus':
          return { available: true, binary: 'chromium', running: false, state: 'idle' }
        case 'browserOpen':
          return {
            sessionId: 'sess-9',
            url: 'https://example.com',
            title: 'Example',
            state: 'idle',
            viewport: { width: 1280, height: 800 },
          }
        case 'browserNavigate':
          return { url: 'https://example.com/next', title: 'Next' }
        case 'browserInput':
          return {}
        case 'browserResize':
          return { viewport: { width: 1024, height: 768 } }
        case 'browserFrameAck':
          return {}
        case 'browserTakeover':
          return { state: 'humanTakeover' }
        case 'browserClose':
          return {}
        default:
          throw new HostError(404, 'Unknown method')
      }
    },
    stream(path, onData, onEnd) {
      streamPaths.push(path)
      streamHooks.onData = onData
      streamHooks.onEnd = onEnd
      return () => {
        streamHooks.onData = null
      }
    },
  }

  const client = new HostClient(transport)
  assert.deepEqual(await client.browserStatus('bot-1'), {
    available: true,
    binary: 'chromium',
    running: false,
    state: 'idle',
  })
  assert.equal((await client.browserOpen({ botId: 'bot-1', width: 1280, height: 800 }))?.sessionId, 'sess-9')
  // The host refuses a height outside 240..=800 and a width outside 320..=1280: each request is clamped before it goes.
  assert.equal((await client.browserOpen({ botId: 'bot-1', width: 4096, height: 900 }))?.sessionId, 'sess-9')
  assert.deepEqual(await client.browserNavigate({ sessionId: 'sess-9', url: 'https://example.com/next' }), {
    url: 'https://example.com/next',
    title: 'Next',
  })
  assert.deepEqual(await client.browserInput('sess-9', { type: 'mouse', kind: 'down', x: 10, y: 20, button: 'left', clickCount: 1 }), {})
  assert.deepEqual(await client.browserResize('sess-9', 1024, 768), { viewport: { width: 1024, height: 768 } })
  assert.deepEqual(await client.browserResize('sess-9', 10, 100), { viewport: { width: 1024, height: 768 } })
  assert.deepEqual(await client.browserFrameAck('sess-9', 1), {})
  assert.deepEqual(await client.browserTakeover({ botId: 'bot-1', sessionId: 'sess-9', on: true }), {
    state: 'humanTakeover',
  })
  assert.deepEqual(await client.browserClose({ sessionId: 'sess-9', stopBrowser: true }), {})

  assert.deepEqual(
    calls.map((c) => [c.method, c.body]),
    [
      ['browserStatus', { botId: 'bot-1' }],
      ['browserOpen', { botId: 'bot-1', width: 1280, height: 800 }],
      ['browserOpen', { botId: 'bot-1', width: 1280, height: 800 }],
      ['browserNavigate', { sessionId: 'sess-9', url: 'https://example.com/next' }],
      ['browserInput', { sessionId: 'sess-9', event: { type: 'mouse', kind: 'down', x: 10, y: 20, button: 'left', clickCount: 1 } }],
      ['browserResize', { sessionId: 'sess-9', width: 1024, height: 768 }],
      ['browserResize', { sessionId: 'sess-9', width: 320, height: 240 }],
      ['browserFrameAck', { sessionId: 'sess-9', seq: 1 }],
      ['browserTakeover', { botId: 'bot-1', sessionId: 'sess-9', on: true }],
      ['browserClose', { sessionId: 'sess-9', stopBrowser: true }],
    ],
  )

  const received: unknown[] = []
  let ended: HostError | null = null
  const stop = client.browserStream('sess-9', (e) => received.push(e), (err) => {
    ended = err
  })
  assert.deepEqual(streamPaths, ['/browser/sess-9'])
  assert.ok(streamHooks.onData && streamHooks.onEnd)
  streamHooks.onData(JSON.stringify({ type: 'frame', seq: 1, mime: 'image/jpeg', data: '/9j/4AAQ', w: 1280, h: 800, ts: 10 }))
  streamHooks.onData(JSON.stringify({ type: 'frame', seq: 2, mime: 'image/png', data: '/9j/4AAQ', w: 1280, h: 800, ts: 11 }))
  streamHooks.onData(JSON.stringify({ type: 'meta', url: 'https://example.com', title: 'Ex', loading: false, canGoBack: false, canGoForward: false, state: 'botActive' }))
  streamHooks.onData('{corrupt')
  streamHooks.onEnd(null)
  stop()

  assert.equal(received.length, 2)
  assert.equal(ended, null)

  let invalidStreamStatus: number | null = null
  client.browserStream('bad/id', () => {}, (err) => {
    invalidStreamStatus = err?.status ?? null
  })
  await new Promise<void>((r) => queueMicrotask(r))
  assert.equal(streamPaths.length, 1)
  assert.equal(invalidStreamStatus, 400)

  const oldClient = new HostClient({
    async call() {
      throw new HostError(404, 'Unknown method')
    },
    stream() {
      return () => {}
    },
  })
  await assert.rejects(() => oldClient.browserStatus('bot-1'), (err: unknown) => isUnknownMethodError(err))
})
