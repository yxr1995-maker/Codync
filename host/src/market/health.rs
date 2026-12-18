//! How a remote connector's last connection went: `ok`, `rejected` (its server refused the credential, or its sign-in
//! ended) or `failed` (anything else). The `codync-host mcp remote` bridge reports what its server answered
//! (`connectorHealth`), only when that differs from what's recorded; signing in or replacing a key clears it. Kept in
//! the plain key-value table, never the vault: it holds no secret, and its error is written here from a status code,
//! never from text a server or the bridge sent.

use super::Connector;
use crate::LockExt;
use crate::store::Store;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Mutex;

const SLOT: &str = "connector_health";
/// Per connector, how many times its outcome was cleared (a sign-in, new keys): see [`epoch`].
const EPOCH_SLOT: &str = "connector_health_epoch";

/// What a connection came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Ok,
    /// The server refused the credential (401/403 after a fresh token), or the sign-in ended: it needs Reconnect.
    Rejected,
    /// Anything else: the server was down, unreachable or answered an error.
    Failed,
}

/// One connector's last outcome. `revision`: the connection it was about; one from before an edit is not shown.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Health {
    pub state: State,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Unix seconds.
    pub at: u64,
    #[serde(default)]
    pub revision: String,
}

impl Health {
    /// What clients see.
    pub fn public(&self) -> Value {
        json!({"state": self.state, "status": self.status, "error": self.error, "at": self.at})
    }
}

/// A change `record` made: the state before (none: nothing recorded) and now.
#[derive(Debug, PartialEq, Eq)]
pub struct Change {
    pub from: Option<State>,
    pub to: State,
}

/// One read-modify-write at a time.
static LOCK: Mutex<()> = Mutex::new(());

fn all(store: &Store) -> BTreeMap<String, Health> {
    store.kv_get_json(SLOT).unwrap_or_default()
}

/// `c`'s outcome, when it's about its current connection.
pub fn of(store: &Store, c: &Connector) -> Option<Health> {
    all(store).remove(&c.id).filter(|h| h.revision == c.auth_revision)
}

/// The words for an outcome: written here, so no server's text (or a URL with a key in it) is ever shown.
fn words(state: State, status: Option<u16>) -> Option<String> {
    let status = status.map(|s| reqwest::StatusCode::from_u16(s).map_or_else(|_| s.to_string(), |s| s.to_string()));
    match (state, status) {
        (State::Ok, _) => None,
        (State::Rejected, Some(status)) => Some(format!("The server refused the saved credential ({status}).")),
        (State::Rejected, None) => Some("The sign-in ended. Reconnect to use this connector again.".into()),
        (State::Failed, Some(status)) => Some(format!("The server answered {status}.")),
        (State::Failed, None) => Some("Couldn't reach the server.".into()),
    }
}

fn epochs(store: &Store) -> BTreeMap<String, u64> {
    store.kv_get_json(EPOCH_SLOT).unwrap_or_default()
}

/// How many times connector `id`'s outcome was cleared. A report carries the one its request started under, so a
/// request begun before a sign-in (with the old token) can't mark the new sign-in refused when it ends after it.
pub fn epoch(store: &Store, id: &str) -> u64 {
    epochs(store).get(id).copied().unwrap_or(0)
}

/// [`record_in`] for a caller that has no request in flight (the host's own).
pub fn record(store: &Store, id: &str, revision: &str, state: State, status: Option<u16>) -> Result<Option<Change>> {
    record_in(store, id, revision, None, state, status)
}

/// Records `state` for connector `id` at `revision` (its connection then). Nothing when the connector moved on since,
/// the outcome was cleared since `epoch` (a request from before a sign-in), or the state is what's recorded (an `ok`
/// with nothing recorded too).
pub fn record_in(
    store: &Store,
    id: &str,
    revision: &str,
    epoch_then: Option<u64>,
    state: State,
    status: Option<u16>,
) -> Result<Option<Change>> {
    let Some(current) = super::connectors(store)?.into_iter().find(|c| c.id == id && c.auth_revision == revision)
    else {
        return Ok(None);
    };
    if state == State::Rejected && current.command.is_some() && current.env.is_empty() {
        return Ok(None);
    }
    let _guard = LOCK.locked();
    if epoch_then.is_some_and(|then| then != epoch(store, id)) {
        return Ok(None);
    }
    let mut saved = all(store);
    let from = saved.get(id).filter(|h| h.revision == revision).map(|h| h.state);
    if from == Some(state) || (from.is_none() && state == State::Ok) {
        return Ok(None);
    }
    let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let error = words(state, status);
    saved.insert(id.to_owned(), Health { state, status, error, at, revision: revision.to_owned() });
    store.kv_set_json(SLOT, &saved)?;
    Ok(Some(Change { from, to: state }))
}

/// Forgets connector `id`'s outcome: it signed in again, got a new key, was installed again or removed.
pub fn clear(store: &Store, id: &str) {
    {
        let _guard = LOCK.locked();
        let mut counted = epochs(store);
        *counted.entry(id.to_owned()).or_insert(0) += 1;
        if let Err(e) = store.kv_set_json(EPOCH_SLOT, &counted) {
            tracing::warn!(connector = id, error = format!("{e:#}"), "couldn't count a connector's health clear");
        }
        let mut saved = all(store);
        if saved.remove(id).is_some()
            && let Err(e) = store.kv_set_json(SLOT, &saved)
        {
            tracing::warn!(connector = id, error = format!("{e:#}"), "couldn't clear a connector's health");
        }
    }
    clear_chat_cooldown(id);
}

/// Clears any per-chat reconnect notice cooldown for `id` (used directly by Composio reconnects too).
pub fn clear_chat_cooldown(id: &str) {
    crate::agent::server_notice::clear(crate::agent::server_notice::Server::ConnectorReconnect, id);
}

/// Posts at most one sanitized error notice with a one-click reconnect action in `bot`'s chat when `c` rejects credentials.
pub fn notify_chat_rejected(hub: &crate::hub::Hub, bot: &str, c: &Connector) -> bool {
    let Ok(Some(row)) = hub.store.bot(bot) else {
        return false;
    };
    if row.deleted
        || row.config.is_group()
        || row.config.plan
        || row.config.plain
        || !row.config.connectors.iter().any(|id| id == &c.id)
    {
        return false;
    }
    let lane = hub.runtime(bot).lane.unwrap_or_else(|| crate::store::Lane::main(bot));
    let health = of(&hub.store, c);
    let status = health.as_ref().and_then(|h| h.status);
    let detail = health.and_then(|h| h.error).or_else(|| words(State::Rejected, status)).unwrap_or_default();
    let text = format!("{}: {detail}", c.name);
    let data = json!({
        "text": text,
        "style": "error",
        "connectorReconnect": {
            "connectorId": c.id,
            "name": c.name,
            "status": status,
        }
    });
    crate::agent::server_notice::tell_on(
        hub,
        &lane,
        crate::agent::server_notice::Server::ConnectorReconnect,
        &c.id,
        &data,
    )
}

const MAX_CLASSIFY_BYTES: usize = 4096;

fn bounded_lower(text: &str) -> String {
    let mut end = text.len().min(MAX_CLASSIFY_BYTES);
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_ascii_lowercase()
}

fn is_phrase_boundary(ch: Option<char>) -> bool {
    ch.is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_')
}

fn contains_word_phrase(haystack: &str, phrase: &str) -> bool {
    let mut start = 0;
    while let Some(rel) = haystack[start..].find(phrase) {
        let idx = start + rel;
        let end = idx + phrase.len();
        let before = haystack[..idx].chars().next_back();
        let after = haystack[end..].chars().next();
        if is_phrase_boundary(before) && is_phrase_boundary(after) {
            return true;
        }
        start = idx + 1;
        while start < haystack.len() && !haystack.is_char_boundary(start) {
            start += 1;
        }
    }
    false
}

fn ends_with_word_token(prefix: &str, token: &str) -> bool {
    if !prefix.ends_with(token) {
        return false;
    }
    let idx = prefix.len() - token.len();
    is_phrase_boundary(prefix[..idx].chars().next_back())
}

fn has_http_auth_status(lower: &str, code: &str, reason_word: &str) -> bool {
    let mut start = 0;
    while let Some(rel) = lower[start..].find(code) {
        let idx = start + rel;
        let end = idx + code.len();
        let before = lower[..idx].chars().next_back();
        let after = lower[end..].chars().next();
        let left_ok = before.is_none_or(|c| !c.is_ascii_alphanumeric() && !matches!(c, '#' | '.' | '/' | '_' | '-'));
        let right_ok = after.is_none_or(|c| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-' | '.'));
        if left_ok && right_ok {
            let suffix = lower[end..].trim_start_matches(|c: char| c.is_ascii_whitespace() || matches!(c, ':' | '-'));
            if let Some(rest) = suffix.strip_prefix(reason_word)
                && is_phrase_boundary(rest.chars().next())
            {
                return true;
            }
            let prefix = lower[..idx]
                .trim_end_matches(|c: char| c.is_ascii_whitespace() || matches!(c, ':' | '=' | '(' | '[' | '"' | '\''));
            let excluded = [
                "exit code",
                "exit_code",
                "exitcode",
                "exit status",
                "exit_status",
                "exitstatus",
                "return code",
                "line",
                "port",
                "issue",
                "found",
            ]
            .iter()
            .any(|bad| ends_with_word_token(prefix, bad));
            if !excluded {
                let matched = [
                    "http/1.1",
                    "http/1.0",
                    "http/2",
                    "http",
                    "http status",
                    "http_status",
                    "httpstatus",
                    "status code",
                    "status_code",
                    "statuscode",
                    "status",
                ]
                .iter()
                .any(|kw| ends_with_word_token(prefix, kw));
                if matched {
                    return true;
                }
            }
        }
        start = end;
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AuthRejection {
    pub(crate) status: Option<u16>,
}

const AUTH_REJECTION_PHRASES: &[&str] = &[
    "invalid api key",
    "invalid_api_key",
    "api key is invalid",
    "api key invalid",
    "api key expired",
    "api key has expired",
    "api key revoked",
    "api_key_invalid",
    "api_key_expired",
    "invalid token",
    "invalid_token",
    "token expired",
    "token is expired",
    "token has expired",
    "token revoked",
    "token_revoked",
    "token_expired",
    "invalid access token",
    "expired access token",
    "bad credentials",
    "bad_credentials",
    "invalid credentials",
    "invalid_credentials",
    "invalid_auth",
    "not_authed",
    "account_inactive",
    "invalid_grant",
    "invalid_client",
    "authentication failed",
    "authentication_failed",
    "authentication error",
    "authentication required",
    "auth_failed",
    "unauthenticated",
];

/// Classifies stderr or error text from a local stdio MCP server into an unambiguous auth rejection.
/// Returns `Some(AuthRejection { status: Some(401 | 403) })` for explicit HTTP 401/403 auth status,
/// `Some(AuthRejection { status: None })` for explicit credential/token rejection messages,
/// and `None` for normal tool/parameter/network errors.
pub(crate) fn classify_auth_rejection_text(text: &str) -> Option<AuthRejection> {
    let lower = bounded_lower(text);
    if has_http_auth_status(&lower, "401", "unauthorized") {
        return Some(AuthRejection { status: Some(401) });
    }
    if has_http_auth_status(&lower, "403", "forbidden") {
        return Some(AuthRejection { status: Some(403) });
    }
    if AUTH_REJECTION_PHRASES.iter().any(|phrase| contains_word_phrase(&lower, phrase)) {
        return Some(AuthRejection { status: None });
    }
    None
}

/// Classifies an MCP JSON-RPC response from a local stdio connector for auth rejection.
/// Only inspects `error` (excluding JSON-RPC protocol/invalid-params codes) or `result.isError == true`.
pub(crate) fn classify_rpc_auth_rejection(msg: &Value) -> Option<AuthRejection> {
    if let Some(err) = msg.get("error").filter(|v| v.is_object()) {
        if matches!(err["code"].as_i64(), Some(-32700 | -32600 | -32601 | -32602)) {
            return None;
        }
        for key in ["status", "statusCode", "httpStatus"] {
            match err["data"][key].as_u64() {
                Some(401) => return Some(AuthRejection { status: Some(401) }),
                Some(403) => return Some(AuthRejection { status: Some(403) }),
                _ => {}
            }
        }
        let mut combined = String::new();
        if let Some(message) = err["message"].as_str() {
            combined.push_str(message);
        }
        for extra in
            [err["data"].as_str(), err["data"]["message"].as_str(), err["data"]["error"].as_str()].into_iter().flatten()
        {
            if !combined.is_empty() {
                combined.push('\n');
            }
            combined.push_str(extra);
        }
        return classify_auth_rejection_text(&combined);
    }
    if msg["result"]["isError"] == true {
        let mut text = String::new();
        for item in msg["result"]["content"].as_array().into_iter().flatten() {
            if let Some(part) = item["text"].as_str() {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(part);
                if text.len() >= MAX_CLASSIFY_BYTES {
                    break;
                }
            }
        }
        return classify_auth_rejection_text(&text);
    }
    None
}

/// `c`'s listing with its health and whether it needs Reconnect: its sign-in ended, or its server refused the key.
pub fn annotate(store: &Store, c: &Connector, public: &mut Value) {
    let health = of(store, c);
    let rejected = health.as_ref().is_some_and(|h| h.state == State::Rejected);
    public["needsReconnect"] = (public["needsReconnect"] == true || rejected).into();
    public["health"] = health.map_or(Value::Null, |h| h.public());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store_with(c: &Connector) -> Store {
        let store = Store::open(std::path::Path::new(":memory:")).expect("store");
        super::super::save_connectors(&store, std::slice::from_ref(c)).expect("save");
        store
    }

    fn keyed() -> Connector {
        serde_json::from_value(json!({
            "id": "posthog", "name": "PostHog", "url": "https://mcp.example.com/mcp?key=private-query",
            "headers": {"Authorization": "Bearer test-private-key"}, "authRevision": "r1",
        }))
        .expect("connector")
    }

    #[test]
    fn a_refused_key_needs_reconnect_until_it_is_replaced() {
        let c = keyed();
        let store = store_with(&c);
        let listed = || {
            let mut v = c.public();
            annotate(&store, &c, &mut v);
            v
        };
        assert_eq!(listed()["needsReconnect"], false);
        assert_eq!(record(&store, "posthog", "r1", State::Ok, None).expect("record"), None, "nothing to say");
        let change = record(&store, "posthog", "r1", State::Rejected, Some(401)).expect("record");
        assert_eq!(change, Some(Change { from: None, to: State::Rejected }));
        assert_eq!(record(&store, "posthog", "r1", State::Rejected, Some(401)).expect("again"), None, "only changes");
        let v = listed();
        assert_eq!((v["needsReconnect"].clone(), v["auth"].clone()), (json!(true), json!("none")));
        assert_eq!(v["health"]["state"], "rejected");
        assert!(v["health"]["error"].as_str().expect("error").contains("401 Unauthorized"), "{v}");
        assert!(!v.to_string().contains("private"), "no key or query in the listing: {v}");

        assert_eq!(record(&store, "posthog", "old", State::Failed, None).expect("stale"), None, "an old connection");
        clear(&store, "posthog");
        assert_eq!(listed()["needsReconnect"], false, "a new key clears it");
        assert!(listed()["health"].is_null());
    }

    #[test]
    fn a_report_from_a_request_begun_before_a_sign_in_is_ignored() {
        let c = keyed();
        let store = store_with(&c);
        let before = epoch(&store, "posthog");
        clear(&store, "posthog");
        let late = record_in(&store, "posthog", "r1", Some(before), State::Rejected, Some(403)).expect("record");
        assert_eq!(late, None, "the old token's refusal says nothing of the new sign-in");
        assert!(of(&store, &c).is_none());
        let now = epoch(&store, "posthog");
        assert!(record_in(&store, "posthog", "r1", Some(now), State::Rejected, Some(403)).expect("record").is_some());
    }

    #[test]
    fn an_outcome_from_before_an_edit_is_not_shown() {
        let mut c = keyed();
        let store = store_with(&c);
        record(&store, "posthog", "r1", State::Failed, Some(503)).expect("record");
        assert_eq!(
            of(&store, &c).expect("recorded").error.as_deref(),
            Some("The server answered 503 Service Unavailable.")
        );
        c.auth_revision = "r2".into();
        assert!(of(&store, &c).is_none(), "the edited connection hasn't been heard from");
    }

    #[test]
    fn notify_chat_rejected_posts_sanitized_notice_throttles_and_resets_on_clear() {
        let dir = std::env::temp_dir().join(format!("codync-health-notify-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let store = Store::open(std::path::Path::new(":memory:")).expect("store");
        let cid = format!("c-{}", uuid::Uuid::new_v4());
        let bot = format!("b-{}", uuid::Uuid::new_v4());
        let cfg: crate::store::BotConfig = serde_json::from_value(
            json!({"id": bot, "name": "B", "backend": "fixture", "command": "true", "cwd": dir, "notify": false, "connectors": [cid]}),
        )
        .expect("bot config");
        store.save_bot(&cfg).expect("save bot");
        let c: Connector = serde_json::from_value(json!({
            "id": cid, "name": "SecretSvc", "url": "https://mcp.example.com/mcp?key=secret-query",
            "headers": {"Authorization": "Bearer secret-header"}, "authRevision": "r1",
        }))
        .expect("connector");
        super::super::save_connectors(&store, std::slice::from_ref(&c)).expect("save");
        let hub = crate::hub::Hub::new(
            store,
            "test".into(),
            crate::remote::identity::Identity::load_or_create(&dir).expect("identity"),
            "t".into(),
            0,
        );

        record(&hub.store, &cid, "r1", State::Rejected, Some(401)).expect("record");
        assert!(notify_chat_rejected(&hub, &bot, &c), "first refusal notifies chat");
        assert!(!notify_chat_rejected(&hub, &bot, &c), "duplicate within QUIET is throttled");

        let history = hub.store.history(&bot, i64::MAX, 20).expect("history");
        let notices: Vec<_> =
            history.into_iter().filter(|e| e.kind == "notice" && e.data["connectorReconnect"].is_object()).collect();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].data["style"], "error");
        assert_eq!(
            notices[0].data["connectorReconnect"],
            json!({"connectorId": cid, "name": "SecretSvc", "status": 401})
        );
        assert!(notices[0].data["text"].as_str().unwrap().contains("401 Unauthorized"));
        assert!(!notices[0].data.to_string().contains("secret-query"));
        assert!(!notices[0].data.to_string().contains("secret-header"));

        clear(&hub.store, &cid);
        record(&hub.store, &cid, "r1", State::Rejected, Some(403)).expect("record 403");
        assert!(notify_chat_rejected(&hub, &bot, &c), "clear resets cooldown so new refusal notifies again");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn notify_chat_rejected_rejects_unbound_group_plan_and_plain_bots() {
        let dir = std::env::temp_dir().join(format!("codync-health-notify-guard-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let store = Store::open(std::path::Path::new(":memory:")).expect("store");
        let cid = format!("c-{}", uuid::Uuid::new_v4());
        let c: Connector = serde_json::from_value(json!({
            "id": cid, "name": "SecretSvc", "url": "https://mcp.example.com/mcp",
            "headers": {"Authorization": "Bearer secret-header"}, "authRevision": "r1",
        }))
        .expect("connector");
        super::super::save_connectors(&store, std::slice::from_ref(&c)).expect("save");

        let cases = [
            (
                format!("unbound-{}", uuid::Uuid::new_v4()),
                json!({"name": "Unbound", "backend": "fixture", "command": "true", "cwd": dir, "notify": false, "connectors": []}),
            ),
            (
                format!("group-{}", uuid::Uuid::new_v4()),
                json!({"name": "Group", "kind": "group", "members": [], "connectors": [cid]}),
            ),
            (
                format!("plan-{}", uuid::Uuid::new_v4()),
                json!({"name": "Plan", "backend": "fixture", "command": "true", "cwd": dir, "notify": false, "plan": true, "connectors": [cid]}),
            ),
            (
                format!("plain-{}", uuid::Uuid::new_v4()),
                json!({"name": "Plain", "backend": "fixture", "command": "true", "cwd": dir, "notify": false, "plain": true, "connectors": [cid]}),
            ),
        ];
        for (id, body) in &cases {
            let mut body = body.clone();
            body["id"] = json!(id);
            let cfg: crate::store::BotConfig = serde_json::from_value(body).expect("bot config");
            store.save_bot(&cfg).expect("save bot");
        }

        let hub = crate::hub::Hub::new(
            store,
            "test".into(),
            crate::remote::identity::Identity::load_or_create(&dir).expect("identity"),
            "t".into(),
            0,
        );
        record(&hub.store, &cid, "r1", State::Rejected, Some(401)).expect("record");

        for (id, _) in &cases {
            assert!(!notify_chat_rejected(&hub, id, &c), "should refuse notice for {id}");
            assert!(
                hub.store.history(id, i64::MAX, 20).expect("history").is_empty(),
                "expected empty history for {id}"
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn auth_rejection_classifier_matches_explicit_auth_errors_without_false_positives() {
        for (text, expected) in [
            ("HTTP 401 Unauthorized", Some(AuthRejection { status: Some(401) })),
            ("Request failed with status code 401", Some(AuthRejection { status: Some(401) })),
            ("HTTP 401: bad credentials", Some(AuthRejection { status: Some(401) })),
            ("API error (401): bad credentials", Some(AuthRejection { status: None })),
            ("{\"status\": 401}", Some(AuthRejection { status: Some(401) })),
            ("{\"httpStatus\": 401}", Some(AuthRejection { status: Some(401) })),
            ("HTTP/2 403 Forbidden", Some(AuthRejection { status: Some(403) })),
            ("statusCode=403", Some(AuthRejection { status: Some(403) })),
            ("invalid_api_key: check settings", Some(AuthRejection { status: None })),
            ("OAuth token_expired", Some(AuthRejection { status: None })),
            ("Bad credentials for user", Some(AuthRejection { status: None })),
            ("Authentication failed", Some(AuthRejection { status: None })),
            ("not_authed", Some(AuthRejection { status: None })),
        ] {
            assert_eq!(classify_auth_rejection_text(text), expected, "text={text}");
        }

        for safe in [
            "Invalid argument: missing required parameter query",
            "HTTP 400 Bad Request",
            "HTTP 404 Not Found: issue #401",
            "HTTP 429 Too Many Requests",
            "HTTP 503 Service Unavailable",
            "Permission denied (os error 13): /etc/shadow",
            "SyntaxError: unexpected token near line 401",
            "Port 4010 is already in use",
            "Found 403 matching files",
            "Process failed with exit code 401",
            "Process exited with exit status 401",
            "author profile cache expired",
            "unauthorized path",
            "Unauthorized path: /etc/hosts",
            "Validation error: 401",
            "Query returned 403 rows",
            "Invalid postal code: 401",
            "Server answered 403 records",
            "Response 401 bytes",
        ] {
            assert_eq!(classify_auth_rejection_text(safe), None, "false positive on {safe}");
        }

        let rpc_401 =
            json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32000, "message": "failed", "data": {"status": 401}}});
        assert_eq!(classify_rpc_auth_rejection(&rpc_401), Some(AuthRejection { status: Some(401) }));

        let rpc_tool_403 = json!({"jsonrpc": "2.0", "id": 2, "result": {"isError": true, "content": [{"type": "text", "text": "status: 403 Forbidden"}]}});
        assert_eq!(classify_rpc_auth_rejection(&rpc_tool_403), Some(AuthRejection { status: Some(403) }));

        let rpc_invalid_params =
            json!({"jsonrpc": "2.0", "id": 3, "error": {"code": -32602, "message": "401 Unauthorized param"}});
        assert_eq!(classify_rpc_auth_rejection(&rpc_invalid_params), None, "protocol invalid-params never rejected");

        let rpc_ok_data = json!({"jsonrpc": "2.0", "id": 4, "result": {"isError": false, "content": [{"type": "text", "text": "HTTP 401 Unauthorized"}]}});
        assert_eq!(classify_rpc_auth_rejection(&rpc_ok_data), None, "non-error tool output is never inspected");
    }

    #[test]
    fn local_connector_without_saved_env_cannot_be_marked_rejected() {
        let envless: Connector = serde_json::from_value(json!({
            "id": "local-no-env", "name": "LocalNoEnv", "command": "echo", "env": {}, "authRevision": "r1",
        }))
        .expect("envless connector");
        let with_env: Connector = serde_json::from_value(json!({
            "id": "local-with-env", "name": "LocalWithEnv", "command": "echo", "env": {"API_KEY": "k"}, "authRevision": "r1",
        }))
        .expect("with_env connector");
        let store = Store::open(std::path::Path::new(":memory:")).expect("store");
        super::super::save_connectors(&store, &[envless.clone(), with_env.clone()]).expect("save");

        assert_eq!(record(&store, "local-no-env", "r1", State::Rejected, Some(401)).expect("record"), None);
        assert!(of(&store, &envless).is_none());
        let mut public_envless = envless.public();
        annotate(&store, &envless, &mut public_envless);
        assert_eq!(public_envless["needsReconnect"], false);

        assert!(record(&store, "local-with-env", "r1", State::Rejected, Some(401)).expect("record").is_some());
        let mut public_with_env = with_env.public();
        annotate(&store, &with_env, &mut public_with_env);
        assert_eq!(public_with_env["needsReconnect"], true);
    }
}
