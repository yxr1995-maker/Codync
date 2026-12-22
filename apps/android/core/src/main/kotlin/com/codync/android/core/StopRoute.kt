package com.codync.android.core

/**
 * What Stop means in the surface the user is reading. The host owns the authority: a group's `stop` stops its room,
 * a chat's stops that chat, and a work thread's `stopWork` stops one task. A read-only thread has nothing to stop.
 * A subagent runs inside its agent's turn here: stopping that turn stops the agent and its subagents together (there
 * is no separate subagent stop on the wire).
 */
sealed interface StopContext {
    data object ReadOnly : StopContext
    data class Subagent(val botId: String, val taskId: String? = null) : StopContext
    data class Group(val botId: String) : StopContext
    data class Chat(val botId: String) : StopContext
    data class Agent(val botId: String) : StopContext
    data class Work(val botId: String, val taskId: String) : StopContext
}

sealed interface StopTarget {
    data object None : StopTarget
    data class Bot(val botId: String) : StopTarget
    data class Work(val botId: String, val taskId: String) : StopTarget
}

/** The one call a Stop in [context] should make; never guesses a task the surface didn't name. */
fun stopTarget(context: StopContext): StopTarget = when (context) {
    StopContext.ReadOnly -> StopTarget.None
    is StopContext.Work -> StopTarget.Work(context.botId, context.taskId)
    is StopContext.Subagent -> context.taskId?.let { StopTarget.Work(context.botId, it) } ?: StopTarget.Bot(context.botId)
    is StopContext.Group, is StopContext.Chat, is StopContext.Agent -> StopTarget.Bot(context.botId)
}
