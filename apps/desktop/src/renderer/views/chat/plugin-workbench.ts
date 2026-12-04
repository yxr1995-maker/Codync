import type { AttachmentPreviewTarget } from '@shared/preview'
import {
  attachmentViewerPreferenceKey,
  detectMcpAppsUiResource,
  type AttachmentViewerEntry,
  type PluginUiSlotEntry,
} from '../../../shared/plugin-slots.ts'
import { shouldFallbackAfterTimeout } from './workbench.ts'

export const TABULAR_PREVIEW_EXTS = new Set(['csv', 'tsv', 'xlsx', 'xls'])

export function isTabularPreviewExt(ext: string): boolean {
  return TABULAR_PREVIEW_EXTS.has(ext.trim().replace(/^\./, '').toLowerCase())
}

export type PluginWorkbenchTarget =
  | {
      kind: 'attachment-viewer'
      viewer: AttachmentViewerEntry
      attachment: AttachmentPreviewTarget
      handleUrl?: string
      remountKey: number
    }
  | {
      kind: 'chat-right-panel'
      slot: PluginUiSlotEntry
      remountKey: number
      commandContext?: {
        command: string
        args: string
        botId: string
        pluginId: string
        slotTarget?: string
      }
    }

export { shouldFallbackAfterTimeout }

export function readAttachmentViewerPreference(ext: string): string | null {
  if (isTabularPreviewExt(ext)) return null
  try {
    const value = localStorage.getItem(attachmentViewerPreferenceKey(ext))
    const trimmed = value?.trim()
    if (!trimmed || trimmed === 'data-charts') return null
    return trimmed
  } catch {
    return null
  }
}

export function writeAttachmentViewerPreference(ext: string, pluginId: string | 'native'): void {
  if (isTabularPreviewExt(ext)) return
  try {
    localStorage.setItem(attachmentViewerPreferenceKey(ext), pluginId)
    // eslint-disable-next-line no-restricted-syntax -- localStorage may be unavailable; preference is best-effort
  } catch {}
}

export function fileExtOf(name: string): string {
  const base = name.split(/[/\\]/).pop() ?? name
  const dot = base.lastIndexOf('.')
  if (dot <= 0 || dot === base.length - 1) return ''
  return base.slice(dot + 1).toLowerCase()
}

export function mcpResourceFromEntryData(data: unknown): string | null {
  return detectMcpAppsUiResource(data)
}
