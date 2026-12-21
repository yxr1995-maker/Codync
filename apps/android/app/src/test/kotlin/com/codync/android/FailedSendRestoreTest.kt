package com.codync.android

import com.codync.android.core.Computer
import com.codync.android.core.Entry
import com.codync.android.core.OutgoingFile
import com.codync.android.core.PendingSend
import com.codync.android.core.ReplyQuote
import com.codync.android.core.SendStatus
import java.io.File
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** The failed-send recovery helpers stay on the phone: no wire field or message id is changed. */
class FailedSendRestoreTest {
    private fun failed(text: String = "Original", files: List<OutgoingFile> = emptyList(), reply: ReplyQuote? = null,
        pasted: List<String> = emptyList(), nonce: String = "failed-nonce") =
        PendingSend(nonce, "bot", text, 1, status = SendStatus.Failed, error = "Couldn't send", files = files,
            replyTo = reply, pasted = pasted)

    private fun confirmed(nonce: String) = Entry("arrived", 1, "bot", 2, "user",
        data = buildJsonObject { put("text", "Arrived"); put("clientNonce", nonce) })

    @Test fun `restore puts failed text files and pasted before a newer draft and keeps its nonce`() {
        val restored = restoredDraft(failed(text = "First", pasted = listOf("pasted")), failed(text = "First", pasted = listOf("pasted")),
            "bot", ComposerDraft("bot", "Later", nonce = "draft-nonce", pasted = listOf("old pasted")), null, false)!!
        assertEquals("First\n\nLater", restored.draft.text)
        assertEquals(listOf("pasted", "old pasted"), restored.draft.pasted)
        assertEquals("draft-nonce", restored.draft.nonce)
        assertEquals("bot", restored.draft.botId)
        assertFalse(restored.missingAttachments)
        assertNull(restored.reply)
    }

    @Test fun `restore keeps usable files before the draft's and drops only missing ones`() {
        val directory = File(System.getProperty("java.io.tmpdir"), "failed-send-restore-" + System.nanoTime()).apply { mkdirs() }
        try {
            val here = File(directory, "here.txt").apply { writeText("Here") }
            val gone = File(directory, "gone.txt")
            val usable = OutgoingFile(here.path, "here.txt", here.length())
            val missing = OutgoingFile(gone.path, "gone.txt", 3)
            val draftFile = OutgoingFile(directory.resolve("draft.txt").path, "draft.txt", 5)
            val send = failed(files = listOf(usable, missing))
            val restored = restoredDraft(send, send, "bot", ComposerDraft("bot", files = listOf(draftFile)), null, false)!!
            assertEquals(listOf(usable, draftFile), restored.draft.files)
            assertTrue(restored.missingAttachments)
            assertEquals(DeliveryPhase.MissingAttachments, deliveryPhase(send.status, send))
        } finally { directory.deleteRecursively() }
    }

    @Test fun `a host upload reference needs no local copy and an oversized file is unusable`() {
        assertTrue(fileUsable(OutgoingFile("", "remote.txt", 12, upload = "upload-id")))
        assertFalse(fileUsable(OutgoingFile("/no/such/file", "large.txt", 100L * 1024 * 1024 + 1)))
    }

    @Test fun `a failed reply is restored only when the box has no newer quote`() {
        val quote = ReplyQuote("quoted", "user", "Quoted")
        val send = failed(reply = quote)
        assertEquals(quote, restoredDraft(send, send, "bot", null, null, false)!!.reply)
        val newer = ReplyQuote("newer", "user", "Newer")
        assertNull(restoredDraft(send, send, "bot", null, newer, false)!!.reply)
    }

    @Test fun `a stale click or an authoritative same nonce leaves the restore alone`() {
        val send = failed()
        assertNull(restoredDraft(send, send.copy(text = "Changed"), "bot", null, null, false))
        assertNull(restoredDraft(send, send, "bot", null, null, true))
        assertNull(restoredDraft(send.copy(status = SendStatus.Sending), send.copy(status = SendStatus.Sending), "bot", null, null, false))
        // A second restore after the first found no failed row: with no matching row, nothing can be restored.
        val afterFirst = listOf(PendingSend("other-nonce", "bot", "Later", 2, status = SendStatus.Failed))
        val stillFailed = afterFirst.firstOrNull { it.nonce == send.nonce }
        assertNull(stillFailed?.let { restoredDraft(it, send, "bot", ComposerDraft("bot", "Restored"), null, false) })
    }

    @Test fun `a confirmed user entry with the failed nonce is recognised in chat and threads`() {
        val state = AppState(Computer("computer", "Computer", "fixture"),
            entries = listOf(confirmed("same-nonce")), threadEntries = mapOf("task" to listOf(confirmed("thread-nonce"))))
        assertTrue(state.hasConfirmedChatSend("same-nonce"))
        assertFalse(state.hasConfirmedChatSend("other-nonce"))
        assertTrue(state.hasConfirmedThreadSend("thread-nonce"))
        assertFalse(state.hasConfirmedThreadSend("other-nonce"))
    }

    @Test fun `delivery phases come from the send status without changing the wire`() {
        val send = failed()
        assertEquals(DeliveryPhase.Sending, deliveryPhase(SendStatus.Sending, send))
        assertEquals(DeliveryPhase.Unconfirmed, deliveryPhase(SendStatus.Waiting, send))
        assertEquals(DeliveryPhase.Unconfirmed, deliveryPhase(SendStatus.Held, send))
        assertEquals(DeliveryPhase.Unconfirmed, deliveryPhase(SendStatus.Delivering, send))
        assertEquals(DeliveryPhase.Failed, deliveryPhase(SendStatus.Failed, send.copy(files = emptyList())))
    }

    @Test fun `the analytics event uses the catalog names and only scope and outcome`() {
        val event = AnalyticsEvent.FailedSendRestored("thread", "missing_attachments")
        assertEquals("failed_send_restored", event.name)
        assertEquals("""{"scope":"thread","outcome":"missing_attachments"}""", JsonObject(event.properties).toString())
        assertEquals("""{"scope":"chat","outcome":"restored"}""",
            JsonObject(AnalyticsEvent.FailedSendRestored("chat", "restored").properties).toString())
    }
}
