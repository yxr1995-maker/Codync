import { test } from 'node:test'
import assert from 'node:assert/strict'
import { parseInline } from './markdown-inline.ts'

const link = (url: string, children: (string | { kind: 'code'; text: string })[] = [url]) => ({ kind: 'link' as const, url, children })
const code = (text: string) => ({ kind: 'code' as const, text })

test('a bare web address becomes a link', () => {
  assert.deepEqual(parseInline('See https://example.com/docs for more'), ['See ', link('https://example.com/docs'), ' for more'])
  assert.deepEqual(parseInline('https://example.com'), [link('https://example.com')])
})

test('a bare address keeps Chinese and full-width punctuation out of the link', () => {
  assert.deepEqual(parseInline('详见https://example.com/文档。'), ['详见', link('https://example.com/文档'), '。'])
  assert.deepEqual(parseInline('https://example.com/a，https://example.com/b）'), [link('https://example.com/a'), '，', link('https://example.com/b'), '）'])
  assert.deepEqual(parseInline('（https://example.com/x）'), ['（', link('https://example.com/x'), '）'])
})

test('brackets that belong to an address stay in it, and ones that merely follow it do not', () => {
  assert.deepEqual(parseInline('https://en.wikipedia.org/wiki/A_(b)'), [link('https://en.wikipedia.org/wiki/A_(b)')])
  assert.deepEqual(parseInline('https://example.com/a).'), [link('https://example.com/a'), ').'])
})

test('code spans, Markdown links and other schemes are left as they are', () => {
  assert.deepEqual(parseInline('run `curl https://example.com/x` now'), ['run ', code('curl https://example.com/x'), ' now'])
  assert.deepEqual(parseInline('[the docs](https://example.com)'), [link('https://example.com', ['the docs'])])
  assert.deepEqual(parseInline('[https://example.com/a](https://example.com/b)'), [link('https://example.com/b', ['https://example.com/a'])])
  assert.deepEqual(parseInline('use ftp://example.com/file'), ['use ftp://example.com/file'])
  assert.deepEqual(parseInline('see xhttps://example.com'), ['see xhttps://example.com'])
})

test('a bare address inside bold or italic text is still a link', () => {
  assert.deepEqual(parseInline('**read https://example.com/a now**'), [
    { kind: 'strong', children: ['read ', link('https://example.com/a'), ' now'] },
  ])
})
