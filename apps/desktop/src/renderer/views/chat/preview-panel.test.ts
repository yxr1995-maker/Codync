import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { AttachmentPreviewTarget, PreviewContent } from '@shared/preview'
import { attachmentKeyOf, shownPreview, shownSheet } from './preview-panel.ts'

const target = (uploadId: string, name: string, entryId?: string): AttachmentPreviewTarget => ({
  botId: 'b1',
  uploadId,
  name,
  ...(entryId ? { shared: { entryId, size: 10, sha256: 'a'.repeat(64) } } : {}),
})
const documentOf = (content: string): PreviewContent => ({ relativePath: 'a.md', kind: 'document', content })

test('an attachment never shows the workspace document that was open behind it', () => {
  const attachment = target('u1', 'lease.pdf')
  const workspace = documentOf('# workspace notes')
  assert.equal(shownPreview(attachment, attachmentKeyOf(attachment), null, workspace), null)
})

test('a read of the previous attachment is not drawn under the next one', () => {
  const first = target('u1', 'lease.pdf')
  const second = target('u2', 'contract.docx')
  const stored = { key: attachmentKeyOf(first), content: documentOf('first body') }
  assert.equal(shownPreview(second, attachmentKeyOf(second), stored, null), null)
  assert.equal(shownPreview(first, attachmentKeyOf(first), stored, null)?.kind, 'document')
})

test('the attachment owns the body once its own read lands', () => {
  const attachment = target('u1', 'lease.pdf')
  const stored = { key: attachmentKeyOf(attachment), content: documentOf('lease body') }
  assert.deepEqual(shownPreview(attachment, attachmentKeyOf(attachment), stored, documentOf('workspace')), stored.content)
})

test('without an attachment the workspace document is what the pane shows', () => {
  const workspace = documentOf('workspace')
  assert.equal(shownPreview(null, '', null, workspace), workspace)
  assert.equal(shownPreview(null, '', { key: '', content: documentOf('stale') }, workspace), workspace)
})

test('files shared in different messages of one bot get different keys', () => {
  assert.notEqual(attachmentKeyOf(target('f1', 'a.xls', 'e1')), attachmentKeyOf(target('f1', 'a.xls', 'e2')))
  assert.equal(attachmentKeyOf(target('f1', 'a.xls', 'e1')), attachmentKeyOf(target('f1', 'a.xls', 'e1')))
})

test('a sheet tab left over from a bigger workbook falls back to the first sheet', () => {
  const sheets = [
    { name: 'One', rows: [['a']], totalRows: 1, totalColumns: 1 },
    { name: 'Two', rows: [['b']], totalRows: 1, totalColumns: 1 },
  ]
  assert.equal(shownSheet(sheets, 1)?.name, 'Two')
  assert.equal(shownSheet(sheets.slice(0, 1), 1)?.name, 'One')
  assert.equal(shownSheet([], 0), undefined)
})
