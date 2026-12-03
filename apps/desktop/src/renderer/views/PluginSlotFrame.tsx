import { useCallback, useEffect, useRef, useState } from 'react'
import {
  buildPluginFrameURL,
  PLUGIN_BRIDGE_API_VERSION,
  PLUGIN_BRIDGE_MESSAGE_KIND,
  PLUGIN_MCP_APPS_PROTOCOL_VERSION,
  pluginOrigin,
  validateBridgePayload,
  validateBridgePostMessage,
  validateMcpAppsPayload,
  validateMcpAppsPostMessage,
  type BridgeEventMessage,
  type BridgeResponseMessage,
  type ValidatedBridgeRequest,
  type ValidatedMcpAppsRequest,
} from '@shared/plugin-bridge'
import { Text } from '../components/Text'
import { useModel } from '../lib/observable'
import { useDark } from '../lib/theme'
import { useTr } from '../lib/use-language'
import type { BotStore } from '../store/bot-store'
import {
  assertBoundBotId,
  getPluginUiState,
  hasDraftWriteScope,
  hasScope,
  isExternalHttpOrMailto,
  isPluginApiV2,
  pluginFrameKey,
  pluginFramePool,
  resolvePluginSandboxState,
  sanitizeWatchTopic,
  SCOPE_CHAT_ATTACHMENTS_READ,
  SCOPE_CHAT_CONTEXT_READ,
  setPluginUiState,
  subscribePluginSettingsChanged,
  type BridgeWatchTopic,
} from './plugin-sandbox'
import { pluginThemeSnapshot } from './plugin-theme'
import './plugin-slot-frame.css'

export interface PluginSlotFrameProps {
  computerId: string
  pluginId: string
  entry?: string
  boundBotId: string
  store: BotStore | null
  onReady?: () => void
  onError?: (reason: string) => void
  className?: string
  toolContext?: unknown
}

/** Compact iframe+bridge host for chat slots (attachment viewer, right panel, message card). */
export function PluginSlotFrame({
  computerId,
  pluginId,
  entry,
  boundBotId,
  store,
  onReady,
  onError,
  className,
  toolContext,
}: PluginSlotFrameProps) {
  const tr = useTr()
  const dark = useDark()
  const model = useModel(store)
  const online = !!model && model.connection.kind === 'online' && !model.mismatch
  const plugin = model?.plugins.find((p) => p.id === pluginId) ?? null
  const resolution = resolvePluginSandboxState(online, plugin, entry)

  const iframeRef = useRef<HTMLIFrameElement | null>(null)
  const portRef = useRef<MessagePort | null>(null)
  const watchedTopicsRef = useRef(new Set<BridgeWatchTopic>())
  const onReadyRef = useRef(onReady)
  const onErrorRef = useRef(onError)
  onReadyRef.current = onReady
  onErrorRef.current = onError

  const frameKey = pluginFrameKey(computerId, boundBotId, pluginId, entry || 'default')
  const expectedOrigin = pluginOrigin(pluginId)
  const effectiveHash = resolution.status === 'ready' ? resolution.bundleHash : null
  const [reloadNonce, setReloadNonce] = useState(0)
  const [frameSuspended, setFrameSuspended] = useState(false)

  const closePort = useCallback(() => {
    if (portRef.current) {
      portRef.current.onmessage = null
      try {
        portRef.current.close()
        // eslint-disable-next-line no-restricted-syntax -- a port that is already closed needs nothing more
      } catch {}
      portRef.current = null
    }
  }, [])

  useEffect(() => {
    if (resolution.status === 'unavailable') {
      onErrorRef.current?.(resolution.reason)
      window.codync.plugins.invalidateSession(computerId, pluginId)
      watchedTopicsRef.current.clear()
      closePort()
    }
  }, [closePort, computerId, pluginId, resolution])

  useEffect(() => {
    if (resolution.status === 'ready' && effectiveHash) {
      window.codync.plugins.activateFrame(computerId, pluginId, effectiveHash)
    }
  }, [computerId, effectiveHash, pluginId, resolution.status])

  useEffect(() => {
    if (resolution.status !== 'ready' || !effectiveHash) return
    pluginFramePool.acquire(frameKey)
    setFrameSuspended(false)
    const off = pluginFramePool.onEvict(frameKey, () => {
      setFrameSuspended(true)
      closePort()
    })
    return () => {
      off()
      pluginFramePool.release(frameKey)
    }
  }, [closePort, effectiveHash, frameKey, resolution.status])

  useEffect(() => () => closePort(), [closePort])

  const sendToFrame = useCallback(
    (payload: BridgeResponseMessage | BridgeEventMessage) => {
      if (portRef.current) {
        try {
          portRef.current.postMessage(payload)
          return
          // eslint-disable-next-line no-restricted-syntax -- a port that cannot receive a message falls back to the window
        } catch {}
      }
      const win = iframeRef.current?.contentWindow
      if (win) win.postMessage(payload, expectedOrigin)
    },
    [expectedOrigin],
  )

  const handleBridgeRequest = useCallback(
    async (req: ValidatedBridgeRequest) => {
      const replyOk = (result: unknown) => {
        sendToFrame({
          kind: PLUGIN_BRIDGE_MESSAGE_KIND,
          apiVersion: PLUGIN_BRIDGE_API_VERSION,
          id: req.id,
          ok: true,
          result,
        })
      }
      const replyErr = (status: number, message: string) => {
        sendToFrame({
          kind: PLUGIN_BRIDGE_MESSAGE_KIND,
          apiVersion: PLUGIN_BRIDGE_API_VERSION,
          id: req.id,
          ok: false,
          error: { status, message },
        })
      }

      if (resolution.status !== 'ready' || !effectiveHash) {
        replyErr(403, 'Plugin is not active.')
        return
      }

      try {
        switch (req.method) {
          case 'host.watch':
          case 'events.on': {
            const topic = sanitizeWatchTopic(req.params.topic)
            if (!topic) return replyErr(400, 'Unsupported watch topic')
            watchedTopicsRef.current.add(topic)
            return replyOk({ ok: true, topic })
          }
          case 'host.unwatch': {
            const topic = sanitizeWatchTopic(req.params.topic)
            if (!topic) return replyErr(400, 'Unsupported watch topic')
            watchedTopicsRef.current.delete(topic)
            return replyOk({ ok: true, topic })
          }
          case 'host.getActiveContext':
            return replyOk({ computerId, activeBotId: boundBotId })
          case 'ui.getTheme': {
            const theme = pluginThemeSnapshot(document.documentElement, dark)
            return replyOk({ resolved: theme.mode, ...theme })
          }
          case 'ui.draftMessage':
          case 'chat.setDraft': {
            if (!hasDraftWriteScope(plugin)) return replyErr(403, 'Plugin lacks chat:draft:write scope')
            const requested = typeof req.params.botId === 'string' ? req.params.botId.trim() : ''
            const bound = assertBoundBotId(boundBotId, requested || boundBotId)
            if (!bound.ok) return replyErr(bound.status, bound.message)
            const draftText = typeof req.params.text === 'string' ? req.params.text : ''
            if (!store || !model?.bots.has(bound.botId)) return replyErr(404, 'Bot not found')
            const mode = typeof req.params.mode === 'string' ? req.params.mode : 'replace'
            const previous = store.composerDrafts.get(bound.botId) ?? ''
            store.composerDrafts.set(bound.botId, mode === 'append' ? `${previous}${draftText}` : draftText)
            return replyOk({ ok: true, botId: bound.botId })
          }
          case 'ui.sendMessage':
            if (isPluginApiV2(plugin)) return replyErr(403, 'ui.sendMessage is forbidden for codync/plugin/v2')
            return replyErr(403, 'ui.sendMessage is not available in compact slots')
          case 'chat.getContext': {
            if (!hasScope(plugin, SCOPE_CHAT_CONTEXT_READ)) {
              return replyErr(403, 'Plugin lacks chat:context:read scope')
            }
            const bound = assertBoundBotId(
              boundBotId,
              typeof req.params.botId === 'string' ? req.params.botId : boundBotId,
            )
            if (!bound.ok) return replyErr(bound.status, bound.message)
            const bot = model?.bots.get(bound.botId)
            if (!store || !bot) return replyErr(404, 'Bot not found')
            const limitRaw = typeof req.params.messageLimit === 'number' ? req.params.messageLimit : 20
            const limit = Math.max(1, Math.min(50, Math.floor(limitRaw)))
            const entries = (model?.entries.get(bound.botId) ?? []).slice(-limit)
            return replyOk({
              botId: bound.botId,
              isGroup: bot.kind === 'group',
              members: (bot.members ?? []).map((id) => ({ id, name: model?.bots.get(id)?.name })),
              recentMessages: entries.map((row) => ({
                id: row.id,
                role: row.kind,
                text: typeof row.data?.text === 'string' ? row.data.text : '',
                createdAt: row.createdAt,
                hasAttachments: Boolean(
                  (row.data as { attachments?: unknown[] } | undefined)?.attachments?.length,
                ),
              })),
              hasWorkspace: Boolean(bot.cwd),
              workspaceLabel: bot.cwd || null,
            })
          }
          case 'attachment.listRecent':
          case 'attachment.getHandle':
          case 'attachment.issueHandle': {
            if (!hasScope(plugin, SCOPE_CHAT_ATTACHMENTS_READ)) {
              return replyErr(403, 'Plugin lacks chat:attachments:read scope')
            }
            const bound = assertBoundBotId(
              boundBotId,
              typeof req.params.botId === 'string' ? req.params.botId : boundBotId,
            )
            if (!bound.ok) return replyErr(bound.status, bound.message)
            const result = await window.codync.plugins.bridgeCall(
              computerId,
              pluginId,
              effectiveHash,
              req.method === 'attachment.listRecent' ? 'attachment.listRecent' : 'attachment.getHandle',
              { ...req.params, botId: bound.botId },
              bound.botId,
            )
            return replyOk(result)
          }
          case 'ui.getState':
            return replyOk(getPluginUiState(frameKey))
          case 'ui.setState': {
            try {
              setPluginUiState(frameKey, req.params.state)
              return replyOk({ ok: true })
            } catch (error) {
              const err = error as { status?: number; message?: string }
              return replyErr(err.status ?? 413, err.message ?? 'ui state too large')
            }
          }
          case 'ui.openLink': {
            const url = req.params.url
            if (!isExternalHttpOrMailto(url)) {
              return replyErr(400, 'Only https, http, and mailto links are allowed')
            }
            window.codync.plugins.openExternal(url)
            return replyOk({ ok: true })
          }
          case 'ui.notify':
            return replyOk({ ok: true })
          case 'ui.openBot':
          case 'ui.openWorkspaceFile':
            return replyErr(501, 'Not available in compact plugin slots')
          default: {
            const bound = assertBoundBotId(boundBotId, boundBotId)
            if (!bound.ok) return replyErr(bound.status, bound.message)
            const result = await window.codync.plugins.bridgeCall(
              computerId,
              pluginId,
              effectiveHash,
              req.method,
              req.params,
              bound.botId,
            )
            return replyOk(result)
          }
        }
      } catch (error) {
        const err = error as { status?: number; message?: string }
        replyErr(typeof err?.status === 'number' ? err.status : 500, err?.message ?? 'Bridge request failed')
      }
    },
    [
      boundBotId,
      computerId,
      dark,
      effectiveHash,
      frameKey,
      model?.bots,
      model?.entries,
      plugin,
      pluginId,
      resolution.status,
      sendToFrame,
      store,
    ],
  )

  const handleMcpAppsRequest = useCallback(
    async (req: ValidatedMcpAppsRequest) => {
      const reply = (payload: Record<string, unknown>) => {
        if (portRef.current) {
          try {
            portRef.current.postMessage(payload)
            return
            // eslint-disable-next-line no-restricted-syntax -- a closed port falls back to window.postMessage
          } catch {}
        }
        iframeRef.current?.contentWindow?.postMessage(payload, expectedOrigin)
      }
      const ok = (result: unknown) => {
        if (req.id === null) return
        reply({ jsonrpc: '2.0', id: req.id, result })
      }
      const fail = (code: number, message: string) => {
        if (req.id === null) return
        reply({ jsonrpc: '2.0', id: req.id, error: { code, message } })
      }

      switch (req.method) {
        case 'ui/initialize':
          return ok({
            protocolVersion: PLUGIN_MCP_APPS_PROTOCOL_VERSION,
            capabilities: {
              openLinks: true,
              message: { draftOnly: true },
              sizeChange: true,
              updateModelContext: true,
            },
            hostInfo: { name: 'Codync Desktop', version: '2.56.0' },
          })
        case 'ui/message': {
          if (!hasDraftWriteScope(plugin)) return fail(403, 'Plugin lacks chat:draft:write scope')
          const text =
            typeof req.params.text === 'string'
              ? req.params.text
              : typeof req.params.message === 'string'
                ? req.params.message
                : ''
          const bound = assertBoundBotId(boundBotId, boundBotId)
          if (!bound.ok) return fail(bound.status, bound.message)
          if (!store || !model?.bots.has(bound.botId)) return fail(404, 'Bot not found')
          store.composerDrafts.set(bound.botId, text)
          return ok({ ok: true, drafted: true, sent: false })
        }
        case 'ui/open-link': {
          const url = req.params.url
          if (!isExternalHttpOrMailto(url)) return fail(400, 'Only https, http, and mailto links are allowed')
          window.codync.plugins.openExternal(url)
          return ok({ ok: true })
        }
        case 'ui/call-tool':
          return fail(501, 'ui/call-tool is hosted in Slice 4-3 tool cards')
        case 'ui/update-model-context':
        case 'ui/size-change':
        case 'ui/notifications/initialized':
        case 'ui/notifications/tool-input':
        case 'ui/notifications/tool-result':
          return ok({ ok: true })
        default:
          return fail(405, 'Unsupported MCP Apps method')
      }
    },
    [boundBotId, expectedOrigin, model?.bots, plugin, store],
  )

  useEffect(() => {
    const onMessage = (event: MessageEvent<unknown>) => {
      const bridgeReq = validateBridgePostMessage(event, iframeRef.current?.contentWindow, expectedOrigin)
      if (bridgeReq) {
        void handleBridgeRequest(bridgeReq)
        return
      }
      const mcpReq = validateMcpAppsPostMessage(event, iframeRef.current?.contentWindow, expectedOrigin)
      if (mcpReq) void handleMcpAppsRequest(mcpReq)
    }
    window.addEventListener('message', onMessage)
    return () => window.removeEventListener('message', onMessage)
  }, [expectedOrigin, handleBridgeRequest, handleMcpAppsRequest])

  useEffect(() => {
    if (!model || resolution.status !== 'ready') return
    if (watchedTopicsRef.current.has('bots')) {
      sendToFrame({
        kind: PLUGIN_BRIDGE_MESSAGE_KIND,
        apiVersion: PLUGIN_BRIDGE_API_VERSION,
        event: 'bots',
        payload: { rev: model.bots.size },
      })
    }
    if (watchedTopicsRef.current.has('plugins')) {
      sendToFrame({
        kind: PLUGIN_BRIDGE_MESSAGE_KIND,
        apiVersion: PLUGIN_BRIDGE_API_VERSION,
        event: 'plugins',
        payload: { rev: model.pluginsRev },
      })
    }
  }, [model, model?.bots, model?.pluginsRev, resolution.status, sendToFrame])

  useEffect(() => {
    if (resolution.status !== 'ready' || !effectiveHash) return
    const theme = pluginThemeSnapshot(document.documentElement, dark)
    sendToFrame({
      kind: PLUGIN_BRIDGE_MESSAGE_KIND,
      apiVersion: PLUGIN_BRIDGE_API_VERSION,
      event: 'theme',
      payload: { resolved: theme.mode, ...theme },
    })
  }, [dark, effectiveHash, resolution.status, sendToFrame])

  useEffect(() => {
    if (resolution.status !== 'ready' || toolContext === undefined) return
    const ctx = toolContext as { command?: unknown } | null
    const event = ctx && typeof ctx === 'object' && typeof ctx.command === 'string' ? 'command:invoked' : 'attachment:selected'
    sendToFrame({
      kind: PLUGIN_BRIDGE_MESSAGE_KIND,
      apiVersion: PLUGIN_BRIDGE_API_VERSION,
      event,
      payload: toolContext,
    })
  }, [resolution.status, sendToFrame, toolContext])

  useEffect(() => {
    if (resolution.status !== 'ready') return
    return subscribePluginSettingsChanged(computerId, pluginId, (settings) => {
      sendToFrame({
        kind: PLUGIN_BRIDGE_MESSAGE_KIND,
        apiVersion: PLUGIN_BRIDGE_API_VERSION,
        event: 'settings:changed',
        payload: { pluginId, settings },
      })
    })
  }, [computerId, pluginId, resolution.status, sendToFrame])

  const sendInit = useCallback(() => {
    const win = iframeRef.current?.contentWindow
    if (!win) return
    closePort()
    const channel = new MessageChannel()
    channel.port1.onmessage = (ev: MessageEvent<unknown>) => {
      const req = validateBridgePayload(ev.data)
      if (req) {
        void handleBridgeRequest(req)
        return
      }
      const mcp = validateMcpAppsPayload(ev.data)
      if (mcp) void handleMcpAppsRequest(mcp)
    }
    channel.port1.start?.()
    portRef.current = channel.port1
    win.postMessage(
      {
        kind: PLUGIN_BRIDGE_MESSAGE_KIND,
        apiVersion: PLUGIN_BRIDGE_API_VERSION,
        type: 'init',
        parentOrigin: window.location.origin,
        theme: pluginThemeSnapshot(document.documentElement, dark),
        toolContext: toolContext ?? null,
      },
      expectedOrigin,
      [channel.port2],
    )
    onReadyRef.current?.()
  }, [closePort, dark, expectedOrigin, handleBridgeRequest, handleMcpAppsRequest, toolContext])

  if (resolution.status !== 'ready' || !effectiveHash) {
    return (
      <div className={`plugin-slot-frame plugin-slot-frame-fallback ${className ?? ''}`} data-plugin-slot={pluginId}>
        <Text as="div" size="callout" tone="secondary">
          {tr(resolution.status === 'unavailable' ? resolution.reason : 'Plugin is not active.')}
        </Text>
      </div>
    )
  }

  if (frameSuspended) {
    return (
      <div className={`plugin-slot-frame plugin-slot-frame-fallback ${className ?? ''}`} data-plugin-slot={pluginId} data-plugin-suspended="true">
        <Text as="div" size="callout" tone="secondary">
          {tr('Plugin paused to free memory')}
        </Text>
        <button
          type="button"
          className="plugin-slot-reactivate"
          onClick={() => {
            pluginFramePool.acquire(frameKey)
            setFrameSuspended(false)
            setReloadNonce((n) => n + 1)
          }}
        >
          {tr('Reactivate')}
        </button>
      </div>
    )
  }

  const frameSrc = buildPluginFrameURL(pluginId, effectiveHash, resolution.entry)
  return (
    <div className={`plugin-slot-frame ${className ?? ''}`} data-plugin-slot={pluginId}>
      <iframe
        key={`${computerId}:${pluginId}:${effectiveHash}:${entry ?? ''}:${reloadNonce}`}
        ref={iframeRef}
        className="plugin-slot-iframe"
        sandbox="allow-scripts allow-same-origin"
        title={plugin?.name || pluginId}
        src={frameSrc}
        onLoad={sendInit}
      />
    </div>
  )
}
