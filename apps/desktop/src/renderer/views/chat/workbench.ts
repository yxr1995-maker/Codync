import type { AttachmentPreviewTarget, PreviewFocus } from '@shared/preview'

/** The right workbench's modes. The side question floats over the chat, independently of this panel. */
export type WorkbenchMode = 'details' | 'preview' | 'plugin' | 'visual'

/** Right workbench width bounds beside the chat, per Wave 5 split-view spec. */
export const WORKBENCH_MIN = 420
export const WORKBENCH_MAX = 760
export const WORKBENCH_KEYBOARD_STEP = 24

/** Synthetic temporary tab IDs used in PanelPane (never persisted to panelLayout or added to PANEL_VIEWS). */
export const ARTIFACT_PREVIEW_TAB_ID = '__artifact_preview__'
export const ARTIFACT_PLUGIN_TAB_ID = '__artifact_plugin__'

/** Clamps a requested right workbench width within [WORKBENCH_MIN, min(WORKBENCH_MAX, maxRoom)]. */
export function clampWorkbenchWidth(width: number, maxRoom = WORKBENCH_MAX): { limit: number; width: number } {
  const limit = Math.max(WORKBENCH_MIN, Math.min(WORKBENCH_MAX, Math.round(maxRoom)))
  const safeWidth = Math.max(WORKBENCH_MIN, Math.min(Math.round(width), limit))
  return { limit, width: safeWidth }
}

/** Label shown on the single temporary Artifact Tab for the active preview target. */
export function artifactPreviewTabLabel(
  previewPath: string | null,
  attachment: AttachmentPreviewTarget | null,
  focus: PreviewFocus | null,
  fallback = 'Preview',
): string {
  if (attachment?.name) return attachment.name
  const rel = focus?.relativePath || previewPath
  if (rel) return rel.split(/[/\\]/).at(-1) || rel
  return fallback
}

/** Icon shown on the temporary Artifact Tab matching its file kind. */
export function artifactPreviewTabIcon(filename: string): 'tablecells' | 'globe' | 'photo' | 'doc.text' {
  if (/\.(xlsx|xls|csv|tsv)$/i.test(filename)) return 'tablecells'
  if (/\.(html|htm)$/i.test(filename)) return 'globe'
  if (/\.(png|jpe?g|gif|webp|svg|bmp|ico|avif)$/i.test(filename)) return 'photo'
  return 'doc.text'
}

/** The mode a rebuilt chat can actually show: stale plugin/visual/preview state must not open an empty pane. */
export function effectiveWorkbenchMode(mode: WorkbenchMode | null, state: {
  hasPreviewDocuments: boolean
  hasPluginTarget: boolean
  hasVisualTarget: boolean
}): WorkbenchMode | null {
  if (mode === 'preview') return state.hasPreviewDocuments ? 'preview' : null
  if (mode === 'plugin') return state.hasPluginTarget ? 'plugin' : null
  if (mode === 'visual') return state.hasVisualTarget ? 'visual' : null
  return mode
}

/** The toolbar toggle's next state: open `mode`, switch to it, or close it when it is already showing. */
export function toggleWorkbenchMode(current: WorkbenchMode | null, mode: WorkbenchMode): WorkbenchMode | null {
  return current === mode ? null : mode
}

/** True once a plugin view has been loading longer than the attachment-viewer timeout. */
export function shouldFallbackAfterTimeout(startedAt: number, now: number, timeoutMs: number): boolean {
  return now - startedAt >= timeoutMs
}
