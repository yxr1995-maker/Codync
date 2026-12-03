import { useContext, useEffect, useMemo, useState } from 'react'
import {
  ATTACHMENT_VIEWER_LOAD_TIMEOUT_MS,
  listAttachmentViewerChoices,
  pluginSupportsSlot,
  type AttachmentViewerChoice,
} from '@shared/plugin-slots'
import { Button } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import { HStack, Spacer } from '../../components/Stack'
import { Text } from '../../components/Text'
import { useTr } from '../../lib/use-language'
import { useStore } from '../../store/context'
import { PluginChatHostContext } from '../plugin-chat-context'
import { PluginSlotFrame } from '../PluginSlotFrame'
import {
  fileExtOf,
  shouldFallbackAfterTimeout,
  writeAttachmentViewerPreference,
  type PluginWorkbenchTarget,
} from './plugin-workbench'
import './plugin-workbench.css'

interface Props {
  botId: string
  target: PluginWorkbenchTarget
  onClose: () => void
  onUseNativePreview: () => void
  onDownload?: () => void
  onSelectViewer: (choice: AttachmentViewerChoice) => void
}

export function PluginWorkbenchPanel({ botId, target, onClose, onUseNativePreview, onDownload, onSelectViewer }: Props) {
  const tr = useTr()
  const store = useStore()
  const hostActions = useContext(PluginChatHostContext)
  const [ready, setReady] = useState(false)
  const [timedOut, setTimedOut] = useState(false)
  const [startedAt, setStartedAt] = useState(() => Date.now())

  useEffect(() => {
    setReady(false)
    setTimedOut(false)
    setStartedAt(Date.now())
  }, [
    target.kind === 'attachment-viewer' ? target.remountKey : target.slot.entry,
    target.kind === 'attachment-viewer' ? target.viewer.pluginId : target.slot.pluginId,
  ])

  useEffect(() => {
    if (ready || timedOut) return
    const timer = window.setTimeout(() => {
      if (shouldFallbackAfterTimeout(startedAt, Date.now(), ATTACHMENT_VIEWER_LOAD_TIMEOUT_MS)) {
        setTimedOut(true)
      }
    }, ATTACHMENT_VIEWER_LOAD_TIMEOUT_MS)
    return () => window.clearTimeout(timer)
  }, [ready, startedAt, timedOut, target.remountKey])

  const title =
    target.kind === 'attachment-viewer'
      ? target.viewer.title
      : target.slot.title

  const choices = useMemo(() => {
    if (target.kind !== 'attachment-viewer') return []
    return listAttachmentViewerChoices({
      plugins: store.plugins,
      computerId: store.computer.id,
      fileName: target.attachment.name,
    })
  }, [store.computer.id, store.plugins, target])

  const toolContext =
    target.kind === 'attachment-viewer'
      ? {
          handleUrl: target.handleUrl ?? null,
          attachment: {
            botId: target.attachment.botId,
            uploadId: target.attachment.uploadId,
            name: target.attachment.name,
            entryId: target.attachment.entryId,
            source: target.attachment.source ?? 'uploads',
          },
        }
      : target.commandContext

  const pluginId = target.kind === 'attachment-viewer' ? target.viewer.pluginId : target.slot.pluginId
  const entry = target.kind === 'attachment-viewer' ? target.viewer.entry : target.slot.entry
  const boundBotId = target.kind === 'attachment-viewer' ? target.attachment.botId : botId

  return (
    <div className="plugin-workbench-panel" data-plugin-workbench={pluginId}>
      <div className="plugin-workbench-bar">
        <Text size="callout" weight="semibold" tone="text">
          {tr('Plugin view')}
        </Text>
        <Text size="caption" tone="tertiary" truncate>
          {title}
        </Text>
        <Spacer />
        {target.kind === 'attachment-viewer' && choices.length > 0 ? (
          <label className="plugin-workbench-viewer">
            <Text size="caption" tone="tertiary">
              {tr('Viewer')}
            </Text>
            <select
              aria-label={tr('Viewer')}
              value={target.viewer.pluginId}
              onChange={(event) => {
                const value = event.target.value
                const ext = fileExtOf(target.attachment.name)
                if (value === 'native') {
                  writeAttachmentViewerPreference(ext, 'native')
                  onSelectViewer({ kind: 'native' })
                  return
                }
                const match = choices.find((choice) => choice.kind === 'plugin' && choice.viewer.pluginId === value)
                if (match?.kind === 'plugin') {
                  writeAttachmentViewerPreference(ext, match.viewer.pluginId)
                  onSelectViewer(match)
                }
              }}
            >
              {choices.map((choice) =>
                choice.kind === 'plugin' ? (
                  <option key={choice.viewer.pluginId} value={choice.viewer.pluginId}>
                    {choice.viewer.title}
                  </option>
                ) : (
                  <option key="native" value="native">
                    {tr('Built-in preview')}
                  </option>
                ),
              )}
            </select>
          </label>
        ) : null}
        {(() => {
          const plugin = store.plugins.find((p) => p.id === pluginId)
          if (!hostActions?.openSlot || !plugin) return null
          return (
            <>
              {pluginSupportsSlot(plugin, 'floating-window') ? (
                <button
                  type="button"
                  className="plugin-workbench-icon-btn"
                  title={tr('Window')}
                  aria-label={tr('Window')}
                  onClick={() => {
                    hostActions.openSlot?.({
                      slot: 'floating-window',
                      pluginId,
                      entry,
                      title,
                      toolContext,
                    })
                    onClose()
                  }}
                >
                  <Icon name="arrow.up.right.square" size={14} />
                </button>
              ) : null}
              {pluginSupportsSlot(plugin, 'fullscreen') ? (
                <button
                  type="button"
                  className="plugin-workbench-icon-btn"
                  title={tr('Expand')}
                  aria-label={tr('Expand')}
                  onClick={() => {
                    hostActions.openSlot?.({
                      slot: 'fullscreen',
                      pluginId,
                      entry,
                      title,
                      toolContext,
                    })
                    onClose()
                  }}
                >
                  <Icon name="arrow.up.left.and.arrow.down.right" size={14} />
                </button>
              ) : null}
            </>
          )
        })()}
        {onDownload ? (
          <button type="button" className="plugin-workbench-icon-btn" title={tr('Download')} aria-label={tr('Download')} onClick={onDownload}>
            <Icon name="arrow.down.to.line" size={14} />
          </button>
        ) : null}
        <button type="button" className="plugin-workbench-icon-btn" title={tr('Close')} aria-label={tr('Close')} onClick={onClose}>
          <Icon name="xmark" size={14} />
        </button>
      </div>
      {timedOut && !ready ? (
        <div className="plugin-workbench-fallback" role="alert">
          <Text size="callout" tone="text">
            {tr("Couldn't load plugin view")}
          </Text>
          <HStack gap={8}>
            <Button kind="secondary" onClick={onUseNativePreview}>
              {tr('Use built-in preview')}
            </Button>
            {onDownload ? (
              <Button kind="secondary" onClick={onDownload}>
                {tr('Download')}
              </Button>
            ) : null}
          </HStack>
        </div>
      ) : null}
      <PluginSlotFrame
        key={target.kind === 'attachment-viewer' ? `${pluginId}:${entry}:${target.remountKey}:${target.handleUrl ?? ''}` : `${pluginId}:${entry}`}
        computerId={store.computer.id}
        pluginId={pluginId}
        entry={entry}
        boundBotId={boundBotId || (target.kind === 'attachment-viewer' ? target.attachment.botId : '')}
        store={store}
        toolContext={toolContext}
        onReady={() => setReady(true)}
        onError={() => setTimedOut(true)}
        className="plugin-workbench-frame"
      />
    </div>
  )
}
