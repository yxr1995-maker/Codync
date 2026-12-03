/** The right workbench's modes. The side question floats over the chat, independently of this panel. */
export type WorkbenchMode = 'details' | 'preview'

/** The toolbar toggle's next state: open `mode`, switch to it, or close it when it is already showing. */
export function toggleWorkbenchMode(current: WorkbenchMode | null, mode: WorkbenchMode): WorkbenchMode | null {
  return current === mode ? null : mode
}
