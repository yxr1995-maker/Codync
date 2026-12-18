//! Zero-DDL persistence for skill proposals, workflow drafts, and pattern repeat counts using `kv`.

use super::model::{DraftStatus, ProposalStatus, SkillProposal, WorkflowDraft};
use super::redact::validate_record_id;
use crate::store::Store;
use anyhow::Result;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const SKILL_PREFIX: &str = "distill:skill:";
const WORKFLOW_PREFIX: &str = "distill:workflow:";
const PATTERNS_KEY: &str = "distill:patterns";
const MAX_PATTERNS: usize = 500;
const MAX_TASKS_PER_PATTERN: usize = 50;
const MAX_RECORDS_PER_BUCKET: usize = 200;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PatternEntry {
    task_ids: Vec<String>,
    last_seen_at: i64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PatternIndex {
    entries: BTreeMap<String, PatternEntry>,
}

fn kv_read_tx(tx: &rusqlite::Transaction<'_>, k: &str) -> Result<Option<String>> {
    Ok(tx.query_row("SELECT v FROM kv WHERE k = ?", [k], |r| r.get(0)).optional()?)
}

fn kv_write_tx(tx: &rusqlite::Transaction<'_>, k: &str, v: &str) -> Result<()> {
    tx.execute("INSERT INTO kv(k, v) VALUES(?1, ?2) ON CONFLICT(k) DO UPDATE SET v = ?2", params![k, v])?;
    Ok(())
}

/// Records `task_id` under `fingerprint` if unseen and returns the count of **prior** distinct tasks
/// that matched this fingerprint. Re-running the same `task_id` is idempotent.
pub fn record_pattern_and_prior_count(store: &Store, fingerprint: &str, task_id: &str, now: i64) -> Result<u32> {
    store.with_immediate(|tx| {
        let raw = kv_read_tx(tx, PATTERNS_KEY)?;
        let mut index: PatternIndex = raw.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        let entry = index.entries.entry(fingerprint.to_owned()).or_default();
        let prior = entry.task_ids.iter().filter(|id| id.as_str() != task_id).count();
        let prior_u32 = u32::try_from(prior).unwrap_or(u32::MAX);
        if !entry.task_ids.iter().any(|id| id == task_id) {
            entry.task_ids.push(task_id.to_owned());
            if entry.task_ids.len() > MAX_TASKS_PER_PATTERN {
                let extra = entry.task_ids.len() - MAX_TASKS_PER_PATTERN;
                entry.task_ids.drain(0..extra);
            }
        }
        entry.last_seen_at = now;
        if index.entries.len() > MAX_PATTERNS {
            let mut by_age: Vec<(String, i64)> =
                index.entries.iter().map(|(k, v)| (k.clone(), v.last_seen_at)).collect();
            by_age.sort_by_key(|(_, ts)| *ts);
            let remove_count = by_age.len().saturating_sub(MAX_PATTERNS);
            for (k, _) in by_age.into_iter().take(remove_count) {
                if k != fingerprint {
                    index.entries.remove(&k);
                }
            }
        }
        kv_write_tx(tx, PATTERNS_KEY, &serde_json::to_string(&index)?)?;
        Ok(prior_u32)
    })
}

pub fn save_skill_proposal(store: &Store, proposal: &SkillProposal) -> Result<()> {
    validate_record_id(&proposal.id)?;
    let key = format!("{SKILL_PREFIX}{}", proposal.id);
    let json = serde_json::to_string(proposal)?;
    store.with_immediate(|tx| {
        kv_write_tx(tx, &key, &json)?;
        Ok(())
    })?;
    prune_skill_proposals(store)
}

pub fn get_skill_proposal(store: &Store, id: &str) -> Result<Option<SkillProposal>> {
    validate_record_id(id)?;
    let Some(raw) = store.kv_read(&format!("{SKILL_PREFIX}{id}"))? else {
        return Ok(None);
    };
    Ok(Some(serde_json::from_str(&raw)?))
}

pub fn list_skill_proposals(store: &Store) -> Result<Vec<SkillProposal>> {
    let mut out = Vec::new();
    for key in store.kv_prefix(SKILL_PREFIX) {
        if let Some(raw) = store.kv_read(&key)?
            && let Ok(item) = serde_json::from_str::<SkillProposal>(&raw)
        {
            out.push(item);
        }
    }
    out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| a.id.cmp(&b.id)));
    Ok(out)
}

pub fn delete_skill_proposal(store: &Store, id: &str) -> Result<()> {
    validate_record_id(id)?;
    store.kv_delete(&format!("{SKILL_PREFIX}{id}"))
}

pub fn find_pending_skill_proposal_by_task(store: &Store, task_id: &str) -> Result<Option<SkillProposal>> {
    Ok(list_skill_proposals(store)?
        .into_iter()
        .find(|p| p.source_task_id == task_id && p.status == ProposalStatus::Pending))
}

pub fn save_workflow_draft(store: &Store, draft: &WorkflowDraft) -> Result<()> {
    validate_record_id(&draft.id)?;
    let key = format!("{WORKFLOW_PREFIX}{}", draft.id);
    let json = serde_json::to_string(draft)?;
    store.with_immediate(|tx| {
        kv_write_tx(tx, &key, &json)?;
        Ok(())
    })?;
    prune_workflow_drafts(store)
}

pub fn get_workflow_draft(store: &Store, id: &str) -> Result<Option<WorkflowDraft>> {
    validate_record_id(id)?;
    let Some(raw) = store.kv_read(&format!("{WORKFLOW_PREFIX}{id}"))? else {
        return Ok(None);
    };
    Ok(Some(serde_json::from_str(&raw)?))
}

pub fn list_workflow_drafts(store: &Store) -> Result<Vec<WorkflowDraft>> {
    let mut out = Vec::new();
    for key in store.kv_prefix(WORKFLOW_PREFIX) {
        if let Some(raw) = store.kv_read(&key)?
            && let Ok(item) = serde_json::from_str::<WorkflowDraft>(&raw)
        {
            out.push(item);
        }
    }
    out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| a.id.cmp(&b.id)));
    Ok(out)
}

pub fn delete_workflow_draft(store: &Store, id: &str) -> Result<()> {
    validate_record_id(id)?;
    store.kv_delete(&format!("{WORKFLOW_PREFIX}{id}"))
}

pub fn find_open_workflow_draft_by_task(store: &Store, task_id: &str) -> Result<Option<WorkflowDraft>> {
    Ok(list_workflow_drafts(store)?.into_iter().find(|d| d.source_task_id == task_id && d.status == DraftStatus::Draft))
}

fn prune_skill_proposals(store: &Store) -> Result<()> {
    let mut items = list_skill_proposals(store)?;
    if items.len() <= MAX_RECORDS_PER_BUCKET {
        return Ok(());
    }
    items.sort_by(|a, b| {
        let a_pending = usize::from(a.status == ProposalStatus::Pending);
        let b_pending = usize::from(b.status == ProposalStatus::Pending);
        a_pending.cmp(&b_pending).then_with(|| a.updated_at.cmp(&b.updated_at))
    });
    let excess = items.len().saturating_sub(MAX_RECORDS_PER_BUCKET);
    for item in items.into_iter().take(excess) {
        let _ = delete_skill_proposal(store, &item.id);
    }
    Ok(())
}

fn prune_workflow_drafts(store: &Store) -> Result<()> {
    let mut items = list_workflow_drafts(store)?;
    if items.len() <= MAX_RECORDS_PER_BUCKET {
        return Ok(());
    }
    items.sort_by(|a, b| {
        let a_draft = usize::from(a.status == DraftStatus::Draft);
        let b_draft = usize::from(b.status == DraftStatus::Draft);
        a_draft.cmp(&b_draft).then_with(|| a.updated_at.cmp(&b.updated_at))
    });
    let excess = items.len().saturating_sub(MAX_RECORDS_PER_BUCKET);
    for item in items.into_iter().take(excess) {
        let _ = delete_workflow_draft(store, &item.id);
    }
    Ok(())
}
