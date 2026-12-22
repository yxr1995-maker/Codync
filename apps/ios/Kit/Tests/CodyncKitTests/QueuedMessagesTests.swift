import Foundation
import Testing
@testable import CodyncKit

private func entry(_ id: String, seq: Int64, turn: Int64, _ json: String) throws -> Entry {
    let data = try JSONDecoder().decode(EntryData.self, from: Data(json.utf8))
    return Entry(id: id, seq: seq, botId: "b", rev: 1, kind: "user", turn: turn, data: data, createdAt: seq, updatedAt: seq)
}

@Test func whileTheBotWorksItsWaitingMessagesLeaveTheChatForTheQueue() throws {
    let entries = [
        try entry("asked", seq: 1, turn: 1, #"{"text":"first","status":"sent"}"#),
        try entry("later", seq: 3, turn: 3, #"{"text":"third","status":"queued"}"#),
        try entry("next", seq: 2, turn: 2, #"{"text":"second","status":"queued"}"#),
    ]
    #expect(entries.queue(working: true).map(\.id) == ["next", "later"], "oldest first")
    #expect(entries.hidingQueue(working: true).map(\.id) == ["asked"])
    // A bot that isn't working starts a message at once: it stays in the chat.
    #expect(entries.queue(working: false).isEmpty)
    #expect(entries.hidingQueue(working: false).map(\.id) == entries.map(\.id))
}

@Test func onlyUserOriginQueueRowsAreOfferedToSendNow() throws {
    let entries = [
        try entry("mine", seq: 1, turn: 1, #"{"text":"one","status":"queued"}"#),
        try entry("host", seq: 2, turn: 2, #"{"text":"two","status":"queued","from":"host"}"#),
        try entry("mcp", seq: 3, turn: 3, #"{"text":"three","status":"queued","mcp":{"label":"Cursor","client":"c"}}"#),
        try entry("relay", seq: 4, turn: 4, #"{"text":"four","status":"queued","relay":true}"#),
        try entry("thread", seq: 5, turn: 5, #"{"text":"five","status":"queued","fromThread":{"taskId":"t7","title":"Refactor"}}"#),
        try entry("report", seq: 6, turn: 6, #"{"text":"six","status":"queued","task":{"id":"t7","title":"Refactor"}}"#),
    ]
    #expect(entries.queue(working: true).map(\.id) == ["mine"])
    #expect(entries.hidingQueue(working: true).map(\.id) == ["host", "mcp", "relay", "thread", "report"])
    #expect(entries[0].isUserQueuedForSteer)
    #expect(!entries[1].isUserQueuedForSteer)
}
