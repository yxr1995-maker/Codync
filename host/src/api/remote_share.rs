//! Host HTTP / E2E-channel RPC handlers for cross-machine read-only MCP tool & skill sharing.

use super::devices::Caller;
use super::str_arg;
use crate::hub::Hub;
use crate::network::remote_share;
use anyhow::{Result, bail};
use codync_network::RemoteShareErrorCode;
use serde_json::{Map, Value, json};
use std::sync::Arc;

fn optional_str(body: &Value, key: &str) -> Result<Option<String>> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                bail!("`{key}` must not be empty");
            }
            Ok(Some(trimmed.to_owned()))
        }
        _ => bail!("`{key}` must be a string"),
    }
}

fn optional_bool(body: &Value, key: &str, default: bool) -> Result<bool> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(b)) => Ok(*b),
        _ => bail!("`{key}` must be a boolean"),
    }
}

pub(super) async fn call(hub: &Arc<Hub>, _caller: &Caller, method: &str, body: &Value) -> Result<Option<Value>> {
    let answer = match method {
        "remoteSharePolicy" => json!({
            "policy": remote_share::policy(&hub.store),
            "mirrors": remote_share::skill_mirrors(&hub.store),
            "cachedSkills": hub.remote_share.cached_skills(),
        }),
        "setRemoteSharePolicy" => {
            let policy = remote_share::set_policy(&hub.store, body)?;
            json!({"policy": policy})
        }
        "remoteSharedMcpTools" => {
            let computer = optional_str(body, "computer")?;
            let server_id = optional_str(body, "serverId")?;
            let bot_id = optional_str(body, "botId")?;
            remote_share::discover_remote_mcp_tools(hub, computer.as_deref(), server_id.as_deref(), bot_id.as_deref())
                .await?
        }
        "remoteSharedMcpCall" => {
            let virtual_name = optional_str(body, "virtualName")?;
            let computer = optional_str(body, "computer")?;
            let server_id = optional_str(body, "serverId")?;
            let tool = str_arg(body, "tool")?;
            let bot_id = optional_str(body, "botId")?;
            let arguments = match body.get("arguments") {
                None | Some(Value::Null) => Value::Object(Map::new()),
                Some(Value::Object(_)) => body["arguments"].clone(),
                Some(_) => {
                    return Err(remote_share::RemoteShareApiError::err(
                        RemoteShareErrorCode::InvalidRequest,
                        "`arguments` must be an object",
                    ));
                }
            };
            remote_share::call_remote_mcp_tool(
                hub,
                virtual_name.as_deref(),
                computer.as_deref(),
                server_id.as_deref(),
                tool,
                arguments,
                bot_id.as_deref(),
            )
            .await?
        }
        "remoteSharedSkills" => {
            let computer = optional_str(body, "computer")?;
            let bot_id = optional_str(body, "botId")?;
            remote_share::discover_remote_skills(hub, computer.as_deref(), bot_id.as_deref()).await?
        }
        "remoteSharedSkillRead" => {
            let computer = str_arg(body, "computer")?;
            let skill_id = str_arg(body, "skillId")?;
            let cache = optional_bool(body, "cache", true)?;
            let bot_id = optional_str(body, "botId")?;
            remote_share::read_remote_skill(hub, computer, skill_id, cache, bot_id.as_deref()).await?
        }
        "remoteShareAudit" => json!({"entries": hub.remote_share.audit_entries()}),
        _ => return Ok(None),
    };
    Ok(Some(answer))
}

#[cfg(test)]
mod tests {
    use crate::api::devices::Caller;
    use crate::api::{dispatch, error_status};
    use crate::hub::Hub;
    use crate::remote::identity::Identity;
    use crate::store::{Scope, Store};
    use axum::http::StatusCode;
    use serde_json::json;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn new(prefix: &str) -> Self {
            let path = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn test_hub(dir: &Path) -> Arc<Hub> {
        let store = Store::open(Path::new(":memory:")).expect("open store");
        Hub::new(store, "test".into(), Identity::load_or_create(dir).expect("id"), "tok".into(), 0)
    }

    #[tokio::test]
    async fn policy_rpcs_persist_and_enforce_permissions() {
        let dir = TempDirGuard::new("codync-api-rshare");
        let hub = test_hub(&dir.0);

        // Default is disabled.
        let initial = dispatch(&hub, &Caller::Local, "remoteSharePolicy", json!({})).await.expect("get policy");
        assert_eq!(initial["policy"]["enabled"], false);
        assert_eq!(initial["policy"]["allowedPeers"], json!([]));

        // Screen-only device is refused.
        let screen = Caller::Device { key: "dev".into(), scopes: vec![Scope::Screen] };
        let err = dispatch(&hub, &screen, "remoteSharePolicy", json!({})).await.expect_err("screen denied");
        assert_eq!(error_status(&err).0, StatusCode::FORBIDDEN);

        // Control device can read/set policy.
        let control = Caller::Device { key: "dev".into(), scopes: vec![Scope::Control] };
        let updated = dispatch(
            &hub,
            &control,
            "setRemoteSharePolicy",
            json!({
                "enabled": true,
                "allowedPeers": ["mac-a"],
                "sharedMcpServers": [{"serverId": "github", "allowedTools": ["get_issue"]}],
                "sharedSkills": ["pdf"]
            }),
        )
        .await
        .expect("set policy");
        assert_eq!(updated["policy"]["enabled"], true);
        assert_eq!(updated["policy"]["allowedPeers"], json!(["mac-a"]));
        assert_eq!(updated["policy"]["sharedSkills"], json!(["pdf"]));

        // Invalid skill traversal in policy is rejected with 403 Forbidden.
        let bad_skill = dispatch(&hub, &Caller::Local, "setRemoteSharePolicy", json!({"sharedSkills": ["../secret"]}))
            .await
            .expect_err("traversal rejected");
        assert_eq!(error_status(&bad_skill).0, StatusCode::FORBIDDEN);

        // remoteShareAudit is LOCAL_ONLY.
        assert!(dispatch(&hub, &Caller::Local, "remoteShareAudit", json!({})).await.is_ok());
        let err_audit = dispatch(&hub, &control, "remoteShareAudit", json!({})).await.expect_err("audit local only");
        assert_eq!(error_status(&err_audit).0, StatusCode::FORBIDDEN);
    }
}
