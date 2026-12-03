import { useCallback, useContext, useEffect, useRef, useState } from 'react'
import {
  buildPluginFrameURL,
  isBridgeEscapePayload,
  PLUGIN_BRIDGE_API_VERSION,
  PLUGIN_BRIDGE_MESSAGE_KIND,
  PLUGIN_MCP_APPS_PROTOCOL_VERSION,
  pluginOrigin,
  validateBridgePayload,
  validateBridgeEscapeMessage,
  validateBridgePostMessage,
  validateMcpAppsPayload,
  validateMcpAppsPostMessage,
  type BridgeEventMessage,
  type BridgeResponseMessage,
  type ValidatedBridgeRequest,
  type ValidatedMcpAppsRequest,
} from '@shared/plugin-bridge'
import { pluginSupportsSlot } from '@shared/plugin-slots'
import type { AttachmentPreviewTarget } from '@shared/preview'
import { Text } from '../components/Text'
import { useModel } from '../lib/observable'
import { useDark } from '../lib/theme'
import { useTr } from '../lib/use-language'
import type { BotStore } from '../store/bot-store'
import {
  enqueueDraftAttachments,
  validateAndDecodeDraftAttachments,
  validateDraftTextSize,
} from './chat/draft-attachments'
import { PluginChatHostContext, type PluginPreviewAnchor } from './plugin-chat-context'
import {
  assertBoundBotId,
  getPluginUiState,
  hasDraftWriteScope,
  hasScope,
  isExternalHttpOrMailto,
  isPluginApiV2,
  pluginFrameKey,
  pluginFramePool,
  resolvePluginResourceTarget,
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
  SCOPE_UI_PREVIEW,
  SCOPE_WORKSPACE_READ,
  setPluginUiState,
  subscribePluginSettingsChanged,
  subscribePluginWorkspaceChanged,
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
  onEscape?: () => void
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
  onEscape,
  className,
  toolContext,
}: PluginSlotFrameProps) {
  const tr = useTr()
  const dark = useDark()
  const model = useModel(store)
  const hostActions = useContext(PluginChatHostContext)
  const online = !!model && model.connection.kind === 'online' && !model.mismatch
  const plugin = model?.plugins.find((p) => p.id === pluginId) ?? null
  const resolution = resolvePluginSandboxState(online, plugin, entry)

  const iframeRef = useRef<HTMLIFrameElement | null>(null)
  const portRef = useRef<MessagePort | null>(null)
  const watchedTopicsRef = useRef(new Set<BridgeWatchTopic>())
  const watchIdsRef = useRef(new Set<string>())
  const onReadyRef = useRef(onReady)
  const onErrorRef = useRef(onError)
  const onEscapeRef = useRef(onEscape)
  onReadyRef.current = onReady
  onErrorRef.current = onError
  onEscapeRef.current = onEscape

  const frameKey = pluginFrameKey(computerId, boundBotId, pluginId, entry || 'default')
  const expectedOrigin = pluginOrigin(pluginId)
  const effectiveHash = resolution.status === 'ready' ? resolution.bundleHash : null
  const resolutionEntry = resolution.status === 'ready' ? resolution.entry : ''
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

  const unwatchAllActive = useCallback(() => {
    if (watchIdsRef.current.size === 0) return
    const ids = [...watchIdsRef.current]
    watchIdsRef.current.clear()
    for (const watchId of ids) {
      void window.codync.plugins
        .bridgeCall(computerId, pluginId, effectiveHash ?? '', 'workspace.unwatch', { watchId }, boundBotId)
        // eslint-disable-next-line no-restricted-syntax -- best-effort watcher cleanup when unmounting or session becomes unavailable
        .catch(() => {})
    }
  }, [boundBotId, computerId, effectiveHash, pluginId])

  useEffect(() => {
    if (resolution.status === 'unavailable') {
      onErrorRef.current?.(resolution.reason)
      unwatchAllActive()
      window.codync.plugins.invalidateSession(computerId, pluginId)
      watchedTopicsRef.current.clear()
      closePort()
    }
  }, [closePort, computerId, pluginId, resolution, unwatchAllActive])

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

  useEffect(() => () => {
    unwatchAllActive()
    closePort()
  }, [closePort, unwatchAllActive])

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
            if (hostActions?.botId === bound.botId) hostActions.focusComposer?.()
            return replyOk({ ok: true, botId: bound.botId, attachmentCount: decodedAttachments.files.length })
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
          case 'ui.expandToPreview': {
            if (!hasScope(plugin, SCOPE_UI_PREVIEW)) {
              return replyErr(403, 'Plugin lacks ui:preview scope')
            }
            const bound = assertBoundBotId(boundBotId, typeof req.params.botId === 'string' ? req.params.botId : boundBotId)
            if (!bound.ok) return replyErr(bound.status, bound.message)
            const target = resolvePluginResourceTarget(
              pluginId,
              req.params.resourceUri,
              req.params.entry,
              resolution.entry,
            )
            if (!target.ok) return replyErr(target.status, target.message)
            const rawTitle = typeof req.params.title === 'string' ? req.params.title.trim() : ''
            const title = (rawTitle || plugin?.name || pluginId).slice(0, 80)
            if ('state' in req.params && req.params.state !== undefined) {
              const targetFrameKey = pluginFrameKey(computerId, bound.botId, pluginId, target.entry || 'default')
              setPluginUiState(targetFrameKey, req.params.state)
            }
            if (!hostActions?.expandToPreview || hostActions.botId !== bound.botId) {
              return replyErr(400, 'Conversation workbench is unavailable in this view')
            }
            hostActions.expandToPreview({
              pluginId,
              entry: target.entry,
              title,
              state: req.params.state,
            })
            return replyOk({ ok: true, entry: target.entry, title })
          }
          case 'ui.openPreview': {
            if (!hasScope(plugin, SCOPE_UI_PREVIEW)) {
              return replyErr(403, 'Plugin lacks ui:preview scope')
            }
            const bound = assertBoundBotId(boundBotId, typeof req.params.botId === 'string' ? req.params.botId : boundBotId)
            if (!bound.ok) return replyErr(bound.status, bound.message)
            const anchor: PluginPreviewAnchor = {}
            if (typeof req.params.line === 'number' && Number.isSafeInteger(req.params.line) && req.params.line > 0) {
              anchor.line = req.params.line
            }
            if (typeof req.params.sheet === 'string' && req.params.sheet) {
              anchor.sheet = req.params.sheet
              if (typeof req.params.row === 'number' && Number.isSafeInteger(req.params.row) && req.params.row > 0) anchor.row = req.params.row
              if (typeof req.params.column === 'number' && Number.isSafeInteger(req.params.column) && req.params.column > 0) anchor.column = req.params.column
            }
            if (typeof req.params.page === 'number' && Number.isSafeInteger(req.params.page) && req.params.page > 0) {
              anchor.page = req.params.page
            }

            const attachmentId =
              typeof req.params.attachmentId === 'string'
                ? req.params.attachmentId.trim()
                : typeof req.params.sharedFileId === 'string'
                  ? req.params.sharedFileId.trim()
                  : ''
            const rawPath = typeof req.params.path === 'string' ? req.params.path.trim() : ''

            if (attachmentId) {
              if (!hasScope(plugin, SCOPE_CHAT_ATTACHMENTS_READ)) {
                return replyErr(403, 'Plugin lacks chat:attachments:read scope')
              }
              let entryId = typeof req.params.entryId === 'string' ? req.params.entryId.trim() : ''
              let source =
                typeof req.params.source === 'string' && req.params.source.trim()
                  ? req.params.source.trim()
                  : typeof req.params.sharedFileId === 'string'
                    ? 'files'
                    : 'uploads'
              let name = attachmentId
              if (!entryId) {
                const listed = (await window.codync.plugins.bridgeCall(
                  computerId,
                  pluginId,
                  effectiveHash,
                  'attachment.listRecent',
                  { botId: bound.botId },
                  bound.botId,
                )) as Array<{ id?: string; entryId?: string; source?: string; name?: string }>
                const found = (Array.isArray(listed) ? listed : []).find((a) => a.id === attachmentId)
                if (!found?.entryId) {
                  return replyErr(404, 'Attachment not found in current conversation')
                }
                entryId = found.entryId
                source = found.source || source
                name = found.name || name
              }
              const handle = (await window.codync.plugins.bridgeCall(
                computerId,
                pluginId,
                effectiveHash,
                'attachment.getHandle',
                { botId: bound.botId, id: attachmentId, entryId, source },
                bound.botId,
              )) as { name?: string; size?: number }
              const resolvedName = handle?.name || name
              const target: AttachmentPreviewTarget =
                source === 'files'
                  ? {
                      botId: bound.botId,
                      uploadId: attachmentId,
                      name: resolvedName,
                      entryId,
                      source,
                      shared: { entryId, size: typeof handle?.size === 'number' ? handle.size : 0, sha256: '' },
                    }
                  : {
                      botId: bound.botId,
                      uploadId: attachmentId,
                      name: resolvedName,
                      entryId,
                      source,
                    }
              if (!hostActions?.openAttachmentTarget || hostActions.botId !== bound.botId) {
                return replyErr(400, 'Conversation preview pane is unavailable in this view')
              }
              hostActions.openAttachmentTarget(target, anchor)
              return replyOk({ ok: true, kind: 'attachment', name: resolvedName })
            }

            if (rawPath) {
              if (!hasScope(plugin, SCOPE_WORKSPACE_READ)) {
                return replyErr(403, 'Plugin lacks workspace:read scope')
              }
              const stat = (await window.codync.plugins.bridgeCall(
                computerId,
                pluginId,
                effectiveHash,
                'workspace.stat',
                { botId: bound.botId, relativePath: rawPath },
                bound.botId,
              )) as { exists?: boolean; kind?: string; relativePath?: string }
              if (!stat?.exists) {
                return replyErr(404, 'Workspace path not found')
              }
              if (stat.kind === 'dir') {
                return replyErr(400, 'Cannot preview a directory')
              }
              if (!hostActions?.openPreviewPath || hostActions.botId !== bound.botId) {
                return replyErr(400, 'Conversation preview pane is unavailable in this view')
              }
              const relPath = stat.relativePath || rawPath
              hostActions.openPreviewPath(relPath, anchor)
              return replyOk({ ok: true, kind: 'workspace', relativePath: relPath })
            }

            return replyErr(400, 'Either `attachmentId`/`sharedFileId` or `path` is required')
          }
          case 'chat.searchMessages': {
            if (!hasScope(plugin, SCOPE_CHAT_CONTEXT_READ)) {
              return replyErr(403, 'Plugin lacks chat:context:read scope')
            }
            const bound = assertBoundBotId(boundBotId, typeof req.params.botId === 'string' ? req.params.botId : boundBotId)
            if (!bound.ok) return replyErr(bound.status, bound.message)
            const result = await window.codync.plugins.bridgeCall(
              computerId,
              pluginId,
              effectiveHash,
              'chat.searchMessages',
              { ...req.params, botId: bound.botId },
              bound.botId,
            )
            return replyOk(result)
          }
          case 'chat.jumpToMessage': {
            if (!hasScope(plugin, SCOPE_CHAT_CONTEXT_READ)) {
              return replyErr(403, 'Plugin lacks chat:context:read scope')
            }
            const bound = assertBoundBotId(boundBotId, typeof req.params.botId === 'string' ? req.params.botId : boundBotId)
            if (!bound.ok) return replyErr(bound.status, bound.message)
            const messageId = typeof req.params.messageId === 'string' ? req.params.messageId.trim() : ''
            if (!messageId) return replyErr(400, '`messageId` is required')
            const verified = await window.codync.plugins.bridgeCall(
              computerId,
              pluginId,
              effectiveHash,
              'chat.jumpToMessage',
              { botId: bound.botId, messageId },
              bound.botId,
            )
            if (hostActions?.botId === bound.botId && hostActions.jumpToMessage) {
              await hostActions.jumpToMessage(messageId)
            }
            return replyOk(verified)
          }
          case 'chat.annotations.list': {
            if (!hasScope(plugin, SCOPE_CHAT_ANNOTATIONS_READ)) {
              return replyErr(403, 'Plugin lacks chat:annotations:read scope')
            }
            const bound = assertBoundBotId(boundBotId, typeof req.params.botId === 'string' ? req.params.botId : boundBotId)
            if (!bound.ok) return replyErr(bound.status, bound.message)
            const result = await window.codync.plugins.bridgeCall(
              computerId,
              pluginId,
              effectiveHash,
              'chat.annotations.list',
              { ...req.params, botId: bound.botId },
              bound.botId,
            )
            return replyOk(result)
          }
          case 'chat.annotations.save':
          case 'chat.annotations.delete': {
            if (!hasScope(plugin, SCOPE_CHAT_ANNOTATIONS_WRITE)) {
              return replyErr(403, 'Plugin lacks chat:annotations:write scope')
            }
            const bound = assertBoundBotId(boundBotId, typeof req.params.botId === 'string' ? req.params.botId : boundBotId)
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
          case 'group.getContext':
          case 'group.listMembers': {
            if (!hasScope(plugin, SCOPE_GROUP_READ)) {
              return replyErr(403, 'Plugin lacks group:read scope')
            }
            const bound = assertBoundBotId(boundBotId, typeof req.params.botId === 'string' ? req.params.botId : boundBotId)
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
          case 'group.listSharedFiles': {
            if (!hasScope(plugin, SCOPE_GROUP_READ)) {
              return replyErr(403, 'Plugin lacks group:read scope')
            }
            if (!hasScope(plugin, SCOPE_CHAT_ATTACHMENTS_READ)) {
              return replyErr(403, 'Plugin lacks chat:attachments:read scope')
            }
            const bound = assertBoundBotId(boundBotId, typeof req.params.botId === 'string' ? req.params.botId : boundBotId)
            if (!bound.ok) return replyErr(bound.status, bound.message)
            const result = await window.codync.plugins.bridgeCall(
              computerId,
              pluginId,
              effectiveHash,
              'group.listSharedFiles',
              { ...req.params, botId: bound.botId },
              bound.botId,
            )
            return replyOk(result)
          }
          case 'workspace.stat': {
            if (!hasScope(plugin, SCOPE_WORKSPACE_READ)) {
              return replyErr(403, 'Plugin lacks workspace:read scope')
            }
            const bound = assertBoundBotId(boundBotId, typeof req.params.botId === 'string' ? req.params.botId : boundBotId)
            if (!bound.ok) return replyErr(bound.status, bound.message)
            const result = await window.codync.plugins.bridgeCall(
              computerId,
              pluginId,
              effectiveHash,
              'workspace.stat',
              { ...req.params, botId: bound.botId },
              bound.botId,
            )
            return replyOk(result)
          }
          case 'workspace.watch': {
            if (!hasScope(plugin, SCOPE_WORKSPACE_READ)) {
              return replyErr(403, 'Plugin lacks workspace:read scope')
            }
            const bound = assertBoundBotId(boundBotId, typeof req.params.botId === 'string' ? req.params.botId : boundBotId)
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
            if (!hasScope(plugin, SCOPE_WORKSPACE_READ)) {
              return replyErr(403, 'Plugin lacks workspace:read scope')
            }
            const bound = assertBoundBotId(boundBotId, typeof req.params.botId === 'string' ? req.params.botId : boundBotId)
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
            const bound = assertBoundBotId(boundBotId, typeof req.params.botId === 'string' ? req.params.botId : boundBotId)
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
            if (!hasScope(plugin, SCOPE_ROUTINES_READ)) {
              return replyErr(403, 'Plugin lacks routines:read scope')
            }
            const bound = assertBoundBotId(boundBotId, typeof req.params.botId === 'string' ? req.params.botId : boundBotId)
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
          case 'ui.openSlot': {
            const slotRaw = typeof req.params.slot === 'string' ? req.params.slot.trim() : ''
            if (slotRaw !== 'floating-window' && slotRaw !== 'fullscreen' && slotRaw !== 'pip' && slotRaw !== 'chat-right-panel') {
              return replyErr(400, '`slot` must be one of floating-window, fullscreen, pip, chat-right-panel')
            }
            if (!pluginSupportsSlot(plugin, slotRaw)) {
              return replyErr(403, `Plugin does not declare slot \`${slotRaw}\``)
            }
            const bound = assertBoundBotId(boundBotId, typeof req.params.botId === 'string' ? req.params.botId : boundBotId)
            if (!bound.ok) return replyErr(bound.status, bound.message)
            const target = resolvePluginResourceTarget(
              pluginId,
              req.params.resourceUri,
              req.params.entry,
              resolution.entry,
            )
            if (!target.ok) return replyErr(target.status, target.message)
            if (!hostActions?.openSlot || hostActions.botId !== bound.botId) {
              return replyErr(400, 'Slot host is unavailable in this view')
            }
            const title = (typeof req.params.title === 'string' ? req.params.title.trim() : '') || plugin?.name || pluginId
            if ('state' in req.params && req.params.state !== undefined) {
              const targetFrameKey = pluginFrameKey(computerId, bound.botId, pluginId, target.entry || 'default')
              setPluginUiState(targetFrameKey, req.params.state)
            }
            hostActions.openSlot({
              slot: slotRaw,
              pluginId,
              entry: target.entry,
              title: title.slice(0, 80),
              width: typeof req.params.width === 'number' && Number.isFinite(req.params.width) ? req.params.width : undefined,
              height: typeof req.params.height === 'number' && Number.isFinite(req.params.height) ? req.params.height : undefined,
              state: req.params.state,
              toolContext: req.params.toolContext,
            })
            return replyOk({ ok: true, slot: slotRaw, entry: target.entry })
          }
          case 'ui.closeSlot': {
            const slotRaw = typeof req.params.slot === 'string' ? req.params.slot.trim() : ''
            if (slotRaw && slotRaw !== 'floating-window' && slotRaw !== 'fullscreen' && slotRaw !== 'pip' && slotRaw !== 'chat-right-panel') {
              return replyErr(400, '`slot` must be one of floating-window, fullscreen, pip, chat-right-panel')
            }
            if (hostActions?.botId === boundBotId) {
              hostActions.closeSlot?.({
                pluginId,
                slot: slotRaw ? (slotRaw as 'floating-window' | 'fullscreen' | 'pip' | 'chat-right-panel') : undefined,
              })
            }
            return replyOk({ ok: true })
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
      hostActions,
      model?.bots,
      model?.entries,
      plugin,
      pluginId,
      resolution.status,
      resolutionEntry,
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
      if (validateBridgeEscapeMessage(event, iframeRef.current?.contentWindow, expectedOrigin)) {
        onEscapeRef.current?.()
        return
      }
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

  useEffect(() => {
    if (resolution.status !== 'ready') return
    return subscribePluginWorkspaceChanged(computerId, pluginId, (payload) => {
      if (payload.botId !== boundBotId) return
      if (!watchedTopicsRef.current.has('workspace:changed') && !watchIdsRef.current.has(payload.watchId)) return
      sendToFrame({
        kind: PLUGIN_BRIDGE_MESSAGE_KIND,
        apiVersion: PLUGIN_BRIDGE_API_VERSION,
        event: 'workspace:changed',
        payload,
      })
    })
  }, [boundBotId, computerId, pluginId, resolution.status, sendToFrame])

  const sendInit = useCallback(() => {
    const win = iframeRef.current?.contentWindow
    if (!win) return
    closePort()
    const channel = new MessageChannel()
    channel.port1.onmessage = (ev: MessageEvent<unknown>) => {
      if (isBridgeEscapePayload(ev.data)) {
        onEscapeRef.current?.()
        return
      }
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
