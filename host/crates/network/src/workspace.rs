//! Synchronous QUIC RPC protocol types and handler traits for cross-machine group workspace access.

use iroh::EndpointId;
use serde::{Deserialize, Serialize};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Maximum serialized/text payload size for a single workspace RPC (512 KiB).
pub const MAX_WORKSPACE_PAYLOAD: usize = 512 * 1024;
/// Maximum concurrent workspace RPCs processed per remote peer.
pub const MAX_CONCURRENT_OPS_PER_PEER: usize = 8;
/// Maximum wall-clock duration for a single remote workspace RPC.
pub const WORKSPACE_OP_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum WorkspaceRequest {
    ListDir {
        #[serde(default)]
        rel_path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<usize>,
    },
    ReadFile {
        rel_path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        offset_bytes: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_bytes: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start_line: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        line_count: Option<usize>,
    },
    SearchFiles {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rel_path: Option<String>,
        query: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_results: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        include_ignored: Option<bool>,
    },
    WriteFile {
        rel_path: String,
        content: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_sha256: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        create_parents: Option<bool>,
    },
    EditFile {
        rel_path: String,
        old_text: String,
        new_text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_sha256: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replace_all: Option<bool>,
    },
    DeleteFile {
        rel_path: String,
    },
    Mkdir {
        rel_path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        create_parents: Option<bool>,
    },
}

impl WorkspaceRequest {
    pub fn op_name(&self) -> &'static str {
        match self {
            Self::ListDir { .. } => "list_dir",
            Self::ReadFile { .. } => "read_file",
            Self::SearchFiles { .. } => "search_files",
            Self::WriteFile { .. } => "write_file",
            Self::EditFile { .. } => "edit_file",
            Self::DeleteFile { .. } => "delete_file",
            Self::Mkdir { .. } => "mkdir",
        }
    }

    pub fn rel_path(&self) -> &str {
        match self {
            Self::ListDir { rel_path, .. }
            | Self::ReadFile { rel_path, .. }
            | Self::WriteFile { rel_path, .. }
            | Self::EditFile { rel_path, .. }
            | Self::DeleteFile { rel_path }
            | Self::Mkdir { rel_path, .. } => rel_path,
            Self::SearchFiles { rel_path, .. } => rel_path.as_deref().unwrap_or(""),
        }
    }

    pub fn is_write(&self) -> bool {
        matches!(self, Self::WriteFile { .. } | Self::EditFile { .. } | Self::DeleteFile { .. } | Self::Mkdir { .. })
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum WorkspaceEntryKind {
    File,
    Dir,
    Symlink,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceDirEntry {
    pub name: String,
    pub kind: WorkspaceEntryKind,
    pub size_bytes: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceSearchMatch {
    pub rel_path: String,
    pub line_number: usize,
    pub line_text: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum WorkspacePayload {
    ListDir {
        entries: Vec<WorkspaceDirEntry>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        next_cursor: Option<String>,
        truncated: bool,
    },
    ReadFile {
        content: String,
        sha256: String,
        total_bytes: u64,
        start_byte: u64,
        end_byte: u64,
        truncated: bool,
        line_count: usize,
    },
    SearchFiles {
        matches: Vec<WorkspaceSearchMatch>,
        scanned_files: usize,
        truncated: bool,
        timed_out: bool,
    },
    WriteFile {
        bytes_written: usize,
        sha256: String,
    },
    EditFile {
        replacements: usize,
        bytes_written: usize,
        sha256: String,
    },
    DeleteFile {
        deleted: bool,
    },
    Mkdir {
        created: bool,
    },
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceErrorCode {
    UnauthorizedPeer,
    UnknownCallerAgent,
    GroupNotFound,
    NotGroupMember,
    WorkspaceNotBound,
    AccessDenied,
    InvalidRequest,
    InvalidPath,
    PathEscape,
    SensitivePath,
    NotFound,
    NotRegularFile,
    IsDirectory,
    BinaryFile,
    Conflict,
    PayloadTooLarge,
    Busy,
    Timeout,
    Internal,
}

impl WorkspaceErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UnauthorizedPeer => "unauthorized_peer",
            Self::UnknownCallerAgent => "unknown_caller_agent",
            Self::GroupNotFound => "group_not_found",
            Self::NotGroupMember => "not_group_member",
            Self::WorkspaceNotBound => "workspace_not_bound",
            Self::AccessDenied => "access_denied",
            Self::InvalidRequest => "invalid_request",
            Self::InvalidPath => "invalid_path",
            Self::PathEscape => "path_escape",
            Self::SensitivePath => "sensitive_path",
            Self::NotFound => "not_found",
            Self::NotRegularFile => "not_regular_file",
            Self::IsDirectory => "is_directory",
            Self::BinaryFile => "binary_file",
            Self::Conflict => "conflict",
            Self::PayloadTooLarge => "payload_too_large",
            Self::Busy => "busy",
            Self::Timeout => "timeout",
            Self::Internal => "internal",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum WorkspaceResponse {
    Ok(WorkspacePayload),
    Err { code: WorkspaceErrorCode, message: String },
}

impl WorkspaceResponse {
    pub fn err(code: WorkspaceErrorCode, message: impl Into<String>) -> Self {
        Self::Err { code, message: message.into() }
    }
}

/// Cryptographically verified identity context for an inbound workspace RPC.
#[derive(Clone, Debug)]
pub struct WorkspaceRequestContext {
    pub peer_id: EndpointId,
    pub peer_name: String,
    pub caller_agent: String,
    pub group_id: String,
    pub op: WorkspaceRequest,
    /// Set to `true` by the network node when the RPC times out so blocking workers can exit promptly.
    pub cancelled: Arc<AtomicBool>,
}

impl WorkspaceRequestContext {
    /// Returns `true` once the caller-facing RPC deadline has expired.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }
}

/// Host handler invoked for authenticated `Request::WorkspaceOp` calls.
pub trait WorkspaceHandler: Send + Sync + 'static {
    fn handle<'a>(
        &'a self,
        ctx: WorkspaceRequestContext,
    ) -> Pin<Box<dyn Future<Output = WorkspaceResponse> + Send + 'a>>;
}

/// Generates a synthetic peer id for downstream host unit tests without adding a direct `iroh` dependency.
#[doc(hidden)]
pub fn random_endpoint_id() -> EndpointId {
    iroh::SecretKey::generate().public()
}
