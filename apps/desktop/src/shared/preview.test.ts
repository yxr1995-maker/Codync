import assert from 'node:assert/strict'
import { test } from 'node:test'
import { isPreviewableName, parseDelimited } from './preview.ts'

test('chat attachments that can be previewed are recognized by extension', () => {
  for (const name of ['report.PDF', 'notes.md', 'notes.markdown', 'log.txt', 'data.csv', 'data.tsv', 'book.xlsx', 'old.xls']) {
    assert.equal(isPreviewableName(name), true, name)
  }
  for (const name of ['photo.png', 'archive.zip', 'song.mp3', 'notes']) {
    assert.equal(isPreviewableName(name), false, name)
  }
})

test('CSV keeps quoted commas, doubled quotes and CRLF without adding blank rows', () => {
  assert.deepEqual(
    parseDelimited('渠道,说明\r\n图文,"收藏率,最高"\r\n短视频,"他说""好"""\r\n', ','),
    [
      ['渠道', '说明'],
      ['图文', '收藏率,最高'],
      ['短视频', '他说"好"'],
    ],
  )
})

test('TSV uses tabs and keeps an empty cell between separators', () => {
  assert.deepEqual(parseDelimited('a\tb\n1\t\n', '\t'), [['a', 'b'], ['1', '']])
})
