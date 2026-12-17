import type { Bot } from '../../../shared/models.ts'
import { mentionToken } from './mentions.ts'

export type BotMentionSegment =
  | { kind: 'text'; text: string }
  | { kind: 'mention'; label: string; bot: Bot }

interface Candidate {
  bot: Bot
  tokenLower: string
}

const TOKEN_BOUNDARY_AFTER = /^($|[\s,.!?;:)\]}>'"，。！？、；：）】》」』])/

function canStartAt(text: string, atIndex: number): boolean {
  if (atIndex === 0) return true
  const prev = text[atIndex - 1]!
  return /[\s(\[{'"，。！？、（【《「『]/.test(prev)
}

/**
 * Splits plain message text around explicit `@Bot` / `@Handle` mentions matching `bots`
 * so inline mentions can render with a compact bot icon + colored label while keeping
 * emails, file paths and unmatched handles as plain text.
 */
export function splitInlineBotMentions(text: string, bots: readonly Bot[]): BotMentionSegment[] {
  if (!text || !text.includes('@') || bots.length === 0) {
    return [{ kind: 'text', text }]
  }
  const seen = new Set<string>()
  const candidates: Candidate[] = []
  for (const bot of bots) {
    if (bot.kind === 'group') continue
    const tokens = new Set<string>([mentionToken(bot, [...bots]), bot.name.trim()])
    for (const token of tokens) {
      if (!token || /\s/.test(token)) continue
      const key = `${bot.id}:${token.toLowerCase()}`
      if (seen.has(key)) continue
      seen.add(key)
      candidates.push({ bot, tokenLower: token.toLowerCase() })
    }
  }
  if (candidates.length === 0) return [{ kind: 'text', text }]
  candidates.sort((a, b) => b.tokenLower.length - a.tokenLower.length)

  const lower = text.toLowerCase()
  const segments: BotMentionSegment[] = []
  let cursor = 0
  let i = 0

  while (i < text.length) {
    const at = text.indexOf('@', i)
    if (at < 0) break
    if (!canStartAt(text, at)) {
      i = at + 1
      continue
    }
    const restLower = lower.slice(at + 1)
    const restRaw = text.slice(at + 1)
    const hit = candidates.find(
      (c) => restLower.startsWith(c.tokenLower) && TOKEN_BOUNDARY_AFTER.test(restRaw.slice(c.tokenLower.length)),
    )
    if (!hit) {
      i = at + 1
      continue
    }
    if (at > cursor) {
      segments.push({ kind: 'text', text: text.slice(cursor, at) })
    }
    const matchEnd = at + 1 + hit.tokenLower.length
    segments.push({ kind: 'mention', label: text.slice(at + 1, matchEnd), bot: hit.bot })
    cursor = matchEnd
    i = matchEnd
  }

  if (cursor === 0) return [{ kind: 'text', text }]
  if (cursor < text.length) segments.push({ kind: 'text', text: text.slice(cursor) })
  return segments
}
