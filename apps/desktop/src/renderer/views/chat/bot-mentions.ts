import type { Bot } from '../../../shared/models.ts'
import { mentionToken } from './mentions.ts'

export type BotMentionSegment =
  | { kind: 'text'; text: string }
  /** `at`: the text had `@` before the name, which the badge shows. */
  | { kind: 'mention'; label: string; at: boolean; bot: Bot }

interface Candidate {
  bot: Bot
  /** A name the bot goes by, lowercased. */
  lower: string
}

/** ASCII word characters: a name that ends (or starts) with one runs on into ASCII letters and digits. */
const ASCII_WORD = /[A-Za-z0-9_]/
/** A word character in any script. */
const WORD = /[\p{L}\p{N}_]/u
/** What may come before an `@name`: not a word character (an email's user, a path), a dot or a slash. */
const BEFORE_AT = /[\p{L}\p{N}_@.\/-]/u

/** A name this short, written without `@`, is a badge only between spaces or punctuation. */
const SHORT = 2

function candidatesOf(bots: readonly Bot[]): Candidate[] {
  const out: Candidate[] = []
  for (const bot of bots) {
    const name = bot.name.trim()
    if (bot.kind === 'group' || !name) continue
    // Two bots with one name are told apart by their handle: only `@handle` names them here.
    const shared = bots.some((other) => other.id !== bot.id && other.kind !== 'group' && other.name.trim().toLowerCase() === name.toLowerCase())
    const names = shared ? [] : [name]
    const token = mentionToken(bot, [...bots])
    if (token !== name && !/\s/.test(token) && !token.includes('@')) names.push(token)
    for (const each of names) out.push({ bot, lower: each.toLowerCase() })
  }
  return out.sort((a, b) => b.lower.length - a.lower.length)
}

/** The product itself is not one of the user's bots, even when a bot happens to carry its name. */
const PRODUCT_WORDS = new Set(['codync'])

function escape(value: string): string {
  return value.replaceAll(/[.*+?^${}()|[\]\\]/g, String.raw`\$&`)
}

/** Whether the word at `start` is part of a web address or a Markdown link's address. */
function inAddress(text: string, start: number): boolean {
  let from = start
  while (from > 0 && !/[\s<>]/.test(text[from - 1]!)) from -= 1
  const before = text.slice(from, start)
  return before.includes('://') || before.includes('](')
}

/**
 * Splits plain message text around the names of `bots`, each as one badge: a name written on its own, and `@name`.
 * A name inside a longer word is not one (`Engineer` in `Engineers`), and when one name begins another the longer
 * wins (`EngineerPro` before `Engineer`). What a reader would not read as a name is left as text: an email address,
 * a path, and an `@` in the middle of a word.
 */
export function splitInlineBotMentions(text: string, bots: readonly Bot[]): BotMentionSegment[] {
  const candidates = candidatesOf(bots)
  if (!text || candidates.length === 0) return [{ kind: 'text', text }]
  const lower = text.toLowerCase()
  const pattern = new RegExp(`(@?)(${candidates.map((c) => escape(c.lower)).join('|')})`, 'giu')

  const segments: BotMentionSegment[] = []
  let cursor = 0
  for (const match of lower.matchAll(pattern)) {
    const at = match[1] === '@'
    const nameStart = match.index + (at ? 1 : 0)
    const nameEnd = nameStart + match[2].length
    // The `@` is part of the mention; the character before it decides what comes before the name.
    const before = text[match.index - 1]
    const next = text[nameEnd]
    const first = match[2][0] ?? ''
    const last = match[2].at(-1) ?? ''
    // Inside a web address or a Markdown link's address, even where no slash borders it.
    if (inAddress(text, match.index)) continue
    // Before the name: an @, a path's slash, a file's dot, or the same ASCII word.
    if (before !== undefined) {
      if (at && BEFORE_AT.test(before)) continue
      if (before === '@' || before === '/' || before === '\\') continue
      if (before === '.' && ASCII_WORD.test(text[match.index - 2] ?? '')) continue
      if (ASCII_WORD.test(before) && ASCII_WORD.test(first)) continue
    }
    // After the name: an email's @, a path's slash, a file's dot, or the same ASCII word. A CJK name runs on into
    // CJK text with no space (`审计官已完成`), so only ASCII word characters continue an ASCII name.
    if (next !== undefined) {
      if (next === '@' || next === '/' || next === '\\') continue
      if (next === '.' && ASCII_WORD.test(last) && ASCII_WORD.test(text[nameEnd + 1] ?? '')) continue
      if (ASCII_WORD.test(next) && ASCII_WORD.test(last)) continue
    }
    // The product word in prose is not a bot mention; an explicit `@Codync` still is.
    if (!at && PRODUCT_WORDS.has(match[2].toLowerCase())) continue
    // A short name written without `@` is a badge only between spaces or punctuation, never glued to the words
    // around it: a CJK sentence has no spaces, where a short name would otherwise turn up inside ordinary words.
    if (!at && match[2].length <= SHORT && (WORD.test(before ?? ' ') || WORD.test(next ?? ' '))) continue
    if (nameStart < cursor) continue
    if (match.index > cursor) segments.push({ kind: 'text', text: text.slice(cursor, match.index) })
    const candidate = candidates.find((c) => c.lower === match[2].toLowerCase())
    if (!candidate) continue
    segments.push({ kind: 'mention', label: text.slice(nameStart, nameStart + match[2].length), at, bot: candidate.bot })
    cursor = nameStart + match[2].length
  }
  if (cursor === 0) return [{ kind: 'text', text }]
  if (cursor < text.length) segments.push({ kind: 'text', text: text.slice(cursor) })
  return segments
}
