import { constants as fsConstants } from 'node:fs'
import fs from 'node:fs/promises'
import path from 'node:path'
import { app, BrowserWindow, clipboard, ClipboardItem as ElectronClipboardItem, dialog, ipcMain, Menu, nativeImage, protocol, shell, webContents, type MenuItemConstructorOptions, type WebContents } from 'electron'
import type { CallError, PluginHostTarget } from '../shared/ipc'
import type { AttachmentHandle, PluginSummary, PluginsSnapshot } from '../shared/models'
import {
  advanceAttachmentStream,
  ATTACHMENT_CHUNK_BYTES,
  ATTACHMENT_HANDLE_TTL_MS,
  assertAttachmentHandleAccess,
  attachmentChunkBase64,
  attachmentChunkTotalSize,
  attachmentProxyResponseHeaders,
  bridgeSessionKey,
  buildAttachmentHandleUrl,
  guessMimeType,
  matchBridgeSessionPrefix,
  MAX_ATTACHMENT_BYTES,
  mintAttachmentToken,
  parseCodyncVirtualPath,
  shouldAllowPluginFrameNavigation,
  type AttachmentHandleRecord,
} from '../shared/plugin-attachment'
import {
  generateBridgeSdkJs,
  injectBridgeScriptTag,
  isAllowedBridgeMethod,
  isPluginURL,
  isValidPluginId,
  PLUGIN_BRIDGE_SDK_PATH,
  PLUGIN_FRAME_CSP,
  PLUGIN_SCHEME,
} from '../shared/plugin-bridge'
import { generatePluginBaseCss } from '../shared/plugin-base-css'
import {
  classifyChromiumBeforeInputEvent,
  classifyChromiumInputEvent,
  NativeGestureLedger,
  sanitizeContextMenuItems,
  sanitizeContextMenuPoint,
  sanitizeExportFilename,
  validateAndDecodeExportBase64,
  validateAndDecodePngBase64,
  validateClipboardText,
  type SanitizedContextMenuItem,
} from '../shared/plugin-v21'
import type { AccountService } from './account'
import { callChannel } from './channel'

const MAX_ASSET_CACHE = 256

interface CachedAsset {
  bytes: Uint8Array
  contentType: string
  cacheControl: string
}

interface BridgeSession {
  token: string
  bundleHash: string
  scopes: string[]
  expiresAt: number
  botId: string
}

const targets = new Map<string, PluginHostTarget>()
const bundleOwners = new Map<string, string>() // `${pluginId}:${bundleHash}` -> computerId
const activeFrames = new Map<string, { computerId: string; bundleHash: string }>()
const assetCache = new Map<string, CachedAsset>() // `${computerId}:${pluginId}:${bundleHash}:${path}`
const bridgeSessions = new Map<string, BridgeSession>() // `${computerId}:${pluginId}:${botId ?? ''}`
const attachmentHandles = new Map<string, AttachmentHandleRecord>()
const nativeGestureLedger = new NativeGestureLedger()
const gestureTrackedWebContents = new WeakSet<WebContents>()

function isLoopback(url: string): boolean {
  try {
    const host = new URL(url).hostname
    return host === '127.0.0.1' || host === 'localhost' || host === '[::1]'
  } catch {
    return false
  }
}

function invalidateSessionsForPlugin(computerId: string, pluginId: string, predicate?: (session: BridgeSession) => boolean) {
  for (const key of [...bridgeSessions.keys()]) {
    if (!key.startsWith(`${computerId}:${pluginId}:`)) continue
    const session = bridgeSessions.get(key)
    if (!session) continue
    if (predicate && !predicate(session)) continue
    bridgeSessions.delete(key)
  }
}

function recordSnapshotTargets(computerId: string, plugins: readonly PluginSummary[]) {
  for (const plugin of plugins) {
    if (plugin.ui?.bundleHash && isValidPluginId(plugin.id)) {
      bundleOwners.set(`${plugin.id}:${plugin.ui.bundleHash}`, computerId)
    }
    if (plugin.state !== 'running') {
      invalidateSessionsForPlugin(computerId, plugin.id)
    } else {
      invalidateSessionsForPlugin(
        computerId,
        plugin.id,
        (existing) => existing.bundleHash !== (plugin.ui?.bundleHash ?? ''),
      )
    }
  }
}

function clearComputerState(computerId: string) {
  targets.delete(computerId)
  for (const key of bridgeSessions.keys()) {
    if (key.startsWith(`${computerId}:`)) bridgeSessions.delete(key)
  }
  for (const [k, owner] of bundleOwners) {
    if (owner === computerId) bundleOwners.delete(k)
  }
  for (const [pluginId, frame] of activeFrames) {
    if (frame.computerId === computerId) activeFrames.delete(pluginId)
  }
}

function cachePut(key: string, asset: CachedAsset) {
  assetCache.delete(key)
  assetCache.set(key, asset)
  while (assetCache.size > MAX_ASSET_CACHE) {
    const oldest = assetCache.keys().next().value
    if (!oldest) break
    assetCache.delete(oldest)
  }
}

async function fetchHttpJson(url: string, init: RequestInit, timeoutMs: number): Promise<{ status: number; headers: Headers; body: unknown }> {
  let res: Response
  try {
    res = await fetch(url, { ...init, signal: AbortSignal.timeout(timeoutMs) })
  } catch {
    throw { status: 0, message: "Can't reach your computer. Is it on and connected to the internet?" } satisfies CallError
  }
  const text = await res.text()
  if (res.status === 304) return { status: 304, headers: res.headers, body: null }
  if (!res.ok) {
    let message = `Host error ${res.status}`
    try {
      message = (JSON.parse(text) as { error?: string }).error ?? message
    // eslint-disable-next-line no-restricted-syntax -- a body that isn't JSON keeps the status line
    } catch {}
    throw { status: res.status, message } satisfies CallError
  }
  return { status: res.status, headers: res.headers, body: text ? JSON.parse(text) : {} }
}

function targetFor(computerId: string): PluginHostTarget {
  const target = targets.get(computerId)
  if (!target) throw { status: 0, message: 'Host target unavailable.' } satisfies CallError
  return target
}

async function fetchUiAsset(
  account: AccountService,
  computerId: string,
  pluginId: string,
  bundleHash: string,
  assetPath: string,
): Promise<CachedAsset | null> {
  const cacheKey = `${computerId}:${pluginId}:${bundleHash}:${assetPath}`
  const cached = assetCache.get(cacheKey)
  if (cached) {
    // Refresh LRU order.
    cachePut(cacheKey, cached)
    return cached
  }

  const target = targets.get(computerId)
  if (!target) return null

  if (target.kind === 'loopback') {
    if (!isLoopback(target.baseURL)) return null
    const encodedPath = assetPath.split('/').map(encodeURIComponent).join('/')
    const url = `${target.baseURL}/api/plugins/${encodeURIComponent(pluginId)}/ui/${encodeURIComponent(bundleHash)}/${encodedPath}`
    const res = await fetch(url, {
      method: 'GET',
      headers: { Authorization: `Bearer ${target.token}` },
      signal: AbortSignal.timeout(15_000),
    })
    if (!res.ok) return null
    const rawBytes = new Uint8Array(await res.arrayBuffer())
    const contentType = res.headers.get('content-type') || 'application/octet-stream'
    const cacheControl = res.headers.get('cache-control') || 'public, max-age=31536000, immutable'
    const asset = maybeInjectBridge(rawBytes, contentType, cacheControl, bundleHash)
    cachePut(cacheKey, asset)
    return asset
  }

  const ok = (await callChannel(
    account,
    target.computerId,
    target.signKey,
    'pluginUiAsset',
    { id: pluginId, hash: bundleHash, path: assetPath },
    20_000,
  )) as { contentType?: string; cacheControl?: string; body?: string }
  if (!ok || typeof ok.body !== 'string') return null
  const rawBytes = new Uint8Array(Buffer.from(ok.body, 'base64'))
  const contentType = ok.contentType || 'application/octet-stream'
  const cacheControl = ok.cacheControl || 'public, max-age=31536000, immutable'
  const asset = maybeInjectBridge(rawBytes, contentType, cacheControl, bundleHash)
  cachePut(cacheKey, asset)
  return asset
}

function maybeInjectBridge(rawBytes: Uint8Array, contentType: string, cacheControl: string, bundleHash: string): CachedAsset {
  if (contentType.toLowerCase().startsWith('text/html')) {
    const html = new TextDecoder().decode(rawBytes)
    const patched = injectBridgeScriptTag(html, bundleHash)
    return {
      bytes: new TextEncoder().encode(patched),
      contentType,
      cacheControl,
    }
  }
  return { bytes: rawBytes, contentType, cacheControl }
}

async function issueBridgeSession(
  account: AccountService,
  computerId: string,
  pluginId: string,
  expectedHash: string,
  botId?: string | null,
): Promise<BridgeSession> {
  const target = targetFor(computerId)
  const boundBotId = typeof botId === 'string' ? botId : ''
  let issued: { token: string; scopes?: string[]; uiBundleHash?: string | null; expiresAt: number }
  if (target.kind === 'loopback') {
    if (!isLoopback(target.baseURL)) throw { status: 0, message: 'Not a loopback host.' } satisfies CallError
    const qs = boundBotId ? `?botId=${encodeURIComponent(boundBotId)}` : ''
    const res = await fetchHttpJson(
      `${target.baseURL}/api/plugins/${encodeURIComponent(pluginId)}/bridge-token${qs}`,
      { method: 'POST', headers: { Authorization: `Bearer ${target.token}` } },
      15_000,
    )
    issued = res.body as typeof issued
  } else {
    issued = (await callChannel(
      account,
      target.computerId,
      target.signKey,
      'pluginBridgeToken',
      { id: pluginId, ...(boundBotId ? { botId: boundBotId } : {}) },
      15_000,
    )) as typeof issued
  }
  if (!issued?.token) throw { status: 401, message: 'Host did not issue a bridge token.' } satisfies CallError
  const actualHash = issued.uiBundleHash ?? ''
  if (expectedHash && actualHash && actualHash !== expectedHash) {
    throw { status: 409, message: 'Plugin bundle updated; reload required.' } satisfies CallError
  }
  const session: BridgeSession = {
    token: issued.token,
    bundleHash: expectedHash || actualHash,
    scopes: issued.scopes ?? [],
    expiresAt: issued.expiresAt,
    botId: boundBotId,
  }
  bridgeSessions.set(bridgeSessionKey(computerId, pluginId, boundBotId), session)
  return session
}

async function getBridgeSession(
  account: AccountService,
  computerId: string,
  pluginId: string,
  expectedHash: string,
  botId?: string | null,
): Promise<BridgeSession> {
  const key = bridgeSessionKey(computerId, pluginId, botId)
  const existing = bridgeSessions.get(key)
  if (existing && existing.bundleHash === expectedHash && Date.now() < existing.expiresAt - 30_000) {
    return existing
  }
  return issueBridgeSession(account, computerId, pluginId, expectedHash, botId)
}

function mapBridgeMethodToHost(method: string, params: Record<string, unknown>): { hostMethod: string; hostParams: Record<string, unknown>; unwrap: (v: Record<string, unknown>) => unknown } {
  switch (method) {
    case 'host.getBots':
      return { hostMethod: 'bots.list', hostParams: {}, unwrap: (v) => v.bots ?? [] }
    case 'host.getRoutines':
      return {
        hostMethod: 'routines.list',
        hostParams: typeof params.botId === 'string' && params.botId ? { botId: params.botId } : {},
        unwrap: (v) => v.routines ?? [],
      }
    case 'host.get': {
      const resource = params.resource
      if (resource === 'bots') return { hostMethod: 'bots.list', hostParams: {}, unwrap: (v) => v.bots ?? [] }
      if (resource === 'routines') {
        return {
          hostMethod: 'routines.list',
          hostParams: typeof params.botId === 'string' && params.botId ? { botId: params.botId } : {},
          unwrap: (v) => v.routines ?? [],
        }
      }
      throw { status: 400, message: `Unsupported host resource: ${String(resource)}` } satisfies CallError
    }
    case 'storage.get':
      return {
        hostMethod: 'storage.get',
        hostParams: { key: params.key },
        unwrap: (v) => (v.found ? v.value : null),
      }
    case 'storage.set':
      return {
        hostMethod: 'storage.set',
        hostParams: { key: params.key, value: params.value },
        unwrap: (v) => v,
      }
    case 'storage.remove':
      return {
        hostMethod: 'storage.remove',
        hostParams: { key: params.key },
        unwrap: (v) => v,
      }
    case 'workspaces.list':
      return {
        hostMethod: 'workspaces.list',
        hostParams: {},
        unwrap: (v) => v.workspaces ?? [],
      }
    case 'workspace.listFiles':
      return {
        hostMethod: 'workspace.listFiles',
        hostParams: params,
        unwrap: (v) => v,
      }
    case 'workspace.readText':
      return {
        hostMethod: 'workspace.readText',
        hostParams: params,
        unwrap: (v) => v,
      }
    case 'workspace.readBinary':
      return {
        hostMethod: 'workspace.readBinary',
        hostParams: params,
        unwrap: (v) => v,
      }
    case 'workspace.writeText':
      return {
        hostMethod: 'workspace.writeText',
        hostParams: params,
        unwrap: (v) => v,
      }
    case 'workspace.stat':
    case 'workspace.watch':
    case 'workspace.unwatch':
    case 'chat.searchMessages':
    case 'chat.jumpToMessage':
    case 'chat.annotations.list':
    case 'chat.annotations.save':
    case 'chat.annotations.delete':
    case 'group.getContext':
    case 'group.listMembers':
    case 'group.listSharedFiles':
    case 'routines.list':
    case 'routines.getLastRun':
      return {
        hostMethod: method,
        hostParams: params,
        unwrap: (v) => v,
      }
    case 'plugin.call':
      return {
        hostMethod: 'plugin.call',
        hostParams: {
          method: params.method,
          params: typeof params.params === 'object' && params.params !== null && !Array.isArray(params.params) ? params.params : {},
        },
        unwrap: (v) => ('result' in v ? v.result : null),
      }
    case 'storage.list':
      return {
        hostMethod: 'storage.list',
        hostParams: {},
        unwrap: (v) => v.keys ?? [],
      }
    case 'attachment.listRecent':
      return {
        hostMethod: 'attachments.list',
        hostParams: params,
        unwrap: (v) => v.attachments ?? [],
      }
    case 'settings.get':
      return {
        hostMethod: 'settings.get',
        hostParams: params,
        unwrap: (v) => ('value' in v ? v.value : v),
      }
    case 'settings.set':
      return {
        hostMethod: 'settings.set',
        hostParams: params,
        unwrap: (v) => v,
      }
    default:
      throw { status: 400, message: `Unsupported bridge method: ${method}` } satisfies CallError
  }
}

function resolveBridgeBotId(params: Record<string, unknown>, fallback?: string | null): string {
  if (typeof params.botId === 'string' && params.botId.trim()) return params.botId.trim()
  if (typeof params.bot_id === 'string' && params.bot_id.trim()) return params.bot_id.trim()
  return typeof fallback === 'string' ? fallback : ''
}

async function invokeBridgeHostMethod(
  account: AccountService,
  computerId: string,
  session: BridgeSession,
  hostMethod: string,
  hostParams: Record<string, unknown>,
): Promise<Record<string, unknown>> {
  const target = targetFor(computerId)
  if (target.kind === 'loopback') {
    if (!isLoopback(target.baseURL)) throw { status: 0, message: 'Not a loopback host.' } satisfies CallError
    const res = await fetchHttpJson(
      `${target.baseURL}/api/plugins/bridge/call`,
      {
        method: 'POST',
        headers: {
          Authorization: `Bridge ${session.token}`,
          'Content-Type': 'application/json',
        },
        body: JSON.stringify({ method: hostMethod, params: hostParams }),
      },
      20_000,
    )
    return (res.body ?? {}) as Record<string, unknown>
  }
  return (await callChannel(
    account,
    target.computerId,
    target.signKey,
    'pluginBridgeCall',
    { token: session.token, method: hostMethod, params: hostParams },
    20_000,
  )) as Record<string, unknown>
}

async function issueAttachmentHandle(
  account: AccountService,
  computerId: string,
  pluginId: string,
  uiHash: string,
  params: Record<string, unknown>,
  boundBotId?: string | null,
): Promise<AttachmentHandle> {
  const botId = resolveBridgeBotId(params, boundBotId)
  if (!botId) throw { status: 400, message: '`botId` is required' } satisfies CallError
  const source = typeof params.source === 'string' && params.source ? params.source : 'uploads'
  const id = typeof params.id === 'string' ? params.id : typeof params.attachmentId === 'string' ? params.attachmentId : ''
  const entryId = typeof params.entryId === 'string' ? params.entryId : typeof params.entry_id === 'string' ? params.entry_id : ''
  if (!id) throw { status: 400, message: '`id` is required' } satisfies CallError
  if (!entryId) throw { status: 400, message: '`entryId` is required' } satisfies CallError

  const session = await getBridgeSession(account, computerId, pluginId, uiHash, botId)
  // Probe first byte to validate ownership + pull metadata without transferring the whole file.
  const probe = await invokeBridgeHostMethod(account, computerId, session, 'attachment.readChunk', {
    botId,
    source,
    id,
    entryId,
    offset: 0,
    length: 1,
  })
  const name = typeof probe.name === 'string' && probe.name ? probe.name : id
  const size = attachmentChunkTotalSize(probe)
  if (size > MAX_ATTACHMENT_BYTES) throw { status: 403, message: 'Attachment exceeds 32 MiB limit' } satisfies CallError
  const mimeType = typeof probe.mimeType === 'string' && probe.mimeType ? probe.mimeType : guessMimeType(name)
  const token = mintAttachmentToken()
  const expiresAt = Date.now() + ATTACHMENT_HANDLE_TTL_MS
  attachmentHandles.set(token, {
    token,
    pluginId,
    computerId,
    botId,
    source,
    id,
    entryId,
    name,
    size,
    mimeType,
    expiresAt,
  })
  return {
    url: buildAttachmentHandleUrl(pluginId, token),
    name,
    size,
    mimeType,
    expiresAt,
    source,
    id,
    entryId,
    botId,
  }
}

async function streamAttachmentHandle(
  account: AccountService,
  pluginId: string,
  token: string,
): Promise<Response> {
  const access = assertAttachmentHandleAccess(attachmentHandles.get(token), pluginId)
  if (!access.ok) return new Response(access.message, { status: access.status })
  const record = access.record
  const session = await getBridgeSession(account, record.computerId, pluginId, '', record.botId)

  let offset = 0
  let totalBytes = 0
  const stream = new ReadableStream<Uint8Array>({
    async pull(controller) {
      try {
        if (offset >= record.size || totalBytes >= MAX_ATTACHMENT_BYTES) {
          controller.close()
          return
        }
        const length = Math.min(ATTACHMENT_CHUNK_BYTES, MAX_ATTACHMENT_BYTES - totalBytes, Math.max(record.size - offset, 1))
        const chunk = await invokeBridgeHostMethod(account, record.computerId, session, 'attachment.readChunk', {
          botId: record.botId,
          source: record.source,
          id: record.id,
          entryId: record.entryId,
          offset,
          length,
        })
        const data = attachmentChunkBase64(chunk) ?? ''
        const bytes = data ? new Uint8Array(Buffer.from(data, 'base64')) : new Uint8Array()
        const advance = advanceAttachmentStream({
          offset,
          totalBytes,
          decoded: bytes,
          recordSize: record.size,
          reportedLength: typeof chunk.length === 'number' ? chunk.length : undefined,
          eof: chunk.eof === true,
        })
        if (advance.kind === 'error') {
          controller.error(new Error(advance.message))
          return
        }
        if (advance.kind === 'done') {
          controller.close()
          return
        }
        controller.enqueue(bytes)
        offset = advance.nextOffset
        totalBytes = advance.totalBytes
        if (advance.done) controller.close()
      } catch (error) {
        controller.error(error)
      }
    },
  })

  // Never reflect record.mimeType — HTML/SVG must not render as same-origin documents.
  return new Response(stream, {
    status: 200,
    headers: attachmentProxyResponseHeaders(record.mimeType),
  })
}

async function executeHostBridgeCall(
  account: AccountService,
  computerId: string,
  pluginId: string,
  uiHash: string,
  method: string,
  params: Record<string, unknown>,
  boundBotId?: string | null,
): Promise<unknown> {
  if (!isAllowedBridgeMethod(method)) {
    throw { status: 403, message: `Bridge method not allowed: ${method}` } satisfies CallError
  }
  if (method === 'attachment.getHandle' || method === 'attachment.issueHandle') {
    return issueAttachmentHandle(account, computerId, pluginId, uiHash, params, boundBotId)
  }
  const botId = resolveBridgeBotId(params, boundBotId)
  const { hostMethod, hostParams, unwrap } = mapBridgeMethodToHost(method, {
    ...params,
    ...(botId ? { botId } : {}),
  })

  const invokeWith = async (session: BridgeSession) => unwrap(await invokeBridgeHostMethod(account, computerId, session, hostMethod, hostParams))

  const session = await getBridgeSession(account, computerId, pluginId, uiHash, botId)
  try {
    return await invokeWith(session)
  } catch (error) {
    const err = error as Partial<CallError>
    if (err.status === 401) {
      bridgeSessions.delete(bridgeSessionKey(computerId, pluginId, botId))
      const fresh = await issueBridgeSession(account, computerId, pluginId, uiHash, botId)
      return await invokeWith(fresh)
    }
    throw error
  }
}

/** Before app.whenReady(). */
export function registerPluginScheme() {
  protocol.registerSchemesAsPrivileged([{ scheme: PLUGIN_SCHEME, privileges: { standard: true, secure: true, supportFetchAPI: true } }])
}

/**
 * Registers the `codync-plugin://` protocol handler and main-process plugin lifecycle/Bridge proxy.
 * Bridge Tokens are held exclusively inside main process `bridgeSessions` and never sent to renderer JS or plugin JS.
 */
export function registerPlugins(account: AccountService) {
  for (const existing of webContents.getAllWebContents()) {
    attachNativePluginGestureLedger(existing)
  }
  app.on('web-contents-created', (_event, created) => {
    attachNativePluginGestureLedger(created)
  })

  protocol.handle(PLUGIN_SCHEME, async (request) => {
    let url: URL
    try {
      url = new URL(request.url)
    } catch {
      return new Response('Bad plugin URL', { status: 400 })
    }
    const pluginId = url.hostname
    if (!isValidPluginId(pluginId)) return new Response('Invalid plugin id', { status: 400 })

    const virtual = parseCodyncVirtualPath(url.pathname)
    if (virtual?.kind === 'baseCss') {
      return new Response(generatePluginBaseCss(), {
        status: 200,
        headers: {
          'content-type': 'text/css; charset=utf-8',
          'cache-control': 'no-cache',
          'content-security-policy': PLUGIN_FRAME_CSP,
          'x-content-type-options': 'nosniff',
        },
      })
    }
    if (virtual?.kind === 'attachment') {
      try {
        return await streamAttachmentHandle(account, pluginId, virtual.token)
      } catch {
        return new Response('Attachment stream failed', { status: 502 })
      }
    }

    const rawPath = url.pathname.replace(/^\/+/, '')
    const slash = rawPath.indexOf('/')
    if (slash <= 0) return new Response('Not found', { status: 404 })
    const bundleHash = decodeURIComponent(rawPath.slice(0, slash))
    const rawAssetPath = rawPath.slice(slash + 1)
    const assetPath = rawAssetPath === '' || rawAssetPath.endsWith('/') ? `${rawAssetPath}index.html` : rawAssetPath

    if (!bundleHash || bundleHash.includes('/') || bundleHash === '.' || bundleHash === '..') {
      return new Response('Invalid bundle hash', { status: 400 })
    }
    const segments = assetPath.split('/')
    if (segments.some((s) => s === '' || s === '.' || s === '..' || s.includes('\\'))) {
      return new Response('Invalid asset path', { status: 400 })
    }

    if (assetPath === PLUGIN_BRIDGE_SDK_PATH) {
      return new Response(generateBridgeSdkJs(pluginId, bundleHash), {
        status: 200,
        headers: {
          'content-type': 'application/javascript; charset=utf-8',
          'cache-control': 'public, max-age=31536000, immutable',
          'content-security-policy': PLUGIN_FRAME_CSP,
          'x-content-type-options': 'nosniff',
        },
      })
    }

    const active = activeFrames.get(pluginId)
    const computerId =
      (active && active.bundleHash === bundleHash ? active.computerId : null) ??
      bundleOwners.get(`${pluginId}:${bundleHash}`) ??
      active?.computerId

    if (!computerId) return new Response('Plugin host unavailable', { status: 404 })

    try {
      const asset = await fetchUiAsset(account, computerId, pluginId, bundleHash, assetPath)
      if (!asset) return new Response('Not found', { status: 404 })
      return new Response(asset.bytes as Uint8Array<ArrayBuffer>, {
        status: 200,
        headers: {
          'content-type': asset.contentType,
          'cache-control': asset.cacheControl,
          'content-security-policy': PLUGIN_FRAME_CSP,
          'x-content-type-options': 'nosniff',
        },
      })
    } catch {
      return new Response('Plugin UI fetch failed', { status: 502 })
    }
  })

  ipcMain.on('plugins:registerTarget', (_e, computerId: string, target: PluginHostTarget) => {
    targets.set(computerId, target)
  })

  ipcMain.on('plugins:unregisterTarget', (_e, computerId: string) => {
    clearComputerState(computerId)
  })

  ipcMain.on('plugins:noteSnapshot', (_e, computerId: string, plugins: PluginSummary[]) => {
    if (Array.isArray(plugins)) recordSnapshotTargets(computerId, plugins)
  })

  ipcMain.on('plugins:activateFrame', (_e, computerId: string, pluginId: string, bundleHash: string) => {
    activeFrames.set(pluginId, { computerId, bundleHash })
    bundleOwners.set(`${pluginId}:${bundleHash}`, computerId)
  })

  ipcMain.on('plugins:invalidateSession', (_e, computerId: string, pluginId?: string, botId?: string) => {
    if (pluginId && typeof botId === 'string') {
      bridgeSessions.delete(bridgeSessionKey(computerId, pluginId, botId))
      return
    }
    if (pluginId) {
      invalidateSessionsForPlugin(computerId, pluginId)
      return
    }
    for (const key of [...bridgeSessions.keys()]) {
      if (matchBridgeSessionPrefix(computerId)(key)) bridgeSessions.delete(key)
    }
  })

  ipcMain.handle('plugins:list', async (_e, computerId: string, sinceRev?: number) => {
    try {
      const target = targetFor(computerId)
      if (target.kind === 'loopback') {
        if (!isLoopback(target.baseURL)) throw { status: 0, message: 'Not a loopback host.' } satisfies CallError
        const qs = typeof sinceRev === 'number' && sinceRev > 0 ? `?since_rev=${sinceRev}` : ''
        const res = await fetchHttpJson(
          `${target.baseURL}/api/plugins${qs}`,
          { method: 'GET', headers: { Authorization: `Bearer ${target.token}` } },
          15_000,
        )
        if (res.status === 304) return { ok: true, value: { unchanged: true } }
        const snap = res.body as PluginsSnapshot
        recordSnapshotTargets(computerId, snap.plugins ?? [])
        return { ok: true, value: snap }
      }
      const res = (await callChannel(
        account,
        target.computerId,
        target.signKey,
        'pluginsSnapshot',
        typeof sinceRev === 'number' && sinceRev > 0 ? { sinceRev } : {},
        15_000,
      )) as PluginsSnapshot & { unchanged?: boolean }
      if (!res?.unchanged && Array.isArray(res?.plugins)) recordSnapshotTargets(computerId, res.plugins)
      return { ok: true, value: res }
    } catch (error) {
      const err = error as Partial<CallError>
      return { ok: false, error: { status: err.status ?? 0, message: err.message ?? 'Could not list plugins' } satisfies CallError }
    }
  })

  ipcMain.handle('plugins:action', async (_e, computerId: string, pluginId: string, action: 'enable' | 'disable' | 'reload' | 'uninstall') => {
    try {
      if (!isValidPluginId(pluginId)) throw { status: 400, message: 'Invalid plugin id' } satisfies CallError
      const target = targetFor(computerId)
      if (target.kind !== 'loopback') {
        throw { status: 403, message: 'Plugin management is available only on this computer.' } satisfies CallError
      }
      if (!isLoopback(target.baseURL)) throw { status: 0, message: 'Not a loopback host.' } satisfies CallError
      const res = await fetchHttpJson(
        `${target.baseURL}/api/plugins/${encodeURIComponent(pluginId)}/${action}`,
        { method: 'POST', headers: { Authorization: `Bearer ${target.token}` } },
        15_000,
      )
      if (action !== 'enable') invalidateSessionsForPlugin(computerId, pluginId)
      return { ok: true, value: res.body }
    } catch (error) {
      const err = error as Partial<CallError>
      return { ok: false, error: { status: err.status ?? 0, message: err.message ?? `Plugin ${action} failed` } satisfies CallError }
    }
  })

  ipcMain.handle(
    'plugins:bridgeCall',
    async (_e, computerId: string, pluginId: string, uiHash: string, method: string, params: Record<string, unknown>, boundBotId?: string | null) => {
      try {
        const value = await executeHostBridgeCall(
          account,
          computerId,
          pluginId,
          uiHash,
          method,
          params ?? {},
          boundBotId,
        )
        return { ok: true, value }
      } catch (error) {
        const err = error as Partial<CallError>
        return {
          ok: false,
          error: { status: err.status ?? 500, message: err.message ?? 'Bridge call failed' } satisfies CallError,
        }
      }
    },
  )

  ipcMain.handle(
    'plugins:issueAttachmentHandle',
    async (_e, computerId: string, pluginId: string, uiHash: string, params: Record<string, unknown>, boundBotId?: string | null) => {
      try {
        const value = await issueAttachmentHandle(account, computerId, pluginId, uiHash, params ?? {}, boundBotId)
        return { ok: true, value }
      } catch (error) {
        const err = error as Partial<CallError>
        return {
          ok: false,
          error: { status: err.status ?? 500, message: err.message ?? 'Could not issue attachment handle' } satisfies CallError,
        }
      }
    },
  )

  function buildElectronMenuTemplate(
    items: readonly SanitizedContextMenuItem[],
    onPick: (itemId: string) => void,
  ): MenuItemConstructorOptions[] {
    return items.map((item): MenuItemConstructorOptions => {
      if (item.type === 'separator') return { type: 'separator' }
      return {
        type: item.type === 'checkbox' ? 'checkbox' : item.submenu ? 'submenu' : 'normal',
        label: item.label,
        enabled: item.enabled,
        ...(item.type === 'checkbox' ? { checked: Boolean(item.checked) } : {}),
        ...(item.submenu
          ? { submenu: buildElectronMenuTemplate(item.submenu, onPick) }
          : { click: () => onPick(item.id) }),
      }
    })
  }

  async function writeRegularExportFile(
    targetPath: string,
    writeBody: (fh: fs.FileHandle) => Promise<number>,
  ): Promise<number> {
    const stat = await fs.lstat(targetPath).catch(() => null)
    if (stat?.isSymbolicLink()) {
      throw { status: 403, message: 'Refusing to write to a symbolic link' } satisfies CallError
    }
    const flags =
      fsConstants.O_WRONLY |
      fsConstants.O_CREAT |
      fsConstants.O_TRUNC |
      (typeof fsConstants.O_NOFOLLOW === 'number' ? fsConstants.O_NOFOLLOW : 0)
    const fh = await fs.open(targetPath, flags, 0o644)
    try {
      return await writeBody(fh)
    } catch (error) {
      // eslint-disable-next-line no-restricted-syntax -- best-effort removal of incomplete export file before rethrowing
      await fs.unlink(targetPath).catch(() => {})
      throw error
    } finally {
      // eslint-disable-next-line no-restricted-syntax -- handle close failure cannot override write outcome
      await fh.close().catch(() => {})
    }
  }

  ipcMain.handle(
    'plugins:showContextMenu',
    async (
      event,
      params: {
        items?: unknown
        point?: unknown
        frameBounds?: { left: number; top: number; width?: number; height?: number }
        gesture?: unknown
      },
    ) => {
      try {
        const gesture = nativeGestureLedger.consumeContextMenu(event.sender.id, params?.gesture)
        if (!gesture.ok) throw { status: gesture.status, message: gesture.message } satisfies CallError
        const itemsRes = sanitizeContextMenuItems(params?.items)
        if (!itemsRes.ok) throw { status: itemsRes.status, message: itemsRes.message } satisfies CallError
        const pointRes = sanitizeContextMenuPoint(params?.point, params?.frameBounds)
        if (!pointRes.ok) throw { status: pointRes.status, message: pointRes.message } satisfies CallError

        const win = BrowserWindow.fromWebContents(event.sender)
        if (!win || win.isDestroyed() || event.sender.isDestroyed()) {
          return { ok: true, value: { clicked: false, cancelled: true } }
        }

        const value = await new Promise<{ clicked: boolean; itemId?: string; cancelled?: boolean }>((resolve) => {
          let settled = false
          let cancelTimer: ReturnType<typeof setTimeout> | null = null
          const finish = (res: { clicked: boolean; itemId?: string; cancelled?: boolean }) => {
            if (settled) return
            settled = true
            if (cancelTimer) clearTimeout(cancelTimer)
            resolve(res)
          }
          const menu = Menu.buildFromTemplate(
            buildElectronMenuTemplate(itemsRes.value, (itemId) => {
              finish({ clicked: true, itemId })
            }),
          )
          menu.popup({
            window: win,
            ...(pointRes.value ? { x: pointRes.value.x, y: pointRes.value.y } : {}),
            callback: () => {
              if (!settled) {
                cancelTimer = setTimeout(() => finish({ clicked: false, cancelled: true }), 50)
              }
            },
          })
        })
        return { ok: true, value }
      } catch (error) {
        const err = error as Partial<CallError>
        return {
          ok: false,
          error: { status: err.status ?? 500, message: err.message ?? 'Context menu failed' } satisfies CallError,
        }
      }
    },
  )

  ipcMain.handle('plugins:clipboardWriteText', async (event, params: { text?: unknown; gesture?: unknown }) => {
    try {
      const gesture = nativeGestureLedger.consumeActivation(event.sender.id, params?.gesture)
      if (!gesture.ok) throw { status: gesture.status, message: gesture.message } satisfies CallError
      const textRes = validateClipboardText(params?.text)
      if (!textRes.ok) throw { status: textRes.status, message: textRes.message } satisfies CallError
      await clipboard.writeText(textRes.value)
      return { ok: true, value: { ok: true } }
    } catch (error) {
      const err = error as Partial<CallError>
      return {
        ok: false,
        error: { status: err.status ?? 500, message: err.message ?? 'Clipboard writeText failed' } satisfies CallError,
      }
    }
  })

  ipcMain.handle('plugins:clipboardWriteImage', async (event, params: { pngBase64?: unknown; gesture?: unknown }) => {
    try {
      const gesture = nativeGestureLedger.consumeActivation(event.sender.id, params?.gesture)
      if (!gesture.ok) throw { status: gesture.status, message: gesture.message } satisfies CallError
      const imgRes = validateAndDecodePngBase64(params?.pngBase64)
      if (!imgRes.ok) throw { status: imgRes.status, message: imgRes.message } satisfies CallError
      const image = nativeImage.createFromBuffer(Buffer.from(imgRes.value))
      if (image.isEmpty()) {
        throw { status: 400, message: 'Invalid or corrupted PNG image' } satisfies CallError
      }
      const size = image.getSize()
      if (size.width <= 0 || size.height <= 0 || size.width > 16384 || size.height > 16384) {
        throw { status: 400, message: 'PNG dimensions out of range' } satisfies CallError
      }
      const pngBytes = new Uint8Array(image.toPNG())
      await clipboard.write([new ElectronClipboardItem({ 'image/png': new Blob([pngBytes], { type: 'image/png' }) })])
      return { ok: true, value: { ok: true } }
    } catch (error) {
      const err = error as Partial<CallError>
      return {
        ok: false,
        error: { status: err.status ?? 500, message: err.message ?? 'Clipboard writeImage failed' } satisfies CallError,
      }
    }
  })

  ipcMain.handle(
    'plugins:exportAttachmentFile',
    async (
      event,
      computerId: string,
      pluginId: string,
      uiHash: string,
      params: { filename?: unknown; handleUrl?: unknown; bytesBase64?: unknown },
      boundBotId?: string | null,
    ) => {
      try {
        if (!isValidPluginId(pluginId)) {
          throw { status: 400, message: 'Invalid plugin id' } satisfies CallError
        }
        const botId = resolveBridgeBotId(params as Record<string, unknown>, boundBotId)
        if (!botId) {
          throw { status: 403, message: 'Cross-conversation access denied' } satisfies CallError
        }
        const session = await getBridgeSession(account, computerId, pluginId, uiHash, botId)
        if (!session.scopes.includes('chat:attachments:export')) {
          throw { status: 403, message: 'Plugin lacks chat:attachments:export scope' } satisfies CallError
        }

        const handleUrlRaw = typeof params?.handleUrl === 'string' && params.handleUrl.trim() ? params.handleUrl.trim() : null
        const hasBytes = typeof params?.bytesBase64 === 'string' && params.bytesBase64.trim().length > 0
        if (!handleUrlRaw && !hasBytes) {
          throw { status: 400, message: '`handleUrl` or `bytesBase64` is required' } satisfies CallError
        }

        let handleRecord: AttachmentHandleRecord | null = null
        let inlineBytes: Uint8Array | null = null

        if (handleUrlRaw) {
          if (!session.scopes.includes('chat:attachments:read')) {
            throw { status: 403, message: 'Plugin lacks chat:attachments:read scope for handle export' } satisfies CallError
          }
          let parsed: URL
          try {
            parsed = new URL(handleUrlRaw)
          } catch {
            throw { status: 400, message: 'Invalid `handleUrl`' } satisfies CallError
          }
          if (parsed.protocol !== `${PLUGIN_SCHEME}:` || parsed.hostname !== pluginId) {
            throw { status: 403, message: 'handleUrl does not belong to this plugin' } satisfies CallError
          }
          const virtual = parseCodyncVirtualPath(parsed.pathname)
          if (!virtual || virtual.kind !== 'attachment') {
            throw { status: 400, message: 'handleUrl is not an attachment handle' } satisfies CallError
          }
          const access = assertAttachmentHandleAccess(attachmentHandles.get(virtual.token), pluginId)
          if (!access.ok) {
            throw { status: access.status, message: access.message } satisfies CallError
          }
          if (access.record.computerId !== computerId || access.record.botId !== botId) {
            throw { status: 403, message: 'Attachment handle does not match current conversation' } satisfies CallError
          }
          handleRecord = access.record
        } else {
          const decoded = validateAndDecodeExportBase64(params.bytesBase64)
          if (!decoded.ok) throw { status: decoded.status, message: decoded.message } satisfies CallError
          inlineBytes = decoded.value
        }

        const defaultName = sanitizeExportFilename(params?.filename ?? handleRecord?.name ?? 'export')
        const win = BrowserWindow.fromWebContents(event.sender)
        if (!win || win.isDestroyed() || event.sender.isDestroyed()) {
          return { ok: true, value: { saved: false, cancelled: true } }
        }
        const picked = await dialog.showSaveDialog(win, { defaultPath: defaultName, buttonLabel: 'Save' })
        if (picked.canceled || !picked.filePath || event.sender.isDestroyed()) {
          return { ok: true, value: { saved: false, cancelled: true } }
        }

        const totalWritten = await writeRegularExportFile(picked.filePath, async (fh) => {
          if (inlineBytes) {
            await fh.write(inlineBytes, 0, inlineBytes.byteLength, 0)
            return inlineBytes.byteLength
          }
          const rec = handleRecord!
          let offset = 0
          let totalBytes = 0
          while (offset < rec.size && totalBytes < MAX_ATTACHMENT_BYTES) {
            const length = Math.min(ATTACHMENT_CHUNK_BYTES, MAX_ATTACHMENT_BYTES - totalBytes, Math.max(rec.size - offset, 1))
            const chunk = await invokeBridgeHostMethod(account, rec.computerId, session, 'attachment.readChunk', {
              botId: rec.botId,
              source: rec.source,
              id: rec.id,
              entryId: rec.entryId,
              offset,
              length,
            })
            const data = attachmentChunkBase64(chunk) ?? ''
            const bytes = data ? new Uint8Array(Buffer.from(data, 'base64')) : new Uint8Array()
            const advance = advanceAttachmentStream({
              offset,
              totalBytes,
              decoded: bytes,
              recordSize: rec.size,
              reportedLength: typeof chunk.length === 'number' ? chunk.length : undefined,
              eof: chunk.eof === true,
            })
            if (advance.kind === 'error') {
              throw { status: 502, message: advance.message } satisfies CallError
            }
            if (advance.kind === 'done') break
            await fh.write(bytes, 0, bytes.byteLength, totalBytes)
            offset = advance.nextOffset
            totalBytes = advance.totalBytes
            if (advance.done) break
          }
          return totalBytes
        })

        return {
          ok: true,
          value: {
            saved: true,
            filename: path.basename(picked.filePath),
            bytes: totalWritten,
          },
        }
      } catch (error) {
        const err = error as Partial<CallError>
        return {
          ok: false,
          error: { status: err.status ?? 500, message: err.message ?? 'Attachment export failed' } satisfies CallError,
        }
      }
    },
  )

  ipcMain.on('plugins:openExternal', (_e, url: string) => {
    if (typeof url === 'string' && /^(https?|mailto):/i.test(url)) void shell.openExternal(url)
  })

  app.on('will-quit', () => {
    bridgeSessions.clear()
    attachmentHandles.clear()
    assetCache.clear()
    nativeGestureLedger.clear()
  })
}

/**
 * Prevents any sandboxed `codync-plugin://` frame from navigating outside its own `codync-plugin://<id>` origin,
 * blocks navigation into `/_codync/` virtual routes (attachments are fetch-only), and prevents top-level
 * window navigation to `codync-plugin://`.
 */
/**
 * Attaches Chromium native `input-event`, `before-input-event`, and `context-menu` listeners to a
 * WebContents so only genuine OS/Chromium input grants single-use (`<= 2000ms`) plugin UI gestures.
 */
export function attachNativePluginGestureLedger(contents: WebContents) {
  if (contents.isDestroyed() || gestureTrackedWebContents.has(contents)) return
  gestureTrackedWebContents.add(contents)
  const webContentsId = contents.id

  contents.on('input-event', (_event, inputEvent) => {
    const raw = inputEvent as { type?: string; button?: string; modifiers?: readonly string[] }
    const slots = classifyChromiumInputEvent(raw)
    if (!slots.length) return
    const now = Date.now()
    for (const slot of slots) {
      nativeGestureLedger.record(webContentsId, slot, `input-event:${raw.type ?? 'unknown'}`, now)
    }
  })

  contents.on('before-input-event', (_event, input) => {
    const slots = classifyChromiumBeforeInputEvent(input)
    if (!slots.length) return
    const now = Date.now()
    for (const slot of slots) {
      nativeGestureLedger.record(webContentsId, slot, `before-input-event:${input.type}`, now)
    }
  })

  contents.on('context-menu', () => {
    const now = Date.now()
    nativeGestureLedger.record(webContentsId, 'contextmenu', 'context-menu', now)
    nativeGestureLedger.record(webContentsId, 'activation', 'context-menu', now)
  })

  contents.once('destroyed', () => {
    nativeGestureLedger.clearWebContents(webContentsId)
  })
}

export function keepPluginsInFrame(contents: WebContents) {
  attachNativePluginGestureLedger(contents)
  contents.on('will-navigate', (event, url) => {
    if (isPluginURL(url)) event.preventDefault()
  })
  contents.on('will-frame-navigate', (event) => {
    const { frame } = event
    if (!isPluginURL(frame?.url)) return
    if (!shouldAllowPluginFrameNavigation(frame!.url, event.url)) event.preventDefault()
  })
}
