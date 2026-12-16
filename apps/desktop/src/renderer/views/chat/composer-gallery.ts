import type { Entry } from '../../../shared/models.ts'
import type { BubbleVisualCard } from '../../../shared/visuals.ts'
import { resolveEntryVisuals } from './visual-cards.ts'
import { collectGalleryItems, type GalleryItem } from './gallery-items.ts'

/** Pure view of a chat's media and files, in the collector's input shape. */
export function collectComposerGallery(entries: readonly Entry[], botId: string): GalleryItem[] {
  const visuals: Array<{
    id: string
    title?: string
    kind?: string
    html?: string
    botId: string
    entryId: string
    createdAt: number
    visualIndex: number
    visualType: BubbleVisualCard['type']
  }> = []
  for (const entry of entries) {
    const resolved = resolveEntryVisuals(entry)
    resolved.cards.forEach((card, index) => {
      visuals.push({
        id: cardVisualId(entry.id, index, card),
        title: card.title,
        kind: 'chart',
        botId,
        entryId: entry.id,
        createdAt: entry.createdAt,
        visualIndex: index,
        visualType: card.type,
      })
    })
  }
  return collectGalleryItems({
    botId,
    verifiedFiles: entries.flatMap((entry) => (entry.data.verifiedFiles ?? []).map((file) => ({
      ...file,
      botId,
      entryId: entry.id,
      createdAt: entry.createdAt,
    }))),
    attachments: entries.flatMap((entry) => entry.kind === 'user' ? (entry.data.attachments ?? []).map((file) => ({
      id: file.id,
      name: file.name,
      size: file.size,
      botId,
      entryId: entry.id,
      createdAt: entry.createdAt,
    })) : []),
    files: entries.flatMap((entry) => entry.kind === 'agent' ? (entry.data.files ?? []).map((file) => ({
      id: file.id,
      name: file.name,
      size: file.size,
      sha256: file.sha256,
      botId,
      entryId: entry.id,
      createdAt: entry.createdAt,
    })) : []),
    visuals,
    order: 'desc',
  })
}

function cardVisualId(entryId: string, index: number, card: BubbleVisualCard): string {
  return `${entryId}:${index}:${card.type}:${card.title}`
}
