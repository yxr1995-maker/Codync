import type { PreviewDocument } from './preview-workbench.ts'
import type { PaneView } from './PanelPane.tsx'
import { artifactPreviewTabIcon } from './workbench.ts'

/** One persistent preview tab's horizontal-bar label: the chosen file's name, or the numbered `Preview` view before one
 * is picked (its icon and verbatim label already come from `multiTabViews`). */
export function previewTabView(view: PaneView, document: PreviewDocument | null): PaneView {
  if (document?.source === 'visual') {
    const title = document.visual?.card.title ?? document.path
    return {
      ...view,
      label: title,
      title,
      icon: 'chart.bar',
      verbatim: true,
    }
  }
  const path = document?.path
  if (!path) return view
  return {
    ...view,
    label: path.split(/[/\\]/).at(-1) ?? path,
    title: document?.attachment ? document.path : path,
    icon: document?.attachment ? artifactPreviewTabIcon(path) : 'doc.richtext',
    verbatim: true,
  }
}
