//! Synchronous QUIC RPC protocol types and handler traits for cross-machine read-only MCP tool
//! and skill sharing.

use crate::rules::Access;
use iroh::EndpointId;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Maximum serialized response payload size for a single remote-share RPC (512 KiB).
pub const MAX_REMOTE_SHARE_PAYLOAD: usize = 512 * 1024;
/// Maximum serialized JSON arguments size for a single remote MCP tool call (64 KiB).
pub const MAX_REMOTE_SHARE_ARGS_BYTES: usize = 64 * 1024;
/// Maximum size of a shared `SKILL.md` file (256 KiB).
pub const MAX_SHARED_SKILL_BYTES: usize = 256 * 1024;
/// Maximum concurrent remote-share RPCs processed per remote peer.
pub const MAX_CONCURRENT_REMOTE_SHARE_PER_PEER: usize = 8;
/// Maximum wall-clock duration for a single remote-share RPC.
pub const REMOTE_SHARE_OP_TIMEOUT: Duration = Duration::from_secs(20);
/// Maximum time to wait for a per-peer remote-share semaphore slot.
pub const REMOTE_SHARE_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum length of an MCP server identifier.
pub const MAX_SERVER_ID_LEN: usize = 128;
/// Maximum length of an MCP tool name.
pub const MAX_TOOL_NAME_LEN: usize = 256;
/// Maximum length of a skill identifier.
pub const MAX_SKILL_ID_LEN: usize = 64;

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum RemoteShareRequest {
    ListSharedMcpTools {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        server_id: Option<String>,
    },
    CallSharedMcpTool {
        server_id: String,
        tool_name: String,
        #[serde(default)]
        arguments: Value,
    },
    ListSharedSkills,
    ReadSharedSkill {
        skill_id: String,
    },
}

impl RemoteShareRequest {
    pub fn op_name(&self) -> &'static str {
        match self {
            Self::ListSharedMcpTools { .. } => "list_shared_mcp_tools",
            Self::CallSharedMcpTool { .. } => "call_shared_mcp_tool",
            Self::ListSharedSkills => "list_shared_skills",
            Self::ReadSharedSkill { .. } => "read_shared_skill",
        }
    }
}

impl fmt::Debug for RemoteShareRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ListSharedMcpTools { server_id } => {
                f.debug_struct("RemoteShareRequest::ListSharedMcpTools").field("server_id", server_id).finish()
            }
            Self::CallSharedMcpTool { server_id, tool_name, arguments } => {
                let mut keys: Vec<&str> =
                    arguments.as_object().map(|m| m.keys().map(String::as_str).collect()).unwrap_or_default();
                keys.sort_unstable();
                let args_bytes = serde_json::to_vec(arguments).map_or(0, |b| b.len());
                f.debug_struct("RemoteShareRequest::CallSharedMcpTool")
                    .field("server_id", server_id)
                    .field("tool_name", tool_name)
                    .field("arg_keys", &keys)
                    .field("args_bytes", &args_bytes)
                    .finish()
            }
            Self::ListSharedSkills => f.debug_struct("RemoteShareRequest::ListSharedSkills").finish(),
            Self::ReadSharedSkill { skill_id } => {
                f.debug_struct("RemoteShareRequest::ReadSharedSkill").field("skill_id", skill_id).finish()
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SharedMcpToolAnnotations {
    #[serde(default)]
    pub read_only_hint: bool,
    #[serde(default)]
    pub destructive_hint: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotent_hint: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_world_hint: Option<bool>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SharedMcpToolInfo {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub input_schema: Value,
    #[serde(default)]
    pub annotations: SharedMcpToolAnnotations,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SharedMcpServerInfo {
    pub server_id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub tools: Vec<SharedMcpToolInfo>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SharedSkillInfo {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub size_bytes: usize,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum RemoteSharePayload {
    SharedMcpTools {
        #[serde(default)]
        servers: Vec<SharedMcpServerInfo>,
    },
    McpToolResult {
        server_id: String,
        tool_name: String,
        result: Value,
        #[serde(default)]
        is_error: bool,
        #[serde(default)]
        redacted: bool,
    },
    SharedSkills {
        #[serde(default)]
        skills: Vec<SharedSkillInfo>,
    },
    SharedSkillContent {
        skill: SharedSkillInfo,
        markdown: String,
        #[serde(default)]
        redacted: bool,
    },
}

impl fmt::Debug for RemoteSharePayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SharedMcpTools { servers } => {
                f.debug_struct("RemoteSharePayload::SharedMcpTools").field("server_count", &servers.len()).finish()
            }
            Self::McpToolResult { server_id, tool_name, result, is_error, redacted } => {
                let result_bytes = serde_json::to_vec(result).map_or(0, |b| b.len());
                f.debug_struct("RemoteSharePayload::McpToolResult")
                    .field("server_id", server_id)
                    .field("tool_name", tool_name)
                    .field("result_bytes", &result_bytes)
                    .field("is_error", is_error)
                    .field("redacted", redacted)
                    .finish()
            }
            Self::SharedSkills { skills } => {
                f.debug_struct("RemoteSharePayload::SharedSkills").field("skill_count", &skills.len()).finish()
            }
            Self::SharedSkillContent { skill, markdown, redacted } => f
                .debug_struct("RemoteSharePayload::SharedSkillContent")
                .field("skill_id", &skill.id)
                .field("markdown_bytes", &markdown.len())
                .field("redacted", redacted)
                .finish(),
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RemoteShareErrorCode {
    SharingDisabled,
    UnauthorizedPeer,
    AccessDenied,
    NotShared,
    NotReadOnly,
    InvalidRequest,
    InvalidPath,
    PathEscape,
    NotFound,
    PayloadTooLarge,
    Busy,
    Timeout,
    Unsupported,
    UpstreamError,
    Internal,
}

impl RemoteShareErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SharingDisabled => "sharing_disabled",
            Self::UnauthorizedPeer => "unauthorized_peer",
            Self::AccessDenied => "access_denied",
            Self::NotShared => "not_shared",
            Self::NotReadOnly => "not_read_only",
            Self::InvalidRequest => "invalid_request",
            Self::InvalidPath => "invalid_path",
            Self::PathEscape => "path_escape",
            Self::NotFound => "not_found",
            Self::PayloadTooLarge => "payload_too_large",
            Self::Busy => "busy",
            Self::Timeout => "timeout",
            Self::Unsupported => "unsupported",
            Self::UpstreamError => "upstream_error",
            Self::Internal => "internal",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum RemoteShareResponse {
    Ok(RemoteSharePayload),
    Err { code: RemoteShareErrorCode, message: String },
}

impl RemoteShareResponse {
    pub fn err(code: RemoteShareErrorCode, message: impl Into<String>) -> Self {
        Self::Err { code, message: message.into() }
    }
}

/// Cryptographically verified identity context for an inbound remote-share RPC.
#[derive(Clone, Debug)]
pub struct RemoteShareRequestContext {
    pub peer_id: EndpointId,
    pub peer_name: String,
    pub caller_agent: String,
    pub access: Access,
    pub op: RemoteShareRequest,
    /// Set to `true` by the network node when the RPC times out so blocking/async workers can exit promptly.
    pub cancelled: Arc<AtomicBool>,
}

impl RemoteShareRequestContext {
    /// Returns `true` once the caller-facing RPC deadline has expired.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }
}

/// Host handler invoked for authenticated `Request::RemoteShare` calls.
pub trait RemoteShareHandler: Send + Sync + 'static {
    fn handle<'a>(
        &'a self,
        ctx: RemoteShareRequestContext,
    ) -> Pin<Box<dyn Future<Output = RemoteShareResponse> + Send + 'a>>;
}
