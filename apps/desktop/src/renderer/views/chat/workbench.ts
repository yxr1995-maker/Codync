/** The right workbench's modes. Wave 3-3 (preview) and Wave 3-4 (kanban) add their modes here. */
export type WorkbenchMode = 'details' | 'side-ask' | 'preview'

/** The toolbar toggle's next state: open `mode`, switch to it, or close it when it is already showing. */
export function toggleWorkbenchMode(current: WorkbenchMode | null, mode: WorkbenchMode): WorkbenchMode | null {
  return current === mode ? null : mode
}
