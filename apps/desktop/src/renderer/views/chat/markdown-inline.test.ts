import assert from 'node:assert/strict'
import { test } from 'node:test'
import { inline, plain } from './markdown-inline.ts'

const s = (inner: string[]) => ({ kind: 'strong', inner: inner.map((text) => ({ kind: 'text', text })) })
const code = (text: string) => ({ kind: 'code', text })

test('bold holds a code span and text on both sides of it', () => {
  assert.deepEqual(inline('**`code` 文本**'), [{ kind: 'strong', inner: [code('code'), { kind: 'text', text: ' 文本' }] }])
  assert.deepEqual(inline('**前缀 `code` 后缀**'), [{ kind: 'strong', inner: [{ kind: 'text', text: '前缀 ' }, code('code'), { kind: 'text', text: ' 后缀' }] }])
})

test('bold after CJK text, with punctuation inside the run', () => {
  assert.deepEqual(inline('中文**加粗（含标点）**：文本'), [
    { kind: 'text', text: '中文' },
    s(['加粗（含标点）']),
    { kind: 'text', text: '：文本' },
  ])
})

test('a bold run may hold a single star', () => {
  assert.deepEqual(inline('**含单个 * 星号**'), [s(['含单个 * 星号'])])
  assert.deepEqual(inline('**a * b** and **c**'), [s(['a * b']), { kind: 'text', text: ' and ' }, s(['c'])])
})

test('nothing inside a code span is styled', () => {
  assert.deepEqual(inline('`**not bold**`'), [code('**not bold**')])
  assert.deepEqual(inline('see `x **y** z` then **real**'), [
    { kind: 'text', text: 'see ' },
    code('x **y** z'),
    { kind: 'text', text: ' then ' },
    s(['real']),
  ])
})

test('an unclosed bold run stays text', () => {
  assert.deepEqual(inline('**abc'), [{ kind: 'text', text: '**abc' }])
  assert.deepEqual(inline('a **b c'), [{ kind: 'text', text: 'a **b c' }])
  assert.equal(plain(inline('a **b c')), 'a **b c')
})

test('italic, strike and links still work, and nest in bold', () => {
  assert.deepEqual(inline('*it*'), [{ kind: 'em', inner: [{ kind: 'text', text: 'it' }] }])
  assert.deepEqual(inline('~~gone~~'), [{ kind: 'strike', inner: [{ kind: 'text', text: 'gone' }] }])
  assert.deepEqual(inline('[Codync](https://www.codync.dev)'), [{ kind: 'link', url: 'https://www.codync.dev', inner: [{ kind: 'text', text: 'Codync' }] }])
  assert.deepEqual(inline('**bold *and italic***'), [
    { kind: 'strong', inner: [{ kind: 'text', text: 'bold ' }, { kind: 'em', inner: [{ kind: 'text', text: 'and italic' }] }] },
  ])
})
