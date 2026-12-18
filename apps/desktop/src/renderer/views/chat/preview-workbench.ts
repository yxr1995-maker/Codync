import { type AttachmentPreviewTarget, type PreviewFocus } from '../../../shared/preview.ts'
import { isPreviewTab, showView, type PanelLayout } from '../../../shared/panel-layout.ts'
import type { BubbleVisualCard } from '../../../shared/visuals.ts'
import { Observable, useModel } from '../../lib/observable.ts'
import type { WorkbenchMode } from './workbench.ts'

/** A native inline visual card opened inside the preview workbench for zoomed inspection & annotation. */
export interface VisualPreviewTarget {
  botId: string
  entryId: string
  index: number
  card: BubbleVisualCard
}

/** Whether a document in the conversation workbench is the single Active Draft, a read-only Reference, or a locked Template. */
export type DocumentRole = 'draft' | 'reference' | 'template'

/** One document shown as a tab in a conversation's preview workbench. */
export interface PreviewDocument {
  /** Stable file identity: the same path in the same workspace, the same attachment, or the same visual card. */
  id: string
  /** Where the document lives: a workspace relative path, a chat attachment, or an inline visual card. */
  source: 'workspace' | 'attachment' | 'visual'
  /** A workspace document's relative path, an attachment's file name, or a visual card's title. */
  path: string
  attachment?: AttachmentPreviewTarget
  visual?: VisualPreviewTarget
  focus?: PreviewFocus | null
  role?: DocumentRole
}

export function isTemplateWorkspacePath(relativePath: string): boolean {
  const cleaned = relativePath.trim().replace(/^\.\//, '').replace(/\\/g, '/')
  return /^templates\//i.test(cleaned)
}

function isTemplateDocumentId(botId: string, documentId: string): boolean {
  const prefix = `workspace:${botId}:`
  return documentId.startsWith(prefix) && isTemplateWorkspacePath(documentId.slice(prefix.length))
}

export function isDocumentReadOnly(document: PreviewDocument | null | undefined, role: DocumentRole | null): boolean {
  if (!document) return true
  if (document.source !== 'workspace') return true
  if (isTemplateWorkspacePath(document.path)) return true
  return role === 'reference' || role === 'template'
}

const ROLE_STORAGE_PREFIX = 'codync.docRoles.v1:'

function safeLocalStorage(): Storage | null {
  if (typeof window === 'undefined') return null
  try {
    return window.localStorage ?? null
  } catch {
    return null
  }
}

function loadPersistedRoles(botId: string): Map<string, DocumentRole> {
  const map = new Map<string, DocumentRole>()
  const storage = safeLocalStorage()
  if (!storage) return map
  try {
    const raw = storage.getItem(`${ROLE_STORAGE_PREFIX}${botId}`)
    if (!raw) return map
    const parsed = JSON.parse(raw) as Record<string, unknown>
    for (const [id, role] of Object.entries(parsed)) {
      if (role === 'draft' || role === 'reference' || role === 'template') map.set(id, role)
    }
  } catch {
    return map
  }
  return map
}

function savePersistedRoles(botId: string, map: Map<string, DocumentRole>): void {
  const storage = safeLocalStorage()
  if (!storage) return
  try {
    const obj: Record<string, DocumentRole> = {}
    for (const [id, role] of map) obj[id] = role
    storage.setItem(`${ROLE_STORAGE_PREFIX}${botId}`, JSON.stringify(obj))
  } catch (err) {
    console.warn('previewWorkbench: failed to persist document roles', err)
  }
}

/** A preview tab of the panel, one of as many as are picked (`preview:k3x9`). */
export type PreviewTabId = `preview:${string}`
export const newPreviewTab = (): PreviewTabId => `preview:${crypto.randomUUID().slice(0, 8)}`

/** One pane's session-only preview tabs, and the preview it shows when it overrides the shared pane's shown tab. */
interface PreviewPaneOverlay {
  tabs: PreviewTabId[]
  /** Undefined: the shared pane decides what it shows. Null: the chooser. A tab: this bot shows that preview. */
  shown?: PreviewTabId | null
}

/** A workspace document's tab id: the same path in the same workspace is the same tab. */
export function workspaceDocumentId(botId: string, relativePath: string): string {
  return `workspace:${botId}:${relativePath}`
}

/** An attachment's tab id: a shared file and an upload are distinct, and a re-sent file with the same name stays one tab. */
export function attachmentDocumentId(botId: string, attachment: AttachmentPreviewTarget): string {
  return ['attachment', botId, attachment.shared?.entryId ?? '', attachment.uploadId, attachment.name].join(':')
}

/** A visual card's tab id inside the preview workbench. */
export function visualDocumentId(botId: string, entryId: string, index: number): string {
  return `visual:${botId}:${entryId}:${index}`
}

/**
 * The documents a conversation has opened, keyed by bot.
 *
 * Session memory only: never written to `panelLayout` or any other preference, so switching away from a
 * conversation and back keeps its tabs and the one it shows.
 *
 * Two ways a conversation shows them. A bot's chat gives each document its own tab of the panel (`preview:<id>`),
 * which keeps its own document and anchor while it is open; `tabs` is what each of those shows. A group chat has
 * no panel tabs: its preview workbench shows all of the conversation's documents as tabs of its own, `documents`
 * with `active`, and closes when the last goes.
 */
export class PreviewWorkbench extends Observable {
  /** The documents this device has opened in the preview workbench, keyed by bot. */
  readonly documents = new Map<string, PreviewDocument[]>()
  /** Which document each conversation's preview workbench shows. */
  readonly active = new Map<string, string | null>()
  /** What each of a conversation's panel preview tabs shows: its document, or nothing yet (a new tab picking a file). */
  readonly tabs = new Map<string, Map<PreviewTabId, PreviewDocument | null>>()
  /** The right workbench's open mode, kept across view switches just like the documents. */
  readonly modes = new Map<string, WorkbenchMode | null>()
  /** The preview tabs mounted in each bot's panes, separate from the shared, persisted panel layout. */
  readonly panelOverlays = new Map<string, PreviewPaneOverlay[]>()
  /** Document workspace roles per bot (`draft` unique active draft vs `reference` read-only sources). */
  readonly roles = new Map<string, Map<string, DocumentRole>>()

  private rolesFor(botId: string): Map<string, DocumentRole> {
    let map = this.roles.get(botId)
    if (!map) {
      map = loadPersistedRoles(botId)
      this.roles.set(botId, map)
    }
    return map
  }

  documentRole(botId: string, documentId: string): DocumentRole | null {
    if (isTemplateDocumentId(botId, documentId)) return 'template'
    return this.rolesFor(botId).get(documentId) ?? null
  }

  activeDraftId(botId: string): string | null {
    for (const [id, role] of this.rolesFor(botId)) {
      if (role === 'draft') return id
    }
    return null
  }

  activeDraftDocument(botId: string): PreviewDocument | null {
    const id = this.activeDraftId(botId)
    if (!id) return null
    const inDocs = this.documentsFor(botId).find((doc) => doc.id === id)
    if (inDocs) return inDocs
    for (const doc of this.tabsFor(botId).values()) {
      if (doc?.id === id) return doc
    }
    return null
  }

  referenceIds(botId: string): string[] {
    const out: string[] = []
    for (const [id, role] of this.rolesFor(botId)) {
      if (role === 'reference') out.push(id)
    }
    return out
  }

  templateIds(botId: string): string[] {
    const out: string[] = []
    for (const [id, role] of this.rolesFor(botId)) {
      if (role === 'template') out.push(id)
    }
    return out
  }

  /** Assigns `draft` (enforcing single active draft per bot), `reference`, `template`, or clears the role. */
  setDocumentRole(botId: string, documentId: string, role: DocumentRole | null): void {
    if (isTemplateDocumentId(botId, documentId) && role !== 'template') return
    const map = this.rolesFor(botId)
    const prev = map.get(documentId) ?? null
    if (prev === role) return
    if (role === 'draft') {
      for (const [otherId, otherRole] of [...map.entries()]) {
        if (otherId !== documentId && otherRole === 'draft') {
          map.delete(otherId)
        }
      }
    }
    if (role === null) map.delete(documentId)
    else map.set(documentId, role)
    savePersistedRoles(botId, map)
    this.changed()
  }

  /** Reconciles workspace document roles authoritatively against the Host's role table while keeping `templates/` locked. */
  hydrateHostRoles(botId: string, hostRoles: Record<string, DocumentRole>): void {
    const map = this.rolesFor(botId)
    const workspacePrefix = `workspace:${botId}:`
    const authoritative = new Map<string, DocumentRole>()
    for (const [relPath, role] of Object.entries(hostRoles)) {
      if (role !== 'draft' && role !== 'reference' && role !== 'template') continue
      const docId = workspaceDocumentId(botId, relPath)
      const effectiveRole: DocumentRole = isTemplateWorkspacePath(relPath) ? 'template' : role
      if (effectiveRole === 'draft') {
        for (const [otherId, otherRole] of [...authoritative.entries()]) {
          if (otherId !== docId && otherRole === 'draft') authoritative.delete(otherId)
        }
      }
      authoritative.set(docId, effectiveRole)
    }

    const hostHasDraft = [...authoritative.values()].includes('draft')
    let changed = false
    for (const [id, existingRole] of [...map.entries()]) {
      if (!id.startsWith(workspacePrefix)) {
        if (hostHasDraft && existingRole === 'draft') {
          map.delete(id)
          changed = true
        }
        continue
      }
      if (isTemplateDocumentId(botId, id)) {
        if (existingRole !== 'template') {
          map.set(id, 'template')
          changed = true
        }
        continue
      }
      const nextRole = authoritative.get(id)
      if (nextRole === undefined) {
        map.delete(id)
        changed = true
      } else if (nextRole !== existingRole) {
        map.set(id, nextRole)
        changed = true
      }
    }
    for (const [id, role] of authoritative) {
      if (map.get(id) !== role) {
        map.set(id, role)
        changed = true
      }
    }
    if (changed) {
      savePersistedRoles(botId, map)
      this.changed()
    }
  }

  /** The bot's effective panel: the shared layout with this bot's preview tabs and shown-preview overrides applied. */
  layout(botId: string, base: PanelLayout): PanelLayout {
    const overlay = this.overlayFor(botId, base.length)
    const panes = base.map((pane, at) => {
      const own = overlay[at] ?? { tabs: [] }
      const tabs = [...pane.tabs, ...own.tabs.filter((tab) => !pane.tabs.includes(tab))]
      const shown = own.shown === undefined ? pane.shown : own.shown
      return { tabs, shown: shown && tabs.includes(shown) ? shown : null }
    })
    const last = panes[panes.length - 1]
    if (!last) return panes
    for (const own of overlay.slice(base.length)) {
      for (const tab of own.tabs) if (!last.tabs.includes(tab)) last.tabs.push(tab)
      if (own.shown && last.tabs.includes(own.shown)) last.shown = own.shown
    }
    return panes
  }

  /** Saves an effective layout back as session-only preview state, with `base` as the shared layout it overlays. */
  applyEffectiveLayout(botId: string, base: PanelLayout, effective: PanelLayout): void {
    const overlay = this.overlayFor(botId, effective.length)
    const next = effective.map((pane, at): PreviewPaneOverlay => {
      const shown = pane.shown
      return {
        tabs: pane.tabs.filter((tab): tab is PreviewTabId => isPreviewTab(tab)),
        shown: shown && isPreviewTab(shown) ? shown as PreviewTabId : (shown === null && base[at]?.shown !== null ? null : undefined),
      }
    })
    if (JSON.stringify(next) === JSON.stringify(overlay)) return
    this.panelOverlays.set(botId, next)
    this.changed()
  }

  /** Opens a new empty preview tab in this bot's pane `at` and shows it. */
  openPreviewTab(botId: string, base: PanelLayout, at = 0): PreviewTabId {
    const tab = newPreviewTab()
    this.openTab(botId, tab)
    this.showPreviewTab(botId, base, tab, at)
    return tab
  }

  /** Shows an existing preview tab in this bot's pane `at` (or where it already is). */
  showPreviewTab(botId: string, base: PanelLayout, tab: PreviewTabId, at?: number): void {
    const effective = showView(this.layout(botId, base), tab, at)
    this.applyEffectiveLayout(botId, base, effective)
  }

  /** Shows the shared view the base layout picked in pane `at`, clearing that pane's preview override. */
  showBaseTab(botId: string, at: number): void {
    const overlay = this.panelOverlays.get(botId)
    if (!overlay?.[at] || overlay[at].shown === undefined) return
    overlay[at] = { tabs: overlay[at].tabs }
    this.changed()
  }

  /** Shows this bot's pane `at` chooser, keeping its preview tabs mounted. */
  showPanelChooser(botId: string, at: number): void {
    const overlay = this.overlayFor(botId, at + 1)
    if (overlay[at]?.shown === null) return
    overlay[at] = { ...overlay[at], tabs: overlay[at]?.tabs ?? [], shown: null }
    this.changed()
  }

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

  /** Opens `document` as a tab of the preview workbench and shows it: an already open one is just re-shown, its focus updated. */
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

  /** What one panel preview tab shows, or null while it has no document (a new tab, picking a file). */
  documentOfTab(botId: string, tabId: string): PreviewDocument | null {
    return this.tabsFor(botId).get(tabId as PreviewTabId) ?? null
  }

  /** Where a file is already open among the conversation's panel tabs: the tab showing that exact file. */
  tabOfDocument(botId: string, id: string): PreviewTabId | null {
    for (const [tabId, document] of this.tabsFor(botId)) if (document?.id === id) return tabId
    return null
  }

  /** Shows `document` in panel tab `tabId`, with `focus` as its anchor. A file is in one panel tab at most: one
   * it was in before moves here, leaving that tab empty. */
  showInTab(botId: string, tabId: PreviewTabId, document: PreviewDocument, focus: PreviewFocus | null = document.focus ?? null): PreviewDocument {
    const tabs = this.tabsFor(botId)
    const other = this.tabOfDocument(botId, document.id)
    if (other && other !== tabId) tabs.set(other, null)
    const shown: PreviewDocument = { ...document, focus }
    tabs.set(tabId, shown)
    this.changed()
    return shown
  }

  /** Opens a new, empty panel preview tab, for the user to pick a file in. */
  openTab(botId: string, tabId: PreviewTabId): void {
    this.tabsFor(botId).set(tabId, null)
    this.changed()
  }

  /** Closes panel tab `tabId`: its document goes with it, and every other tab keeps its own. */
  closeTab(botId: string, tabId: string): void {
    const tabs = this.tabsFor(botId)
    if (!tabs.delete(tabId as PreviewTabId)) return
    this.changed()
  }

  private tabsFor(botId: string): Map<PreviewTabId, PreviewDocument | null> {
    let tabs = this.tabs.get(botId)
    if (!tabs) {
      tabs = new Map()
      this.tabs.set(botId, tabs)
    }
    return tabs
  }

  private overlayFor(botId: string, panes: number): PreviewPaneOverlay[] {
    const current = this.panelOverlays.get(botId) ?? []
    if (current.length >= panes) return current
    const next = [...current, ...Array.from({ length: panes - current.length }, (): PreviewPaneOverlay => ({ tabs: [] }))]
    this.panelOverlays.set(botId, next)
    return next
  }

}

/** The one workbench store for the whole window: views come and go, the documents stay. */
export const previewWorkbench = new PreviewWorkbench()

/** Re-renders a view when the workbench's documents change. */
export function usePreviewWorkbench(): PreviewWorkbench {
  return useModel(previewWorkbench)
}
