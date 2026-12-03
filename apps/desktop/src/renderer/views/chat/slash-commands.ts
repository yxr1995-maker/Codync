// The composer's `/` commands, listed while the draft is just `/partial`: Fast mode runs here
// through the host's `updateBot` (a new session is in the bot's menu); a skill fills in `/<id> `, and the host turns that message into "read this skill first"
// (host/src/market/skills.rs `expand_command`). A group lists its members' commands: Fast mode
// for all of them, and every skill one of them has. A bot's own chat then lists its agent's commands (`agentCommands`),
// which fill in `/<name> ` and reach the agent as typed. docs/features/marketplace.md, "Commands".
import { fastModeDetail, fastModeShown, fastModeState, groupFastMode, type FastModeState } from '../../../shared/fast-mode.ts'
import { runningAgent } from '../../../shared/fallbacks.ts'
import type { Bot, PluginSummary } from '../../../shared/models.ts'
import { extractPluginCommands, mergeSlashPluginCommands, type WhenContext } from '../../../shared/plugin-slots.ts'

export type SlashAction =
  | { kind: 'fast' }
  | { kind: 'side' }
  | { kind: 'skill'; id: string }
  | { kind: 'agent'; agent: string }
  | { kind: 'plugin'; pluginId: string; pluginName: string; command: string; slotTarget?: string }

export interface SlashCommand {
  /** What follows the `/`. */
  name: string
  icon: string
  title: string
  detail: string
  warning: boolean
  action: SlashAction
}

/** The command name being typed after a leading `/`, before any space; otherwise null. */
export function slashQuery(draft: string): string | null {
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

/** The bot's built-in commands; a group's Fast mode is its members' (`groupFastMode`). */
function builtIn(bot: Bot, members: Bot[], _hostVersion: string | undefined): SlashCommand[] {
  const fast = bot.kind === 'group' ? groupFastMode(members) : ownFastMode(bot)
  const fastCommand = fast ? [{ name: 'fast', icon: 'bolt', title: 'Fast mode', detail: fast.detail, warning: fast.state === 'refused', action: { kind: 'fast' as const } }] : []
  // `/side` opens the floating side question: one read-only question about the chat so far, answered beside it.
  const sideCommand = [{ name: 'side', icon: 'questionmark.circle', title: 'Side question', detail: 'Ask one question about the chat so far, without tools or a new turn', warning: false, action: { kind: 'side' as const } }]
  return [...fastCommand, ...sideCommand]
}

/** A bot's own Fast mode, while it shows it. */
function ownFastMode(bot: Bot): { state: FastModeState; detail: string } | null {
  return fastModeShown(bot) ? { state: fastModeState(bot), detail: fastModeDetail(bot) } : null
}

/** The commands the agent a bot runs on lists, drawn with that agent's logo. */
function agentCommands(bot: Bot): SlashCommand[] {
  const agent = runningAgent(bot)
  return bot.agentCommands.map((c) => ({ name: c.name, icon: '', title: c.name, detail: c.description || (c.hint ?? ''), warning: false, action: { kind: 'agent', agent } }))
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
  plugins: readonly PluginSummary[] = [],
): SlashCommand[] {
  if (!bot) return []
  const enabled = bot.kind === 'group' ? members.flatMap((m) => m.skills) : bot.skills
  const skills = installedSkills
    .filter((s) => enabled.includes(s.id))
    .map((s): SlashCommand => ({ name: s.id, icon: 'book.pages', title: s.name, detail: s.description, warning: false, action: { kind: 'skill', id: s.id } }))
  const q = query.toLowerCase()
  const own = [...builtIn(bot, members, hostVersion), ...skills].filter((c) => c.name.includes(q) || c.title.toLowerCase().includes(q))
  const base = bot.kind === 'group' ? own : [...own, ...agentCommands(bot).filter((c) => c.name.toLowerCase().includes(q))]
  const whenCtx: WhenContext = {
    chatKind: bot.kind === 'group' ? 'group' : 'single',
    botId: bot.id,
    platform: 'desktop',
  }
  return [...base, ...pluginSlashCommands(plugins, query, reservedSlashNames(base, skills), whenCtx)]
}

/** Reserved command names that plugin slash commands must not collide with. */
export function reservedSlashNames(base: SlashCommand[], skills: SlashCommand[] = []): Set<string> {
  const reserved = new Set<string>(['fast', 'side', 'skills'])
  for (const command of [...base, ...skills]) {
    reserved.add(command.name.toLowerCase())
  }
  return reserved
}

/** Plugin slash commands filtered by query, reserved names, and static `when` context. */
export function pluginSlashCommands(
  plugins: readonly PluginSummary[],
  query: string,
  reserved: Set<string> = new Set(['fast', 'side', 'skills']),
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
      warning: false,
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
  plugins: readonly PluginSummary[] = [],
): { command: SlashCommand; args: string } | null {
  if (!bot) return null
  const match = draft.trimStart().match(/^\/(\S+)(?:\s+([\s\S]*))?$/)
  if (!match) return null
  const typedName = match[1]!.toLowerCase()
  const args = (match[2] ?? '').trim()
  const own = [...builtIn(bot, members, hostVersion), ...installedSkills
    .filter((s) => (bot.kind === 'group' ? members.flatMap((m) => m.skills) : bot.skills).includes(s.id))
    .map((s): SlashCommand => ({ name: s.id, icon: 'book.pages', title: s.name, detail: s.description, warning: false, action: { kind: 'skill', id: s.id } }))]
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

/** A draft that is just a built-in command (`/fast`): sending it runs the command. */
export function builtInCommand(bot: Bot | null, draft: string, members: Bot[] = [], hostVersion?: string): SlashCommand | null {
  const name = slashQuery(draft.trim())
  return bot && name !== null ? (builtIn(bot, members, hostVersion).find((c) => c.name === name) ?? null) : null
}

/**
 * What Return does with `picked` highlighted: run it, except a skill or agent command whose name
 * is already typed out, which sends.
 */
export function returnRuns(picked: SlashCommand, draft: string): boolean {
  return picked.action.kind === 'fast' || picked.action.kind === 'side' || picked.action.kind === 'plugin' || draft !== `/${picked.name}`
}
