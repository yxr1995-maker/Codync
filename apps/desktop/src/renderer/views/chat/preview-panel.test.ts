import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { AttachmentPreviewTarget, PreviewContent } from '@shared/preview'
import type { Entry } from '@shared/models'
import { parsePreviewAnchor } from '../../../shared/preview-annotations.ts'
import { attachmentPreviewKind } from './attachment-preview.ts'
import { attachmentKeyOf, chatPreviewTargets, emptyPreviewBodyState, findChatPreviewAttachment, initialPreviewFilesLoading, isUnknownMethodError, previewLinks, shownPreview, shownSheet } from './preview-panel.ts'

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

const entryOf = (kind: string, id: string, data: Entry['data']): Entry =>
  ({ id, seq: 1, botId: 'b1', rev: 1, kind, turn: 1, data, createdAt: 0, updatedAt: 0 })

test('an older host or an unbound bot answers unknown method / no bound workspace, and falls back to the chat list', () => {
  assert.equal(isUnknownMethodError(new Error('unknown method')), true)
  assert.equal(isUnknownMethodError(new Error("bot 'Codync' has no bound project workspace")), true)
  assert.equal(isUnknownMethodError(new Error('bot `main` has no bound project workspace')), true)
  assert.equal(isUnknownMethodError({ status: 404, message: 'unknown method' }), true)
  assert.equal(isUnknownMethodError({ status: 404, message: 'file not found' }), false)
  assert.equal(isUnknownMethodError(new Error('timeout after 60s')), false)
  assert.equal(isUnknownMethodError({ status: 500 }), false)
  assert.equal(isUnknownMethodError(new Error('file not found')), false)
})

test('only a deliberate preview link is a button, and a bracketed one ends at its bracket', () => {
  assert.deepEqual(previewLinks('合同见 租吾顶合同.pdf 和 notes.md'), [])
  assert.deepEqual(previewLinks('[codync-preview:notes.md] 见上'), [{ target: 'codync-preview:notes.md', label: 'notes.md' }])
  assert.deepEqual(previewLinks('codync-preview:a%20b.md?line=3 codync-preview:a%20b.md?line=3'), [
    { target: 'codync-preview:a%20b.md?line=3', label: 'a b.md' },
  ])
})

test('a malformed preview link is shown literally instead of crashing the chat', () => {
  assert.deepEqual(previewLinks('见 codync-preview:%E7%A7... 。'), [
    { target: 'codync-preview:%E7%A7...', label: '%E7%A7...' },
  ])
})

test('the chat list is every file the chat can open, newest first, one row per name, sharing each file is asked from', () => {
  const entries = [
    entryOf('user', 'u1', { attachments: [{ id: 'a1', name: 'lease.pdf', size: 4 }, { id: 'a2', name: 'photo.png', size: 9 }] }),
    entryOf('agent', 'g1', { files: [{ id: 'f1', name: 'contract.docx', size: 7, sha256: 'ab' }] }),
    entryOf('agent', 'g2', { files: [{ id: 'f2', name: 'table.xls', size: 3, sha256: 'cd' }] }),
    entryOf('agent', 'g3', { files: [{ id: 'f3', name: 'contract.docx', size: 8, sha256: 'ef' }] }),
    entryOf('notice', 'n1', {}),
  ]
  assert.deepEqual(chatPreviewTargets(entries, 'b1'), [
    { botId: 'b1', uploadId: 'f3', name: 'contract.docx', shared: { entryId: 'g3', size: 8, sha256: 'ef' } },
    { botId: 'b1', uploadId: 'f2', name: 'table.xls', shared: { entryId: 'g2', size: 3, sha256: 'cd' } },
    { botId: 'b1', uploadId: 'a1', name: 'lease.pdf' },
  ])
})

test('image annotation links route back to user image attachments and shared image files without hijacking workspace paths', () => {
  const entries = [
    entryOf('user', 'u1', { attachments: [{ id: 'a1', name: 'lease.pdf', size: 4 }, { id: 'a2', name: 'photo.png', size: 9 }] }),
    entryOf('agent', 'g1', { files: [{ id: 'f1', name: 'chart.webp', size: 12, sha256: '11' }] }),
  ]

  const withImages = chatPreviewTargets(entries, 'b1', { includeImages: true })
  assert.deepEqual(withImages.map((item) => item.name), ['chart.webp', 'photo.png', 'lease.pdf'])

  const parsedUserImage = parsePreviewAnchor('codync-preview:photo.png?visual=image&target=image')
  assert.ok(parsedUserImage)
  const hitUserImage = findChatPreviewAttachment(entries, 'b1', parsedUserImage.relativePath)
  assert.deepEqual(hitUserImage, { botId: 'b1', uploadId: 'a2', name: 'photo.png' })
  assert.equal(attachmentPreviewKind(hitUserImage.name), 'image')

  const parsedSharedImage = parsePreviewAnchor('codync-preview:chart.webp?visual=image&target=image')
  assert.ok(parsedSharedImage)
  const hitSharedImage = findChatPreviewAttachment(entries, 'b1', parsedSharedImage.relativePath)
  assert.deepEqual(hitSharedImage, { botId: 'b1', uploadId: 'f1', name: 'chart.webp', shared: { entryId: 'g1', size: 12, sha256: '11' } })
  assert.equal(attachmentPreviewKind(hitSharedImage.name), 'image')

  const nestedWorkspaceImage = parsePreviewAnchor('codync-preview:docs/photo.png?visual=image&target=image')
  assert.ok(nestedWorkspaceImage)
  assert.equal(findChatPreviewAttachment(entries, 'b1', nestedWorkspaceImage.relativePath), undefined)
})

test('emptyPreviewBodyState suppresses empty workspace copy whenever an error is shown', () => {
  assert.equal(emptyPreviewBodyState({
    hasTarget: false,
    hasFile: false,
    error: 'too many preview files',
    loading: false,
    canPickFile: true,
    fileCount: 0,
  }), 'none')
  assert.equal(emptyPreviewBodyState({
    hasTarget: false,
    hasFile: false,
    error: '',
    loading: false,
    canPickFile: true,
    fileCount: 3,
  }), 'picker')
  assert.equal(emptyPreviewBodyState({
    hasTarget: false,
    hasFile: false,
    error: '',
    loading: true,
    canPickFile: true,
    fileCount: 0,
  }), 'loading')
  assert.equal(emptyPreviewBodyState({
    hasTarget: false,
    hasFile: false,
    error: '',
    loading: false,
    canPickFile: true,
    fileCount: 0,
  }), 'empty')
  assert.equal(emptyPreviewBodyState({
    hasTarget: true,
    hasFile: false,
    error: '',
    loading: false,
    canPickFile: true,
    fileCount: 0,
  }), 'none')
  assert.equal(emptyPreviewBodyState({
    hasTarget: false,
    hasFile: true,
    error: '',
    loading: false,
    canPickFile: true,
    fileCount: 0,
  }), 'none')
})

test('initialPreviewFilesLoading starts true only when preview mounts without attachment or initialPath', () => {
  assert.equal(initialPreviewFilesLoading({ attachment: null, initialPath: null }), true)
  assert.equal(initialPreviewFilesLoading({ attachment: undefined, initialPath: undefined }), true)
  assert.equal(initialPreviewFilesLoading({ attachment: null, initialPath: '' }), true)
  assert.equal(initialPreviewFilesLoading({ attachment: null, initialPath: 'README.md' }), false)
  assert.equal(initialPreviewFilesLoading({ attachment: target('u1', 'lease.pdf'), initialPath: null }), false)
  assert.equal(initialPreviewFilesLoading({ attachment: target('u1', 'lease.pdf'), initialPath: 'README.md' }), false)
  assert.equal(emptyPreviewBodyState({
    hasTarget: false,
    hasFile: false,
    error: '',
    loading: initialPreviewFilesLoading({ attachment: null, initialPath: null }),
    canPickFile: true,
    fileCount: 0,
  }), 'loading')
})
