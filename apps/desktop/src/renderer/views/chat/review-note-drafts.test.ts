import assert from 'node:assert/strict'
import { test } from 'node:test'
import { parsePreviewAnchor } from '../../../shared/preview-annotations.ts'
import {
  addPendingReviewNotes,
  clearPendingReviewNotes,
  pendingReviewNotes,
  removePendingReviewNote,
  subscribePendingReviewNotes,
  type PendingReviewNote,
} from './review-note-drafts.ts'

const PNG_B64 = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x01]).toString('base64')
const shot = (name: string, dataBase64: string) => ({
  mimeType: 'image/png' as const,
  name,
  dataBase64,
})

const note = (id: string, body: string, screenshotPng?: ReturnType<typeof shot>) => ({
  id,
  fileId: 'notes.pdf',
  fileName: 'notes.pdf',
  relativePath: 'notes.pdf',
  body,
  anchor: { page: 3, excerpt: body, selectionRectsPt: [{ x: 10, y: 20, width: 30, height: 40 }] },
  ...(screenshotPng ? { screenshotPng } : {}),
})

const byId = (botId: string, id: string) => pendingReviewNotes(botId).find((item) => item.id === id)

test('pending review notes keep their snapshots stable and stage notes in order', () => {
  const botId = 'b-staging'
  const first = note('n1', 'first change', shot('first.png', PNG_B64))
  const second = note('n2', 'second change')
  addPendingReviewNotes(botId, [first, second])

  const pending = pendingReviewNotes(botId)
  assert.equal(pending, pendingReviewNotes(botId), 'useSyncExternalStore needs a stable snapshot')
  assert.deepEqual(pending.map((item) => item.id), ['n1', 'n2'])
  assert.match(pending[0]!.markdown, /^1\. \[批注 1\].*first change/)
  assert.match(pending[1]!.markdown, /^2\. \[批注 2\].*second change/)
  assert.equal(pending[0]!.attachments[0]?.name, 'first.png')
  assert.deepEqual(pending[1]!.attachments, [])
  assert.deepEqual(parsePreviewAnchor(pending[0]!.markdown.match(/codync-preview:[^\s)]+/)?.[0] ?? ''), {
    relativePath: 'notes.pdf',
    page: 3,
    selectionRectsPt: [{ x: 10, y: 20, width: 30, height: 40 }],
  })
  clearPendingReviewNotes(botId)
})

test('removing one pending note drops its screenshot and renumbers the rest', () => {
  const botId = 'b-removal'
  const first = note('n1', 'first change', shot('first.png', PNG_B64))
  const second = note('n2', 'second change', shot('second.png', PNG_B64))
  addPendingReviewNotes(botId, [first, second])
  const seen: PendingReviewNote[][] = []
  const unsubscribe = subscribePendingReviewNotes(botId, () => seen.push([...pendingReviewNotes(botId)]))

  removePendingReviewNote(botId, 'n1')
  const pending = pendingReviewNotes(botId)
  assert.deepEqual(pending.map((item) => item.id), ['n2'])
  assert.equal(byId(botId, 'n1'), undefined)
  assert.equal(pending[0]!.attachments[0]?.name, 'second.png')
  assert.match(pending[0]!.markdown, /^1\. \[批注 1\].*second change/)
  assert.equal(seen.length, 1)
  unsubscribe()

  clearPendingReviewNotes(botId)
  assert.deepEqual(pendingReviewNotes(botId), [])
  assert.equal(pendingReviewNotes(botId), pendingReviewNotes(botId))
})
