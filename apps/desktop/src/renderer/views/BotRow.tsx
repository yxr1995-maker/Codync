import { memo, useContext } from 'react'
import { runningAgent } from '@shared/fallbacks'
import { folderName, isGroup, type Bot } from '@shared/models'
import { rosterLine } from '@shared/work'
import { AvatarWithStatus, type AvatarFace } from '../components/Avatar'
import { Icon } from '../components/Icon'
import { HStack, VStack } from '../components/Stack'
import { Text } from '../components/Text'
import { ThinkingOrb } from '../components/ThinkingOrb'
import { NotificationDot } from '../components/NotificationDot'
import { messagePreview } from '../lib/message-preview'
import { useModel } from '../lib/observable'
import { parseRemoteAddress } from '../lib/remote-members'
import { useTr } from '../lib/use-language'
import type { BotStore } from '../store/bot-store'
import { AppContext } from '../store/context'

export interface BotSourceInput {
  computer: string
  network?: string | null
}

export interface BotSourceMeta {
  computer: string
  network?: string
  fullLabel: string
  isRemote: true
}

/**
 * Resolves where a bot runs so multi-node rosters can label remote/same-named bots with a quiet Node Badge.
 * Local bots on this computer return `null` to keep single-computer rosters clean.
 */
export function resolveBotSourceMeta(
  bot: Pick<Bot, 'id'>,
  store: Pick<BotStore, 'isLoopback' | 'hostName'>,
  explicitSource?: BotSourceInput | null,
  onThisComputer?: boolean,
): BotSourceMeta | null {
  if (explicitSource?.computer?.trim()) {
    const rawComp = explicitSource.computer.trim()
    const rawNet = explicitSource.network?.trim() || undefined
    const suffix = rawNet ? `.${rawNet}` : null
    const computer = suffix && rawComp.toLowerCase().endsWith(suffix.toLowerCase())
      ? rawComp.slice(0, rawComp.length - suffix.length)
      : rawComp
    const fullLabel = rawNet ? `${computer}.${rawNet}` : computer
    return { computer, network: rawNet, fullLabel, isRemote: true }
  }
  const parsed = parseRemoteAddress(bot.id)
  if (parsed) {
    const fullLabel = parsed.network ? `${parsed.computer}.${parsed.network}` : parsed.computer
    return { computer: parsed.computer, network: parsed.network, fullLabel, isRemote: true }
  }
  const isLocalHost = onThisComputer ?? store.isLoopback
  if (!isLocalHost && store.hostName.trim()) {
    const computer = store.hostName.trim()
    return { computer, fullLabel: computer, isRemote: true }
  }
  return null
}

/** Compact single-line Node Badge (`--field` fill, `--secondary` host, `--tertiary` network) with full hostname tooltip. */
export function BotNodeBadge({ source }: { source: BotSourceMeta }) {
  return (
    <span className="bot-node-badge" title={source.fullLabel}>
      <span className="bot-node-badge-host">{source.computer}</span>
      {source.network ? <span className="bot-node-badge-network">{`.${source.network}`}</span> : null}
    </span>
  )
}

/** A roster row: avatar with status, name, optional Node Badge for non-local bots, live activity or last message,
 * and its chat's notification dot at the end.
 * `agent` is the one whose logo marks the avatar, if any; with `portrait` its picture is the face instead (a group's,
 * its members' agents). */
export const BotRow = memo(function BotRow({
  bot,
  store,
  usingComputer,
  members,
  agent,
  portrait = false,
  source = null,
  statusText = null,
}: {
  bot: Bot
  store: BotStore
  usingComputer: boolean
  members: Bot[]
  agent: string | null
  portrait?: boolean
  source?: BotSourceInput | null
  statusText?: string | null
}) {
  // The cached roster paints before hello names the agents. Follow the store so that arrival replaces "Custom agent".
  useModel(store)
  const app = useContext(AppContext)
  const onThisComputer = app?.local ? store === app.local : store.isLoopback
  const sourceMeta = resolveBotSourceMeta(bot, store, source, onThisComputer)
  return (
    <HStack gap={10} className="bot-row">
      <AvatarWithStatus bot={bot} members={members} size={30} face={rowFace(bot, members, store, agent, portrait)} />
      <VStack gap={2} className="bot-row-text">
        <HStack align="center" gap={4} shrink>
          {bot.pinned ? <Icon name="pin.fill" size={10} color="var(--tertiary)" /> : null}
          <Text size="body" weight={bot.dot ? 'semibold' : 'medium'} tone="text" truncate>{bot.name}</Text>
          {sourceMeta ? <BotNodeBadge source={sourceMeta} /> : null}
          {usingComputer ? <Icon name="cursorarrow.motionlines" size={10} color="var(--accent)" title="Using the computer" /> : null}
        </HStack>
        <HStack gap={6} shrink>
          <HStack align="stretch" grow>
            {statusText ? <Text size="callout" tone="secondary" truncate>{statusText}</Text> : <Preview bot={bot} store={store} />}
          </HStack>
          {bot.dot ? <NotificationDot dot={bot.dot} /> : null}
        </HStack>
      </VStack>
    </HStack>
  )
})

/** The most pressing thing first: it needs you, what its chat does, how many tasks work and wait;
 * otherwise the last message (Grok Bot row behavior). */
function Preview({ bot, store }: { bot: Bot; store: BotStore }) {
  const tr = useTr()
  const place = folderName(bot, tr)
  const line = rosterLine(bot, tr)
  if (line?.kind === 'needsYou') {
    return (
      <HStack as="span" gap={6} shrink>
        <ThinkingOrb state="listening" size={16} color="var(--warning)" />
        <Text size="callout" tone="attention" truncate>{line.text}</Text>
      </HStack>
    )
  }
  if (line?.kind === 'working') {
    return (
      <HStack as="span" gap={6} shrink>
        <ThinkingOrb size={13} color="var(--secondary)" />
        <Text size="callout" tone="secondary" truncate>{line.text}</Text>
      </HStack>
    )
  }
  if (line) return <Text size="callout" tone="secondary" truncate>{line.text}</Text>
  if (bot.status === 'failed') return <Text size="callout" tone="danger" truncate>{messagePreview(bot.lastMessage ?? tr(`Something went wrong`))}</Text>
  return <Text size="callout" tone="secondary" truncate>{messagePreview(bot.lastMessage ?? (isGroup(bot) ? `${bot.members.length} bots` : `${store.backendName(bot.backend)} · ${place}`))}</Text>
}

/** The row's avatar face: the agent's picture with `portrait`, its logo as a badge otherwise, or the character. */
function rowFace(bot: Bot, members: Bot[], store: BotStore, agent: string | null, portrait: boolean): AvatarFace {
  if (portrait && isGroup(bot)) return { kind: 'groupPictures', registries: members.map((member) => store.agentRegistry(runningAgent(member))) }
  if (!agent) return { kind: 'character' }
  return { kind: portrait ? 'picture' : 'badge', registry: store.agentRegistry(agent) }
}
