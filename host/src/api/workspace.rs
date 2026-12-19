//! Controlled workspace reads for the desktop preview workbench.

use crate::api::devices::Caller;
use crate::api::doc_revisions::{self, DocRevisionSummary};
use crate::api::docx_tools::{self, DocxParagraphPatch};
use crate::api::str_arg;
use crate::hub::Hub;
use crate::network::workspace_proxy::validate_group_workspace_dir;
use crate::plugins::bridge::{
    BridgeError, MAX_WORKSPACE_TEXT_BYTES, is_sensitive_name, parse_workspace_rel_parts,
    resolve_existing_workspace_path, resolve_write_workspace_target,
};
use anyhow::Result;
use axum::body::Body;
use axum::extract::{ConnectInfo, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use calamine::Reader as _;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use zip::ZipArchive;

pub(super) const MAX_PREVIEW_PDF_BYTES: usize = 16 * 1024 * 1024;
pub(super) const MAX_PREVIEW_XLSX_BYTES: usize = 16 * 1024 * 1024;
pub(super) const MAX_PREVIEW_DOCX_BYTES: usize = 16 * 1024 * 1024;
pub(super) const MAX_PREVIEW_RAW_BYTES: usize = 90 * 1024 * 1024;
const MAX_PREVIEW_FILES: usize = 200;
const MAX_ALL_WORKSPACE_FILES: usize = 500;
const MAX_WORKSPACE_WALK_ENTRIES: usize = 20_000;
const MAX_PREVIEW_UNCOMPRESSED_BYTES: u64 = 32 * 1024 * 1024;
const MAX_PREVIEW_SHEETS: usize = 32;
const MAX_PREVIEW_ROWS: usize = 500;
const MAX_PREVIEW_COLUMNS: usize = 64;
const MAX_PREVIEW_CELL_CHARS: usize = 2_000;

/// Guest-only preview methods. They read this computer's bound workspace and never enter the chat's
/// upload store, so a document cannot be opened by guessing another message's attachment id.
pub async fn call(hub: &Arc<Hub>, caller: &Caller, method: &str, body: &Value) -> Result<Option<Value>> {
    if !matches!(caller, Caller::Local) {
        return Ok(None);
    }
    match method {
        "previewFiles" => Ok(list_files(hub, body).map(Some)?),
        "previewRead" => Ok(read_preview(hub, body).map(Some)?),
        "previewRaw" => Ok(read_raw_preview(hub, body).map(Some)?),
        "previewWrite" => Ok(write_preview(hub, body).map(Some)?),
        "previewPatchDocx" => Ok(patch_docx(hub, body).map(Some)?),
        "previewRevisions" => Ok(revisions_list(hub, body).map(Some)?),
        "previewRevisionSave" => Ok(revision_save(hub, body).map(Some)?),
        "previewRevisionRestore" => Ok(revision_restore(hub, body).map(Some)?),
        "previewImportDocx" => Ok(import_docx(hub, body).map(Some)?),
        "previewRoles" => Ok(roles_list(hub, body).map(Some)?),
        "previewSetRole" => Ok(role_set(hub, body).map(Some)?),
        "previewTemplateInspect" => Ok(template_inspect(hub, body).map(Some)?),
        "previewTemplateFill" => Ok(template_fill(hub, body).map(Some)?),
        "previewLayoutCheck" => Ok(layout_check(hub, body).await.map(Some)?),
        "previewExportDocx" => Ok(export_docx(hub, body).map(Some)?),
        "previewExportPdf" => Ok(export_pdf(hub, body).await.map(Some)?),
        _ => Ok(None),
    }
}

pub(super) fn text_kind(name: &str) -> Option<&'static str> {
    let extension =
        Path::new(name).extension().and_then(|value| value.to_str()).unwrap_or_default().to_ascii_lowercase();
    if matches!(extension.as_str(), "md" | "markdown" | "txt") {
        Some("document")
    } else if matches!(extension.as_str(), "csv" | "tsv") {
        Some("sheet")
    } else if matches!(extension.as_str(), "html" | "htm") {
        Some("html")
    } else {
        None
    }
}

pub(super) fn is_html(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|extension| matches!(extension.to_ascii_lowercase().as_str(), "html" | "htm"))
}

pub(crate) fn image_mime(name: &str) -> Option<&'static str> {
    let extension = Path::new(name).extension().and_then(|value| value.to_str())?.to_ascii_lowercase();
    match extension.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "bmp" => Some("image/bmp"),
        "svg" => Some("image/svg+xml"),
        "heic" => Some("image/heic"),
        "tif" | "tiff" => Some("image/tiff"),
        _ => None,
    }
}

pub(super) fn preview_kind(name: &str) -> Option<&'static str> {
    let extension =
        Path::new(name).extension().and_then(|value| value.to_str()).unwrap_or_default().to_ascii_lowercase();
    if matches!(extension.as_str(), "xlsx" | "xls") {
        Some("sheet")
    } else if extension == "pdf" {
        Some("pdf")
    } else if extension == "docx" {
        Some("docx")
    } else if image_mime(name).is_some() {
        Some("image")
    } else {
        text_kind(name)
    }
}

fn is_verified_code_or_doc_text(name: &str) -> bool {
    matches!(crate::chat::file_refs::classify_file_kind(name), "code" | "document")
}

pub(super) fn is_pdf(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("pdf"))
}

pub(super) fn is_docx(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("docx"))
}

pub(super) fn is_xlsx(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("xlsx"))
}

pub(super) fn is_xls(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("xls"))
}

#[derive(Debug, Deserialize)]
pub struct PdfQuery {
    #[serde(rename = "botId")]
    pub bot_id: String,
    #[serde(rename = "relativePath")]
    pub relative_path: String,
}

/// A dedicated PDF route: the browser receives bytes with an explicit type instead of sniffing a
/// JSON envelope. The same loopback bearer token protects it as protects `/api/<method>`.
pub async fn pdf_response(
    State(hub): State<Arc<Hub>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(query): Query<PdfQuery>,
) -> Response {
    if !super::http::authorized(&hub, &headers, peer) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let body = json!({"botId": query.bot_id, "relativePath": query.relative_path});
    match local_target(&hub, &body).and_then(|(path, _, name)| {
        if is_pdf(&name) {
            guarded_read(&path, MAX_PREVIEW_PDF_BYTES, "PDF file")
        } else {
            Err(BridgeError::BadRequest("not a PDF".into()))
        }
    }) {
        Ok(bytes) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "application/pdf"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                (header::CACHE_CONTROL, "no-store"),
            ],
            Body::from(bytes),
        )
            .into_response(),
        Err(error) => {
            let status = match error {
                BridgeError::Forbidden(_) => StatusCode::FORBIDDEN,
                BridgeError::NotFound(_) => StatusCode::NOT_FOUND,
                BridgeError::PayloadTooLarge(_) => StatusCode::PAYLOAD_TOO_LARGE,
                BridgeError::BadRequest(_) => StatusCode::BAD_REQUEST,
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            };
            status.into_response()
        }
    }
}

fn resolve_preview_workspace_root(hub: &Hub, bot_id: &str) -> std::result::Result<PathBuf, BridgeError> {
    let row = hub
        .store
        .bot(bot_id)?
        .filter(|r| !r.deleted)
        .ok_or_else(|| BridgeError::NotFound(format!("unknown bot `{bot_id}`")))?;
    let project = if row.config.is_group_chat() {
        crate::chat::group::chats::owner_group(&hub.store, &row.config).and_then(|g| g.projects.into_iter().next())
    } else {
        row.config.projects.first().cloned()
    };
    if let Some(raw_project) = project.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()) {
        return validate_group_workspace_dir(Path::new(&raw_project))
            .map_err(|err| BridgeError::Forbidden(format!("{err:#}")));
    }
    if !row.config.is_group() && !row.config.is_group_chat() {
        if let Some(dir) = crate::agent::workspace::own_folder(&row.config)
            && let Ok(canonical) = std::fs::canonicalize(&dir)
        {
            let expected_parent = if row.config.plain && row.config.is_thread() {
                crate::service::data_dir().join("threads")
            } else {
                crate::service::data_dir().join("bots").join(row.config.owner())
            };
            let expected_parent = std::fs::canonicalize(&expected_parent)
                .map_err(|e| BridgeError::Forbidden(format!("bot workspace is unavailable: {e:#}")))?;
            if canonical.file_name() != dir.file_name() || canonical.parent() != Some(expected_parent.as_path()) {
                return Err(BridgeError::Forbidden("bot workspace resolved outside its own folder".into()));
            }
            return Ok(canonical);
        }
        // A thread's own cwd is an explicit workspace: it may be a project or worktree, but never the home root
        // unless it is the thread box's dedicated folder (accepted by `own_folder` above).
        if row.config.is_thread() {
            let cwd = row.config.cwd.trim();
            if !cwd.is_empty() {
                return validate_group_workspace_dir(Path::new(cwd))
                    .map_err(|err| BridgeError::Forbidden(format!("{err:#}")));
            }
        }
    }
    Err(BridgeError::BadRequest(format!("bot `{bot_id}` has no bound project workspace")))
}

fn local_target(hub: &Hub, body: &Value) -> std::result::Result<(PathBuf, Vec<String>, String), BridgeError> {
    let bot_id = str_arg(body, "botId").map_err(|_| BridgeError::BadRequest("`botId` is required".into()))?;
    let raw =
        str_arg(body, "relativePath").map_err(|_| BridgeError::BadRequest("`relativePath` is required".into()))?;
    let parts = parse_workspace_rel_parts(raw, false)?;
    let name = parts.last().cloned().unwrap_or_default();
    let root = resolve_preview_workspace_root(hub, bot_id)?;
    let path = resolve_existing_workspace_path(&root, &parts)?;
    Ok((path, parts, name))
}

fn is_ignored_workspace_dir(name: &str) -> bool {
    matches!(name, "node_modules" | "target" | "dist" | "build" | "out" | "__pycache__")
}

/// Repository housekeeping docs are listed only after real workspace files so they never crowd the preview.
fn is_repo_meta_doc(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    matches!(upper.as_str(), "AGENTS.MD" | "CLAUDE.MD" | "CODE_OF_CONDUCT.MD" | "CONTRIBUTING.MD" | "SECURITY.MD")
        || upper.starts_with("LICENSE")
}

/// Nested repositories (submodules, vendored checkouts, worktrees) are not this workspace's own files.
fn is_nested_repo_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path.join(".git")).is_ok()
}

fn modified_nanos(meta: &std::fs::Metadata) -> u128 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |time| time.as_nanos())
}

#[derive(Debug)]
struct WorkspaceFileCandidate {
    name: String,
    relative_path: String,
    kind: &'static str,
    size: u64,
    modified: u128,
    depth: usize,
    repo_meta: bool,
}

/// Walks a workspace (bounded by `max_entries`) and returns every previewable file, unfiltered by any output limit.
fn collect_workspace_files(
    start: &Path,
    include_all: bool,
    max_entries: usize,
) -> std::io::Result<(Vec<WorkspaceFileCandidate>, bool)> {
    let mut candidates = Vec::new();
    let mut dirs = VecDeque::from([(start.to_path_buf(), Vec::<String>::new(), 0_usize)]);
    let mut visited = 0_usize;
    let mut cut_off = false;
    'walk: while let Some((dir, parent, depth)) = dirs.pop_front() {
        let mut entries: Vec<_> = std::fs::read_dir(&dir)?.flatten().collect();
        entries.sort_by_key(std::fs::DirEntry::file_name);
        for entry in entries {
            if visited >= max_entries {
                cut_off = true;
                break 'walk;
            }
            visited += 1;
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let entry_path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&entry_path) else { continue };
            if meta.file_type().is_symlink() {
                continue;
            }
            let mut rel = parent.clone();
            rel.push(name.clone());
            if meta.is_dir() {
                // The preview list stays inside this workspace; the full includeAll scan (Composer @) keeps nested checkouts.
                if is_ignored_workspace_dir(&name) || (!include_all && is_nested_repo_dir(&entry_path)) {
                    continue;
                }
                if depth < 3 {
                    dirs.push_back((entry_path, rel, depth + 1));
                }
            } else if meta.is_file() {
                if include_all && is_sensitive_name(&name) {
                    continue;
                }
                let kind = if include_all {
                    Some(preview_kind(&name).unwrap_or_else(|| crate::chat::file_refs::classify_file_kind(&name)))
                } else {
                    preview_kind(&name)
                };
                if let Some(kind) = kind {
                    let repo_meta = is_repo_meta_doc(&name);
                    candidates.push(WorkspaceFileCandidate {
                        name,
                        relative_path: rel.join("/"),
                        kind,
                        size: meta.len(),
                        modified: modified_nanos(&meta),
                        depth: rel.len(),
                        repo_meta,
                    });
                }
            }
        }
    }
    Ok((candidates, cut_off))
}

fn list_files(hub: &Hub, body: &Value) -> std::result::Result<Value, BridgeError> {
    let bot_id = str_arg(body, "botId").map_err(|_| BridgeError::BadRequest("`botId` is required".into()))?;
    let prefix = body["prefix"].as_str().unwrap_or("");
    let include_all = body["includeAll"].as_bool().unwrap_or(false);
    let parts = parse_workspace_rel_parts(prefix, true)?;
    let root = resolve_preview_workspace_root(hub, bot_id)?;
    let start = resolve_existing_workspace_path(&root, &parts)?;
    if !std::fs::symlink_metadata(&start).map_err(|e| BridgeError::Internal(e.into()))?.is_dir() {
        return Err(BridgeError::BadRequest("workspace prefix is not a directory".into()));
    }
    let limit = if include_all { MAX_ALL_WORKSPACE_FILES } else { MAX_PREVIEW_FILES };
    let (mut candidates, cut_off) = collect_workspace_files(&start, include_all, MAX_WORKSPACE_WALK_ENTRIES)
        .map_err(|e| BridgeError::Internal(e.into()))?;
    if include_all {
        // Keep the full-workspace listing (Composer @, Library) stable and unfiltered.
        candidates.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
    } else {
        // Collect first, then rank before truncating: real files before repository meta docs, workspace-root files first,
        // then most recently modified, then path. Deterministic ties keep listings stable.
        candidates.sort_by(|left, right| {
            left.repo_meta
                .cmp(&right.repo_meta)
                .then_with(|| left.depth.cmp(&right.depth))
                .then_with(|| right.modified.cmp(&left.modified))
                .then_with(|| left.relative_path.cmp(&right.relative_path))
        });
    }
    let truncated = cut_off || candidates.len() > limit;
    candidates.truncate(limit);
    let files = candidates
        .into_iter()
        .map(|file| {
            json!({
                "name": file.name,
                "relativePath": file.relative_path,
                "kind": file.kind,
                "size": file.size,
            })
        })
        .collect::<Vec<_>>();
    Ok(json!({ "files": files, "truncated": truncated }))
}

fn guarded_read(path: &Path, limit: usize, label: &str) -> std::result::Result<Vec<u8>, BridgeError> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| BridgeError::Internal(e.into()))?;
    if !meta.is_file() {
        return Err(BridgeError::BadRequest("preview target is not a regular file".into()));
    }
    if meta.len() > limit as u64 {
        return Err(BridgeError::PayloadTooLarge(format!("{label} exceeds {limit} byte preview limit")));
    }
    std::fs::read(path).map_err(|e| BridgeError::Internal(e.into()))
}

fn docx_preview_payload(relative_path: &str, bytes: &[u8]) -> std::result::Result<Value, BridgeError> {
    let sha256 = doc_revisions::sha256_hex(bytes);
    let meta = docx_tools::extract_docx_metadata(bytes)?;
    let layout_issues = docx_tools::inspect_docx_layout(bytes)?;
    Ok(json!({
        "relativePath": relative_path,
        "kind": "docx",
        "encoding": "base64",
        "sha256": sha256,
        "data": STANDARD.encode(bytes),
        "comments": meta.comments,
        "revisions": meta.revisions,
        "paragraphs": meta.paragraphs,
        "placeholders": meta.placeholders,
        "layoutIssues": layout_issues,
    }))
}

fn read_preview(hub: &Hub, body: &Value) -> std::result::Result<Value, BridgeError> {
    let bot_id = str_arg(body, "botId").map_err(|_| BridgeError::BadRequest("`botId` is required".into()))?;
    let (path, parts, name) = local_target(hub, body)?;
    let relative_path = parts.join("/");
    if let Some(kind) = text_kind(&name) {
        let bytes = guarded_read(&path, MAX_WORKSPACE_TEXT_BYTES, "text file")?;
        let sha256 = doc_revisions::sha256_hex(&bytes);
        let content =
            String::from_utf8(bytes).map_err(|_| BridgeError::BadRequest("file is not valid UTF-8 text".into()))?;
        if kind == "document" {
            let _ = doc_revisions::ensure_initial_baseline(&hub.store, bot_id, &relative_path, &content);
        }
        return Ok(json!({
            "relativePath": relative_path,
            "kind": kind,
            "sha256": sha256,
            "content": content,
        }));
    }
    if is_pdf(&name) {
        let bytes = guarded_read(&path, MAX_PREVIEW_PDF_BYTES, "PDF file")?;
        return Ok(json!({
            "relativePath": relative_path,
            "kind": "pdf",
            "encoding": "base64",
            "data": STANDARD.encode(bytes),
        }));
    }
    if is_docx(&name) {
        let bytes = guarded_read(&path, MAX_PREVIEW_DOCX_BYTES, "DOCX file")?;
        if let Ok(snapshot) = docx_tools::docx_paragraphs_snapshot(&bytes) {
            let _ = doc_revisions::ensure_initial_baseline(&hub.store, bot_id, &relative_path, &snapshot);
        }
        return docx_preview_payload(&relative_path, &bytes);
    }
    if is_xlsx(&name) {
        let bytes = guarded_read(&path, MAX_PREVIEW_XLSX_BYTES, "spreadsheet")?;
        let sheets = parse_xlsx(&bytes)?;
        return Ok(json!({
            "relativePath": relative_path,
            "kind": "sheet",
            "sheets": sheets,
        }));
    }
    if is_xls(&name) {
        let bytes = guarded_read(&path, MAX_PREVIEW_XLSX_BYTES, "spreadsheet")?;
        let sheets = parse_xls(&bytes)?;
        return Ok(json!({
            "relativePath": relative_path,
            "kind": "sheet",
            "sheets": sheets,
        }));
    }
    if is_verified_code_or_doc_text(&name) {
        let bytes = guarded_read(&path, MAX_WORKSPACE_TEXT_BYTES, "text file")?;
        let sha256 = doc_revisions::sha256_hex(&bytes);
        let content =
            String::from_utf8(bytes).map_err(|_| BridgeError::BadRequest("file is not valid UTF-8 text".into()))?;
        let _ = doc_revisions::ensure_initial_baseline(&hub.store, bot_id, &relative_path, &content);
        return Ok(json!({
            "relativePath": relative_path,
            "kind": "document",
            "sha256": sha256,
            "content": content,
        }));
    }
    if let Some(mime) = image_mime(&name) {
        let bytes = guarded_read(&path, MAX_PREVIEW_PDF_BYTES, "image file")?;
        let sha256 = doc_revisions::sha256_hex(&bytes);
        return Ok(json!({
            "relativePath": relative_path,
            "kind": "image",
            "encoding": "base64",
            "sha256": sha256,
            "mimeType": mime,
            "data": STANDARD.encode(&bytes),
        }));
    }
    Err(BridgeError::BadRequest("unsupported preview file type".into()))
}

fn write_atomic(target: &Path, bytes: &[u8]) -> std::result::Result<(), BridgeError> {
    let parent = target.parent().ok_or_else(|| BridgeError::Forbidden("invalid workspace parent".into()))?;
    let tmp_path = parent.join(format!(".codync-tmp-{}", uuid::Uuid::new_v4()));
    {
        let mut f = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp_path)
            .map_err(|e| BridgeError::Internal(e.into()))?;
        if let Err(err) = f.write_all(bytes).and_then(|()| f.sync_all()) {
            drop(f);
            let _ = std::fs::remove_file(&tmp_path);
            return Err(BridgeError::Internal(err.into()));
        }
    }
    if let Err(err) = std::fs::rename(&tmp_path, target) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(BridgeError::Internal(err.into()));
    }
    Ok(())
}

fn is_editable_text_name(name: &str) -> bool {
    text_kind(name).is_some() || is_verified_code_or_doc_text(name)
}

fn write_preview(hub: &Hub, body: &Value) -> std::result::Result<Value, BridgeError> {
    let bot_id = str_arg(body, "botId").map_err(|_| BridgeError::BadRequest("`botId` is required".into()))?;
    let raw_rel =
        str_arg(body, "relativePath").map_err(|_| BridgeError::BadRequest("`relativePath` is required".into()))?;
    let content =
        body["content"].as_str().ok_or_else(|| BridgeError::BadRequest("`content` must be a string".into()))?;
    if content.len() > MAX_WORKSPACE_TEXT_BYTES {
        return Err(BridgeError::PayloadTooLarge(format!(
            "content exceeds {MAX_WORKSPACE_TEXT_BYTES} byte write limit"
        )));
    }
    let parts = parse_workspace_rel_parts(raw_rel, false)?;
    let name = parts.last().cloned().unwrap_or_default();
    if !is_editable_text_name(&name) {
        return Err(BridgeError::BadRequest("file type cannot be edited as text".into()));
    }
    let relative_path = parts.join("/");
    if doc_revisions::is_locked_template(&hub.store, bot_id, &parts, &relative_path)? {
        return Err(BridgeError::Forbidden(
            "locked template files are read-only; duplicate or fill template into a new draft".into(),
        ));
    }
    let root = resolve_preview_workspace_root(hub, bot_id)?;
    let target = resolve_write_workspace_target(&root, &parts)?;

    if std::fs::symlink_metadata(&target).is_ok() {
        let old_bytes = guarded_read(&target, MAX_WORKSPACE_TEXT_BYTES, "text file")?;
        if let Some(expected) = body["baseSha256"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
            let actual = doc_revisions::sha256_hex(&old_bytes);
            if actual != expected {
                return Err(BridgeError::Conflict(
                    "file changed on disk since it was opened; reload before saving".into(),
                ));
            }
        }
        if let Ok(old_text) = String::from_utf8(old_bytes) {
            let _ = doc_revisions::record_revision(
                &hub.store,
                bot_id,
                &relative_path,
                "Before edit",
                &old_text,
                "auto-before-write",
                false,
            );
        }
    }

    write_atomic(&target, content.as_bytes())?;
    let label = body["revisionLabel"].as_str().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("Saved edit");
    let _ = doc_revisions::record_revision(&hub.store, bot_id, &relative_path, label, content, "edit", false);
    let sha256 = doc_revisions::sha256_hex(content.as_bytes());
    Ok(json!({
        "ok": true,
        "relativePath": relative_path,
        "sha256": sha256,
        "bytes": content.len(),
    }))
}

fn patch_docx(hub: &Hub, body: &Value) -> std::result::Result<Value, BridgeError> {
    let bot_id = str_arg(body, "botId").map_err(|_| BridgeError::BadRequest("`botId` is required".into()))?;
    let (path, parts, name) = local_target(hub, body)?;
    if !is_docx(&name) {
        return Err(BridgeError::BadRequest("target is not a .docx document".into()));
    }
    let relative_path = parts.join("/");
    if doc_revisions::is_locked_template(&hub.store, bot_id, &parts, &relative_path)? {
        return Err(BridgeError::Forbidden(
            "locked template files are read-only; fill template into a new draft instead".into(),
        ));
    }
    let patches: Vec<DocxParagraphPatch> = serde_json::from_value(body["patches"].clone())
        .map_err(|e| BridgeError::BadRequest(format!("invalid `patches`: {e}")))?;

    let old_bytes = guarded_read(&path, MAX_PREVIEW_DOCX_BYTES, "DOCX file")?;
    if let Some(expected) = body["baseSha256"].as_str().map(str::trim).filter(|s| !s.is_empty())
        && doc_revisions::sha256_hex(&old_bytes) != expected
    {
        return Err(BridgeError::Conflict(
            "DOCX file changed on disk since it was opened; reload before saving".into(),
        ));
    }

    if let Ok(old_snapshot) = docx_tools::docx_paragraphs_snapshot(&old_bytes) {
        let _ = doc_revisions::record_revision(
            &hub.store,
            bot_id,
            &relative_path,
            "Before DOCX edit",
            &old_snapshot,
            "auto-before-patch",
            false,
        );
    }

    let updated = docx_tools::patch_docx_paragraphs(&old_bytes, &patches)?;
    if updated.len() > MAX_PREVIEW_DOCX_BYTES {
        return Err(BridgeError::PayloadTooLarge("updated DOCX exceeds preview limit".into()));
    }
    write_atomic(&path, &updated)?;
    if let Ok(new_snapshot) = docx_tools::docx_paragraphs_snapshot(&updated) {
        let label = body["revisionLabel"].as_str().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("Paragraph edit");
        let _ = doc_revisions::record_revision(&hub.store, bot_id, &relative_path, label, &new_snapshot, "edit", false);
    }
    docx_preview_payload(&relative_path, &updated)
}

fn current_snapshot_text(path: &Path, name: &str) -> std::result::Result<String, BridgeError> {
    if is_docx(name) {
        let bytes = guarded_read(path, MAX_PREVIEW_DOCX_BYTES, "DOCX file")?;
        return docx_tools::docx_paragraphs_snapshot(&bytes);
    }
    let bytes = guarded_read(path, MAX_WORKSPACE_TEXT_BYTES, "text file")?;
    String::from_utf8(bytes).map_err(|_| BridgeError::BadRequest("file is not valid UTF-8 text".into()))
}

fn revisions_list(hub: &Hub, body: &Value) -> std::result::Result<Value, BridgeError> {
    let bot_id = str_arg(body, "botId").map_err(|_| BridgeError::BadRequest("`botId` is required".into()))?;
    let raw_rel =
        str_arg(body, "relativePath").map_err(|_| BridgeError::BadRequest("`relativePath` is required".into()))?;
    let parts = parse_workspace_rel_parts(raw_rel, false)?;
    let relative_path = parts.join("/");
    let _ = resolve_preview_workspace_root(hub, bot_id)?;
    let entries = doc_revisions::list_revisions(&hub.store, bot_id, &relative_path)?;
    let list: Vec<Value> = entries
        .into_iter()
        .map(|entry| {
            let summary = DocRevisionSummary::from(&entry);
            json!({
                "id": summary.id,
                "label": summary.label,
                "source": summary.source,
                "createdAt": summary.created_at,
                "sha256": summary.sha256,
                "bytes": summary.bytes,
                "pinned": summary.pinned,
                "text": entry.text,
            })
        })
        .collect();
    Ok(json!({
        "relativePath": relative_path,
        "revisions": list,
    }))
}

fn revision_save(hub: &Hub, body: &Value) -> std::result::Result<Value, BridgeError> {
    let bot_id = str_arg(body, "botId").map_err(|_| BridgeError::BadRequest("`botId` is required".into()))?;
    let (path, parts, name) = local_target(hub, body)?;
    let relative_path = parts.join("/");
    let snapshot = current_snapshot_text(&path, &name)?;
    let label = body["label"].as_str().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("Baseline");
    let saved = doc_revisions::record_revision(&hub.store, bot_id, &relative_path, label, &snapshot, "manual", true)?;
    Ok(json!({
        "ok": true,
        "relativePath": relative_path,
        "revision": {
            "id": saved.id,
            "label": saved.label,
            "source": saved.source,
            "createdAt": saved.created_at,
            "sha256": saved.sha256,
            "bytes": saved.text.len(),
            "pinned": saved.pinned,
            "text": saved.text,
        }
    }))
}

fn roles_list(hub: &Hub, body: &Value) -> std::result::Result<Value, BridgeError> {
    let bot_id = str_arg(body, "botId").map_err(|_| BridgeError::BadRequest("`botId` is required".into()))?;
    let _ = resolve_preview_workspace_root(hub, bot_id)?;
    let roles = doc_revisions::get_doc_roles(&hub.store, bot_id)?;
    Ok(json!({ "roles": roles }))
}

fn role_set(hub: &Hub, body: &Value) -> std::result::Result<Value, BridgeError> {
    let bot_id = str_arg(body, "botId").map_err(|_| BridgeError::BadRequest("`botId` is required".into()))?;
    let raw_rel =
        str_arg(body, "relativePath").map_err(|_| BridgeError::BadRequest("`relativePath` is required".into()))?;
    let parts = parse_workspace_rel_parts(raw_rel, false)?;
    let relative_path = parts.join("/");
    let _ = resolve_preview_workspace_root(hub, bot_id)?;
    let role = body["role"].as_str().map(str::trim).filter(|s| !s.is_empty());
    if doc_revisions::is_template_path(&parts) && role != Some("template") {
        return Err(BridgeError::Forbidden("files under templates/ are permanently locked as templates".into()));
    }
    let roles = doc_revisions::set_doc_role(&hub.store, bot_id, &relative_path, role)?;
    Ok(json!({ "ok": true, "relativePath": relative_path, "roles": roles }))
}

fn import_docx(hub: &Hub, body: &Value) -> std::result::Result<Value, BridgeError> {
    let bot_id = str_arg(body, "botId").map_err(|_| BridgeError::BadRequest("`botId` is required".into()))?;
    let raw_rel = body["relativePath"]
        .as_str()
        .or_else(|| body["filename"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| BridgeError::BadRequest("`relativePath` or `filename` is required".into()))?;
    let b64 = str_arg(body, "dataBase64").map_err(|_| BridgeError::BadRequest("`dataBase64` is required".into()))?;
    let bytes =
        STANDARD.decode(b64.trim()).map_err(|e| BridgeError::BadRequest(format!("invalid base64 data: {e}")))?;
    if bytes.is_empty() {
        return Err(BridgeError::BadRequest("empty DOCX file".into()));
    }
    if bytes.len() > MAX_PREVIEW_DOCX_BYTES {
        return Err(BridgeError::PayloadTooLarge("DOCX exceeds 16 MB limit".into()));
    }
    let parts = parse_workspace_rel_parts(raw_rel, false)?;
    let name = parts.last().cloned().unwrap_or_default();
    if !is_docx(&name) {
        return Err(BridgeError::BadRequest("imported file must be a .docx document".into()));
    }
    let _ = docx_tools::extract_docx_metadata(&bytes)?;
    let relative_path = parts.join("/");
    let root = resolve_preview_workspace_root(hub, bot_id)?;
    let target = resolve_write_workspace_target(&root, &parts)?;
    if std::fs::symlink_metadata(&target).is_ok() {
        if doc_revisions::is_locked_template(&hub.store, bot_id, &parts, &relative_path)? {
            return Err(BridgeError::Forbidden(
                "locked template already exists; import under a different filename".into(),
            ));
        }
        return Err(BridgeError::Conflict(
            "document already exists; choose a different filename to avoid overwriting".into(),
        ));
    }
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|e| BridgeError::Internal(e.into()))?;
    }
    write_atomic(&target, &bytes)?;
    if doc_revisions::is_template_path(&parts) {
        let _ = doc_revisions::set_doc_role(&hub.store, bot_id, &relative_path, Some("template"));
    }
    if let Ok(snapshot) = docx_tools::docx_paragraphs_snapshot(&bytes) {
        let _ = doc_revisions::ensure_initial_baseline(&hub.store, bot_id, &relative_path, &snapshot);
    }
    docx_preview_payload(&relative_path, &bytes)
}

fn revision_restore(hub: &Hub, body: &Value) -> std::result::Result<Value, BridgeError> {
    let bot_id = str_arg(body, "botId").map_err(|_| BridgeError::BadRequest("`botId` is required".into()))?;
    let revision_id =
        str_arg(body, "revisionId").map_err(|_| BridgeError::BadRequest("`revisionId` is required".into()))?;
    let (path, parts, name) = local_target(hub, body)?;
    let relative_path = parts.join("/");
    if doc_revisions::is_locked_template(&hub.store, bot_id, &parts, &relative_path)? {
        return Err(BridgeError::Forbidden(
            "locked template files cannot be restored over; fill template into a new draft instead".into(),
        ));
    }
    let target_rev = doc_revisions::get_revision(&hub.store, bot_id, &relative_path, revision_id)?;

    if is_docx(&name) {
        let old_bytes = guarded_read(&path, MAX_PREVIEW_DOCX_BYTES, "DOCX file")?;
        let meta = docx_tools::extract_docx_metadata(&old_bytes)?;
        let target_lines: Vec<&str> = if meta.paragraphs.is_empty() && target_rev.text.is_empty() {
            Vec::new()
        } else {
            target_rev.text.split('\n').collect()
        };
        if target_lines.len() != meta.paragraphs.len() {
            return Err(BridgeError::BadRequest(
                "paragraph count changed since this baseline; compare in Diff view or edit paragraphs directly".into(),
            ));
        }
        if let Ok(old_snapshot) = docx_tools::docx_paragraphs_snapshot(&old_bytes) {
            let _ = doc_revisions::record_revision(
                &hub.store,
                bot_id,
                &relative_path,
                "Before restore",
                &old_snapshot,
                "auto-before-restore",
                false,
            );
        }
        let patches: Vec<DocxParagraphPatch> = meta
            .paragraphs
            .iter()
            .zip(target_lines.iter())
            .filter(|(p, line)| p.text != **line)
            .map(|(p, line)| DocxParagraphPatch {
                paragraph_index: p.index,
                expected_old_text: Some(p.text.clone()),
                new_text: (*line).to_owned(),
            })
            .collect();
        let updated =
            if patches.is_empty() { old_bytes } else { docx_tools::patch_docx_paragraphs(&old_bytes, &patches)? };
        write_atomic(&path, &updated)?;
        if let Ok(new_snapshot) = docx_tools::docx_paragraphs_snapshot(&updated) {
            let _ = doc_revisions::record_revision(
                &hub.store,
                bot_id,
                &relative_path,
                "Restored baseline",
                &new_snapshot,
                "restore",
                false,
            );
        }
        let mut payload = docx_preview_payload(&relative_path, &updated)?;
        payload["ok"] = json!(true);
        return Ok(payload);
    }

    if !is_editable_text_name(&name) {
        return Err(BridgeError::BadRequest("file type cannot be restored as text".into()));
    }
    let current = current_snapshot_text(&path, &name)?;
    let _ = doc_revisions::record_revision(
        &hub.store,
        bot_id,
        &relative_path,
        "Before restore",
        &current,
        "auto-before-restore",
        false,
    );
    write_atomic(&path, target_rev.text.as_bytes())?;
    Ok(json!({
        "ok": true,
        "relativePath": relative_path,
        "content": target_rev.text,
        "sha256": doc_revisions::sha256_hex(target_rev.text.as_bytes()),
    }))
}

fn template_inspect(hub: &Hub, body: &Value) -> std::result::Result<Value, BridgeError> {
    let (path, parts, name) = local_target(hub, body)?;
    if !is_docx(&name) {
        return Err(BridgeError::BadRequest("template must be a .docx file".into()));
    }
    let bytes = guarded_read(&path, MAX_PREVIEW_DOCX_BYTES, "DOCX template")?;
    let info = docx_tools::inspect_docx_template(&bytes)?;
    Ok(json!({
        "relativePath": parts.join("/"),
        "placeholders": info.placeholders,
        "paragraphCount": info.paragraph_count,
        "tableCount": info.table_count,
        "headerCount": info.header_count,
        "footerCount": info.footer_count,
    }))
}

fn template_fill(hub: &Hub, body: &Value) -> std::result::Result<Value, BridgeError> {
    let bot_id = str_arg(body, "botId").map_err(|_| BridgeError::BadRequest("`botId` is required".into()))?;
    let template_rel =
        str_arg(body, "templatePath").map_err(|_| BridgeError::BadRequest("`templatePath` is required".into()))?;
    let output_rel = body["outputPath"].as_str().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(template_rel);

    let tpl_parts = parse_workspace_rel_parts(template_rel, false)?;
    let out_parts = parse_workspace_rel_parts(output_rel, false)?;
    let tpl_joined = tpl_parts.join("/");
    let out_rel_joined = out_parts.join("/");
    if doc_revisions::is_locked_template(&hub.store, bot_id, &out_parts, &out_rel_joined)? {
        return Err(BridgeError::Forbidden("cannot overwrite a locked template; choose a new output filename".into()));
    }
    let allow_overwrite = body["allowOverwrite"].as_bool().unwrap_or(false);
    if out_rel_joined == tpl_joined && !allow_overwrite {
        return Err(BridgeError::BadRequest("cannot overwrite template; choose a new output filename".into()));
    }
    let tpl_name = tpl_parts.last().cloned().unwrap_or_default();
    let out_name = out_parts.last().cloned().unwrap_or_default();
    if !is_docx(&tpl_name) || !is_docx(&out_name) {
        return Err(BridgeError::BadRequest("templatePath and outputPath must both be .docx files".into()));
    }

    let values_obj =
        body["values"].as_object().ok_or_else(|| BridgeError::BadRequest("`values` must be an object".into()))?;
    let mut values = HashMap::with_capacity(values_obj.len());
    for (k, v) in values_obj {
        let val = v.as_str().map_or_else(|| v.to_string(), str::to_owned);
        values.insert(k.clone(), val);
    }

    let root = resolve_preview_workspace_root(hub, bot_id)?;
    let tpl_path = resolve_existing_workspace_path(&root, &tpl_parts)?;
    let tpl_bytes = guarded_read(&tpl_path, MAX_PREVIEW_DOCX_BYTES, "DOCX template")?;
    let (filled_bytes, report) = docx_tools::fill_docx_template(&tpl_bytes, &values)?;
    if filled_bytes.len() > MAX_PREVIEW_DOCX_BYTES {
        return Err(BridgeError::PayloadTooLarge("filled DOCX exceeds 16 MB limit".into()));
    }

    let out_path = resolve_write_workspace_target(&root, &out_parts)?;
    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| BridgeError::Internal(e.into()))?;
    }
    if std::fs::symlink_metadata(&out_path).is_ok()
        && let Ok(old_bytes) = guarded_read(&out_path, MAX_PREVIEW_DOCX_BYTES, "DOCX file")
        && let Ok(old_snapshot) = docx_tools::docx_paragraphs_snapshot(&old_bytes)
    {
        let _ = doc_revisions::record_revision(
            &hub.store,
            bot_id,
            &out_rel_joined,
            "Before template fill",
            &old_snapshot,
            "auto-before-fill",
            false,
        );
    }
    write_atomic(&out_path, &filled_bytes)?;
    if let Ok(new_snapshot) = docx_tools::docx_paragraphs_snapshot(&filled_bytes) {
        let _ = doc_revisions::record_revision(
            &hub.store,
            bot_id,
            &out_rel_joined,
            "Template fill",
            &new_snapshot,
            "template-fill",
            false,
        );
    }

    Ok(json!({
        "ok": true,
        "relativePath": out_rel_joined,
        "replacedCount": report.replaced_count,
        "unfilledPlaceholders": report.unfilled_placeholders,
    }))
}

fn find_executable(candidates: &[&str], name: &str) -> Option<PathBuf> {
    for candidate in candidates {
        let p = Path::new(candidate);
        if p.is_file() {
            return Some(p.to_path_buf());
        }
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let p = dir.join(name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

fn convert_docx_to_pdf_with_soffice(docx_bytes: &[u8]) -> Result<Option<Vec<u8>>, BridgeError> {
    struct ScratchDir(PathBuf);
    impl Drop for ScratchDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    let Some(soffice) = find_executable(
        &[
            "/opt/homebrew/bin/soffice",
            "/usr/local/bin/soffice",
            "/Applications/LibreOffice.app/Contents/MacOS/soffice",
            "/usr/bin/soffice",
        ],
        "soffice",
    ) else {
        return Ok(None);
    };

    let dir = std::env::temp_dir().join(format!("codync-doc-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).map_err(|e| BridgeError::Internal(e.into()))?;
    let _cleanup = ScratchDir(dir.clone());
    let profile_dir = dir.join("lo-profile");
    std::fs::create_dir_all(&profile_dir).map_err(|e| BridgeError::Internal(e.into()))?;

    let input_path = dir.join("input.docx");
    std::fs::write(&input_path, docx_bytes).map_err(|e| BridgeError::Internal(e.into()))?;
    let user_install = format!("-env:UserInstallation=file://{}", profile_dir.to_string_lossy());
    let output = Command::new(&soffice)
        .arg(&user_install)
        .args(["--headless", "--nologo", "--nodefault", "--nofirststartwizard", "--convert-to", "pdf", "--outdir"])
        .arg(&dir)
        .arg(&input_path)
        .output()
        .map_err(|e| BridgeError::Internal(e.into()))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        tracing::warn!(stderr = %stderr.trim(), "soffice pdf conversion failed");
        return Ok(None);
    }
    let pdf_path = dir.join("input.pdf");
    if !pdf_path.is_file() {
        return Ok(None);
    }
    let pdf_bytes = std::fs::read(&pdf_path).map_err(|e| BridgeError::Internal(e.into()))?;
    Ok(Some(pdf_bytes))
}

fn inspect_pdf_pages_for_layout(pdf_bytes: &[u8]) -> (usize, Vec<docx_tools::DocxLayoutIssue>) {
    let raw = String::from_utf8_lossy(pdf_bytes);
    let page_count = raw
        .matches("/Type /Page\n")
        .count()
        .max(raw.matches("/Type /Page ").count())
        .max(raw.matches("/Type/Page").count());
    let mut issues = Vec::new();

    if let Some(pdftotext) =
        find_executable(&["/opt/homebrew/bin/pdftotext", "/usr/local/bin/pdftotext", "/usr/bin/pdftotext"], "pdftotext")
    {
        let dir = std::env::temp_dir().join(format!("codync-pdftext-{}", uuid::Uuid::new_v4()));
        if std::fs::create_dir_all(&dir).is_ok() {
            let pdf_file = dir.join("doc.pdf");
            if std::fs::write(&pdf_file, pdf_bytes).is_ok()
                && let Ok(out) = Command::new(&pdftotext).args([pdf_file.to_string_lossy().as_ref(), "-"]).output()
                && out.status.success()
            {
                let text = String::from_utf8_lossy(&out.stdout);
                let pages: Vec<&str> = text.split('\x0c').collect();
                // pdftotext appends trailing formfeed after final page.
                let meaningful_pages: Vec<&str> = if pages.last().is_some_and(|s| s.is_empty()) && pages.len() > 1 {
                    pages[..pages.len() - 1].to_vec()
                } else {
                    pages
                };
                for (idx, page_txt) in meaningful_pages.iter().enumerate() {
                    let page_no = idx + 1;
                    let trimmed = page_txt.trim();
                    if trimmed.is_empty() {
                        issues.push(docx_tools::DocxLayoutIssue {
                            severity: "warning".into(),
                            page: Some(page_no),
                            code: "blank_pdf_page".into(),
                            message: format!("Rendered page {page_no} appears blank."),
                        });
                    } else if idx + 1 == meaningful_pages.len()
                        && meaningful_pages.len() > 1
                        && trimmed.lines().filter(|l| !l.trim().is_empty()).count() <= 2
                        && trimmed.chars().count() < 80
                    {
                        issues.push(docx_tools::DocxLayoutIssue {
                            severity: "warning".into(),
                            page: Some(page_no),
                            code: "sparse_trailing_page".into(),
                            message: format!("Final page {page_no} has only a few trailing lines; adjusting margins or spacing may fit cleanly."),
                        });
                    }
                }
                let _ = std::fs::remove_dir_all(&dir);
                return (meaningful_pages.len().max(page_count), issues);
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    (page_count, issues)
}

async fn layout_check(hub: &Hub, body: &Value) -> std::result::Result<Value, BridgeError> {
    let (path, parts, name) = local_target(hub, body)?;
    let relative_path = parts.join("/");
    if !is_docx(&name) {
        return Ok(json!({
            "relativePath": relative_path,
            "pageCount": 0,
            "sofficeUsed": false,
            "issues": [],
        }));
    }
    let bytes = guarded_read(&path, MAX_PREVIEW_DOCX_BYTES, "DOCX file")?;
    let mut issues = docx_tools::inspect_docx_layout(&bytes)?;
    let (page_count, soffice_used, pdf_issues) =
        tokio::task::spawn_blocking(move || match convert_docx_to_pdf_with_soffice(&bytes) {
            Ok(Some(pdf_bytes)) => {
                let (count, found) = inspect_pdf_pages_for_layout(&pdf_bytes);
                (count, true, found)
            }
            _ => (0, false, Vec::new()),
        })
        .await
        .map_err(|e| BridgeError::Internal(e.into()))?;

    issues.extend(pdf_issues);
    Ok(json!({
        "relativePath": relative_path,
        "pageCount": page_count,
        "sofficeUsed": soffice_used,
        "issues": issues,
    }))
}

fn export_docx(hub: &Hub, body: &Value) -> std::result::Result<Value, BridgeError> {
    if let Some(content) = body["content"].as_str() {
        let title = body["title"].as_str().unwrap_or("Document");
        let base = body["filename"]
            .as_str()
            .and_then(|s| Path::new(s).file_stem().and_then(|v| v.to_str()))
            .unwrap_or("document");
        let docx_bytes = docx_tools::markdown_to_docx(title, content)?;
        return Ok(json!({
            "filename": format!("{base}.docx"),
            "encoding": "base64",
            "data": STANDARD.encode(docx_bytes),
        }));
    }

    let (path, _parts, name) = local_target(hub, body)?;
    if is_docx(&name) {
        let bytes = guarded_read(&path, MAX_PREVIEW_DOCX_BYTES, "DOCX file")?;
        return Ok(json!({
            "filename": name,
            "encoding": "base64",
            "data": STANDARD.encode(bytes),
        }));
    }
    if is_editable_text_name(&name) {
        let bytes = guarded_read(&path, MAX_WORKSPACE_TEXT_BYTES, "text file")?;
        let text =
            String::from_utf8(bytes).map_err(|_| BridgeError::BadRequest("file is not valid UTF-8 text".into()))?;
        let stem = Path::new(&name).file_stem().and_then(|v| v.to_str()).unwrap_or("document");
        let docx_bytes = docx_tools::markdown_to_docx(stem, &text)?;
        return Ok(json!({
            "filename": format!("{stem}.docx"),
            "encoding": "base64",
            "data": STANDARD.encode(docx_bytes),
        }));
    }
    Err(BridgeError::BadRequest("file type cannot be exported as .docx".into()))
}

async fn export_pdf(hub: &Hub, body: &Value) -> std::result::Result<Value, BridgeError> {
    let (docx_bytes, stem) = if let Some(b64) = body["dataBase64"].as_str().filter(|s| !s.is_empty()) {
        let bytes = STANDARD.decode(b64).map_err(|e| BridgeError::BadRequest(format!("invalid base64 data: {e}")))?;
        if bytes.len() > MAX_PREVIEW_DOCX_BYTES {
            return Err(BridgeError::PayloadTooLarge("DOCX exceeds 16 MB limit".into()));
        }
        let stem = body["filename"]
            .as_str()
            .and_then(|s| Path::new(s).file_stem().and_then(|v| v.to_str()))
            .unwrap_or("document")
            .to_owned();
        (bytes, stem)
    } else {
        let (path, _parts, name) = local_target(hub, body)?;
        if !is_docx(&name) {
            return Ok(json!({ "supported": false, "reason": "non_docx_use_renderer" }));
        }
        let bytes = guarded_read(&path, MAX_PREVIEW_DOCX_BYTES, "DOCX file")?;
        let stem = Path::new(&name).file_stem().and_then(|v| v.to_str()).unwrap_or("document").to_owned();
        (bytes, stem)
    };

    let pdf = tokio::task::spawn_blocking(move || convert_docx_to_pdf_with_soffice(&docx_bytes))
        .await
        .map_err(|e| BridgeError::Internal(e.into()))??;

    let Some(pdf_bytes) = pdf else {
        return Ok(json!({
            "supported": false,
            "reason": "soffice_unavailable",
            "message": "LibreOffice (soffice) is required to export .docx to PDF.",
        }));
    };

    Ok(json!({
        "supported": true,
        "engine": "soffice",
        "filename": format!("{stem}.pdf"),
        "encoding": "base64",
        "data": STANDARD.encode(pdf_bytes),
    }))
}

fn read_raw_preview(hub: &Hub, body: &Value) -> std::result::Result<Value, BridgeError> {
    use std::fmt::Write as _;
    let (path, parts, _name) = local_target(hub, body)?;
    let relative_path = parts.join("/");
    let bytes = guarded_read(&path, MAX_PREVIEW_RAW_BYTES, "workspace file")?;
    let digest = crate::remote::crypto::sha256(&[&bytes]);
    let mut sha256 = String::with_capacity(64);
    for b in digest {
        let _ = write!(sha256, "{b:02x}");
    }
    Ok(json!({
        "relativePath": relative_path,
        "sha256": sha256,
        "encoding": "base64",
        "data": STANDARD.encode(bytes),
    }))
}

fn cell_text(value: calamine::Data) -> String {
    let text = match value {
        calamine::Data::String(text) => text,
        calamine::Data::Empty => String::new(),
        other => other.to_string(),
    };
    text.chars().take(MAX_PREVIEW_CELL_CHARS).collect()
}

fn sheet_json(name: &str, range: &calamine::Range<calamine::Data>) -> Value {
    let rows: Vec<Vec<String>> = range
        .rows()
        .take(MAX_PREVIEW_ROWS)
        .map(|row| row.iter().take(MAX_PREVIEW_COLUMNS).map(|cell| cell_text(cell.clone())).collect())
        .collect();
    json!({
        "name": name,
        "rows": rows,
        "totalRows": range.height(),
        "totalColumns": range.width(),
    })
}

pub(super) fn parse_xlsx(bytes: &[u8]) -> std::result::Result<Vec<Value>, BridgeError> {
    let cursor = std::io::Cursor::new(bytes);
    let mut archive =
        ZipArchive::new(cursor).map_err(|e| BridgeError::BadRequest(format!("invalid Excel workbook: {e}")))?;
    let mut inflated = 0_u64;
    for index in 0..archive.len() {
        let mut entry =
            archive.by_index(index).map_err(|e| BridgeError::BadRequest(format!("invalid Excel workbook: {e}")))?;
        if entry.is_dir() {
            continue;
        }
        let mut sink = std::io::sink();
        let copied = std::io::copy(&mut entry, &mut sink)
            .map_err(|e| BridgeError::BadRequest(format!("invalid Excel workbook: {e}")))?;
        inflated = inflated.saturating_add(copied);
        if inflated > MAX_PREVIEW_UNCOMPRESSED_BYTES {
            return Err(BridgeError::PayloadTooLarge("spreadsheet expands beyond the preview limit".into()));
        }
    }
    let mut reader = calamine::open_workbook_auto_from_rs(std::io::Cursor::new(bytes))
        .map_err(|e| BridgeError::BadRequest(format!("invalid Excel workbook: {e}")))?;
    Ok(reader
        .worksheets()
        .into_iter()
        .take(MAX_PREVIEW_SHEETS)
        .map(|(name, range)| sheet_json(&name, &range))
        .collect())
}

pub(super) fn parse_xls(bytes: &[u8]) -> std::result::Result<Vec<Value>, BridgeError> {
    let mut reader = calamine::open_workbook_auto_from_rs(std::io::Cursor::new(bytes))
        .map_err(|e| BridgeError::BadRequest(format!("invalid Excel workbook: {e}")))?;
    Ok(reader
        .worksheets()
        .into_iter()
        .take(MAX_PREVIEW_SHEETS)
        .map(|(name, range)| sheet_json(&name, &range))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hub::Hub;
    use crate::remote::identity::Identity;
    use crate::store::Store;
    use zip::write::SimpleFileOptions;

    struct Fixture {
        hub: Arc<Hub>,
        dir: PathBuf,
        workspace: PathBuf,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("codync-preview-{name}-{}", uuid::Uuid::new_v4()));
            let workspace = dir.join("project");
            std::fs::create_dir_all(&workspace).unwrap();
            let store = Store::open(&dir.join("test.db")).unwrap();
            store
                .save_bot(
                    &serde_json::from_value(json!({
                        "id": "b1", "name": "b", "backend": "codex", "cwd": workspace.to_string_lossy(),
                        "projects": [workspace.to_string_lossy()],
                    }))
                    .unwrap(),
                )
                .unwrap();
            let identity = Identity::load_or_create(&dir).unwrap();
            Self { hub: Hub::new(store, "test".into(), identity, "token".into(), 0), dir, workspace }
        }

        fn read(&self, path: &str) -> std::result::Result<Value, BridgeError> {
            read_preview(&self.hub, &json!({"botId": "b1", "relativePath": path}))
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn zip_bytes(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let mut output = Vec::new();
        {
            let mut writer = zip::ZipWriter::new(std::io::Cursor::new(&mut output));
            for (name, bytes) in entries {
                writer.start_file(*name, SimpleFileOptions::default()).unwrap();
                std::io::Write::write_all(&mut writer, bytes).unwrap();
            }
            writer.finish().unwrap();
        }
        output
    }

    #[test]
    fn own_folder_bots_can_list_files_without_leaving_their_workspace() {
        let fixture = Fixture::new("own_folder");
        let data = crate::service::data_dir();
        let own = data.join("bots").join("own-bot").join("workspace");
        let memory = data.join("bots").join("own-bot").join("bot-memory");
        std::fs::create_dir_all(&own).unwrap();
        std::fs::create_dir_all(&memory).unwrap();
        std::fs::write(own.join("note.md"), "note").unwrap();
        std::fs::write(memory.join("secret.md"), "secret").unwrap();
        let own = own.to_string_lossy().into_owned();
        fixture
            .hub
            .store
            .save_bot(
                &serde_json::from_value(json!({
                    "id": "own-bot", "name": "own", "backend": "codex", "cwd": own,
                }))
                .unwrap(),
            )
            .unwrap();

        let files = list_files(&fixture.hub, &json!({"botId": "own-bot", "includeAll": true})).unwrap();
        assert_eq!(files["files"].as_array().unwrap().len(), 1);
        assert_eq!(files["files"][0]["relativePath"], "note.md");
        let preview = read_preview(&fixture.hub, &json!({"botId": "own-bot", "relativePath": "note.md"})).unwrap();
        assert_eq!(preview["content"], "note");

        assert!(matches!(
            list_files(&fixture.hub, &json!({"botId": "own-bot", "includeAll": true, "prefix": "../bot-memory"})),
            Err(BridgeError::Forbidden(_))
        ));
        assert!(matches!(
            list_files(&fixture.hub, &json!({"botId": "own-bot", "includeAll": true, "prefix": "../.."})),
            Err(BridgeError::Forbidden(_))
        ));
        assert!(matches!(
            read_preview(&fixture.hub, &json!({"botId": "own-bot", "relativePath": "../bot-memory/secret.md"})),
            Err(BridgeError::Forbidden(_))
        ));
    }

    #[test]
    fn unbound_group_and_plain_bots_have_no_preview_workspace() {
        let fixture = Fixture::new("unbound");
        fixture
            .hub
            .store
            .save_bot(
                &serde_json::from_value(json!({
                    "id": "g-unbound", "kind": "group", "name": "g", "members": ["b1"],
                }))
                .unwrap(),
            )
            .unwrap();
        fixture
            .hub
            .store
            .save_bot(
                &serde_json::from_value(json!({
                    "id": "plain", "name": "plain", "backend": "codex", "plain": true, "cwd": "/tmp",
                }))
                .unwrap(),
            )
            .unwrap();
        for bot_id in ["g-unbound", "plain"] {
            assert!(matches!(
                list_files(&fixture.hub, &json!({"botId": bot_id, "includeAll": true})),
                Err(BridgeError::BadRequest(_))
            ));
        }
    }

    #[tokio::test]
    async fn guest_callers_cannot_preview_workspace_files() {
        let fixture = Fixture::new("guest");
        let caller = Caller::Device { key: "phone".into(), scopes: vec![] };
        assert!(call(&fixture.hub, &caller, "previewFiles", &json!({"botId": "b1"})).await.unwrap().is_none());
        assert!(
            call(&fixture.hub, &caller, "previewRead", &json!({"botId": "b1", "relativePath": "a.md"}))
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            call(
                &fixture.hub,
                &caller,
                "previewWrite",
                &json!({"botId": "b1", "relativePath": "a.md", "content": "x"})
            )
            .await
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn path_traversal_and_external_symlinks_are_rejected() {
        let fixture = Fixture::new("escape");
        std::fs::create_dir_all(fixture.dir.join("outside")).unwrap();
        std::fs::write(fixture.dir.join("outside/secret.txt"), "secret").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(fixture.dir.join("outside"), fixture.workspace.join("escape")).unwrap();
        assert!(matches!(fixture.read("../outside/secret.txt"), Err(BridgeError::Forbidden(_))));
        #[cfg(unix)]
        assert!(matches!(fixture.read("escape/secret.txt"), Err(BridgeError::Forbidden(_))));
    }

    #[test]
    fn oversized_text_and_zip_bombs_are_rejected() {
        let fixture = Fixture::new("limits");
        std::fs::write(fixture.workspace.join("huge.md"), vec![b'a'; MAX_WORKSPACE_TEXT_BYTES + 1]).unwrap();
        assert!(matches!(fixture.read("huge.md"), Err(BridgeError::PayloadTooLarge(_))));
        let bomb = zip_bytes(&[(
            "sheet.xml",
            vec![b'x'; usize::try_from(MAX_PREVIEW_UNCOMPRESSED_BYTES + 1).expect("test limit fits usize")],
        )]);
        std::fs::write(fixture.workspace.join("bomb.xlsx"), &bomb).unwrap();
        assert!(matches!(fixture.read("bomb.xlsx"), Err(BridgeError::PayloadTooLarge(_))));
        assert!(
            matches!(parse_xlsx(&bomb), Err(BridgeError::PayloadTooLarge(_))),
            "chat attachments reuse the same guarded parser"
        );
    }

    #[test]
    fn markdown_csv_xlsx_and_pdf_previews_parse_locally() {
        let fixture = Fixture::new("formats");
        std::fs::write(fixture.workspace.join("report.md"), "# 发布复盘\n第二行").unwrap();
        std::fs::write(fixture.workspace.join("channels.csv"), "渠道,成交\n图文,286").unwrap();
        let xlsx = zip_bytes(&[
            (
                "xl/workbook.xml",
                br#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/></sheets></workbook>"#.to_vec(),
            ),
            (
                "xl/_rels/workbook.xml.rels",
                br#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#.to_vec(),
            ),
            (
                "[Content_Types].xml",
                br#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>"#.to_vec(),
            ),
            (
                "xl/worksheets/sheet1.xml",
                br#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>Channel</t></is></c><c r="B1" t="inlineStr"><is><t>Sales</t></is></c></row><row r="2"><c r="A2" t="inlineStr"><is><t>Image</t></is></c><c r="B2"><v>286</v></c></row></sheetData></worksheet>"#.to_vec(),
            ),
        ]);
        std::fs::write(fixture.workspace.join("data.xlsx"), xlsx).unwrap();
        std::fs::write(fixture.workspace.join("rules.pdf"), b"%PDF-1.4\n%%EOF\n").unwrap();

        let markdown = fixture.read("report.md").unwrap();
        assert_eq!(markdown["content"], "# 发布复盘\n第二行");
        let sheet = fixture.read("channels.csv").unwrap();
        assert_eq!(sheet["kind"], "sheet");
        let workbook = fixture.read("data.xlsx").unwrap();
        assert_eq!(workbook["kind"], "sheet");
        let pdf = fixture.read("rules.pdf").unwrap();
        assert_eq!(pdf["encoding"], "base64");
        let files = list_files(&fixture.hub, &json!({"botId": "b1"})).unwrap();
        assert_eq!(files["files"].as_array().unwrap().len(), 4);
    }

    #[test]
    fn docx_previews_return_base64_and_enforce_limit_and_bounds() {
        let fixture = Fixture::new("docx");
        let docx_bytes = zip_bytes(&[
            (
                "[Content_Types].xml",
                br#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"></Types>"#.to_vec(),
            ),
            (
                "word/document.xml",
                br#"<?xml version="1.0"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Hello</w:t></w:r></w:p></w:body></w:document>"#.to_vec(),
            ),
        ]);
        std::fs::write(fixture.workspace.join("brief.docx"), &docx_bytes).unwrap();

        let docx = fixture.read("brief.docx").unwrap();
        assert_eq!(docx["kind"], "docx");
        assert_eq!(docx["encoding"], "base64");
        assert_eq!(docx["relativePath"], "brief.docx");
        assert_eq!(STANDARD.decode(docx["data"].as_str().unwrap()).unwrap(), docx_bytes);

        let files = list_files(&fixture.hub, &json!({"botId": "b1"})).unwrap();
        assert!(
            files["files"].as_array().unwrap().iter().any(|f| f["relativePath"] == "brief.docx" && f["kind"] == "docx")
        );

        std::fs::write(fixture.workspace.join("huge.docx"), vec![b'P'; MAX_PREVIEW_DOCX_BYTES + 1]).unwrap();
        assert!(matches!(fixture.read("huge.docx"), Err(BridgeError::PayloadTooLarge(_))));

        std::fs::create_dir_all(fixture.dir.join("outside")).unwrap();
        std::fs::write(fixture.dir.join("outside/secret.docx"), &docx_bytes).unwrap();
        assert!(matches!(fixture.read("../outside/secret.docx"), Err(BridgeError::Forbidden(_))));
    }

    #[test]
    fn html_and_raw_previews_work_and_enforce_bounds() {
        let fixture = Fixture::new("html_raw");
        std::fs::write(fixture.workspace.join("dashboard.html"), "<html><body><h1>Hi</h1></body></html>").unwrap();
        std::fs::create_dir_all(fixture.workspace.join("src")).unwrap();
        std::fs::write(fixture.workspace.join("src/main.rs"), "fn main() {}\n").unwrap();

        let html = fixture.read("dashboard.html").unwrap();
        assert_eq!(html["kind"], "html");
        assert!(html["content"].as_str().unwrap().contains("<h1>Hi</h1>"));

        let code = fixture.read("src/main.rs").unwrap();
        assert_eq!(code["kind"], "document");
        assert_eq!(code["content"], "fn main() {}\n");

        let raw = read_raw_preview(&fixture.hub, &json!({"botId": "b1", "relativePath": "dashboard.html"})).unwrap();
        assert_eq!(raw["encoding"], "base64");
        assert_eq!(STANDARD.decode(raw["data"].as_str().unwrap()).unwrap(), b"<html><body><h1>Hi</h1></body></html>");
        assert!(raw["sha256"].as_str().is_some_and(|s| s.len() == 64));
        assert!(matches!(
            read_raw_preview(&fixture.hub, &json!({"botId": "b1", "relativePath": "../outside"})),
            Err(BridgeError::Forbidden(_))
        ));
    }

    #[test]
    fn include_all_lists_workspace_files_skips_ignored_and_enforces_bounds() {
        let fixture = Fixture::new("include_all");
        std::fs::create_dir_all(fixture.workspace.join("src")).unwrap();
        std::fs::create_dir_all(fixture.workspace.join("assets")).unwrap();
        std::fs::create_dir_all(fixture.workspace.join(".git")).unwrap();
        std::fs::create_dir_all(fixture.workspace.join("node_modules/pkg")).unwrap();
        std::fs::create_dir_all(fixture.workspace.join("target/debug")).unwrap();
        std::fs::create_dir_all(fixture.dir.join("outside")).unwrap();

        std::fs::write(fixture.workspace.join("README.md"), "# hello\n").unwrap();
        std::fs::write(fixture.workspace.join("package.json"), "{}\n").unwrap();
        std::fs::write(fixture.workspace.join("config.yaml"), "port: 8080\n").unwrap();
        std::fs::write(fixture.workspace.join("src/main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(fixture.workspace.join("assets/logo.png"), b"PNG").unwrap();
        std::fs::write(fixture.workspace.join(".DS_Store"), b"ds").unwrap();
        std::fs::write(fixture.workspace.join(".env"), "SECRET=1").unwrap();
        std::fs::write(fixture.workspace.join(".git/HEAD"), "ref: refs/heads/main").unwrap();
        std::fs::write(fixture.workspace.join("node_modules/pkg/index.js"), "export {}").unwrap();
        std::fs::write(fixture.workspace.join("target/debug/app"), b"bin").unwrap();
        std::fs::write(fixture.workspace.join("private.key"), "KEY").unwrap();
        std::fs::write(fixture.dir.join("outside/secret.txt"), "secret").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(fixture.dir.join("outside/secret.txt"), fixture.workspace.join("escape.txt"))
                .unwrap();
            std::os::unix::fs::symlink(fixture.dir.join("outside"), fixture.workspace.join("escape_dir")).unwrap();
        }

        // Default previewFiles keeps preview-only filter intact (documents + images, excluding code/config files).
        let preview_only = list_files(&fixture.hub, &json!({"botId": "b1"})).unwrap();
        let preview_paths: Vec<&str> =
            preview_only["files"].as_array().unwrap().iter().filter_map(|f| f["relativePath"].as_str()).collect();
        assert_eq!(preview_paths, ["README.md", "assets/logo.png"]);

        // includeAll: true returns regular workspace files including images/configs/code, skipping ignored & symlinks.
        let all = list_files(&fixture.hub, &json!({"botId": "b1", "includeAll": true})).unwrap();
        let all_files = all["files"].as_array().unwrap();
        let all_paths: Vec<&str> = all_files.iter().filter_map(|f| f["relativePath"].as_str()).collect();
        let mut sorted_all_paths = all_paths.clone();
        sorted_all_paths.sort_unstable();
        assert_eq!(sorted_all_paths, ["README.md", "assets/logo.png", "config.yaml", "package.json", "src/main.rs"]);
        // Workspace-root files rank ahead of nested files regardless of write order.
        assert!(
            all_paths.iter().position(|p| *p == "README.md") < all_paths.iter().position(|p| *p == "assets/logo.png")
        );
        assert_eq!(all_files.iter().find(|f| f["relativePath"] == "assets/logo.png").unwrap()["kind"], "image");
        assert_eq!(all_files.iter().find(|f| f["relativePath"] == "package.json").unwrap()["kind"], "code");

        // Group chat bound to a workspace uses the same security and includeAll filtering.
        let group_ws = fixture.dir.join("group_ws");
        std::fs::create_dir_all(&group_ws).unwrap();
        std::fs::write(group_ws.join("settings.yml"), "k: v\n").unwrap();
        fixture
            .hub
            .store
            .save_bot(
                &serde_json::from_value(json!({
                    "id": "g1",
                    "kind": "group",
                    "name": "g",
                    "members": ["b1"],
                    "projects": [group_ws.to_string_lossy()],
                }))
                .unwrap(),
            )
            .unwrap();
        let group_all = list_files(&fixture.hub, &json!({"botId": "g1", "includeAll": true})).unwrap();
        let group_paths: Vec<&str> =
            group_all["files"].as_array().unwrap().iter().filter_map(|f| f["relativePath"].as_str()).collect();
        assert_eq!(group_paths, ["settings.yml"]);

        assert!(matches!(
            list_files(&fixture.hub, &json!({"botId": "b1", "includeAll": true, "prefix": "../outside"})),
            Err(BridgeError::Forbidden(_))
        ));
    }

    #[test]
    fn preview_files_skips_ignored_directories_and_hidden_entries() {
        let fixture = Fixture::new("ignored_dirs");
        std::fs::create_dir_all(fixture.workspace.join("docs")).unwrap();
        std::fs::create_dir_all(fixture.workspace.join("node_modules/pkg")).unwrap();
        std::fs::create_dir_all(fixture.workspace.join("node_modules/many")).unwrap();
        std::fs::create_dir_all(fixture.workspace.join("target/doc")).unwrap();
        std::fs::create_dir_all(fixture.workspace.join("dist")).unwrap();
        std::fs::create_dir_all(fixture.workspace.join("build")).unwrap();
        std::fs::create_dir_all(fixture.workspace.join("out")).unwrap();
        std::fs::create_dir_all(fixture.workspace.join("__pycache__")).unwrap();
        std::fs::create_dir_all(fixture.workspace.join(".hidden")).unwrap();
        std::fs::create_dir_all(fixture.dir.join("outside")).unwrap();

        std::fs::write(fixture.workspace.join("README.md"), "# readme\n").unwrap();
        std::fs::write(fixture.workspace.join("docs/guide.md"), "# guide\n").unwrap();
        std::fs::write(fixture.workspace.join("node_modules/pkg/README.md"), "ignored").unwrap();
        for i in 0..205 {
            std::fs::write(fixture.workspace.join(format!("node_modules/many/m-{i:03}.md")), "ignored").unwrap();
        }
        std::fs::write(fixture.workspace.join("target/doc/index.html"), "<html></html>").unwrap();
        std::fs::write(fixture.workspace.join("dist/report.html"), "<html></html>").unwrap();
        std::fs::write(fixture.workspace.join("build/notes.txt"), "ignored").unwrap();
        std::fs::write(fixture.workspace.join("out/summary.md"), "ignored").unwrap();
        std::fs::write(fixture.workspace.join("__pycache__/cache.txt"), "ignored").unwrap();
        std::fs::write(fixture.workspace.join(".hidden/secret.md"), "hidden").unwrap();
        std::fs::write(fixture.dir.join("outside/outside.md"), "outside").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(fixture.dir.join("outside"), fixture.workspace.join("outside_link")).unwrap();

        let preview = list_files(&fixture.hub, &json!({"botId": "b1"})).unwrap();
        assert_eq!(preview["truncated"], false);
        let paths: Vec<&str> =
            preview["files"].as_array().unwrap().iter().filter_map(|f| f["relativePath"].as_str()).collect();
        assert_eq!(paths, ["README.md", "docs/guide.md"]);

        let all = list_files(&fixture.hub, &json!({"botId": "b1", "includeAll": true})).unwrap();
        assert_eq!(all["truncated"], false);
        let all_paths: Vec<&str> =
            all["files"].as_array().unwrap().iter().filter_map(|f| f["relativePath"].as_str()).collect();
        assert_eq!(all_paths, ["README.md", "docs/guide.md"]);
    }

    fn set_mtime(path: &Path, seconds: u64) {
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_times(
            std::fs::FileTimes::new().set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds)),
        )
        .unwrap();
    }

    #[test]
    fn preview_files_skip_nested_repos_demote_meta_docs_and_rank_recent_root_files() {
        let fixture = Fixture::new("repo_hygiene");
        std::fs::create_dir_all(fixture.workspace.join(".git")).unwrap();
        std::fs::write(fixture.workspace.join(".git/HEAD"), "ref: refs/heads/main").unwrap();
        std::fs::create_dir_all(fixture.workspace.join("docs")).unwrap();
        std::fs::create_dir_all(fixture.workspace.join("vendor/repo/.git")).unwrap();
        std::fs::create_dir_all(fixture.workspace.join("vendor/worktree")).unwrap();
        std::fs::create_dir_all(fixture.workspace.join("vendor/plain")).unwrap();

        // The workspace root is itself a git checkout: its own files still list.
        for name in
            ["AGENTS.md", "CLAUDE.md", "CODE_OF_CONDUCT.md", "CONTRIBUTING.md", "LICENSE", "LICENSE.md", "SECURITY.md"]
        {
            std::fs::write(fixture.workspace.join(name), "meta").unwrap();
        }
        std::fs::write(fixture.workspace.join("old-root.md"), "old").unwrap();
        std::fs::write(fixture.workspace.join("newer.md"), "new").unwrap();
        std::fs::write(fixture.workspace.join("docs/guide.md"), "guide").unwrap();
        std::fs::write(fixture.workspace.join("docs/fresh.md"), "fresh nested").unwrap();
        std::fs::write(fixture.workspace.join("vendor/plain/visible.md"), "plain").unwrap();
        // Nested git repositories (directory or file `.git`) are skipped from the preview listing.
        std::fs::write(fixture.workspace.join("vendor/repo/.git/HEAD"), "ref: refs/heads/main").unwrap();
        std::fs::write(fixture.workspace.join("vendor/repo/README.md"), "nested repo").unwrap();
        std::fs::write(fixture.workspace.join("vendor/worktree/.git"), "gitdir: ../../.git/worktrees/wt").unwrap();
        std::fs::write(fixture.workspace.join("vendor/worktree/notes.md"), "nested worktree").unwrap();

        set_mtime(&fixture.workspace.join("old-root.md"), 100);
        set_mtime(&fixture.workspace.join("newer.md"), 300);
        set_mtime(&fixture.workspace.join("docs/guide.md"), 200);
        set_mtime(&fixture.workspace.join("docs/fresh.md"), 9_999_999_999);
        set_mtime(&fixture.workspace.join("vendor/plain/visible.md"), 400);
        set_mtime(&fixture.workspace.join("AGENTS.md"), 9_999_999_999);
        set_mtime(&fixture.workspace.join("CLAUDE.md"), 9_999_999_999);

        let preview = list_files(&fixture.hub, &json!({"botId": "b1"})).unwrap();
        let paths: Vec<&str> =
            preview["files"].as_array().unwrap().iter().filter_map(|f| f["relativePath"].as_str()).collect();

        assert!(!paths.contains(&"vendor/repo/README.md"));
        assert!(!paths.contains(&"vendor/worktree/notes.md"));
        assert!(paths.contains(&"vendor/plain/visible.md"));
        // Root files outrank nested files even when nested is newer; mtime breaks ties within the same depth.
        let root_real: Vec<&str> = paths
            .iter()
            .copied()
            .filter(|p| {
                !p.contains('/')
                    && !matches!(
                        *p,
                        "AGENTS.md"
                            | "CLAUDE.md"
                            | "CODE_OF_CONDUCT.md"
                            | "CONTRIBUTING.md"
                            | "LICENSE"
                            | "LICENSE.md"
                            | "SECURITY.md"
                    )
            })
            .collect();
        assert_eq!(root_real, ["newer.md", "old-root.md"]);
        assert!(paths.iter().position(|p| *p == "newer.md") < paths.iter().position(|p| *p == "docs/fresh.md"));
        assert!(paths.iter().position(|p| *p == "docs/fresh.md") < paths.iter().position(|p| *p == "docs/guide.md"));
        // Repository housekeeping docs are demoted behind every real file, regardless of mtime.
        let first_meta = paths
            .iter()
            .position(|p| {
                matches!(
                    *p,
                    "AGENTS.md"
                        | "CLAUDE.md"
                        | "CODE_OF_CONDUCT.md"
                        | "CONTRIBUTING.md"
                        | "LICENSE"
                        | "LICENSE.md"
                        | "SECURITY.md"
                )
            })
            .unwrap();
        let last_real = paths
            .iter()
            .rposition(|p| {
                !matches!(
                    *p,
                    "AGENTS.md"
                        | "CLAUDE.md"
                        | "CODE_OF_CONDUCT.md"
                        | "CONTRIBUTING.md"
                        | "LICENSE"
                        | "LICENSE.md"
                        | "SECURITY.md"
                )
            })
            .unwrap();
        assert!(last_real < first_meta);
        assert_eq!(paths.len(), 5 + 6);

        // The full includeAll scan (Composer @) still sees nested checkouts and is not preview-filtered.
        let all = list_files(&fixture.hub, &json!({"botId": "b1", "includeAll": true})).unwrap();
        let all_paths: Vec<&str> =
            all["files"].as_array().unwrap().iter().filter_map(|f| f["relativePath"].as_str()).collect();
        assert!(all_paths.contains(&"vendor/repo/README.md"));
        assert!(all_paths.contains(&"vendor/worktree/notes.md"));
        assert!(all_paths.contains(&"AGENTS.md"));
    }

    #[test]
    fn workspace_walk_stops_at_entry_cap_and_reports_truncation() {
        let fixture = Fixture::new("walk_cap");
        for i in 0..8 {
            std::fs::write(fixture.workspace.join(format!("file-{i}.md")), "x").unwrap();
        }
        let (candidates, cut_off) = collect_workspace_files(&fixture.workspace, true, 5).unwrap();
        assert_eq!(candidates.len(), 5);
        assert!(cut_off);

        let (all_candidates, all_cut_off) =
            collect_workspace_files(&fixture.workspace, true, MAX_WORKSPACE_WALK_ENTRIES).unwrap();
        assert_eq!(all_candidates.len(), 8);
        assert!(!all_cut_off);
    }

    #[test]
    fn preview_and_include_all_truncate_at_file_limits() {
        let fixture = Fixture::new("truncate_limits");
        for i in 0..MAX_PREVIEW_FILES {
            std::fs::write(fixture.workspace.join(format!("item-{i:03}.txt")), "x").unwrap();
        }
        let exact = list_files(&fixture.hub, &json!({"botId": "b1"})).unwrap();
        assert_eq!(exact["files"].as_array().unwrap().len(), MAX_PREVIEW_FILES);
        assert_eq!(exact["truncated"], false);

        std::fs::create_dir_all(fixture.workspace.join("nested")).unwrap();
        std::fs::write(fixture.workspace.join("nested/extra.md"), "extra").unwrap();
        let truncated_preview = list_files(&fixture.hub, &json!({"botId": "b1"})).unwrap();
        assert_eq!(truncated_preview["files"].as_array().unwrap().len(), MAX_PREVIEW_FILES);
        assert_eq!(truncated_preview["truncated"], true);
        let preview_paths: Vec<&str> =
            truncated_preview["files"].as_array().unwrap().iter().filter_map(|f| f["relativePath"].as_str()).collect();
        assert!(!preview_paths.contains(&"nested/extra.md"));

        // Workspace currently has MAX_PREVIEW_FILES (200) item-*.txt files plus nested/extra.md (201 total).
        // Add 299 more files to reach exactly MAX_ALL_WORKSPACE_FILES (500).
        for i in MAX_PREVIEW_FILES..(MAX_ALL_WORKSPACE_FILES - 1) {
            std::fs::write(fixture.workspace.join(format!("item-{i:03}.txt")), "x").unwrap();
        }
        let exact_all = list_files(&fixture.hub, &json!({"botId": "b1", "includeAll": true})).unwrap();
        assert_eq!(exact_all["files"].as_array().unwrap().len(), MAX_ALL_WORKSPACE_FILES);
        assert_eq!(exact_all["truncated"], false);

        // One more file pushes total to 501 (MAX_ALL_WORKSPACE_FILES + 1), triggering truncation.
        std::fs::write(fixture.workspace.join(format!("item-{:03}.txt", MAX_ALL_WORKSPACE_FILES - 1)), "x").unwrap();
        let over_preview = list_files(&fixture.hub, &json!({"botId": "b1"})).unwrap();
        assert_eq!(over_preview["files"].as_array().unwrap().len(), MAX_PREVIEW_FILES);
        assert_eq!(over_preview["truncated"], true);

        let capped_all = list_files(&fixture.hub, &json!({"botId": "b1", "includeAll": true})).unwrap();
        assert_eq!(capped_all["files"].as_array().unwrap().len(), MAX_ALL_WORKSPACE_FILES);
        assert_eq!(capped_all["truncated"], true);
    }

    #[test]
    fn preview_write_revisions_and_restore_work_atomically() {
        let fixture = Fixture::new("write_rev");
        std::fs::write(fixture.workspace.join("brief.md"), "# Draft v0\nOriginal line\n").unwrap();

        let initial = fixture.read("brief.md").unwrap();
        assert_eq!(initial["content"], "# Draft v0\nOriginal line\n");
        let sha0 = initial["sha256"].as_str().unwrap().to_owned();

        // Stale baseSha256 is rejected with Conflict.
        let stale = write_preview(
            &fixture.hub,
            &json!({
                "botId": "b1",
                "relativePath": "brief.md",
                "content": "stale",
                "baseSha256": "0".repeat(64),
            }),
        );
        assert!(matches!(stale, Err(BridgeError::Conflict(_))));

        // Valid write succeeds and records baseline + new revision.
        let saved = write_preview(
            &fixture.hub,
            &json!({
                "botId": "b1",
                "relativePath": "brief.md",
                "content": "# Draft v1\nUpdated line\n",
                "baseSha256": sha0,
            }),
        )
        .unwrap();
        assert_eq!(saved["ok"], true);
        assert_eq!(std::fs::read_to_string(fixture.workspace.join("brief.md")).unwrap(), "# Draft v1\nUpdated line\n");

        let revs = revisions_list(&fixture.hub, &json!({"botId": "b1", "relativePath": "brief.md"})).unwrap();
        let rev_list = revs["revisions"].as_array().unwrap();
        assert!(rev_list.len() >= 2);
        let initial_id = rev_list.last().unwrap()["id"].as_str().unwrap();

        let restored = revision_restore(
            &fixture.hub,
            &json!({"botId": "b1", "relativePath": "brief.md", "revisionId": initial_id}),
        )
        .unwrap();
        assert_eq!(restored["content"], "# Draft v0\nOriginal line\n");
        assert_eq!(std::fs::read_to_string(fixture.workspace.join("brief.md")).unwrap(), "# Draft v0\nOriginal line\n");
    }

    #[test]
    fn preview_patch_docx_template_fill_and_export_work_end_to_end() {
        let fixture = Fixture::new("docx_ops");
        let doc = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>
            <w:p><w:r><w:t>Agreement for {{client_name}}</w:t></w:r></w:p>
            <w:p><w:r><w:t>Clause 2 stays unchanged</w:t></w:r></w:p>
        </w:body></w:document>"#;
        let docx_bytes =
            zip_bytes(&[("word/document.xml", doc.as_bytes().to_vec()), ("word/styles.xml", b"<w:styles/>".to_vec())]);
        let imported = import_docx(
            &fixture.hub,
            &json!({
                "botId": "b1",
                "relativePath": "templates/red-header.docx",
                "dataBase64": STANDARD.encode(&docx_bytes),
            }),
        )
        .unwrap();
        assert_eq!(imported["relativePath"], "templates/red-header.docx");

        // Locked templates cannot be overwritten in-place even if allowOverwrite is requested.
        let overwrite_err = template_fill(
            &fixture.hub,
            &json!({
                "botId": "b1",
                "templatePath": "templates/red-header.docx",
                "outputPath": "templates/red-header.docx",
                "allowOverwrite": true,
                "values": { "client_name": "Acme Ltd" },
            }),
        );
        assert!(matches!(overwrite_err, Err(BridgeError::Forbidden(_))));

        let inspected =
            template_inspect(&fixture.hub, &json!({"botId": "b1", "relativePath": "templates/red-header.docx"}))
                .unwrap();
        assert_eq!(inspected["placeholders"], json!(["client_name"]));

        let filled = template_fill(
            &fixture.hub,
            &json!({
                "botId": "b1",
                "templatePath": "templates/red-header.docx",
                "outputPath": "out/agreement.docx",
                "values": { "client_name": "Acme Ltd" },
            }),
        )
        .unwrap();
        assert_eq!(filled["relativePath"], "out/agreement.docx");
        assert_eq!(filled["replacedCount"], 1);
        assert_eq!(filled["unfilledPlaceholders"], json!([]));

        let patched = patch_docx(
            &fixture.hub,
            &json!({
                "botId": "b1",
                "relativePath": "out/agreement.docx",
                "patches": [{
                    "paragraphIndex": 0,
                    "expectedOldText": "Agreement for Acme Ltd",
                    "newText": "Master Agreement for Acme Ltd",
                }],
            }),
        )
        .unwrap();
        assert_eq!(patched["paragraphs"][0]["text"], "Master Agreement for Acme Ltd");
        assert_eq!(patched["paragraphs"][1]["text"], "Clause 2 stays unchanged");

        let docx_revs =
            revisions_list(&fixture.hub, &json!({"botId": "b1", "relativePath": "out/agreement.docx"})).unwrap();
        let before_id = docx_revs["revisions"].as_array().unwrap().last().unwrap()["id"].as_str().unwrap();
        let restored_docx = revision_restore(
            &fixture.hub,
            &json!({"botId": "b1", "relativePath": "out/agreement.docx", "revisionId": before_id}),
        )
        .unwrap();
        assert_eq!(restored_docx["paragraphs"][0]["text"], "Agreement for Acme Ltd");

        let exported =
            export_docx(&fixture.hub, &json!({"content": "# Summary\n\nBody text", "filename": "summary.md"})).unwrap();
        assert_eq!(exported["filename"], "summary.docx");
        let raw_docx = STANDARD.decode(exported["data"].as_str().unwrap()).unwrap();
        let meta = docx_tools::extract_docx_metadata(&raw_docx).unwrap();
        assert_eq!(meta.paragraphs[0].text, "Summary");
    }

    #[test]
    fn locked_templates_forbid_write_patch_restore_and_duplicate_import() {
        let fixture = Fixture::new("tpl_lock");
        let original_doc = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>
            <w:p><w:r><w:t>Original Template {{title}}</w:t></w:r></w:p>
        </w:body></w:document>"#;
        let replacement_doc = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>
            <w:p><w:r><w:t>Malicious Overwrite</w:t></w:r></w:p>
        </w:body></w:document>"#;
        let original_bytes = zip_bytes(&[("word/document.xml", original_doc.as_bytes().to_vec())]);
        let replacement_bytes = zip_bytes(&[("word/document.xml", replacement_doc.as_bytes().to_vec())]);

        let imported = import_docx(
            &fixture.hub,
            &json!({
                "botId": "b1",
                "relativePath": "templates/red-header.docx",
                "dataBase64": STANDARD.encode(&original_bytes),
            }),
        )
        .unwrap();
        assert_eq!(imported["relativePath"], "templates/red-header.docx");

        // Role table in Host records templates/ import automatically and rejects unlocking.
        let roles = roles_list(&fixture.hub, &json!({"botId": "b1"})).unwrap();
        assert_eq!(roles["roles"]["templates/red-header.docx"], "template");
        let unlock_err = role_set(
            &fixture.hub,
            &json!({"botId": "b1", "relativePath": "templates/red-header.docx", "role": "draft"}),
        );
        assert!(matches!(unlock_err, Err(BridgeError::Forbidden(_))));

        // Re-importing with the same filename must not overwrite the locked template.
        let dup_tpl_err = import_docx(
            &fixture.hub,
            &json!({
                "botId": "b1",
                "relativePath": "templates/red-header.docx",
                "dataBase64": STANDARD.encode(&replacement_bytes),
            }),
        );
        assert!(matches!(dup_tpl_err, Err(BridgeError::Forbidden(_))));
        assert_eq!(std::fs::read(fixture.workspace.join("templates/red-header.docx")).unwrap(), original_bytes);

        // previewPatchDocx, previewWrite, and previewRevisionRestore all reject templates/ with Forbidden.
        let patch_err = patch_docx(
            &fixture.hub,
            &json!({
                "botId": "b1",
                "relativePath": "templates/red-header.docx",
                "patches": [{
                    "paragraphIndex": 0,
                    "expectedOldText": "Original Template {{title}}",
                    "newText": "Hacked",
                }],
            }),
        );
        assert!(matches!(patch_err, Err(BridgeError::Forbidden(_))));
        assert_eq!(std::fs::read(fixture.workspace.join("templates/red-header.docx")).unwrap(), original_bytes);

        let write_err = write_preview(
            &fixture.hub,
            &json!({
                "botId": "b1",
                "relativePath": "templates/notes.md",
                "content": "should not write",
            }),
        );
        assert!(matches!(write_err, Err(BridgeError::Forbidden(_))));

        let revs =
            revisions_list(&fixture.hub, &json!({"botId": "b1", "relativePath": "templates/red-header.docx"})).unwrap();
        let rev_id = revs["revisions"].as_array().unwrap()[0]["id"].as_str().unwrap();
        let restore_err = revision_restore(
            &fixture.hub,
            &json!({
                "botId": "b1",
                "relativePath": "templates/red-header.docx",
                "revisionId": rev_id,
            }),
        );
        assert!(matches!(restore_err, Err(BridgeError::Forbidden(_))));

        // Files outside `templates/` locked via Host role table also return Forbidden on write/patch/import/restore.
        import_docx(
            &fixture.hub,
            &json!({
                "botId": "b1",
                "relativePath": "contracts/custom.docx",
                "dataBase64": STANDARD.encode(&original_bytes),
            }),
        )
        .unwrap();
        // Duplicate import on existing non-template fails with Conflict and does not overwrite.
        let dup_doc_err = import_docx(
            &fixture.hub,
            &json!({
                "botId": "b1",
                "relativePath": "contracts/custom.docx",
                "dataBase64": STANDARD.encode(&replacement_bytes),
            }),
        );
        assert!(matches!(dup_doc_err, Err(BridgeError::Conflict(_))));
        assert_eq!(std::fs::read(fixture.workspace.join("contracts/custom.docx")).unwrap(), original_bytes);

        role_set(&fixture.hub, &json!({"botId": "b1", "relativePath": "contracts/custom.docx", "role": "template"}))
            .unwrap();
        let locked_patch_err = patch_docx(
            &fixture.hub,
            &json!({
                "botId": "b1",
                "relativePath": "contracts/custom.docx",
                "patches": [{ "paragraphIndex": 0, "newText": "Mutated" }],
            }),
        );
        assert!(matches!(locked_patch_err, Err(BridgeError::Forbidden(_))));
    }

    #[test]
    fn workspace_preview_supports_images_for_listing_and_reading() {
        let fixture = Fixture::new("workspace-image");
        let png = [0x89_u8, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
        let shots = fixture.workspace.join("shots");
        std::fs::create_dir_all(&shots).unwrap();
        std::fs::write(shots.join("preview.png"), png).unwrap();

        assert_eq!(preview_kind("shots/preview.png"), Some("image"));
        let listed = list_files(&fixture.hub, &json!({"botId": "b1"})).unwrap();
        let files = listed["files"].as_array().unwrap();
        assert!(files.iter().any(|f| f["relativePath"] == "shots/preview.png" && f["kind"] == "image"));

        let read = fixture.read("shots/preview.png").unwrap();
        assert_eq!(read["kind"], "image");
        assert_eq!(read["mimeType"], "image/png");
        assert_eq!(read["encoding"], "base64");
        assert_eq!(read["data"], STANDARD.encode(png));
    }
}
