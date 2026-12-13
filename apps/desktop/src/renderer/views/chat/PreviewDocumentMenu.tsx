import { useRef, useState } from 'react'
import { IconButton } from '../../components/Controls'
import { AnchoredMenu, type MenuItem } from '../../components/Menu'
import { useStore } from '../../store/context'
import { useTr } from '../../lib/use-language'
import { artifactPreviewTabIcon } from './workbench'
import { sanitizePreviewError } from './file-preview-snippet'
import { isUnknownMethodError } from './preview-panel'
import type { PreviewFile } from '@shared/preview'
import type { PaneView } from './PanelPane'
import type { PreviewDocument } from './preview-workbench'

/** The preview's existing + opens documents and permanent views in one native menu. */
export function PreviewDocumentMenu({ botId, documents, activeId, views, openDocument, activateDocument, openView }: {
  botId: string
  documents: readonly PreviewDocument[]
  activeId: string | null
  views: readonly PaneView[]
  openDocument: (path: string) => void
  activateDocument: (id: string) => void
  openView: (id: string) => void
}) {
  const store = useStore()
  const tr = useTr()
  const anchor = useRef<HTMLButtonElement>(null)
  const [open, setOpen] = useState(false)
  const [files, setFiles] = useState<PreviewFile[]>([])
  const [truncated, setTruncated] = useState(false)
  const [error, setError] = useState('')
  const [loading, setLoading] = useState(false)
  const request = useRef(0)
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
  const items = (): MenuItem[] => [
    ...documents.map((document) => ({
      title: document.path.split(/[\\/]/).at(-1) ?? document.path,
      detail: document.path.includes('/') || document.path.includes('\\') ? document.path : undefined,
      icon: artifactPreviewTabIcon(document.path),
      verbatim: true,
      selected: activeId === document.id,
      action: () => activateDocument(document.id),
    })),
    ...files.filter((file) => !documents.some((document) => document.source === 'workspace' && document.path === file.relativePath)).map((file) => ({
      title: file.name,
      detail: file.relativePath,
      icon: artifactPreviewTabIcon(file.name),
      verbatim: true,
      action: () => openDocument(file.relativePath),
    })),
    ...(!files.length && (error || !documents.length) ? [{
      title: loading ? tr('Loading…') : (error ? sanitizePreviewError(error) : tr('No previewable files in this workspace')),
      verbatim: true,
      disabled: true,
      action: () => {},
    }] : []),
    ...(truncated && files.length ? [{
      title: tr('Showing first {count} previewable files.').replace('{count}', String(files.length)),
      verbatim: true,
      disabled: true,
      action: () => {},
    }] : []),
    ...views.map((view, index) => ({
      title: view.label,
      icon: view.icon,
      verbatim: view.verbatim,
      divider: index === 0,
      action: () => openView(view.id),
    })),
  ]
  return (
    <>
      <IconButton title="Open a document or view" icon="plus" size={26} buttonRef={anchor} menuOpen={open} onClick={() => open ? setOpen(false) : show()} />
      <AnchoredMenu open={open} onClose={() => setOpen(false)} anchor={anchor} items={items} />
    </>
  )
}
