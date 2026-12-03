/** Maps legacy desktop CSS variables onto the `--codync-*` semantic tokens injected into plugin iframes. */
export const CODYNC_THEME_ALIAS: Record<string, string> = {
  '--codync-color-bg': '--background',
  '--codync-color-surface': '--surface',
  '--codync-color-panel': '--panel',
  '--codync-color-text': '--text',
  '--codync-color-text-secondary': '--secondary',
  '--codync-color-text-tertiary': '--tertiary',
  '--codync-color-border': '--border',
  '--codync-color-accent': '--accent',
  '--codync-color-on-accent': '--on-accent',
  '--codync-color-danger': '--danger',
  '--codync-color-warning': '--warning',
  '--codync-color-success': '--success',
  '--codync-radius-s': '--radius-s',
  '--codync-radius-m': '--radius-m',
  '--codync-radius-l': '--radius-l',
  '--codync-font-sans': '--font',
  '--codync-font-mono': '--mono',
}

/** The native tokens a plugin surface may read: the same computed values the desktop uses, so a plugin's
 * workbench matches `theme.css` in both appearances instead of carrying its own palette. */
export const PLUGIN_THEME_TOKENS = [
  '--background',
  '--surface',
  '--window-chrome',
  '--panel',
  '--sheet',
  '--chat-agent',
  '--chat-user',
  '--chat-button',
  '--bubble-agent',
  '--bubble-user',
  '--composer-fill',
  '--chrome-fill',
  '--chrome-stroke',
  '--text',
  '--text-rgb',
  '--secondary',
  '--tertiary',
  '--border',
  '--outline',
  '--stroke-strong',
  '--group',
  '--field',
  '--roster-selected',
  '--accent-fill',
  '--accent',
  '--on-accent',
  '--accent-dim',
  '--danger',
  '--danger-fill',
  '--on-danger',
  '--warning',
  '--attention',
  '--success',
  '--code-background',
  '--star',
  '--added',
  '--removed',
  '--radius-xs',
  '--radius-s',
  '--radius-m',
  '--radius-l',
  '--radius-xl',
  '--radius-pill',
  '--shadow-s',
  '--shadow-m',
  '--shadow-l',
  '--font',
  '--mono',
  '--text-large-title',
  '--text-title',
  '--text-title2',
  '--text-title3',
  '--text-body',
  '--text-callout',
  '--text-caption',
  '--control-height',
  '--card-row-min-height',
  '--nav-rail-width',
  '--settings-sidebar-width',
  '--side-panel-min',
  '--conversation-min',
] as const

export type PluginThemeMode = 'light' | 'dark'

export interface PluginThemeSnapshot {
  mode: PluginThemeMode
  /** Only the tokens the current appearance actually resolves. */
  tokens: Record<string, string>
}

export function collectThemeTokens(read: (name: string) => string): Record<string, string> {
  const tokens: Record<string, string> = {}
  for (const name of PLUGIN_THEME_TOKENS) {
    const value = read(name).trim()
    if (value) tokens[name] = value
  }
  for (const [alias, source] of Object.entries(CODYNC_THEME_ALIAS)) {
    const value = (tokens[source] ?? read(source)).trim()
    if (value) tokens[alias] = value
  }
  return tokens
}

/** What the desktop currently renders: the resolved values of `theme.css`, plus which appearance produced them. */
export function pluginThemeSnapshot(root: HTMLElement, dark: boolean): PluginThemeSnapshot {
  const style = getComputedStyle(root)
  return {
    mode: dark ? 'dark' : 'light',
    tokens: collectThemeTokens((name) => style.getPropertyValue(name)),
  }
}
