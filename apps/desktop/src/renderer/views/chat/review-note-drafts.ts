import { useSyncExternalStore } from 'react'
import { annotationLocation, annotationMarkdown, type PreviewAnnotation, type PreviewAnnotationScreenshot } from '../../../shared/preview-annotations.ts'

/**
 * Review notes waiting in a chat's composer. The draft text holds only the user's own words: these notes are chips
 * above the field until the user sends, which expands them into full preview links in the message. Screenshots are
 * memory-only, like the file attachments queued for the same composer.
 *
 * `anchor` is kept so a chip can be re-rendered with the right index after another chip is removed.
 */
export interface PendingReviewNote {
  id: string
  note: PreviewAnnotation
  location: string
  markdown: string
  attachments: readonly PreviewAnnotationScreenshot[]
}

const byBot = new Map<string, PendingReviewNote[]>()
const snapshots = new Map<string, readonly PendingReviewNote[]>()
const listeners = new Map<string, Set<() => void>>()

function listenersOf(botId: string): Set<() => void> {
  const set = listeners.get(botId) ?? new Set()
  listeners.set(botId, set)
  return set
}

function emit(botId: string) {
  snapshots.delete(botId)
  for (const listener of [...listenersOf(botId)]) listener()
}

export function pendingReviewNotes(botId: string): readonly PendingReviewNote[] {
  const cached = snapshots.get(botId)
  if (cached) return cached
  const snapshot = byBot.get(botId) ?? EMPTY
  snapshots.set(botId, snapshot)
  return snapshot
}

export function subscribePendingReviewNotes(botId: string, listener: () => void): () => void {
  const set = listenersOf(botId)
  set.add(listener)
  return () => { set.delete(listener) }
}

function build(notes: readonly PreviewAnnotation[]): PendingReviewNote[] {
  return notes.map((note, index) => ({
    id: note.id,
    note: {
      ...note,
      ...(note.screenshotPng ? { screenshotPng: note.screenshotPng as PreviewAnnotationScreenshot } : {}),
    },
    location: annotationLocation(note),
    markdown: annotationMarkdown(note, index),
    attachments: note.screenshotPng ? [note.screenshotPng as PreviewAnnotationScreenshot] : [],
  }))
}

export function addPendingReviewNotes(botId: string, notes: readonly PreviewAnnotation[]): void {
  if (!notes.length) return
  byBot.set(botId, build([...pendingReviewNotes(botId).map((pending) => pending.note), ...notes]))
  emit(botId)
}

/** Removes one chip without changing the typed draft or the other chips. */
export function removePendingReviewNote(botId: string, id: string): void {
  const current = pendingReviewNotes(botId)
  const next = current.filter((pending) => pending.id !== id)
  if (next.length === current.length) return
  if (next.length) byBot.set(botId, build(next.map((pending) => pending.note)))
  else byBot.delete(botId)
  emit(botId)
}

export function clearPendingReviewNotes(botId: string): void {
  if (!byBot.delete(botId)) return
  emit(botId)
}

export function usePendingReviewNotes(botId: string): readonly PendingReviewNote[] {
  return useSyncExternalStore(
    (listener) => subscribePendingReviewNotes(botId, listener),
    () => pendingReviewNotes(botId),
    () => EMPTY,
  )
}

const EMPTY: readonly PendingReviewNote[] = []
