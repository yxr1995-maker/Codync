import assert from 'node:assert/strict'
import { test } from 'node:test'
import { parseDelimited } from './preview.ts'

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
