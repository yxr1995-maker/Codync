/**
 * What Stop means in the surface the user is looking at. The host owns the authority: a group's `stop` stops its
 * room, a chat's stops that chat, and a work thread's `stopWork` stops one task. A read-only thread has nothing to
 * stop. A subagent runs inside its agent's turn here: stopping that turn stops the agent and its subagents together
 * (there is no separate subagent stop on the wire).
 */
export type StopContext =
  | { kind: 'readOnly' }
  | { kind: 'subagent'; botId: string; taskId?: string }
  | { kind: 'group'; botId: string }
  | { kind: 'chat'; botId: string }
  | { kind: 'agent'; botId: string }
  | { kind: 'work'; botId: string; taskId: string }

export type StopTarget =
  | { kind: 'none' }
  | { kind: 'bot'; botId: string }
  | { kind: 'work'; botId: string; taskId: string }

/** The one call a Stop in `context` should make; never guesses a task the surface didn't name. */
export function stopTarget(context: StopContext): StopTarget {
  switch (context.kind) {
    case 'readOnly':
      return { kind: 'none' }
    case 'work':
      return { kind: 'work', botId: context.botId, taskId: context.taskId }
    case 'subagent':
      return context.taskId
        ? { kind: 'work', botId: context.botId, taskId: context.taskId }
        : { kind: 'bot', botId: context.botId }
    case 'group':
    case 'chat':
    case 'agent':
      return { kind: 'bot', botId: context.botId }
  }
}
