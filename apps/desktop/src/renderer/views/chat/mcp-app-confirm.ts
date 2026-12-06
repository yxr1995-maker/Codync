import { PLUGIN_MCP_APPS_PROTOCOL_VERSION } from '../../../shared/plugin-bridge'

import type { McpAppFrameMethod } from '../../../shared/plugin-bridge'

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
    && (entry.mimeType === 'text/html' || entry.mimeType === 'text/html+mcp')
    && typeof entry.text === 'string'
  ))
  if (!item || !item.text.startsWith('<!DOCTYPE html>') && !item.text.startsWith('<html')) {
    return { ok: false, reason: 'load' }
  }
  if (new TextEncoder().encode(item.text).byteLength > MCP_APP_MAX_UI_BYTES) return { ok: false, reason: 'large' }
  return { ok: true, html: item.text }
}

export function isConfirmationRequired(value: unknown): value is McpConfirmationRequired {
  if (!value || typeof value !== 'object') return false
  const row = value as Record<string, unknown>
  return row.confirmationRequired === true
    && typeof row.confirmationId === 'string'
    && row.confirmationId.length > 0
}

