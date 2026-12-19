import type { Inline } from './markdown-inline.ts'

const URL_START = /https?:\/\//gi
/** Where an address ends: whitespace, `<`/`>`, and CJK punctuation and full-width forms (so `https://a.b/x，y` is
 * two pieces of text around the mark). CJK letters themselves stay in the address. */
const URL_STOP = /[\s<>\u3000-\u303f\uff00-\uffef]/
/** Punctuation that ends a sentence rather than an address: ASCII, then CJK and full-width marks. */
const TRAILING = new Set([
  '.', ',', ')', ';', ':', '!', '?', "'", '"', ']', '}',
  '。', '，', '．', '：', '；', '！', '？', '）', '】', '》', '」', '』', '’',
])
/** Closing bracket → its opening one: a closing bracket with its opening inside the address stays. */
const PAIRS: Record<string, string> = { ')': '(', ']': '[', '}': '{', '）': '（' }

/**
 * Turns each bare `http://` or `https://` address in plain text into a link (`kind: 'link'`). Only plain text comes
 * here: code spans, fenced code and the labels and addresses of Markdown links never reach it, so none of them is
 * linked twice. An address ends at whitespace or `<` and before a trailing sentence mark, which stays as text; a
 * bracket keeps its own closing one, so `https://en.wikipedia.org/wiki/A_(b)` stays whole while
 * `(https://example.com/a)` links `https://example.com/a`. An address right after `](` belongs to a Markdown link
 * that did not parse (a code span in its address), and is left as text with it.
 */
export function autolink(text: string): Inline[] {
  const out: Inline[] = []
  let cursor = 0
  let from = 0
  while (from < text.length) {
    URL_START.lastIndex = from
    const match = URL_START.exec(text)
    if (!match) break
    const start = match.index
    const after = start + match[0].length
    // `xhttps://…` is a word, not an address; `](https://…` is a Markdown link that did not parse.
    if ((start > 0 && /[A-Za-z0-9+._@-]/.test(text[start - 1]!)) || text.slice(start - 2, start) === '](') {
      from = after
      continue
    }
    let end = after
    while (end < text.length && !URL_STOP.test(text[end]!)) end += 1
    let url = text.slice(start, end)
    for (;;) {
      const last = url.at(-1) ?? ''
      if (!TRAILING.has(last)) break
      const open = PAIRS[last]
      if (open && count(url, open) >= count(url, last)) break
      url = url.slice(0, -1)
    }
    if (start > cursor) out.push(text.slice(cursor, start))
    out.push({ kind: 'link', url, children: [url] })
    cursor = start + url.length
    from = cursor
  }
  if (cursor < text.length) out.push(text.slice(cursor))
  return out
}

function count(text: string, char: string): number {
  let n = 0
  for (const each of text) if (each === char) n += 1
  return n
}
