import type { PluginState, PluginSummary } from '@shared/models'

/** What a row says about its plugin: human facts only, never the plugin's id, bundle hash or raw scopes. */
export interface PluginRowFacts {
  name: string
  version: string
  mountLabel: string
  purpose: string
  stateLabel: string
  stateTone: 'running' | 'warn' | 'muted'
  enabled: boolean
  running: boolean
  crashCount: number
  capabilities: string[]
}

/** The catalog key a state reads as, in the plugin settings list. */
export function pluginStateLabel(state: PluginState): string {
  switch (state) {
    case 'running':
      return 'Running'
    case 'disabled':
      return 'Disabled'
    case 'degraded':
      return 'Degraded'
    default:
      return 'Not running'
  }
}

export function pluginStateTone(state: PluginState): 'running' | 'warn' | 'muted' {
  if (state === 'running') return 'running'
  if (state === 'degraded') return 'warn'
  return 'muted'
}

const RIGHT_SLOTS = new Set(['right-panel', 'right-workbench', 'side-panel', 'chat-side'])
const GROUP_SLOTS = new Set(['group-details', 'group-detail', 'details-panel'])
const SETTINGS_SLOTS = new Set(['settings', 'settings-page'])

function slotsOf(plugin: PluginSummary): string[] {
  return [...(plugin.slots ?? []).map((slot) => slot.slot), ...(plugin.ui?.slots ?? [])]
}

/** Where the plugin appears, in the words the settings row uses. */
export function pluginMount(plugin: PluginSummary): { label: string; purpose: string } {
  const slots = slotsOf(plugin)
  if (slots.some((slot) => RIGHT_SLOTS.has(slot))) {
    return {
      label: 'Right workbench',
      purpose: 'Opens a plugin workbench beside the current conversation without interrupting it.',
    }
  }
  if (slots.some((slot) => GROUP_SLOTS.has(slot))) {
    return { label: 'Group details', purpose: 'Manages tasks and progress inside group details.' }
  }
  if (slots.some((slot) => SETTINGS_SLOTS.has(slot))) {
    return { label: 'Settings page', purpose: 'Adds plugin features to Settings.' }
  }
  if (slots.includes('main-nav')) {
    return { label: 'Workbench', purpose: 'Offers a plugin workbench inside Codync.' }
  }
  return { label: 'Background', purpose: 'Provides tools and automation in the background.' }
}

/** The closest symbol the plugin declared for where it appears. */
export function pluginMountIcon(plugin: PluginSummary): string {
  return (plugin.slots ?? []).find((slot) => slot.icon)?.icon || 'puzzlepiece'
}

const CAPABILITIES: Record<string, string> = {
  'bots:read': 'Read bot information',
  'workspace:read': 'Read workspace files',
  'workspace:write': 'Write workspace files',
  'plugin:rpc': 'Call plugin interfaces',
  'chat:send': 'Send chat messages',
  'chat:read:group': 'Read group chat messages',
  'chat:oneshot:readonly': 'Take part in a single read-only turn',
  'analytics:write': 'Write analytics data',
  'plugin:storage:read': 'Read plugin storage',
  'plugin:storage:write': 'Write plugin storage',
  'routines:read': 'Read routines',
  'chat:context:read': 'Read conversation context',
  'chat:draft:write': 'Write message drafts',
  'chat:attachments:read': 'Read chat attachments',
  'chat:annotations:read': 'Read document annotations',
  'chat:annotations:write': 'Save document annotations',
  'group:read': 'Read group context and members',
  'ui:preview': 'Open workspace and attachment previews',
  'ui:context-menu': 'Add custom context menu items',
  'clipboard:write': 'Copy formatted results to clipboard',
  'chat:attachments:export': 'Export processed attachments',
}

/** Each scope as one readable capability. Raw codes never leave this function. */
export function pluginCapabilities(scopes: readonly string[] | undefined): string[] {
  return [...new Set(scopes ?? [])].map((scope) => CAPABILITIES[scope] ?? 'Access restricted capabilities')
}

export function pluginRowFacts(plugin: PluginSummary): PluginRowFacts {
  const mount = pluginMount(plugin)
  return {
    name: plugin.name,
    version: plugin.version,
    mountLabel: mount.label,
    purpose: mount.purpose,
    stateLabel: pluginStateLabel(plugin.state),
    stateTone: pluginStateTone(plugin.state),
    enabled: plugin.enabled,
    running: plugin.state === 'running',
    crashCount: plugin.crashCount,
    capabilities: pluginCapabilities(plugin.scopes),
  }
}

export function runningPluginCount(plugins: readonly PluginSummary[]): number {
  return plugins.filter((plugin) => plugin.state === 'running').length
}
