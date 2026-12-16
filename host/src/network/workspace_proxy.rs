//! Controlled host-side QUIC workspace proxy, security guards, audit logging, and MCP tool definitions.

use crate::hub::Hub;
use crate::store::{RemoteWorkspaceAccess, now_ms};
use anyhow::{Result, anyhow, bail};
use codync_network::{
    MAX_WORKSPACE_PAYLOAD, WorkspaceDirEntry, WorkspaceEntryKind, WorkspaceErrorCode, WorkspaceHandler,
    WorkspacePayload, WorkspaceRequest, WorkspaceRequestContext, WorkspaceResponse, WorkspaceSearchMatch,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const MAX_LIST_ENTRIES: usize = 500;
const DEFAULT_LIST_ENTRIES: usize = 200;
const MAX_SEARCH_RESULTS: usize = 500;
const DEFAULT_SEARCH_RESULTS: usize = 100;
const MAX_SEARCH_FILES: usize = 10_000;
const MAX_SEARCH_FILE_BYTES: u64 = 2 * 1024 * 1024;
const SEARCH_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_SEARCH_LINE_BYTES: usize = 512;
const SNIFF_BYTES: usize = 8 * 1024;

pub const MCP_INSTRUCTIONS: &str = "Operate the bound remote group workspace using these scoped file tools. \
Paths are relative to the workspace root (never absolute or '..'). Sensitive files (.env, .git/config, *.pem, *.key, \
.ssh, .codync) are blocked. In readOnly mode only listing, reading, and searching are permitted.";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceAuditEntry {
    pub at_ms: u64,
    pub peer_id: String,
    pub peer_name: String,
    pub caller_agent: String,
    pub group_id: String,
    pub op: String,
    pub rel_path: String,
    pub access_mode: String,
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_written: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256_after: Option<String>,
}

pub(super) struct HostWorkspaceHandler {
    hub: Arc<Hub>,
    slot_name: String,
}

impl HostWorkspaceHandler {
    pub(super) fn new(hub: Arc<Hub>, slot_name: String) -> Self {
        Self { hub, slot_name }
    }
}

impl WorkspaceHandler for HostWorkspaceHandler {
    fn handle<'a>(
        &'a self,
        ctx: WorkspaceRequestContext,
    ) -> Pin<Box<dyn Future<Output = WorkspaceResponse> + Send + 'a>> {
        Box::pin(async move {
            let hub = self.hub.clone();
            let slot_name = self.slot_name.clone();
            match tokio::task::spawn_blocking(move || handle_sync(&hub, &slot_name, &ctx)).await {
                Ok(resp) => resp,
                Err(err) => WorkspaceResponse::err(WorkspaceErrorCode::Internal, format!("worker failed: {err}")),
            }
        })
    }
}

struct AuthorizedScope {
    canon_root: PathBuf,
    access: RemoteWorkspaceAccess,
}

fn handle_sync(hub: &Hub, slot_name: &str, ctx: &WorkspaceRequestContext) -> WorkspaceResponse {
    let is_write = ctx.op.is_write();
    let scope = match authorize_group_and_member(hub, slot_name, ctx) {
        Ok(scope) => scope,
        Err((code, msg, access_mode)) => {
            record_audit(hub, ctx, access_mode, "denied", Some(code), None, None);
            return WorkspaceResponse::err(code, msg);
        }
    };
    let access_mode = scope.access.as_str();
    let response = execute_op_with_cancel(&scope.canon_root, &ctx.op, &ctx.cancelled);
    match &response {
        WorkspaceResponse::Ok(payload) => {
            if is_write {
                let (bytes_written, sha256_after) = match payload {
                    WorkspacePayload::WriteFile { bytes_written, sha256 }
                    | WorkspacePayload::EditFile { bytes_written, sha256, .. } => {
                        (Some(*bytes_written), Some(sha256.clone()))
                    }
                    _ => (None, None),
                };
                record_audit(hub, ctx, access_mode, "ok", None, bytes_written, sha256_after);
            }
        }
        WorkspaceResponse::Err { code, .. } => {
            let outcome = match code {
                WorkspaceErrorCode::UnauthorizedPeer
                | WorkspaceErrorCode::UnknownCallerAgent
                | WorkspaceErrorCode::GroupNotFound
                | WorkspaceErrorCode::NotGroupMember
                | WorkspaceErrorCode::WorkspaceNotBound
                | WorkspaceErrorCode::AccessDenied
                | WorkspaceErrorCode::PathEscape
                | WorkspaceErrorCode::SensitivePath => "denied",
                _ => "error",
            };
            record_audit(hub, ctx, access_mode, outcome, Some(*code), None, None);
        }
    }
    response
}

fn record_audit(
    hub: &Hub,
    ctx: &WorkspaceRequestContext,
    access_mode: &str,
    outcome: &str,
    error_code: Option<WorkspaceErrorCode>,
    bytes_written: Option<usize>,
    sha256_after: Option<String>,
) {
    let entry = WorkspaceAuditEntry {
        at_ms: u64::try_from(now_ms()).unwrap_or(0),
        peer_id: ctx.peer_id.fmt_short().to_string(),
        peer_name: ctx.peer_name.clone(),
        caller_agent: ctx.caller_agent.clone(),
        group_id: ctx.group_id.clone(),
        op: ctx.op.op_name().to_owned(),
        rel_path: ctx.op.rel_path().to_owned(),
        access_mode: access_mode.to_owned(),
        outcome: outcome.to_owned(),
        error_code: error_code.map(|c| c.as_str().to_owned()),
        bytes_written,
        sha256_after,
    };
    tracing::info!(
        target: "codync::workspace_audit",
        peer_id = %entry.peer_id,
        peer_name = %entry.peer_name,
        caller_agent = %entry.caller_agent,
        group_id = %entry.group_id,
        op = %entry.op,
        rel_path = %entry.rel_path,
        access_mode = %entry.access_mode,
        outcome = %entry.outcome,
        error_code = entry.error_code.as_deref().unwrap_or(""),
        bytes_written = entry.bytes_written,
        "workspace_proxy_audit"
    );
    hub.record_workspace_audit(entry.clone());
    let data_dir = crate::service::data_dir();
    if cfg!(not(test))
        && data_dir.is_dir()
        && let Ok(line) = serde_json::to_string(&entry)
        && let Ok(mut f) = OpenOptions::new().create(true).append(true).open(data_dir.join("workspace-audit.jsonl"))
    {
        let _ = writeln!(f, "{line}");
    }
}

/// Guard 2: verify active group membership (never match bare local names), bound workspace root, and access tier.
fn authorize_group_and_member(
    hub: &Hub,
    slot_name: &str,
    ctx: &WorkspaceRequestContext,
) -> std::result::Result<AuthorizedScope, (WorkspaceErrorCode, String, &'static str)> {
    let Ok(Some(row)) = hub.store.bot(&ctx.group_id) else {
        return Err((WorkspaceErrorCode::GroupNotFound, format!("unknown group {}", ctx.group_id), "off"));
    };
    if row.deleted || !row.config.is_group() {
        return Err((WorkspaceErrorCode::GroupNotFound, format!("unknown group {}", ctx.group_id), "off"));
    }
    let group = row.config;
    let is_member = group.members.iter().any(|member| {
        let Some((agent, computer)) = member.split_once('@') else {
            return false;
        };
        agent == ctx.caller_agent
            && (computer.eq_ignore_ascii_case(&ctx.peer_name)
                || computer.eq_ignore_ascii_case(&format!("{}.{}", ctx.peer_name, slot_name)))
    });
    if !is_member {
        return Err((
            WorkspaceErrorCode::NotGroupMember,
            format!("{}@{} is not an active member of group {}", ctx.caller_agent, ctx.peer_name, ctx.group_id),
            group.effective_remote_workspace_access().as_str(),
        ));
    }
    let Some(root_raw) = group.projects.first() else {
        return Err((
            WorkspaceErrorCode::WorkspaceNotBound,
            format!("group {} has no workspace folder bound", ctx.group_id),
            "off",
        ));
    };
    let access = group.effective_remote_workspace_access();
    let mode_str = access.as_str();
    if !access.is_enabled() {
        return Err((
            WorkspaceErrorCode::AccessDenied,
            "remote workspace sharing is disabled for this group".into(),
            mode_str,
        ));
    }
    if ctx.op.is_write() && !access.allows_write() {
        return Err((
            WorkspaceErrorCode::AccessDenied,
            "remote workspace access is read-only for this group".into(),
            mode_str,
        ));
    }
    let canon_root = validate_group_workspace_dir(Path::new(root_raw)).map_err(|msg| {
        (WorkspaceErrorCode::WorkspaceNotBound, format!("invalid group workspace directory: {msg}"), mode_str)
    })?;
    Ok(AuthorizedScope { canon_root, access })
}

/// Validates a directory bound as a group's shared workspace root, rejecting root, system, home, and secret dirs.
pub fn validate_group_workspace_dir(dir: &Path) -> Result<PathBuf> {
    if !dir.is_absolute() {
        bail!("workspace folder must be an absolute path");
    }
    if is_disallowed_workspace_path(dir) {
        bail!("system, home, or sensitive directories cannot be shared as a group workspace");
    }
    let meta = fs::metadata(dir).map_err(|e| anyhow!("workspace folder does not exist: {e}"))?;
    if !meta.is_dir() {
        bail!("workspace path is not a directory");
    }
    let canon = fs::canonicalize(dir).map_err(|e| anyhow!("failed to resolve workspace folder: {e}"))?;
    if is_disallowed_workspace_path(&canon) {
        bail!("system, home, or sensitive directories cannot be shared as a group workspace");
    }
    Ok(canon)
}

fn is_disallowed_workspace_path(path: &Path) -> bool {
    if path.parent().is_none() {
        return true;
    }
    if let Some(home) = dirs::home_dir() {
        if path == home {
            return true;
        }
        if let Ok(canon_home) = fs::canonicalize(&home)
            && path == canon_home
        {
            return true;
        }
        for sensitive in [".ssh", ".codync", ".gnupg", ".aws"] {
            let sub = home.join(sensitive);
            if path.starts_with(&sub) {
                return true;
            }
            if let Ok(canon_sub) = fs::canonicalize(&sub)
                && path.starts_with(&canon_sub)
            {
                return true;
            }
        }
    }
    let s = path.to_string_lossy();
    let lower = s.to_ascii_lowercase();
    for prefix in [
        "/etc",
        "/usr",
        "/bin",
        "/sbin",
        "/lib",
        "/lib64",
        "/boot",
        "/dev",
        "/proc",
        "/sys",
        "/root",
        "/run",
        "/var/log",
        "/var/run",
        "/var/db",
        "/private/etc",
        "/private/var/log",
        "/private/var/run",
        "/private/var/db",
        "/system",
        "/library",
        "/applications",
    ] {
        if path == Path::new(prefix) || path.starts_with(prefix) {
            return true;
        }
    }
    for exact in ["/tmp", "/private/tmp", "/var", "/private/var", "/users", "/home"] {
        if lower == exact {
            return true;
        }
    }
    #[cfg(windows)]
    {
        for win_prefix in ["c:\\windows", "c:\\program files", "c:\\program files (x86)"] {
            if lower == win_prefix || lower.starts_with(&format!("{win_prefix}\\")) {
                return true;
            }
        }
    }
    false
}

/// Guard 3: lexical & canonical path containment + sensitive-file filtering.
fn parse_safe_relative_path(
    rel_path: &str,
    allow_empty: bool,
    for_write: bool,
) -> std::result::Result<Vec<String>, (WorkspaceErrorCode, String)> {
    if rel_path.contains('\0') {
        return Err((WorkspaceErrorCode::InvalidPath, "path contains NUL byte".into()));
    }
    if rel_path.contains('\\') {
        return Err((WorkspaceErrorCode::InvalidPath, "backslashes are not allowed in workspace paths".into()));
    }
    if rel_path.starts_with('/') {
        return Err((WorkspaceErrorCode::PathEscape, "absolute paths are forbidden".into()));
    }
    let mut parts = Vec::new();
    for comp in Path::new(rel_path).components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => {
                let s =
                    seg.to_str().ok_or_else(|| (WorkspaceErrorCode::InvalidPath, "non-UTF-8 path segment".into()))?;
                if !s.is_empty() {
                    parts.push(s.to_owned());
                }
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err((WorkspaceErrorCode::PathEscape, "path escapes workspace root".into()));
            }
        }
    }
    if parts.is_empty() && !allow_empty {
        return Err((WorkspaceErrorCode::InvalidPath, "rel_path must not be empty".into()));
    }
    check_sensitive_parts(&parts, for_write)?;
    Ok(parts)
}

fn check_sensitive_parts(parts: &[String], for_write: bool) -> std::result::Result<(), (WorkspaceErrorCode, String)> {
    if parts.is_empty() {
        return Ok(());
    }
    for (idx, part) in parts.iter().enumerate() {
        let lower = part.to_ascii_lowercase();
        if lower == ".ssh" || lower == ".codync" {
            return Err((WorkspaceErrorCode::SensitivePath, format!("access to {part} is forbidden")));
        }
        if lower == ".git" {
            if for_write {
                return Err((WorkspaceErrorCode::SensitivePath, "writing inside .git is forbidden".into()));
            }
            if let Some(next) = parts.get(idx + 1).map(|s| s.to_ascii_lowercase())
                && (next == "config" || next == "credentials" || next == "hooks")
            {
                return Err((WorkspaceErrorCode::SensitivePath, format!("access to .git/{next} is forbidden")));
            }
        }
        if is_sensitive_filename(&lower) {
            return Err((WorkspaceErrorCode::SensitivePath, format!("access to sensitive file {part} is forbidden")));
        }
    }
    Ok(())
}

fn is_sensitive_filename(lower: &str) -> bool {
    if lower == ".env" || lower.starts_with(".env.") {
        return true;
    }
    if Path::new(lower)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("pem") || ext.eq_ignore_ascii_case("key"))
    {
        return true;
    }
    lower == "id_rsa" || lower.starts_with("id_rsa.") || lower == "id_ed25519" || lower.starts_with("id_ed25519.")
}

#[cfg(not(unix))]
struct ResolvedPath {
    joined: PathBuf,
}

#[cfg(not(unix))]
fn resolve_existing_path(
    canon_root: &Path,
    rel_path: &str,
    allow_empty: bool,
    for_write: bool,
) -> std::result::Result<(ResolvedPath, PathBuf), (WorkspaceErrorCode, String)> {
    let rel_parts = parse_safe_relative_path(rel_path, allow_empty, for_write)?;
    let mut joined = canon_root.to_path_buf();
    for part in &rel_parts {
        joined.push(part);
    }
    let mut probe = canon_root.to_path_buf();
    for part in &rel_parts {
        probe.push(part);
        match fs::symlink_metadata(&probe) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let target = fs::canonicalize(&probe).map_err(|_| {
                    (WorkspaceErrorCode::PathEscape, "dangling or escaping symlink is forbidden".into())
                })?;
                if !target.starts_with(canon_root) {
                    return Err((WorkspaceErrorCode::PathEscape, "symlink target escapes workspace".into()));
                }
                if for_write && probe == joined {
                    return Err((WorkspaceErrorCode::NotRegularFile, "cannot modify symlink".into()));
                }
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err((WorkspaceErrorCode::NotFound, format!("path not found: {rel_path}")));
            }
            Err(e) => return Err((WorkspaceErrorCode::Internal, format!("failed to stat path: {e}"))),
        }
    }
    let canon_target = fs::canonicalize(&joined).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            (WorkspaceErrorCode::NotFound, format!("path not found: {rel_path}"))
        } else {
            (WorkspaceErrorCode::Internal, format!("failed to canonicalize path: {e}"))
        }
    })?;
    if !canon_target.starts_with(canon_root) {
        return Err((WorkspaceErrorCode::PathEscape, "resolved path escapes workspace root".into()));
    }
    let rel_after = canon_target
        .strip_prefix(canon_root)
        .map_err(|_| (WorkspaceErrorCode::PathEscape, "resolved path escapes workspace root".into()))?;
    let canon_parts: Vec<String> =
        rel_after.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    check_sensitive_parts(&canon_parts, for_write)?;
    Ok((ResolvedPath { joined }, canon_target))
}

#[cfg(not(unix))]
fn ensure_safe_ancestors(
    canon_root: &Path,
    rel_parts: &[String],
    create_parents: bool,
    for_write: bool,
) -> std::result::Result<PathBuf, (WorkspaceErrorCode, String)> {
    let mut cur = canon_root.to_path_buf();
    let parent_count = rel_parts.len().saturating_sub(1);
    for part in &rel_parts[..parent_count] {
        cur.push(part);
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    let target = fs::canonicalize(&cur)
                        .map_err(|_| (WorkspaceErrorCode::PathEscape, "symlink parent escapes workspace".into()))?;
                    if !target.starts_with(canon_root) {
                        return Err((WorkspaceErrorCode::PathEscape, "symlink parent escapes workspace".into()));
                    }
                    let rel_after = target
                        .strip_prefix(canon_root)
                        .map_err(|_| (WorkspaceErrorCode::PathEscape, "symlink parent escapes workspace".into()))?;
                    let canon_parts: Vec<String> =
                        rel_after.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
                    check_sensitive_parts(&canon_parts, for_write)?;
                } else if !meta.is_dir() {
                    return Err((WorkspaceErrorCode::InvalidPath, "parent path is not a directory".into()));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if !create_parents {
                    return Err((WorkspaceErrorCode::NotFound, "parent directory does not exist".into()));
                }
                fs::create_dir(&cur).map_err(|err| {
                    (WorkspaceErrorCode::Internal, format!("failed to create parent directory: {err}"))
                })?;
            }
            Err(e) => return Err((WorkspaceErrorCode::Internal, format!("failed to inspect parent: {e}"))),
        }
    }
    Ok(cur)
}

fn check_cancelled(cancelled: &AtomicBool) -> std::result::Result<(), (WorkspaceErrorCode, String)> {
    if cancelled.load(Ordering::Relaxed) {
        return Err((WorkspaceErrorCode::Timeout, "workspace operation cancelled due to timeout".into()));
    }
    Ok(())
}

fn map_io_err(action: &str, err: &std::io::Error) -> (WorkspaceErrorCode, String) {
    if err.kind() == std::io::ErrorKind::NotFound {
        (WorkspaceErrorCode::NotFound, format!("{action}: not found"))
    } else if err.kind() == std::io::ErrorKind::IsADirectory {
        (WorkspaceErrorCode::IsDirectory, format!("{action}: target is a directory"))
    } else {
        #[cfg(unix)]
        if err.raw_os_error() == Some(libc::ELOOP) {
            return (WorkspaceErrorCode::PathEscape, format!("{action}: symlinks are not followed"));
        }
        (WorkspaceErrorCode::Internal, format!("{action}: {err}"))
    }
}

#[cfg(test)]
fn execute_op(canon_root: &Path, op: &WorkspaceRequest) -> WorkspaceResponse {
    execute_op_with_cancel(canon_root, op, &AtomicBool::new(false))
}

fn execute_op_with_cancel(canon_root: &Path, op: &WorkspaceRequest, cancelled: &AtomicBool) -> WorkspaceResponse {
    if check_cancelled(cancelled).is_err() {
        return WorkspaceResponse::err(WorkspaceErrorCode::Timeout, "workspace operation cancelled due to timeout");
    }
    #[cfg(unix)]
    let res = unix_ops::execute_op(canon_root, op, cancelled);
    #[cfg(not(unix))]
    let res = fallback_ops::execute_op(canon_root, op, cancelled);
    match res {
        Ok(payload) => WorkspaceResponse::Ok(payload),
        Err((code, msg)) => WorkspaceResponse::Err { code, message: msg },
    }
}

fn hex_digest(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn floor_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn ceil_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

fn read_validated_utf8_from_file(
    mut file: File,
    cancelled: &AtomicBool,
) -> std::result::Result<(String, String), (WorkspaceErrorCode, String)> {
    let mut buf = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024].into_boxed_slice();
    let mut hasher = Sha256::new();
    let mut checked_head = false;
    loop {
        check_cancelled(cancelled)?;
        let n = file.read(&mut chunk).map_err(|e| map_io_err("read file", &e))?;
        if n == 0 {
            break;
        }
        let slice = &chunk[..n];
        if slice.contains(&0) {
            return Err((WorkspaceErrorCode::BinaryFile, "binary file cannot be read as UTF-8".into()));
        }
        if !checked_head {
            let head = &slice[..n.min(SNIFF_BYTES)];
            if let Err(err) = std::str::from_utf8(head)
                && err.error_len().is_some()
            {
                return Err((WorkspaceErrorCode::BinaryFile, "binary or non-UTF-8 file".into()));
            }
            checked_head = true;
        }
        hasher.update(slice);
        if buf.len().saturating_add(n) > 16 * 1024 * 1024 {
            return Err((WorkspaceErrorCode::PayloadTooLarge, "file exceeds 16 MiB proxy safety limit".into()));
        }
        buf.extend_from_slice(slice);
    }
    let text =
        String::from_utf8(buf).map_err(|_| (WorkspaceErrorCode::BinaryFile, "binary or non-UTF-8 file".to_owned()))?;
    let sha256 = hex_digest(&hasher.finalize());
    Ok((text, sha256))
}

fn paginate_list_entries(
    mut entries: Vec<WorkspaceDirEntry>,
    cursor: Option<&str>,
    limit: Option<usize>,
) -> WorkspacePayload {
    let limit = limit.unwrap_or(DEFAULT_LIST_ENTRIES).clamp(1, MAX_LIST_ENTRIES);
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let filtered: Vec<WorkspaceDirEntry> =
        entries.into_iter().filter(|e| cursor.is_none_or(|c| e.name.as_str() > c)).collect();
    let truncated = filtered.len() > limit;
    let page: Vec<WorkspaceDirEntry> = filtered.into_iter().take(limit).collect();
    let next_cursor = truncated.then(|| page.last().map(|e| e.name.clone())).flatten();
    WorkspacePayload::ListDir { entries: page, next_cursor, truncated }
}

fn slice_read_file_text(
    text: &str,
    sha256: String,
    offset_bytes: Option<u64>,
    max_bytes: Option<usize>,
    start_line: Option<usize>,
    line_count: Option<usize>,
) -> WorkspacePayload {
    let total_bytes = u64::try_from(text.len()).unwrap_or(u64::MAX);
    if start_line.is_some() || line_count.is_some() {
        let start_idx = start_line.unwrap_or(1).saturating_sub(1);
        let max_lines = line_count.unwrap_or(usize::MAX);
        let lines: Vec<&str> = text.lines().collect();
        let mut selected = String::new();
        let mut lines_emitted = 0usize;
        let mut truncated = false;
        let mut byte_offset = 0usize;
        for line in lines.iter().take(start_idx) {
            byte_offset = byte_offset.saturating_add(line.len() + 1);
        }
        let mut end_offset = byte_offset.min(text.len());
        for (i, line) in lines.iter().enumerate().skip(start_idx) {
            if lines_emitted >= max_lines {
                truncated = true;
                break;
            }
            let addition = if selected.is_empty() { line.len() } else { line.len() + 1 };
            if selected.len().saturating_add(addition) > MAX_WORKSPACE_PAYLOAD {
                if selected.is_empty() {
                    let end = floor_char_boundary(line, MAX_WORKSPACE_PAYLOAD);
                    selected.push_str(&line[..end]);
                    end_offset = end_offset.saturating_add(end);
                    lines_emitted = 1;
                }
                truncated = true;
                break;
            }
            if !selected.is_empty() {
                selected.push('\n');
            }
            selected.push_str(line);
            end_offset = end_offset.saturating_add(addition);
            lines_emitted += 1;
            if i + 1 < lines.len() && lines_emitted >= max_lines {
                truncated = true;
                break;
            }
        }
        return WorkspacePayload::ReadFile {
            content: selected,
            sha256,
            total_bytes,
            start_byte: u64::try_from(byte_offset.min(text.len())).unwrap_or(total_bytes),
            end_byte: u64::try_from(end_offset.min(text.len())).unwrap_or(total_bytes),
            truncated,
            line_count: lines_emitted,
        };
    }

    let raw_start = usize::try_from(offset_bytes.unwrap_or(0)).unwrap_or(text.len()).min(text.len());
    let start = ceil_char_boundary(text, raw_start);
    let max_len = max_bytes.unwrap_or(MAX_WORKSPACE_PAYLOAD).min(MAX_WORKSPACE_PAYLOAD);
    let raw_end = start.saturating_add(max_len).min(text.len());
    let end = floor_char_boundary(text, raw_end);
    let slice = &text[start..end];
    let line_cnt = slice.lines().count();
    WorkspacePayload::ReadFile {
        content: slice.to_owned(),
        sha256,
        total_bytes,
        start_byte: u64::try_from(start).unwrap_or(u64::MAX),
        end_byte: u64::try_from(end).unwrap_or(u64::MAX),
        truncated: end < text.len(),
        line_count: line_cnt,
    }
}

fn validate_edit_inputs(old_text: &str, new_text: &str) -> std::result::Result<(), (WorkspaceErrorCode, String)> {
    if old_text.is_empty() {
        return Err((WorkspaceErrorCode::InvalidRequest, "old_text must not be empty".into()));
    }
    if old_text.len() > MAX_WORKSPACE_PAYLOAD || new_text.len() > MAX_WORKSPACE_PAYLOAD {
        return Err((WorkspaceErrorCode::PayloadTooLarge, "edit payload exceeds limit".into()));
    }
    if old_text.as_bytes().contains(&0) || new_text.as_bytes().contains(&0) {
        return Err((WorkspaceErrorCode::BinaryFile, "binary NUL bytes are not allowed in edit_file".into()));
    }
    Ok(())
}

fn apply_edit(
    current: &str,
    actual_sha: &str,
    old_text: &str,
    new_text: &str,
    expected_sha256: Option<&str>,
    replace_all: bool,
) -> std::result::Result<(String, usize), (WorkspaceErrorCode, String)> {
    if let Some(expected) = expected_sha256
        && actual_sha != expected
    {
        return Err((
            WorkspaceErrorCode::Conflict,
            format!("sha256 mismatch: expected {expected}, found {actual_sha}"),
        ));
    }
    let matches = current.match_indices(old_text).count();
    if matches == 0 {
        return Err((WorkspaceErrorCode::Conflict, "old_text not found in file".into()));
    }
    if matches > 1 && !replace_all {
        return Err((
            WorkspaceErrorCode::Conflict,
            format!("old_text matched {matches} times; pass replace_all=true or more surrounding lines"),
        ));
    }
    let (updated, replacements) = if replace_all {
        (current.replace(old_text, new_text), matches)
    } else {
        (current.replacen(old_text, new_text, 1), 1)
    };
    if updated.len() > MAX_WORKSPACE_PAYLOAD {
        return Err((
            WorkspaceErrorCode::PayloadTooLarge,
            format!("edited file exceeds {MAX_WORKSPACE_PAYLOAD} bytes"),
        ));
    }
    Ok((updated, replacements))
}

#[cfg(unix)]
mod unix_ops {
    use super::{
        AtomicBool, Component, DEFAULT_SEARCH_RESULTS, Digest, File, Instant, MAX_SEARCH_FILE_BYTES, MAX_SEARCH_FILES,
        MAX_SEARCH_LINE_BYTES, MAX_SEARCH_RESULTS, MAX_WORKSPACE_PAYLOAD, Path, Read, SEARCH_TIMEOUT, Sha256,
        WorkspaceDirEntry, WorkspaceEntryKind, WorkspaceErrorCode, WorkspacePayload, WorkspaceRequest,
        WorkspaceSearchMatch, Write, apply_edit, check_cancelled, check_sensitive_parts, floor_char_boundary,
        hex_digest, map_io_err, paginate_list_entries, parse_safe_relative_path, read_validated_utf8_from_file,
        slice_read_file_text, validate_edit_inputs,
    };
    use std::ffi::{CStr, CString, OsStr};
    use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;

    struct DirGuard(*mut libc::DIR);

    impl Drop for DirGuard {
        fn drop(&mut self) {
            // SAFETY: `self.0` was opened via `fdopendir` and has not been closed yet.
            unsafe {
                libc::closedir(self.0);
            }
        }
    }

    struct FlockGuard<'a>(BorrowedFd<'a>);

    impl Drop for FlockGuard<'_> {
        fn drop(&mut self) {
            // SAFETY: `self.0` is an open directory descriptor locked with `LOCK_EX`.
            unsafe {
                libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
            }
        }
    }

    pub(super) fn execute_op(
        canon_root: &Path,
        op: &WorkspaceRequest,
        cancelled: &AtomicBool,
    ) -> Result<WorkspacePayload, (WorkspaceErrorCode, String)> {
        match op {
            WorkspaceRequest::ListDir { rel_path, cursor, limit } => {
                op_list_dir(canon_root, rel_path, cursor.as_deref(), *limit, cancelled)
            }
            WorkspaceRequest::ReadFile { rel_path, offset_bytes, max_bytes, start_line, line_count } => {
                op_read_file(canon_root, rel_path, *offset_bytes, *max_bytes, *start_line, *line_count, cancelled)
            }
            WorkspaceRequest::SearchFiles { rel_path, query, max_results, include_ignored } => op_search_files(
                canon_root,
                rel_path.as_deref().unwrap_or(""),
                query,
                *max_results,
                *include_ignored,
                cancelled,
            ),
            WorkspaceRequest::WriteFile { rel_path, content, expected_sha256, create_parents } => op_write_file(
                canon_root,
                rel_path,
                content,
                expected_sha256.as_deref(),
                create_parents.unwrap_or(false),
                cancelled,
            ),
            WorkspaceRequest::EditFile { rel_path, old_text, new_text, expected_sha256, replace_all } => op_edit_file(
                canon_root,
                rel_path,
                old_text,
                new_text,
                expected_sha256.as_deref(),
                replace_all.unwrap_or(false),
                cancelled,
            ),
            WorkspaceRequest::DeleteFile { rel_path } => op_delete_file(canon_root, rel_path, cancelled),
            WorkspaceRequest::Mkdir { rel_path, create_parents } => {
                op_mkdir(canon_root, rel_path, create_parents.unwrap_or(false), cancelled)
            }
        }
    }

    fn to_cstr(name: &str) -> Result<CString, (WorkspaceErrorCode, String)> {
        CString::new(name).map_err(|_| (WorkspaceErrorCode::InvalidPath, "path contains NUL byte".into()))
    }

    fn open_root_fd(canon_root: &Path) -> Result<OwnedFd, (WorkspaceErrorCode, String)> {
        let c_root = CString::new(canon_root.as_os_str().as_bytes())
            .map_err(|_| (WorkspaceErrorCode::InvalidPath, "workspace root contains NUL byte".into()))?;
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: `c_root` is a valid NUL-terminated path string; returns a new FD or -1.
        let raw = unsafe { libc::open(c_root.as_ptr(), flags) };
        if raw < 0 {
            return Err(map_io_err("open workspace root", &std::io::Error::last_os_error()));
        }
        // SAFETY: `raw` is a newly opened owned descriptor.
        Ok(unsafe { OwnedFd::from_raw_fd(raw) })
    }

    fn openat_dir(parent: BorrowedFd<'_>, name: &CStr) -> std::io::Result<OwnedFd> {
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: `parent` is a valid open directory FD and `name` is NUL-terminated.
        let raw = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) };
        if raw < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: `raw` is a newly opened owned descriptor.
        Ok(unsafe { OwnedFd::from_raw_fd(raw) })
    }

    fn openat_file_read(parent: BorrowedFd<'_>, name: &CStr) -> std::io::Result<OwnedFd> {
        let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: `parent` is a valid open directory FD and `name` is NUL-terminated.
        let raw = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) };
        if raw < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: `raw` is a newly opened owned descriptor.
        Ok(unsafe { OwnedFd::from_raw_fd(raw) })
    }

    fn openat_temp_write(parent: BorrowedFd<'_>, name: &CStr, mode: libc::mode_t) -> std::io::Result<OwnedFd> {
        let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: `parent` is a valid open directory FD and `name` is NUL-terminated.
        let raw = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags, libc::c_uint::from(mode)) };
        if raw < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: `raw` is a newly opened owned descriptor.
        Ok(unsafe { OwnedFd::from_raw_fd(raw) })
    }

    fn fstatat_nofollow(parent: BorrowedFd<'_>, name: &CStr) -> std::io::Result<libc::stat> {
        let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: `parent` is a valid open directory FD, `name` is NUL-terminated, and `st` is valid out memory.
        let rc =
            unsafe { libc::fstatat(parent.as_raw_fd(), name.as_ptr(), st.as_mut_ptr(), libc::AT_SYMLINK_NOFOLLOW) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: `fstatat` succeeded and initialized `st`.
        Ok(unsafe { st.assume_init() })
    }

    fn fstat_fd(fd: BorrowedFd<'_>) -> std::io::Result<libc::stat> {
        let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: `fd` is an open file descriptor and `st` is valid out memory.
        let rc = unsafe { libc::fstat(fd.as_raw_fd(), st.as_mut_ptr()) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: `fstat` succeeded and initialized `st`.
        Ok(unsafe { st.assume_init() })
    }

    fn dup_cloexec(fd: BorrowedFd<'_>) -> std::io::Result<OwnedFd> {
        // SAFETY: `fd` is a valid open descriptor; `F_DUPFD_CLOEXEC` creates a duplicate with FD_CLOEXEC.
        let raw = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
        if raw < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: `raw` is a newly created owned descriptor.
        Ok(unsafe { OwnedFd::from_raw_fd(raw) })
    }

    fn lock_dir(fd: BorrowedFd<'_>) -> std::io::Result<FlockGuard<'_>> {
        loop {
            // SAFETY: `fd` is a valid open directory descriptor.
            let rc = unsafe { libc::flock(fd.as_raw_fd(), libc::LOCK_EX) };
            if rc == 0 {
                return Ok(FlockGuard(fd));
            }
            let err = std::io::Error::last_os_error();
            if err.kind() != std::io::ErrorKind::Interrupted {
                return Err(err);
            }
        }
    }

    fn classify_symlink_err(parent: BorrowedFd<'_>, name: &CStr) -> (WorkspaceErrorCode, String) {
        let mut buf = [0u8; 4096];
        // SAFETY: `parent` is a valid open directory FD, `name` is NUL-terminated, and `buf` is writable.
        let n = unsafe {
            libc::readlinkat(parent.as_raw_fd(), name.as_ptr(), buf.as_mut_ptr().cast::<libc::c_char>(), buf.len())
        };
        if n > 0 {
            let len = usize::try_from(n).unwrap_or(0).min(buf.len());
            let target = OsStr::from_bytes(&buf[..len]).to_string_lossy();
            let parts: Vec<String> = Path::new(target.as_ref())
                .components()
                .filter_map(|c| match c {
                    Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
                    _ => None,
                })
                .collect();
            if let Err(err) = check_sensitive_parts(&parts, false) {
                return err;
            }
        }
        (WorkspaceErrorCode::PathEscape, "symlinks are forbidden in remote workspace".into())
    }

    fn traverse_dirs(
        canon_root: &Path,
        dir_parts: &[String],
        create_missing: bool,
        cancelled: &AtomicBool,
    ) -> Result<OwnedFd, (WorkspaceErrorCode, String)> {
        let mut cur = open_root_fd(canon_root)?;
        for seg in dir_parts {
            check_cancelled(cancelled)?;
            let c_seg = to_cstr(seg)?;
            match openat_dir(cur.as_fd(), &c_seg) {
                Ok(child) => cur = child,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound && create_missing => {
                    // SAFETY: `cur` is a valid open directory FD and `c_seg` is NUL-terminated.
                    let rc = unsafe { libc::mkdirat(cur.as_raw_fd(), c_seg.as_ptr(), 0o755) };
                    if rc != 0 {
                        let mk_err = std::io::Error::last_os_error();
                        if mk_err.kind() != std::io::ErrorKind::AlreadyExists {
                            return Err(map_io_err("create parent directory", &mk_err));
                        }
                    }
                    cur = openat_dir(cur.as_fd(), &c_seg).map_err(|e| {
                        if e.raw_os_error() == Some(libc::ENOTDIR)
                            && fstatat_nofollow(cur.as_fd(), &c_seg)
                                .is_ok_and(|st| (st.st_mode & libc::S_IFMT) == libc::S_IFLNK)
                        {
                            (WorkspaceErrorCode::PathEscape, format!("symlink directory {seg} is forbidden"))
                        } else {
                            map_dir_open_err(seg, &e)
                        }
                    })?;
                }
                Err(err) => {
                    if err.raw_os_error() == Some(libc::ENOTDIR)
                        && fstatat_nofollow(cur.as_fd(), &c_seg)
                            .is_ok_and(|st| (st.st_mode & libc::S_IFMT) == libc::S_IFLNK)
                    {
                        return Err((WorkspaceErrorCode::PathEscape, format!("symlink directory {seg} is forbidden")));
                    }
                    return Err(map_dir_open_err(seg, &err));
                }
            }
        }
        Ok(cur)
    }

    fn map_dir_open_err(seg: &str, err: &std::io::Error) -> (WorkspaceErrorCode, String) {
        if err.raw_os_error() == Some(libc::ELOOP) {
            (WorkspaceErrorCode::PathEscape, format!("symlink directory {seg} is forbidden"))
        } else if err.raw_os_error() == Some(libc::ENOTDIR) {
            (WorkspaceErrorCode::InvalidPath, format!("path component {seg} is not a directory"))
        } else if err.kind() == std::io::ErrorKind::NotFound {
            (WorkspaceErrorCode::NotFound, format!("directory not found: {seg}"))
        } else {
            map_io_err("open directory", err)
        }
    }

    fn read_dir_entries(
        dir_fd: BorrowedFd<'_>,
        cancelled: &AtomicBool,
    ) -> Result<Vec<CString>, (WorkspaceErrorCode, String)> {
        let dup = dup_cloexec(dir_fd).map_err(|e| map_io_err("dup directory", &e))?;
        // SAFETY: `dup` is a valid owned directory FD; `fdopendir` takes ownership on success.
        let dir_ptr = unsafe { libc::fdopendir(dup.as_raw_fd()) };
        if dir_ptr.is_null() {
            return Err(map_io_err("fdopendir", &std::io::Error::last_os_error()));
        }
        std::mem::forget(dup);
        let _guard = DirGuard(dir_ptr);
        let mut names = Vec::new();
        loop {
            check_cancelled(cancelled)?;
            // SAFETY: `dir_ptr` is a live `DIR*` stream.
            let ent = unsafe { libc::readdir(dir_ptr) };
            if ent.is_null() {
                break;
            }
            // SAFETY: `ent` is non-null and `d_name` is a NUL-terminated entry name.
            let c_name = unsafe { CStr::from_ptr((*ent).d_name.as_ptr()) };
            let bytes = c_name.to_bytes();
            if bytes == b"." || bytes == b".." {
                continue;
            }
            names.push(c_name.to_owned());
        }
        Ok(names)
    }

    fn op_list_dir(
        canon_root: &Path,
        rel_path: &str,
        cursor: Option<&str>,
        limit: Option<usize>,
        cancelled: &AtomicBool,
    ) -> Result<WorkspacePayload, (WorkspaceErrorCode, String)> {
        let parts = parse_safe_relative_path(rel_path, true, false)?;
        let dir_fd = traverse_dirs(canon_root, &parts, false, cancelled)?;
        let names = read_dir_entries(dir_fd.as_fd(), cancelled)?;
        let mut entries = Vec::with_capacity(names.len());
        for c_name in names {
            check_cancelled(cancelled)?;
            let Ok(st) = fstatat_nofollow(dir_fd.as_fd(), &c_name) else { continue };
            let fmt = st.st_mode & libc::S_IFMT;
            let (kind, size_bytes) = if fmt == libc::S_IFLNK {
                (WorkspaceEntryKind::Symlink, 0)
            } else if fmt == libc::S_IFDIR {
                (WorkspaceEntryKind::Dir, 0)
            } else {
                let size = if fmt == libc::S_IFREG { u64::try_from(st.st_size).unwrap_or(0) } else { 0 };
                (WorkspaceEntryKind::File, size)
            };
            let name = OsStr::from_bytes(c_name.to_bytes()).to_string_lossy().into_owned();
            entries.push(WorkspaceDirEntry { name, kind, size_bytes });
        }
        Ok(paginate_list_entries(entries, cursor, limit))
    }

    fn open_verified_regular_file(
        parent_fd: BorrowedFd<'_>,
        c_leaf: &CStr,
    ) -> Result<File, (WorkspaceErrorCode, String)> {
        let st = fstatat_nofollow(parent_fd, c_leaf).map_err(|e| map_io_err("stat file", &e))?;
        let fmt = st.st_mode & libc::S_IFMT;
        if fmt == libc::S_IFLNK {
            return Err(classify_symlink_err(parent_fd, c_leaf));
        }
        if fmt == libc::S_IFDIR {
            return Err((WorkspaceErrorCode::IsDirectory, "path is a directory".into()));
        }
        if fmt != libc::S_IFREG {
            return Err((WorkspaceErrorCode::NotRegularFile, "path is not a regular file".into()));
        }
        let fd = match openat_file_read(parent_fd, c_leaf) {
            Ok(fd) => fd,
            Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
                return Err(classify_symlink_err(parent_fd, c_leaf));
            }
            Err(e) => return Err(map_io_err("open file", &e)),
        };
        let opened_st = fstat_fd(fd.as_fd()).map_err(|e| map_io_err("fstat file", &e))?;
        if (opened_st.st_mode & libc::S_IFMT) != libc::S_IFREG {
            return Err((WorkspaceErrorCode::NotRegularFile, "path is not a regular file".into()));
        }
        Ok(File::from(fd))
    }

    fn op_read_file(
        canon_root: &Path,
        rel_path: &str,
        offset_bytes: Option<u64>,
        max_bytes: Option<usize>,
        start_line: Option<usize>,
        line_count: Option<usize>,
        cancelled: &AtomicBool,
    ) -> Result<WorkspacePayload, (WorkspaceErrorCode, String)> {
        let parts = parse_safe_relative_path(rel_path, false, false)?;
        let (parents, leaf) = (&parts[..parts.len() - 1], &parts[parts.len() - 1]);
        let parent_fd = traverse_dirs(canon_root, parents, false, cancelled)?;
        let c_leaf = to_cstr(leaf)?;
        let file = open_verified_regular_file(parent_fd.as_fd(), &c_leaf)?;
        let (text, sha256) = read_validated_utf8_from_file(file, cancelled)?;
        Ok(slice_read_file_text(&text, sha256, offset_bytes, max_bytes, start_line, line_count))
    }

    fn op_search_files(
        canon_root: &Path,
        rel_path: &str,
        query: &str,
        max_results: Option<usize>,
        include_ignored: Option<bool>,
        cancelled: &AtomicBool,
    ) -> Result<WorkspacePayload, (WorkspaceErrorCode, String)> {
        if query.is_empty() {
            return Err((WorkspaceErrorCode::InvalidRequest, "search query must not be empty".into()));
        }
        let start_parts = parse_safe_relative_path(rel_path, true, false)?;
        let start_fd = traverse_dirs(canon_root, &start_parts, false, cancelled)?;
        let max_results = max_results.unwrap_or(DEFAULT_SEARCH_RESULTS).clamp(1, MAX_SEARCH_RESULTS);
        let include_ignored = include_ignored.unwrap_or(false);
        let deadline = Instant::now() + SEARCH_TIMEOUT;
        let mut stack = vec![(start_fd, start_parts)];
        let mut matches = Vec::new();
        let mut scanned_files = 0usize;
        let mut truncated = false;
        let mut timed_out = false;
        let mut payload_bytes = 0usize;

        'walk: while let Some((dir_fd, dir_parts)) = stack.pop() {
            check_cancelled(cancelled)?;
            if Instant::now() >= deadline {
                timed_out = true;
                truncated = true;
                break;
            }
            let Ok(mut children) = read_dir_entries(dir_fd.as_fd(), cancelled) else {
                check_cancelled(cancelled)?;
                continue;
            };
            children.sort_by(|a, b| a.to_bytes().cmp(b.to_bytes()));
            for c_name in children {
                check_cancelled(cancelled)?;
                if Instant::now() >= deadline {
                    timed_out = true;
                    truncated = true;
                    break 'walk;
                }
                let Ok(st) = fstatat_nofollow(dir_fd.as_fd(), &c_name) else { continue };
                let fmt = st.st_mode & libc::S_IFMT;
                if fmt == libc::S_IFLNK {
                    continue;
                }
                let Ok(name_str) = c_name.to_str() else { continue };
                let name_lower = name_str.to_ascii_lowercase();
                let mut child_parts = dir_parts.clone();
                child_parts.push(name_str.to_owned());
                if fmt == libc::S_IFDIR {
                    if matches!(name_lower.as_str(), ".git" | ".ssh" | ".codync") {
                        continue;
                    }
                    if !include_ignored
                        && matches!(name_lower.as_str(), "node_modules" | "target" | "dist" | "build" | ".next")
                    {
                        continue;
                    }
                    if let Ok(child_fd) = openat_dir(dir_fd.as_fd(), &c_name) {
                        stack.push((child_fd, child_parts));
                    }
                    continue;
                }
                if fmt != libc::S_IFREG || check_sensitive_parts(&child_parts, false).is_err() {
                    continue;
                }
                if scanned_files >= MAX_SEARCH_FILES {
                    truncated = true;
                    break 'walk;
                }
                scanned_files += 1;
                if u64::try_from(st.st_size).unwrap_or(u64::MAX) > MAX_SEARCH_FILE_BYTES {
                    continue;
                }
                let Ok(fd) = openat_file_read(dir_fd.as_fd(), &c_name) else { continue };
                let Ok(opened_st) = fstat_fd(fd.as_fd()) else { continue };
                if (opened_st.st_mode & libc::S_IFMT) != libc::S_IFREG {
                    continue;
                }
                let mut file = File::from(fd);
                let mut bytes = Vec::new();
                if file.read_to_end(&mut bytes).is_err() || bytes.contains(&0) {
                    continue;
                }
                let Ok(text) = std::str::from_utf8(&bytes) else { continue };
                let rel_str = child_parts.join("/");
                for (idx, line) in text.lines().enumerate() {
                    if !line.contains(query) {
                        continue;
                    }
                    let cut = floor_char_boundary(line, MAX_SEARCH_LINE_BYTES);
                    let line_text = line[..cut].to_owned();
                    let approx = rel_str.len() + line_text.len() + 48;
                    if matches.len() >= max_results || payload_bytes.saturating_add(approx) > MAX_WORKSPACE_PAYLOAD {
                        truncated = true;
                        break 'walk;
                    }
                    payload_bytes = payload_bytes.saturating_add(approx);
                    matches.push(WorkspaceSearchMatch { rel_path: rel_str.clone(), line_number: idx + 1, line_text });
                }
            }
        }

        Ok(WorkspacePayload::SearchFiles { matches, scanned_files, truncated, timed_out })
    }

    fn write_temp_and_rename(
        parent_fd: BorrowedFd<'_>,
        c_leaf: &CStr,
        bytes: &[u8],
        mode: libc::mode_t,
        cancelled: &AtomicBool,
    ) -> Result<(), (WorkspaceErrorCode, String)> {
        let tmp_name = format!(".codync-tmp-{}", uuid::Uuid::new_v4());
        let c_tmp = to_cstr(&tmp_name)?;
        let tmp_fd = openat_temp_write(parent_fd, &c_tmp, mode).map_err(|e| map_io_err("create temp file", &e))?;
        let mut tmp_file = File::from(tmp_fd);
        let cleanup_tmp = || {
            // SAFETY: `parent_fd` is a valid open directory FD and `c_tmp` is our temporary entry name.
            unsafe {
                libc::unlinkat(parent_fd.as_raw_fd(), c_tmp.as_ptr(), 0);
            }
        };
        if let Err(e) = tmp_file.write_all(bytes).and_then(|()| tmp_file.sync_all()) {
            drop(tmp_file);
            cleanup_tmp();
            return Err(map_io_err("write temp file", &e));
        }
        drop(tmp_file);

        if let Err(err) = check_cancelled(cancelled) {
            cleanup_tmp();
            return Err(err);
        }
        match fstatat_nofollow(parent_fd, c_leaf) {
            Ok(st) => {
                let fmt = st.st_mode & libc::S_IFMT;
                if fmt == libc::S_IFLNK || fmt == libc::S_IFDIR || fmt != libc::S_IFREG {
                    cleanup_tmp();
                    return Err((WorkspaceErrorCode::NotRegularFile, "target changed to non-regular file".into()));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                cleanup_tmp();
                return Err(map_io_err("re-stat target", &e));
            }
        }
        // SAFETY: `parent_fd` is locked and both `c_tmp` and `c_leaf` are NUL-terminated filenames in `parent_fd`.
        let rc =
            unsafe { libc::renameat(parent_fd.as_raw_fd(), c_tmp.as_ptr(), parent_fd.as_raw_fd(), c_leaf.as_ptr()) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            cleanup_tmp();
            return Err(map_io_err("rename temp file", &err));
        }
        // SAFETY: best-effort directory fsync on a valid open directory FD.
        unsafe {
            libc::fsync(parent_fd.as_raw_fd());
        }
        Ok(())
    }

    fn op_write_file(
        canon_root: &Path,
        rel_path: &str,
        content: &str,
        expected_sha256: Option<&str>,
        create_parents: bool,
        cancelled: &AtomicBool,
    ) -> Result<WorkspacePayload, (WorkspaceErrorCode, String)> {
        if content.len() > MAX_WORKSPACE_PAYLOAD {
            return Err((
                WorkspaceErrorCode::PayloadTooLarge,
                format!("content exceeds {MAX_WORKSPACE_PAYLOAD} bytes"),
            ));
        }
        if content.as_bytes().contains(&0) {
            return Err((WorkspaceErrorCode::BinaryFile, "binary NUL bytes are not allowed in write_file".into()));
        }
        let rel_parts = parse_safe_relative_path(rel_path, false, true)?;
        let (parents, leaf) = (&rel_parts[..rel_parts.len() - 1], &rel_parts[rel_parts.len() - 1]);
        let parent_fd = traverse_dirs(canon_root, parents, create_parents, cancelled)?;
        let _lock = lock_dir(parent_fd.as_fd()).map_err(|e| map_io_err("lock parent dir", &e))?;
        let c_leaf = to_cstr(leaf)?;
        let mut mode: libc::mode_t = 0o644;
        match fstatat_nofollow(parent_fd.as_fd(), &c_leaf) {
            Ok(st) => {
                let fmt = st.st_mode & libc::S_IFMT;
                if fmt == libc::S_IFLNK {
                    return Err((WorkspaceErrorCode::NotRegularFile, "cannot write through symlink".into()));
                }
                if fmt == libc::S_IFDIR {
                    return Err((WorkspaceErrorCode::IsDirectory, "cannot overwrite directory with file".into()));
                }
                if fmt != libc::S_IFREG {
                    return Err((WorkspaceErrorCode::NotRegularFile, "target is not a regular file".into()));
                }
                mode = st.st_mode & 0o777;
                if let Some(expected) = expected_sha256 {
                    let file = open_verified_regular_file(parent_fd.as_fd(), &c_leaf)?;
                    let (_, actual) = read_validated_utf8_from_file(file, cancelled)?;
                    if actual != expected {
                        return Err((
                            WorkspaceErrorCode::Conflict,
                            format!("sha256 mismatch: expected {expected}, found {actual}"),
                        ));
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if expected_sha256.is_some() {
                    return Err((WorkspaceErrorCode::Conflict, "expected existing file for expected_sha256".into()));
                }
            }
            Err(e) => return Err(map_io_err("stat target", &e)),
        }

        write_temp_and_rename(parent_fd.as_fd(), &c_leaf, content.as_bytes(), mode, cancelled)?;
        let sha256 = hex_digest(&Sha256::digest(content.as_bytes()));
        Ok(WorkspacePayload::WriteFile { bytes_written: content.len(), sha256 })
    }

    fn op_edit_file(
        canon_root: &Path,
        rel_path: &str,
        old_text: &str,
        new_text: &str,
        expected_sha256: Option<&str>,
        replace_all: bool,
        cancelled: &AtomicBool,
    ) -> Result<WorkspacePayload, (WorkspaceErrorCode, String)> {
        validate_edit_inputs(old_text, new_text)?;
        let rel_parts = parse_safe_relative_path(rel_path, false, true)?;
        let (parents, leaf) = (&rel_parts[..rel_parts.len() - 1], &rel_parts[rel_parts.len() - 1]);
        let parent_fd = traverse_dirs(canon_root, parents, false, cancelled)?;
        let _lock = lock_dir(parent_fd.as_fd()).map_err(|e| map_io_err("lock parent dir", &e))?;
        let c_leaf = to_cstr(leaf)?;
        let st = fstatat_nofollow(parent_fd.as_fd(), &c_leaf).map_err(|e| map_io_err("stat target", &e))?;
        let fmt = st.st_mode & libc::S_IFMT;
        if fmt == libc::S_IFLNK {
            return Err((WorkspaceErrorCode::NotRegularFile, "cannot edit symlink".into()));
        }
        if fmt == libc::S_IFDIR {
            return Err((WorkspaceErrorCode::IsDirectory, "cannot edit directory".into()));
        }
        if fmt != libc::S_IFREG {
            return Err((WorkspaceErrorCode::NotRegularFile, "target is not a regular file".into()));
        }
        let mode = st.st_mode & 0o777;
        let file = open_verified_regular_file(parent_fd.as_fd(), &c_leaf)?;
        let (current, actual_sha) = read_validated_utf8_from_file(file, cancelled)?;
        let (updated, replacements) =
            apply_edit(&current, &actual_sha, old_text, new_text, expected_sha256, replace_all)?;
        write_temp_and_rename(parent_fd.as_fd(), &c_leaf, updated.as_bytes(), mode, cancelled)?;
        let sha256 = hex_digest(&Sha256::digest(updated.as_bytes()));
        Ok(WorkspacePayload::EditFile { replacements, bytes_written: updated.len(), sha256 })
    }

    fn op_delete_file(
        canon_root: &Path,
        rel_path: &str,
        cancelled: &AtomicBool,
    ) -> Result<WorkspacePayload, (WorkspaceErrorCode, String)> {
        let rel_parts = parse_safe_relative_path(rel_path, false, true)?;
        let (parents, leaf) = (&rel_parts[..rel_parts.len() - 1], &rel_parts[rel_parts.len() - 1]);
        let parent_fd = traverse_dirs(canon_root, parents, false, cancelled)?;
        let _lock = lock_dir(parent_fd.as_fd()).map_err(|e| map_io_err("lock parent dir", &e))?;
        let c_leaf = to_cstr(leaf)?;
        let st = fstatat_nofollow(parent_fd.as_fd(), &c_leaf).map_err(|e| map_io_err("stat file", &e))?;
        let fmt = st.st_mode & libc::S_IFMT;
        if fmt == libc::S_IFLNK {
            return Err((WorkspaceErrorCode::NotRegularFile, "cannot delete symlink".into()));
        }
        if fmt == libc::S_IFDIR {
            return Err((WorkspaceErrorCode::IsDirectory, "cannot delete directory".into()));
        }
        if fmt != libc::S_IFREG {
            return Err((WorkspaceErrorCode::NotRegularFile, "target is not a regular file".into()));
        }
        check_cancelled(cancelled)?;
        // SAFETY: `parent_fd` is a valid open directory FD and `c_leaf` is a NUL-terminated entry name.
        let rc = unsafe { libc::unlinkat(parent_fd.as_raw_fd(), c_leaf.as_ptr(), 0) };
        if rc != 0 {
            return Err(map_io_err("delete file", &std::io::Error::last_os_error()));
        }
        Ok(WorkspacePayload::DeleteFile { deleted: true })
    }

    fn op_mkdir(
        canon_root: &Path,
        rel_path: &str,
        create_parents: bool,
        cancelled: &AtomicBool,
    ) -> Result<WorkspacePayload, (WorkspaceErrorCode, String)> {
        let rel_parts = parse_safe_relative_path(rel_path, false, true)?;
        let (parents, leaf) = (&rel_parts[..rel_parts.len() - 1], &rel_parts[rel_parts.len() - 1]);
        let parent_fd = traverse_dirs(canon_root, parents, create_parents, cancelled)?;
        let _lock = lock_dir(parent_fd.as_fd()).map_err(|e| map_io_err("lock parent dir", &e))?;
        let c_leaf = to_cstr(leaf)?;
        check_cancelled(cancelled)?;
        // SAFETY: `parent_fd` is a valid open directory FD and `c_leaf` is NUL-terminated.
        let rc = unsafe { libc::mkdirat(parent_fd.as_raw_fd(), c_leaf.as_ptr(), 0o755) };
        if rc == 0 {
            let _created_dir = openat_dir(parent_fd.as_fd(), &c_leaf).map_err(|e| map_dir_open_err(leaf, &e))?;
            return Ok(WorkspacePayload::Mkdir { created: true });
        }
        let mk_err = std::io::Error::last_os_error();
        if mk_err.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(map_io_err("mkdir", &mk_err));
        }
        let st = fstatat_nofollow(parent_fd.as_fd(), &c_leaf).map_err(|e| map_io_err("stat mkdir target", &e))?;
        let fmt = st.st_mode & libc::S_IFMT;
        if fmt == libc::S_IFLNK {
            return Err((WorkspaceErrorCode::NotRegularFile, "symlink already exists at target".into()));
        }
        if fmt == libc::S_IFDIR {
            return Ok(WorkspacePayload::Mkdir { created: false });
        }
        Err((WorkspaceErrorCode::InvalidPath, "non-directory already exists at target".into()))
    }
}

#[cfg(not(unix))]
mod fallback_ops {
    use super::*;

    pub(super) fn execute_op(
        canon_root: &Path,
        op: &WorkspaceRequest,
        cancelled: &AtomicBool,
    ) -> std::result::Result<WorkspacePayload, (WorkspaceErrorCode, String)> {
        match op {
            WorkspaceRequest::ListDir { rel_path, cursor, limit } => {
                op_list_dir(canon_root, rel_path, cursor.as_deref(), *limit, cancelled)
            }
            WorkspaceRequest::ReadFile { rel_path, offset_bytes, max_bytes, start_line, line_count } => {
                op_read_file(canon_root, rel_path, *offset_bytes, *max_bytes, *start_line, *line_count, cancelled)
            }
            WorkspaceRequest::SearchFiles { rel_path, query, max_results, include_ignored } => op_search_files(
                canon_root,
                rel_path.as_deref().unwrap_or(""),
                query,
                *max_results,
                *include_ignored,
                cancelled,
            ),
            WorkspaceRequest::WriteFile { rel_path, content, expected_sha256, create_parents } => op_write_file(
                canon_root,
                rel_path,
                content,
                expected_sha256.as_deref(),
                create_parents.unwrap_or(false),
                cancelled,
            ),
            WorkspaceRequest::EditFile { rel_path, old_text, new_text, expected_sha256, replace_all } => op_edit_file(
                canon_root,
                rel_path,
                old_text,
                new_text,
                expected_sha256.as_deref(),
                replace_all.unwrap_or(false),
                cancelled,
            ),
            WorkspaceRequest::DeleteFile { rel_path } => op_delete_file(canon_root, rel_path, cancelled),
            WorkspaceRequest::Mkdir { rel_path, create_parents } => {
                op_mkdir(canon_root, rel_path, create_parents.unwrap_or(false), cancelled)
            }
        }
    }

    fn read_validated_utf8_file(
        path: &Path,
        cancelled: &AtomicBool,
    ) -> std::result::Result<(String, String), (WorkspaceErrorCode, String)> {
        let meta = fs::symlink_metadata(path).map_err(|e| map_io_err("stat file", &e))?;
        if meta.file_type().is_symlink() {
            return Err((WorkspaceErrorCode::NotRegularFile, "symlinks cannot be read directly".into()));
        }
        if meta.is_dir() {
            return Err((WorkspaceErrorCode::IsDirectory, "path is a directory".into()));
        }
        if !meta.is_file() {
            return Err((WorkspaceErrorCode::NotRegularFile, "path is not a regular file".into()));
        }
        let file = OpenOptions::new().read(true).open(path).map_err(|e| map_io_err("open file", &e))?;
        read_validated_utf8_from_file(file, cancelled)
    }

    fn op_list_dir(
        canon_root: &Path,
        rel_path: &str,
        cursor: Option<&str>,
        limit: Option<usize>,
        cancelled: &AtomicBool,
    ) -> std::result::Result<WorkspacePayload, (WorkspaceErrorCode, String)> {
        let (_, canon_dir) = resolve_existing_path(canon_root, rel_path, true, false)?;
        let meta = fs::metadata(&canon_dir).map_err(|e| map_io_err("stat dir", &e))?;
        if !meta.is_dir() {
            return Err((WorkspaceErrorCode::InvalidPath, "target is not a directory".into()));
        }
        let mut entries = Vec::new();
        let rd = fs::read_dir(&canon_dir).map_err(|e| map_io_err("read_dir", &e))?;
        for item in rd {
            check_cancelled(cancelled)?;
            let item = item.map_err(|e| map_io_err("read_dir entry", &e))?;
            let name = item.file_name().to_string_lossy().into_owned();
            let ft = item.file_type().map_err(|e| map_io_err("entry type", &e))?;
            let kind = if ft.is_symlink() {
                WorkspaceEntryKind::Symlink
            } else if ft.is_dir() {
                WorkspaceEntryKind::Dir
            } else {
                WorkspaceEntryKind::File
            };
            let size_bytes = if ft.is_file() { fs::symlink_metadata(item.path()).map_or(0, |m| m.len()) } else { 0 };
            entries.push(WorkspaceDirEntry { name, kind, size_bytes });
        }
        Ok(paginate_list_entries(entries, cursor, limit))
    }

    fn op_read_file(
        canon_root: &Path,
        rel_path: &str,
        offset_bytes: Option<u64>,
        max_bytes: Option<usize>,
        start_line: Option<usize>,
        line_count: Option<usize>,
        cancelled: &AtomicBool,
    ) -> std::result::Result<WorkspacePayload, (WorkspaceErrorCode, String)> {
        let (_, canon_target) = resolve_existing_path(canon_root, rel_path, false, false)?;
        let (text, sha256) = read_validated_utf8_file(&canon_target, cancelled)?;
        Ok(slice_read_file_text(&text, sha256, offset_bytes, max_bytes, start_line, line_count))
    }

    fn op_search_files(
        canon_root: &Path,
        rel_path: &str,
        query: &str,
        max_results: Option<usize>,
        include_ignored: Option<bool>,
        cancelled: &AtomicBool,
    ) -> std::result::Result<WorkspacePayload, (WorkspaceErrorCode, String)> {
        if query.is_empty() {
            return Err((WorkspaceErrorCode::InvalidRequest, "search query must not be empty".into()));
        }
        let (_, start_dir) = resolve_existing_path(canon_root, rel_path, true, false)?;
        let meta = fs::metadata(&start_dir).map_err(|e| map_io_err("stat search root", &e))?;
        if !meta.is_dir() {
            return Err((WorkspaceErrorCode::InvalidPath, "search root must be a directory".into()));
        }
        let max_results = max_results.unwrap_or(DEFAULT_SEARCH_RESULTS).clamp(1, MAX_SEARCH_RESULTS);
        let include_ignored = include_ignored.unwrap_or(false);
        let deadline = Instant::now() + SEARCH_TIMEOUT;
        let mut stack = vec![start_dir];
        let mut matches = Vec::new();
        let mut scanned_files = 0usize;
        let mut truncated = false;
        let mut timed_out = false;
        let mut payload_bytes = 0usize;

        'walk: while let Some(dir) = stack.pop() {
            check_cancelled(cancelled)?;
            if Instant::now() >= deadline {
                timed_out = true;
                truncated = true;
                break;
            }
            let Ok(rd) = fs::read_dir(&dir) else { continue };
            let mut children: Vec<_> = rd.filter_map(Result::ok).collect();
            children.sort_by_key(fs::DirEntry::file_name);
            for child in children {
                check_cancelled(cancelled)?;
                if Instant::now() >= deadline {
                    timed_out = true;
                    truncated = true;
                    break 'walk;
                }
                let Ok(ft) = child.file_type() else { continue };
                if ft.is_symlink() {
                    continue;
                }
                let path = child.path();
                let Ok(rel) = path.strip_prefix(canon_root) else { continue };
                let parts: Vec<String> =
                    rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
                let name_lower = child.file_name().to_string_lossy().to_ascii_lowercase();
                if ft.is_dir() {
                    if matches!(name_lower.as_str(), ".git" | ".ssh" | ".codync") {
                        continue;
                    }
                    if !include_ignored
                        && matches!(name_lower.as_str(), "node_modules" | "target" | "dist" | "build" | ".next")
                    {
                        continue;
                    }
                    stack.push(path);
                    continue;
                }
                if !ft.is_file() || check_sensitive_parts(&parts, false).is_err() {
                    continue;
                }
                if scanned_files >= MAX_SEARCH_FILES {
                    truncated = true;
                    break 'walk;
                }
                scanned_files += 1;
                let Ok(m) = fs::symlink_metadata(&path) else { continue };
                if m.len() > MAX_SEARCH_FILE_BYTES {
                    continue;
                }
                let Ok(mut file) = OpenOptions::new().read(true).open(&path) else { continue };
                let mut bytes = Vec::new();
                if file.read_to_end(&mut bytes).is_err() || bytes.contains(&0) {
                    continue;
                }
                let Ok(text) = std::str::from_utf8(&bytes) else { continue };
                let rel_str = parts.join("/");
                for (idx, line) in text.lines().enumerate() {
                    if !line.contains(query) {
                        continue;
                    }
                    let cut = floor_char_boundary(line, MAX_SEARCH_LINE_BYTES);
                    let line_text = line[..cut].to_owned();
                    let approx = rel_str.len() + line_text.len() + 48;
                    if matches.len() >= max_results || payload_bytes.saturating_add(approx) > MAX_WORKSPACE_PAYLOAD {
                        truncated = true;
                        break 'walk;
                    }
                    payload_bytes = payload_bytes.saturating_add(approx);
                    matches.push(WorkspaceSearchMatch { rel_path: rel_str.clone(), line_number: idx + 1, line_text });
                }
            }
        }
        Ok(WorkspacePayload::SearchFiles { matches, scanned_files, truncated, timed_out })
    }

    fn op_write_file(
        canon_root: &Path,
        rel_path: &str,
        content: &str,
        expected_sha256: Option<&str>,
        create_parents: bool,
        cancelled: &AtomicBool,
    ) -> std::result::Result<WorkspacePayload, (WorkspaceErrorCode, String)> {
        if content.len() > MAX_WORKSPACE_PAYLOAD {
            return Err((
                WorkspaceErrorCode::PayloadTooLarge,
                format!("content exceeds {MAX_WORKSPACE_PAYLOAD} bytes"),
            ));
        }
        if content.as_bytes().contains(&0) {
            return Err((WorkspaceErrorCode::BinaryFile, "binary NUL bytes are not allowed in write_file".into()));
        }
        let rel_parts = parse_safe_relative_path(rel_path, false, true)?;
        let parent = ensure_safe_ancestors(canon_root, &rel_parts, create_parents, true)?;
        let canon_parent = fs::canonicalize(&parent).map_err(|e| map_io_err("canonicalize parent", &e))?;
        if !canon_parent.starts_with(canon_root) {
            return Err((WorkspaceErrorCode::PathEscape, "parent path escapes workspace".into()));
        }
        let file_name =
            rel_parts.last().ok_or_else(|| (WorkspaceErrorCode::InvalidPath, "missing file name".into()))?;
        let target = canon_parent.join(file_name);
        match fs::symlink_metadata(&target) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err((WorkspaceErrorCode::NotRegularFile, "cannot write through symlink".into()));
                }
                if meta.is_dir() {
                    return Err((WorkspaceErrorCode::IsDirectory, "cannot overwrite directory with file".into()));
                }
                if !meta.is_file() {
                    return Err((WorkspaceErrorCode::NotRegularFile, "target is not a regular file".into()));
                }
                if let Some(expected) = expected_sha256 {
                    let (_, actual) = read_validated_utf8_file(&target, cancelled)?;
                    if actual != expected {
                        return Err((
                            WorkspaceErrorCode::Conflict,
                            format!("sha256 mismatch: expected {expected}, found {actual}"),
                        ));
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if expected_sha256.is_some() {
                    return Err((WorkspaceErrorCode::Conflict, "expected existing file for expected_sha256".into()));
                }
            }
            Err(e) => return Err(map_io_err("stat target", &e)),
        }
        check_cancelled(cancelled)?;
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&target)
            .map_err(|e| map_io_err("open for write", &e))?;
        file.write_all(content.as_bytes()).map_err(|e| map_io_err("write file", &e))?;
        file.sync_all().map_err(|e| map_io_err("sync file", &e))?;
        let sha256 = hex_digest(&Sha256::digest(content.as_bytes()));
        Ok(WorkspacePayload::WriteFile { bytes_written: content.len(), sha256 })
    }

    fn op_edit_file(
        canon_root: &Path,
        rel_path: &str,
        old_text: &str,
        new_text: &str,
        expected_sha256: Option<&str>,
        replace_all: bool,
        cancelled: &AtomicBool,
    ) -> std::result::Result<WorkspacePayload, (WorkspaceErrorCode, String)> {
        validate_edit_inputs(old_text, new_text)?;
        let (_, canon_target) = resolve_existing_path(canon_root, rel_path, false, true)?;
        let (current, actual_sha) = read_validated_utf8_file(&canon_target, cancelled)?;
        let (updated, replacements) =
            apply_edit(&current, &actual_sha, old_text, new_text, expected_sha256, replace_all)?;
        check_cancelled(cancelled)?;
        let mut file = OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&canon_target)
            .map_err(|e| map_io_err("open for edit", &e))?;
        file.write_all(updated.as_bytes()).map_err(|e| map_io_err("write edited file", &e))?;
        file.sync_all().map_err(|e| map_io_err("sync edited file", &e))?;
        let sha256 = hex_digest(&Sha256::digest(updated.as_bytes()));
        Ok(WorkspacePayload::EditFile { replacements, bytes_written: updated.len(), sha256 })
    }

    fn op_delete_file(
        canon_root: &Path,
        rel_path: &str,
        cancelled: &AtomicBool,
    ) -> std::result::Result<WorkspacePayload, (WorkspaceErrorCode, String)> {
        let (resolved, _) = resolve_existing_path(canon_root, rel_path, false, true)?;
        let meta = fs::symlink_metadata(&resolved.joined).map_err(|e| map_io_err("stat file", &e))?;
        if meta.file_type().is_symlink() {
            return Err((WorkspaceErrorCode::NotRegularFile, "cannot delete symlink".into()));
        }
        if meta.is_dir() {
            return Err((WorkspaceErrorCode::IsDirectory, "cannot delete directory".into()));
        }
        if !meta.is_file() {
            return Err((WorkspaceErrorCode::NotRegularFile, "target is not a regular file".into()));
        }
        check_cancelled(cancelled)?;
        fs::remove_file(&resolved.joined).map_err(|e| map_io_err("delete file", &e))?;
        Ok(WorkspacePayload::DeleteFile { deleted: true })
    }

    fn op_mkdir(
        canon_root: &Path,
        rel_path: &str,
        create_parents: bool,
        cancelled: &AtomicBool,
    ) -> std::result::Result<WorkspacePayload, (WorkspaceErrorCode, String)> {
        let rel_parts = parse_safe_relative_path(rel_path, false, true)?;
        let parent = ensure_safe_ancestors(canon_root, &rel_parts, create_parents, true)?;
        let canon_parent = fs::canonicalize(&parent).map_err(|e| map_io_err("canonicalize parent", &e))?;
        if !canon_parent.starts_with(canon_root) {
            return Err((WorkspaceErrorCode::PathEscape, "parent path escapes workspace".into()));
        }
        let dir_name =
            rel_parts.last().ok_or_else(|| (WorkspaceErrorCode::InvalidPath, "missing directory name".into()))?;
        let target = canon_parent.join(dir_name);
        match fs::symlink_metadata(&target) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err((WorkspaceErrorCode::NotRegularFile, "symlink already exists at target".into()));
                }
                if meta.is_dir() {
                    return Ok(WorkspacePayload::Mkdir { created: false });
                }
                return Err((WorkspaceErrorCode::InvalidPath, "non-directory already exists at target".into()));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(map_io_err("stat mkdir target", &e)),
        }
        check_cancelled(cancelled)?;
        fs::create_dir(&target).map_err(|e| map_io_err("mkdir", &e))?;
        Ok(WorkspacePayload::Mkdir { created: true })
    }
}

pub fn mcp_tools(access: RemoteWorkspaceAccess) -> Vec<Value> {
    if !access.is_enabled() {
        return Vec::new();
    }
    let mut tools = vec![
        json!({
            "name": "remote_list_dir",
            "description": "List files and directories inside the bound remote group workspace.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "rel_path": {"type": "string", "description": "Workspace-relative directory path (empty or '.' for root)."},
                    "cursor": {"type": "string", "description": "Optional pagination cursor from the previous page."},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 500}
                }
            }
        }),
        json!({
            "name": "remote_read_file",
            "description": "Read a UTF-8 text file inside the bound remote group workspace.",
            "inputSchema": {
                "type": "object",
                "required": ["rel_path"],
                "properties": {
                    "rel_path": {"type": "string", "description": "Workspace-relative file path."},
                    "offset_bytes": {"type": "integer", "minimum": 0},
                    "max_bytes": {"type": "integer", "minimum": 1, "maximum": MAX_WORKSPACE_PAYLOAD},
                    "start_line": {"type": "integer", "minimum": 1},
                    "line_count": {"type": "integer", "minimum": 1}
                }
            }
        }),
        json!({
            "name": "remote_search_files",
            "description": "Search UTF-8 text files inside the bound remote group workspace for a literal query string.",
            "inputSchema": {
                "type": "object",
                "required": ["query"],
                "properties": {
                    "query": {"type": "string", "description": "Literal text substring to search for."},
                    "rel_path": {"type": "string", "description": "Optional subdirectory to restrict search."},
                    "max_results": {"type": "integer", "minimum": 1, "maximum": 500},
                    "include_ignored": {"type": "boolean"}
                }
            }
        }),
    ];
    if access.allows_write() {
        tools.extend([
            json!({
                "name": "remote_write_file",
                "description": "Create or overwrite a UTF-8 file in the bound remote group workspace.",
                "inputSchema": {
                    "type": "object",
                    "required": ["rel_path", "content"],
                    "properties": {
                        "rel_path": {"type": "string"},
                        "content": {"type": "string"},
                        "expected_sha256": {"type": "string"},
                        "create_parents": {"type": "boolean"}
                    }
                }
            }),
            json!({
                "name": "remote_edit_file",
                "description": "Replace exact text inside an existing UTF-8 file in the bound remote group workspace.",
                "inputSchema": {
                    "type": "object",
                    "required": ["rel_path", "old_text", "new_text"],
                    "properties": {
                        "rel_path": {"type": "string"},
                        "old_text": {"type": "string"},
                        "new_text": {"type": "string"},
                        "expected_sha256": {"type": "string"},
                        "replace_all": {"type": "boolean"}
                    }
                }
            }),
            json!({
                "name": "remote_delete_file",
                "description": "Delete a regular file in the bound remote group workspace.",
                "inputSchema": {
                    "type": "object",
                    "required": ["rel_path"],
                    "properties": {
                        "rel_path": {"type": "string"}
                    }
                }
            }),
            json!({
                "name": "remote_mkdir",
                "description": "Create a directory in the bound remote group workspace.",
                "inputSchema": {
                    "type": "object",
                    "required": ["rel_path"],
                    "properties": {
                        "rel_path": {"type": "string"},
                        "create_parents": {"type": "boolean"}
                    }
                }
            }),
        ]);
    }
    tools
}

pub fn parse_tool_request(name: &str, args: &Value) -> Result<WorkspaceRequest> {
    if let Some(obj) = args.as_object() {
        for forbidden in ["host_computer", "hostComputer", "computer", "group_id", "groupId"] {
            if obj.contains_key(forbidden) {
                bail!("caller cannot specify {forbidden}: host binds the remote workspace scope");
            }
        }
    }
    let req = match name {
        "remote_list_dir" => WorkspaceRequest::ListDir {
            rel_path: args["rel_path"].as_str().unwrap_or_default().to_owned(),
            cursor: args["cursor"].as_str().map(str::to_owned),
            limit: args["limit"].as_u64().and_then(|n| usize::try_from(n).ok()),
        },
        "remote_read_file" => WorkspaceRequest::ReadFile {
            rel_path: req_str(args, "rel_path")?,
            offset_bytes: args["offset_bytes"].as_u64(),
            max_bytes: args["max_bytes"].as_u64().and_then(|n| usize::try_from(n).ok()),
            start_line: args["start_line"].as_u64().and_then(|n| usize::try_from(n).ok()),
            line_count: args["line_count"].as_u64().and_then(|n| usize::try_from(n).ok()),
        },
        "remote_search_files" => WorkspaceRequest::SearchFiles {
            rel_path: args["rel_path"].as_str().map(str::to_owned),
            query: req_str(args, "query")?,
            max_results: args["max_results"].as_u64().and_then(|n| usize::try_from(n).ok()),
            include_ignored: args["include_ignored"].as_bool(),
        },
        "remote_write_file" => WorkspaceRequest::WriteFile {
            rel_path: req_str(args, "rel_path")?,
            content: req_str(args, "content")?,
            expected_sha256: args["expected_sha256"].as_str().map(str::to_owned),
            create_parents: args["create_parents"].as_bool(),
        },
        "remote_edit_file" => WorkspaceRequest::EditFile {
            rel_path: req_str(args, "rel_path")?,
            old_text: req_str(args, "old_text")?,
            new_text: req_str(args, "new_text")?,
            expected_sha256: args["expected_sha256"].as_str().map(str::to_owned),
            replace_all: args["replace_all"].as_bool(),
        },
        "remote_delete_file" => WorkspaceRequest::DeleteFile { rel_path: req_str(args, "rel_path")? },
        "remote_mkdir" => WorkspaceRequest::Mkdir {
            rel_path: req_str(args, "rel_path")?,
            create_parents: args["create_parents"].as_bool(),
        },
        _ => bail!("unknown group workspace tool {name}"),
    };
    Ok(req)
}

fn req_str(args: &Value, key: &str) -> Result<String> {
    args[key].as_str().map(str::to_owned).ok_or_else(|| anyhow!("{key} is required"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::identity::Identity;
    use crate::store::{BotConfig, Store};

    fn test_workspace() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("codync-ws-proxy-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("create test workspace");
        dir
    }

    fn test_hub_with_group(ws: &Path, members: &[&str], access: RemoteWorkspaceAccess) -> Arc<Hub> {
        let home = std::env::temp_dir().join(format!("codync-ws-proxy-hub-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&home).expect("create hub home");
        let store = Store::open(Path::new(":memory:")).expect("open store");
        let group: BotConfig = serde_json::from_value(json!({
            "id": "grp-1",
            "name": "Team",
            "kind": "group",
            "members": members,
            "projects": [ws.to_string_lossy()],
            "remoteWorkspaceAccess": access,
        }))
        .expect("group config");
        store.save_bot(&group).expect("save group");
        let hub = Hub::new(store, "test".into(), Identity::load_or_create(&home).expect("id"), "tok".into(), 0);
        let _ = fs::remove_dir_all(home);
        hub
    }

    fn ctx_for(peer_name: &str, caller_agent: &str, group_id: &str, op: WorkspaceRequest) -> WorkspaceRequestContext {
        WorkspaceRequestContext {
            peer_id: codync_network::random_endpoint_id(),
            peer_name: peer_name.into(),
            caller_agent: caller_agent.into(),
            group_id: group_id.into(),
            op,
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    #[test]
    fn guard3_blocks_lexical_escape_symlinks_sensitive_files_and_git_writes() {
        let ws = test_workspace();
        let outside = test_workspace();
        fs::write(outside.join("secret.txt"), "top-secret").expect("write outside");
        fs::create_dir_all(ws.join(".git/hooks")).expect("create .git/hooks");
        fs::write(ws.join(".git/config"), "[core]\n").expect("write .git/config");
        fs::write(ws.join(".git/HEAD"), "ref: refs/heads/main\n").expect("write .git/HEAD");
        fs::write(ws.join(".env"), "API_KEY=secret\n").expect("write .env");
        fs::write(ws.join("cert.pem"), "PEM").expect("write cert.pem");
        fs::write(ws.join("safe.txt"), "hello world").expect("write safe.txt");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside.join("secret.txt"), ws.join("escape_link.txt")).expect("symlink");
            std::os::unix::fs::symlink(ws.join(".env"), ws.join("alias_env.txt")).expect("symlink .env");
        }

        let canon = validate_group_workspace_dir(&ws).expect("valid ws");

        assert!(matches!(
            execute_op(
                &canon,
                &WorkspaceRequest::ReadFile {
                    rel_path: "../outside.txt".into(),
                    offset_bytes: None,
                    max_bytes: None,
                    start_line: None,
                    line_count: None,
                }
            ),
            WorkspaceResponse::Err { code: WorkspaceErrorCode::PathEscape, .. }
        ));
        assert!(matches!(
            execute_op(
                &canon,
                &WorkspaceRequest::ReadFile {
                    rel_path: "/etc/passwd".into(),
                    offset_bytes: None,
                    max_bytes: None,
                    start_line: None,
                    line_count: None,
                }
            ),
            WorkspaceResponse::Err { code: WorkspaceErrorCode::PathEscape, .. }
        ));
        for sensitive in [".env", ".git/config", "cert.pem"] {
            assert!(matches!(
                execute_op(
                    &canon,
                    &WorkspaceRequest::ReadFile {
                        rel_path: sensitive.into(),
                        offset_bytes: None,
                        max_bytes: None,
                        start_line: None,
                        line_count: None,
                    }
                ),
                WorkspaceResponse::Err { code: WorkspaceErrorCode::SensitivePath, .. }
            ));
        }
        assert!(matches!(
            execute_op(
                &canon,
                &WorkspaceRequest::WriteFile {
                    rel_path: ".git/hooks/pre-commit".into(),
                    content: "#!/bin/sh\n".into(),
                    expected_sha256: None,
                    create_parents: Some(true),
                }
            ),
            WorkspaceResponse::Err { code: WorkspaceErrorCode::SensitivePath, .. }
        ));
        assert!(matches!(
            execute_op(
                &canon,
                &WorkspaceRequest::WriteFile {
                    rel_path: ".git/HEAD".into(),
                    content: "ref: refs/heads/pwn\n".into(),
                    expected_sha256: None,
                    create_parents: None,
                }
            ),
            WorkspaceResponse::Err { code: WorkspaceErrorCode::SensitivePath, .. }
        ));
        #[cfg(unix)]
        {
            assert!(matches!(
                execute_op(
                    &canon,
                    &WorkspaceRequest::ReadFile {
                        rel_path: "escape_link.txt".into(),
                        offset_bytes: None,
                        max_bytes: None,
                        start_line: None,
                        line_count: None,
                    }
                ),
                WorkspaceResponse::Err { code: WorkspaceErrorCode::PathEscape, .. }
            ));
            assert!(matches!(
                execute_op(
                    &canon,
                    &WorkspaceRequest::ReadFile {
                        rel_path: "alias_env.txt".into(),
                        offset_bytes: None,
                        max_bytes: None,
                        start_line: None,
                        line_count: None,
                    }
                ),
                WorkspaceResponse::Err { code: WorkspaceErrorCode::SensitivePath, .. }
            ));
            assert!(matches!(
                execute_op(&canon, &WorkspaceRequest::DeleteFile { rel_path: "escape_link.txt".into() }),
                WorkspaceResponse::Err {
                    code: WorkspaceErrorCode::PathEscape | WorkspaceErrorCode::NotRegularFile,
                    ..
                }
            ));
        }

        let _ = fs::remove_dir_all(ws);
        let _ = fs::remove_dir_all(outside);
    }

    #[test]
    fn guard3_handles_binary_utf8_boundaries_sha256_conflicts_and_size_bounds() {
        let ws = test_workspace();
        fs::write(ws.join("bin.dat"), [0u8, 159, 146, 150]).expect("write bin");
        fs::write(ws.join("emoji.txt"), "😀hello").expect("write emoji");
        let canon = validate_group_workspace_dir(&ws).expect("valid ws");

        assert!(matches!(
            execute_op(
                &canon,
                &WorkspaceRequest::ReadFile {
                    rel_path: "bin.dat".into(),
                    offset_bytes: None,
                    max_bytes: None,
                    start_line: None,
                    line_count: None,
                }
            ),
            WorkspaceResponse::Err { code: WorkspaceErrorCode::BinaryFile, .. }
        ));

        // Offset inside multi-byte UTF-8 char aligns cleanly without panicking.
        let resp = execute_op(
            &canon,
            &WorkspaceRequest::ReadFile {
                rel_path: "emoji.txt".into(),
                offset_bytes: Some(1),
                max_bytes: Some(3),
                start_line: None,
                line_count: None,
            },
        );
        let WorkspaceResponse::Ok(WorkspacePayload::ReadFile { content, sha256, .. }) = resp else {
            panic!("expected ReadFile ok, got {resp:?}");
        };
        assert_eq!(content, "hel");

        // End offset inside multi-byte UTF-8 char floors cleanly without splitting.
        let resp_floor = execute_op(
            &canon,
            &WorkspaceRequest::ReadFile {
                rel_path: "emoji.txt".into(),
                offset_bytes: Some(0),
                max_bytes: Some(2),
                start_line: None,
                line_count: None,
            },
        );
        assert!(matches!(
            resp_floor,
            WorkspaceResponse::Ok(WorkspacePayload::ReadFile { ref content, .. }) if content.is_empty()
        ));

        // Conflict on wrong sha256, success on right sha256.
        let conflict = execute_op(
            &canon,
            &WorkspaceRequest::EditFile {
                rel_path: "emoji.txt".into(),
                old_text: "hello".into(),
                new_text: "world".into(),
                expected_sha256: Some("0000".into()),
                replace_all: None,
            },
        );
        assert!(matches!(conflict, WorkspaceResponse::Err { code: WorkspaceErrorCode::Conflict, .. }));

        let edited = execute_op(
            &canon,
            &WorkspaceRequest::EditFile {
                rel_path: "emoji.txt".into(),
                old_text: "hello".into(),
                new_text: "world".into(),
                expected_sha256: Some(sha256),
                replace_all: None,
            },
        );
        assert!(matches!(edited, WorkspaceResponse::Ok(WorkspacePayload::EditFile { replacements: 1, .. })));

        let too_big = execute_op(
            &canon,
            &WorkspaceRequest::WriteFile {
                rel_path: "big.txt".into(),
                content: "a".repeat(MAX_WORKSPACE_PAYLOAD + 1),
                expected_sha256: None,
                create_parents: None,
            },
        );
        assert!(matches!(too_big, WorkspaceResponse::Err { code: WorkspaceErrorCode::PayloadTooLarge, .. }));

        let _ = fs::remove_dir_all(ws);
    }

    #[test]
    fn guard2_enforces_exact_remote_member_and_access_tiers_and_never_logs_plaintext() {
        let ws = test_workspace();
        fs::write(ws.join("notes.txt"), "top-secret-file-body").expect("write notes");
        let hub = test_hub_with_group(&ws, &["coder", "coder@laptop"], RemoteWorkspaceAccess::ReadOnly);

        // Bare local name "coder" from a remote peer whose address isn't "coder@otherpc" must be denied!
        let ctx_other = ctx_for(
            "otherpc",
            "coder",
            "grp-1",
            WorkspaceRequest::ListDir { rel_path: String::new(), cursor: None, limit: None },
        );
        let denied = handle_sync(&hub, "work", &ctx_other);
        assert!(matches!(denied, WorkspaceResponse::Err { code: WorkspaceErrorCode::NotGroupMember, .. }));

        // Authorized remote member in ReadOnly can read, cannot write.
        let ctx_ok_read = WorkspaceRequestContext {
            peer_id: ctx_other.peer_id,
            peer_name: "laptop".into(),
            caller_agent: "coder".into(),
            group_id: "grp-1".into(),
            op: WorkspaceRequest::ReadFile {
                rel_path: "notes.txt".into(),
                offset_bytes: None,
                max_bytes: None,
                start_line: None,
                line_count: None,
            },
            cancelled: Arc::new(AtomicBool::new(false)),
        };
        assert!(matches!(handle_sync(&hub, "work", &ctx_ok_read), WorkspaceResponse::Ok(_)));

        let ctx_ro_write = WorkspaceRequestContext {
            peer_id: ctx_other.peer_id,
            peer_name: "laptop".into(),
            caller_agent: "coder".into(),
            group_id: "grp-1".into(),
            op: WorkspaceRequest::WriteFile {
                rel_path: "notes.txt".into(),
                content: "DIFF_PLAINTEXT_SECRET".into(),
                expected_sha256: None,
                create_parents: None,
            },
            cancelled: Arc::new(AtomicBool::new(false)),
        };
        let ro_denied = handle_sync(&hub, "work", &ctx_ro_write);
        assert!(matches!(ro_denied, WorkspaceResponse::Err { code: WorkspaceErrorCode::AccessDenied, .. }));

        // Audit log recorded denials and never recorded plaintext.
        let audits = hub.workspace_audit_entries();
        assert_eq!(audits.len(), 2);
        let serialized = serde_json::to_string(&audits).expect("serialize audits");
        assert!(!serialized.contains("DIFF_PLAINTEXT_SECRET"));
        assert!(!serialized.contains("top-secret-file-body"));

        let _ = fs::remove_dir_all(ws);
    }

    #[test]
    fn validate_group_workspace_dir_rejects_system_and_home_roots() {
        assert!(validate_group_workspace_dir(Path::new("/")).is_err());
        assert!(validate_group_workspace_dir(Path::new("/etc")).is_err());
        assert!(validate_group_workspace_dir(Path::new("/tmp")).is_err());
        if let Some(home) = dirs::home_dir() {
            assert!(validate_group_workspace_dir(&home).is_err());
        }
        let ws = test_workspace();
        assert!(validate_group_workspace_dir(&ws).is_ok());
        let _ = fs::remove_dir_all(ws);
    }

    #[test]
    fn parse_tool_request_rejects_host_and_group_overrides() {
        let err = parse_tool_request(
            "remote_read_file",
            &json!({"rel_path": "a.txt", "host_computer": "other", "group_id": "g2"}),
        )
        .expect_err("must reject override");
        assert!(err.to_string().contains("host_computer"));
    }

    #[cfg(unix)]
    #[test]
    fn unix_dir_fd_blocks_intermediate_and_leaf_symlink_escapes_across_all_ops() {
        let ws = test_workspace();
        let outside = test_workspace();
        fs::write(outside.join("secret.txt"), "OUTSIDE_ORIG\n").expect("write outside");
        std::os::unix::fs::symlink(&outside, ws.join("symdir")).expect("symlink dir");
        std::os::unix::fs::symlink(outside.join("secret.txt"), ws.join("symfile.txt")).expect("symlink file");
        let canon = validate_group_workspace_dir(&ws).expect("valid ws");

        // WriteFile through intermediate symlink dir & leaf symlink must fail without touching outside.
        assert!(matches!(
            execute_op(
                &canon,
                &WorkspaceRequest::WriteFile {
                    rel_path: "symdir/pwn.txt".into(),
                    content: "PWNED".into(),
                    expected_sha256: None,
                    create_parents: Some(false),
                }
            ),
            WorkspaceResponse::Err { code: WorkspaceErrorCode::PathEscape, .. }
        ));
        assert!(!outside.join("pwn.txt").exists());
        assert!(matches!(
            execute_op(
                &canon,
                &WorkspaceRequest::WriteFile {
                    rel_path: "symfile.txt".into(),
                    content: "PWNED".into(),
                    expected_sha256: None,
                    create_parents: Some(false),
                }
            ),
            WorkspaceResponse::Err { code: WorkspaceErrorCode::NotRegularFile, .. }
        ));

        // EditFile through intermediate symlink dir & leaf symlink must fail without modifying outside.
        assert!(matches!(
            execute_op(
                &canon,
                &WorkspaceRequest::EditFile {
                    rel_path: "symdir/secret.txt".into(),
                    old_text: "OUTSIDE_ORIG".into(),
                    new_text: "PWNED".into(),
                    expected_sha256: None,
                    replace_all: None,
                }
            ),
            WorkspaceResponse::Err { code: WorkspaceErrorCode::PathEscape, .. }
        ));
        assert!(matches!(
            execute_op(
                &canon,
                &WorkspaceRequest::EditFile {
                    rel_path: "symfile.txt".into(),
                    old_text: "OUTSIDE_ORIG".into(),
                    new_text: "PWNED".into(),
                    expected_sha256: None,
                    replace_all: None,
                }
            ),
            WorkspaceResponse::Err { code: WorkspaceErrorCode::NotRegularFile, .. }
        ));
        assert_eq!(fs::read_to_string(outside.join("secret.txt")).unwrap(), "OUTSIDE_ORIG\n");

        // DeleteFile through intermediate symlink dir & leaf symlink must fail without deleting outside.
        assert!(matches!(
            execute_op(&canon, &WorkspaceRequest::DeleteFile { rel_path: "symdir/secret.txt".into() }),
            WorkspaceResponse::Err { code: WorkspaceErrorCode::PathEscape, .. }
        ));
        assert!(matches!(
            execute_op(&canon, &WorkspaceRequest::DeleteFile { rel_path: "symfile.txt".into() }),
            WorkspaceResponse::Err { code: WorkspaceErrorCode::NotRegularFile, .. }
        ));
        assert!(outside.join("secret.txt").exists());

        // SearchFiles targeting symdir fails with PathEscape, and root search skips symdir & symfile completely.
        assert!(matches!(
            execute_op(
                &canon,
                &WorkspaceRequest::SearchFiles {
                    rel_path: Some("symdir".into()),
                    query: "OUTSIDE_ORIG".into(),
                    max_results: None,
                    include_ignored: None,
                }
            ),
            WorkspaceResponse::Err { code: WorkspaceErrorCode::PathEscape, .. }
        ));
        let root_search = execute_op(
            &canon,
            &WorkspaceRequest::SearchFiles {
                rel_path: None,
                query: "OUTSIDE_ORIG".into(),
                max_results: None,
                include_ignored: None,
            },
        );
        assert!(
            matches!(root_search, WorkspaceResponse::Ok(WorkspacePayload::SearchFiles { ref matches, .. }) if matches.is_empty()),
            "root search must never follow symlinks: {root_search:?}"
        );

        // Mkdir through intermediate symlink dir & onto leaf symlink must fail without creating outside/newdir.
        assert!(matches!(
            execute_op(
                &canon,
                &WorkspaceRequest::Mkdir { rel_path: "symdir/newdir".into(), create_parents: Some(true) }
            ),
            WorkspaceResponse::Err { code: WorkspaceErrorCode::PathEscape, .. }
        ));
        assert!(!outside.join("newdir").exists());
        assert!(matches!(
            execute_op(
                &canon,
                &WorkspaceRequest::Mkdir { rel_path: "symfile.txt".into(), create_parents: Some(false) }
            ),
            WorkspaceResponse::Err { code: WorkspaceErrorCode::NotRegularFile, .. }
        ));

        let _ = fs::remove_dir_all(ws);
        let _ = fs::remove_dir_all(outside);
    }

    #[test]
    fn cancellation_token_aborts_ops_promptly_without_partial_writes() {
        let ws = test_workspace();
        fs::write(
            ws.join("a.txt"),
            "hello
",
        )
        .expect("write a");
        let canon = validate_group_workspace_dir(&ws).expect("valid ws");
        let cancelled = AtomicBool::new(true);
        let resp = execute_op_with_cancel(
            &canon,
            &WorkspaceRequest::WriteFile {
                rel_path: "b.txt".into(),
                content: "should-not-exist".into(),
                expected_sha256: None,
                create_parents: None,
            },
            &cancelled,
        );
        assert!(matches!(resp, WorkspaceResponse::Err { code: WorkspaceErrorCode::Timeout, .. }));
        assert!(!ws.join("b.txt").exists());
        let _ = fs::remove_dir_all(ws);
    }
}
