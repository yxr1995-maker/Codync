import type { ValidatedMcpAppRpcEnvelope } from '../../../shared/plugin-bridge.ts'
import {
  MCP_APP_DEFAULT_CONFIRM_SECONDS,
  clampMcpAppHeight,
  isConfirmationRequired,
  rpcError,
  rpcResult,
  safeMcpAppInitialize,
  type McpAppsRequest,
  type McpAppsRpcResponse,
  type McpCallToolArgs,
  type McpConfirmationRequired,
} from './mcp-app-confirm.ts'

export interface McpAppDispatcherOptions {
  serverId: string | null | undefined
  computerId: string
  botId: string
  resourceUri: string
  callTool: (args: McpCallToolArgs) => Promise<unknown>
  isAlive: () => boolean
  onHeight: (height: number) => void
  onConfirmation: (confirmation: McpConfirmationRequired, args: McpCallToolArgs, rpcId: McpAppsRequest['id']) => void
  getActiveConfirmationId: () => string | null
}

export interface PendingConfirmation {
  rpcId: string | number | null
  args: McpCallToolArgs
  serverName: string
  expiresAt: number
  resolve: (response: McpAppsRpcResponse) => void
  frameKey: string
  called: boolean
}

const NOTIFICATION_METHODS = new Set([
  'ui/notifications/initialized',
  'ui/notifications/tool-input',
  'ui/notifications/tool-result',
])

type IncomingRequest = McpAppsRequest | ValidatedMcpAppRpcEnvelope

function isNotification(request: IncomingRequest): boolean {
  if ('isNotification' in request) return request.isNotification
  return !Object.hasOwn(request, 'id')
}

function unsupported(request: IncomingRequest): McpAppsRpcResponse | undefined {
  if (isNotification(request)) return undefined
  return rpcError(request.id, 405, 'Unsupported MCP App method')
}

export async function dispatchMcpAppMessage(
  request: IncomingRequest,
  options: McpAppDispatcherOptions,
): Promise<McpAppsRpcResponse | undefined> {
  if (!options.isAlive()) return undefined
  if (request.method.startsWith('ui/notifications/') && !NOTIFICATION_METHODS.has(request.method)) {
    return unsupported(request)
  }

  switch (request.method) {
    case 'ui/initialize':
      return rpcResult(request.id, safeMcpAppInitialize())
    case 'ui/size-change': {
      const height = clampMcpAppHeight(request.params.height ?? request.params.value)
      options.onHeight(height)
      return rpcResult(request.id, { ok: true, height })
    }
    case 'tools/call': {
      const params = request.params
      const tool = typeof params.name === 'string' ? params.name : typeof params.tool === 'string' ? params.tool : ''
      if (!tool || !options.serverId) return rpcError(request.id, 400, 'Invalid tool call')
      if (options.getActiveConfirmationId()) return rpcError(request.id, 409, 'Another tool confirmation is already open')
      const args: McpCallToolArgs = {
        serverId: options.serverId,
        tool,
        arguments: params.arguments && typeof params.arguments === 'object' && !Array.isArray(params.arguments)
          ? params.arguments as Record<string, unknown>
          : {},
        confirmationId: null,
        origin: { computerId: options.computerId, botId: options.botId, resourceUri: options.resourceUri },
      }
      try {
        const result = await options.callTool(args)
        if (!options.isAlive()) return undefined
        if (!isConfirmationRequired(result)) return rpcResult(request.id, result)
        if (options.getActiveConfirmationId()) return rpcError(request.id, 409, 'Another tool confirmation is already open')
        options.onConfirmation(result, args, request.id)
        return undefined
      } catch (error) {
        if (!options.isAlive()) return undefined
        return rpcError(request.id, 502, error instanceof Error ? error.message : 'Tool call failed')
      }
    }
    case 'ui/notifications/initialized':
    case 'ui/notifications/tool-input':
    case 'ui/notifications/tool-result':
      return undefined
    default:
      return unsupported(request)
  }
}

export function consumeConfirmation(id: string, controller: McpAppConfirmationController): PendingConfirmation | undefined {
  const pending = controller.getPending(id)
  if (!pending || pending.called || pending.expiresAt <= Date.now()) return undefined
  pending.called = true
  controller.deletePending(id)
  controller.clearActive(id)
  return pending
}

/**
 * One gate for every mounted MCP App frame: a write confirmation opened in one
 * frame blocks tool calls in all of them. Frames subscribe with their own key
 * and only render the confirmation that belongs to them.
 */
export class McpAppConfirmationController {
  private readonly pending = new Map<string, PendingConfirmation>()
  private readonly listeners = new Set<() => void>()
  private activeId: string | null = null

  subscribe(listener: () => void): () => void {
    this.listeners.add(listener)
    listener()
    return () => { this.listeners.delete(listener) }
  }

  private notify(): void {
    for (const listener of [...this.listeners]) listener()
  }

  getActive(): { id: string; pending: PendingConfirmation } | null {
    const id = this.activeId
    if (!id) return null
    const pending = this.pending.get(id)
    return pending ? { id, pending } : null
  }

  getActiveForFrame(frameKey: string): { id: string; pending: PendingConfirmation } | null {
    const active = this.getActive()
    return active?.pending.frameKey === frameKey ? active : null
  }

  getActiveId(): string | null {
    return this.activeId
  }

  getPending(id: string): PendingConfirmation | undefined {
    return this.pending.get(id)
  }

  add(result: McpConfirmationRequired, args: McpCallToolArgs, rpcId: McpAppsRequest['id'], resolve: (response: McpAppsRpcResponse) => void, frameKey: string): void {
    this.pending.set(result.confirmationId, {
      rpcId,
      args,
      serverName: typeof result.serverId === 'string' ? result.serverId : args.serverId,
      expiresAt: Date.now() + (result.expiresInSec ?? MCP_APP_DEFAULT_CONFIRM_SECONDS) * 1000,
      resolve,
      frameKey,
      called: false,
    })
    this.activeId = result.confirmationId
    this.notify()
  }

  deletePending(id: string): void {
    this.pending.delete(id)
    this.notify()
  }

  clearActive(id?: string): void {
    if (!id || this.activeId === id) {
      this.activeId = null
      this.notify()
    }
  }

  allowOnce(id: string, callTool: (args: McpCallToolArgs) => Promise<unknown>, isAlive: () => boolean): void {
    if (!isAlive()) return
    const pending = consumeConfirmation(id, this)
    if (!pending) return
    void (async () => {
      try {
        const result = await callTool({ ...pending.args, confirmationId: id })
        if (!isAlive()) return
        pending.resolve(rpcResult(pending.rpcId, result))
      } catch (error) {
        if (!isAlive()) return
        pending.resolve(rpcError(pending.rpcId, 502, error instanceof Error ? error.message : 'Tool call failed'))
      }
    })()
  }

  deny(id: string): void {
    const pending = consumeConfirmation(id, this)
    pending?.resolve(rpcError(pending.rpcId, 403, 'Tool call denied'))
  }

  expire(now: number): void {
    for (const [id, pending] of this.pending) {
      if (pending.expiresAt > now) continue
      this.pending.delete(id)
      this.clearActive(id)
      pending.resolve(rpcError(pending.rpcId, 408, 'Tool confirmation expired'))
    }
  }

  clearFrame(frameKey: string, code: number, message: string): void {
    for (const [id, pending] of this.pending) {
      if (pending.frameKey !== frameKey) continue
      this.pending.delete(id)
      this.clearActive(id)
      pending.resolve(rpcError(pending.rpcId, code, message))
    }
  }
}

/** The single gate shared by every mounted frame; tests construct their own controller. */
export const mcpAppConfirmations = new McpAppConfirmationController()
