//! L2 plugin hook dispatch with sanitized metadata and strict Fail-open guarantees.

use super::PluginManager;
use crate::analytics::{self, PluginHookFailReason};
use crate::hub::Hub;
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

pub const EVENT_BEFORE_TURN: &str = "before_turn";
pub const EVENT_ON_GROUP_TURN: &str = "on_group_turn";
pub const EVENT_AFTER_REPLY: &str = "after_reply";

/// Sanitized hook context: strictly metadata, never prompts, messages, paths, or credentials.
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

/// Invokes all `Running` plugins subscribed to `event`. Any failure, timeout, or invalid output fails open (`Allow`).
pub async fn dispatch(manager: &PluginManager, hub: Option<&Hub>, event: &str, context: &HookContext) -> HookVerdict {
    let subscribers = manager.subscribers_for(event);
    if subscribers.is_empty() {
        return HookVerdict::Allow;
    }
    let Ok(ctx_value) = serde_json::to_value(context) else {
        return HookVerdict::Allow;
    };
    let params = serde_json::json!({
        "event": event,
        "context": ctx_value,
    });

    let mut final_verdict = HookVerdict::Allow;
    for sub in subscribers {
        let timeout = Duration::from_millis(sub.timeout_ms);
        match sub.rpc.request("hook/invoke", params.clone(), timeout).await {
            Ok(result) => match parse_verdict(&result) {
                Ok(HookVerdict::Fuse { reason }) => return HookVerdict::Fuse { reason },
                Ok(v @ (HookVerdict::Modify { .. } | HookVerdict::Defer)) => {
                    final_verdict = v;
                }
                Ok(HookVerdict::Allow) => {}
                Err(error) => {
                    tracing::warn!(plugin = %sub.plugin_id, event, %error, "plugin hook returned invalid verdict; failing open");
                    if let Some(hub) = hub {
                        analytics::plugin_hook_failed(hub, event, PluginHookFailReason::InvalidVerdict);
                    }
                }
            },
            Err(error) => {
                let reason = classify_rpc_error(&error);
                tracing::warn!(plugin = %sub.plugin_id, event, error = format!("{error:#}"), "plugin hook failed; failing open");
                if let Some(hub) = hub {
                    analytics::plugin_hook_failed(hub, event, reason);
                }
            }
        }
    }
    final_verdict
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
}
