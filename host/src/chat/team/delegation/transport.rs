//! Versioned task endpoints, never ordinary bot mail. The ledger is the durable outbox and reply waiter.
use super::{Back, Phase, Record, Target, change, finish, load, save_new, start};
use crate::hub::Hub;
use anyhow::{Result, anyhow, ensure};
use codync_network::{Access, Address, AgentKind, Letter, Message, Sent};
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

fn meta(op: Operation) -> serde_json::Value {
    json!({"groupDelegationV1": op})
}

pub(super) async fn send_request(hub: &Arc<Hub>, row: &Record) -> Result<()> {
    let Target::Remote { network, computer, agent, sender } = &row.target else { return Ok(()) };
    let slot = hub.network.slot(Some(network))?;
    let mut letter = Letter::new(sender, Address { agent: endpoint(agent), computer: computer.clone() }, &row.brief)
        .meta(meta(Operation::Request));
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
        .meta(meta(Operation::Cancel { request: row.id.clone() }));
    letter.id = format!("{}-cancel", row.id);
    let result = slot.node.send(letter).await;
    if let Err(error) = result {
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
    .meta(meta(Operation::Result { request: row.id.clone(), phase: row.phase }));
    letter.id = format!("{}-result", row.id);
    if matches!(slot.node.send(letter).await, Ok(Sent::Delivered)) {
        change(hub, &row.id, |r| {
            r.delivered = true;
            true
        })?;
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
                matches!(&row.target, Target::Remote { network: n, computer, agent, sender }
                if n == network && computer == &m.from.computer && endpoint(agent) == m.from.agent && sender == handle),
                "result does not match its bound return address"
            );
            finish(hub, &request, phase, &m.body)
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
            if let Some(row) = load(hub, &id)? {
                ensure!(row.back == back && row.target == (Target::Local { bot }), "request identity is already bound");
                if cancelled && !row.phase.terminal() {
                    finish(hub, &id, Phase::Cancelled, "Cancelled. Partial work may have happened.")?;
                }
                return Ok(());
            }
            if !cancelled {
                super::super::check_message(&m.body)?;
            }
            let row = Record {
                id,
                back,
                target: Target::Local { bot },
                brief: if cancelled { String::new() } else { m.body.clone() },
                phase: if cancelled { Phase::Cancelled } else { Phase::Queued },
                result: cancelled.then(|| "Cancelled before execution.".into()),
                created_at: crate::store::now_ms(),
                delivered: false,
            };
            // A cancellation arriving first leaves a tombstone; a delayed request cannot start it again.
            if save_new(hub, &row)? && !cancelled {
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
