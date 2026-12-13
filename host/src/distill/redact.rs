//! Redaction, YAML front-matter sanitization, and identifier validation for distilled artifacts.

use super::model::{TraceStep, Trajectory};
use anyhow::{Result, ensure};
use regex::Regex;
use std::sync::LazyLock;

const REDACTED: &str = "[REDACTED]";
const MAX_ID_BYTES: usize = 64;

static RE_PEM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----")
        .expect("valid PEM regex")
});
static RE_OPENAI_OR_STRIPE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bsk-(?:proj-|ant-|live-|test-)?[A-Za-z0-9_-]{12,}\b").expect("valid sk regex"));
static RE_GITHUB: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:gh[pousr]_[A-Za-z0-9]{12,}|github_pat_[A-Za-z0-9_]{16,})\b").expect("valid github token regex")
});
static RE_AWS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b").expect("valid aws key regex"));
static RE_SLACK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bxox[baprs]-[A-Za-z0-9-]{10,}\b").expect("valid slack token regex"));
static RE_GOOGLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bAIza[0-9A-Za-z_-]{20,}\b").expect("valid google api key regex"));
static RE_JWT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\b").expect("valid jwt regex")
});
static RE_AUTH_HEADER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(authorization|proxy-authorization)\s*:\s*(?:bearer|basic|token)\s+[^\s\x22']+")
        .expect("valid auth header regex")
});
static RE_BEARER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bbearer\s+[A-Za-z0-9._~+/-]{12,}=*").expect("valid bearer regex"));
static RE_BASIC_URL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(https?://)([^/\s:@]+):([^/\s@]+)@").expect("valid url credential regex"));
static RE_SECRET_KV: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)\b([A-Z0-9_]*(?:API_?KEY|SECRET|TOKEN|PASS(?:WORD|WD)?|PRIVATE_?KEY|ACCESS_?KEY|CLIENT_?SECRET|AUTH_?KEY)[A-Z0-9_]*)\s*([=:])\s*(?:"[^"\n]+"|'[^'\n]+'|[^\s,;'"\[\]]+)"#,
    )
    .expect("valid kv secret regex")
});

/// Masks credentials, tokens, private keys, basic-auth URLs, and sensitive key/value pairs,
/// and removes ASCII control characters other than newline and tab.
pub fn redact_text(input: &str) -> String {
    let normalized = input.replace("\r\n", "\n").replace('\r', "\n");
    let step1 = RE_PEM.replace_all(&normalized, "[REDACTED PRIVATE KEY]");
    let step2 = RE_AUTH_HEADER.replace_all(&step1, "$1: [REDACTED]");
    let step3 = RE_BEARER.replace_all(&step2, "Bearer [REDACTED]");
    let step4 = RE_BASIC_URL.replace_all(&step3, "${1}[REDACTED]:[REDACTED]@");
    let step5 = RE_OPENAI_OR_STRIPE.replace_all(&step4, REDACTED);
    let step6 = RE_GITHUB.replace_all(&step5, REDACTED);
    let step7 = RE_AWS.replace_all(&step6, REDACTED);
    let step8 = RE_SLACK.replace_all(&step7, REDACTED);
    let step9 = RE_GOOGLE.replace_all(&step8, REDACTED);
    let step10 = RE_JWT.replace_all(&step9, REDACTED);
    let step11 = RE_SECRET_KV.replace_all(&step10, |caps: &regex::Captures<'_>| {
        let key = &caps[1];
        let sep = &caps[2];
        if sep == ":" { format!("{key}: {REDACTED}") } else { format!("{key}={REDACTED}") }
    });
    step11.chars().filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t')).collect()
}

pub fn clip_chars(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut end = text.len();
    for (count, (idx, _)) in text.char_indices().enumerate() {
        if count >= max_chars {
            end = idx;
            break;
        }
    }
    text[..end].to_owned()
}

pub fn sanitize_single_line(input: &str, max_chars: usize) -> String {
    let redacted = redact_text(input);
    let collapsed = redacted.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut cleaned = collapsed.as_str();
    while let Some(rest) = cleaned.strip_prefix("---") {
        cleaned = rest.trim_start();
    }
    clip_chars(cleaned, max_chars)
}

pub fn sanitize_markdown(input: &str, max_chars: usize) -> String {
    let redacted = redact_text(input);
    clip_chars(redacted.trim(), max_chars)
}

pub fn redact_step(step: &TraceStep) -> TraceStep {
    TraceStep {
        id: step.id.clone(),
        bot_id: step.bot_id.clone(),
        tool: sanitize_single_line(&step.tool, 128),
        tool_kind: sanitize_single_line(&step.tool_kind, 64),
        title: sanitize_single_line(&step.title, 240),
        input: sanitize_markdown(&step.input, 4_000),
        output: sanitize_markdown(&step.output, 4_000),
        outcome: step.outcome,
        is_rollback: step.is_rollback,
        attempt_group: step.attempt_group.clone(),
    }
}

pub fn redact_trajectory(trajectory: &Trajectory) -> Trajectory {
    Trajectory {
        task_id: trajectory.task_id.clone(),
        bot_id: trajectory.bot_id.clone(),
        title: sanitize_single_line(&trajectory.title, 160),
        brief: sanitize_markdown(&trajectory.brief, 8_000),
        result: sanitize_markdown(&trajectory.result, 8_000),
        outcome: trajectory.outcome,
        steps: trajectory.steps.iter().map(redact_step).collect(),
        tags: trajectory.tags.iter().map(|t| sanitize_single_line(t, 64)).filter(|t| !t.is_empty()).collect(),
    }
}

pub fn validate_node_id(id: &str) -> Result<()> {
    ensure!(
        !id.is_empty()
            && id.len() <= MAX_ID_BYTES
            && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')),
        "invalid workflow node id"
    );
    Ok(())
}

pub fn validate_record_id(id: &str) -> Result<()> {
    ensure!(
        !id.is_empty()
            && id.len() <= MAX_ID_BYTES
            && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')),
        "invalid distill record id"
    );
    Ok(())
}
