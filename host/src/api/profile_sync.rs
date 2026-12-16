//! Host HTTP / E2E-channel RPC handlers for cross-machine Login Profile sync and OAuth exclusive ownership.

use super::devices::Caller;
use super::str_arg;
use crate::agent::profile_sync;
use crate::hub::Hub;
use anyhow::{Context, Result, bail};
use serde_json::Value;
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

fn optional_bool_opt(body: &Value, key: &str) -> Result<Option<bool>> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        _ => bail!("`{key}` must be a boolean"),
    }
}

fn optional_string_list(body: &Value, key: &str) -> Result<Option<Vec<String>>> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let list: Vec<String> =
                serde_json::from_value(v.clone()).with_context(|| format!("`{key}` must be an array of strings"))?;
            if list.iter().any(|s| s.trim().is_empty()) {
                bail!("`{key}` entries must not be empty");
            }
            Ok(Some(list))
        }
    }
}

pub(super) async fn call(hub: &Arc<Hub>, _caller: &Caller, method: &str, body: &Value) -> Result<Option<Value>> {
    let answer = match method {
        "loginProfileSyncStatus" => {
            let profile_id = optional_str(body, "profileId")?;
            profile_sync::status(hub, profile_id.as_deref())?
        }
        "syncLoginProfilesEnv" => {
            let computer_id = optional_str(body, "computerId")?;
            let profile_ids = optional_string_list(body, "profileIds")?;
            let auto_sync_env = optional_bool_opt(body, "autoSyncEnv")?;
            let mut result =
                profile_sync::sync_env(hub, computer_id.as_deref(), profile_ids.as_deref(), auto_sync_env).await?;
            result["backends"] = super::host::agents(hub).await?.into();
            result
        }
        "pushOAuthLoginProfile" => {
            let profile_id = str_arg(body, "profileId")?;
            let computer_id = str_arg(body, "computerId")?;
            let target_slot_id = optional_str(body, "targetSlotId")?;
            let overwrite = optional_bool(body, "overwrite", false)?;
            let mut result =
                profile_sync::push_oauth(hub, profile_id, computer_id, target_slot_id.as_deref(), overwrite).await?;
            result["backends"] = super::host::agents(hub).await?.into();
            result
        }
        "setOAuthLoginProfileOwnership" => {
            let profile_id = str_arg(body, "profileId")?;
            let action = str_arg(body, "action")?;
            let computer_id = optional_str(body, "computerId")?;
            let force = optional_bool(body, "force", false)?;
            let clear_remote = optional_bool(body, "clearRemote", true)?;
            let mut result =
                profile_sync::set_oauth_ownership(hub, profile_id, action, computer_id.as_deref(), force, clear_remote)
                    .await?;
            result["backends"] = super::host::agents(hub).await?.into();
            result
        }
        _ => return Ok(None),
    };
    Ok(Some(answer))
}

#[cfg(test)]
mod tests;
