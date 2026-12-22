package com.codync.android

import com.codync.android.core.MAX_FILE_BYTES
import com.codync.android.core.Entry
import com.codync.android.core.OutgoingFile
import com.codync.android.core.PendingSend
import com.codync.android.core.ReplyQuote
import com.codync.android.core.SendStatus
import java.io.File

// Device-only failed-send recovery: a phase for the row and a merge for Restore (iOS `DeliveryPhase`).
// Nothing here writes to the wire: the failed message's nonce is never used for the restored draft.

internal enum class DeliveryPhase { Sending, Unconfirmed, Failed, MissingAttachments }

/** Files can be sent again when they are already on the computer, or their local copy still has the recorded size. */
internal fun fileUsable(file: OutgoingFile): Boolean {
    if (file.upload != null) return true
    val local = File(file.path)
    return file.size in 0..MAX_FILE_BYTES && local.isFile && local.length() == file.size
}

/** [status] plus the phone's files, read for display only; a failed send with a missing file is its own phase. */
internal fun deliveryPhase(status: SendStatus, send: PendingSend): DeliveryPhase? = when (status) {
    SendStatus.Sending -> DeliveryPhase.Sending
    SendStatus.Waiting, SendStatus.Delivering, SendStatus.Held -> DeliveryPhase.Unconfirmed
    SendStatus.Failed -> if (send.files.all(::fileUsable)) DeliveryPhase.Failed else DeliveryPhase.MissingAttachments
}

/** The draft Restore leaves behind: its words, files and pasted text go before what the box already had. */
internal data class RestoredDraft(
    val draft: ComposerDraft,
    val missingAttachments: Boolean,
    val reply: ReplyQuote?,
)

/**
 * What Restore puts in [draftKey]'s box, or null when the failed row is no longer the one the screen showed.
 * [confirmed] says a final entry with the failed nonce already arrived (it keeps the phone from overwriting it); [currentDraft] is read at restore time, not when the button appeared.
 * The box's own nonce survives, so a restored message is a new draft rather than a resend of the failed one.
 */
internal fun restoredDraft(
    failed: PendingSend,
    clicked: PendingSend,
    draftKey: String,
    currentDraft: ComposerDraft?,
    currentReply: ReplyQuote?,
    confirmed: Boolean,
): RestoredDraft? {
    if (failed.status != SendStatus.Failed || failed != clicked || confirmed) return null
    val current = currentDraft ?: ComposerDraft(draftKey)
    val files = failed.files.filter(::fileUsable)
    val reply = failed.replyTo?.takeIf { currentReply == null }
    return RestoredDraft(
        draft = current.copy(
            text = refilled(failed.text, current.text),
            files = files + current.files,
            pasted = failed.pasted + current.pasted,
        ),
        missingAttachments = files.size != failed.files.size,
        reply = reply,
    )
}

/** Restoring a failed chat send must not change the computer's copy of a message that arrived after the failure. */
internal fun confirmedEntry(entries: List<Entry>, nonce: String): Entry? =
    entries.firstOrNull { it.clientNonce == nonce && it.kind == "user" }

/** Whether [state] already holds [nonce]'s authoritative chat entry. */
internal fun AppState.hasConfirmedChatSend(nonce: String): Boolean = confirmedEntry(entries, nonce) != null

/** Whether any open thread already holds [nonce]'s authoritative entry. */
internal fun AppState.hasConfirmedThreadSend(nonce: String): Boolean =
    threadEntries.values.any { confirmedEntry(it, nonce) != null }
