import type { PluginSummary } from '@shared/models'

export type PluginPageKey = `plugin:${string}:${string}`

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

export type BridgeWatchTopic = 'bots' | 'plugins' | 'theme' | 'routines'

export function sanitizeWatchTopic(topic: unknown): BridgeWatchTopic | null {
  if (topic === 'bots' || topic === 'plugins' || topic === 'theme' || topic === 'routines') {
    return topic
  }
  return null
}

export function isExternalHttpOrMailto(url: unknown): url is string {
  return typeof url === 'string' && /^(https?|mailto):/i.test(url)
}
