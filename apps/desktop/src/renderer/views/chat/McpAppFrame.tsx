import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import type { HostClient } from '../../client/host-client'
import { Button } from '../../components/Controls'
import { Text } from '../../components/Text'
import { useTr } from '../../lib/use-language'
import { useStore } from '../../store/context'
import { validateMcpAppFramePayload } from '../../../shared/plugin-bridge'
import { injectStrictCspAndMonitor, serializeForInlineScript } from './SandboxedHtmlFrame'
import { pluginFrameKey, pluginFramePool } from '../plugin-frame-pool'
import {
  clampMcpAppHeight,
  isConfirmationRequired,
  mcpUiResourceText,
  rpcError,
  rpcResult,
  safeMcpAppInitialize,
  type McpAppsRequest,
  type McpAppsRpcResponse,
  type McpCallToolArgs,
} from './mcp-app-confirm'
import './mcp-app-frame.css'

export interface McpAppFrameProps {
  computerId: string
  botId: string
  entryId: string
  serverId: string | null | undefined
  resourceUri: string
  className?: string
}

type Failure = 'load' | 'large' | 'safety' | 'server' | null

interface PendingConfirmation {
  rpcId: string | number | null
  args: McpCallToolArgs
  serverName: string
  expiresAt: number
  resolve: (response: McpAppsRpcResponse) => void
  frameKey: string
}

interface ActiveConfirmation {
  confirmationId: string
  frameKey: string
}

let activeConfirmation: ActiveConfirmation | null = null
const confirmations = new Map<string, PendingConfirmation>()
const confirmationListeners = new Set<() => void>()

function clearActiveConfirmation(): void {
  activeConfirmation = null
  for (const listener of confirmationListeners) listener()
}

function registerFrameConfirmation(frameKey: string, confirmationId: string): void {
  activeConfirmation = { confirmationId, frameKey }
  for (const listener of confirmationListeners) listener()
}

function useConfirmationState(): ActiveConfirmation | null {
  const [state, setState] = useState(activeConfirmation)
  useEffect(() => {
    const update = () => setState(activeConfirmation)
    confirmationListeners.add(update)
    update()
    return () => { confirmationListeners.delete(update) }
  }, [])
  return state
}

/** Runs a call with the frozen 4A RPC contract; injected for offline tests. */
export async function callMcpTool(client: HostClient, args: McpCallToolArgs): Promise<unknown> {
  return client.callMcpToolFromUi(args)
}

function serialized(value: unknown): string {
  return serializeForInlineScript(value)
}

/** Builds a double-sandboxed srcdoc document. Third-party HTML never becomes React markup. */
export const MCP_APP_INNER_CSP =
  "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; connect-src 'none'; frame-src 'none'; base-uri 'none'; form-action 'none'"

export const MCP_APP_OUTER_CSP =
  "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; connect-src 'none'; frame-src 'none'; base-uri 'none'; form-action 'none'"

export function buildOuterShellDoc(channelId: string): string {
  const bridge = `<script>(function(){var channel=${serialized(channelId)};var inner=null;function send(p){p.channelId=channel;window.parent.postMessage(p,'*');}window.addEventListener('message',function(ev){if(ev.source===window.parent){var p=ev.data;if(!p||p.channelId!==channel)return;if(p.type==='render'&&inner){inner.srcdoc=p.html;}return;}if(!inner||ev.source!==inner.contentWindow||!ev.data||ev.data.channelId!==channel)return;send(ev.data);});window.addEventListener('DOMContentLoaded',function(){inner=document.getElementById('mcp-app-inner');send({type:'ready'});});})();<\/script>`
  return `<!DOCTYPE html><html><head><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="${MCP_APP_OUTER_CSP}">${bridge}</head><body><iframe id="mcp-app-inner" title="MCP app content" sandbox="allow-scripts" referrerpolicy="no-referrer"></iframe></body></html>`
}

/** Builds a double-sandboxed srcdoc document. Third-party HTML never becomes React markup. */
export function buildMcpAppDoc(html: string, channelId: string): string {
  const guarded = injectStrictCspAndMonitor(html, channelId)
  const bridge = `<script>(function(){var channel=${serialized(channelId)};var pending={};function send(p){p.channelId=channel;window.parent.postMessage(p,'*');}window.addEventListener('message',function(ev){if(ev.source!==window.parent||!ev.data||ev.data.channelId!==channel)return;if(ev.data.type==='rpc-response'){var fn=pending[ev.data.id];if(fn){delete pending[ev.data.id];fn(ev.data.response);}return;}if(ev.data.type==='render'){var d=new DOMParser().parseFromString(ev.data.html,'text/html');while(document.head.firstChild)document.head.removeChild(document.head.firstChild);while(document.body.firstChild)document.body.removeChild(document.body.firstChild);var ns=d.head.childNodes,i;for(i=0;i<ns.length;i++)document.head.appendChild(document.importNode(ns[i],true));ns=d.body.childNodes;for(i=0;i<ns.length;i++)document.body.appendChild(document.importNode(ns[i],true));}});window.mcpAppCall=function(method,params){return new Promise(function(resolve){var id='m'+Math.random().toString(36).slice(2);pending[id]=resolve;send({type:'rpc-request',id:id,request:{jsonrpc:'2.0',id:id,method:method,params:params||{}}});});};window.mcpAppNotifySize=function(h){h=Math.max(180,Math.min(360,Number(h)||180));send({type:'resize',height:h});};window.addEventListener('securitypolicyviolation',function(e){send({type:'csp',violatedDirective:e.violatedDirective||''});},true);window.addEventListener('beforeunload',function(){send({type:'navigation',detail:'inner frame navigation'});});})();<\/script>`
  return `<!DOCTYPE html><html><head><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="${MCP_APP_INNER_CSP}">${bridge}</head><body><script type="application/json" id="mcp-app-doc">${serialized(guarded)}<\/script></body></html>`
}

export function McpAppFrame({ computerId, botId, entryId, serverId, resourceUri, className }: McpAppFrameProps) {
  const tr = useTr()
  const store = useStore()
  const iframeRef = useRef<HTMLIFrameElement>(null)
  const outerLoads = useRef(0)
  const loadedFrames = useRef(0)
  const channelId = useMemo(() => crypto.randomUUID(), [])
  const frameKey = useMemo(
    () => pluginFrameKey(computerId, botId, `mcp-app:${serverId ?? ''}`, `${entryId}:${resourceUri}`),
    [botId, computerId, entryId, resourceUri, serverId],
  )
  const [html, setHtml] = useState<string | null>(null)
  const [failure, setFailure] = useState<Failure>(null)
  const [height, setHeight] = useState(180)
  const [suspended, setSuspended] = useState(false)
  const activeConfirm = useConfirmationState()
  const confirm = activeConfirm?.frameKey === frameKey ? confirmations.get(activeConfirm.confirmationId) : undefined
  const confirmRef = useRef(confirm)
  confirmRef.current = confirm
  const handleRequestRef = useRef<(req: McpAppsRequest) => void>(() => {})

  const post = useCallback((payload: unknown) => {
    iframeRef.current?.contentWindow?.postMessage({ channelId, ...(payload as object) }, '*')
  }, [channelId])

  const reply = useCallback((id: McpAppsRequest['id'], response: McpAppsRpcResponse) => {
    post({ type: 'rpc-response', id, response })
  }, [post])

  const clearConfirmationForFrame = useCallback((key: string) => {
    if (activeConfirmation?.frameKey === key) clearActiveConfirmation()
    for (const [id, pending] of confirmations) {
      if (pending.frameKey !== key) continue
      confirmations.delete(id)
      pending.resolve(rpcError(id, 409, 'MCP app was paused'))
    }
  }, [])

  useEffect(() => {
    if (!resourceUri.startsWith('ui://') || !serverId) {
      setFailure(serverId ? 'load' : 'server')
      return
    }
    let cancelled = false
    void (async () => {
      try {
        const client: HostClient = await store.ready()
        const raw = await client.readMcpUiResource(serverId, resourceUri)
        if (cancelled) return
        const parsed = mcpUiResourceText(raw)
        if (!parsed.ok) {
          setFailure(parsed.reason)
          return
        }
        setHtml(parsed.html)
        setFailure(null)
      } catch {
        if (!cancelled) setFailure('load')
      }
    })()
    return () => { cancelled = true }
  }, [resourceUri, serverId, store])

  useEffect(() => {
    setSuspended(false)
    const evict = pluginFramePool.onEvict(frameKey, () => {
      clearConfirmationForFrame(frameKey)
      setHtml(null)
      setSuspended(true)
    })
    pluginFramePool.acquire(frameKey)
    return () => {
      evict()
      clearConfirmationForFrame(frameKey)
      pluginFramePool.release(frameKey)
    }
  }, [clearConfirmationForFrame, frameKey])

  useEffect(() => {
    if (!html) return
    post({ type: 'render', html: buildMcpAppDoc(html, channelId) })
  }, [channelId, html, post])

  useEffect(() => {
    const timer = window.setInterval(() => {
      const now = Date.now()
      for (const [id, pending] of confirmations) {
        if (pending.expiresAt <= now) {
          confirmations.delete(id)
          if (activeConfirmation?.confirmationId === id) clearActiveConfirmation()
          pending.resolve(rpcError(id, 408, 'Tool confirmation expired'))
        }
      }
    }, 1000)
    return () => window.clearInterval(timer)
  }, [])

  const handleRequest = useCallback(async (req: McpAppsRequest) => {
    if (req.id === null && !req.method.startsWith('ui/notifications/')) {
      return reply(req.id, rpcError(req.id, 405, 'Unsupported MCP App method'))
    }
    switch (req.method) {
      case 'ui/initialize':
        return reply(req.id, rpcResult(req.id, safeMcpAppInitialize()))
      case 'ui/size-change': {
        const next = clampMcpAppHeight(req.params.height ?? req.params.value)
        setHeight(next)
        return reply(req.id, rpcResult(req.id, { ok: true, height: next }))
      }
      case 'tools/call': {
        const params = req.params as unknown as { tool?: unknown; arguments?: unknown; confirmationId?: unknown }
        const tool = typeof params.tool === 'string' ? params.tool : ''
        const confirmationId = null
        if (!tool || !serverId) return reply(req.id, rpcError(req.id, 400, 'Invalid tool call'))
        if (confirmationId === null && activeConfirmation) {
          return reply(req.id, rpcError(req.id, 409, 'Another tool confirmation is already open'))
        }
        if (confirmationId && !confirmations.has(confirmationId)) {
          return reply(req.id, rpcError(req.id, 409, 'Tool confirmation is no longer valid'))
        }
        const args: McpCallToolArgs = {
          serverId,
          tool,
          arguments: (params.arguments && typeof params.arguments === 'object' && !Array.isArray(params.arguments) ? params.arguments : {}) as Record<string, unknown>,
          confirmationId,
          origin: { computerId, botId, resourceUri },
        }
        try {
          const client: HostClient = await store.ready()
          const result = await callMcpTool(client, args)
          if (confirmationId) {
            confirmations.delete(confirmationId)
            if (activeConfirmation?.confirmationId === confirmationId) clearActiveConfirmation()
          }
          if (isConfirmationRequired(result)) {
            if (activeConfirmation) {
              return reply(req.id, rpcError(req.id, 409, 'Another tool confirmation is already open'))
            }
            confirmations.set(result.confirmationId, {
              rpcId: req.id,
              args,
              serverName: typeof result.serverId === 'string' ? result.serverId : serverId,
              expiresAt: Date.now() + (result.expiresInSec ?? 60) * 1000,
              resolve: (response) => reply(req.id, response),
              frameKey,
            })
            registerFrameConfirmation(frameKey, result.confirmationId)
            return
          }
          return reply(req.id, rpcResult(req.id, result))
        } catch (error) {
          if (confirmationId) {
            confirmations.delete(confirmationId)
            if (activeConfirmation?.confirmationId === confirmationId) clearActiveConfirmation()
          }
          return reply(req.id, rpcError(req.id, 502, error instanceof Error ? error.message : 'Tool call failed'))
        }
      }
      case 'ui/notifications/initialized':
      case 'ui/notifications/tool-input':
      case 'ui/notifications/tool-result':
        return
      default:
        return reply(req.id, rpcError(req.id, 405, 'Unsupported MCP App method'))
    }
  }, [botId, computerId, frameKey, reply, resourceUri, serverId, store])
  handleRequestRef.current = (req) => { void handleRequest(req) }

  const stopForSafety = useCallback(() => {
    handleRequestRef.current = () => {}
    for (const [id, pending] of confirmations) {
      if (pending.frameKey !== frameKey) continue
      confirmations.delete(id)
      pending.resolve(rpcError(id, 409, 'MCP app was stopped for safety'))
    }
    if (activeConfirmation?.frameKey === frameKey) clearActiveConfirmation()
    loadedFrames.current = 0
    setHtml(null)
    setFailure('safety')
  }, [frameKey])

  useEffect(() => {
    const onMessage = (event: MessageEvent<unknown>) => {
      const outer = iframeRef.current?.contentWindow
      if (!outer || event.source !== outer) return
      const payload = event.data as { channelId?: unknown; type?: unknown; request?: unknown; height?: unknown; value?: unknown } | null
      if (!payload || typeof payload !== 'object' || payload.channelId !== channelId) return
      if (payload.type === 'ready') {
        loadedFrames.current += 1
        return
      }
      if (payload.type === 'csp' || payload.type === 'navigation' || payload.type === 'unexpected-navigation') {
        stopForSafety()
        return
      }
      if (payload.type === 'resize') {
        setHeight(clampMcpAppHeight(payload.height ?? payload.value))
        return
      }
      if (payload.type === 'rpc-request') {
        const req = validateMcpAppFramePayload(payload.request)
        if (!req) return
        handleRequestRef.current(req)
      }
    }
    window.addEventListener('message', onMessage)
    return () => window.removeEventListener('message', onMessage)
  }, [channelId, handleRequest, stopForSafety])

  const allowOnce = () => {
    const id = activeConfirm?.confirmationId
    if (!id) return
    const pending = confirmations.get(id)
    if (!pending || pending.expiresAt <= Date.now()) return
    confirmations.delete(id)
    clearActiveConfirmation()
    void (async () => {
      try {
        const client: HostClient = await store.ready()
        const result = await callMcpTool(client, { ...pending.args, confirmationId: id })
        pending.resolve(rpcResult(pending.rpcId, result))
      } catch (error) {
        pending.resolve(rpcError(pending.rpcId, 502, error instanceof Error ? error.message : 'Tool call failed'))
      }
    })()
  }

  const deny = () => {
    const id = activeConfirm?.confirmationId
    if (!id) return
    const pending = confirmations.get(id)
    confirmations.delete(id)
    clearActiveConfirmation()
    pending?.resolve(rpcError(pending.rpcId, 403, 'Tool call denied'))
  }

  const failureText = failure === 'large'
    ? tr('MCP app is too large to display')
    : failure === 'safety'
      ? tr('MCP app was stopped for safety')
      : tr('MCP app could not load')

  return (
    <div className={className ? `mcp-app-frame ${className}` : 'mcp-app-frame'} style={{ ['--mcp-app-height' as string]: `${height}px` }}>
      {suspended ? <Text size="caption" tone="secondary">{tr('Plugin paused to free memory')}</Text> : null}
      {failure ? (
        <div className="mcp-app-error" role="status">
          <Text size="caption" tone="danger">{failureText}</Text>
        </div>
      ) : (
        <iframe
          ref={iframeRef}
          title="MCP app"
          className="mcp-app-iframe"
          sandbox="allow-scripts"
          referrerPolicy="no-referrer"
          srcDoc={buildOuterShellDoc(channelId)}
          onLoad={() => {
            outerLoads.current += 1
            if (outerLoads.current > 1) stopForSafety()
          }}
        />
      )}
      {confirm ? (
        <div className="mcp-app-confirm" role="alertdialog">
          <Text size="caption" tone="text">
            {tr('Allow {name} to call {tool} once?').replaceAll('{name}', () => confirm.serverName).replaceAll('{tool}', () => confirm.args.tool)}
          </Text>
          <Text size="caption" tone="secondary">{tr('This tool may change data. It is allowed for this call only.')}</Text>
          <div className="mcp-app-confirm-actions">
            <Button kind="secondary" onClick={deny}>{tr('Deny')}</Button>
            <Button kind="primary" onClick={allowOnce}>{tr('Allow once')}</Button>
          </div>
        </div>
      ) : null}
    </div>
  )
}
