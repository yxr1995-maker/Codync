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
import { Button } from '../components/Controls'
import { Icon } from '../components/Icon'
import { Dialog, ModalHeader, Sheet, SheetPage } from '../components/Overlay'
import { HStack, Spacer } from '../components/Stack'
import { Text } from '../components/Text'
import { useModel } from '../lib/observable'
import { useDark } from '../lib/theme'
import { useTr } from '../lib/use-language'
import type { BotRef } from '../store/app-model'
import type { BotStore } from '../store/bot-store'
import {
  enqueueDraftAttachments,
  validateAndDecodeDraftAttachments,
  validateDraftTextSize,
} from './chat/draft-attachments'
import {
  assertBoundBotId,
  getPluginUiState,
  hasBundleUpdate,
  hasDraftWriteScope,
  hasScope,
  isExternalHttpOrMailto,
  isPluginApiV2,
  MAX_ACTIVE_FRAMES,
  pluginFrameKey,
  pluginFramePool,
  resolvePluginSandboxState,
  sanitizeWatchTopic,
  SCOPE_CHAT_ANNOTATIONS_READ,
  SCOPE_CHAT_ANNOTATIONS_WRITE,
  SCOPE_CHAT_ATTACHMENTS_EXPORT,
  SCOPE_CHAT_ATTACHMENTS_READ,
  SCOPE_CHAT_CONTEXT_READ,
  SCOPE_CLIPBOARD_WRITE,
  SCOPE_GROUP_READ,
  SCOPE_ROUTINES_READ,
  SCOPE_UI_CONTEXT_MENU,
  SCOPE_WORKSPACE_READ,
  setPluginUiState,
  shouldDeliverWorkspaceChangedEvent,
  subscribePluginSettingsChanged,
  subscribePluginWorkspaceChanged,
  type BridgeWatchTopic,
} from './plugin-sandbox'
import { pluginThemeSnapshot } from './plugin-theme'
import './plugin-sandbox.css'

interface Props {
  computerId: string
  pluginId: string
  expectedEntry?: string
  activeBotId?: string | null
  store: BotStore | null
  onOpenSettings: () => void
  onBackToBots: () => void
  onOpenBot: (ref: BotRef) => void
}

interface PendingSendRequest {
  botId: string
  botName: string
  text: string
  resolve: (sent: boolean) => void
}

interface PreviewFileState {
  botId: string
  botName: string
  relativePath: string
  content: string
  bytes: number
}

export function PluginSandboxView({
  computerId,
  pluginId,
  expectedEntry,
  activeBotId = null,
  store,
  onOpenSettings,
  onBackToBots,
  onOpenBot,
}: Props) {
  const tr = useTr()
  const dark = useDark()
  const model = useModel(store)
  const online = !!model && model.connection.kind === 'online' && !model.mismatch
  const plugin = model?.plugins.find((p) => p.id === pluginId) ?? null
  const resolution = resolvePluginSandboxState(online, plugin, expectedEntry)

  const [mountedHash, setMountedHash] = useState<string | null>(() =>
    resolution.status === 'ready' ? resolution.bundleHash : null,
  )
  const [reloadNonce, setReloadNonce] = useState(0)
  const [toast, setToast] = useState<string | null>(null)
  const [pendingSend, setPendingSend] = useState<PendingSendRequest | null>(null)
  const [previewFile, setPreviewFile] = useState<PreviewFileState | null>(null)
  const [frameSuspended, setFrameSuspended] = useState(false)

  const iframeRef = useRef<HTMLIFrameElement | null>(null)
  const frameKey = pluginFrameKey(computerId, activeBotId, pluginId, expectedEntry || 'default')
  const portRef = useRef<MessagePort | null>(null)
  const watchedTopicsRef = useRef(new Set<BridgeWatchTopic>())
  const watchIdsRef = useRef(new Set<string>())
  const toastTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null)
  const pendingSendRef = useRef<PendingSendRequest | null>(null)

  const effectiveHash = resolution.status === 'ready' ? (mountedHash ?? resolution.bundleHash) : null
  const expectedOrigin = pluginOrigin(pluginId)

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

  const unwatchAllActive = useCallback(() => {
    if (watchIdsRef.current.size === 0) return
    const ids = [...watchIdsRef.current]
    watchIdsRef.current.clear()
    for (const watchId of ids) {
      void window.codync.plugins
        .bridgeCall(computerId, pluginId, effectiveHash ?? '', 'workspace.unwatch', { watchId }, activeBotId)
        // eslint-disable-next-line no-restricted-syntax -- best-effort watcher cleanup when unmounting or session becomes unavailable
        .catch(() => {})
    }
  }, [activeBotId, computerId, effectiveHash, pluginId])

  // Immediately invalidate cached bridge tokens and close ports when plugin goes unavailable.
  const settlePendingSend = useCallback((sent: boolean) => {
    const current = pendingSendRef.current
    if (!current) return
    pendingSendRef.current = null
    setPendingSend(null)
    current.resolve(sent)
  }, [])

  useEffect(() => {
    if (resolution.status !== 'ready') {
      unwatchAllActive()
      window.codync.plugins.invalidateSession(computerId, pluginId)
      watchedTopicsRef.current.clear()
      closePort()
      settlePendingSend(false)
      setPreviewFile(null)
      setMountedHash(null)
    } else if (mountedHash === null) {
      setMountedHash(resolution.bundleHash)
    }
  }, [closePort, computerId, mountedHash, pluginId, resolution, settlePendingSend, unwatchAllActive])

  // Inform main process which host computer owns active plugin UI fetches.
  useEffect(() => {
    if (resolution.status === 'ready' && effectiveHash) {
      window.codync.plugins.activateFrame(computerId, pluginId, effectiveHash)
    }
  }, [computerId, effectiveHash, pluginId, resolution.status])

  // Global iframe budget: acquire on mount, release on hide/unmount, suspend when LRU-evicted.
  useEffect(() => {
    if (resolution.status !== 'ready' || !effectiveHash) return
    pluginFramePool.acquire(frameKey)
    setFrameSuspended(false)
    const off = pluginFramePool.onEvict(frameKey, () => {
      setFrameSuspended(true)
      unwatchAllActive()
      closePort()
    })
    return () => {
      off()
      pluginFramePool.release(frameKey)
    }
  }, [closePort, effectiveHash, frameKey, resolution.status, unwatchAllActive])

  useEffect(() => {
    return () => {
      unwatchAllActive()
      closePort()
      settlePendingSend(false)
      if (toastTimerRef.current) clearTimeout(toastTimerRef.current)
    }
  }, [closePort, settlePendingSend, unwatchAllActive])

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
      if (win) {
        win.postMessage(payload, expectedOrigin)
      }
    },
    [expectedOrigin],
  )

  const showToast = useCallback((message: string) => {
    setToast(message)
    if (toastTimerRef.current) clearTimeout(toastTimerRef.current)
    toastTimerRef.current = setTimeout(() => setToast(null), 4000)
  }, [])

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
          case 'host.watch': {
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
            return replyOk({ computerId, activeBotId: activeBotId ?? null })
          case 'ui.getTheme': {
            const theme = pluginThemeSnapshot(document.documentElement, dark)
            return replyOk({ resolved: theme.mode, ...theme })
          }
          case 'ui.openBot': {
            const botId = req.params.botId
            if (typeof botId !== 'string' || !botId.trim()) {
              return replyErr(400, '`botId` is required')
            }
            onOpenBot({ computerId, botId: botId.trim() })
            return replyOk({ ok: true })
          }
          case 'ui.draftMessage':
          case 'chat.setDraft': {
            if (!hasDraftWriteScope(plugin)) {
              return replyErr(403, 'Plugin lacks chat:draft:write scope')
            }
            const requested = typeof req.params.botId === 'string' ? req.params.botId.trim() : ''
            const bound = assertBoundBotId(activeBotId, requested || activeBotId)
            if (!bound.ok) return replyErr(bound.status, bound.message)
            if (!store || !model?.bots.has(bound.botId)) return replyErr(404, 'Bot not found')
            const hasText = typeof req.params.text === 'string'
            const draftText = hasText ? (req.params.text as string) : ''
            if (hasText) {
              const sizeCheck = validateDraftTextSize(draftText)
              if (!sizeCheck.ok) return replyErr(sizeCheck.status, sizeCheck.message)
            }
            const decodedAttachments = validateAndDecodeDraftAttachments(req.params.attachments)
            if (!decodedAttachments.ok) {
              return replyErr(decodedAttachments.status, decodedAttachments.message)
            }
            if (!hasText && decodedAttachments.files.length === 0 && req.params.attachments === undefined) {
              return replyErr(400, '`text` or `attachments` is required')
            }
            const mode = req.params.mode === 'append' ? 'append' : 'replace'
            if (hasText) {
              const previous = store.composerDrafts.get(bound.botId) ?? ''
              const nextText = mode === 'append' ? `${previous}${draftText}` : draftText
              const nextSize = validateDraftTextSize(nextText)
              if (!nextSize.ok) return replyErr(nextSize.status, nextSize.message)
              store.composerDrafts.set(bound.botId, nextText)
            }
            if (decodedAttachments.files.length > 0 || (mode === 'replace' && Array.isArray(req.params.attachments))) {
              enqueueDraftAttachments(bound.botId, decodedAttachments.files, mode)
            }
            if (req.params.focus !== false) onOpenBot({ computerId, botId: bound.botId })
            return replyOk({ ok: true, botId: bound.botId, attachmentCount: decodedAttachments.files.length })
          }
          case 'ui.sendMessage': {
            if (isPluginApiV2(plugin)) {
              return replyErr(403, 'ui.sendMessage is forbidden for codync/plugin/v2')
            }
            if (!plugin?.scopes?.includes('chat:send')) {
              return replyErr(403, 'Plugin lacks chat:send scope')
            }
            const botId = typeof req.params.botId === 'string' ? req.params.botId.trim() : ''
            const text = typeof req.params.text === 'string' ? req.params.text.trim() : ''
            if (!botId) return replyErr(400, '`botId` is required')
            if (!text) return replyErr(400, '`text` is required')
            const bound = assertBoundBotId(activeBotId, botId)
            if (!bound.ok) return replyErr(bound.status, bound.message)
            const bot = store && model?.bots.get(bound.botId)
            if (!store || !bot) return replyErr(404, 'Bot not found')
            if (pendingSendRef.current) {
              return replyErr(409, 'Another message confirmation is already open')
            }
            const approved = await new Promise<boolean>((resolve) => {
              const next: PendingSendRequest = { botId: bound.botId, botName: bot.name, text, resolve }
              pendingSendRef.current = next
              setPendingSend(next)
            })
            if (!approved) {
              return replyOk({ ok: false, sent: false, cancelled: true, botId: bound.botId })
            }
            store.send(text, bound.botId)
            return replyOk({ ok: true, sent: true, botId: bound.botId })
          }
          case 'chat.getContext': {
            if (!hasScope(plugin, SCOPE_CHAT_CONTEXT_READ)) {
              return replyErr(403, 'Plugin lacks chat:context:read scope')
            }
            const bound = assertBoundBotId(activeBotId, typeof req.params.botId === 'string' ? req.params.botId : activeBotId)
            if (!bound.ok) return replyErr(bound.status, bound.message)
            const bot = model?.bots.get(bound.botId)
            if (!store || !bot) return replyErr(404, 'Bot not found')
            const limitRaw = typeof req.params.messageLimit === 'number' ? req.params.messageLimit : 20
            const limit = Math.max(1, Math.min(50, Math.floor(limitRaw)))
            const entries = (model?.entries.get(bound.botId) ?? []).slice(-limit)
            const recentMessages = entries.map((entry) => ({
              id: entry.id,
              role: entry.kind,
              text: typeof entry.data?.text === 'string' ? entry.data.text : '',
              createdAt: entry.createdAt,
              hasAttachments: Boolean(
                (entry.data as { attachments?: unknown[] } | undefined)?.attachments?.length,
              ),
            }))
            return replyOk({
              botId: bound.botId,
              isGroup: bot.kind === 'group',
              members: (bot.members ?? []).map((id) => ({ id, name: model?.bots.get(id)?.name })),
              recentMessages,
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
            const bound = assertBoundBotId(activeBotId, typeof req.params.botId === 'string' ? req.params.botId : activeBotId)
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
          case 'ui.getState': {
            return replyOk(getPluginUiState(frameKey))
          }
          case 'ui.setState': {
            try {
              setPluginUiState(frameKey, req.params.state)
              return replyOk({ ok: true })
            } catch (error) {
              const err = error as { status?: number; message?: string }
              return replyErr(err.status ?? 413, err.message ?? 'ui state too large')
            }
          }
          case 'events.on': {
            const topic = sanitizeWatchTopic(req.params.topic)
            if (!topic) return replyErr(400, 'Unsupported watch topic')
            watchedTopicsRef.current.add(topic)
            return replyOk({ ok: true, topic })
          }
          case 'ui.expandToPreview':
          case 'ui.openPreview':
          case 'chat.jumpToMessage': {
            return replyErr(400, 'Method requires an active conversation slot')
          }
          case 'chat.searchMessages': {
            if (!hasScope(plugin, SCOPE_CHAT_CONTEXT_READ)) return replyErr(403, 'Plugin lacks chat:context:read scope')
            const bound = assertBoundBotId(activeBotId, typeof req.params.botId === 'string' ? req.params.botId : activeBotId)
            if (!bound.ok) return replyErr(bound.status, bound.message)
            const result = await window.codync.plugins.bridgeCall(computerId, pluginId, effectiveHash, req.method, { ...req.params, botId: bound.botId }, bound.botId)
            return replyOk(result)
          }
          case 'chat.annotations.list': {
            if (!hasScope(plugin, SCOPE_CHAT_ANNOTATIONS_READ)) return replyErr(403, 'Plugin lacks chat:annotations:read scope')
            const bound = assertBoundBotId(activeBotId, typeof req.params.botId === 'string' ? req.params.botId : activeBotId)
            if (!bound.ok) return replyErr(bound.status, bound.message)
            const result = await window.codync.plugins.bridgeCall(computerId, pluginId, effectiveHash, req.method, { ...req.params, botId: bound.botId }, bound.botId)
            return replyOk(result)
          }
          case 'chat.annotations.save':
          case 'chat.annotations.delete': {
            if (!hasScope(plugin, SCOPE_CHAT_ANNOTATIONS_WRITE)) return replyErr(403, 'Plugin lacks chat:annotations:write scope')
            const bound = assertBoundBotId(activeBotId, typeof req.params.botId === 'string' ? req.params.botId : activeBotId)
            if (!bound.ok) return replyErr(bound.status, bound.message)
            const result = await window.codync.plugins.bridgeCall(computerId, pluginId, effectiveHash, req.method, { ...req.params, botId: bound.botId }, bound.botId)
            return replyOk(result)
          }
          case 'group.getContext':
          case 'group.listMembers': {
            if (!hasScope(plugin, SCOPE_GROUP_READ)) return replyErr(403, 'Plugin lacks group:read scope')
            const bound = assertBoundBotId(activeBotId, typeof req.params.botId === 'string' ? req.params.botId : activeBotId)
            if (!bound.ok) return replyErr(bound.status, bound.message)
            const result = await window.codync.plugins.bridgeCall(computerId, pluginId, effectiveHash, req.method, { ...req.params, botId: bound.botId }, bound.botId)
            return replyOk(result)
          }
          case 'group.listSharedFiles': {
            if (!hasScope(plugin, SCOPE_GROUP_READ)) return replyErr(403, 'Plugin lacks group:read scope')
            if (!hasScope(plugin, SCOPE_CHAT_ATTACHMENTS_READ)) return replyErr(403, 'Plugin lacks chat:attachments:read scope')
            const bound = assertBoundBotId(activeBotId, typeof req.params.botId === 'string' ? req.params.botId : activeBotId)
            if (!bound.ok) return replyErr(bound.status, bound.message)
            const result = await window.codync.plugins.bridgeCall(computerId, pluginId, effectiveHash, req.method, { ...req.params, botId: bound.botId }, bound.botId)
            return replyOk(result)
          }
          case 'workspace.stat': {
            if (!hasScope(plugin, SCOPE_WORKSPACE_READ)) return replyErr(403, 'Plugin lacks workspace:read scope')
            const bound = assertBoundBotId(activeBotId, typeof req.params.botId === 'string' ? req.params.botId : activeBotId)
            if (!bound.ok) return replyErr(bound.status, bound.message)
            const result = await window.codync.plugins.bridgeCall(computerId, pluginId, effectiveHash, 'workspace.stat', { ...req.params, botId: bound.botId }, bound.botId)
            return replyOk(result)
          }
          case 'workspace.watch': {
            if (!hasScope(plugin, SCOPE_WORKSPACE_READ)) return replyErr(403, 'Plugin lacks workspace:read scope')
            const bound = assertBoundBotId(activeBotId, typeof req.params.botId === 'string' ? req.params.botId : activeBotId)
            if (!bound.ok) return replyErr(bound.status, bound.message)
            const result = (await window.codync.plugins.bridgeCall(
              computerId,
              pluginId,
              effectiveHash,
              'workspace.watch',
              { ...req.params, botId: bound.botId },
              bound.botId,
            )) as { watchId?: string }
            if (typeof result?.watchId === 'string' && result.watchId) {
              watchIdsRef.current.add(result.watchId)
            }
            return replyOk(result)
          }
          case 'workspace.unwatch': {
            if (!hasScope(plugin, SCOPE_WORKSPACE_READ)) return replyErr(403, 'Plugin lacks workspace:read scope')
            const bound = assertBoundBotId(activeBotId, typeof req.params.botId === 'string' ? req.params.botId : activeBotId)
            if (!bound.ok) return replyErr(bound.status, bound.message)
            const watchId = typeof req.params.watchId === 'string' ? req.params.watchId.trim() : ''
            if (watchId) watchIdsRef.current.delete(watchId)
            const result = await window.codync.plugins.bridgeCall(
              computerId,
              pluginId,
              effectiveHash,
              'workspace.unwatch',
              { ...req.params, watchId, botId: bound.botId },
              bound.botId,
            )
            return replyOk(result)
          }
          case 'ui.showContextMenu': {
            if (!hasScope(plugin, SCOPE_UI_CONTEXT_MENU)) {
              return replyErr(403, 'Plugin lacks ui:context-menu scope')
            }
            const rect = iframeRef.current?.getBoundingClientRect()
            const frameBounds = rect
              ? { left: rect.left, top: rect.top, width: rect.width, height: rect.height }
              : undefined
            const result = await window.codync.plugins.showContextMenu({
              items: req.params.items,
              point: req.params.point,
              frameBounds,
              gesture: req.params.gesture,
            })
            return replyOk(result)
          }
          case 'clipboard.writeText': {
            if (!hasScope(plugin, SCOPE_CLIPBOARD_WRITE)) {
              return replyErr(403, 'Plugin lacks clipboard:write scope')
            }
            const result = await window.codync.plugins.clipboardWriteText({
              text: req.params.text,
              gesture: req.params.gesture,
            })
            return replyOk(result)
          }
          case 'clipboard.writeImage': {
            if (!hasScope(plugin, SCOPE_CLIPBOARD_WRITE)) {
              return replyErr(403, 'Plugin lacks clipboard:write scope')
            }
            const result = await window.codync.plugins.clipboardWriteImage({
              pngBase64: req.params.pngBase64,
              gesture: req.params.gesture,
            })
            return replyOk(result)
          }
          case 'attachment.exportFile': {
            if (!hasScope(plugin, SCOPE_CHAT_ATTACHMENTS_EXPORT)) {
              return replyErr(403, 'Plugin lacks chat:attachments:export scope')
            }
            if (typeof req.params.handleUrl === 'string' && req.params.handleUrl.trim() && !hasScope(plugin, SCOPE_CHAT_ATTACHMENTS_READ)) {
              return replyErr(403, 'Plugin lacks chat:attachments:read scope for handleUrl export')
            }
            const bound = assertBoundBotId(activeBotId, typeof req.params.botId === 'string' ? req.params.botId : activeBotId)
            if (!bound.ok) return replyErr(bound.status, bound.message)
            const result = await window.codync.plugins.exportAttachmentFile(
              computerId,
              pluginId,
              effectiveHash,
              {
                filename: req.params.filename,
                handleUrl: req.params.handleUrl,
                bytesBase64: req.params.bytesBase64,
              },
              bound.botId,
            )
            return replyOk(result)
          }
          case 'routines.list':
          case 'routines.getLastRun': {
            if (!hasScope(plugin, SCOPE_ROUTINES_READ)) return replyErr(403, 'Plugin lacks routines:read scope')
            const bound = assertBoundBotId(activeBotId, typeof req.params.botId === 'string' ? req.params.botId : activeBotId)
            if (!bound.ok) return replyErr(bound.status, bound.message)
            const result = await window.codync.plugins.bridgeCall(
              computerId,
              pluginId,
              effectiveHash,
              req.method,
              { ...req.params, botId: bound.botId },
              bound.botId,
            )
            return replyOk(result)
          }
          case 'ui.openSlot':
          case 'ui.closeSlot': {
            return replyErr(400, 'Method requires an active conversation slot')
          }
          case 'ui.openWorkspaceFile': {
            const botId = typeof req.params.botId === 'string' ? req.params.botId.trim() : ''
            const relativePath = typeof req.params.relativePath === 'string' ? req.params.relativePath.trim() : ''
            if (!botId) return replyErr(400, '`botId` is required')
            if (!relativePath) return replyErr(400, '`relativePath` is required')
            const res = (await window.codync.plugins.bridgeCall(
              computerId,
              pluginId,
              effectiveHash,
              'workspace.readText',
              { botId, relativePath },
              activeBotId,
            )) as { relativePath?: string; content?: string; bytes?: number }
            const resolvedPath = res?.relativePath ?? relativePath
            const bytes = typeof res?.bytes === 'number' ? res.bytes : (res?.content?.length ?? 0)
            setPreviewFile({
              botId,
              botName: model?.bots.get(botId)?.name ?? botId,
              relativePath: resolvedPath,
              content: res?.content ?? '',
              bytes,
            })
            return replyOk({ ok: true, relativePath: resolvedPath, bytes })
          }
          case 'ui.openLink': {
            const url = req.params.url
            if (!isExternalHttpOrMailto(url)) {
              return replyErr(400, 'Only https, http, and mailto links are allowed')
            }
            window.codync.plugins.openExternal(url)
            return replyOk({ ok: true })
          }
          case 'ui.notify': {
            const msg = typeof req.params.message === 'string' ? req.params.message.trim() : ''
            if (!msg) return replyErr(400, '`message` is required')
            showToast(msg)
            return replyOk({ ok: true })
          }
          default: {
            const result = await window.codync.plugins.bridgeCall(
              computerId,
              pluginId,
              effectiveHash,
              req.method,
              req.params,
              activeBotId,
            )
            return replyOk(result)
          }
        }
      } catch (error) {
        const err = error as { status?: number; message?: string }
        replyErr(typeof err?.status === 'number' ? err.status : 500, err?.message ?? 'Bridge request failed')
      }
    },
    [activeBotId, computerId, dark, effectiveHash, frameKey, model?.bots, model?.entries, onOpenBot, plugin, pluginId, resolution.status, sendToFrame, showToast, store],
  )

  const handleMcpAppsRequest = useCallback(
    async (req: ValidatedMcpAppsRequest) => {
      const reply = (payload: Record<string, unknown>) => {
        const win = iframeRef.current?.contentWindow
        if (portRef.current) {
          try {
            portRef.current.postMessage(payload)
            return
          // eslint-disable-next-line no-restricted-syntax -- a closed port falls back to window.postMessage
          } catch {}
        }
        if (win) win.postMessage(payload, expectedOrigin)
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
          const bound = assertBoundBotId(activeBotId, activeBotId)
          if (!bound.ok) return fail(bound.status, bound.message)
          if (!store || !model?.bots.has(bound.botId)) return fail(404, 'Bot not found')
          // Hard gate: never silent-send; always draft + focus.
          store.composerDrafts.set(bound.botId, text)
          onOpenBot({ computerId, botId: bound.botId })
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
          return ok({ ok: true })
        case 'ui/size-change':
          return ok({ ok: true })
        case 'ui/notifications/initialized':
        case 'ui/notifications/tool-input':
        case 'ui/notifications/tool-result':
          return ok({ ok: true })
        default:
          return fail(405, `Unsupported MCP Apps method`)
      }
    },
    [activeBotId, computerId, expectedOrigin, model?.bots, onOpenBot, plugin, store],
  )

  // Listen to direct window.parent.postMessage calls from the sandbox iframe with strict source + origin + method check.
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

  // Notify watched `bots` / `plugins` topics on store changes.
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

  // Push the desktop's computed theme whenever the appearance changes: the iframe applies the same tokens
  // without having to poll, whether or not it watches the `theme` topic.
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
    if (resolution.status !== 'ready' || !effectiveHash) return
    return subscribePluginSettingsChanged(computerId, pluginId, (settings) => {
      sendToFrame({
        kind: PLUGIN_BRIDGE_MESSAGE_KIND,
        apiVersion: PLUGIN_BRIDGE_API_VERSION,
        event: 'settings:changed',
        payload: { pluginId, settings },
      })
    })
  }, [computerId, effectiveHash, pluginId, resolution.status, sendToFrame])

  useEffect(() => {
    if (resolution.status !== 'ready' || !effectiveHash) return
    return subscribePluginWorkspaceChanged(computerId, pluginId, (payload) => {
      if (!shouldDeliverWorkspaceChangedEvent(activeBotId, watchIdsRef.current, payload)) return
      sendToFrame({
        kind: PLUGIN_BRIDGE_MESSAGE_KIND,
        apiVersion: PLUGIN_BRIDGE_API_VERSION,
        event: 'workspace:changed',
        payload,
      })
    })
  }, [activeBotId, computerId, effectiveHash, pluginId, resolution.status, sendToFrame])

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
      },
      expectedOrigin,
      [channel.port2],
    )
  }, [closePort, dark, expectedOrigin, handleBridgeRequest, handleMcpAppsRequest])

  if (resolution.status !== 'ready' || !effectiveHash) {
    return (
      <div className="plugin-sandbox-shell" data-plugin-fallback={pluginId}>
        <div className="plugin-sandbox-fallback">
          <div className="plugin-sandbox-fallback-icon">
            <Icon name="puzzlepiece" size={24} />
          </div>
          <Text as="div" size="title2" weight="semibold">
            {tr('Plugin unavailable')}
          </Text>
          <Text as="div" tone="secondary" className="plugin-sandbox-fallback-reason">
            {tr(resolution.status === 'unavailable' ? resolution.reason : 'Plugin is not active.')}
          </Text>
          <HStack gap={10}>
            <Button kind="secondary" onClick={onBackToBots}>
              Back to Bots
            </Button>
            <Button kind="primary" onClick={onOpenSettings}>
              Open Plugin Settings
            </Button>
          </HStack>
        </div>
      </div>
    )
  }

  const updateAvailable = hasBundleUpdate(effectiveHash, resolution.bundleHash)
  const frameSrc = buildPluginFrameURL(pluginId, effectiveHash, resolution.entry)

  if (frameSuspended) {
    return (
      <div className="plugin-sandbox-shell" data-plugin-sandbox={pluginId} data-plugin-suspended="true">
        <div className="plugin-sandbox-fallback">
          <Text as="div" size="title2" weight="semibold">
            {tr('Plugin paused to free memory')}
          </Text>
          <Text as="div" tone="secondary" className="plugin-sandbox-fallback-reason">
            {tr('Only {count} plugin views stay active. Reactivate to continue.').replaceAll('{count}', String(MAX_ACTIVE_FRAMES))}
          </Text>
          <Button
            kind="primary"
            onClick={() => {
              pluginFramePool.acquire(frameKey)
              setFrameSuspended(false)
              setReloadNonce((n) => n + 1)
            }}
          >
            {tr('Reactivate')}
          </Button>
        </div>
      </div>
    )
  }

  return (
    <div className="plugin-sandbox-shell" data-plugin-sandbox={pluginId}>
      {updateAvailable ? (
        <div className="plugin-sandbox-banner" data-plugin-update-banner={pluginId}>
          <Icon name="arrow.clockwise.circle" size={16} color="var(--accent)" />
          <Text size="callout" tone="text">
            {tr('Plugin bundle updated on host.')}
          </Text>
          <Spacer />
          <Button
            kind="primary"
            onClick={() => {
              unwatchAllActive()
              closePort()
              setMountedHash(resolution.bundleHash)
              setReloadNonce((n) => n + 1)
            }}
          >
            Reload UI
          </Button>
        </div>
      ) : null}
      <iframe
        key={`${computerId}:${pluginId}:${effectiveHash}:${reloadNonce}`}
        ref={iframeRef}
        className="plugin-sandbox-frame"
        sandbox="allow-scripts allow-same-origin"
        title={plugin?.name || pluginId}
        src={frameSrc}
        onLoad={sendInit}
      />
      {toast ? (
        <div className="plugin-sandbox-toast" role="status">
          <Text size="callout" tone="text">{toast}</Text>
        </div>
      ) : null}
      <Dialog
        open={pendingSend !== null}
        title={tr('Send to a bot')}
        message={pendingSend?.botName}
        cancel="Cancel"
        actions={pendingSend ? [{ title: 'Send', action: () => settlePendingSend(true) }] : []}
        onCancel={() => settlePendingSend(false)}
        onClose={() => settlePendingSend(false)}
      >
        {pendingSend ? <pre className="plugin-sandbox-send-preview">{pendingSend.text}</pre> : null}
      </Dialog>
      <Sheet open={previewFile !== null} onClose={() => setPreviewFile(null)} width={700} height={560}>
        {previewFile ? (
          <SheetPage>
            <ModalHeader title={previewFile.relativePath} subtitle={previewFile.botName} closeTitle="Close" />
            <div className="plugin-sandbox-file-body">
              <pre className="plugin-sandbox-file-preview">{previewFile.content}</pre>
            </div>
          </SheetPage>
        ) : null}
      </Sheet>
    </div>
  )
}
