//! Which failures move a bot on to its next agent, read from what the agent answered over ACP: the JSON-RPC code,
//! the adapter's category (`errorKind`), and the host's own `Failure`. The agents
//! retry what is worth retrying before they answer with an error, so Codync never asks the same agent again in that
//! turn. The one exception is a failure while the computer is offline, which no category tells apart (Claude's adapter
//! calls a refused connection `server_error`): the actor checks the network first (`network`), and then the turn
//! waits for it on the same chain instead (`agent::bot::fallback::went_offline`).

use codync_agent::acp::{Failure, FailureKind, RpcError, signed_out};
use serde::{Deserialize, Serialize};

/// Why an agent couldn't answer, and how long it rests for it (see `rest`).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Reason {
    /// The plan's usage limit: it comes back when the limit resets.
    UsageLimit,
    /// No credits left, or the account is on hold.
    OutOfCredits,
    RateLimited,
    /// The provider is overloaded or failing.
    Overloaded,
    SignedOut,
    /// The agent didn't start, stopped answering, or exited.
    NotStarting,
    /// The agent doesn't have the step's model.
    ModelMissing,
    /// A fallback step lacks the mode the bot works in and any no freer than it, or won't switch to it.
    ModeMissing,
    /// The agent ended normally without a reply for a request or group turn.
    EmptyReply,
}

impl Reason {
    /// Its rest ends by time alone: a usage limit, a rate limit, an overload. A sign-in, credits or an agent that won't
    /// start need the user.
    pub fn ends_by_time(self) -> bool {
        match self {
            Self::UsageLimit | Self::RateLimited | Self::Overloaded | Self::EmptyReply => true,
            Self::OutOfCredits | Self::SignedOut | Self::NotStarting | Self::ModelMissing | Self::ModeMissing => false,
        }
    }

    /// A network failure may read as it (Claude's adapter calls a refused connection an overload; an unreachable
    /// sign-in server, signed out); the others only the agent's account explains (`went_offline`).
    pub fn may_be_network(self) -> bool {
        match self {
            Self::Overloaded | Self::SignedOut | Self::NotStarting => true,
            Self::UsageLimit
            | Self::OutOfCredits
            | Self::RateLimited
            | Self::ModelMissing
            | Self::ModeMissing
            | Self::EmptyReply => false,
        }
    }

    /// How the chat says it: "Claude Code reached its usage limit".
    pub fn phrase(self) -> &'static str {
        match self {
            Self::UsageLimit => "reached its usage limit",
            Self::OutOfCredits => "is out of credits",
            Self::RateLimited => "is rate limited",
            Self::Overloaded => "is overloaded",
            Self::SignedOut => "is signed out",
            Self::NotStarting => "couldn't start",
            Self::ModelMissing => "doesn't have this bot's model",
            Self::ModeMissing => "doesn't have this bot's mode",
            Self::EmptyReply => "finished without a reply",
        }
    }
}

/// How Claude's adapter words a usage limit (the Agent SDK's `USAGE_LIMIT_ERROR_PREFIXES`); it reports it as a
/// `rate_limit` or `billing_error` with this text in the message.
const USAGE_LIMIT_TEXT: [&str; 12] = [
    "You've hit your",
    "You've reached your",
    "You're out of usage credits",
    "Your org is out of usage",
    "Your seat type doesn't include usage credits",
    "Your seat type doesn't include usage",
    "Your usage allocation has been disabled by your admin",
    "Your group's usage limit is set to $0",
    "requires usage credits",
    "You're out of extra usage",
    "Your seat type doesn't include extra usage",
    "usage limit",
];

/// Whether `text` opens with a usage-limit or rate-limit notice streamed by an agent instead of a real reply
/// ("You've hit your 5-hour limit…", "Usage Limit Reached…"): skipped when picking a failed turn's progress notes.
pub fn is_limit_notice(text: &str) -> bool {
    let trimmed = text.trim_start();
    codync_agent::acp::refusal::is_limit_notice(trimmed)
        || USAGE_LIMIT_TEXT
            .iter()
            .any(|prefix| trimmed.get(..prefix.len()).is_some_and(|start| start.eq_ignore_ascii_case(prefix)))
}

/// Why `error` moves the bot on, or `None` when it shouldn't (a stop, a refusal, a bug in the request).
pub fn of(error: &anyhow::Error) -> Option<Reason> {
    for cause in error.chain() {
        if let Some(f) = cause.downcast_ref::<Failure>() {
            return Some(match f.kind {
                FailureKind::NotSetUp | FailureKind::Timeout | FailureKind::Exited | FailureKind::StartRace => {
                    Reason::NotStarting
                }
                FailureKind::NoModel => Reason::ModelMissing,
                FailureKind::ModeMissing => Reason::ModeMissing,
            });
        }
        if let Some(r) = cause.downcast_ref::<RpcError>() {
            return of_rpc(r);
        }
    }
    None
}

/// Additional quota-exhaustion text emitted by adapters without a structured `errorKind`
/// (e.g., Antigravity / Gemini ACP `RESOURCE_EXHAUSTED` or quota-exceeded messages).
const EXTRA_USAGE_LIMIT_TEXT: [&str; 11] = [
    "usage_limit_exceeded",
    "resource_exhausted",
    "quota exceeded",
    "quota_exceeded",
    "quota exhausted",
    "exhausted your capacity",
    "insufficient_quota",
    "daily limit reached",
    "weekly limit reached",
    "individual quota reached",
    "third-party quota reached",
];

/// The agent can't run until the user signs in or installs it, so retrying won't help: the same tests
/// `analytics::turns::failure_kind` sorts into `not_installed` and `sign_in`.
pub fn needs_setup(error: &anyhow::Error) -> bool {
    if let Some(f) = error.downcast_ref::<Failure>() {
        return matches!(f.kind, FailureKind::NotSetUp);
    }
    codync_agent::acp::needs_sign_in(error) || of(error) == Some(Reason::SignedOut)
}

/// Why an agent's error answer moves the bot on (see [`of`]).
pub fn of_rpc(r: &RpcError) -> Option<Reason> {
    if signed_out(r) {
        return Some(Reason::SignedOut);
    }
    let usage_text = is_usage_limit_text(&r.message);
    // Claude's adapter sends Claude Code's error category (`rate_limit`…); Codex's its turn's `codexErrorInfo`
    // (`usage_limit_exceeded`…), and the crate reads Vibe's exhausted allowance as the same; CodeBuddy its
    // `category` (`auth`…).
    Some(match r.kind.as_deref() {
        Some("usage_limit_exceeded") => Reason::UsageLimit,
        Some("rate_limit" | "billing_error" | "account_on_hold") if usage_text => Reason::UsageLimit,
        Some("billing_error" | "account_on_hold") => Reason::OutOfCredits,
        Some("rate_limit" | "rate_limit_exceeded") => Reason::RateLimited,
        Some(
            "overloaded"
            | "server_error"
            | "server_overloaded"
            | "internal_server_error"
            | "response_too_many_failed_attempts",
        ) => Reason::Overloaded,
        Some("model_not_found") => Reason::ModelMissing,
        _ if usage_text => Reason::UsageLimit,
        None if is_rate_limited_text(&r.message) => Reason::RateLimited,
        None if is_transient_rpc_transport(&r.message) => Reason::Overloaded,
        _ => return None,
    })
}

fn is_usage_limit_text(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    USAGE_LIMIT_TEXT.iter().any(|t| lower.contains(&t.to_ascii_lowercase()))
        || EXTRA_USAGE_LIMIT_TEXT.iter().any(|t| lower.contains(t))
}

fn is_rate_limited_text(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    let has_429 = lower.match_indices("429").any(|(idx, _)| {
        let before = lower.as_bytes().get(idx.wrapping_sub(1)).filter(|_| idx > 0).copied();
        let after = lower.as_bytes().get(idx + 3).copied();
        !before.is_some_and(|b| b.is_ascii_digit()) && !after.is_some_and(|b| b.is_ascii_digit())
    });
    has_429
        || lower.contains("too many requests")
        || lower.contains("rate_limit_exceeded")
        || lower.contains("rate limit exceeded")
        || lower.contains("rate-limit exceeded")
}

fn duration_unit_ms(unit: &str) -> Option<i64> {
    match unit {
        "ms" | "msec" | "msecs" | "millisecond" | "milliseconds" => Some(1),
        "s" | "sec" | "secs" | "second" | "seconds" => Some(1_000),
        "m" | "min" | "mins" | "minute" | "minutes" => Some(60_000),
        "h" | "hr" | "hrs" | "hour" | "hours" => Some(3_600_000),
        "d" | "day" | "days" => Some(86_400_000),
        _ => None,
    }
}

/// Extracts a relative reset or retry-after duration from an error message when no usage window
/// gives a `resets_at` timestamp (bounded to `[1s, 7d]`). Supports both single-unit (`45m`,
/// `2 hours`, `Retry-After: 30`) and compound (`7h30m50s`, `1 hour, 20 minutes and 5 seconds`)
/// durations.
pub fn parse_resets_at(message: &str, now: i64) -> Option<i64> {
    const MAX_DELTA_MS: i64 = 7 * 24 * 60 * 60 * 1000;
    let lower = message.to_ascii_lowercase();
    for cue in
        ["resets in ", "reset in ", "retry in ", "retry after ", "retry-after: ", "retry-after ", "try again in "]
    {
        let Some(pos) = lower.find(cue) else { continue };
        let mut cursor = lower[pos + cue.len()..].trim_start();
        let mut total_ms: i64 = 0;
        let mut parts: usize = 0;
        loop {
            let digits_len = cursor.bytes().take_while(u8::is_ascii_digit).count();
            if digits_len == 0 {
                break;
            }
            let Ok(value) = cursor[..digits_len].parse::<i64>() else { break };
            let after_digits = cursor[digits_len..].trim_start();
            let unit_len = after_digits.bytes().take_while(u8::is_ascii_alphabetic).count();
            let unit_str = &after_digits[..unit_len];
            if let Some(unit_ms) = duration_unit_ms(unit_str) {
                total_ms = total_ms.saturating_add(value.saturating_mul(unit_ms));
                parts += 1;
                cursor = after_digits[unit_len..].trim_start();
                if let Some(after_comma) = cursor.strip_prefix(',') {
                    cursor = after_comma.trim_start();
                }
                if let Some(after_and) = cursor.strip_prefix("and")
                    && after_and.bytes().next().is_some_and(|b| b.is_ascii_whitespace())
                {
                    cursor = after_and.trim_start();
                }
            } else if parts == 0 && (cue.starts_with("retry") || after_digits.is_empty()) {
                total_ms = value.saturating_mul(1_000);
                parts = 1;
                break;
            } else {
                break;
            }
        }
        if parts == 0 || total_ms <= 0 {
            continue;
        }
        let delta = total_ms.clamp(1_000, MAX_DELTA_MS);
        return Some(now.saturating_add(delta));
    }
    None
}

fn is_transient_rpc_transport(message: &str) -> bool {
    const TRANSPORT: [&str; 5] = [
        "IncompleteRead(0 bytes read)",
        "http/2 stream closed",
        "connection reset by peer",
        "ECONNRESET",
        "unexpected eof",
    ];
    let lower = message.to_ascii_lowercase();
    TRANSPORT.iter().any(|needle| lower.contains(&needle.to_ascii_lowercase())) || lower.contains("broken pipe")
}

#[cfg(test)]
mod tests {
    use super::*;
    use codync_agent::acp::AUTH_REQUIRED;

    #[test]
    fn only_a_failure_the_network_may_explain_is_checked_and_only_limits_end_by_time() {
        use Reason::*;
        let all =
            [UsageLimit, OutOfCredits, RateLimited, Overloaded, SignedOut, NotStarting, ModelMissing, ModeMissing];
        let network: Vec<Reason> = all.into_iter().filter(|r| r.may_be_network()).collect();
        assert_eq!(network, [Overloaded, SignedOut, NotStarting], "an account's limit moves on even offline");
        let by_time: Vec<Reason> = all.into_iter().filter(|r| r.ends_by_time()).collect();
        assert_eq!(by_time, [UsageLimit, RateLimited, Overloaded]);
    }

    fn rpc(code: i64, message: &str, kind: Option<&str>) -> anyhow::Error {
        RpcError { code, message: message.into(), kind: kind.map(Into::into) }.into()
    }

    #[test]
    fn claude_and_codex_usage_limits_move_on() {
        let claude =
            rpc(-32603, "Internal error: You've hit your limit · resets 3pm (Asia/Taipei)", Some("rate_limit"));
        assert_eq!(of(&claude), Some(Reason::UsageLimit));
        assert_eq!(of(&rpc(-32603, "Internal error", Some("usage_limit_exceeded"))), Some(Reason::UsageLimit));
        assert_eq!(
            of(&rpc(-32603, "Internal error: Your org is out of usage · add funds to continue", Some("billing_error"))),
            Some(Reason::UsageLimit)
        );
        assert_eq!(
            of(&rpc(-32603, "Internal error: credit balance too low", Some("billing_error"))),
            Some(Reason::OutOfCredits)
        );
    }

    #[test]
    fn transient_and_access_failures_move_on() {
        assert_eq!(of(&rpc(-32603, "Internal error: 429", Some("rate_limit"))), Some(Reason::RateLimited));
        assert_eq!(of(&rpc(-32603, "Internal error", Some("overloaded"))), Some(Reason::Overloaded));
        assert_eq!(of(&rpc(-32603, "Internal error", Some("server_overloaded"))), Some(Reason::Overloaded));
        assert_eq!(of(&rpc(AUTH_REQUIRED, "Authentication required", None)), Some(Reason::SignedOut));
        assert_eq!(of(&rpc(-32603, "Internal error", Some("model_not_found"))), Some(Reason::ModelMissing));
        let gone = Failure::error(FailureKind::Exited, "agent process exited");
        assert_eq!(of(&gone.context("prompting")), Some(Reason::NotStarting));
        let no_model = Failure::error(FailureKind::NoModel, "Couldn't select model gpt-5.5: not supported");
        assert_eq!(of(&no_model), Some(Reason::ModelMissing));
        let no_mode = Failure::error(FailureKind::ModeMissing, "OpenCode doesn't have bypassPermissions");
        assert_eq!(of(&no_mode), Some(Reason::ModeMissing));
    }

    #[test]
    fn claude_code_exiting_ends_a_turn_without_moving_the_chain_on() {
        // What the Claude adapter ends its own turn with when the process exits.
        let exited = rpc(-32603, "Claude Code exited", None);
        assert_eq!(of(&exited), None, "a crash isn't a usage limit, so it isn't read as one");
    }

    #[test]
    fn only_a_missing_install_or_sign_in_needs_setup() {
        assert!(needs_setup(&Failure::error(FailureKind::NotSetUp, "Codex isn't set up")));
        assert!(needs_setup(&rpc(AUTH_REQUIRED, "Authentication required", None)));
        assert!(!needs_setup(&Failure::error(FailureKind::Exited, "agent process exited")));
        assert!(!needs_setup(&rpc(-32603, "Internal error", Some("overloaded"))));
        assert!(!needs_setup(&anyhow::anyhow!("anything else")));
    }

    #[test]
    fn a_bad_request_or_an_uncategorized_error_stays() {
        assert_eq!(of(&rpc(-32603, "Internal error", None)), None);
        assert_eq!(of(&rpc(-32603, "Internal error", Some("invalid_request"))), None);
        assert_eq!(of(&rpc(-32602, "Invalid params", None)), None);
        assert_eq!(of(&anyhow::anyhow!("no session")), None);
    }

    #[test]
    fn antigravity_incomplete_read_classified_transient_keeping_generic_internal_error_none() {
        for message in [
            "Internal error (IncompleteRead(0 bytes read))",
            "Internal error (http/2 stream closed with error code CANCEL (0x8))",
            "Internal error (connection reset by peer)",
            "Internal error (ECONNRESET)",
            "Internal error (unexpected eof)",
            "Internal error (broken pipe)",
        ] {
            assert_eq!(of(&rpc(-32603, message, None)), Some(Reason::Overloaded), "{message}");
        }
        assert_eq!(of(&rpc(-32603, "Internal error", None)), None, "the generic error is not a transport failure");
    }

    #[test]
    fn quota_exhausted_and_429_messages_without_error_kind_move_on() {
        assert_eq!(of(&rpc(-32603, "RESOURCE_EXHAUSTED: quota exceeded for model", None)), Some(Reason::UsageLimit));
        assert_eq!(of(&rpc(-32603, "Usage limit exceeded · resets in 45m", None)), Some(Reason::UsageLimit));
        assert_eq!(of(&rpc(-32603, "HTTP 429 Too Many Requests", None)), Some(Reason::RateLimited));
        assert_eq!(of(&rpc(-32603, "Model gpt-4290 failed", None)), None, "model number 4290 is not HTTP 429");
        assert_eq!(of(&rpc(-32603, "Quota exceeded", Some("invalid_request"))), Some(Reason::UsageLimit));
        assert_eq!(parse_resets_at("resets in 45m", 10_000), Some(10_000 + 45 * 60_000));
        assert_eq!(parse_resets_at("Retry-After: 30", 10_000), Some(10_000 + 30_000));
        assert_eq!(parse_resets_at("try again in 2 hours", 10_000), Some(10_000 + 2 * 3_600_000));
        assert_eq!(parse_resets_at("plain failure", 10_000), None);
    }

    #[test]
    fn a_quota_in_a_streamed_refusal_rests_the_agent_like_any_usage_limit() {
        let text = "Usage Limit Reached\nYou have reached your current quota for this period.";
        let refusal = serde_json::json!({"stopReason": "refusal"});
        let error = codync_agent::acp::refusal::prompt_result(refusal.clone(), text).expect_err("an RpcError");
        assert_eq!(of(&error), Some(Reason::UsageLimit), "it goes through the same cooldown as Claude's limit");
        let error = codync_agent::acp::refusal::prompt_result(refusal, "Too many requests").expect_err("an RpcError");
        assert_eq!(of(&error), Some(Reason::RateLimited), "a rate limit rests it only briefly");
    }

    #[test]
    fn antigravity_quota_warnings_and_compound_reset_durations_are_parsed() {
        let individual = "\n⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 3h41m52s.\n";
        let third_party = "\n⚠ Third-party quota reached. Please switch to Gemini models or upgrade your subscription to increase your limits. Resets in 7h30m50s.\n";
        assert_eq!(of(&rpc(-32603, individual, None)), Some(Reason::UsageLimit));
        assert_eq!(of(&rpc(-32603, third_party, None)), Some(Reason::UsageLimit));

        let expected_third_party = 10_000 + (7 * 3_600 + 30 * 60 + 50) * 1_000;
        let expected_individual = 10_000 + (3 * 3_600 + 41 * 60 + 52) * 1_000;
        assert_eq!(parse_resets_at("Resets in 7h30m50s.", 10_000), Some(expected_third_party));
        assert_eq!(parse_resets_at(third_party, 10_000), Some(expected_third_party));
        assert_eq!(parse_resets_at("Resets in 3h41m52s.", 10_000), Some(expected_individual));
        assert_eq!(parse_resets_at(individual, 10_000), Some(expected_individual));
        assert_eq!(
            parse_resets_at("resets in 1d2h3m4s", 10_000),
            Some(10_000 + (86_400 + 2 * 3_600 + 3 * 60 + 4) * 1_000)
        );
        assert_eq!(parse_resets_at("resets in 2h 15m 10s", 10_000), Some(10_000 + (2 * 3_600 + 15 * 60 + 10) * 1_000));
        assert_eq!(
            parse_resets_at("resets in 1 hour, 20 minutes and 5 seconds", 10_000),
            Some(10_000 + (3_600 + 20 * 60 + 5) * 1_000)
        );
        assert_eq!(parse_resets_at("resets in 0h 15m 30s", 10_000), Some(10_000 + (15 * 60 + 30) * 1_000));
        assert_eq!(parse_resets_at("resets in 0s", 10_000), None);
        assert_eq!(parse_resets_at("resets in 10 minutes 429 error", 10_000), Some(10_000 + 10 * 60_000));
        assert_eq!(parse_resets_at("resets in 500ms", 10_000), Some(10_000 + 1_000));
        assert_eq!(parse_resets_at("resets in 10d", 10_000), Some(10_000 + 7 * 86_400 * 1_000));

        let refusal = serde_json::json!({"stopReason": "refusal"});
        for text in [individual, third_party] {
            let error = codync_agent::acp::refusal::prompt_result(refusal.clone(), text).expect_err("an RpcError");
            assert_eq!(of(&error), Some(Reason::UsageLimit));
            assert!(parse_resets_at(&error.to_string(), 10_000).is_some());
        }
    }
}
