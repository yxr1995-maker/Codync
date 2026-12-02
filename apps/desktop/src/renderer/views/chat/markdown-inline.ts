// Inline Markdown as a tree of tokens: `code` (tinted), **bold**, *italic*, ~~strike~~, [links](url).
// Pure data, no React, so a unit test can check the shapes; Markdown.tsx draws them.

export type Inline =
  | { kind: 'text'; text: string }
  | { kind: 'code'; text: string }
  | { kind: 'strong'; inner: Inline[] }
  | { kind: 'em'; inner: Inline[] }
  | { kind: 'strike'; inner: Inline[] }
  | { kind: 'link'; url: string; inner: Inline[] }

// One pass of the inline rules, tried in this order at each position:
//   link | code | bold (** or __) | strike | italic
// Code spans come before every emphasis rule, so nothing inside them is styled (`**not bold**` in a code span
// stays literal). A bold run holds anything up to its closing `**` — a single `*`, and the start of an italic
// run inside it — and the closing `**` must not be the first two of a `***`, so `**bold *x***` closes after the
// italic. Its inside is parsed again, so `**`code` text**` renders the code span. An unclosed `**abc` matches
// nothing and stays text.
const pattern = /\[([^\]]+)\]\(([^)\s]+)\)|(`[^`\n]+`)|\*\*(.+?)\*\*(?!\*)|__(.+?)__(?!_)|~~(.+?)~~|\*([^*\n]+)\*|(?<![\w])_([^_\n]+)_(?![\w])/s

/** `text` as a tree of tokens. */
export function inline(text: string): Inline[] {
  const out: Inline[] = []
  let rest = text
  while (rest) {
    const m = pattern.exec(rest)
    if (!m) {
      out.push({ kind: 'text', text: rest })
      break
    }
    if (m.index > 0) out.push({ kind: 'text', text: rest.slice(0, m.index) })
    if (m[1] !== undefined) out.push({ kind: 'link', url: m[2]!, inner: inline(m[1]) })
    else if (m[3] !== undefined) out.push({ kind: 'code', text: m[3].slice(1, -1) })
    else if (m[4] !== undefined || m[5] !== undefined) out.push({ kind: 'strong', inner: inline(m[4] ?? m[5]!) })
    else if (m[6] !== undefined) out.push({ kind: 'strike', inner: inline(m[6]) })
    else out.push({ kind: 'em', inner: inline(m[7] ?? m[8]!) })
    rest = rest.slice(m.index + m[0].length)
  }
  return out
}

/** The text of `tokens` as plain text, the way a reader would copy it. */
export function plain(tokens: Inline[]): string {
  return tokens.map((t) => (t.kind === 'text' || t.kind === 'code' ? t.text : plain(t.inner))).join('')
}
