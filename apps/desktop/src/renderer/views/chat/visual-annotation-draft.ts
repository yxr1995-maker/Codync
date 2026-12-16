import type { PreviewAnnotation } from '../../../shared/preview-annotations.ts'
import type { BubbleVisualCard } from '../../../shared/visuals.ts'
import { sanitizeAnnotationFileName, visualCardFileId, visualCardWholeAnchor } from './visual-preview-adapter.ts'

/** A structured review note for a visual card. No raw SVG or HTML is stored. */
export function visualAnnotationDraft(card: BubbleVisualCard, botId: string): PreviewAnnotation {
  const fileId = visualCardFileId(botId, card)
  return {
    id: `visual-${crypto.randomUUID()}`,
    fileId,
    fileName: sanitizeAnnotationFileName(card.title, fileId),
    relativePath: fileId,
    anchor: visualCardWholeAnchor(card),
    body: '',
  }
}
