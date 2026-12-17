import type { CSSProperties } from 'react'
import type { Bot, Entry } from '../../shared/models.ts'
import { avatarColor } from '../../shared/avatar-colors.ts'

export type BotColorSource = Pick<Bot, 'avatarColor'> | string | null | undefined

const NEUTRAL_DARK_HEX = '#2b2b2b'
const SAFE_DARK_NEUTRAL_ACCENT = '#a3a3a3'

/**
 * Resolves accessible light/dark hex accents from any bot's configured avatar color.
 * Never hardcodes bot names or IDs; works uniformly for local, remote, group and thread bots.
 */
export function resolveBotAccentColors(source: BotColorSource): { light: string; dark: string } | null {
  if (!source) return null
  const colorId = typeof source === 'string' ? source : source.avatarColor
  if (!colorId) return null
  const light = avatarColor(colorId)
  const dark = light.toLowerCase() === NEUTRAL_DARK_HEX ? SAFE_DARK_NEUTRAL_ACCENT : light
  return { light, dark }
}

/**
 * Returns inline CSS custom properties so themed reply bubbles, speaker names, inline mentions
 * and Session Map turn cards follow the bot's own color across both light and dark themes.
 */
export function botAccentStyle(source: BotColorSource): CSSProperties | undefined {
  const colors = resolveBotAccentColors(source)
  if (!colors) return undefined
  return {
    '--bot-accent-light': colors.light,
    '--bot-accent-dark': colors.dark,
  } as CSSProperties
}

export function botAccentClass(source: BotColorSource, baseClass: string): string {
  return resolveBotAccentColors(source) ? `${baseClass} has-bot-accent` : baseClass
}

/**
 * Resolves the owning Bot for an entry across 1:1 chats, group chats, remote members and threads.
 */
export function resolveEntrySpeakerBot(
  bots: ReadonlyMap<string, Bot>,
  remoteMember: ((id: string) => { bot: Bot } | null) | undefined,
  entry: Pick<Entry, 'botId' | 'data'>,
  fallbackBot?: Bot | null,
  ownerBotId?: string,
): Bot | null {
  const authorId = entry.data.author
  if (authorId && authorId !== 'user') {
    const direct = bots.get(authorId)
    if (direct) return direct
    const remote = remoteMember?.(authorId)?.bot
    if (remote) return remote
  }
  if (ownerBotId) {
    const owner = bots.get(ownerBotId)
    if (owner) return owner
  }
  const entryBot = bots.get(entry.botId)
  if (entryBot && entryBot.kind !== 'group') return entryBot
  if (fallbackBot && fallbackBot.kind !== 'group') return fallbackBot
  return null
}
