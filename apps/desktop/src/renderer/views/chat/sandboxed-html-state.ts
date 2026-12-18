export type SandboxLeaveReason = 'navigation' | 'securitypolicyviolation'

export interface SandboxThemeOptions {
  mode: 'light' | 'dark'
  tokens?: Record<string, string>
}

export const STRICT_INNER_CSP =
  "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; frame-src 'none'; base-uri 'none'; form-action 'none'; connect-src 'none'"

export const OUTER_SHELL_CSP =
  "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; frame-src 'none'; base-uri 'none'; form-action 'none'; connect-src 'none'"

export const SANDBOX_HOST_PATH = './sandboxed-html-host.html'

export const SANDBOX_THEME_TOKENS = [
  '--background',
  '--surface',
  '--panel',
  '--text',
  '--secondary',
  '--tertiary',
  '--border',
  '--outline',
  '--field',
  '--group',
  '--chart-1',
  '--chart-2',
  '--chart-3',
  '--chart-4',
  '--chart-5',
  '--chart-6',
  '--chart-7',
  '--chart-8',
  '--chart-line-1',
  '--chart-line-2',
  '--chart-line-3',
  '--font',
  '--mono',
  '--radius-s',
  '--radius-m',
  '--radius-l',
] as const

function hasControlChar(value: string): boolean {
  for (let i = 0; i < value.length; i += 1) {
    const code = value.charCodeAt(i)
    if (code <= 0x1f || code === 0x7f) return true
  }
  return false
}

export function sanitizeSandboxThemeTokens(tokens: Record<string, string> = {}): Record<string, string> {
  const safe: Record<string, string> = {}
  for (const [name, value] of Object.entries(tokens)) {
    if (!/^--[a-zA-Z0-9-]+$/.test(name)) continue
    if (typeof value !== 'string') continue
    if (hasControlChar(value)) continue
    const trimmed = value.trim()
    if (!trimmed || /[<>\{\};\\]|\/\*|\*\/|<\/style|\burl\s*\(|@import\b|\bexpression\s*\(/i.test(trimmed)) continue
    safe[name] = trimmed
  }
  return safe
}

export function resolveSandboxHostUrl(baseHref?: string): string {
  const ref = baseHref ?? (typeof window !== 'undefined' ? window.location.href : undefined)
  if (!ref) return SANDBOX_HOST_PATH
  try {
    return new URL('sandboxed-html-host.html', ref).href
  } catch {
    return SANDBOX_HOST_PATH
  }
}

export function serializeForInlineScript(value: unknown): string {
  return JSON.stringify(value)
    .replace(/</g, '\\u003c')
    .replace(/>/g, '\\u003e')
    .replace(/&/g, '\\u0026')
    .replace(/\u2028/g, '\\u2028')
    .replace(/\u2029/g, '\\u2029')
}

export function injectStrictCspAndMonitor(
  rawHtml: string,
  channelId: string,
  theme?: SandboxThemeOptions,
): string {
  const monitorScript = `<script>(function(){document.addEventListener('securitypolicyviolation',function(e){try{window.parent.postMessage({channelId:${serializeForInlineScript(channelId)},type:'csp',violatedDirective:e.violatedDirective||''},'*')}catch(_err){}},true);})();<\/script>`
  let themeStyle = ''
  if (theme) {
    const safeMode = theme.mode === 'dark' ? 'dark' : 'light'
    const safeTokens = sanitizeSandboxThemeTokens(theme.tokens)
    const cssVars = Object.entries(safeTokens)
      .map(([key, value]) => `${key}: ${value};`)
      .join(' ')
    themeStyle = `<style data-codync-sandbox-theme>:root{color-scheme:${safeMode};${cssVars}}</style>`
  }
  const headInjection = `<meta http-equiv="Content-Security-Policy" content="${STRICT_INNER_CSP}">${themeStyle}${monitorScript}`

  if (/<head[\s>]/i.test(rawHtml)) {
    return rawHtml.replace(/<head([^>]*)>/i, `<head$1>${headInjection}`)
  }
  if (/<html[\s>]/i.test(rawHtml)) {
    return rawHtml.replace(/<html([^>]*)>/i, `<html$1><head>${headInjection}</head>`)
  }
  return `<!DOCTYPE html><html><head><meta charset="utf-8">${headInjection}</head><body>${rawHtml}</body></html>`
}
