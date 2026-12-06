import type { Entry } from '../../../shared/models.ts'
import type { BubbleVisualCard } from '../../../shared/visuals.ts'
import { resolveEntryVisuals } from './visual-cards.ts'
import { collectGalleryItems, type GalleryItem } from './gallery-items.ts'

/** Pure view of a chat's media and files, in the collector's input shape. */
export function collectComposerGallery(entries: readonly Entry[], botId: string): GalleryItem[] {
  const visuals: Array<{ id: string; title?: string; kind?: string; html?: string; botId: string; entryId: string; createdAt: number }> = []
  for (const entry of entries) {
    const resolved = resolveEntryVisuals(entry)
    for (const card of resolved.cards) {
      visuals.push({
        id: cardVisualId(entry.id, card),
        title: card.title,
        kind: 'html',
        botId,
        entryId: entry.id,
        createdAt: entry.createdAt,
      })
    }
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

function cardVisualId(entryId: string, card: BubbleVisualCard): string {
  return `${entryId}:${card.type}:${card.title}`
}
