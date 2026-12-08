//! `/side <question>`: one question about the chat so far, answered off to the side.
//!
//! The bot's room may be busy for an hour on the user's last request, and a question about what it has found so far
//! shouldn't wait in that queue or talk the bot into a new turn. `/side` takes the chat's recent messages as a
//! snapshot. `/side` asks a throwaway agent of the bot's harness (see [`crate::chat::oneshot`]) when that harness
//! can open without tools; every other harness uses a tool-free OpenAI-compatible endpoint (configured fallback or
//! the local Magpie gateway). Nothing is kept: the bot's own turn, session and memory never see it. The same text
//! without the command is an ordinary message. The read-only API used by the apps takes the chat snapshot from the
//! caller, so it answers about a group, a remote bot, or any other harness without writing to the main chat.

pub(crate) mod fallback;

use crate::LockExt;
use crate::agent::bot::NoticeStyle;
use crate::hub::Hub;
use crate::store::{BotConfig, Entry, EntryKind, Lane, Store};
use anyhow::{Result, bail};
use serde_json::json;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::watch;

/// Messages the snapshot shows the side agent: what a long turn has found, not the whole history.
const SNAPSHOT_LINES: i64 = 24;
/// Chars one snapshot line is clipped to: a pasted log shouldn't crowd out the question.
const LINE_CHARS: usize = 2000;
/// Maximum concurrent `/side` jobs per hub.
const MAX_SIDE_JOBS: usize = 4;
const TOO_MANY_SIDE_JOBS: &str = "Too many side questions are running. Try again in a moment.";

struct Inflight {
    run_id: u64,
    cancel: watch::Sender<bool>,
    abort: tokio::task::AbortHandle,
}

struct InflightGuard {
    hub_key: usize,
    bot_id: String,
    run_id: u64,
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        let mut all = inflight_map().locked();
        if let Some(hub_jobs) = all.get_mut(&self.hub_key) {
            if hub_jobs.get(&self.bot_id).is_some_and(|job| job.run_id == self.run_id) {
                hub_jobs.remove(&self.bot_id);
            }
            if hub_jobs.is_empty() {
                all.remove(&self.hub_key);
            }
        }
    }
}

static NEXT_RUN_ID: AtomicU64 = AtomicU64::new(1);
static INFLIGHT: OnceLock<Mutex<HashMap<usize, HashMap<String, Inflight>>>> = OnceLock::new();

fn inflight_map() -> &'static Mutex<HashMap<usize, HashMap<String, Inflight>>> {
    INFLIGHT.get_or_init(|| Mutex::new(HashMap::new()))
}

fn is_current_inflight(hub_key: usize, bot_id: &str, run_id: u64) -> bool {
    inflight_map()
        .locked()
        .get(&hub_key)
        .and_then(|hub_jobs| hub_jobs.get(bot_id))
        .is_some_and(|job| job.run_id == run_id)
}

/// Messages, and chars in each, a read-only side question gets from the app's snapshot.
const READ_ONLY_LINES: usize = 24;
const READ_ONLY_CHARS: usize = 1_200;
/// Earlier side questions a follow-up carries.
const READ_ONLY_HISTORY: usize = 8;

/// One main-conversation message a side question is asked from, as the app read it.
pub struct ContextLine {
    pub who: String,
    pub text: String,
}

/// One answered side question earlier in the same side conversation.
pub struct HistoryTurn {
    pub question: String,
    pub answer: String,
}

/// The question in a `/side` message, or `None` when the text isn't one. `Some("")` is `/side` alone.
/// (`/sidebar` and `/sideswipe` are other commands, and `@bot /side …` is an ordinary message.)
pub fn parse(text: &str) -> Option<&str> {
    let rest = text.trim_start().strip_prefix("/side")?;
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return None;
    }
    Some(rest.trim())
}

/// Answers the saved side question `e` in `cfg`'s chat, or says why there is nothing to answer.
pub fn handle(hub: &Arc<Hub>, cfg: &BotConfig, e: &Entry) {
    let question = e.data["text"].as_str().and_then(parse).unwrap_or_default();
    if cfg.is_group() {
        // A group is several bots in one room with no bot of its own to ask.
        let text = "Side questions work in a bot's own chat, not in a group. Ask the bot you mean directly.";
        notice(hub, cfg, text, NoticeStyle::Info);
    } else if question.is_empty() {
        notice(hub, cfg, "Write a question after `/side`.", NoticeStyle::Info);
    } else {
        // A reply's quote may be older than the snapshot: the side agent needs it to know what "this" is.
        start(hub, cfg, question, e.data["replyTo"]["text"].as_str());
    }
}

/// The chat's last [`SNAPSHOT_LINES`] messages, oldest first: what the side agent and a plan thread opened from the
/// chat (`chat::work::plan`) are shown.
pub fn snapshot(store: &Store, bot_id: &str) -> Result<String> {
    snapshot_of(store, bot_id, SNAPSHOT_LINES)
}

/// The chat's recent messages, oldest first.
fn snapshot_of(store: &Store, bot_id: &str, limit: i64) -> Result<String> {
    let name = store.bot(bot_id)?.map_or_else(|| "Bot".to_owned(), |r| r.config.name);
    let user = EntryKind::User.as_str();
    let lines: Vec<String> = store
        .recent_talk(bot_id, limit)?
        .iter()
        .map(|e| {
            let text = codync_agent::acp::truncate(e.data["text"].as_str().unwrap_or_default().trim(), LINE_CHARS);
            let who = if e.kind == user { "User" } else { name.as_str() };
            format!("{who}: {text}")
        })
        .collect();
    Ok(lines.join("\n"))
}

/// What the side agent is told it is doing, as its system prompt.
const SYSTEM: &str = "\
Answer from the conversation so far, based on progress up to this snapshot. Do not call any tool. If the answer \
needs information that is not in the conversation, say so. Never claim to have done anything.";

/// The side agent's one message: the snapshot, the message the question replies to (if any), then the question.
fn prompt(snapshot: &str, question: &str, quote: Option<&str>) -> String {
    let conversation = if snapshot.trim().is_empty() { "No messages yet." } else { snapshot.trim() };
    let quote = quote.map(str::trim).filter(|q| !q.is_empty()).map_or_else(String::new, |q| {
        format!("The question replies to this message:\n{}\n\n", codync_agent::acp::truncate(q, LINE_CHARS))
    });
    format!("Conversation so far, oldest first:\n\n{conversation}\n\n{quote}Question: {question}")
}

/// A snapshot the app sent, oldest first: deliberate messages only, clipped so a paste-in doesn't crowd out the
/// question. Empty when every line was blank.
fn context_text(context: &[ContextLine]) -> String {
    context
        .iter()
        .rev()
        .take(READ_ONLY_LINES)
        .rev()
        .filter_map(|line| {
            let text = line.text.trim();
            (!text.is_empty()).then(|| {
                let who = line.who.trim();
                let who = if who.is_empty() { "Bot" } else { who };
                format!("{who}: {}", codync_agent::acp::truncate(text, READ_ONLY_CHARS))
            })
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The prompt for a question beside the chat: the main conversation's snapshot, then the earlier side questions so
/// a follow-up can say "that one" and still be understood.
fn side_chat_prompt(snapshot: &str, question: &str, history: &[HistoryTurn]) -> String {
    let conversation = if snapshot.trim().is_empty() { "No messages yet." } else { snapshot.trim() };
    let earlier = history
        .iter()
        .rev()
        .take(READ_ONLY_HISTORY)
        .rev()
        .filter_map(|turn| {
            let question = turn.question.trim();
            let answer = turn.answer.trim();
            (!question.is_empty() && !answer.is_empty()).then(|| {
                format!(
                    "Q: {}\nA: {}",
                    codync_agent::acp::truncate(question, READ_ONLY_CHARS),
                    codync_agent::acp::truncate(answer, READ_ONLY_CHARS)
                )
            })
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    let earlier = if earlier.is_empty() { "No earlier side questions." } else { earlier.as_str() };
    format!(
        "Conversation so far, oldest first:\n\n{conversation}\n\nSide conversation so far, oldest first:\n\n{earlier}\n\nQuestion: {question}"
    )
}

/// Answers one question beside the chat without saving anything: no user entry, no notice, no turn. The app keeps
/// the side conversation and sends the main chat's recent messages as `context`; a follow-up includes the side
/// questions it already answered in `history`. The caller's snapshot is authoritative: the bot need not be local
/// (it may live on another computer), and a group has no single bot to ask, so the answer comes from the tool-free
/// fallback whenever a native tool-free session isn't available.
pub async fn ask_read_only(
    hub: &Arc<Hub>,
    bot_id: &str,
    question: &str,
    context: &[ContextLine],
    history: &[HistoryTurn],
) -> Result<String> {
    ask_read_only_with(hub, bot_id, question, context, history, None).await
}

/// [`ask_read_only`], with an explicit fallback for tests (and any caller that already resolved one). `None`
/// resolves the configured endpoint or the local Magpie gateway.
pub(crate) async fn ask_read_only_with(
    hub: &Arc<Hub>,
    bot_id: &str,
    question: &str,
    context: &[ContextLine],
    history: &[HistoryTurn],
    fallback: Option<fallback::SideFallbackConfig>,
) -> Result<String> {
    let question = codync_agent::acp::truncate(question.trim(), LINE_CHARS);
    if question.is_empty() {
        bail!("Write a question.");
    }
    let row = hub.store.bot(bot_id)?.filter(|r| !r.deleted);
    let backend = row.as_ref().map_or("", |row| row.config.backend.as_str());
    let native = row.as_ref().filter(|row| !row.config.is_group()).is_some_and(|row| {
        crate::chat::oneshot::tool_suppression(&row.config) != crate::chat::oneshot::ToolSuppression::Refuse
    });
    let started = std::time::Instant::now();
    crate::analytics::panel_side_asked(hub, backend);
    let result = async {
        let from_app = context_text(context);
        let snapshot =
            if from_app.is_empty() && row.is_some() { snapshot(&hub.store, bot_id)? } else { from_app };
        let user_prompt = side_chat_prompt(&snapshot, &question, history);
        if native {
            let config = &row.as_ref().expect("native requires a local bot").config;
            match crate::chat::oneshot::one_shot_with(
                hub,
                config,
                SYSTEM,
                &user_prompt,
                crate::chat::oneshot::Tools::Off,
            )
            .await
            {
                Ok(answer) if !answer.trim().is_empty() => return Ok(answer),
                Ok(_) => bail!("The side question got no answer."),
                Err(error) if error.downcast_ref::<crate::chat::oneshot::ToolsCannotBeOff>().is_none() => {
                    return Err(error);
                }
                Err(_) => {}
            }
        }
        let (_cancel_tx, mut cancel_rx) = watch::channel(false);
        match fallback::resolve_read_only_with(fallback, &mut cancel_rx, SYSTEM, &user_prompt).await {
            Ok(answer) if !answer.trim().is_empty() => Ok(answer),
            Ok(_) => bail!("The side question got no answer."),
            Err(error) => Err(error),
        }
    }
    .await;
    let (outcome, ms) = (outcome_of(&result), u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
    crate::analytics::panel_side_answered(hub, backend, outcome, ms);
    result
}

fn outcome_of(result: &Result<String>) -> crate::analytics::SideOutcome {
    match result {
        Ok(answer) if !answer.trim().is_empty() => crate::analytics::SideOutcome::Answered,
        Err(error) if error.to_string().contains("side question needs a tool-free endpoint") => {
            crate::analytics::SideOutcome::Unsupported
        }
        Err(_) | Ok(_) => crate::analytics::SideOutcome::Failed,
    }
}

fn unsupported_for_backend(backend: &str) -> String {
    let name = codync_agent::backends::harness_of(backend).map_or(backend, |h| h.name);
    format!(
        "Side questions without tools aren't supported natively by {name} (only Claude Code and CodeBuddy Code can open tool-free sessions). Set {} to configure an OpenAI-compatible tool-free endpoint, or start Magpie on {}.",
        fallback::ENV_URL,
        fallback::MAGPIE_ENDPOINT
    )
}

/// Answers `question` (a reply to `quote`) in the background, as a notice in `cfg`'s chat: the bot's own turn never sees it.
fn start(hub: &Arc<Hub>, cfg: &BotConfig, question: &str, quote: Option<&str>) {
    start_with_fallback(hub, cfg, question, quote, None);
}

fn start_with_fallback(
    hub: &Arc<Hub>,
    cfg: &BotConfig,
    question: &str,
    quote: Option<&str>,
    fallback_override: Option<Result<Option<fallback::SideFallbackConfig>>>,
) {
    let hub_key = Arc::as_ptr(hub) as usize;
    let run_id = NEXT_RUN_ID.fetch_add(1, Ordering::Relaxed);
    let (cancel_tx, mut cancel_rx) = watch::channel(false);

    let prev = {
        let mut all = inflight_map().locked();
        let hub_jobs = all.entry(hub_key).or_default();
        if !hub_jobs.contains_key(&cfg.id) && hub_jobs.len() >= MAX_SIDE_JOBS {
            drop(all);
            notice(hub, cfg, TOO_MANY_SIDE_JOBS, NoticeStyle::Info);
            return;
        }
        let hub_task = hub.clone();
        let cfg_task = cfg.clone();
        let question = question.to_owned();
        let quote = quote.map(str::to_owned);
        crate::analytics::side_asked(&hub_task, &cfg_task.backend);

        let handle = tokio::spawn(async move {
            let _guard = InflightGuard { hub_key, bot_id: cfg_task.id.clone(), run_id };
            let started = std::time::Instant::now();
            let (text, style, outcome) = match snapshot(&hub_task.store, &cfg_task.id) {
                Err(error) => {
                    tracing::warn!(bot = %cfg_task.id, error = format!("{error:#}"), "side question snapshot failed");
                    (
                        format!("The side question failed: {error:#}"),
                        NoticeStyle::Error,
                        crate::analytics::SideOutcome::Failed,
                    )
                }
                Ok(snapshot_text) => {
                    let user_prompt = prompt(&snapshot_text, &question, quote.as_deref());
                    let native = crate::chat::oneshot::one_shot_with(
                        &hub_task,
                        &cfg_task,
                        SYSTEM,
                        &user_prompt,
                        crate::chat::oneshot::Tools::Off,
                    )
                    .await;
                    match native {
                        Ok(answer) if !answer.trim().is_empty() => {
                            (answer.trim().to_owned(), NoticeStyle::Info, crate::analytics::SideOutcome::Answered)
                        }
                        Ok(_) => (
                            "The side question got no answer.".to_owned(),
                            NoticeStyle::Error,
                            crate::analytics::SideOutcome::Failed,
                        ),
                        Err(error) if error.downcast_ref::<crate::chat::oneshot::ToolsCannotBeOff>().is_some() => {
                            let fallback_cfg = match fallback_override {
                                Some(over) => over,
                                None => fallback::SideFallbackConfig::from_env(),
                            };
                            match fallback_cfg {
                                Ok(Some(fb_cfg)) => {
                                    match fallback::ask_openai_compatible(&fb_cfg, SYSTEM, &user_prompt, &mut cancel_rx)
                                        .await
                                    {
                                        Ok(answer) if !answer.trim().is_empty() => (
                                            format!(
                                                "{}\n\n_(Answered via side fallback: {})_",
                                                answer.trim(),
                                                fb_cfg.model
                                            ),
                                            NoticeStyle::Info,
                                            crate::analytics::SideOutcome::Answered,
                                        ),
                                        Ok(_) => (
                                            "The side question got no answer.".to_owned(),
                                            NoticeStyle::Error,
                                            crate::analytics::SideOutcome::Failed,
                                        ),
                                        Err(err) if err.downcast_ref::<fallback::Cancelled>().is_some() => return,
                                        Err(err) => {
                                            tracing::warn!(
                                                bot = %cfg_task.id,
                                                error = format!("{err:#}"),
                                                "side fallback failed"
                                            );
                                            (
                                                format!("The side question failed: {err:#}"),
                                                NoticeStyle::Error,
                                                crate::analytics::SideOutcome::Failed,
                                            )
                                        }
                                    }
                                }
                                Ok(None) => (
                                    unsupported_for_backend(&cfg_task.backend),
                                    NoticeStyle::Info,
                                    crate::analytics::SideOutcome::Unsupported,
                                ),
                                Err(err) => {
                                    tracing::warn!(
                                        bot = %cfg_task.id,
                                        error = format!("{err:#}"),
                                        "invalid side fallback configuration"
                                    );
                                    (
                                        format!("The side question failed: {err:#}"),
                                        NoticeStyle::Error,
                                        crate::analytics::SideOutcome::Failed,
                                    )
                                }
                            }
                        }
                        Err(error) => {
                            tracing::warn!(bot = %cfg_task.id, error = format!("{error:#}"), "side question failed");
                            (
                                format!("The side question failed: {error:#}"),
                                NoticeStyle::Error,
                                crate::analytics::SideOutcome::Failed,
                            )
                        }
                    }
                }
            };
            if *cancel_rx.borrow() || !is_current_inflight(hub_key, &cfg_task.id, run_id) {
                return;
            }
            let ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            crate::analytics::side_answered(&hub_task, &cfg_task.backend, outcome, ms);
            // The bot (or its chat) may be gone by the time the answer lands.
            if hub_task.store.bot(&cfg_task.id).ok().flatten().is_none_or(|r| r.deleted) {
                return;
            }
            notice(&hub_task, &cfg_task, &text, style);
        });
        hub_jobs.insert(cfg.id.clone(), Inflight { run_id, cancel: cancel_tx, abort: handle.abort_handle() })
    };
    if let Some(prev) = prev {
        let _ = prev.cancel.send(true);
        prev.abort.abort();
    }
}

/// A side notice, in the turn the chat is on (`Store::live_turn`): the running turn's steps stay in view.
fn notice(hub: &Hub, cfg: &BotConfig, text: &str, style: NoticeStyle) {
    let data = json!({"text": text, "style": style, "side": true});
    hub.add_entry(&Lane::main(&cfg.id), EntryKind::Notice, hub.store.live_turn(&cfg.id), &data);
}

#[cfg(test)]
mod tests;
