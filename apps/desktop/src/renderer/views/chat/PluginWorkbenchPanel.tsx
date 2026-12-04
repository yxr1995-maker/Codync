import { useEffect, useState } from 'react'
import { ATTACHMENT_VIEWER_LOAD_TIMEOUT_MS } from '../../../shared/plugin-slots'
import { Button } from '../../components/Controls'
import { HStack } from '../../components/Stack'
import { Text } from '../../components/Text'
import { useTr } from '../../lib/use-language'
import { useStore } from '../../store/context'
import { PluginSlotFrame } from '../PluginSlotFrame'
import {
  shouldFallbackAfterTimeout,
  type PluginWorkbenchTarget,
} from './plugin-workbench'
import './plugin-workbench.css'

interface Props {
  botId: string
  target: PluginWorkbenchTarget
  onUseNativePreview: () => void
  onDownload?: () => void
}

export function PluginWorkbenchPanel({ botId, target, onUseNativePreview, onDownload }: Props) {
  const tr = useTr()
  const store = useStore()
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
