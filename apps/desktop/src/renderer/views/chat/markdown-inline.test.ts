import { test } from 'node:test'
import assert from 'node:assert/strict'
import { boldMarkerBesideCode, parseInline, plain } from './markdown-inline.ts'

const s = (children: (string | { kind: 'code'; text: string })[]) => ({ kind: 'strong' as const, children })
const code = (text: string) => ({ kind: 'code' as const, text })

test('bold that opens or closes on a code span is bold, with the code inside', () => {
  assert.deepEqual(parseInline('**`.env` 裡的 key 逐一判斷**'), [
    { kind: 'strong', children: [code('.env'), ' 裡的 key 逐一判斷'] },
  ])
  assert.deepEqual(parseInline('see **keys in `.env`** now'), [
    'see ',
    { kind: 'strong', children: ['keys in ', code('.env')] },
    ' now',
  ])
  assert.deepEqual(parseInline('**`code` 文本**'), [s([code('code'), ' 文本'])])
  assert.deepEqual(parseInline('**前缀 `code` 后缀**'), [s(['前缀 ', code('code'), ' 后缀'])])
})

test('bold after CJK text, with punctuation inside the run', () => {
  assert.deepEqual(parseInline('中文**加粗（含标点）**：文本'), [
    '中文',
    s(['加粗（含标点）']),
    '：文本',
  ])
})

test('a bold run may hold a single star', () => {
  assert.deepEqual(parseInline('**含单个 * 星号**'), [s(['含单个 * 星号'])])
  assert.deepEqual(parseInline('**a * b** and **c**'), [s(['a * b']), ' and ', s(['c'])])
})

test('nothing inside a code span is styled', () => {
  assert.deepEqual(parseInline('`**not bold**`'), [code('**not bold**')])
  assert.deepEqual(parseInline('run `a **b** c` then *go*'), [
    'run ',
    code('a **b** c'),
    ' then ',
    { kind: 'em', children: ['go'] },
  ])
  assert.deepEqual(parseInline('see `x **y** z` then **real**'), [
    'see ',
    code('x **y** z'),
    ' then ',
    s(['real']),
  ])
})

test('an unclosed bold run stays text', () => {
  assert.deepEqual(parseInline('**abc'), ['**abc'])
  assert.deepEqual(parseInline('a **b c'), ['a **b c'])
  assert.equal(plain(parseInline('a **b c')), 'a **b c')
})

test('links, strike, italic and plain text read as before, and italic nests in bold', () => {
  assert.deepEqual(parseInline('*it*'), [{ kind: 'em', children: ['it'] }])
  assert.deepEqual(parseInline('~~gone~~'), [{ kind: 'strike', children: ['gone'] }])
  assert.deepEqual(parseInline('[Codync](https://www.codync.dev)'), [
    { kind: 'link', url: 'https://www.codync.dev', children: ['Codync'] },
  ])
  assert.deepEqual(parseInline('**bold *and italic***'), [
    { kind: 'strong', children: ['bold ', { kind: 'em', children: ['and italic'] }] },
  ])
  assert.deepEqual(parseInline('[the `docs`](https://x.dev) ~~old~~'), [
    { kind: 'link', url: 'https://x.dev', children: ['the ', code('docs')] },
    ' ',
    { kind: 'strike', children: ['old'] },
  ])
  assert.deepEqual(parseInline('snake_case stays'), ['snake_case stays'])
  // Globs on either side of a code span are no emphasis.
  assert.deepEqual(parseInline('*.js and `x` and *.ts'), ['*.js and ', code('x'), ' and *.ts'])
  assert.deepEqual(parseInline('a lone ` backtick'), ['a lone ` backtick'])
})

test('a `**` left beside a code span is noticed, other `**` are not', () => {
  assert.equal(boldMarkerBesideCode(parseInline('**`.env` 裡的 key 逐一判斷**')), false)
  assert.equal(boldMarkerBesideCode(parseInline('run `a ** b`')), false)
  assert.equal(boldMarkerBesideCode(parseInline('a ** b')), false)
  assert.equal(boldMarkerBesideCode(['**', code('.env'), ' keys**']), true)
})

test('a code span in a link address leaves it text', () => {
  assert.deepEqual(parseInline('[x](https://a.dev/`b`)'), ['[x](https://a.dev/', code('b'), ')'])
})
