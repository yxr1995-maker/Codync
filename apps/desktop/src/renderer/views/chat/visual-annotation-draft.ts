import type { PreviewAnnotation } from '../../../shared/preview-annotations.ts'
import type { BubbleVisualCard } from '../../../shared/visuals.ts'
import { canonicalAnnotationFileId } from './drag-out.ts'

/** A structured review note for a visual card. No raw SVG or HTML is stored. */
export function visualAnnotationDraft(card: BubbleVisualCard, botId: string): PreviewAnnotation {
  const fileId = canonicalAnnotationFileId(`${botId}:${card.type}:${card.title}`)
  return {
    id: `visual-${crypto.randomUUID()}`,
    fileId,
    fileName: card.title,
    relativePath: fileId,
    anchor: { line: 1, excerpt: visualExcerpt(card) },
    body: '',
  }
}

function visualExcerpt(card: BubbleVisualCard): string {
  if (card.type === 'compare') return card.verdict ?? card.note ?? card.title
  if (card.type === 'diagram') return card.note ?? `${card.nodes.length} nodes`
  if (card.type === 'metrics') return card.note ?? card.title
  return card.question ?? card.note ?? card.title
}
