//! L2 plugin hook dispatch with sanitized metadata, bounded concurrency, and strict Fail-open guarantees.
//!
//! # Hook Verdict Protocol (`W-4`)
//!
//! Every `Running` plugin subscribed to a lifecycle hook (`before_turn`, `on_group_turn`, `after_reply`)
//! receives sanitized metadata (`HookContext` — never raw prompts, message bodies, filesystem paths, or
//! credentials) via JSON-RPC `hook/invoke` and returns one of four verdicts:
//!
//! 1. `allow` ([`HookVerdict::Allow`]): Permit execution unchanged.
//! 2. `modify` ([`HookVerdict::Modify`]): Suggest a structured metadata/context `patch`.
//!    - **Safe degradation**: Dispatch sites that do not yet support applying `patch` safely degrade
//!      `Modify` to `Allow` and emit a `tracing::warn!` audit log via [`log_unsupported_verdict`].
//! 3. `defer` ([`HookVerdict::Defer`]): Request pausing/deferring the turn until external conditions clear.
//!    - **Safe degradation**: Dispatch sites that do not yet support async deferral safely degrade
//!      `Defer` to `Allow` and emit a `tracing::warn!` audit log via [`log_unsupported_verdict`].
//! 4. `fuse` / `skip` ([`HookVerdict::Fuse`]): Short-circuit/abort the current turn with `reason`
//!    (`before_turn` errors the turn; `on_group_turn` skips that member's turn).
//!
//! ## Deterministic Merge & Fail-Open Guarantees (`W-3` / `W-4`)
//!
//! Subscribed plugins are invoked concurrently up to [`MAX_HOOK_CONCURRENCY`], each strictly bounded by
//! its clamped per-plugin `timeout_ms` (`[1, 3000]` ms). Results are sorted back into deterministic
//! subscriber order (`BTreeMap` plugin ID order) and merged using strict precedence:
//!
//! `Fuse` > `Defer` > `Modify` > `Allow`
//!
//! Within the same precedence tier, the earliest plugin ID in deterministic order wins regardless of
//! completion timing. Any RPC error, process crash, timeout, or invalid verdict payload fails open
//! (`Allow`) and records analytics without blocking user turns.

use super::PluginManager;
use crate::analytics::{self, PluginHookFailReason};
use crate::hub::Hub;
use anyhow::{Result, bail};
use futures::stream::{self, StreamExt as _};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

pub const EVENT_BEFORE_TURN: &str = "before_turn";
pub const EVENT_ON_GROUP_TURN: &str = "on_group_turn";
pub const EVENT_AFTER_REPLY: &str = "after_reply";
pub const EVENT_ON_GROUP_IDLE: &str = "on_group_idle";

/// Maximum number of plugin `hook/invoke` RPC calls executed concurrently per hook dispatch (`W-3`).
pub const MAX_HOOK_CONCURRENCY: usize = 8;

/// Sanitized hook context: never raw credentials/paths. `on_group_turn` may carry truncated recent
/// utterance summaries (`speaker` / `mentions` / clipped `text`) and a clipped user-goal in `meta`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookContext {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_len: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_len: Option<usize>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub meta: Value,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HookVerdict {
    Allow,
    Modify {
        #[serde(default)]
        patch: Value,
    },
    Fuse {
        #[serde(default)]
        reason: String,
    },
    Defer,
}

impl HookVerdict {
    fn rank(&self) -> u8 {
        match self {
            Self::Allow => 0,
            Self::Modify { .. } => 1,
            Self::Defer => 2,
            Self::Fuse { .. } => 3,
        }
    }
}

/// Logs an audit warning when a dispatch site receives `Modify` or `Defer` and safely degrades to `Allow`.
pub fn log_unsupported_verdict(event: &str, verdict: &HookVerdict) {
    match verdict {
        HookVerdict::Modify { .. } => {
            tracing::warn!(
                event,
                verdict = "modify",
                "hook verdict `modify` is not supported at this dispatch site; safely degrading to `allow`"
            );
        }
        HookVerdict::Defer => {
            tracing::warn!(
                event,
                verdict = "defer",
                "hook verdict `defer` is not supported at this dispatch site; safely degrading to `allow`"
            );
        }
        HookVerdict::Allow | HookVerdict::Fuse { .. } => {}
    }
}

pub(crate) fn parse_verdict(value: &Value) -> Result<HookVerdict> {
    let Some(obj) = value.as_object() else {
        bail!("hook response result must be an object");
    };
    let Some(verdict) = obj.get("verdict").and_then(Value::as_str) else {
        bail!("hook response missing `verdict` field");
    };
    match verdict {
        "allow" => Ok(HookVerdict::Allow),
        "modify" => Ok(HookVerdict::Modify { patch: obj.get("patch").cloned().unwrap_or(Value::Null) }),
        "fuse" | "skip" => Ok(HookVerdict::Fuse {
            reason: obj
                .get("reason")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("blocked by plugin")
                .to_owned(),
        }),
        "defer" => Ok(HookVerdict::Defer),
        other => bail!("unknown hook verdict `{other}`"),
    }
}

pub(crate) fn merge_verdicts(mut indexed: Vec<(usize, HookVerdict)>) -> HookVerdict {
    indexed.sort_by_key(|(idx, _)| *idx);
    let mut best = HookVerdict::Allow;
    for (_, verdict) in indexed {
        if verdict.rank() > best.rank() {
            best = verdict;
            if matches!(best, HookVerdict::Fuse { .. }) {
                break;
            }
        }
    }
    best
}

fn classify_rpc_error(err: &anyhow::Error) -> PluginHookFailReason {
    let msg = err.to_string();
    if msg.contains("timed out") {
        PluginHookFailReason::Timeout
    } else if msg.contains("closed") || msg.contains("broken pipe") {
        PluginHookFailReason::Crashed
    } else {
        PluginHookFailReason::RpcError
    }
}

fn attach_unfinished_tasks(hub: Option<&Hub>, event: &str, context: &HookContext, ctx_value: &mut Value) {
    if !matches!(event, EVENT_ON_GROUP_TURN | EVENT_AFTER_REPLY | EVENT_ON_GROUP_IDLE) {
        return;
    }
    let (Some(hub), Some(group_id)) = (hub, context.group_id.as_deref()) else {
        return;
    };
    let Some(summary) = super::bundled::group_unfinished_summary(hub, group_id) else {
        return;
    };
    let Ok(summary_val) = serde_json::to_value(summary) else {
        return;
    };
    let Some(ctx_obj) = ctx_value.as_object_mut() else {
        return;
    };
    let meta = ctx_obj.entry("meta").or_insert_with(|| serde_json::json!({}));
    if !meta.is_object() {
        *meta = serde_json::json!({});
    }
    if let Some(meta_obj) = meta.as_object_mut() {
        meta_obj.insert("unfinishedTasks".to_owned(), summary_val);
    }
}

/// Invokes all `Running` plugins subscribed to `event` concurrently (bounded by [`MAX_HOOK_CONCURRENCY`]).
/// Any failure, timeout, or invalid output fails open (`Allow`).
pub async fn dispatch(manager: &PluginManager, hub: Option<&Hub>, event: &str, context: &HookContext) -> HookVerdict {
    let subscribers = manager.subscribers_for(event);
    if subscribers.is_empty() {
        return HookVerdict::Allow;
    }
    let Ok(mut ctx_value) = serde_json::to_value(context) else {
        return HookVerdict::Allow;
    };
    attach_unfinished_tasks(hub, event, context, &mut ctx_value);
    let params = serde_json::json!({
        "event": event,
        "context": ctx_value,
    });

    let results: Vec<(usize, String, Result<Value>)> = stream::iter(subscribers.into_iter().enumerate())
        .map(|(idx, sub)| {
            let req_params = params.clone();
            async move {
                let timeout = Duration::from_millis(sub.timeout_ms);
                let res = sub.rpc.request("hook/invoke", req_params, timeout).await;
                (idx, sub.plugin_id, res)
            }
        })
        .buffer_unordered(MAX_HOOK_CONCURRENCY)
        .collect()
        .await;

    let mut verdicts = Vec::with_capacity(results.len());
    for (idx, plugin_id, res) in results {
        match res {
            Ok(result) => match parse_verdict(&result) {
                Ok(v) => verdicts.push((idx, v)),
                Err(error) => {
                    tracing::warn!(plugin = %plugin_id, event, %error, "plugin hook returned invalid verdict; failing open");
                    if let Some(hub) = hub {
                        analytics::plugin_hook_failed(hub, event, PluginHookFailReason::InvalidVerdict);
                    }
                    verdicts.push((idx, HookVerdict::Allow));
                }
            },
            Err(error) => {
                let reason = classify_rpc_error(&error);
                tracing::warn!(plugin = %plugin_id, event, error = format!("{error:#}"), "plugin hook failed; failing open");
                if let Some(hub) = hub {
                    analytics::plugin_hook_failed(hub, event, reason);
                }
                verdicts.push((idx, HookVerdict::Allow));
            }
        }
    }
    merge_verdicts(verdicts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_verdict_supports_all_semantics_and_rejects_garbage() {
        assert_eq!(parse_verdict(&json!({"verdict": "allow"})).unwrap(), HookVerdict::Allow);
        assert_eq!(
            parse_verdict(&json!({"verdict": "modify", "patch": {"note": "x"}})).unwrap(),
            HookVerdict::Modify { patch: json!({"note": "x"}) }
        );
        assert_eq!(
            parse_verdict(&json!({"verdict": "fuse", "reason": "policy"})).unwrap(),
            HookVerdict::Fuse { reason: "policy".into() }
        );
        assert_eq!(
            parse_verdict(&json!({"verdict": "skip", "reason": "quiet"})).unwrap(),
            HookVerdict::Fuse { reason: "quiet".into() }
        );
        assert_eq!(parse_verdict(&json!({"verdict": "defer"})).unwrap(), HookVerdict::Defer);
        assert!(parse_verdict(&json!("allow")).is_err());
        assert!(parse_verdict(&json!({})).is_err());
        assert!(parse_verdict(&json!({"verdict": "unknown"})).is_err());
    }

    #[test]
    fn merge_verdicts_respects_precedence_and_deterministic_order() {
        assert_eq!(merge_verdicts(vec![(0, HookVerdict::Allow), (1, HookVerdict::Allow)]), HookVerdict::Allow);
        assert_eq!(
            merge_verdicts(vec![
                (1, HookVerdict::Modify { patch: json!({"a": 2}) }),
                (0, HookVerdict::Modify { patch: json!({"a": 1}) }),
            ]),
            HookVerdict::Modify { patch: json!({"a": 1}) }
        );
        assert_eq!(
            merge_verdicts(vec![(0, HookVerdict::Modify { patch: json!({"a": 1}) }), (1, HookVerdict::Defer),]),
            HookVerdict::Defer
        );
        assert_eq!(
            merge_verdicts(vec![
                (2, HookVerdict::Fuse { reason: "later".into() }),
                (1, HookVerdict::Defer),
                (0, HookVerdict::Fuse { reason: "earlier".into() }),
            ]),
            HookVerdict::Fuse { reason: "earlier".into() }
        );
    }
}
