import Foundation

/// What Stop means in the surface the user is reading. The host owns the authority: a group's `stop` stops its room,
/// a chat's stops that chat, and a work thread's `stopWork` stops one task. A read-only thread has nothing to stop.
/// A subagent runs inside its agent's turn here: stopping that turn stops the agent and its subagents together (there
/// is no separate subagent stop on the wire).
public enum StopContext: Sendable {
    case readOnly
    case subagent(botId: String, taskId: String?)
    case group(botId: String)
    case chat(botId: String)
    case agent(botId: String)
    case work(botId: String, taskId: String)
}

public enum StopTarget: Equatable, Sendable {
    case none
    case bot(String)
    case work(botId: String, taskId: String)
}

/// The one call a Stop in `context` should make; never guesses a task the surface didn't name.
public func stopTarget(_ context: StopContext) -> StopTarget {
    switch context {
    case .readOnly:
        return .none
    case .work(let botId, let taskId):
        return .work(botId: botId, taskId: taskId)
    case .subagent(let botId, let taskId):
        return taskId.map { .work(botId: botId, taskId: $0) } ?? .bot(botId)
    case .group(let botId), .chat(let botId), .agent(let botId):
        return .bot(botId)
    }
}
