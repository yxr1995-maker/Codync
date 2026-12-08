// The composer's `/` commands. While the draft is just `/partial`, all of them: `/new` runs here through `newSession`
// (the bot menu's New session, without its confirm); a skill fills in `/<id> `, and the host turns that message into
// "read this skill first" (host/src/market/skills.rs `expand_command`). A group lists every skill one of its members
// has. A bot's own chat then lists its agent's commands (`agentCommands`), which fill in `/<name> ` and reach the agent
// as typed. A `/` later in the text (command-capsules.ts `slashTrigger`) offers only the skills, Codync's and the
// agent's own the host hands over by file (`skill`): the others work only at the start of a message. Each command's
// symbol says where it comes from, the same in the list, the box and a sent bubble (docs/design/visual-language.md,
// "Slash commands"). docs/features/marketplace.md, "Commands".
import { isBelow } from '../../../shared/compat.ts'
import { runningAgent } from '../../../shared/fallbacks.ts'
import type { AgentCommand, AgentCommandSource, Bot, PluginSummary } from '../../../shared/models.ts'
import { extractPluginCommands, mergeSlashPluginCommands, type WhenContext } from '../../../shared/plugin-slots.ts'
import type { Capsule, SlashPlace } from './command-capsules.ts'

export type SlashAction =
  | { kind: 'side' }
  | { kind: 'new' }
  | { kind: 'plan' }
  | { kind: 'skill'; id: string }
  | { kind: 'agent'; agent: string; skill: boolean }
  | { kind: 'plugin'; pluginId: string; pluginName: string; command: string; slotTarget?: string }

export interface SlashCommand {
  /** What follows the `/`. */
  name: string
  /** The SF Symbol of where it comes from, or the agent's logo (`agentMark`) (docs/design/visual-language.md, "Slash commands"). */
  icon: string
  title: string
  detail: string
  action: SlashAction
}

/** The command name being typed after a leading `/`, before any space; otherwise null. */
function slashQuery(draft: string): string | null {
  return /^\/\S*$/.test(draft) ? draft.slice(1) : null
}

/**
 * The question a typed `/side` command carries, or null when `draft` is not that command. `/side` alone opens the
 * side question with an empty question; `/side <text>` asks it at once. Only the whole word counts: `/sidebar` is
 * a message as before.
 */
export function sideCommandQuestion(draft: string): { question: string } | null {
  const match = /^\/side(?:\s+([\s\S]*))?$/.exec(draft.trim())
  return match ? { question: (match[1] ?? '').trim() } : null
}

/** The first host that reads a `/<skill id>` later in a message too; an older one reads only one starting it. */
const MID_TEXT_SKILL_HOST = '2.57.1'

/** The first host that draws `/new`'s New session divider; with an older one only the bot menu's confirmed New session shows. */
const NEW_SESSION_HOST = '2.57.3'

/** Whether the computer's host reads a skill named later in a message (an unknown version is taken as current). */
function readsMidText(hostVersion: string | undefined): boolean {
  return !hostVersion || !isBelow(hostVersion, MID_TEXT_SKILL_HOST)
}

/** The symbol of each source of the agent's commands; the agent's own commands and skills show its logo (`agentMark`). */
const SOURCE_ICON: Record<AgentCommandSource, string | null> = {
  command: null,
  skill: null,
  plugin: 'puzzlepiece.extension',
  mcp: 'point.3.connected.trianglepath.dotted',
}

const AGENT_MARK = 'agent:'

/** The icon of a command from `agent` itself: its logo (CommandIcon.tsx draws it). */
export function agentMark(agent: string): string {
  return `${AGENT_MARK}${agent}`
}

/** The agent whose logo `icon` is, or null for an SF Symbol. */
export function markedAgent(icon: string): string | null {
  return icon.startsWith(AGENT_MARK) ? icon.slice(AGENT_MARK.length) : null
}

/**
 * Where one of the agent's commands comes from: the host's `source`, or, from a host older than it (or a newer one's
 * source this app doesn't know), its `skill` mark.
 */
function sourceOf(command: AgentCommand): AgentCommandSource {
  return command.source && command.source in SOURCE_ICON ? command.source : command.skill ? 'skill' : 'command'
}

/** The bot's built-in commands (`side`, `new`, `plan`). Floating `/side` opens client-side on any host, in bots and groups. */
function builtIn(bot: Bot, hostVersion: string | undefined, planThreads: boolean): SlashCommand[] {
  // `/side` opens the floating side question: one read-only question about the chat so far, answered beside it.
  const sideCommand = [{ name: 'side', icon: 'questionmark.circle', title: 'Side question', detail: 'Ask one question about the chat so far, without tools or a new turn', action: { kind: 'side' as const } }]
  // `/new`: the bot menu's New session, typed. Only a bot's own chat, as the menu.
  const newSession = bot.kind !== 'group' && (!hostVersion || !isBelow(hostVersion, NEW_SESSION_HOST))
  const newCommand = newSession ? [{ name: 'new', icon: 'arrow.counterclockwise', title: 'New session', detail: 'Start over with a fresh context; the messages above stay in the chat', action: { kind: 'new' as const } }] : []
  // `/plan` is one too: a plan thread on the topic, opened from the chat. A bot's own chat, on a host with plan threads.
  const planCommand = bot.kind !== 'group' && planThreads ? [{ name: 'plan', icon: 'list.bullet.clipboard', title: 'Plan', detail: 'Plan it in a read-only thread before any work starts', action: { kind: 'plan' as const } }] : []
  return [...sideCommand, ...newCommand, ...planCommand]
}

/** The commands the agent a bot runs on lists, each with its source's symbol. */
function agentCommands(bot: Bot): SlashCommand[] {
  const agent = runningAgent(bot)
  return bot.agentCommands.map((c) => ({ name: c.name, icon: SOURCE_ICON[sourceOf(c)] ?? agentMark(agent), title: c.name, detail: c.description || (c.hint ?? ''), action: { kind: 'agent', agent, skill: c.skill === true } }))
}

/** A skill: Codync's, or one of the agent's own the host hands over by file. It counts later in the text too, as a chip. */
export function isSkill(command: SlashCommand): boolean {
  return command.action.kind === 'skill' || (command.action.kind === 'agent' && command.action.skill)
}

/**
 * Built-in commands, then the bot's skills (ids in `bot.skills`; a group's `members` have them), then a bot's
 * agent's own commands, whose name (or, for Codync's, title) holds `query`. `hostVersion` is the computer's host's.
 * Plugin commands are merged after built-ins and never override reserved names (fast/side/skills).
 */
export function slashCommands(
  bot: Bot | null,
  query: string,
  installedSkills: { id: string; name: string; description: string }[],
  members: Bot[] = [],
  hostVersion?: string,
  planThreads = false,
  plugins: readonly PluginSummary[] = [],
): SlashCommand[] {
  if (!bot) return []
  const enabled = bot.kind === 'group' ? members.flatMap((m) => m.skills) : bot.skills
  const skills = installedSkills
    .filter((s) => enabled.includes(s.id))
    .map((s): SlashCommand => ({ name: s.id, icon: 'book.pages', title: s.name, detail: s.description, action: { kind: 'skill', id: s.id } }))
  const base = [...builtIn(bot, hostVersion, planThreads), ...skills, ...(bot.kind === 'group' ? [] : agentCommands(bot))]
  const whenCtx: WhenContext = {
    chatKind: bot.kind === 'group' ? 'group' : 'single',
    botId: bot.id,
    platform: 'desktop',
  }
  const all = [...base, ...pluginSlashCommands(plugins, '', reservedSlashNames(base, skills), whenCtx)]
  return matching(all, query)
}

/**
 * The commands a chat offers: all of them, except in a thread, where Codync's own (`/side`, `/new`, `/plan`) don't run
 * (they are the bot's own chat's), so it offers only skills and its agent's commands.
 */
export function chatCommands(commands: SlashCommand[], inThread: boolean): SlashCommand[] {
  return inThread ? commands.filter((c) => c.action.kind === 'skill' || c.action.kind === 'agent') : commands
}

/** The commands whose name (or, for Codync's, title: an agent command's is its agent's name) holds `query`. */
export function matching(commands: SlashCommand[], query: string): SlashCommand[] {
  const q = query.toLowerCase()
  return commands.filter((c) =>
    c.name.toLowerCase().includes(q)
    || (c.action.kind !== 'agent' && c.title.toLowerCase().includes(q))
    || (c.action.kind === 'plugin' && (c.detail.toLowerCase().includes(q) || c.action.pluginName.toLowerCase().includes(q))),
  )
}

/** Reserved command names that plugin slash commands must not collide with. */
export function reservedSlashNames(base: SlashCommand[], skills: SlashCommand[] = []): Set<string> {
  const reserved = new Set<string>(['side', 'new', 'plan', 'skills'])
  for (const command of [...base, ...skills]) {
    reserved.add(command.name.toLowerCase())
  }
  return reserved
}

/** Plugin slash commands filtered by query, reserved names, and static `when` context. */
export function pluginSlashCommands(
  plugins: readonly PluginSummary[],
  query: string,
  reserved: Set<string> = new Set(['side', 'new', 'plan', 'skills']),
  whenCtx?: WhenContext,
): SlashCommand[] {
  const extracted = extractPluginCommands(plugins).map((row) => {
    const clean = (row.command.command ?? row.command.name ?? '').replace(/^\//, '')
    return {
      command: clean,
      title: row.command.title || clean,
      detail: row.command.detail ?? row.command.description,
      pluginId: row.pluginId,
      pluginName: row.pluginName,
      when: row.command.when,
      slotTarget: row.command.slotTarget ?? row.command.panel ?? row.command.slot,
      icon: row.command.icon,
    }
  })
  return mergeSlashPluginCommands(reserved, extracted, query, whenCtx).map((command) => {
    const cleanName = command.command.replace(/^\//, '')
    const detailText = command.detail && command.detail !== command.pluginName
      ? `${command.detail} · ${command.pluginName}`
      : command.title && command.title !== cleanName
        ? `${command.title} · ${command.pluginName}`
        : command.pluginName
    return {
      name: cleanName,
      icon: command.icon || 'puzzlepiece',
      title: `/${cleanName}`,
      detail: detailText,
      action: {
        kind: 'plugin' as const,
        pluginId: command.pluginId,
        pluginName: command.pluginName,
        command: cleanName,
        slotTarget: command.slotTarget,
      },
    }
  })
}

/** Matches a typed `/<pluginCommand> [args]` draft so Enter executes the plugin command instead of sending a chat message. */
export function pluginSlashCommandMatch(
  bot: Bot | null,
  draft: string,
  installedSkills: { id: string; name: string; description: string }[],
  members: Bot[] = [],
  hostVersion?: string,
  planThreads = false,
  plugins: readonly PluginSummary[] = [],
): { command: SlashCommand; args: string } | null {
  if (!bot) return null
  const match = draft.trimStart().match(/^\/(\S+)(?:\s+([\s\S]*))?$/)
  if (!match) return null
  const typedName = match[1]!.toLowerCase()
  const args = (match[2] ?? '').trim()
  const own = [...builtIn(bot, hostVersion, planThreads), ...installedSkills
    .filter((s) => (bot.kind === 'group' ? members.flatMap((m) => m.skills) : bot.skills).includes(s.id))
    .map((s): SlashCommand => ({ name: s.id, icon: 'book.pages', title: s.name, detail: s.description, action: { kind: 'skill', id: s.id } }))]
  const base = bot.kind === 'group' ? own : [...own, ...agentCommands(bot)]
  const reserved = reservedSlashNames(base)
  if (reserved.has(typedName)) return null
  const whenCtx: WhenContext = {
    chatKind: bot.kind === 'group' ? 'group' : 'single',
    botId: bot.id,
    platform: 'desktop',
  }
  const found = pluginSlashCommands(plugins, typedName, reserved, whenCtx).find(
    (item) => item.name.toLowerCase() === typedName,
  )
  return found ? { command: found, args } : null
}

/** A draft that is just a built-in command (`/new`): sending it runs the command. */
export function builtInCommand(bot: Bot | null, draft: string, hostVersion?: string, planThreads = false): SlashCommand | null {
  const name = slashQuery(draft.trim())
  return bot && name !== null ? (builtIn(bot, hostVersion, planThreads).find((c) => c.name === name) ?? null) : null
}

/**
 * What a `/` offers: every command for a whole-draft `/partial`; later in the text only skills (`isSkill`), and none on a host that
 * reads a skill only at a message's start.
 */
export function offeredAt(commands: SlashCommand[], place: SlashPlace, hostVersion?: string): SlashCommand[] {
  switch (place) {
    case 'wholeDraft': return commands
    case 'midText': return readsMidText(hostVersion) ? commands.filter(isSkill) : []
  }
}

/**
 * The capsule each of `commands` draws as, by name: its symbol and title, and where it acts (`CapsuleReach`). On a host
 * that reads a skill only at a message's start, every one acts only there.
 */
export function capsules(commands: SlashCommand[], hostVersion?: string): Map<string, Capsule> {
  const midText = readsMidText(hostVersion)
  const reach = (c: SlashCommand): Capsule['reach'] => !midText || !isSkill(c) ? 'start' : c.action.kind === 'skill' ? 'codync' : 'agentSkill'
  return new Map(commands.map((c) => [c.name, { icon: c.icon, title: c.title, detail: c.detail, reach: reach(c) }]))
}

/**
 * What Return does with `picked` highlighted while `query` follows the `/`: run it, except a skill or agent command
 * whose name is already typed out, which sends.
 */
export function returnRuns(picked: SlashCommand, query: string): boolean {
  return picked.action.kind === 'new' || picked.action.kind === 'plugin' || isChatCommand(picked) || query !== picked.name
}

/** A host command that fills in `/<name> ` and works only in a bot's own chat, never in a thread: `/side`, `/plan`. */
export function isChatCommand(command: SlashCommand): boolean {
  return command.action.kind === 'side' || command.action.kind === 'plan'
}
