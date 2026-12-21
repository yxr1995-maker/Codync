import type { Bot } from '../../../shared/models.ts'

/** Matches --working-duration in chat.css. */
export const workingExitMs = 420

/** Preserve the last live bot through exit, until its animation has finished. */
export function workingTransition(current: Bot, previous: Bot, visible: boolean, mounted: boolean) {
  // A group snapshot is authoritative even while the last row exits; never revive a removed activity.
  const active = visible || (current.kind === 'group' && current.activities != null) ? current : previous
  return { active, indicator: mounted ? active : null }
}
