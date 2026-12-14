//! Choice cards are additive notice entries. Older clients display their text and can answer through normal send.
//! `request_decision` is asynchronous (docs/architecture/conversation-runtime.md): the call posts the card and returns
//! at once, and the user's choice reaches the asker later as a message of its own. The actor keeps the card open,
//! validates every answer and records it.

use crate::agent::bot::Cmd;
use crate::analytics;
use crate::hub::{BotStatus, Hub};
use crate::remote::push::{self, AlertKind, AlertSource};
use crate::store::{Entry, Store};
use anyhow::{Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fmt::Write;
use std::sync::Arc;
use std::time::Duration;

pub const TOOL: &str = "request_decision";
const MAX_OPTIONS: usize = 12;
/// The longest question a card asks, in characters.
pub(crate) const MAX_QUESTION: usize = 2000;
/// The longest structured approval field, in characters.
const MAX_APPROVAL_FIELD: usize = 500;
/// How many bullets an approval's evidence or rollback may list.
const MAX_APPROVAL_LIST: usize = 12;

pub const INSTRUCTIONS: &str = "When the user should pick among a few ways forward, use request_decision(question, \
options, recommended?) instead of repeating the question in a message. For an approval, provide approval context; \
options default to Allow and Reject. In a group's reply thread, set durable: true for a signoff that survives restart \
and resumes the room when answered. The call puts the card up and returns at once; it never waits for the answer. \
The user's button, typed choice or own words come back later as their next message, quoting the question (their own \
words, not one of the options, say so). One card waits at a time. Go on with what doesn't depend on the choice, or \
end your turn. Do not ask again or choose the suggested option on the user's behalf.";

/// What a group signoff call returns: its card is up in the group lane and will resume the room when signed.
const ASKED_GROUP: &str = "The signoff card is up in the group chat. The room will resume when the user chooses.";

/// What the call returns: the card is up, and the choice comes later (`agent::bot::decisions`).
const ASKED: &str = "The card is up. When the user chooses, their choice comes to you as a message of its own, \
quoting this question. Don't ask it again or choose for them; go on with what doesn't depend on it, or end your \
turn.";

/// What a thread's call returns: its task waits for the choice if its turn ends first.
const ASKED_THREAD: &str = "The card is up in your chat. When the user chooses, their choice comes to you as a \
message of its own, quoting this question. Don't ask it again or choose for them; go on with what doesn't depend on \
it, or end your turn: your task waits for the choice and goes on with it.";

/// A choice card's lifecycle, stored lowercase in `data.status`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Pending,
    Answered,
    Expired,
}

impl Status {
    /// A card's status from its data; `None` for a value this host doesn't know.
    pub fn of(data: &Value) -> Option<Self> {
        Self::deserialize(&data["status"]).ok()
    }
}

pub fn tool() -> Value {
    json!({
        "name": TOOL,
        "description": "Ask the user to choose on a card in your own chat. Approval cards may include structured approval context and default to Allow and Reject; in a group's reply thread, set durable: true to keep a signoff across restarts and resume the room when answered. The call puts the card up and returns at once; the user's choice (or their own words instead) comes back later as their next message, quoting the question. Ask one question at a time; do not repeat it in a message, ask again or choose for them. Older clients can reply with the full option or its number.",
        "inputSchema": {"type": "object", "properties": {
            "question": {"type": "string", "minLength": 1, "maxLength": MAX_QUESTION},
            "options": {"type": "array", "description": "Two to twelve choices; omitted for an approval card, which defaults to Allow and Reject.", "minItems": 2, "maxItems": MAX_OPTIONS,
                "items": {"type": "string", "minLength": 1, "maxLength": 200}},
            "recommended": {"type": "string", "description": "Optional suggested option, exactly as written in options. Never selected automatically."},
            "approval": {"type": "object", "description": "Optional structured context for a signoff card (title, action, risk, target, summary, rollback, evidence). Older clients still see its text.",
                "properties": {
                    "title": {"type": "string", "minLength": 1, "maxLength": MAX_APPROVAL_FIELD},
                    "action": {"type": "string", "minLength": 1, "maxLength": MAX_APPROVAL_FIELD},
                    "risk": {"type": "string", "minLength": 1, "maxLength": 100},
                    "target": {"type": "string", "minLength": 1, "maxLength": MAX_APPROVAL_FIELD},
                    "summary": {"type": "string", "minLength": 1, "maxLength": MAX_APPROVAL_FIELD},
                    "details": {"type": "string", "maxLength": MAX_APPROVAL_FIELD},
                    "rollback": {"type": "string", "maxLength": MAX_APPROVAL_FIELD},
                    "evidence": {"type": "array", "maxItems": MAX_APPROVAL_LIST, "items": {"type": "string", "minLength": 1, "maxLength": MAX_APPROVAL_FIELD}}
                }, "required": ["title", "action", "risk", "target", "summary"]},
            "durable": {"type": "boolean", "description": "A signoff card that survives a host restart and resumes the group turn when answered."}
        }, "required": ["question"]},
        "annotations": {"readOnlyHint": false, "idempotentHint": false}
    })
}

fn card_data(args: &Value) -> Result<Value> {
    let default_options = ["Allow", "Reject"];
    let raw = match args.get("options").filter(|v| !v.is_null()) {
        Some(value) => value.as_array().ok_or_else(|| anyhow!("options must be an array of strings"))?,
        None if args.get("approval").is_some_and(|value| !value.is_null()) => {
            return card_data_with_options(args, &default_options);
        }
        None => bail!("options must be an array of strings"),
    };
    card_data_with_option_values(args, raw)
}

fn card_data_with_options(args: &Value, defaults: &[&str]) -> Result<Value> {
    let values = defaults.iter().copied().map(Value::from).collect::<Vec<_>>();
    card_data_with_option_values(args, &values)
}

fn card_data_with_option_values(args: &Value, raw: &[Value]) -> Result<Value> {
    let question = args["question"].as_str().unwrap_or_default().trim();
    ensure!(
        !question.is_empty() && question.chars().count() <= MAX_QUESTION,
        "question must have 1 to {MAX_QUESTION} characters"
    );
    let choices = options(raw.iter().map(Value::as_str))?;
    let recommended = match args.get("recommended").filter(|v| !v.is_null()) {
        Some(value) => Some(
            choices
                .iter()
                .position(|c| Some(c.as_str()) == value.as_str())
                .ok_or_else(|| anyhow!("recommended must exactly name an option"))?,
        ),
        None => None,
    };
    if let Some(durable) = args.get("durable").filter(|v| !v.is_null()) {
        ensure!(durable.is_boolean(), "durable must be a boolean");
    }
    let mut data = card(question, &choices, recommended, Answers::OptionsOrOwnWords);
    if let Some(value) = args.get("approval").filter(|v| !v.is_null()) {
        data["approval"] = approval(value)?;
        append_approval_text(&mut data);
    }
    if args.get("durable") == Some(&json!(true)) {
        data["durable"] = true.into();
    }
    Ok(data)
}

fn append_approval_text(data: &mut Value) {
    let text = data["text"].as_str().unwrap_or_default();
    let Some((body, hint)) = [TYPED_HINT, OWN_WORDS_HINT, OPTIONS_HINT]
        .iter()
        .find_map(|hint| text.strip_suffix(hint).map(|body| (body, *hint)))
    else {
        return;
    };
    let approval = &data["approval"];
    let mut details = format!(
        "\n\nApproval: {}\nAction: {}\nRisk: {}\nTarget: {}\nSummary: {}",
        approval["title"].as_str().unwrap_or_default(),
        approval["action"].as_str().unwrap_or_default(),
        approval["risk"].as_str().unwrap_or_default(),
        approval["target"].as_str().unwrap_or_default(),
        approval["summary"].as_str().unwrap_or_default(),
    );
    for (key, label) in [("details", "Details"), ("rollback", "Rollback")] {
        if let Some(value) = approval[key].as_str() {
            let _ = write!(details, "\n{label}: {value}");
        }
    }
    if let Some(evidence) = approval["evidence"].as_array() {
        for item in evidence.iter().filter_map(Value::as_str) {
            let _ = write!(details, "\nEvidence: {item}");
        }
    }
    data["text"] = format!("{body}{details}{hint}").into();
}

/// Structured signoff context, additive to the card's text: the fields the desktop renders, checked so a long or
/// wrongly typed argument can't widen a card or confuse an older client.
fn approval(value: &Value) -> Result<Value> {
    let ensure_value = |key: &str, optional: bool| -> Result<Option<String>> {
        let raw = value.get(key).filter(|v| !v.is_null());
        ensure!(optional || raw.is_some(), "approval.{key} is required");
        let Some(raw) = raw else { return Ok(None) };
        let text = raw.as_str().ok_or_else(|| anyhow!("approval.{key} must be a string"))?.trim();
        ensure!(
            text.chars().count() <= MAX_APPROVAL_FIELD,
            "approval.{key} must have at most {MAX_APPROVAL_FIELD} characters"
        );
        if optional {
            Ok(Some(text.to_owned()))
        } else {
            ensure!(!text.is_empty(), "approval.{key} must have 1 to {MAX_APPROVAL_FIELD} characters");
            Ok(Some(text.to_owned()))
        }
    };
    let mut out = json!({});
    for key in ["title", "action", "risk", "target", "summary"] {
        out[key] = json!(ensure_value(key, false)?.unwrap_or_default());
    }
    ensure!(
        out["risk"]
            .as_str()
            .is_some_and(|risk| ["low", "medium", "high", "critical"].contains(&risk.to_lowercase().as_str())),
        "approval.risk must be low, medium, high or critical"
    );
    out["risk"] = json!(out["risk"].as_str().unwrap_or_default().to_lowercase());
    for key in ["details", "rollback"] {
        if let Some(text) = ensure_value(key, true)? {
            out[key] = json!(text);
        }
    }
    if let Some(raw) = value.get("evidence").filter(|v| !v.is_null()) {
        let items = raw.as_array().ok_or_else(|| anyhow!("approval.evidence must be an array of strings"))?;
        ensure!(items.len() <= MAX_APPROVAL_LIST, "approval.evidence must hold at most {MAX_APPROVAL_LIST} items");
        let mut evidence = Vec::new();
        for item in items {
            let text = item.as_str().ok_or_else(|| anyhow!("approval.evidence must hold strings"))?.trim();
            ensure!(
                !text.is_empty() && text.chars().count() <= MAX_APPROVAL_FIELD,
                "approval.evidence items must have 1 to {MAX_APPROVAL_FIELD} characters"
            );
            evidence.push(text);
        }
        out["evidence"] = json!(evidence);
    }
    Ok(out)
}

/// Whether a card is a durable signoff that must outlive a host restart.
pub fn is_durable(card: &Entry) -> bool {
    card.data["durable"] == true
}

/// Group signoff cards are written to the group's own lane, so their answers resume its turn. A card for another
/// group than the acting member's lane is refused: a member may not ask an unrelated room to sign off.
fn group_signoff(hub: &Hub, bot: &str, args: &Value) -> Result<crate::store::BotConfig> {
    ensure!(args.get("durable") == Some(&json!(true)), "request_decision works only in a bot's own chat");
    let requester = hub.store.bot(bot)?.filter(|r| !r.deleted).ok_or_else(|| anyhow!("unknown bot"))?.config;
    ensure!(requester.is_group_chat(), "request_decision works only in a group's reply thread");
    let member = requester.thread_of.as_deref().ok_or_else(|| anyhow!("not a group reply thread"))?;
    let lane = hub.runtime(bot).lane.ok_or_else(|| anyhow!("no running group turn"))?;
    ensure!(
        crate::chat::group::chats::id(&lane.chat, member) == requester.id,
        "this reply thread does not belong to the active group"
    );
    let group = hub.store.bot(&lane.chat)?.filter(|r| !r.deleted).ok_or_else(|| anyhow!("unknown group"))?.config;
    ensure!(
        group.is_group() && group.members.iter().any(|id| id == member),
        "this reply thread does not belong to the active group"
    );
    Ok(group)
}

/// A card's options, checked: 2 to 12 different strings of 1 to 200 characters (`None`: not a string).
pub(crate) fn options<'a>(raw: impl ExactSizeIterator<Item = Option<&'a str>>) -> Result<Vec<String>> {
    ensure!((2..=MAX_OPTIONS).contains(&raw.len()), "options must hold 2 to {MAX_OPTIONS} different choices");
    let mut choices = Vec::new();
    for value in raw {
        let choice = value.ok_or_else(|| anyhow!("each option must be a string"))?.trim();
        ensure!(!choice.is_empty() && choice.chars().count() <= 200, "each option must have 1 to 200 characters");
        ensure!(
            !choices.iter().any(|old: &String| old.to_lowercase() == choice.to_lowercase()),
            "options must be different"
        );
        choices.push(choice.to_owned());
    }
    Ok(choices)
}

/// What answers a card besides a press on one of its options.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answers {
    /// An option, its number, or the user's own words (`request_decision`; an agent's free-text question has no
    /// options, so only the user's words answer it).
    OptionsOrOwnWords,
    /// Only an option or its number: an agent's question whose answer must be one of them (`agent::elicitation`).
    OptionsOnly,
}

impl Answers {
    /// How a card's text tells a client without buttons to answer.
    fn hint(self, has_options: bool) -> &'static str {
        match (self, has_options) {
            (Self::OptionsOrOwnWords, true) => TYPED_HINT,
            (Self::OptionsOrOwnWords, false) => OWN_WORDS_HINT,
            (Self::OptionsOnly, _) => OPTIONS_HINT,
        }
    }

    /// What a card with `data` takes; a card without the field takes own words, as every card did before it.
    pub fn of(data: &Value) -> Self {
        if data["ownWords"] == false { Self::OptionsOnly } else { Self::OptionsOrOwnWords }
    }
}

/// A pending card's data: the question, its numbered options and the suggested one, and how to answer it in a
/// message, for clients that show only its text.
pub(crate) fn card(question: &str, choices: &[String], recommended: Option<usize>, answers: Answers) -> Value {
    let mut text = question.to_owned();
    for (i, choice) in choices.iter().enumerate() {
        let _ = write!(text, "\n{}. {choice}", i + 1);
    }
    if let Some(choice) = recommended.and_then(|i| choices.get(i)) {
        let _ = write!(text, "\n\nSuggested: {choice}");
    }
    text.push_str(answers.hint(!choices.is_empty()));
    let mut data = json!({"decision": true, "text": text, "question": question, "choices": choices,
        "recommended": recommended, "status": Status::Pending, "selected": Value::Null});
    if answers == Answers::OptionsOnly {
        data["ownWords"] = false.into();
    }
    data
}

/// How a card's text tells a client without buttons to answer it: options or own words, own words alone, options alone.
const TYPED_HINT: &str =
    "\n\nReply with the full option, its number or your own answer. Exact option text takes priority over a number.";
const OWN_WORDS_HINT: &str = "\n\nReply with your answer.";
const OPTIONS_HINT: &str = "\n\nReply with the full option or its number.";

/// A card's data for a card only a press answers (a thread's, in its bot's chat): its text doesn't ask for a typed
/// reply, which would go to the bot in the chat.
pub fn pressed_only(mut data: Value) -> Value {
    let text = data["text"].as_str().unwrap_or_default();
    if let Some(text) = [TYPED_HINT, OWN_WORDS_HINT, OPTIONS_HINT].iter().find_map(|hint| text.strip_suffix(hint)) {
        data["text"] = text.to_owned().into();
    }
    data
}

pub fn is_card(card: &Entry) -> bool {
    card.kind == "notice" && card.data["decision"] == true
}

/// The choice card `id` while a press or reply can still answer it.
pub fn pending_card(store: &Store, id: &str) -> Result<Entry> {
    let card = store.entry(id).filter(is_card).ok_or_else(|| anyhow!("unknown decision card"))?;
    ensure!(Status::of(&card.data) == Some(Status::Pending), "that card is already answered or expired");
    Ok(card)
}

pub fn choices(card: &Entry) -> Vec<String> {
    card.data["choices"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
}

/// Exact text wins, including numeric labels. Only typed replies may also select a one-based position.
pub fn pick(choices: &[String], wanted: &str, numbered: bool) -> Option<String> {
    let wanted = wanted.trim();
    if let Some(choice) = choices.iter().find(|c| c.to_lowercase() == wanted.to_lowercase()) {
        return Some(choice.clone());
    }
    if numbered {
        let i = wanted.parse::<usize>().ok()?.checked_sub(1)?;
        return choices.get(i).cloned();
    }
    None
}

/// Who asked a card's question; the `asker` of `decision_asked`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Asker {
    /// The bot's `request_decision` tool call.
    Tool,
    /// The agent's own question, `elicitation/create` (`agent::elicitation`).
    Agent,
}

/// How the user answered a card; the `via` of `decision_answered` (never which option or the words).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Via {
    /// A press on an option.
    Button,
    /// A typed option or its number.
    Text,
    /// The user's own words, typed instead of an option.
    Custom,
    /// The bot's chat, on the user's word in their message (`answer_thread`'s `forUser`).
    ForUser,
}

impl Via {
    /// Records the answer, content-free; `chat`: where it was given (`BotConfig::chat_kind`: `chat` or `thread`).
    pub fn capture(self, hub: &Hub, chat: &str) {
        analytics::capture(
            hub,
            analytics::Event::DecisionAnswered,
            serde_json::Map::from_iter([("via".into(), json!(self)), ("chat".into(), chat.into())]),
        );
    }
}

/// A press must name an option. A typed reply may also give its number, or else is the user's own words where the
/// card takes them, unless it is empty or a `/command`, which runs as its own message.
fn answer(choices: &[String], answers: Answers, wanted: &str, typed: bool) -> Option<(String, Via)> {
    if let Some(choice) = pick(choices, wanted, typed) {
        return Some((choice, if typed { Via::Text } else { Via::Button }));
    }
    let own = wanted.trim();
    (typed && answers == Answers::OptionsOrOwnWords && !own.is_empty() && crate::market::slash_command(own).is_none())
        .then(|| (own.to_owned(), Via::Custom))
}

/// `answer` on `card`, with its options and what else it takes.
pub fn answer_card(card: &Entry, wanted: &str, typed: bool) -> Option<(String, Via)> {
    answer(&choices(card), Answers::of(&card.data), wanted, typed)
}

/// How long `request_decision` waits for its bot's actor to put the card up: only that actor's queue, well under the
/// 30 s chat-call budget in `mcp.rs`.
const POSTED: Duration = Duration::from_secs(10);

/// `request_decision`: posts the card in the running turn's own chat and returns at once (`{asked: true, note}`).
pub async fn ask(hub: &Arc<Hub>, bot: &str, args: &Value) -> Result<Value> {
    let requester = hub.store.bot(bot)?.filter(|r| !r.deleted).ok_or_else(|| anyhow!("unknown bot"))?.config;
    if requester.is_group_chat() {
        let cfg = group_signoff(hub, bot, args)?;
        let data = card_data(args)?;
        ensure!(data.get("approval").is_some(), "a group signoff needs approval context");
        return ask_group(hub, &cfg, requester.thread_of.as_deref().unwrap_or_default(), data);
    }
    let cfg = requester;
    ensure!(!cfg.is_group(), "request_decision works only in a bot's own chat");
    let rt = hub.runtime(&cfg.id);
    ensure!(rt.lane.is_some_and(|lane| lane.chat == cfg.id), "request_decision works only in your own chat");
    let started_at = rt.started_at.ok_or_else(|| anyhow!("no running turn to ask from"))?;
    let (reply, posted) = tokio::sync::oneshot::channel();
    hub.send_cmd(&cfg.id, Cmd::Ask { data: card_data(args)?, started_at, reply })?;
    let card = tokio::time::timeout(POSTED, posted)
        .await
        .map_err(|_| anyhow!("the bot did not put the card up"))?
        .map_err(|_| anyhow!("the bot stopped before putting the card up"))??;
    let note = if cfg.cards_in_chat() { ASKED_THREAD } else { ASKED };
    Ok(json!({"asked": true, "decisionId": card, "note": note}))
}

/// Posts a group's durable signoff card into its room lane and tells the phone a signature is needed. There is no
/// live waiter: the card is answered by `respond` even after a restart, which then resumes the room's turn.
fn ask_group(hub: &Arc<Hub>, cfg: &crate::store::BotConfig, author: &str, mut data: Value) -> Result<Value> {
    data["durable"] = true.into();
    data["author"] = author.into();
    let question = data["question"].as_str().unwrap_or_default();
    let lane = crate::store::Lane::main(&cfg.id);
    let turn = hub.store.max_turn(&cfg.id);
    let card = hub
        .add_entry(&lane, crate::store::EntryKind::Notice, turn, &data)
        .ok_or_else(|| anyhow!("couldn't save the card"))?;
    hub.set_runtime(&cfg.id, |r| {
        r.status = BotStatus::NeedsYou;
        r.activity = format!("Asks: {question}");
    });
    let ai = data["approval"]["title"].as_str().filter(|s| !s.is_empty()).unwrap_or(question);
    push::notify(
        hub,
        cfg,
        None,
        &cfg.name,
        &codync_agent::acp::truncate(ai, 120),
        AlertKind::NeedsInput,
        AlertSource::Card,
        None,
    );
    analytics::capture(
        hub,
        analytics::Event::DecisionAsked,
        serde_json::Map::from_iter([
            ("options".into(), choices(&card).len().into()),
            ("asker".into(), json!(Asker::Tool)),
        ]),
    );
    Ok(json!({"asked": true, "decisionId": card.id, "cardId": card.id, "note": ASKED_GROUP}))
}

/// An API success means the actor took the answer: to the agent's waiting question, or as the asker's next message.
/// `by`: the outside app that picked it, whose choice is marked as its own (never the user's words).
pub async fn respond(
    hub: &Arc<Hub>,
    entry_id: &str,
    option: &str,
    by: Option<crate::chat::work::external::StartedBy>,
) -> Result<Value> {
    let card = pending_card(&hub.store, entry_id)?;
    // The host's own plan cards: no call waits on them.
    if crate::chat::work::plan::start::is_plan_card(&card) {
        return crate::chat::work::plan::start::answer(hub, &card, option);
    }
    if is_durable(&card) {
        let owner = crate::chat::work::card_actor(&card);
        let (reply, received) = tokio::sync::oneshot::channel();
        if hub
            .send_cmd(
                &owner,
                Cmd::Decision { entry_id: entry_id.to_owned(), choice: option.to_owned(), by: by.clone(), reply },
            )
            .is_ok()
        {
            return tokio::time::timeout(Duration::from_secs(10), received)
                .await
                .map_err(|_| anyhow!("the bot did not acknowledge the choice"))?
                .map_err(|_| anyhow!("the bot stopped before acknowledging the choice"))?;
        }
        return respond_durable(hub, &card, option, by);
    }
    let owner = crate::chat::work::card_actor(&card);
    let (reply, received) = tokio::sync::oneshot::channel();
    hub.send_cmd(&owner, Cmd::Decision { entry_id: entry_id.to_owned(), choice: option.to_owned(), by, reply })?;
    tokio::time::timeout(Duration::from_secs(10), received)
        .await
        .map_err(|_| anyhow!("the bot did not acknowledge the choice"))?
        .map_err(|_| anyhow!("the bot stopped before acknowledging the choice"))?
}

/// A durable card can be answered without a live tool waiter, including after a host restart. A pending-only write
/// makes a second press fail rather than answer twice; in a group, the answer resumes the
/// room turn from the card's own lane.
pub(crate) fn respond_durable(
    hub: &Arc<Hub>,
    card: &Entry,
    option: &str,
    by: Option<crate::chat::work::external::StartedBy>,
) -> Result<Value> {
    let (choice, via) = answer_card(card, option, false).ok_or_else(|| anyhow!("no such option on that card"))?;
    let mut data = card.data.clone();
    mark_answered(&mut data, &choice, None);
    ensure!(hub.answer_pending_decision(&card.id, &data).is_some(), "that card is already answered or expired");
    let readable = data["approval"]["title"]
        .as_str()
        .map_or_else(|| choice.clone(), |title| format!("Approval: {title}\nDecision: {choice}"));
    let mut user = json!({"text": readable, "from": "decision", "decisionId": card.id, "decisionChoice": choice.clone(),
        "status": "sent"});
    if let Some(title) = data["approval"]["title"].as_str() {
        user["decisionTitle"] = title.into();
    }
    if let Some(by) = by {
        by.mark(&mut user, &choice);
    }
    ensure!(
        hub.add_entry(&crate::store::Lane::main(&card.bot_id), crate::store::EntryKind::User, card.turn, &user)
            .is_some(),
        "the approval was saved but its message could not be added"
    );
    let cfg = hub.store.bot(&card.bot_id)?.filter(|r| !r.deleted).map(|r| r.config);
    via.capture(hub, cfg.as_ref().map_or("chat", crate::store::BotConfig::chat_kind));
    let resumed = cfg.as_ref().is_some_and(crate::store::BotConfig::is_group);
    if let Some(cfg) = cfg.filter(crate::store::BotConfig::is_group) {
        hub.set_runtime(&cfg.id, |r| {
            if r.status == BotStatus::NeedsYou {
                r.status = BotStatus::Working;
                r.activity = "Continuing…".into();
            }
        });
        crate::chat::group::start(hub, &cfg, crate::store::Lane::main(&cfg.id));
    }
    Ok(json!({"ok": true, "choice": choice, "resumed": resumed, "durable": true}))
}

/// Why a choice card stopped waiting; the `reason` of `decision_expired` (never the question or its options).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Expiry {
    /// The agent cancelled its question.
    Cancelled,
    /// The user stopped the turn.
    Stopped,
    /// The turn ended with the card unanswered.
    TurnEnded,
    /// The user sent a message the card can't take as an answer: with files or a quote, a `/command`, or call speech
    /// that names no option.
    OtherMessage,
    /// The host restarted while the card waited.
    Restart,
    /// The bot asked a new question while an open card waited.
    AskedAgain,
    /// The thread's task ended or was stopped while its card waited.
    TaskEnded,
}

impl Expiry {
    /// What the agent's waiting question is told.
    pub fn text(self) -> &'static str {
        match self {
            Self::Cancelled => "the call was cancelled",
            Self::Stopped => "the user stopped the turn",
            Self::TurnEnded => "the turn ended",
            Self::OtherMessage => "the user sent a different message",
            Self::Restart => "the host restarted",
            Self::AskedAgain => "the bot asked again",
            Self::TaskEnded => "its task ended",
        }
    }

    /// Records the expiry, content-free.
    pub fn capture(self, hub: &Hub) {
        analytics::capture(
            hub,
            analytics::Event::DecisionExpired,
            serde_json::Map::from_iter([("reason".into(), json!(self))]),
        );
    }
}

pub fn expire(hub: &Hub, entry_id: &str) {
    let Some(mut card) = hub.store.entry(entry_id).filter(is_card) else { return };
    if Status::of(&card.data) == Some(Status::Pending) {
        mark_expired(&mut card.data, "the bot moved on");
        hub.set_entry(entry_id, &card.data);
    }
}

/// Marks a card's data answered with `choice`, also in the text older clients show. `for_user`: the user's message on
/// whose word the bot's chat answered it for them (`answer_thread`'s `forUser`).
pub fn mark_answered(data: &mut Value, choice: &str, for_user: Option<&str>) {
    data["status"] = json!(Status::Answered);
    data["selected"] = choice.into();
    let answered = match for_user {
        Some(message) => {
            data["forUser"] = json!({"message": message});
            "Answered for you"
        }
        None => "Answered",
    };
    append_text(data, &format!("{answered}: {choice}"));
}

/// Why `answer_thread`'s `forUser` finds nothing to answer.
pub const NO_CARD: &str = "that thread has no choice card waiting for the user";

/// Marks a card's data expired, saying why in the text older clients show.
pub fn mark_expired(data: &mut Value, why: &str) {
    data["status"] = json!(Status::Expired);
    append_text(data, &format!("No answer — {why}."));
}

fn append_text(data: &mut Value, line: &str) {
    let text = data["text"].as_str().unwrap_or_default();
    data["text"] = format!("{text}\n\n{line}").into();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_clients_get_notice_text_without_retyping_permission_options() {
        let card = card_data(&json!({"question":"Ship?","options":["Ship","Wait"],"recommended":"Wait"})).unwrap();
        assert_eq!(card["choices"], json!(["Ship", "Wait"]));
        assert!(card.get("options").is_none(), "old phone decoders expect object options");
        assert_eq!(card["recommended"], 1);
        assert!(card["text"].as_str().unwrap().contains("2. Wait"));
        assert_eq!(card["status"], "pending", "the wire value stays lowercase");
    }

    #[test]
    fn structured_approval_is_validated_and_kept_additive() {
        let args = json!({
            "question": "Proceed?", "options": ["Allow", "Reject"], "durable": true,
            "approval": {"title": "Deploy", "action": "Publish release", "risk": "HIGH", "target": "production",
                "summary": "Ship version 1", "rollback": "Restore previous release", "evidence": ["Tests passed"]}
        });
        let data = card_data(&args).unwrap();
        assert_eq!(data["durable"], true);
        assert_eq!(data["approval"]["risk"], "high");
        assert_eq!(data["approval"]["evidence"], json!(["Tests passed"]));
        for expected in [
            "Deploy",
            "Risk: high",
            "Summary: Ship version 1",
            "Rollback: Restore previous release",
            "Evidence: Tests passed",
        ] {
            assert!(data["text"].as_str().unwrap().contains(expected), "{}", data["text"]);
        }
        for approval in [
            json!({"title":"x","action":"y","risk":"extreme","target":"z","summary":"s"}),
            json!({"title":"x","action":"y","risk":"low","target":4,"summary":"s"}),
            json!({"title":"x","action":"y","risk":"low","target":"z","summary":"s","evidence":[""]}),
        ] {
            assert!(card_data(&json!({"question":"?","options":["A","B"],"approval":approval})).is_err());
        }
        assert!(card_data(&json!({"question":"?","options":["A","B"],"durable":"yes"})).is_err());
        let too_long = "x".repeat(MAX_APPROVAL_FIELD + 1);
        assert!(
            card_data(&json!({"question":"Approve?","approval":{
                "title":too_long, "action":"Publish", "risk":"medium", "target":"production", "summary":"Ship it"
            }}))
            .is_err()
        );
        let defaults = card_data(&json!({"question":"Approve?","approval":{
            "title":"Release", "action":"Publish", "risk":"medium", "target":"production", "summary":"Ship it"
        }}))
        .unwrap();
        assert_eq!(defaults["choices"], json!(["Allow", "Reject"]));
    }

    #[test]
    fn numeric_labels_win_and_invalid_numbers_never_choose() {
        let choices = vec!["2".into(), "4".into()];
        assert_eq!(pick(&choices, "2", true), Some("2".into()));
        assert_eq!(pick(&choices, "4", false), Some("4".into()));
        assert_eq!(pick(&choices, "1", true), Some("2".into()));
        for value in ["0", "3", "-1", "", "a"] {
            assert_eq!(pick(&choices, value, true), None);
        }
        assert_eq!(pick(&choices, "1", false), None, "button API accepts labels only");
    }

    #[test]
    fn typed_choices_do_not_guess_partial_text() {
        let choices = vec!["Ship now".into(), "Ship later".into()];
        assert_eq!(pick(&choices, "ship", true), None);
        assert_eq!(pick(&choices, "SHIP NOW", true), Some("Ship now".into()));
        assert_eq!(pick(&choices, "2", true), Some("Ship later".into()));
    }

    #[test]
    fn typed_words_that_name_no_option_are_the_users_own_answer() {
        let choices = vec!["Left".into(), "Right".into()];
        let any = Answers::OptionsOrOwnWords;
        assert_eq!(answer(&choices, any, "Right", false), Some(("Right".into(), Via::Button)));
        assert_eq!(answer(&choices, any, "2", true), Some(("Right".into(), Via::Text)));
        assert_eq!(answer(&choices, any, " Neither, go up ", true), Some(("Neither, go up".into(), Via::Custom)));
        assert_eq!(answer(&choices, any, "Neither", false), None, "a press must name an option");
        for value in ["", "  ", "/pdf merge these", "/compact"] {
            assert_eq!(answer(&choices, any, value, true), None, "{value:?} runs as its own message");
        }
    }

    #[test]
    fn a_card_that_takes_only_its_options_leaves_other_words_to_the_chat() {
        let choices = vec!["Left".into(), "Right".into()];
        let only = Answers::OptionsOnly;
        assert_eq!(answer(&choices, only, "left", true), Some(("Left".into(), Via::Text)));
        assert_eq!(answer(&choices, only, "2", true), Some(("Right".into(), Via::Text)));
        assert_eq!(answer(&choices, only, "Neither, go up", true), None, "own words are an ordinary message");
        let data = card("Which way?", &choices, None, only);
        assert_eq!(data["ownWords"], false);
        assert!(data["text"].as_str().unwrap().ends_with(OPTIONS_HINT));
        assert!(!pressed_only(data)["text"].as_str().unwrap().contains("Reply"));
    }

    #[test]
    fn a_card_without_options_is_answered_in_the_users_own_words() {
        let data = card("What should the release be called?", &[], None, Answers::OptionsOrOwnWords);
        assert_eq!(data["choices"], json!([]));
        assert!(data.get("ownWords").is_none(), "clients and older hosts read a missing field as own words");
        assert!(data["text"].as_str().unwrap().ends_with(OWN_WORDS_HINT));
        let any = Answers::OptionsOrOwnWords;
        assert_eq!(answer(&[], any, "1", true), Some(("1".into(), Via::Custom)), "a number names no option here");
        assert_eq!(answer(&[], any, "Aurora", true), Some(("Aurora".into(), Via::Custom)));
        assert_eq!(answer(&[], any, "Aurora", false), None, "there is nothing to press");
    }

    #[test]
    fn invalid_options_and_recommendations_are_not_silently_changed() {
        for options in [json!(["a"]), json!(["a", "A"]), json!(["a", 4, "b"]), json!(["a", "", "b"]), json!([])] {
            assert!(card_data(&json!({"question":"Q", "options":options})).is_err());
        }
        assert!(card_data(&json!({"question":"Q", "options":["a","b"],"recommended":"c"})).is_err());
        assert!(card_data(&json!({"question":"Q", "options":["a", "b".repeat(201)]})).is_err());
        let options: Vec<_> = (1..=12).map(|i| i.to_string()).collect();
        assert!(card_data(&json!({"question":"Q","options":options})).is_ok());
    }
}
