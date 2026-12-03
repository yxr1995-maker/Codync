import type { PluginSummary } from '@shared/models'

export {
  MAX_ACTIVE_FRAMES,
  MAX_UI_STATE_BYTES,
  clearPluginUiState,
  getPluginUiState,
  pluginFrameKey,
  pluginFramePool,
  resetPluginFramePoolForTests,
  setPluginUiState,
} from './plugin-frame-pool'

export type PluginPageKey = `plugin:${string}:${string}`

export const PLUGIN_API_V2 = 'codync/plugin/v2'
export const SCOPE_CHAT_DRAFT_WRITE = 'chat:draft:write'
export const SCOPE_CHAT_CONTEXT_READ = 'chat:context:read'
export const SCOPE_CHAT_ATTACHMENTS_READ = 'chat:attachments:read'
export const SCOPE_CHAT_ANNOTATIONS_READ = 'chat:annotations:read'
export const SCOPE_CHAT_ANNOTATIONS_WRITE = 'chat:annotations:write'
export const SCOPE_GROUP_READ = 'group:read'
export const SCOPE_UI_PREVIEW = 'ui:preview'
export const SCOPE_WORKSPACE_READ = 'workspace:read'
export const SCOPE_UI_CONTEXT_MENU = 'ui:context-menu'
export const SCOPE_CLIPBOARD_WRITE = 'clipboard:write'
export const SCOPE_CHAT_ATTACHMENTS_EXPORT = 'chat:attachments:export'
export const SCOPE_ROUTINES_READ = 'routines:read'
/** Legacy v1 draft scope aliases accepted alongside `chat:draft:write`. */
export const LEGACY_DRAFT_SCOPES = ['chat:draft', 'ui.draftMessage', 'composer:write'] as const

export function isPluginApiV2(plugin: PluginSummary | null | undefined): boolean {
  return plugin?.apiVersion === PLUGIN_API_V2
}

export function hasScope(plugin: PluginSummary | null | undefined, scope: string): boolean {
  return Boolean(plugin?.scopes?.includes(scope))
}

export function hasDraftWriteScope(plugin: PluginSummary | null | undefined): boolean {
  if (!plugin?.scopes?.length) return false
  if (plugin.scopes.includes(SCOPE_CHAT_DRAFT_WRITE)) return true
  return LEGACY_DRAFT_SCOPES.some((scope) => plugin.scopes!.includes(scope))
}

export function assertBoundBotId(
  boundBotId: string | null | undefined,
  requestedBotId: string | null | undefined,
): { ok: true; botId: string } | { ok: false; status: number; message: string } {
  const bound = typeof boundBotId === 'string' ? boundBotId.trim() : ''
  if (!bound) return { ok: false, status: 403, message: 'Cross-conversation access denied' }
  if (requestedBotId == null || requestedBotId === '') return { ok: true, botId: bound }
  const requested = requestedBotId.trim()
  if (requested !== bound) return { ok: false, status: 403, message: 'Cross-conversation access denied' }
  return { ok: true, botId: bound }
}

export function pluginPageKey(computerId: string, pluginId: string): PluginPageKey {
  return `plugin:${computerId}:${pluginId}`
}

export function isPluginPage(page: string): page is PluginPageKey {
  return page.startsWith('plugin:') && page.indexOf(':', 7) > 7
}

export function parsePluginPageKey(page: string): { computerId: string; pluginId: string } | null {
  if (!isPluginPage(page)) return null
  const first = page.indexOf(':')
  const last = page.lastIndexOf(':')
  if (first < 0 || last <= first + 1 || last >= page.length - 1) return null
  return {
    computerId: page.slice(first + 1, last),
    pluginId: page.slice(last + 1),
  }
}

export type PluginSandboxResolution =
  | { status: 'ready'; bundleHash: string; entry: string }
  | { status: 'unavailable'; reason: string }

export function resolvePluginSandboxState(
  online: boolean,
  plugin: PluginSummary | null | undefined,
  slotEntry?: string,
): PluginSandboxResolution {
  if (!online) {
    return { status: 'unavailable', reason: 'Host computer is offline or unavailable.' }
  }
  if (!plugin) {
    return { status: 'unavailable', reason: 'Plugin is not installed or unavailable.' }
  }
  if (plugin.state !== 'running') {
    if (plugin.state === 'disabled') {
      return { status: 'unavailable', reason: 'This plugin has been disabled.' }
    }
    if (plugin.state === 'degraded') {
      return {
        status: 'unavailable',
        reason: plugin.lastError || 'This plugin is degraded after repeated crashes.',
      }
    }
    return {
      status: 'unavailable',
      reason: plugin.lastError || `Plugin is not running (state: ${plugin.state}).`,
    }
  }
  if (!plugin.ui?.bundleHash) {
    return { status: 'unavailable', reason: 'This plugin does not provide a UI bundle.' }
  }
  return {
    status: 'ready',
    bundleHash: plugin.ui.bundleHash,
    entry: slotEntry || plugin.ui.entry || 'index.html',
  }
}

export function hasBundleUpdate(mountedHash: string | null, liveHash: string | null | undefined): boolean {
  return Boolean(mountedHash && liveHash && mountedHash !== liveHash)
}

export type BridgeWatchTopic =
  | 'bots'
  | 'plugins'
  | 'theme'
  | 'routines'
  | 'theme:changed'
  | 'conversation:changed'
  | 'attachment:selected'
  | 'settings:changed'
  | 'command:invoked'
  | 'workspace:changed'

export function sanitizeWatchTopic(topic: unknown): BridgeWatchTopic | null {
  if (
    topic === 'bots' ||
    topic === 'plugins' ||
    topic === 'theme' ||
    topic === 'routines' ||
    topic === 'theme:changed' ||
    topic === 'conversation:changed' ||
    topic === 'attachment:selected' ||
    topic === 'settings:changed' ||
    topic === 'command:invoked' ||
    topic === 'workspace:changed'
  ) {
    return topic
  }
  return null
}

type PluginSettingsListener = (settings: Record<string, unknown>) => void
const settingsListeners = new Map<string, Set<PluginSettingsListener>>()

function settingsBusKey(computerId: string, pluginId: string): string {
  return `${computerId}:${pluginId}`
}

export function emitPluginSettingsChanged(
  computerId: string,
  pluginId: string,
  settings: Record<string, unknown>,
): void {
  const set = settingsListeners.get(settingsBusKey(computerId, pluginId))
  if (!set) return
  for (const listener of [...set]) {
    try {
      listener(settings)
      // eslint-disable-next-line no-restricted-syntax -- keep dispatching to remaining active frames
    } catch {}
  }
}

export function subscribePluginSettingsChanged(
  computerId: string,
  pluginId: string,
  listener: PluginSettingsListener,
): () => void {
  const key = settingsBusKey(computerId, pluginId)
  let set = settingsListeners.get(key)
  if (!set) {
    set = new Set()
    settingsListeners.set(key, set)
  }
  set.add(listener)
  return () => {
    set!.delete(listener)
    if (set!.size === 0) settingsListeners.delete(key)
  }
}

export function isExternalHttpOrMailto(url: unknown): url is string {
  return typeof url === 'string' && /^(https?|mailto):/i.test(url)
}

export interface PluginWorkspaceChangedEvent {
  computerId: string
  pluginId: string
  botId: string
  watchId: string
  events: Array<{
    relativePath: string
    kind: 'file' | 'dir'
    change: 'created' | 'modified' | 'removed'
    size?: number
    modifiedAtMs?: number
  }>
  overflow?: boolean
}

type PluginWorkspaceListener = (payload: PluginWorkspaceChangedEvent) => void
const workspaceListeners = new Map<string, Set<PluginWorkspaceListener>>()

export function emitPluginWorkspaceChanged(payload: PluginWorkspaceChangedEvent): void {
  const set = workspaceListeners.get(settingsBusKey(payload.computerId, payload.pluginId))
  if (!set) return
  for (const listener of [...set]) {
    try {
      listener(payload)
      // eslint-disable-next-line no-restricted-syntax -- keep dispatching to remaining active frames
    } catch {}
  }
}

export function subscribePluginWorkspaceChanged(
  computerId: string,
  pluginId: string,
  listener: PluginWorkspaceListener,
): () => void {
  const key = settingsBusKey(computerId, pluginId)
  let set = workspaceListeners.get(key)
  if (!set) {
    set = new Set()
    workspaceListeners.set(key, set)
  }
  set.add(listener)
  return () => {
    set!.delete(listener)
    if (set!.size === 0) workspaceListeners.delete(key)
  }
}

export function shouldDeliverWorkspaceChangedEvent(
  boundBotId: string | null | undefined,
  activeWatchIds: ReadonlySet<string>,
  payload: Pick<PluginWorkspaceChangedEvent, 'botId' | 'watchId'>,
): boolean {
  const bound = typeof boundBotId === 'string' ? boundBotId.trim() : ''
  if (!bound || payload.botId !== bound) return false
  if (!payload.watchId || !activeWatchIds.has(payload.watchId)) return false
  return true
}

export function resolvePluginResourceTarget(
  pluginId: string,
  rawResourceUri: unknown,
  rawEntry: unknown,
  defaultEntry: string,
): { ok: true; entry: string } | { ok: false; status: number; message: string } {
  if (typeof rawResourceUri === 'string' && rawResourceUri.trim()) {
    const uri = rawResourceUri.trim()
    const prefix = `ui://${pluginId}/`
    if (!uri.startsWith(prefix)) {
      return { ok: false, status: 403, message: 'resourceUri does not belong to this plugin' }
    }
    const rel = uri.slice(prefix.length).split('?')[0]!.split('#')[0]!
    if (!rel || rel.includes('..') || rel.startsWith('/')) {
      return { ok: false, status: 400, message: 'Invalid resourceUri path' }
    }
    return { ok: true, entry: rel }
  }
  if (typeof rawEntry === 'string' && rawEntry.trim()) {
    const clean = rawEntry.trim().replace(/^\/+/, '')
    if (!clean || clean.includes('..')) {
      return { ok: false, status: 400, message: 'Invalid entry path' }
    }
    return { ok: true, entry: clean }
  }
  return { ok: true, entry: defaultEntry }
}
