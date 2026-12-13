import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import type { VisualDiagramCard } from '../../../shared/visuals.ts'
import { visualAnnotationDraft } from './visual-annotation-draft.ts'

test('visual annotation draft uses a safe supported anchor and no raw markup', () => {
  const card: VisualDiagramCard = {
    version: 1,
    type: 'diagram',
    title: 'Flow',
    note: 'Diagram note',
    nodes: [{ id: 'a', label: 'A' }],
    edges: [],
  }
  const note = visualAnnotationDraft(card, 'bot-1')

  assert.match(note.fileId, /^[A-Za-z0-9._:/-]{1,256}$/)
  assert.equal(note.relativePath, note.fileId)
  assert.equal(note.fileName, 'Flow')
  assert.deepEqual(note.anchor, {
    visual: 'diagram',
    target: 'card',
    label: 'Flow',
    excerpt: 'Diagram note',
  })
  assert.equal(note.body, '')
  assert.doesNotMatch(JSON.stringify(note), /<svg|dangerouslySetInnerHTML|html/)

  const trickyCard: VisualDiagramCard = {
    version: 1,
    type: 'diagram',
    title: `v1..v2-${'图'.repeat(280)}`,
    nodes: [{ id: 'a', label: 'A' }],
    edges: [],
  }
  const tricky = visualAnnotationDraft(trickyCard, 'bot-1')
  assert.match(tricky.fileId, /^[A-Za-z0-9._:/-]{1,256}$/)
  assert.equal(tricky.fileId.includes('..'), false)
  assert.equal(tricky.relativePath.includes('..'), false)
  assert.ok([...tricky.fileName].length <= 256)
})

test('visual cards expose annotate through the existing chat stage', () => {
  const visual = readFileSync(new URL('./VisualCard.tsx', import.meta.url), 'utf8')
  const rows = readFileSync(new URL('./ChatRows.tsx', import.meta.url), 'utf8')
  const chat = readFileSync(new URL('./ChatView.tsx', import.meta.url), 'utf8')

  assert.match(visual, /onAnnotate\?: \(\) => void/)
  assert.match(visual, /tr\('Annotate'\)/)
  assert.match(rows, /onAnnotate=\{onAnnotateVisual \? \(\) => onAnnotateVisual\(card\) : undefined\}/)
  assert.match(chat, /addPendingReviewNotes\(botId, \[visualAnnotationDraft\(card, botId\)\]\)/)
})
