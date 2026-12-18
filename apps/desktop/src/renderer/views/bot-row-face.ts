import { validIcon } from '../../shared/custom-icons.ts'
import { runningAgent } from '../../shared/fallbacks.ts'
import { isGroup, type Bot } from '../../shared/models.ts'
import type { AvatarFace } from '../components/Avatar.tsx'

/**
 * Resolves a roster row's avatar face: a custom group image overrides the agent-portrait cluster;
 * otherwise groups fall back to agent portraits (when enabled) or the multi-member `GroupAvatar` cluster.
 */
export function rowFace(
  bot: Bot,
  members: Bot[],
  registryOf: (backend: string) => string,
  agent: string | null,
  portrait: boolean,
): AvatarFace {
  if (isGroup(bot)) {
    if (validIcon(bot.customIcon)) return { kind: 'character' }
    return portrait
      ? { kind: 'groupPictures', registries: members.map((member) => registryOf(runningAgent(member))) }
      : { kind: 'character' }
  }
  if (!agent) return { kind: 'character' }
  return { kind: portrait ? 'picture' : 'badge', registry: registryOf(agent) }
}
