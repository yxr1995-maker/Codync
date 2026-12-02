import assert from 'node:assert/strict'
import { test } from 'node:test'
import { addAnnotation, anchorHref, draftWithAnnotations, parsePreviewAnchor } from './preview-annotations.ts'

const lineNote = {
  id: 'a1',
  fileId: '发布复盘.md',
  fileName: '发布复盘.md',
  relativePath: '发布复盘.md',
  anchor: { line: 12, excerpt: '二、下周动作' },
  body: '补上具体数字。',
} as const

test('a batch of annotations enters the composer without sending anything', () => {
  const draft = draftWithAnnotations('先记下来', [lineNote])
  assert.match(draft, /^\s*先记下来/)
  assert.match(draft, /发布复盘\.md/)
  assert.match(draft, /第 12 行/)
  assert.match(draft, /补上具体数字/)
  assert.deepEqual(addAnnotation([], lineNote), [lineNote])
})

test('line, cell and page anchors round-trip from a chat message into a file location', () => {
  const cell = {
    ...lineNote,
    id: 'a2',
    anchor: { sheet: '渠道数据', row: 3, column: 4, header: '成交', value: '214' },
  }
  const page = { ...lineNote, id: 'a3', anchor: { page: 2, excerpt: '预算审批' } }
  for (const annotation of [lineNote, cell, page]) {
    assert.deepEqual(parsePreviewAnchor(anchorHref(annotation)), {
      relativePath: annotation.relativePath,
      ...(annotation === lineNote ? { line: 12 } : {}),
      ...(annotation === cell ? { sheet: '渠道数据', row: 3, column: 4 } : {}),
      ...(annotation === page ? { page: 2 } : {}),
    })
  }
  assert.equal(parsePreviewAnchor('https://example.com'), null)
})

test('a cell note keeps its sheet, header and original value in the chat draft', () => {
  const cell = {
    ...lineNote,
    anchor: { sheet: '渠道数据', row: 3, column: 4, header: '成交', value: '214' },
  }
  const draft = draftWithAnnotations('', [cell])
  assert.match(draft, /渠道数据!3 行 4 列/)
  assert.match(draft, /表头 成交，原值 214/)
  assert.match(draft, /codync-preview:/)
})
