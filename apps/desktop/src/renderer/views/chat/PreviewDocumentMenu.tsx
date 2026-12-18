import { useMemo, useRef, useState } from 'react'
import type { Entry } from '@shared/models'
import { canOpenAttachmentPreview } from '@shared/plugin-slots'
import { IconButton } from '../../components/Controls'
import { AnchoredMenu, type MenuItem } from '../../components/Menu'
import { useStore } from '../../store/context'
import { useTr } from '../../lib/use-language'
import type { PreviewFile } from '@shared/preview'
import type { PaneView } from './PanelPane'
import type { GalleryItem } from './gallery-items'
import { sanitizePreviewError } from './file-preview-snippet'
import { isUnknownMethodError } from './preview-panel'
import { buildPreviewDocumentMenuItems, collectPreviewGalleryItems } from './preview-document-menu'
import { usePreviewWorkbench, type PreviewDocument } from './preview-workbench'

/** The preview's existing + opens documents, workspace files, chat gallery items, and permanent views in one native menu. */
export function PreviewDocumentMenu({
  botId,
  documents,
  activeId,
  views,
  entries,
  openDocument,
  activateDocument,
  openView,
  onOpenGalleryItem,
}: {
  botId: string
  documents: readonly PreviewDocument[]
  activeId: string | null
  views: readonly PaneView[]
  entries?: readonly Entry[]
  openDocument: (path: string) => void
  activateDocument: (id: string) => void
  openView: (id: string) => void
  onOpenGalleryItem?: (item: GalleryItem) => void
}) {
  const store = useStore()
  const tr = useTr()
  const workbench = usePreviewWorkbench()
  const anchor = useRef<HTMLButtonElement>(null)
  const [open, setOpen] = useState(false)
  const [files, setFiles] = useState<PreviewFile[]>([])
  const [truncated, setTruncated] = useState(false)
  const [error, setError] = useState('')
  const [loading, setLoading] = useState(false)
  const request = useRef(0)

  const chatEntries = entries ?? store.allEntries(botId)
  const gallerySignature = chatEntries.map((entry) => `${entry.id}:${entry.updatedAt ?? entry.createdAt}`).join('|')
  const galleryItems = useMemo(
    () =>
      collectPreviewGalleryItems(chatEntries, botId, (fileName) =>
        canOpenAttachmentPreview({ plugins: store.plugins, computerId: store.computer.id, fileName }),
      ),
    [botId, chatEntries, gallerySignature, store.computer.id, store.plugins],
  )

  const show = () => {
    setOpen(true)
    setLoading(true)
    setError('')
    setTruncated(false)
    const nonce = ++request.current
    void store.ready().then((client) => client.previewFiles(botId)).then((result) => {
      if (nonce !== request.current) return
      setFiles(result.files)
      setTruncated(Boolean(result.truncated))
    }).catch((reason: unknown) => {
      if (nonce !== request.current) return
      setFiles([])
      setTruncated(false)
      if (!isUnknownMethodError(reason)) setError(String(reason))
    }).finally(() => {
      if (nonce === request.current) setLoading(false)
    })
  }

  const items = (): MenuItem[] => {
    const built = buildPreviewDocumentMenuItems({
      documents,
      activeId,
      files,
      galleryItems,
      views,
      loading,
      error: error ? sanitizePreviewError(error) : '',
      truncated,
      getRole: (id) => workbench.documentRole(botId, id),
      activateDocument,
      openDocument,
      openGalleryItem: onOpenGalleryItem,
      openView,
    })
    return built.map((item) => {
      if (item.title === 'Showing first {count} previewable files.' && item.detail) {
        return {
          ...item,
          title: tr('Showing first {count} previewable files.').replace('{count}', item.detail),
          detail: undefined,
          verbatim: true,
        }
      }
      return item
    })
  }

  return (
    <>
      <IconButton title="Open a document or view" icon="plus" size={26} buttonRef={anchor} menuOpen={open} onClick={() => open ? setOpen(false) : show()} />
      <AnchoredMenu open={open} onClose={() => setOpen(false)} anchor={anchor} items={items} />
    </>
  )
}
