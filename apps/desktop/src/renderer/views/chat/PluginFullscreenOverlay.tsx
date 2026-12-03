import { useEffect } from 'react'
import { IconButton } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import { Spacer } from '../../components/Stack'
import { Text } from '../../components/Text'
import { useTr } from '../../lib/use-language'
import type { BotStore } from '../../store/bot-store'
import { PluginSlotFrame } from '../PluginSlotFrame'
import { closesSideAskOnKey } from './floating-drag'
import type { PluginFullscreenItem } from './plugin-floating-state'
import './plugin-floating.css'

interface Props {
  computerId: string
  botId: string
  store: BotStore | null
  item: PluginFullscreenItem | null
  onClose: () => void
}

export function PluginFullscreenOverlay({ computerId, botId, store, item, onClose }: Props) {
  const tr = useTr()

  useEffect(() => {
    if (!item) return
    const onKey = (event: KeyboardEvent) => {
      if (closesSideAskOnKey(event.key, event.isComposing)) {
        event.preventDefault()
        event.stopPropagation()
        onClose()
      }
    }
    document.addEventListener('keydown', onKey, true)
    return () => document.removeEventListener('keydown', onKey, true)
  }, [item, onClose])

  if (!item) return null
  return (
    <div
      className="plugin-fullscreen-overlay"
      role="dialog"
      aria-modal="true"
      aria-label={item.title}
      data-plugin-fullscreen={item.pluginId}
    >
      <div className="plugin-fullscreen-bar">
        <Icon name={item.icon || 'puzzlepiece'} size={15} color="var(--secondary)" />
        <Text size="callout" weight="semibold" tone="text" truncate>
          {item.title}
        </Text>
        <Spacer />
        <IconButton title={tr('Close')} icon="xmark" size={28} onClick={onClose} />
      </div>
      <div className="plugin-fullscreen-body">
        <PluginSlotFrame
          computerId={computerId}
          pluginId={item.pluginId}
          entry={item.entry}
          boundBotId={botId}
          store={store}
          toolContext={item.toolContext}
          onEscape={onClose}
          className="plugin-fullscreen-frame"
        />
      </div>
    </div>
  )
}
