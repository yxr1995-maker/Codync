import type { ReactNode } from 'react'
import { ChatSidePanel } from './ChatSidePanel'
import { PANEL_MIN } from './side-panel-width'
import type { WorkbenchMode } from './workbench'

/**
 * The right-hand workbench shared by a bot's chat and a group's: one split panel whose content is picked by mode.
 * `side-ask` and `details` live here today; Wave 3-3's preview and Wave 3-4's kanban join the switch without
 * another drawer or another z-index. Its width is clamped here, not only by the drag handle: a stored preference or
 * a narrow window can never squeeze the conversation below its minimum.
 */
export function RightWorkbenchPane({ open, filled, width, max, mode, onResize, children }: {
  open: boolean
  filled: boolean
  width: number
  max: number
  mode: WorkbenchMode | null
  onResize: (width: number) => void
  children: ReactNode
}) {
  const limit = Math.max(PANEL_MIN, Math.round(max))
  const safeWidth = Math.max(PANEL_MIN, Math.min(Math.round(width), limit))
  return (
    <ChatSidePanel open={open} filled={filled} width={safeWidth} max={limit} onResize={onResize}>
      <div className="right-workbench" data-workbench-mode={mode ?? 'closed'}>{children}</div>
    </ChatSidePanel>
  )
}
