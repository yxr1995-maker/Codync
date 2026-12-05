import { type AttachmentPreviewTarget, type PreviewFocus } from '../../../shared/preview.ts'
import { Observable, useModel } from '../../lib/observable.ts'
import type { WorkbenchMode } from './workbench.ts'

/** One document shown as a tab in a conversation's preview workbench. */
export interface PreviewDocument {
  id: string
  /** Where the document lives: a workspace relative path or a chat attachment. */
  source: 'workspace' | 'attachment'
  /** A workspace document's relative path; an attachment's file name. */
  path: string
  attachment?: AttachmentPreviewTarget
  focus?: PreviewFocus | null
}

/** A workspace document's tab id: the same path in the same workspace is the same tab. */
export function workspaceDocumentId(botId: string, relativePath: string): string {
  return `workspace:${botId}:${relativePath}`
}

/** An attachment's tab id: a shared file and an upload are distinct, and a re-sent file with the same name stays one tab. */
export function attachmentDocumentId(botId: string, attachment: AttachmentPreviewTarget): string {
  return ['attachment', botId, attachment.shared?.entryId ?? '', attachment.uploadId, attachment.name].join(':')
}

/**
 * The documents a conversation has opened in its preview workbench.
 *
 * Session memory only: keyed by bot, never written to `panelLayout` or any other preference, so switching
 * away from a conversation and back keeps its tabs and the one it shows.
 */
export class PreviewWorkbench extends Observable {
  /** The documents this device has opened, keyed by bot. */
  readonly documents = new Map<string, PreviewDocument[]>()
  /** Which document each conversation shows. */
  readonly active = new Map<string, string | null>()
  /** The right workbench's open mode, kept across view switches just like the documents. */
  readonly modes = new Map<string, WorkbenchMode | null>()

  getMode(botId: string): WorkbenchMode | null {
    return this.modes.get(botId) ?? null
  }

  setMode(botId: string, mode: WorkbenchMode | null): void {
    if (this.getMode(botId) === mode) return
    this.modes.set(botId, mode)
    this.changed()
  }

  documentsFor(botId: string): PreviewDocument[] {
    return this.documents.get(botId) ?? []
  }

  activeDocument(botId: string): PreviewDocument | null {
    const activeId = this.active.get(botId)
    if (!activeId) return null
    return this.documentsFor(botId).find((document) => document.id === activeId) ?? null
  }

  /** Opens `document` as a tab and shows it: an already open document is just re-shown, with its focus updated. */
  openDocument(botId: string, document: PreviewDocument, focus: PreviewFocus | null = document.focus ?? null): PreviewDocument {
    const current = this.documentsFor(botId)
    const existing = current.find((item) => item.id === document.id)
    if (existing) {
      existing.focus = focus
      this.active.set(botId, document.id)
      this.changed()
      return existing
    }
    const next = [...current, { ...document, focus }]
    this.documents.set(botId, next)
    this.active.set(botId, document.id)
    this.changed()
    return next[next.length - 1]!
  }

  /** Shows a document that is already open, without touching its focus. */
  activateDocument(botId: string, id: string): void {
    if (!this.documentsFor(botId).some((document) => document.id === id)) return
    this.active.set(botId, id)
    this.changed()
  }

  /** Removes a document's tab: the tab to its right becomes active, falling back to its left, or the workbench closes. */
  closeDocument(botId: string, id: string): void {
    const current = this.documentsFor(botId)
    const index = current.findIndex((document) => document.id === id)
    if (index < 0) return
    const next = current.filter((document) => document.id !== id)
    this.documents.set(botId, next)
    if (this.active.get(botId) !== id) {
      this.changed()
      return
    }
    this.active.set(botId, next.length ? (next[Math.min(index, next.length - 1)]?.id ?? null) : null)
    this.changed()
  }
}

/** The one workbench store for the whole window: views come and go, the documents stay. */
export const previewWorkbench = new PreviewWorkbench()

/** Re-renders a view when the workbench's documents change. */
export function usePreviewWorkbench(): PreviewWorkbench {
  return useModel(previewWorkbench)
}
