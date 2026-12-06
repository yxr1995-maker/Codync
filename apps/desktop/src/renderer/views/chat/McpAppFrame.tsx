import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import type { HostClient } from '../../client/host-client'
import { Button } from '../../components/Controls'
import { Text } from '../../components/Text'
import { useTr } from '../../lib/use-language'
import { useStore } from '../../store/context'
import { validateMcpAppRpcEnvelope } from '../../../shared/plugin-bridge'
import { pluginFrameKey, pluginFramePool } from '../plugin-frame-pool'
import {
  buildMcpAppDoc,
  mcpUiResourceText,
  resolveMcpAppHostUrl,
  type McpAppsRequest,
  type McpAppsRpcResponse,
  type McpCallToolArgs,
  type McpConfirmationRequired,
} from './mcp-app-confirm.ts'
import { dispatchMcpAppMessage, mcpAppConfirmations } from './mcp-app-rpc.ts'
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

interface ActiveConfirmation {
  id: string
  serverName: string
  tool: string
}

/** Runs a call with the frozen 4A RPC contract; injected for offline tests. */
export async function callMcpTool(client: HostClient, args: McpCallToolArgs): Promise<unknown> {
  return client.callMcpToolFromUi(args)
}

async function callMcpToolFromStore(store: ReturnType<typeof useStore>, args: McpCallToolArgs, generation: number, frame: { current: number }): Promise<unknown> {
  const client: HostClient = await store.ready()
  if (generation !== frame.current) throw new Error('MCP app frame is no longer active')
  return callMcpTool(client, args)
}

export function McpAppFrame({ computerId, botId, entryId, serverId, resourceUri, className }: McpAppFrameProps) {
  const tr = useTr()
  const store = useStore()
  const iframeRef = useRef<HTMLIFrameElement>(null)
  const outerLoads = useRef(0)
  const outerReadyRef = useRef(false)
  const aliveRef = useRef(true)
  const generationRef = useRef(0)
  const channelId = useMemo(() => crypto.randomUUID(), [])
  const frameKey = useMemo(
    () => pluginFrameKey(computerId, botId, `mcp-app:${serverId ?? ''}`, `${entryId}:${resourceUri}`),
    [botId, computerId, entryId, resourceUri, serverId],
  )
  const hostUrl = useMemo(() => resolveMcpAppHostUrl(), [])
  const [html, setHtml] = useState<string | null>(null)
  const [failure, setFailure] = useState<Failure>(null)
  const [height, setHeight] = useState(180)
  const [suspended, setSuspended] = useState(false)
  const [rendering, setRendering] = useState(0)
  const [activeConfirmation, setActiveConfirmation] = useState<ActiveConfirmation | null>(null)
  const sendRef = useRef<(response: McpAppsRpcResponse) => void>(() => {})
  const requestRef = useRef<(req: McpAppsRequest) => void>(() => {})

  const post = useCallback((payload: unknown) => {
    iframeRef.current?.contentWindow?.postMessage({ channelId, ...(payload as object) }, '*')
  }, [channelId])

  const reply = useCallback((id: McpAppsRequest['id'], response: McpAppsRpcResponse) => {
    post({ type: 'rpc-response', id, response })
  }, [post])

  useEffect(() => mcpAppConfirmations.subscribe(() => {
    const active = mcpAppConfirmations.getActiveForFrame(frameKey)
    setActiveConfirmation(active ? {
      id: active.id,
      serverName: active.pending.serverName,
      tool: active.pending.args.tool,
    } : null)
  }), [frameKey])

  const invalidate = useCallback((message: string) => {
    generationRef.current += 1
    aliveRef.current = false
    outerReadyRef.current = false
    outerLoads.current = 0
    sendRef.current = () => {}
    requestRef.current = () => {}
    mcpAppConfirmations.clearFrame(frameKey, 409, message)
  }, [frameKey])

  const load = useCallback(() => {
    pluginFramePool.acquire(frameKey)
    generationRef.current += 1
    aliveRef.current = true
    outerReadyRef.current = false
    outerLoads.current = 0
    sendRef.current = () => {}
    requestRef.current = () => {}
    setSuspended(false)
    setFailure(null)
    setHtml(null)
    setRendering((n) => n + 1)
  }, [frameKey])

  useEffect(() => {
    if (!resourceUri.startsWith('ui://') || !serverId) {
      setFailure(serverId ? 'load' : 'server')
      return
    }
    let cancelled = false
    const generation = generationRef.current
    void (async () => {
      try {
        const client: HostClient = await store.ready()
        const raw = await client.readMcpUiResource(serverId, resourceUri)
        if (cancelled || generation !== generationRef.current || !aliveRef.current) return
        const parsed = mcpUiResourceText(raw)
        if (!parsed.ok) {
          setFailure(parsed.reason)
          return
        }
        setHtml(parsed.html)
        setFailure(null)
      } catch {
        if (!cancelled && generation === generationRef.current && aliveRef.current) setFailure('load')
      }
    })()
    return () => { cancelled = true }
  }, [resourceUri, serverId, store, rendering])

  useEffect(() => {
    generationRef.current += 1
    aliveRef.current = true
    const generation = generationRef.current
    const evict = pluginFramePool.onEvict(frameKey, () => {
      invalidate('MCP app was paused')
      setHtml(null)
      setSuspended(true)
    })
    pluginFramePool.acquire(frameKey)
    return () => {
      evict()
      if (generation === generationRef.current) invalidate('MCP app was paused')
      pluginFramePool.release(frameKey)
    }
  }, [frameKey, invalidate])

  const postRender = useCallback(() => {
    if (!html || !outerReadyRef.current || !aliveRef.current) return
    post({ type: 'render', html: buildMcpAppDoc(html, channelId) })
  }, [channelId, html, post])

  useEffect(() => {
    if (!suspended && !failure) postRender()
  }, [failure, postRender, suspended])

  useEffect(() => {
    const timer = window.setInterval(() => mcpAppConfirmations.expire(Date.now()), 1000)
    return () => window.clearInterval(timer)
  }, [])

  requestRef.current = (req) => {
    void dispatchMcpAppMessage(req, {
      serverId,
      computerId,
      botId,
      resourceUri,
      callTool: (args: McpCallToolArgs) => callMcpToolFromStore(store, args, generationRef.current, generationRef),
      isAlive: () => aliveRef.current && generationRef.current > 0,
      onHeight: setHeight,
      onConfirmation: (result: McpConfirmationRequired, args, rpcId) => {
        mcpAppConfirmations.add(result, args, rpcId, (response) => sendRef.current(response), frameKey)
      },
      getActiveConfirmationId: () => mcpAppConfirmations.getActiveId(),
    }).then((response) => {
      if (response && aliveRef.current) reply(req.id, response)
    })
  }

  const stopForSafety = useCallback(() => {
    invalidate('MCP app was stopped for safety')
    setHtml(null)
    setFailure('safety')
  }, [invalidate])

  useEffect(() => {
    const onMessage = (event: MessageEvent<unknown>) => {
      const outer = iframeRef.current?.contentWindow
      if (!outer || event.source !== outer) return
      const payload = event.data as { channelId?: unknown; type?: unknown; request?: unknown } | null
      if (!payload || typeof payload !== 'object') return
      if (payload.type === 'ready') {
        outerReadyRef.current = true
        postRender()
        return
      }
      if (payload.channelId !== channelId) return
      if (payload.type === 'csp' || payload.type === 'navigation' || payload.type === 'unexpected-navigation') {
        stopForSafety()
        return
      }
      if (payload.type === 'rpc-request') {
        const req = validateMcpAppRpcEnvelope(payload.request)
        if (!req) return
        sendRef.current = (response) => reply(req.id, response)
        requestRef.current(req)
      }
    }
    window.addEventListener('message', onMessage)
    return () => window.removeEventListener('message', onMessage)
  }, [channelId, postRender, reply, stopForSafety])

  const allowOnce = () => {
    if (!activeConfirmation) return
    const generation = generationRef.current
    mcpAppConfirmations.allowOnce(
      activeConfirmation.id,
      (args) => callMcpToolFromStore(store, args, generation, generationRef),
      () => aliveRef.current && generation === generationRef.current,
    )
  }

  const deny = () => {
    if (activeConfirmation) mcpAppConfirmations.deny(activeConfirmation.id)
  }

  const failureText = failure === 'large'
    ? tr('MCP app is too large to display')
    : failure === 'safety'
      ? tr('MCP app was stopped for safety')
      : tr('MCP app could not load')

  return (
    <div className={className ? `mcp-app-frame ${className}` : 'mcp-app-frame'} style={{ ['--mcp-app-height' as string]: `${height}px` }}>
      {suspended ? (
        <div className="mcp-app-paused">
          <Text size="caption" tone="secondary">{tr('Plugin paused to free memory')}</Text>
          <Button kind="secondary" onClick={load}>{tr('Try again')}</Button>
        </div>
      ) : null}
      {failure ? (
        <div className="mcp-app-error" role="status">
          <Text size="caption" tone="danger">{failureText}</Text>
        </div>
      ) : !suspended ? (
        <iframe
          ref={iframeRef}
          title="MCP app"
          className="mcp-app-iframe"
          sandbox="allow-scripts"
          referrerPolicy="no-referrer"
          src={hostUrl}
          onLoad={() => {
            outerLoads.current += 1
            if (outerLoads.current > 1) stopForSafety()
          }}
        />
      ) : null}
      {activeConfirmation && !suspended ? (
        <div className="mcp-app-confirm" role="alertdialog">
          <Text size="caption" tone="text">
            {tr('Allow {name} to call {tool} once?').replaceAll('{name}', () => activeConfirmation.serverName).replaceAll('{tool}', () => activeConfirmation.tool)}
          </Text>
          <Text size="caption" tone="secondary">{tr('This tool may change data. It is allowed for this call only.')}</Text>
          <div className="mcp-app-confirm-actions">
            <Button kind="secondary" onClick={deny}>{tr('Deny')}</Button>
            <Button kind="secondary" onClick={allowOnce}>{tr('Allow once')}</Button>
          </div>
        </div>
      ) : null}
    </div>
  )
}
