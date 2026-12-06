import type { PluginFrameKey } from './plugin-frame-pool.ts'
import type { PluginThemeMode } from './plugin-theme.ts'

export const DEFAULT_INLINE_FRAME_HEIGHT = 320
export const MIN_INLINE_FRAME_HEIGHT = 240
export const MAX_INLINE_FRAME_HEIGHT = 520
export const INLINE_FRAME_HEIGHT_STEP = 4

export interface InlineFrameActivityState {
  active: boolean
  inView: boolean
  evicted: boolean
  interacting: boolean
}

export type InlineFramePauseReason = 'inactive' | 'offscreen' | 'evicted'

export interface InlineThemeMessage {
  type: 'codync:theme'
  theme: PluginThemeMode
  colorScheme: PluginThemeMode
  reducedMotion: boolean
  tokens: Record<string, string>
}

/** Clamps a self-reported or configured inline frame height into [240, 520] aligned to the 4px grid. */
export function clampInlineFrameHeight(height?: number | null): number {
  if (typeof height !== 'number' || !Number.isFinite(height) || height <= 0) {
    return DEFAULT_INLINE_FRAME_HEIGHT
  }
  const rounded = Math.round(height / INLINE_FRAME_HEIGHT_STEP) * INLINE_FRAME_HEIGHT_STEP
  return Math.min(MAX_INLINE_FRAME_HEIGHT, Math.max(MIN_INLINE_FRAME_HEIGHT, rounded))
}

export function inlineFramePoolKey(sourceId: string, instanceId: string): PluginFrameKey {
  return `inline:${sourceId}:${instanceId}`
}

export function getInlineFramePauseReason(state: InlineFrameActivityState): InlineFramePauseReason | null {
  if (!state.active) return 'inactive'
  if (!state.inView) return 'offscreen'
  if (state.evicted) return 'evicted'
  return null
}

export function isInlineFrameMounted(state: InlineFrameActivityState): boolean {
  return getInlineFramePauseReason(state) === null
}

export function nextInteractionState(state: InlineFrameActivityState, nextInteracting: boolean): boolean {
  if (!isInlineFrameMounted(state)) return false
  return nextInteracting
}

export function parseInlineResizeMessage(data: unknown): number | null {
  if (!data || typeof data !== 'object') return null
  const record = data as Record<string, unknown>

  if (record.type === 'codync:resize' || record.type === 'codync:height') {
    if (typeof record.height === 'number' && Number.isFinite(record.height) && record.height > 0) {
      return clampInlineFrameHeight(record.height)
    }
    return null
  }

  if (
    record.type === 'ui/notifications/size-change' ||
    record.type === 'ui/notifications/size-changed' ||
    record.method === 'ui/notifications/size-change' ||
    record.method === 'ui/notifications/size-changed'
  ) {
    const params = record.params
    if (params && typeof params === 'object') {
      const h = (params as Record<string, unknown>).height
      if (typeof h === 'number' && Number.isFinite(h) && h > 0) {
        return clampInlineFrameHeight(h)
      }
    }
  }

  return null
}

export function isInlineEscapeMessage(data: unknown): boolean {
  if (!data || typeof data !== 'object') return false
  return (data as Record<string, unknown>).type === 'codync:escape'
}

export function sanitizeCssCustomProperties(tokens: Record<string, string> = {}): Record<string, string> {
  const safe: Record<string, string> = {}
  for (const [name, value] of Object.entries(tokens)) {
    if (!/^--[a-zA-Z0-9-]+$/.test(name)) continue
    if (typeof value !== 'string') continue
    const trimmed = value.trim()
    if (!trimmed || /[<>\{\};\r\n\\]|\/\*|\*\/|<\/style/i.test(trimmed)) continue
    safe[name] = trimmed
  }
  return safe
}

export function buildInlineThemePayload(
  theme: PluginThemeMode,
  reducedMotion: boolean,
  tokens: Record<string, string> = {},
): InlineThemeMessage {
  return {
    type: 'codync:theme',
    theme,
    colorScheme: theme,
    reducedMotion,
    tokens: sanitizeCssCustomProperties(tokens),
  }
}

function serializeForBridgeScript(value: unknown): string {
  return JSON.stringify(value)
    .replace(/</g, '\\u003c')
    .replace(/>/g, '\\u003e')
    .replace(/&/g, '\\u0026')
    .replace(/\u2028/g, '\\u2028')
    .replace(/\u2029/g, '\\u2029')
}

const HOST_BRIDGE_MARKER = 'data-codync-host-bridge'

/**
 * Injects initial host appearance (`color-scheme`, `data-codync-theme`, `data-codync-reduced-motion`, theme CSS
 * variables) and the live `codync:theme` / `codync:escape` / `codync:resize` message bridge before author scripts run.
 */
export function prepareArtifactDisplayBytes(
  rawBytes: Uint8Array,
  options: { theme: PluginThemeMode; reducedMotion: boolean; tokens?: Record<string, string> },
): Uint8Array {
  const rawHtml = new TextDecoder().decode(rawBytes)
  if (rawHtml.includes(HOST_BRIDGE_MARKER)) return rawBytes

  const payload = buildInlineThemePayload(options.theme, options.reducedMotion, options.tokens)
  const cssVars = Object.entries(payload.tokens)
    .map(([key, value]) => `${key}: ${value};`)
    .join(' ')

  const styleTag =
    `<style data-codync-host-theme>` +
    `:root { color-scheme: ${payload.colorScheme}; ${cssVars} }\n` +
    `:root[data-codync-reduced-motion="true"] *, :root[data-codync-reduced-motion="true"] *::before, :root[data-codync-reduced-motion="true"] *::after { animation-duration: 0.01ms !important; animation-iteration-count: 1 !important; transition-duration: 0.01ms !important; scroll-behavior: auto !important; }` +
    `</style>`

  const scriptTag =
    `<script ${HOST_BRIDGE_MARKER}>(function(){` +
    `var initial=${serializeForBridgeScript(payload)};` +
    `function apply(p){` +
    `if(!p||typeof p!=='object')return;` +
    `var root=document.documentElement;` +
    `if(p.theme==='light'||p.theme==='dark'){root.dataset.codyncTheme=p.theme;root.style.colorScheme=p.theme;}` +
    `if(typeof p.reducedMotion==='boolean'){root.dataset.codyncReducedMotion=String(p.reducedMotion);}` +
    `if(p.tokens&&typeof p.tokens==='object'){for(var k in p.tokens){if(Object.prototype.hasOwnProperty.call(p.tokens,k)&&/^--[a-zA-Z0-9-]+$/.test(k)){root.style.setProperty(k,String(p.tokens[k]));}}}` +
    `}` +
    `apply(initial);` +
    `window.codyncHost={setHeight:function(h){try{window.parent.postMessage({type:'codync:resize',height:Number(h)},'*')}catch(_e){}}};` +
    `window.addEventListener('message',function(e){if(e.source!==window.parent)return;var d=e.data;if(d&&d.type==='codync:theme')apply(d);});` +
    `window.addEventListener('keydown',function(e){if(e.key==='Escape'&&!e.defaultPrevented){try{window.parent.postMessage({type:'codync:escape'},'*')}catch(_e){}}});` +
    `})();<\/script>`

  const headInjection = `${styleTag}${scriptTag}`
  let outHtml: string
  if (/<head[\s>]/i.test(rawHtml)) {
    outHtml = rawHtml.replace(/<head([^>]*)>/i, (_match, attrs: string) => `<head${attrs}>${headInjection}`)
  } else if (/<html[\s>]/i.test(rawHtml)) {
    outHtml = rawHtml.replace(/<html([^>]*)>/i, (_match, attrs: string) => `<html${attrs}><head>${headInjection}</head>`)
  } else if (/<!doctype[^>]*>/i.test(rawHtml)) {
    outHtml = rawHtml.replace(/(<!doctype[^>]*>)/i, (match) => `${match}<head>${headInjection}</head>`)
  } else {
    outHtml = `<!DOCTYPE html><html><head><meta charset="utf-8">${headInjection}</head><body>${rawHtml}</body></html>`
  }

  return new TextEncoder().encode(outHtml)
}
