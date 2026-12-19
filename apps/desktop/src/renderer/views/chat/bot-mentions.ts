import type { Bot } from '../../../shared/models.ts'
import { parseRemoteAddress } from '../../lib/remote-members.ts'
import { mentionToken } from './mentions.ts'

export type BotMentionSegment =
  | { kind: 'text'; text: string }
  | { kind: 'mention'; label: string; bot: Bot }

interface Candidate {
  bot: Bot
  /** A name the bot goes by, lowercased. */
  lower: string
}

/** ASCII word characters: a name that ends (or starts) with one runs on into ASCII letters and digits. */
const ASCII_WORD = /[A-Za-z0-9_]/
/** What may come before an `@name`: not a word character (an email's user, a path), a dot or a slash. */
const BEFORE_AT = /[\p{L}\p{N}_@.\/-]/u

function candidatesOf(bots: readonly Bot[]): Candidate[] {
  const out: Candidate[] = []
  for (const bot of bots) {
    const name = bot.name.trim()
    if (bot.kind === 'group' || !name) continue
    const duplicate = bots.some((other) => other.id !== bot.id && other.kind !== 'group' && other.name.trim().toLowerCase() === name.toLowerCase())
    const names: string[] = duplicate ? [] : [name]
    // A bot on another computer is also named by its address, `name@computer`.
    const remote = parseRemoteAddress(bot.id)
    if (remote) names.push(`${name}@${remote.computer}${remote.network ? `.${remote.network}` : ''}`)
    const token = mentionToken(bot, [...bots])
    if (token !== name && !/\s/.test(token) && !token.includes('@')) names.push(token)
    for (const each of names) out.push({ bot, lower: each.toLowerCase() })
  }
  return out.sort((a, b) => b.lower.length - a.lower.length)
}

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
 * Splits plain message text around the `@name` of `bots`, each as one badge: a name is one only written with `@`,
 * so a bot's name in ordinary prose (`派给 工程执行官`, `Codync 自己的设计语言`) stays text. When one name
 * begins another the longer wins (`EngineerPro` before `Engineer`). What a reader would not read as a name is left
 * as text: an email address, a path, a web address, and an `@` in the middle of a word.
 */
export function splitInlineBotMentions(text: string, bots: readonly Bot[]): BotMentionSegment[] {
  const candidates = candidatesOf(bots)
  if (!text || candidates.length === 0) return [{ kind: 'text', text }]
  const lower = text.toLowerCase()
  const pattern = new RegExp(`@(${candidates.map((c) => escape(c.lower)).join('|')})`, 'giu')

  const segments: BotMentionSegment[] = []
  let cursor = 0
  for (const match of lower.matchAll(pattern)) {
    const nameStart = match.index + 1
    const nameEnd = nameStart + match[1].length
    // The character before the `@` and the one after the name decide what the word is part of.
    const before = text[match.index - 1]
    const next = text[nameEnd]
    const last = match[1].at(-1) ?? ''
    // Inside a web address or a Markdown link's address, even where no slash borders it.
    if (inAddress(text, match.index)) continue
    // Before the `@`: an email's user, a path's slash, a file's dot, or the same word.
    if (before !== undefined) {
      if (BEFORE_AT.test(before)) continue
      if (before === '/' || before === '\\') continue
      if (before === '.' && ASCII_WORD.test(text[match.index - 2] ?? '')) continue
    }
    // After the name: an email's @, a path's slash, a file's dot, or the same ASCII word. A CJK name runs on into
    // CJK text with no space (`@审计官已完成`), so only ASCII word characters continue an ASCII name.
    if (next !== undefined) {
      if (next === '@' || next === '/' || next === '\\') continue
      if (next === '.' && ASCII_WORD.test(last) && ASCII_WORD.test(text[nameEnd + 1] ?? '')) continue
      if (ASCII_WORD.test(next) && ASCII_WORD.test(last)) continue
    }
    if (nameStart < cursor) continue
    if (match.index > cursor) segments.push({ kind: 'text', text: text.slice(cursor, match.index) })
    const candidate = candidates.find((c) => c.lower === match[1].toLowerCase())
    if (!candidate) continue
    segments.push({ kind: 'mention', label: text.slice(nameStart, nameEnd), bot: candidate.bot })
    cursor = nameEnd
  }
  if (cursor === 0) return [{ kind: 'text', text }]
  if (cursor < text.length) segments.push({ kind: 'text', text: text.slice(cursor) })
  return segments
}
