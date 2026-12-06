import type { PreviewDocument } from './preview-workbench.ts'

/** One persistent preview tab's horizontal-bar label: the chosen file's name, or Preview before one is picked. */
export function previewTabView(tabId: string, document: PreviewDocument | null, tr: (text: string) => string) {
  const path = document?.path
  return {
    id: tabId,
    label: path ? (path.split(/[/\\]/).at(-1) ?? path) : tr('Preview'),
    title: document?.attachment ? document.path : path,
    icon: 'doc.richtext',
    verbatim: !!path,
  }
}
