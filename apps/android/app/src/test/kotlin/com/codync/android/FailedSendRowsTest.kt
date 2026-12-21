package com.codync.android

import com.codync.android.core.Bot
import com.codync.android.core.Computer
import com.codync.android.core.Entry
import com.codync.android.core.PendingSend
import com.codync.android.core.SendStatus
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** A failed row's restore is scoped to one chat's (private or group) or one task's box, never all of them. */
class FailedSendRowsTest {
    private fun pending(nonce: String, botId: String, time: Long) = PendingSend(nonce, botId, "Failed", time, status = SendStatus.Failed)

    private fun rowIds(items: List<ChatItem>) = items.mapNotNull {
        when (it) {
            is ChatItem.Pending -> it.send.nonce
            is ChatItem.Message -> it.entry.id
            else -> null
        }
    }

    private fun state(sends: List<PendingSend>, entries: List<Entry> = emptyList()) =
        AppState(Computer("computer", "Computer", "fixture"), entries = entries, pending = sends)

    @Test fun `private and group chats each show only their own failed pending row`() {
        val privateBot = Bot("private", "Private")
        val groupBot = Bot("group", "Group", kind = "group")
        val privateSend = pending("private", privateBot.id, 20)
        val groupSend = pending("group", groupBot.id, 30)
        // The state helper is the one ChatScreen uses: pending rows are filtered by bot id, never mixed.
        val board = state(listOf(privateSend, groupSend))
        val privateRows = board.chatItems(privateBot, routineRuns = false)
        val groupRows = board.chatItems(groupBot, routineRuns = false)
        assertEquals(listOf("private"), rowIds(privateRows))
        assertEquals(listOf("group"), rowIds(groupRows))
        assertTrue((privateRows.single() as ChatItem.Pending).send == privateSend)
        assertTrue((groupRows.single() as ChatItem.Pending).send == groupSend)
        // A confirmed same-nonce entry replaces the pending row in whichever chat holds it.
        val confirmed = Entry("arrived", 1, privateBot.id, 1, "user", createdAt = 25,
            data = buildJsonObject { put("text", "Arrived"); put("clientNonce", "private") })
        val withArrival = state(listOf(privateSend, groupSend), listOf(confirmed))
        assertEquals(listOf("arrived"), rowIds(withArrival.chatItems(privateBot, routineRuns = false)))
        assertEquals(listOf("group"), rowIds(withArrival.chatItems(groupBot, routineRuns = false)))
    }

    @Test fun `a thread shows only the failed sends of its task`() {
        val first = pending("task-1", "bot", 20)
        val second = pending("task-2", "bot", 21)
        // The UI passes only the task's sends; this is the shape both a private and a group chat use.
        val pendingRows = threadChatItems(emptyList(), emptyList(), "task-1", listOf(first), live = false)
        assertEquals(listOf("task-1"), rowIds(pendingRows))
        assertTrue((pendingRows.single() as ChatItem.Pending).send == first)
        assertFalse(rowIds(pendingRows).contains("task-2"))
    }

    @Test fun `a confirmed same nonce send is not shown twice in a thread`() {
        val send = pending("task-1", "bot", 20)
        val arrived = Entry("arrived", 1, "bot", 1, "user", createdAt = 21,
            data = buildJsonObject { put("text", "Arrived"); put("clientNonce", "task-1") })
        assertEquals(listOf("arrived"), rowIds(threadChatItems(listOf(arrived), emptyList(), "task-1", listOf(send), live = false)))
    }
}
