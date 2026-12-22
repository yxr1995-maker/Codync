//! Admission helpers for idempotent group requests and active private-request cycles.

use crate::analytics::{self, Event};
use crate::hub::Hub;
use crate::store::Entry;
use anyhow::{Result, anyhow, bail};
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};
use std::collections::{HashMap, VecDeque};

const REQUEST_ID_MAX_BYTES: usize = 256;
const ID_DOMAIN: &[u8] = b"codync/group-request-id/v1\0";
const FINGERPRINT_DOMAIN: &[u8] = b"codync/group-request-payload/v1\0";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Request {
    pub(crate) id: String,
    pub(crate) fingerprint: String,
}

pub(crate) fn request(args: &Value, caller: &str, group_id: &str, message: &str) -> Result<Option<Request>> {
    let Some(raw) = args.get("requestId") else {
        return Ok(None);
    };
    let Some(raw) = raw.as_str() else {
        bail!("requestId must be a nonempty string");
    };
    let id = raw.trim();
    if id.is_empty() || id.len() > REQUEST_ID_MAX_BYTES {
        bail!("requestId must be a nonempty string of at most {REQUEST_ID_MAX_BYTES} bytes");
    }
    let mentions = match args.get("mentions").filter(|value| !value.is_null()) {
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::trim)
                    .map(str::to_owned)
                    .ok_or_else(|| anyhow!("mentions must contain only strings"))
            })
            .collect::<Result<Vec<_>>>()?,
        Some(_) => bail!("mentions must be an array"),
        None => Vec::new(),
    };
    let payload = json!({"message": message, "mentions": mentions});
    Ok(Some(Request {
        id: scoped_id(caller, group_id, id),
        fingerprint: digest(FINGERPRINT_DOMAIN, &serde_json::to_vec(&payload)?),
    }))
}

fn scoped_id(caller: &str, group_id: &str, request_id: &str) -> String {
    let payload = serde_json::to_vec(&[caller, group_id, request_id]).unwrap_or_default();
    digest(ID_DOMAIN, &payload)
}

fn digest(domain: &[u8], payload: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update(payload);
    crate::chat::files::digest_hex(&hasher.finalize())
}

pub(crate) fn stored(hub: &Hub, id: &str, fingerprint: &str) -> Result<Option<(Entry, Value)>> {
    let Some(entry) = hub.store.entry(id) else {
        return Ok(None);
    };
    let Some(marker) = entry.data.get("groupRequest") else {
        bail!("group request key is already in use");
    };
    if marker.get("fingerprint").and_then(Value::as_str) != Some(fingerprint) {
        return Err(conflict(hub));
    }
    let receipt = marker.get("receipt").cloned().ok_or_else(|| anyhow!("stored group request is incomplete"))?;
    Ok(Some((entry, receipt)))
}

pub(crate) fn response(entry: &Entry, receipt: &Value) -> Result<Value> {
    let mut response =
        receipt.as_object().cloned().ok_or_else(|| anyhow!("stored group request receipt is invalid"))?;
    response.insert("entryId".into(), entry.id.clone().into());
    response.insert("seq".into(), entry.seq.into());
    Ok(Value::Object(response))
}

pub(crate) fn capture(hub: &Hub, outcome: &'static str) {
    analytics::capture(hub, Event::GroupRequestAdmitted, Map::from_iter([(String::from("outcome"), outcome.into())]));
}

pub(crate) fn capture_request(hub: &Hub, scoped: bool, outcome: &'static str) {
    if scoped {
        capture(hub, outcome);
    }
}

pub(crate) fn admission_guard<'a>(
    hub: &'a Hub,
    caller: &str,
    targets: &[String],
) -> Result<Option<std::sync::MutexGuard<'a, ()>>> {
    let guard = crate::chat::work::request_wait::admission_lock(hub);
    Ok((!would_cycle(hub, caller, targets)?).then_some(guard))
}

pub(crate) fn marker(request: &Request, receipt: &Value) -> Value {
    json!({"fingerprint": request.fingerprint, "receipt": receipt})
}

pub(crate) fn conflict(hub: &Hub) -> anyhow::Error {
    capture(hub, "conflict");
    anyhow!("requestId was already used with different message data")
}

/// Reject a target before alias resolution when it is an explicit placeholder or malformed token.
pub(crate) fn validate_raw_target(raw: &str) -> Result<()> {
    let token = raw.trim().trim_start_matches('@').trim();
    if token.is_empty()
        || ["master", "unknown", "(unknown)"].iter().any(|placeholder| token.eq_ignore_ascii_case(placeholder))
    {
        bail!("mention target is not a group member; use a member ID, name, or all");
    }
    Ok(())
}

/// Returns true when an active persisted private request already has a path from `target` to `caller`.
/// Group room posts intentionally do not appear here: a completed post must not become a permanent edge.
pub(crate) fn would_cycle(hub: &Hub, caller: &str, targets: &[String]) -> Result<bool> {
    let mut edges: HashMap<String, Vec<String>> = HashMap::new();
    for entry in hub.store.open_requests()? {
        let Some(request) = entry.data.get("request") else { continue };
        let (Some(from), Some(to)) =
            (request.get("from").and_then(Value::as_str), request.get("to").and_then(Value::as_str))
        else {
            continue;
        };
        edges.entry(from.to_ascii_lowercase()).or_default().push(to.to_ascii_lowercase());
    }

    let caller_aliases = crate::chat::team::local_bot_aliases(hub, caller);
    let caller = caller.to_ascii_lowercase();
    for target in targets {
        let mut queue = VecDeque::from([target.to_ascii_lowercase()]);
        let mut seen = std::collections::HashSet::new();
        while let Some(node) = queue.pop_front() {
            if !seen.insert(node.clone()) {
                continue;
            }
            if node == caller || caller_aliases.iter().any(|alias| alias == &node) {
                return Ok(true);
            }
            queue.extend(edges.get(&node).into_iter().flatten().cloned());
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoped_identity_and_fingerprint_are_stable_and_scoped() {
        let a = request(&json!({"requestId":" r1 ","mentions":[" @Bob "]}), "a", "g", "hello").unwrap().unwrap();
        let same = request(&json!({"requestId":"r1","mentions":[" @Bob "]}), "a", "g", "hello").unwrap().unwrap();
        let other_caller =
            request(&json!({"requestId":"r1","mentions":[" @Bob "]}), "b", "g", "hello").unwrap().unwrap();
        let other_payload =
            request(&json!({"requestId":"r1","mentions":[" @Bob "]}), "a", "g", "hello!").unwrap().unwrap();
        assert_eq!(a, same);
        assert_ne!(a.id, other_caller.id);
        assert_ne!(a.fingerprint, other_payload.fingerprint);
    }

    #[test]
    fn rejects_placeholders_but_allows_display_name_resolution() {
        for target in ["", "master", "unknown", "(unknown)"] {
            assert!(validate_raw_target(target).is_err(), "{target:?}");
        }
        assert!(validate_raw_target("Bob Smith").is_ok());
        assert!(validate_raw_target("@Bob").is_ok());
        assert!(validate_raw_target("all").is_ok());
    }
}
