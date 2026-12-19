import type { Entry } from '../../../shared/models.ts'
import { isPreviewableName, type PreviewFile } from '../../../shared/preview.ts'
import type { MenuItem } from '../../components/Menu.tsx'
import { attachmentPreviewKind } from './attachment-preview.ts'
import { collectComposerGallery } from './composer-gallery.ts'
import type { GalleryItem } from './gallery-items.ts'
import type { PaneView } from './PanelPane.tsx'
import { sanitizePreviewError } from './file-preview-snippet.ts'
import type { DocumentRole, PreviewDocument } from './preview-workbench.ts'
import { artifactPreviewTabIcon } from './workbench.ts'

/** Filters a chat's unified gallery items to items that can open directly in the preview workbench. */
export function collectPreviewGalleryItems(
  entries: readonly Entry[],
  botId: string,
  canOpenAttachment?: (fileName: string) => boolean,
): GalleryItem[] {
  return collectComposerGallery(entries, botId).filter((item) => {
    if (item.source === 'visual') return true
    if (item.source === 'verifiedFile') return Boolean(item.relativePath)
    if (item.source === 'attachment' || item.source === 'sharedFile') {
      return isPreviewableName(item.name) || attachmentPreviewKind(item.name) === 'image' || Boolean(canOpenAttachment?.(item.name))
    }
    return false
  })
}

export function galleryItemIcon(item: GalleryItem): string {
  if (item.source === 'visual') return 'chart.bar'
  switch (item.kind) {
    case 'image':
      return 'photo'
    case 'sheet':
      return 'tablecells'
    case 'html':
      return 'globe'
    case 'pdf':
      return 'doc.richtext'
    case 'chart':
      return 'chart.bar'
    default:
      return 'doc.text'
  }
}

export function galleryItemDetail(item: GalleryItem): string {
  if (item.source === 'verifiedFile' && item.relativePath) {
    const parts = [item.relativePath]
    if (typeof item.line === 'number' && item.line > 0) return `${item.relativePath}:${item.line}`
    if (typeof item.page === 'number' && item.page > 0) parts.push(`p.${item.page}`)
    if (item.sheet) parts.push(item.sheet)
    return parts.join(' · ')
  }
  if (item.source === 'visual') return 'Visual card'
  if (item.kind === 'image') return 'Image'
  if (item.source === 'sharedFile') return 'Shared file'
  return 'Attachment'
}

export function isGalleryItemAlreadyListed(
  item: GalleryItem,
  documents: readonly PreviewDocument[],
  files: readonly PreviewFile[],
): boolean {
  if (item.source === 'verifiedFile' && item.relativePath) {
    if (documents.some((doc) => doc.source === 'workspace' && doc.path === item.relativePath)) return true
    if (files.some((file) => file.relativePath === item.relativePath)) return true
    return false
  }
  if (item.source === 'attachment') {
    return documents.some(
      (doc) => doc.source === 'attachment' && !doc.attachment?.shared && doc.attachment?.uploadId === item.uploadId,
    )
  }
  if (item.source === 'sharedFile') {
    return documents.some(
      (doc) =>
        doc.source === 'attachment' &&
        Boolean(doc.attachment?.shared) &&
        ((Boolean(item.sha256) && doc.attachment?.shared?.sha256 === item.sha256) ||
          doc.attachment?.uploadId === item.uploadId),
    )
  }
  if (item.source === 'visual') {
    return documents.some((doc) => {
      if (doc.source !== 'visual' || !doc.visual) return false
      if (doc.visual.entryId !== item.entryId) return false
      if (item.visualIndex !== undefined) return doc.visual.index === item.visualIndex
      return doc.visual.card.title === item.name
    })
  }
  return false
}

function previewDocumentTitle(document: PreviewDocument): string {
  if (document.source === 'visual') return document.visual?.card.title ?? document.path
  return document.path.split(/[\\/]/).at(-1) ?? document.path
}

function previewDocumentDetail(document: PreviewDocument, role?: DocumentRole | null): string | undefined {
  const roleTag = role === 'draft' ? 'Active Draft' : role === 'reference' ? 'Reference' : undefined
  const base = document.source === 'visual'
    ? 'Visual card'
    : document.source === 'attachment'
      ? (document.attachment?.shared ? 'Shared file' : 'Attachment')
      : (document.path.includes('/') || document.path.includes('\\') ? document.path : undefined)
  if (roleTag && base) return `${roleTag} · ${base}`
  return roleTag ?? base
}

function previewDocumentIcon(document: PreviewDocument): string {
  if (document.source === 'visual') return 'chart.bar'
  return artifactPreviewTabIcon(document.path)
}

export function buildPreviewDocumentMenuItems(params: {
  documents: readonly PreviewDocument[]
  activeId: string | null
  files: readonly PreviewFile[]
  galleryItems: readonly GalleryItem[]
  views: readonly PaneView[]
  loading: boolean
  error: string
  truncated: boolean
  getRole?: (id: string) => DocumentRole | null
  activateDocument: (id: string) => void
  openDocument: (path: string) => void
  openGalleryItem?: (item: GalleryItem) => void
  openView: (id: string) => void
}): MenuItem[] {
  const {
    documents,
    activeId,
    files,
    galleryItems,
    views,
    loading,
    error,
    truncated,
    getRole,
    activateDocument,
    openDocument,
    openGalleryItem,
    openView,
  } = params

  const openItems: MenuItem[] = documents.map((document, index) => ({
    title: previewDocumentTitle(document),
    detail: previewDocumentDetail(document, getRole?.(document.id)),
    icon: previewDocumentIcon(document),
    verbatim: true,
    ...(index === 0 ? { heading: 'Open documents' } : {}),
    selected: activeId === document.id,
    action: () => activateDocument(document.id),
  }))

  // Conversation files come first: the chat gallery is not hidden by a workspace file of the same path.
  const shownGallery = openGalleryItem
    ? galleryItems.filter((item) => !isGalleryItemAlreadyListed(item, documents, []))
    : []

  const galleryMenuItems: MenuItem[] = openGalleryItem
    ? shownGallery.map((item, index) => ({
        title: item.name,
        detail: galleryItemDetail(item),
        icon: galleryItemIcon(item),
        verbatim: true,
        ...(index === 0 ? { heading: 'Chat gallery', divider: openItems.length > 0 } : {}),
        action: () => openGalleryItem(item),
      }))
    : []

  const galleryPaths = new Set(
    shownGallery
      .filter((item) => item.source === 'verifiedFile' && item.relativePath)
      .map((item) => item.relativePath),
  )
  const dedupedWorkspace = files.filter(
    (file) =>
      !documents.some((document) => document.source === 'workspace' && document.path === file.relativePath) &&
      !galleryPaths.has(file.relativePath),
  )

  const workspaceFileItems: MenuItem[] = dedupedWorkspace.map((file) => ({
    title: file.name,
    detail: file.relativePath,
    icon: artifactPreviewTabIcon(file.name),
    verbatim: true,
    action: () => openDocument(file.relativePath),
  }))
  if (truncated && files.length) {
    workspaceFileItems.push({
      title: 'Showing first {count} previewable files.',
      detail: `${files.length}`,
      disabled: true,
      action: () => {},
    })
  }

  const workspaceItems: MenuItem[] = []
  if (dedupedWorkspace.length > 0) {
    workspaceItems.push({
      title: 'Workspace files',
      detail: `${dedupedWorkspace.length}`,
      icon: 'folder',
      divider: openItems.length > 0 || galleryMenuItems.length > 0,
      submenu: workspaceFileItems,
    })
  } else if (!files.length && error) {
    workspaceItems.push({
      title: sanitizePreviewError(error),
      verbatim: true,
      disabled: true,
      divider: openItems.length > 0 || galleryMenuItems.length > 0,
      action: () => {},
    })
  } else if (!files.length && !documents.length && !galleryMenuItems.length) {
    workspaceItems.push({
      title: loading ? 'Loading…' : 'No previewable files in this workspace',
      disabled: true,
      action: () => {},
    })
  } else if (!files.length && truncated) {
    workspaceItems.push({
      title: 'Showing first {count} previewable files.',
      detail: '0',
      disabled: true,
      action: () => {},
    })
  }

  const hasPreceding = openItems.length > 0 || galleryMenuItems.length > 0 || workspaceItems.length > 0
  const viewItems: MenuItem[] = views.map((view, index) => ({
    title: view.label,
    icon: view.icon,
    verbatim: view.verbatim,
    divider: index === 0 && hasPreceding,
    action: () => openView(view.id),
  }))

  return [...openItems, ...galleryMenuItems, ...workspaceItems, ...viewItems]
}
