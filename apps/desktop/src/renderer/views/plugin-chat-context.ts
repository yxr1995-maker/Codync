import { createContext } from 'react'
import type { AttachmentPreviewTarget } from '@shared/preview'

export interface PluginPreviewAnchor {
  line?: number
  paragraph?: number
  query?: string
  sheet?: string
  row?: number
  column?: number
  page?: number
  selectionRectsPt?: Array<{ x: number; y: number; width: number; height: number }>
  pageWidthPt?: number
  pageHeightPt?: number
}

export type PluginSlotOpenTarget = 'chat-right-panel' | 'floating-window' | 'fullscreen' | 'pip'

export interface PluginChatHostActions {
  botId: string
  openSlot?: (args: {
    slot: PluginSlotOpenTarget
    pluginId: string
    entry: string
    title: string
    icon?: string
    width?: number
    height?: number
    state?: unknown
    toolContext?: unknown
  }) => void
  closeSlot?: (args: { pluginId: string; slot?: PluginSlotOpenTarget }) => void
  expandToPreview?: (args: {
    pluginId: string
    entry: string
    title: string
    state?: unknown
  }) => void
  openPreviewPath?: (relativePath: string, anchor?: PluginPreviewAnchor) => void
  openAttachmentTarget?: (target: AttachmentPreviewTarget, anchor?: PluginPreviewAnchor) => void
  jumpToMessage?: (messageId: string) => Promise<void> | void
  focusComposer?: () => void
}

export const PluginChatHostContext = createContext<PluginChatHostActions | null>(null)
