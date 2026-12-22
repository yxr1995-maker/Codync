//! Versioned task endpoints, never ordinary bot mail. The ledger is the durable outbox and reply waiter.
use super::{Back, Phase, Record, Target, finish, load, start};
use crate::hub::Hub;
use anyhow::{Result, anyhow, ensure};
use codync_network::{Access, Address, AgentKind, Letter, Message, Sent};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;

// '~' is outside the alphabet of bot/session handles, so this cannot alias ordinary bot mail.
const PREFIX: &str = "~group-task-v1~";

pub(crate) fn endpoint(agent: &str) -> String {
    format!("{PREFIX}{agent}")
}
pub(crate) fn is_endpoint(agent: &str) -> bool {
    agent.starts_with(PREFIX)
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Operation {
    Request,
    Result { request: String, phase: Phase },
    Cancel { request: String },
}

pub(super) fn resolve(hub: &Hub, target: &crate::network::Target, source: &str) -> Result<Target> {
    let slot = hub.network.slot(Some(&target.network))?;
    let peer = slot
        .node
        .directory()
        .into_iter()
        .find(|p| p.name == target.address.computer)
        .ok_or_else(|| anyhow!("recipient computer is not in this network"))?;
    ensure!(
        peer.agents.iter().any(|a| a.id == target.address.agent && a.kind == AgentKind::Codync),
        "group delegation targets Codync bots only"
    );
    ensure!(
        peer.agents.iter().any(|a| a.id == endpoint(&target.address.agent) && a.kind == AgentKind::Other),
        "recipient host does not advertise isolated group delegation; nothing was sent"
    );
    let sender = hub.network.handle_of(source).ok_or_else(|| anyhow!("caller has no network address"))?;
    ensure!(
        super::super::recipient_bot(hub, source)?.offered_to_network,
        "a group delegation needs an offered return endpoint"
    );
    Ok(Target::Remote {
        network: target.network.clone(),
        computer: target.address.computer.clone(),
        agent: target.address.agent.clone(),
        sender,
    })
}

fn meta(op: &Operation) -> serde_json::Value {
    json!({"groupDelegationV1": op})
}

pub(super) async fn send_request(hub: &Arc<Hub>, row: &Record) -> Result<()> {
    let Target::Remote { network, computer, agent, sender } = &row.target else { return Ok(()) };
    let slot = hub.network.slot(Some(network))?;
    let mut letter = Letter::new(sender, Address { agent: endpoint(agent), computer: computer.clone() }, &row.brief)
        .meta(meta(&Operation::Request));
    letter.id.clone_from(&row.id);
    // A queued/offline request retains exactly this id and destination on every pump/restart.
    if let Err(error) = slot.node.send(letter).await {
        let error = format!("{error:#}");
        tracing::debug!(error, "isolated group request awaits delivery");
    }
    Ok(())
}

pub(super) async fn send_cancel(hub: &Arc<Hub>, row: &Record) -> Result<()> {
    let Target::Remote { network, computer, agent, sender } = &row.target else { return Ok(()) };
    let slot = hub.network.slot(Some(network))?;
    let mut letter = Letter::new(sender, Address { agent: endpoint(agent), computer: computer.clone() }, "")
        .meta(meta(&Operation::Cancel { request: row.id.clone() }));
    letter.id = format!("{}-cancel", row.id);
    let result = slot.node.send(letter).await;
    if matches!(result, Ok(Sent::Delivered)) {
        super::mark_delivered(hub, &row.id, Phase::Cancelled)?;
    } else if let Err(error) = result {
        let error = format!("{error:#}");
        tracing::debug!(error, "isolated group cancellation awaits delivery");
    }
    Ok(())
}

pub(super) async fn send_result(hub: &Arc<Hub>, row: &Record) -> Result<()> {
    if !row.phase.terminal() || row.delivered {
        return Ok(());
    }
    let Back::Remote { network, computer, sender, recipient } = &row.back else { return Ok(()) };
    let slot = hub.network.slot(Some(network))?;
    let mut letter = Letter::new(
        recipient,
        Address { agent: endpoint(sender), computer: computer.clone() },
        row.result.as_deref().unwrap_or_default(),
    )
    .meta(meta(&Operation::Result { request: row.id.clone(), phase: row.phase }));
    letter.id = format!("{}-result", row.id);
    if matches!(slot.node.send(letter).await, Ok(Sent::Delivered)) {
        super::mark_delivered(hub, &row.id, row.phase)?;
    }
    Ok(())
}

/// Intercepts *all* letters to a task endpoint, including malformed/unknown ones. Never falls through to private mail.
pub(crate) fn take(hub: &Arc<Hub>, network: &str, m: &Message) -> Result<()> {
    let handle = m.to.strip_prefix(PREFIX).ok_or_else(|| anyhow!("not a task endpoint"))?;
    ensure!(m.hops == 0 && m.reply_to.is_none(), "group tasks are single-hop, not private replies");
    let op: Operation = serde_json::from_value(
        m.meta
            .as_ref()
            .and_then(|v| v.get("groupDelegationV1"))
            .cloned()
            .ok_or_else(|| anyhow!("missing group delegation protocol"))?,
    )?;
    match op {
        Operation::Result { request, phase } => {
            ensure!(phase.terminal(), "nonterminal result");
            let row = load(hub, &request)?.ok_or_else(|| anyhow!("unknown group return address"))?;
            ensure!(
                result_matches(&row, network, &m.from.computer, &m.from.agent, handle),
                "result does not match its bound return address"
            );
            receive_result(hub, &request, phase, &m.body)
        }
        Operation::Request | Operation::Cancel { .. } => {
            let slot = hub.network.slot(Some(network))?;
            ensure!(
                m.access == Access::Allow
                    && codync_network::rules::access(
                        &slot.node.rules(),
                        slot.node.default_access(),
                        &m.from.computer,
                        &m.from.agent,
                        handle
                    ) == Access::Allow,
                "this network's recipient rules do not allow isolated delegation"
            );
            ensure!(
                slot.node.directory().iter().any(|p| p.name == m.from.computer
                    && p.agents.iter().any(|a| a.id == m.from.agent && a.kind == AgentKind::Codync)),
                "sender is not an offered Codync bot"
            );
            let bot = hub.network.bot_for(handle).ok_or_else(|| anyhow!("recipient no longer exists"))?;
            super::super::recipient_bot(hub, &bot)?;
            let back = Back::Remote {
                network: network.into(),
                computer: m.from.computer.clone(),
                sender: m.from.agent.clone(),
                recipient: m.to.clone(),
            };
            let (id, cancelled) = match op {
                Operation::Cancel { request } => (request, true),
                _ => (m.id.clone(), false),
            };
            ensure!(id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()), "invalid task identity");
            if cancelled {
                receive_cancel(hub, &id, &back, &bot)?;
                return Ok(());
            }
            let row = Record {
                id,
                back,
                target: Target::Local { bot },
                brief: m.body.clone(),
                phase: Phase::Queued,
                result: None,
                created_at: crate::store::now_ms(),
                delivered: false,
            };
            if save_request(hub, &row)? == RequestDisposition::Start {
                let hub = hub.clone();
                tokio::spawn(async move {
                    if let Err(error) = start(&hub, row).await {
                        tracing::warn!(error = format!("{error:#}"), "couldn't start isolated remote task");
                    }
                });
            }
            Ok(())
        }
    }
}

pub(super) fn receive_result(hub: &Hub, request: &str, phase: Phase, body: &str) -> Result<()> {
    ensure!(phase.terminal(), "nonterminal result");
    super::super::check_message(body)?;
    finish(hub, request, phase, body)?;
    super::mark_delivered(hub, request, phase)?;
    Ok(())
}

fn result_matches(row: &Record, network: &str, computer: &str, agent: &str, sender: &str) -> bool {
    matches!(&row.target, Target::Remote { network: bound_network, computer: bound_computer, agent: bound_agent, sender: bound_sender }
        if bound_network == network && bound_computer == computer && endpoint(bound_agent) == agent && bound_sender == sender)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RequestDisposition {
    Start,
    Duplicate,
}

/// Validate the complete incoming body before comparing it with a saved request.
pub(super) fn request_disposition(body: &str, existing: Option<&Record>) -> Result<RequestDisposition> {
    super::super::check_message(body)?;
    if let Some(existing) = existing {
        ensure!(existing.brief == body, "group task body changed after it was saved");
        Ok(RequestDisposition::Duplicate)
    } else {
        Ok(RequestDisposition::Start)
    }
}

fn validate_request_conflict(candidate: &Record, existing: &Record) -> Result<RequestDisposition> {
    ensure!(
        existing.back == candidate.back && existing.target == candidate.target,
        "request identity is already bound"
    );
    request_disposition(&candidate.brief, Some(existing))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CancelDisposition {
    Tombstone,
    Finish,
    AlreadyTerminal,
}

/// Cancellation is keyed by task identity and deliberately never compares the request brief.
pub(super) fn cancel_disposition(existing: Option<&Record>) -> CancelDisposition {
    match existing {
        None => CancelDisposition::Tombstone,
        Some(row) if row.phase.terminal() => CancelDisposition::AlreadyTerminal,
        Some(_) => CancelDisposition::Finish,
    }
}

pub(super) fn receive_cancel(hub: &Hub, id: &str, back: &Back, bot: &str) -> Result<()> {
    let target = Target::Local { bot: bot.to_owned() };
    let changed = hub.store.with_immediate(|tx| {
        let old =
            tx.query_row("SELECT v FROM kv WHERE k = ?1", [super::key(id)], |r| r.get::<_, String>(0)).optional()?;
        let Some(old) = old else {
            let row = tombstone(id, back.clone(), bot.to_owned());
            if tx.execute(
                "INSERT OR IGNORE INTO kv(k, v) VALUES (?1, ?2)",
                (super::key(id), serde_json::to_string(&row)?),
            )? == 1
            {
                return Ok(None);
            }
            // A uniqueness race must still validate the stored winner before changing it.
            let winner: String = tx.query_row("SELECT v FROM kv WHERE k = ?1", [super::key(id)], |r| r.get(0))?;
            let mut row: Record = serde_json::from_str(&winner)?;
            ensure!(row.back == *back && row.target == target, "request identity is already bound");
            if cancel_disposition(Some(&row)) != CancelDisposition::Finish {
                return Ok(None);
            }
            row.phase = Phase::Cancelled;
            row.result = Some("Cancelled. Partial work may have happened.".into());
            ensure!(
                tx.execute(
                    "UPDATE kv SET v = ?3 WHERE k = ?1 AND v = ?2",
                    rusqlite::params![super::key(id), winner, serde_json::to_string(&row)?]
                )? == 1,
                "group task changed while cancellation was saved"
            );
            return Ok(Some(row));
        };
        let mut row: Record = serde_json::from_str(&old)?;
        ensure!(row.back == *back && row.target == target, "request identity is already bound");
        if cancel_disposition(Some(&row)) != CancelDisposition::Finish {
            return Ok(None);
        }
        row.phase = Phase::Cancelled;
        row.result = Some("Cancelled. Partial work may have happened.".into());
        ensure!(
            tx.execute(
                "UPDATE kv SET v = ?3 WHERE k = ?1 AND v = ?2",
                rusqlite::params![super::key(id), old, serde_json::to_string(&row)?]
            )? == 1,
            "group task changed while cancellation was saved"
        );
        Ok(Some(row))
    })?;
    if let Some(row) = changed {
        if row.phase == Phase::Cancelled && matches!(row.target, Target::Local { .. }) {
            let request_id = row.id.clone();
            tokio::spawn(async move {
                crate::chat::oneshot::stop_delegation(&request_id).await;
            });
        }
        super::publish(hub, &row)?;
        super::track(hub, "cancelled", super::route(&row), "none");
    }
    Ok(())
}

pub(super) fn save_request(hub: &Hub, row: &Record) -> Result<RequestDisposition> {
    // Check the entire wire body before any lookup or comparison with the saved brief.
    let initial = request_disposition(&row.brief, None)?;
    debug_assert_eq!(initial, RequestDisposition::Start);
    hub.store.with_immediate(|tx| {
        let old = tx
            .query_row("SELECT v FROM kv WHERE k = ?1", [super::key(&row.id)], |r| r.get::<_, String>(0))
            .optional()?;
        if let Some(old) = old {
            let existing: Record = serde_json::from_str(&old)?;
            return validate_request_conflict(row, &existing);
        }

        if tx.execute(
            "INSERT OR IGNORE INTO kv(k, v) VALUES (?1, ?2)",
            (super::key(&row.id), serde_json::to_string(row)?),
        )? == 1
        {
            return Ok(RequestDisposition::Start);
        }

        // If an insert loses a uniqueness race, read and validate the winner instead of trusting its own candidate.
        let winner: String = tx.query_row("SELECT v FROM kv WHERE k = ?1", [super::key(&row.id)], |r| r.get(0))?;
        let winner: Record = serde_json::from_str(&winner)?;
        validate_request_conflict(row, &winner)
    })
}

fn tombstone(id: &str, back: Back, bot: String) -> Record {
    Record {
        id: id.into(),
        back,
        target: Target::Local { bot },
        brief: String::new(),
        phase: Phase::Cancelled,
        result: Some("Cancelled before execution.".into()),
        created_at: crate::store::now_ms(),
        delivered: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn result_binding_requires_network_computer_agent_sender_and_remote_target() {
        let row = base_record();
        assert!(result_matches(&row, "net", "computer", "~group-task-v1~bot", "sender"));
        assert!(!result_matches(&row, "other-net", "computer", "~group-task-v1~bot", "sender"));
        assert!(!result_matches(&row, "net", "other-computer", "~group-task-v1~bot", "sender"));
        assert!(!result_matches(&row, "net", "computer", "~group-task-v1~other", "sender"));
        assert!(!result_matches(&row, "net", "computer", "~group-task-v1~bot", "other-sender"));

        let mut local = row;
        local.target = Target::Local { bot: "bot".into() };
        assert!(!result_matches(&local, "net", "computer", "~group-task-v1~bot", "sender"));
    }

    #[test]
    fn changed_request_body_is_rejected_after_validating_the_whole_body() {
        let saved = base_record();
        assert_eq!(request_disposition(&saved.brief, Some(&saved)).unwrap(), RequestDisposition::Duplicate);
        assert_eq!(
            request_disposition("a new task", Some(&saved)).unwrap_err().to_string(),
            "group task body changed after it was saved"
        );
        assert!(request_disposition("", Some(&saved)).is_err());
        let oversized = "x".repeat(super::super::super::MAX_MESSAGE_BYTES + 1);
        assert!(request_disposition(&oversized, None).is_err());
    }

    #[test]
    fn cancel_delivery_is_retried_only_until_marked_delivered() {
        let mut row = base_record();
        row.phase = Phase::Cancelled;
        assert!(super::super::cancel_pending(&row));
        row.delivered = true;
        assert!(!super::super::cancel_pending(&row));
        row.target = Target::Local { bot: "bot".into() };
        row.delivered = false;
        assert!(!super::super::cancel_pending(&row));
    }

    #[test]
    fn cancel_does_not_compare_the_request_brief() {
        let saved = base_record();
        let cancelled = tombstone(&saved.id, saved.back.clone(), "bot".into());
        assert_eq!(cancel_disposition(Some(&saved)), CancelDisposition::Finish);
        assert_eq!(cancel_disposition(Some(&cancelled)), CancelDisposition::AlreadyTerminal);
        assert_eq!(cancel_disposition(None), CancelDisposition::Tombstone);
    }

    #[test]
    fn winner_validation_rejects_changed_body_and_binding() {
        let winner = base_record();
        let mut candidate = winner.clone();
        candidate.brief = "changed task".into();
        assert_eq!(
            validate_request_conflict(&candidate, &winner).unwrap_err().to_string(),
            "group task body changed after it was saved"
        );
        let mut rebound = winner.clone();
        rebound.target = Target::Local { bot: "other".into() };
        assert_eq!(
            validate_request_conflict(&rebound, &winner).unwrap_err().to_string(),
            "request identity is already bound"
        );
        let mut reconnected = winner.clone();
        reconnected.target = Target::Remote {
            network: "other".into(),
            computer: "computer".into(),
            agent: "bot".into(),
            sender: "sender".into(),
        };
        assert_eq!(
            validate_request_conflict(&reconnected, &winner).unwrap_err().to_string(),
            "request identity is already bound"
        );
        let mut changed_return = winner.clone();
        changed_return.back = Back::Remote {
            network: "other".into(),
            computer: "computer".into(),
            sender: "sender".into(),
            recipient: endpoint("bot"),
        };
        assert_eq!(
            validate_request_conflict(&changed_return, &winner).unwrap_err().to_string(),
            "request identity is already bound"
        );
        assert_eq!(validate_request_conflict(&winner, &winner).unwrap(), RequestDisposition::Duplicate);
    }

    fn base_record() -> Record {
        Record {
            id: "0123456789abcdef0123456789abcdef".into(),
            back: Back::Remote {
                network: "net".into(),
                computer: "computer".into(),
                sender: "sender".into(),
                recipient: "~group-task-v1~bot".into(),
            },
            target: Target::Remote {
                network: "net".into(),
                computer: "computer".into(),
                agent: "bot".into(),
                sender: "sender".into(),
            },
            brief: "self-contained task".into(),
            phase: Phase::Queued,
            result: None,
            created_at: 0,
            delivered: false,
        }
    }
}
