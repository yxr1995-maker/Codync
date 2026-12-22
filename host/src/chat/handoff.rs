//! A rollover's handoff. When the bot's main conversation is due to start over (see `agent::bot::compaction`), a
//! card in its chat shows what the new conversation will carry; the user can edit it, or keep the old conversation,
//! until their next message starts the new one with it. The card is a notice whose `handoff` field holds the draft,
//! so an app that doesn't know it still shows the text.

use crate::LockExt;
use crate::analytics::{self, Event};
use crate::hub::Hub;
use crate::prompt::escape;
use crate::store::{BotConfig, Entry, EntryKind, Lane, Store};
use anyhow::{Result, anyhow, bail, ensure};
use codync_mem::compaction::{Handoff, Request};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The longest handoff a user can save.
const MAX_CHARS: usize = 20_000;
/// The user's messages a handoff repeats word for word.
const REQUESTS: usize = 4;
/// Main-chat entries read to build one.
const READ: i64 = 120;
/// A card's line once the old conversation goes on.
const KEPT: &str = "Kept this conversation.";

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Status {
    /// The next message starts a new conversation with it.
    Draft,
    Sent,
    /// The user kept the old conversation.
    Kept,
}

/// Delivery is durable before a new context is opened, and confirmed only after its prompt is accepted.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Delivery {
    Ready,
    InFlight,
    Confirmed,
    NeedsVerification,
}

/// The pointer, source session and package are always saved with their card.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct Record {
    card: String,
    session: String,
    text: String,
    card_status: Status,
    delivery: Delivery,
    /// True only when the user explicitly chose `keepConversation`, not when the host withdrew a stale card.
    #[serde(default)]
    user_kept: bool,
}

/// Why the conversation starts over.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Reason {
    /// A large conversation whose prompt cache expired: going on would read it all again at full price.
    Cold,
    /// A long absence after several summaries.
    Away,
    /// Summaries stopped freeing room.
    Full,
    /// The conversation reached the user's size, and its agent has no command to summarize it.
    Long,
}

impl Reason {
    fn line(self) -> &'static str {
        match self {
            Self::Cold => {
                "This conversation is long and has gone quiet, so your next message starts a fresh one carrying this summary."
            }
            Self::Away => {
                "You've been away a while and this conversation has been summarized several times, so your next message starts a fresh one carrying this summary."
            }
            Self::Full => {
                "Summarizing this conversation no longer frees enough room, so your next message starts a fresh one carrying this summary."
            }
            Self::Long => {
                "This conversation reached the size you set and its agent can't summarize it, so your next message starts a fresh one carrying this summary."
            }
        }
    }
}

fn key(bot: &str) -> String {
    format!("handoff.{bot}")
}

/// Where the harness's last summary of a session is kept.
pub fn summary_key(bot: &str, session: &str) -> String {
    format!("compaction.summary.{bot}.{session}")
}

/// Loads the recovery record. Legacy pointers and malformed records become unverified, with no replayable package.
fn record(store: &Store, bot: &str) -> Result<Option<Record>> {
    let Some(raw) = store.kv_read(&key(bot))?.filter(|raw| !raw.is_empty()) else { return Ok(None) };
    if let Ok(record) = serde_json::from_str::<Record>(&raw) {
        return Ok(Some(record));
    }
    let card_id = serde_json::from_str::<String>(&raw).unwrap_or_else(|_| raw.trim_matches('\"').to_owned());
    let card = store.entry_read(&card_id)?.filter(|entry| entry.bot_id == bot && entry.data["handoff"].is_object());
    Ok(Some(Record {
        card: card_id,
        session: store.bot(bot)?.and_then(|row| row.session_id).unwrap_or_default(),
        text: String::new(),
        card_status: card
            .as_ref()
            .and_then(|entry| serde_json::from_value(entry.data["handoff"]["status"].clone()).ok())
            .unwrap_or(Status::Draft),
        delivery: Delivery::NeedsVerification,
        user_kept: false,
    }))
}

/// Posts a card and its recovery package together. A settled prior record may be replaced; an uncertain one may not.
pub fn draft(hub: &Hub, cfg: &BotConfig, session: &str, reason: Reason) -> Result<Entry> {
    let _guard = hub.conversations.locked();
    ensure!(
        record(&hub.store, &cfg.id)?.is_none_or(|record| record.card_status != Status::Draft),
        "a handoff already needs attention"
    );
    let text = build(&hub.store, &cfg.id, session)?;
    ensure!(!text.trim().is_empty(), "the handoff is empty");
    let lane = Lane::main(&cfg.id);
    let id = uuid::Uuid::new_v4().to_string();
    let record = Record {
        card: id.clone(),
        session: session.to_owned(),
        text: text.clone(),
        card_status: Status::Draft,
        delivery: Delivery::Ready,
        user_kept: false,
    };
    let data = json!({
        "text": reason.line(),
        "style": "info",
        "author": cfg.id,
        "handoff": {"status": Status::Draft, "reason": reason, "text": text, "delivery": Delivery::Ready},
    });
    let (entry, added) = hub.add_entry_with_kv(
        &id,
        &lane,
        EntryKind::Notice,
        hub.store.max_turn(&cfg.id),
        &data,
        &[(key(&cfg.id), serde_json::to_string(&record)?)],
    )?;
    ensure!(added, "couldn't post the handoff");
    Ok(entry)
}

fn build(store: &Store, bot: &str, session: &str) -> Result<String> {
    let mut entries = store.history(bot, i64::MAX, READ)?;
    // A `/side` question and its answer are asides (`chat::side`): not requests a new session takes up.
    entries.retain(|e| e.data["side"] != true);
    let user = EntryKind::User.as_str();
    let requests: Vec<(String, String)> = entries
        .iter()
        .filter(|e| e.kind == user)
        .rev()
        .take(REQUESTS)
        .map(|e| (crate::chat::memory::ymd(e.created_at), escape(&crate::chat::calls::words_of(&e.data)).into_owned()))
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let requests: Vec<Request> = requests.iter().map(|(date, text)| Request { date, text }).collect();
    let reply = entries.iter().rev().find(|e| e.kind == "agent" && e.data["final"] == true);
    let plan = entries.iter().rev().find(|e| e.kind == "plan").map(|e| plan_text(&e.data));
    let summary = store.kv_read(&summary_key(bot, session))?.map(|s| escape(&s).into_owned());
    let reply = reply.and_then(|e| e.data["text"].as_str()).map(escape);
    let plan = plan.map(|p| escape(&p).into_owned());
    let bookmark = entries.iter().rev().find(|e| e.kind == user || (e.kind == "agent" && e.data["final"] == true));
    Ok(Handoff {
        summary: summary.as_deref(),
        requests: &requests,
        reply: reply.as_deref(),
        plan: plan.as_deref(),
        bookmark: bookmark.map(|e| e.id.as_str()),
    }
    .render())
}

pub(crate) fn plan_text(data: &Value) -> String {
    let steps = data["entries"].as_array().into_iter().flatten();
    steps
        .map(|s| {
            format!("- [{}] {}", s["status"].as_str().unwrap_or("pending"), s["content"].as_str().unwrap_or_default())
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The next main-chat message may take a `Ready` draft only when the durable card still has usable text.
pub fn pending(store: &Store, bot: &str) -> Result<Option<(String, String)>> {
    let Some(record) = record(store, bot)? else { return Ok(None) };
    if record.delivery != Delivery::Ready || record.card_status != Status::Draft || record.text.trim().is_empty() {
        return Ok(None);
    }
    let Some(entry) = store.entry_read(&record.card)? else { return Ok(None) };
    let card = &entry.data["handoff"];
    let Some(text) = card["text"].as_str().map(str::trim) else { return Ok(None) };
    Ok((entry.bot_id == bot && card["status"] == json!(Status::Draft) && !text.is_empty())
        .then(|| (record.card, text.to_owned())))
}

/// Whether the card's delivery is uncertain, or a legacy record has no safe text to replay.
#[cfg(test)]
fn needs_verification(store: &Store, bot: &str) -> Result<bool> {
    Ok(record(store, bot)?
        .is_some_and(|record| matches!(record.delivery, Delivery::InFlight | Delivery::NeedsVerification)))
}

/// Atomically moves a replayable handoff from `Ready` to `InFlight`, before opening or prompting a new session.
/// Neither the card nor `bots.session_id` is confirmed or changed here.
pub fn take(hub: &Hub, bot: &str) -> Result<Option<(String, String)>> {
    let _guard = hub.conversations.locked();
    let Some(mut record) = record(&hub.store, bot)? else { return Ok(None) };
    if record.delivery != Delivery::Ready || record.card_status != Status::Draft {
        return Ok(None);
    }
    if record.text.trim().is_empty() {
        return Ok(None);
    }
    let Some(mut entry) = hub.store.entry_read(&record.card)? else { return Ok(None) };
    let Some(text) = entry.data["handoff"]["text"].as_str().map(str::trim).filter(|text| !text.is_empty()) else {
        return Ok(None);
    };
    if entry.data["handoff"]["status"] != json!(Status::Draft) {
        return Ok(None);
    }
    let text = text.to_owned();
    record.delivery = Delivery::InFlight;
    entry.data["handoff"]["delivery"] = json!(Delivery::InFlight);
    let entries = [(entry.id.clone(), entry.data)];
    hub.update_handoff(&entries, &[], &[(key(bot), serde_json::to_string(&record)?)], None)?;
    Ok(Some((record.card, text)))
}

/// The new conversation started with the card's text. Only the prompt acceptance boundary calls this: card, recovery
/// record and main session pointer commit together. The record remains until `kept` observes and clears settlement.
pub fn mark_sent(hub: &Hub, bot: &str, id: &str, new_sid: &str) -> Result<()> {
    let _guard = hub.conversations.locked();
    let Some(mut record) = record(&hub.store, bot)?.filter(|record| record.card == id) else {
        bail!("handoff recovery record missing after prompt acceptance");
    };
    ensure!(record.delivery == Delivery::InFlight && record.card_status == Status::Draft, "handoff was not in flight");
    let mut entry = hub.store.entry_read(id)?.ok_or_else(|| anyhow!("handoff card missing after prompt acceptance"))?;
    ensure!(entry.data["handoff"]["status"] == json!(Status::Draft), "handoff card already settled");
    record.card_status = Status::Sent;
    record.delivery = Delivery::Confirmed;
    entry.data["handoff"]["status"] = json!(Status::Sent);
    entry.data["handoff"]["delivery"] = json!(Delivery::Confirmed);
    entry.data["text"] = "Started a fresh conversation with this summary.".into();
    let entries = [(id.to_owned(), entry.data)];
    hub.update_handoff(&entries, &[], &[(key(bot), serde_json::to_string(&record)?)], Some((bot, Some(new_sid))))?;
    analytics::capture(hub, Event::HandoffDelivered, serde_json::Map::new());
    Ok(())
}

/// The prompt or session start failed after taking the handoff. Preserve the old session and make replay impossible.
pub fn mark_unverified(hub: &Hub, bot: &str, id: &str) -> Result<()> {
    let _guard = hub.conversations.locked();
    let Some(mut record) = record(&hub.store, bot)?.filter(|record| record.card == id) else { return Ok(()) };
    if record.delivery != Delivery::InFlight {
        return Ok(());
    }
    let mut entry = hub.store.entry_read(id)?.ok_or_else(|| anyhow!("handoff card missing during recovery"))?;
    record.delivery = Delivery::NeedsVerification;
    entry.data["handoff"]["delivery"] = json!(Delivery::NeedsVerification);
    let entries = [(id.to_owned(), entry.data)];
    hub.update_handoff(&entries, &[], &[(key(bot), serde_json::to_string(&record)?)], None)?;
    Ok(())
}

/// On host start, an interrupted delivery is uncertain: persist that fact before any actor can take a message.
pub fn recover_in_flight(hub: &Hub, bot: &str) -> Result<bool> {
    let _guard = hub.conversations.locked();
    let Some(mut record) = record(&hub.store, bot)? else { return Ok(false) };
    if record.delivery != Delivery::InFlight {
        return Ok(false);
    }
    record.delivery = Delivery::NeedsVerification;
    let entries = hub.store.entry_read(&record.card)?.map(|mut entry| {
        entry.data["handoff"]["delivery"] = json!(Delivery::NeedsVerification);
        (entry.id, entry.data)
    });
    let entries = entries.into_iter().collect::<Vec<_>>();
    hub.update_handoff(&entries, &[], &[(key(bot), serde_json::to_string(&record)?)], None)?;
    Ok(true)
}

/// Whether the user explicitly kept the old conversation. Settled records are cleared after reading.
pub fn kept(hub: &Hub, bot: &str) -> Result<bool> {
    let _guard = hub.conversations.locked();
    let Some(record) = record(&hub.store, bot)? else { return Ok(false) };
    let status = hub.store.entry_read(&record.card)?.map(|entry| entry.data["handoff"]["status"].clone());
    let user_kept = record.user_kept && status.as_ref() == Some(&json!(Status::Kept));
    if status.as_ref() == Some(&json!(Status::Draft)) {
        return Ok(false);
    }
    hub.store.kv_delete(&key(bot))?;
    Ok(user_kept)
}

/// The setting that called for the card changed: the old conversation goes on, without counting as the user turning
/// a fresh one down.
pub fn withdraw(hub: &Hub, bot: &str, id: &str) {
    let _ = settle_card(hub, bot, id, false);
}

fn settle_card(hub: &Hub, bot: &str, id: &str, user_kept: bool) -> Result<Option<Entry>> {
    let _guard = hub.conversations.locked();
    let Some(mut record) = record(&hub.store, bot)?.filter(|record| record.card == id) else { return Ok(None) };
    let Some(mut entry) = hub.store.entry_read(id)? else { return Ok(None) };
    let can_settle =
        record.delivery == Delivery::Ready || (user_kept && record.delivery == Delivery::NeedsVerification);
    if entry.data["handoff"]["status"] != json!(Status::Draft) || !can_settle {
        return Ok(None);
    }
    record.card_status = Status::Kept;
    record.delivery = Delivery::Confirmed;
    record.user_kept = user_kept;
    entry.data["handoff"]["status"] = json!(Status::Kept);
    entry.data["handoff"]["delivery"] = json!(Delivery::Confirmed);
    entry.data["handoff"]["userKept"] = json!(user_kept);
    entry.data["text"] = KEPT.into();
    let entries = [(id.to_owned(), entry.data)];
    let updated = hub.update_handoff(&entries, &[], &[(key(bot), serde_json::to_string(&record)?)], None)?;
    Ok(updated.into_iter().next())
}

/// `editHandoff` and `keepConversation`.
pub fn call(hub: &Hub, method: &str, b: &Value) -> Result<Value> {
    let id = b["entryId"].as_str().ok_or_else(|| anyhow!("entryId required"))?;
    let entry = match method {
        "editHandoff" => {
            let _guard = hub.conversations.locked();
            let entry = hub
                .store
                .entry_read(id)?
                .filter(|entry| entry.data["handoff"].is_object())
                .ok_or_else(|| anyhow!("no such card"))?;
            if entry.data["handoff"]["status"] != json!(Status::Draft) {
                bail!("This conversation already moved on.");
            }
            let mut record = record(&hub.store, &entry.bot_id)?
                .filter(|record| record.card == id)
                .ok_or_else(|| anyhow!("handoff recovery record missing; card cannot be edited"))?;
            if record.delivery != Delivery::Ready {
                bail!("This handoff is already in progress and cannot be edited.");
            }
            let text = b["text"]
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .ok_or_else(|| anyhow!("text required"))?;
            if text.chars().count() > MAX_CHARS {
                bail!("A handoff can be at most {MAX_CHARS} characters.");
            }
            let mut data = entry.data;
            data["handoff"]["text"] = text.into();
            record.text.clear();
            record.text.push_str(text);
            let updated = hub.update_handoff(
                &[(id.to_owned(), data)],
                &[],
                &[(key(&entry.bot_id), serde_json::to_string(&record)?)],
                None,
            )?;
            Some(updated.into_iter().next().ok_or_else(|| anyhow!("handoff card changed before the edit was saved"))?)
        }
        "keepConversation" => {
            let entry = hub
                .store
                .entry_read(id)?
                .filter(|entry| entry.data["handoff"].is_object())
                .ok_or_else(|| anyhow!("no such card"))?;
            if entry.data["handoff"]["status"] != json!(Status::Draft) {
                bail!("This conversation already moved on.");
            }
            Some(
                settle_card(hub, &entry.bot_id, id, true)?
                    .ok_or_else(|| anyhow!("This handoff is already in progress and cannot be kept."))?,
            )
        }
        _ => bail!("unknown method {method}"),
    };
    Ok(json!({"entry": entry}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::identity::Identity;

    fn fixture() -> (std::path::PathBuf, std::sync::Arc<Hub>, BotConfig) {
        let dir = std::env::temp_dir().join(format!("codync-handoff-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg: BotConfig = serde_json::from_value(json!({"id": "b", "name": "B", "backend": "codex"})).unwrap();
        let store = Store::open(&dir.join("t.db")).unwrap();
        store.save_bot(&cfg).unwrap();
        let hub = Hub::new(store, "test".into(), Identity::load_or_create(&dir).unwrap(), "token".into(), 0);
        (dir, hub, cfg)
    }

    #[test]
    fn ready_is_consumable_then_in_flight_and_restart_recovery_never_replays() {
        let (dir, hub, cfg) = fixture();
        hub.store.insert_entry(&Lane::main("b"), EntryKind::User, 1, &json!({"text": "ship the release"})).unwrap();
        let card = draft(&hub, &cfg, "s1", Reason::Cold).unwrap();
        let (taken_id, text) = take(&hub, "b").unwrap().expect("Ready is consumable");
        assert_eq!(taken_id, card.id);
        assert!(!text.is_empty());
        assert!(pending(&hub.store, "b").unwrap().is_none(), "InFlight cannot replay");
        assert!(needs_verification(&hub.store, "b").unwrap());
        assert_eq!(hub.store.bot("b").unwrap().unwrap().session_id, None, "take keeps the old pointer untouched");
        assert!(recover_in_flight(&hub, "b").unwrap());
        assert!(pending(&hub.store, "b").unwrap().is_none(), "restart recovery cannot replay");
        assert!(!recover_in_flight(&hub, "b").unwrap(), "recovery is idempotent");
        drop(hub);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn edited_ready_card_is_taken_and_session_pointer_waits_for_acceptance() {
        let (dir, hub, cfg) = fixture();
        hub.store.set_session("b", Some("old-session")).unwrap();
        hub.store.insert_entry(&Lane::main("b"), EntryKind::User, 1, &json!({"text": "ship the release"})).unwrap();
        let card = draft(&hub, &cfg, "old-session", Reason::Cold).unwrap();
        call(&hub, "editHandoff", &json!({"entryId": card.id, "text": "Ship the edited release summary."})).unwrap();

        let (taken_id, text) = take(&hub, "b").unwrap().expect("edited Ready card remains consumable");
        assert_eq!(taken_id, card.id);
        assert_eq!(text, "Ship the edited release summary.");
        assert_eq!(hub.store.bot("b").unwrap().unwrap().session_id.as_deref(), Some("old-session"));

        mark_sent(&hub, "b", &card.id, "new-session").unwrap();
        assert_eq!(hub.store.bot("b").unwrap().unwrap().session_id.as_deref(), Some("new-session"));
        drop(hub);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn prompt_acceptance_atomically_settles_card_and_session_pointer() {
        let (dir, hub, cfg) = fixture();
        hub.store.set_session("b", Some("old-session")).unwrap();
        hub.store.insert_entry(&Lane::main("b"), EntryKind::User, 1, &json!({"text": "ship the release"})).unwrap();
        let card = draft(&hub, &cfg, "old-session", Reason::Cold).unwrap();
        take(&hub, "b").unwrap().expect("taken");
        mark_sent(&hub, "b", &card.id, "new-session").unwrap();
        assert_eq!(hub.store.entry(&card.id).unwrap().data["handoff"]["status"], json!(Status::Sent));
        assert_eq!(hub.store.bot("b").unwrap().unwrap().session_id.as_deref(), Some("new-session"));
        assert!(pending(&hub.store, "b").unwrap().is_none());
        drop(hub);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn failed_prompt_marks_uncertain_and_preserves_old_session() {
        let (dir, hub, cfg) = fixture();
        hub.store.set_session("b", Some("old-session")).unwrap();
        hub.store.insert_entry(&Lane::main("b"), EntryKind::User, 1, &json!({"text": "ship the release"})).unwrap();
        let card = draft(&hub, &cfg, "old-session", Reason::Cold).unwrap();
        take(&hub, "b").unwrap().expect("taken");
        mark_unverified(&hub, "b", &card.id).unwrap();
        assert!(pending(&hub.store, "b").unwrap().is_none());
        assert!(needs_verification(&hub.store, "b").unwrap());
        assert_eq!(hub.store.bot("b").unwrap().unwrap().session_id.as_deref(), Some("old-session"));
        drop(hub);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn in_flight_handoff_cannot_be_edited_and_uncertain_handoff_can_be_kept() {
        let (dir, hub, cfg) = fixture();
        hub.store.set_session("b", Some("old-session")).unwrap();
        hub.store.insert_entry(&Lane::main("b"), EntryKind::User, 1, &json!({"text": "ship the release"})).unwrap();
        let card = draft(&hub, &cfg, "old-session", Reason::Cold).unwrap();
        let (_, original_text) = take(&hub, "b").unwrap().expect("taken");

        assert!(call(&hub, "editHandoff", &json!({"entryId": card.id, "text": "a different summary"})).is_err());
        assert!(call(&hub, "keepConversation", &json!({"entryId": card.id})).is_err());
        assert_eq!(hub.store.entry(&card.id).unwrap().data["handoff"]["status"], json!(Status::Draft));
        assert_eq!(hub.store.entry(&card.id).unwrap().data["handoff"]["text"], original_text);
        assert!(needs_verification(&hub.store, "b").unwrap(), "InFlight cannot be settled by the user");
        mark_unverified(&hub, "b", &card.id).unwrap();
        call(&hub, "keepConversation", &json!({"entryId": card.id})).unwrap();
        assert!(kept(&hub, "b").unwrap(), "explicit keep resolves uncertain delivery");
        assert_eq!(hub.store.bot("b").unwrap().unwrap().session_id.as_deref(), Some("old-session"));

        drop(hub);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn an_orphan_draft_card_cannot_be_edited_without_a_matching_recovery_record() {
        let (dir, hub, cfg) = fixture();
        hub.store.insert_entry(&Lane::main("b"), EntryKind::User, 1, &json!({"text": "ship the release"})).unwrap();
        let card = draft(&hub, &cfg, "s1", Reason::Cold).unwrap();
        hub.store.kv_delete(&key("b")).unwrap();
        let original = hub.store.entry(&card.id).unwrap().data["handoff"]["text"].clone();

        assert!(call(&hub, "editHandoff", &json!({"entryId": card.id, "text": "rewritten"})).is_err());
        assert_eq!(hub.store.entry(&card.id).unwrap().data["handoff"]["text"], original);
        assert!(pending(&hub.store, "b").unwrap().is_none());

        // A recovery record belonging to another card must not authorize this one either.
        let other = json!({"card": "other-card", "source": "s1", "text": "other", "status": "draft",
                           "delivery": "ready", "card_status": "draft", "kept": false});
        hub.store.kv_set(&key("b"), &other.to_string()).unwrap();
        assert!(call(&hub, "editHandoff", &json!({"entryId": card.id, "text": "rewritten"})).is_err());
        assert_eq!(hub.store.entry(&card.id).unwrap().data["handoff"]["text"], original);
        drop(hub);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn handoff_reads_propagate_database_failures() {
        let (dir, hub, cfg) = fixture();
        hub.store.insert_entry(&Lane::main("b"), EntryKind::User, 1, &json!({"text": "ship the release"})).unwrap();
        let card = draft(&hub, &cfg, "s1", Reason::Cold).unwrap();
        let saved = hub.store.kv_read(&key("b")).unwrap();
        hub.store
            .with_immediate(|tx| {
                tx.execute("DROP TABLE entries", [])?;
                Ok(())
            })
            .expect("drop entries table to reproduce a card-read failure");
        assert!(pending(&hub.store, "b").is_err(), "pending must propagate a card-read failure");
        assert!(kept(&hub, "b").is_err(), "settlement must propagate a card-read failure");
        assert_eq!(hub.store.kv_read(&key("b")).unwrap(), saved, "read failure must preserve the recovery record");
        assert!(take(&hub, "b").is_err(), "taking a handoff must propagate a card-read failure");
        hub.store.kv_set(&key("b"), &serde_json::to_string(&card.id).unwrap()).unwrap();
        assert!(record(&hub.store, "b").is_err(), "legacy recovery must propagate a card-read failure");
        drop(hub);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_handoff_summary_read_failure_is_not_mistaken_for_no_summary() {
        let (dir, hub, cfg) = fixture();
        hub.store.insert_entry(&Lane::main("b"), EntryKind::User, 1, &json!({"text": "ship the release"})).unwrap();
        hub.store.kv_set(&summary_key("b", "s1"), "what came before").unwrap();
        assert!(build(&hub.store, "b", "s1").unwrap().contains("what came before"), "the summary is read");
        // Only the summary's row goes unreadable: `entries` still reads, so a failure here is the summary read's own.
        hub.store
            .with_immediate(|tx| {
                tx.execute("DROP TABLE kv", [])?;
                Ok(())
            })
            .expect("drop kv table to reproduce a summary-read failure");
        assert!(hub.store.history("b", i64::MAX, READ).is_ok(), "entries still read");
        assert!(build(&hub.store, "b", "s1").is_err(), "building a handoff must propagate a summary KV-read failure");
        assert!(
            draft(&hub, &cfg, "s1", Reason::Cold).is_err(),
            "a handoff with no readable summary is not drafted as one without it"
        );
        drop(hub);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn settlement_cleanup_waits_for_the_same_lock_as_a_new_draft() {
        use std::sync::mpsc;
        use std::time::Duration;

        let (dir, hub, cfg) = fixture();
        hub.store.insert_entry(&Lane::main("b"), EntryKind::User, 1, &json!({"text": "ship the release"})).unwrap();
        let old = draft(&hub, &cfg, "s1", Reason::Cold).unwrap();
        withdraw(&hub, "b", &old.id);
        let guard = hub.conversations.locked();
        let (started_tx, started_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let reader = std::thread::spawn({
            let hub = hub.clone();
            move || {
                started_tx.send(()).unwrap();
                done_tx.send(kept(&hub, "b")).unwrap();
            }
        });
        started_rx.recv().unwrap();
        let blocked = done_rx.recv_timeout(Duration::from_millis(100));
        // Model draft's atomic replacement while its shared conversations lock is held.
        let replacement = Record {
            card: old.id.clone(),
            session: "s2".into(),
            text: "new summary".into(),
            card_status: Status::Draft,
            delivery: Delivery::Ready,
            user_kept: false,
        };
        let mut entry = hub.store.entry(&old.id).unwrap();
        entry.data["handoff"]["status"] = json!(Status::Draft);
        hub.update_handoff(
            &[(old.id, entry.data)],
            &[],
            &[(key("b"), serde_json::to_string(&replacement).unwrap())],
            None,
        )
        .unwrap();
        drop(guard);
        reader.join().unwrap();
        assert!(blocked.is_err(), "cleanup must not read or clear while a draft owns the lock");
        assert!(!done_rx.recv().unwrap().unwrap());
        assert_eq!(record(&hub.store, "b").unwrap(), Some(replacement));
        drop(hub);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn withdraw_is_not_the_user_keeping_the_conversation_but_keep_is() {
        let (dir, hub, cfg) = fixture();
        hub.store.insert_entry(&Lane::main("b"), EntryKind::User, 1, &json!({"text": "ship the release"})).unwrap();
        let card = draft(&hub, &cfg, "s1", Reason::Cold).unwrap();
        withdraw(&hub, "b", &card.id);
        assert_eq!(hub.store.entry(&card.id).unwrap().data["handoff"]["status"], json!(Status::Kept));
        assert!(!kept(&hub, "b").unwrap());

        let card = draft(&hub, &cfg, "s1", Reason::Cold).unwrap();
        call(&hub, "keepConversation", &json!({"entryId": card.id})).unwrap();
        assert!(kept(&hub, "b").unwrap());
        drop(hub);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_side_question_is_no_request_the_next_session_takes_up() {
        let dir = std::env::temp_dir().join(format!("codync-handoff-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("t.db")).unwrap();
        let main = Lane::main("b");
        store.insert_entry(&main, EntryKind::User, 1, &json!({"text": "ship the release"})).unwrap();
        store.insert_entry(&main, EntryKind::User, 2, &json!({"text": "/side how far?", "side": true})).unwrap();
        let handoff = build(&store, "b", "s1").unwrap();
        assert!(handoff.contains("ship the release"), "{handoff}");
        assert!(!handoff.contains("how far"), "{handoff}");
        drop(store);
        std::fs::remove_dir_all(dir).ok();
    }
}
