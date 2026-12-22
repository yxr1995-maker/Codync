import CodyncKit
import Foundation

/// A queued message just brought back to a message box (`BotStore.recallQueued`): which box, the quote it had, and a
/// fresh id each time so the box reacts to every one.
public struct Recall: Equatable, Sendable {
    public let id = UUID()
    public let draftKey: String
    public let reply: ReplyQuote?
    /// A restore must not clear a newer reply already in the composer.
    public let appliesReply: Bool
    /// A failed send's quote returns only when the box has no newer reply; a queue recall replaces it.
    public let preserveNewerReply: Bool

    public init(draftKey: String, reply: ReplyQuote?, appliesReply: Bool = false, preserveNewerReply: Bool = false) {
        self.draftKey = draftKey
        self.reply = reply
        self.appliesReply = appliesReply
        self.preserveNewerReply = preserveNewerReply
    }
}
