import { PLUGIN_MCP_APPS_PROTOCOL_VERSION } from '../../../shared/plugin-bridge.ts'

import type { McpAppFrameMethod } from '../../../shared/plugin-bridge.ts'

export type McpAppsMethod = McpAppFrameMethod

export interface McpAppsRequest {
  jsonrpc: '2.0'
  id: string | number | null
  method: string
  params: Record<string, unknown>
}

export interface McpAppsRpcResponse {
  jsonrpc: '2.0'
  id: string | number | null
  result?: unknown
  error?: { code: number; message: string }
}

export interface McpToolCallParams {
  tool: string
  arguments: Record<string, unknown>
  confirmationId?: string | null
}

export interface McpToolCallOrigin {
  computerId?: string
  botId: string
  resourceUri: string
}

export interface McpCallToolArgs {
  serverId: string
  tool: string
  arguments: Record<string, unknown>
  confirmationId: string | null
  origin: McpToolCallOrigin
}

export interface McpToolCallResult {
  content?: unknown
  structuredContent?: unknown
  isError?: boolean
  [key: string]: unknown
}

export interface McpConfirmationRequired {
  confirmationRequired: true
  confirmationId: string
  serverId?: string
  tool?: string
  expiresInSec?: number
}

export interface McpUiResource {
  contents: Array<{ uri: string; mimeType: string; text: string }>
}

export const MCP_APP_MIN_HEIGHT = 180
export const MCP_APP_MAX_HEIGHT = 360
export const MCP_APP_MAX_UI_BYTES = 2 * 1024 * 1024
export const MCP_APP_DEFAULT_CONFIRM_SECONDS = 60
export const MCP_APP_HOST_PATH = './mcp-app-host.html'

export const MCP_APP_INNER_CSP =
  "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; connect-src 'none'; frame-src 'none'; base-uri 'none'; form-action 'none'"

export function resolveMcpAppHostUrl(baseHref?: string): string {
  const ref = baseHref ?? (typeof window !== 'undefined' ? window.location.href : undefined)
  if (!ref) return MCP_APP_HOST_PATH
  try {
    return new URL('mcp-app-host.html', ref).href
  } catch {
    return MCP_APP_HOST_PATH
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

/**
 * Injects the strict inner CSP and its violation monitors into the third-party
 * document itself. The result is assigned to the inner frame's `srcdoc`, so the
 * app's own HTML, styles and scripts run instead of being stored as inert data.
 */
export function buildMcpAppDoc(rawHtml: string, channelId: string): string {
  const monitor = `<script>(function(){var channel=${serializeForInlineScript(channelId)};document.addEventListener('securitypolicyviolation',function(e){try{window.parent.postMessage({channelId:channel,type:'csp',violatedDirective:e.violatedDirective||''},'*')}catch(_err){}},true);window.addEventListener('beforeunload',function(){try{window.parent.postMessage({channelId:channel,type:'navigation',detail:'inner frame navigation'},'*')}catch(_err){}},true);})();<\/script>`
  const injection = `<meta http-equiv="Content-Security-Policy" content="${MCP_APP_INNER_CSP}">${monitor}`

  if (/<head[\s>]/i.test(rawHtml)) {
    return rawHtml.replace(/<head([^>]*)>/i, `<head$1>${injection}`)
  }
  if (/<html[\s>]/i.test(rawHtml)) {
    return rawHtml.replace(/<html([^>]*)>/i, `<html$1><head>${injection}</head>`)
  }
  return `<!DOCTYPE html><html><head><meta charset="utf-8">${injection}</head><body>${rawHtml}</body></html>`
}

export function rpcError(id: McpAppsRequest['id'], code: number, message: string): McpAppsRpcResponse {
  return { jsonrpc: '2.0', id, error: { code, message } }
}

export function rpcResult(id: McpAppsRequest['id'], result: unknown): McpAppsRpcResponse {
  return { jsonrpc: '2.0', id, result }
}

export function clampMcpAppHeight(value: unknown): number {
  const n = typeof value === 'number' ? value : Number(value)
  if (!Number.isFinite(n)) return MCP_APP_MIN_HEIGHT
  return Math.max(MCP_APP_MIN_HEIGHT, Math.min(MCP_APP_MAX_HEIGHT, Math.round(n)))
}

export function safeMcpAppInitialize(): Record<string, unknown> {
  return {
    protocolVersion: PLUGIN_MCP_APPS_PROTOCOL_VERSION,
    capabilities: { sizeChange: true, toolCall: true },
    hostInfo: { name: 'Codync Desktop' },
  }
}

export function mcpUiResourceText(value: unknown): { ok: true; html: string } | { ok: false; reason: 'load' | 'large' } {
  if (!value || typeof value !== 'object') return { ok: false, reason: 'load' }
  const contents = (value as McpUiResource).contents
  if (!Array.isArray(contents) || contents.length === 0) return { ok: false, reason: 'load' }
  const item = contents.find((entry) => (
    entry
    && typeof entry === 'object'
    && typeof entry.mimeType === 'string'
    && (entry.mimeType === 'text/html' || entry.mimeType === 'text/html+mcp')
    && typeof entry.text === 'string'
  ))
  const html = item?.text.trimStart()
  if (!html || !/^(?:<!doctype\s+html[^>]*>\s*)?<(?:[a-z][a-z0-9-]*\b|!--)/i.test(html)) {
    return { ok: false, reason: 'load' }
  }
  if (new TextEncoder().encode(item!.text).byteLength > MCP_APP_MAX_UI_BYTES) return { ok: false, reason: 'large' }
  return { ok: true, html: item!.text }
}

export function isConfirmationRequired(value: unknown): value is McpConfirmationRequired {
  if (!value || typeof value !== 'object') return false
  const row = value as Record<string, unknown>
  return row.confirmationRequired === true
    && typeof row.confirmationId === 'string'
    && row.confirmationId.length > 0
}
