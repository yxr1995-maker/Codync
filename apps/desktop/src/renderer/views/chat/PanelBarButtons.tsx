import type { PluginUiSlotEntry } from '@shared/plugin-slots'
import { IconButton } from '../../components/Controls'
import { analytics } from '../../store/analytics'
import { splitPanel } from './DetailsPanel'
import type { WorkbenchMode } from './workbench'

/**
 * The window bar's end for a conversation with a panel beside it, a bot's chat and a thread alike: while the panel is
 * open its own buttons (Create template and Split panel for a bot's panel, `share` given; Maximize while it sits beside
 * the conversation, `setFilled` given), then the panel's toggle, which also closes it. A conversation with the unified
 * workbench also gets the side question's toggle.
 */
export function PanelBarButtons({ open, mode = null, filled, setFilled, share, toggle, toggleSideAsk, togglePreview, pluginSlots = [], activePluginKey = null, openPluginSlot }: {
  open: boolean
  mode?: WorkbenchMode | null
  filled: boolean
  setFilled?: (filled: boolean) => void
  share?: () => void
  toggle: () => void
  toggleSideAsk?: () => void
  togglePreview?: () => void
  pluginSlots?: PluginUiSlotEntry[]
  activePluginKey?: string | null
  openPluginSlot?: (slot: PluginUiSlotEntry) => void
}) {
  const maximize = setFilled ? () => {
    analytics.track({ event: 'panel_maximized', on: !filled })
    setFilled(!filled)
  } : undefined
  const detailsOpen = open && (mode === null || mode === 'details')
  return (
    <>
      {detailsOpen && share ? <IconButton title="Create template" icon="square.and.arrow.up" size={28} onClick={share} /> : null}
      {open && maximize && mode !== 'preview' && mode !== 'plugin' ? <IconButton title="Maximize panel" icon={filled ? 'arrow.down.right.and.arrow.up.left' : 'arrow.up.left.and.arrow.down.right'} size={28} onClick={maximize} /> : null}
      {detailsOpen && share ? <IconButton title="Split panel" icon="rectangle.split.1x2" size={28} onClick={splitPanel} /> : null}
      {toggleSideAsk ? <IconButton title="Side question" icon="bubble.left.and.bubble.right" size={28} onClick={toggleSideAsk} /> : null}
      {togglePreview ? <IconButton title="Preview and annotate" icon="doc.text" size={28} selected={open && mode === 'preview'} onClick={togglePreview} /> : null}
      {openPluginSlot
        ? pluginSlots.map((slot) => (
            <IconButton
              key={slot.key}
              title={slot.title}
              icon={slot.icon || 'puzzlepiece'}
              size={28}
              selected={open && mode === 'plugin' && activePluginKey === slot.key}
              onClick={() => openPluginSlot(slot)}
            />
          ))
        : null}
      <IconButton title="Conversation details" icon="sidebar.right" size={28} selected={mode !== null && open && mode === 'details'} onClick={toggle} />
    </>
  )
}
