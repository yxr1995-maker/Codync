import type { ReactNode } from 'react'
import { ChatSidePanel } from './ChatSidePanel'
import { clampWorkbenchWidth, WORKBENCH_KEYBOARD_STEP, WORKBENCH_MIN, type WorkbenchMode } from './workbench'

/**
 * The right-hand workbench shared by a bot's chat and a group's: one split panel whose content is picked by mode.
 * `details` and the preview live here; the side question is a floating window over the chat instead. Its width is
 * clamped strictly between 420px and 760px (bounded by conversation protection width on narrower windows).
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
  const clamped = clampWorkbenchWidth(width, max)
  return (
    <ChatSidePanel
      open={open}
      filled={filled}
      width={clamped.width}
      min={WORKBENCH_MIN}
      max={clamped.limit}
      step={WORKBENCH_KEYBOARD_STEP}
      onResize={onResize}
    >
      <div className="right-workbench" data-workbench-mode={mode ?? 'closed'}>{children}</div>
    </ChatSidePanel>
  )
}
