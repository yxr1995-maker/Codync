import type { PreviewDocument } from './preview-workbench.ts'
import type { PaneView } from './PanelPane.tsx'

/** One persistent preview tab's horizontal-bar label: the chosen file's name, or the numbered `Preview` view before one
 * is picked (its icon and verbatim label already come from `multiTabViews`). */
export function previewTabView(view: PaneView, document: PreviewDocument | null): PaneView {
  const path = document?.path
  if (!path) return view
  return {
    ...view,
    label: path.split(/[/\\]/).at(-1) ?? path,
    title: document?.attachment ? document.path : path,
    icon: 'doc.richtext',
    verbatim: true,
  }
}
