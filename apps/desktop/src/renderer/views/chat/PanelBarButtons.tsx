import type { PluginUiSlotEntry } from '@shared/plugin-slots'
import { multiView, panelLayout } from '@shared/panel-layout'
import { IconButton } from '../../components/Controls'
import { prefs, usePref } from '../../lib/prefs'
import { analytics } from '../../store/analytics'
import { splitPanel } from './DetailsPanel'
import type { WorkbenchMode } from './workbench'

/**
 * The window bar's end for a conversation with a panel beside it, a bot's chat and a thread alike: while the panel is
 * open its own buttons (Create template and Split panel for a bot's panel, `share` given; Maximize while it sits beside
 * the conversation, `setFilled` given), any contributed chat-right-panel plugin slot buttons, then the conversation
 * details toggle (`sidebar.right`), which also closes the right workbench. Side questions open via `/side` or message
 * actions; previews open on demand when clicking attachments, shared file cards, preview links, or visual cards.
 */
export function PanelBarButtons({ open, mode = null, filled, setFilled, share, toggle, pluginSlots = [], activePluginKey = null, openPluginSlot }: {
  open: boolean
  mode?: WorkbenchMode | null
  filled: boolean
  setFilled?: (filled: boolean) => void
  share?: () => void
  toggle: () => void
  pluginSlots?: PluginUiSlotEntry[]
  activePluginKey?: string | null
  openPluginSlot?: (slot: PluginUiSlotEntry) => void
}) {
  const maximize = setFilled ? () => {
    analytics.track({ event: 'panel_maximized', on: !filled })
    setFilled(!filled)
  } : undefined
  const [storedPanel] = usePref(prefs.panelLayout)
  const panel = panelLayout(storedPanel, (tab) => typeof tab === 'string')
  const previewTabs = panel.some((pane) => pane.tabs.some((tab) => multiView(tab) === 'preview'))
  const previewShown = panel.some((pane) => pane.shown !== null && multiView(pane.shown) === 'preview')
  const detailsOpen = open && (mode === null || mode === 'details' || mode === 'preview' || previewTabs)
  return (
    <>
      {detailsOpen && share ? <IconButton title="Create template" icon="square.and.arrow.up" size={28} onClick={share} /> : null}
      {open && maximize && mode !== 'preview' && mode !== 'plugin' && mode !== 'visual' ? <IconButton title="Maximize panel" icon={filled ? 'arrow.down.right.and.arrow.up.left' : 'arrow.up.left.and.arrow.down.right'} size={28} onClick={maximize} /> : null}
      {detailsOpen && share ? <IconButton title="Split panel" icon="rectangle.split.1x2" size={28} onClick={splitPanel} /> : null}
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
      <IconButton title="Conversation details" icon="sidebar.right" size={28} selected={open && mode !== 'preview' && !previewShown && (mode === 'details' || mode === null)} onClick={toggle} />
    </>
  )
}
