import Foundation
import Testing
@testable import CodyncKit
@testable import CodyncUI

/// Builds a still-local failed send without depending on a transport failure.
@MainActor
private func failedEntry(id: String, nonce: String, botId: String = "b1", text: String = "Failed words",
                         pasted: [String] = [], reply: ReplyQuote? = nil, file: OutgoingFile? = nil) -> Entry {
    var data = EntryData(text: text, status: "failed", clientNonce: nonce)
    data.pasted = pasted.isEmpty ? nil : pasted
    data.replyTo = reply
    if let file { data.attachments = [Attachment(id: file.id.uuidString, name: file.name, size: file.byteCount)] }
    return Entry(id: id, seq: .max, botId: botId, rev: 0, kind: "user", turn: 0,
                 data: data, createdAt: Int64(Date.now.timeIntervalSince1970 * 1000), updatedAt: 0)
}

@MainActor @Test func restoringAFailedSendMergesItsDraftFilesAndReply() async throws {
    let (storage, suite) = context()
    defer { UserDefaults(suiteName: suite)?.removePersistentDomain(forName: suite) }
    let fake = FakeRemote(.ready(.direct))
    let store = BotStore(computer: randomComputer("Mac"), storage: storage) { _ in fake }
    defer { store.retire() }
    store.setActive(true)
    #expect(await until { await fake.subscribed })
    await fake.emit(botEvent("b1", name: "Bot", rev: 1))
    #expect(await until { store.connection == .online })

    let nonce = "restore-merge"
    let failedFile = OutgoingFile(name: "failed.png", data: Data([1]))
    let currentFile = OutgoingFile(name: "current.png", data: Data([2]))
    let oldReply = ReplyQuote(id: "old", author: "user", text: "Old quote")
    let entry = failedEntry(id: "local-\(nonce)", nonce: nonce, pasted: ["failed paste"],
                            reply: oldReply, file: failedFile)
    store.upsert(entry)
    store.outgoingFiles[nonce] = [failedFile]
    store.setComposerDraft("Newer draft", for: "b1")
    store.composerPasted["b1"] = ["current paste"]
    store.addComposerFiles([currentFile], for: "b1")

    store.restoreFailed(entry)

    #expect(store.composerDraft(for: "b1") == "Failed words\n\nNewer draft")
    #expect(store.composerPasted["b1"] == ["failed paste", "current paste"])
    #expect(store.composerFiles(for: "b1").map(\.name) == ["failed.png", "current.png"])
    #expect(store.lastRecall?.draftKey == "b1")
    #expect(store.lastRecall?.reply == oldReply)
    #expect(store.lastRecall?.appliesReply == true)
    #expect(store.lastRecall?.preserveNewerReply == true)
    #expect(store.chat("b1").isEmpty)
    #expect(await fake.sent.isEmpty)
    #expect(store.deliveryPhase(entry) == .failed)
}

@MainActor @Test func restoringMissingAttachmentsKeepsTheTextAndNeverSends() async throws {
    let (storage, suite) = context()
    defer { UserDefaults(suiteName: suite)?.removePersistentDomain(forName: suite) }
    let fake = FakeRemote(.ready(.direct))
    let store = BotStore(computer: randomComputer("Mac"), storage: storage) { _ in fake }
    defer { store.retire() }
    store.setActive(true)
    #expect(await until { await fake.subscribed })
    await fake.emit(botEvent("b1", name: "Bot", rev: 1))
    #expect(await until { store.connection == .online })

    let nonce = "restore-missing"
    let reply = ReplyQuote(id: "quoted", author: "user", text: "Keep this quote")
    let entry = failedEntry(id: "local-\(nonce)", nonce: nonce, pasted: ["recovered paste"], reply: reply,
                            file: OutgoingFile(name: "gone.png", data: Data([1])))
    store.upsert(entry)
    store.setComposerDraft("Newer draft", for: "b1")

    #expect(store.deliveryPhase(entry) == .missingAttachments)
    store.restoreFailed(entry)

    #expect(store.composerDraft(for: "b1") == "Failed words\n\nNewer draft")
    #expect(store.composerPasted["b1"] == ["recovered paste"])
    #expect(store.composerFiles(for: "b1").isEmpty)
    #expect(store.lastRecall?.reply == reply)
    #expect(store.lastRecall?.appliesReply == true)
    #expect(store.lastRecall?.preserveNewerReply == true)
    #expect(store.lastError == "Text restored. Some attachments are unavailable on this device; attach them again before sending.")
    #expect(store.chat("b1").isEmpty)
    #expect(await fake.sent.isEmpty)
}

@MainActor @Test func restoringFailedSendDoesNotRemoveSameNonceAuthoritativeRow() async throws {
    let (storage, suite) = context()
    defer { UserDefaults(suiteName: suite)?.removePersistentDomain(forName: suite) }
    let fake = FakeRemote(.ready(.direct))
    let store = BotStore(computer: randomComputer("Mac"), storage: storage) { _ in fake }
    defer { store.retire() }
    store.setActive(true)
    #expect(await until { await fake.subscribed })
    await fake.emit(botEvent("b1", name: "Bot", rev: 1))
    #expect(await until { store.connection == .online })

    let nonce = "restore-authoritative"
    let local = failedEntry(id: "local-\(nonce)", nonce: nonce)
    let authoritative = Entry(id: "host-authoritative", seq: 4, botId: "b1", rev: 4, kind: "user", turn: 1,
                              data: EntryData(text: "Already delivered", status: "sent", clientNonce: nonce),
                              createdAt: 1, updatedAt: 4)
    store.upsert(local)
    store.upsert(authoritative)
    store.restoreFailed(local)

    #expect(store.chat("b1").map(\.id) == ["host-authoritative"])
    #expect(store.chat("b1").first?.data.status == "sent")
    #expect(store.composerDraft(for: "b1") == "")
    #expect(await fake.sent.isEmpty)
}

@MainActor @Test func hostAuthoritativeAcceptedQueuedThreadMessageIsNotMarkedUnconfirmedOrCancellable() async throws {
    let (storage, suite) = context()
    defer { UserDefaults(suiteName: suite)?.removePersistentDomain(forName: suite) }
    let fake = FakeRemote(.ready(.direct))
    let store = BotStore(computer: randomComputer("Mac"), storage: storage) { _ in fake }
    defer { store.retire() }
    store.setActive(true)
    #expect(await until { await fake.subscribed })
    await fake.emit(#"{"type":"bot","bot":{"id":"b1","name":"Bot","rev":1,"work":[{"id":"task-1","title":"Fix login","status":"working","thread":"thread-1","talk":true}]}}"#)
    #expect(await until { store.bots["b1"]?.work.first?.talk == true })

    let thread = WorkThread(botId: "b1", taskId: "task-1", threadId: "thread-1")
    let accepted = Entry(id: "host-thread-entry", seq: 4, botId: thread.threadId, rev: 4, kind: "user", turn: 2,
                        data: EntryData(text: "Already accepted", status: "queued", clientNonce: "accepted-nonce"),
                        createdAt: 1, updatedAt: 4)
    store.putThreadEntry(accepted, thread: thread.threadId)

    #expect(store.deliveryPhase(accepted) == nil)
    await fake.setCancelResult(.cancelled)
    store.cancelQueued(accepted)
    #expect(store.threadEntries[thread.threadId]?.map(\.id) == [accepted.id])
    #expect(await fake.cancelledNonces.isEmpty)
    #expect(await fake.sent.isEmpty)
}

@MainActor @Test func aLocalMailboxSendRemainsUnconfirmedAndCancellable() async throws {
    let (storage, suite) = context()
    defer { UserDefaults(suiteName: suite)?.removePersistentDomain(forName: suite) }
    let fake = FakeRemote(.hostOffline(lastSeen: nil))
    let store = BotStore(computer: randomComputer("Mac"), storage: storage) { _ in fake }
    defer { store.retire() }
    store.setActive(true)
    #expect(await until { store.connection == .computerOffline(lastSeen: nil) })

    store.send("Waiting locally", to: "b1")
    #expect(await until { await fake.enqueued.count == 1 })
    let waiting = try #require(store.chat("b1").first)
    let nonce = try #require(waiting.data.clientNonce)
    #expect(waiting.id == "local-\(nonce)")
    #expect(waiting.data.status == "waiting")
    #expect(store.deliveryPhase(waiting) == .unconfirmed)

    store.cancelQueued(waiting)

    #expect(await until { store.chat("b1").isEmpty })
    #expect(await fake.cancelledNonces == [nonce])
    #expect(await fake.sent.isEmpty)
}

@MainActor @Test func restoringAThreadFailedSendKeepsItsDraftAndReply() async throws {
    let (storage, suite) = context()
    defer { UserDefaults(suiteName: suite)?.removePersistentDomain(forName: suite) }
    let fake = FakeRemote(.ready(.direct))
    let store = BotStore(computer: randomComputer("Mac"), storage: storage) { _ in fake }
    defer { store.retire() }
    store.setActive(true)
    #expect(await until { await fake.subscribed })
    await fake.emit(#"{"type":"bot","bot":{"id":"b1","name":"Bot","rev":1,"work":[{"id":"i1","title":"Fix login","status":"working","thread":"thread-1","talk":true}]}}"#)
    #expect(await until { store.bots["b1"]?.work.first?.talk == true })
    let thread = WorkThread(botId: "b1", taskId: "i1", threadId: "thread-1")
    let nonce = "restore-thread"
    let entry = failedEntry(id: "local-\(nonce)", nonce: nonce, botId: thread.threadId,
                            reply: ReplyQuote(id: "thread-quote", author: "user", text: "Thread quote"))
    store.putThreadEntry(entry, thread: thread.threadId)
    store.setComposerDraft("Thread draft", for: thread.draftKey)

    store.restoreFailed(entry, in: thread)

    #expect(store.composerDraft(for: thread.draftKey) == "Failed words\n\nThread draft")
    #expect(store.lastRecall?.draftKey == thread.draftKey)
    #expect(store.lastRecall?.reply == nil) // A thread's reply belongs to its own message, not the chat's box.
    #expect(store.threadEntries[thread.threadId]?.isEmpty == true)
    #expect(await fake.sent.isEmpty)
}

@MainActor @Test func aStaleOrDuplicateRestoreCannotRemoveAnAcknowledgedMessage() async throws {
    let (storage, suite) = context()
    defer { UserDefaults(suiteName: suite)?.removePersistentDomain(forName: suite) }
    let fake = FakeRemote(.ready(.direct))
    let store = BotStore(computer: randomComputer("Mac"), storage: storage) { _ in fake }
    defer { store.retire() }
    store.setActive(true)
    #expect(await until { await fake.subscribed })
    await fake.emit(botEvent("b1", name: "Bot", rev: 1))
    #expect(await until { store.connection == .online })

    // A late host acknowledgement replaces the local row; the old row's restore must do nothing.
    let staleNonce = "restore-stale"
    let stale = failedEntry(id: "local-\(staleNonce)", nonce: staleNonce)
    let acknowledged = Entry(id: "host-1", seq: 1, botId: "b1", rev: 2, kind: "user", turn: 1,
                             data: EntryData(text: "Failed words", status: "sent", clientNonce: staleNonce),
                             createdAt: 1, updatedAt: 2)
    store.upsert(acknowledged) // Clears the optimistic row with this nonce, as the host's own copy would.
    #expect(store.chat("b1").map(\.id) == ["host-1"])
    store.restoreFailed(stale)
    #expect(store.chat("b1").map(\.id) == ["host-1"])
    #expect(store.composerDraft(for: "b1").isEmpty)

    // A second tap after a successful restore is a no-op too.
    let nonce = "restore-twice"
    let entry = failedEntry(id: "local-\(nonce)", nonce: nonce)
    store.upsert(entry)
    store.restoreFailed(entry)
    let draft = store.composerDraft(for: "b1")
    let recall = store.lastRecall
    store.restoreFailed(entry)
    #expect(store.composerDraft(for: "b1") == draft)
    #expect(store.lastRecall == recall)
    #expect(store.chat("b1").map(\.id) == ["host-1"])
    #expect(await fake.sent.isEmpty)
}
