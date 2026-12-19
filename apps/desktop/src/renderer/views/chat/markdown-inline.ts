import { autolink } from './markdown-autolink.ts'

/** Private-use characters around a code span's index while the emphasis around it is read: no Markdown marker, and
 * not a word character. */
const CODE_OPEN = ''
const CODE_CLOSE = ''

const CODE_SLOT = new RegExp(`[${CODE_OPEN}${CODE_CLOSE}]`)

/** A piece of a Markdown line: plain text, a code span, or a styled run of pieces (`Markdown.tsx` draws them). */
export type Inline =
  | string
  | { kind: 'code'; text: string }
  | { kind: 'strong' | 'em' | 'strike'; children: Inline[] }
  | { kind: 'link'; url: string; children: Inline[] }

/** Inline Markdown: `code`, **bold**, *italic*, ~~strike~~, [links](url). Code spans come first (nothing inside them is
 * styled), each held as one placeholder while the emphasis around it is read, so `**`.env` keys**` is bold with its
 * code inside: read apart, the two `**` never pair up and show as they are. */
export function parseInline(text: string): Inline[] {
  const codes: string[] = []
  const held = text.replace(/`([^`\n]+)`/g, (_, code: string) => `${CODE_OPEN}${codes.push(code) - 1}${CODE_CLOSE}`)
  return emphasis(held, codes)
}

/** Whether a `**` shows as it is right beside a code span (`markdown_marker_shown`): what bold opening or closing on a
 * code span left before 2.58.3 (`**`.env` keys**`). */
export function boldMarkerBesideCode(pieces: Inline[]): boolean {
  return pieces.some((p, i) => {
    if (typeof p === 'string') return false
    if (p.kind !== 'code') return boldMarkerBesideCode(p.children)
    const before = pieces[i - 1]
    const after = pieces[i + 1]
    return (typeof before === 'string' && before.endsWith('**')) || (typeof after === 'string' && after.startsWith('**'))
  })
}

/** The text of `pieces` as plain text, the way a reader would copy it. */
export function plain(pieces: Inline[]): string {
  return pieces.map((p) => (typeof p === 'string' ? p : p.kind === 'code' ? p.text : plain(p.children))).join('')
}

/** Plain text with its code spans put back. */
function withCode(text: string, codes: string[]): Inline[] {
  return text
    .split(CODE_SLOT)
    .map((part, i): Inline => (i % 2 ? { kind: 'code', text: codes[Number(part)] ?? '' } : part))
    .filter((part) => part !== '')
}

/** Plain text with its code spans put back, and each bare web address in it a link. */
function withLinks(text: string, codes: string[]): Inline[] {
  return withCode(text, codes).flatMap((part) => (typeof part === 'string' ? autolink(part) : [part]))
}

/** Links (a code span in the address leaves the link text), **bold** / __bold__ (a bold run may hold a single `*`
 * or nested italic, and its closing `**` must not be the first two of a `***`), ~~strike~~, *italic* (no space just
 * inside its stars, so `*.js and *.ts` stay as they are), _italic_ between words. */
const pattern = /\[([^\]]+)\]\(([^)\s\uE000\uE001]+)\)|\*\*(.+?)\*\*(?!\*)|__(.+?)__(?!_)|~~(.+?)~~|\*(?!\s)([^*\n]+)(?<!\s)\*|(?<![\w])_([^_\n]+)_(?![\w])/s
/** `links`: bare web addresses in the text become links too (a link's own label keeps its address as text). */
function emphasis(text: string, codes: string[], links = true): Inline[] {
  const out: Inline[] = []
  let rest = text
  while (rest) {
    const m = pattern.exec(rest)
    if (!m) {
      out.push(...(links ? withLinks(rest, codes) : withCode(rest, codes)))
      break
    }
    if (m.index > 0) out.push(...(links ? withLinks(rest.slice(0, m.index), codes) : withCode(rest.slice(0, m.index), codes)))
    if (m[1] !== undefined) out.push({ kind: 'link', url: m[2]!, children: emphasis(m[1], codes, false) })
    else if (m[3] !== undefined || m[4] !== undefined) out.push({ kind: 'strong', children: emphasis(m[3] ?? m[4]!, codes, links) })
    else if (m[5] !== undefined) out.push({ kind: 'strike', children: emphasis(m[5], codes, links) })
    else out.push({ kind: 'em', children: emphasis(m[6] ?? m[7]!, codes, links) })
    rest = rest.slice(m.index + m[0].length)
  }
  return out
}
