//! Controlled workspace reads for the desktop preview workbench.

use crate::api::devices::Caller;
use crate::api::str_arg;
use crate::hub::Hub;
use crate::network::workspace_proxy::validate_group_workspace_dir;
use crate::plugins::bridge::{
    BridgeError, MAX_WORKSPACE_TEXT_BYTES, is_sensitive_name, parse_workspace_rel_parts,
    resolve_existing_workspace_path,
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
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use zip::ZipArchive;

pub(super) const MAX_PREVIEW_PDF_BYTES: usize = 16 * 1024 * 1024;
pub(super) const MAX_PREVIEW_XLSX_BYTES: usize = 16 * 1024 * 1024;
pub(super) const MAX_PREVIEW_DOCX_BYTES: usize = 16 * 1024 * 1024;
pub(super) const MAX_PREVIEW_RAW_BYTES: usize = 90 * 1024 * 1024;
const MAX_PREVIEW_FILES: usize = 200;
const MAX_ALL_WORKSPACE_FILES: usize = 500;
const MAX_PREVIEW_UNCOMPRESSED_BYTES: u64 = 32 * 1024 * 1024;
const MAX_PREVIEW_SHEETS: usize = 32;
const MAX_PREVIEW_ROWS: usize = 500;
const MAX_PREVIEW_COLUMNS: usize = 64;
const MAX_PREVIEW_CELL_CHARS: usize = 2_000;

/// Guest-only preview methods. They read this computer's bound workspace and never enter the chat's
/// upload store, so a document cannot be opened by guessing another message's attachment id.
pub fn call(hub: &Arc<Hub>, caller: &Caller, method: &str, body: &Value) -> Result<Option<Value>> {
    if !matches!(caller, Caller::Local) {
        return Ok(None);
    }
    match method {
        "previewFiles" => Ok(list_files(hub, body).map(Some)?),
        "previewRead" => Ok(read_preview(hub, body).map(Some)?),
        "previewRaw" => Ok(read_raw_preview(hub, body).map(Some)?),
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

pub(super) fn preview_kind(name: &str) -> Option<&'static str> {
    let extension =
        Path::new(name).extension().and_then(|value| value.to_str()).unwrap_or_default().to_ascii_lowercase();
    if matches!(extension.as_str(), "xlsx" | "xls") {
        Some("sheet")
    } else if extension == "pdf" {
        Some("pdf")
    } else if extension == "docx" {
        Some("docx")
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
    let mut truncated = false;
    let mut files = Vec::new();
    let mut dirs = VecDeque::from([(start, parts, 0_usize)]);
    'walk: while let Some((dir, parent, depth)) = dirs.pop_front() {
        let mut entries: Vec<_> =
            std::fs::read_dir(&dir).map_err(|e| BridgeError::Internal(e.into()))?.flatten().collect();
        entries.sort_by_key(std::fs::DirEntry::file_name);
        for entry in entries {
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
                if is_ignored_workspace_dir(&name) {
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
                    if files.len() >= limit {
                        truncated = true;
                        break 'walk;
                    }
                    files.push(json!({
                        "name": name,
                        "relativePath": rel.join("/"),
                        "kind": kind,
                        "size": meta.len(),
                    }));
                }
            }
        }
    }
    files.sort_by(|left, right| {
        left["name"]
            .as_str()
            .cmp(&right["name"].as_str())
            .then_with(|| left["relativePath"].as_str().cmp(&right["relativePath"].as_str()))
    });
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

fn read_preview(hub: &Hub, body: &Value) -> std::result::Result<Value, BridgeError> {
    let (path, parts, name) = local_target(hub, body)?;
    let relative_path = parts.join("/");
    if text_kind(&name).is_some() {
        let bytes = guarded_read(&path, MAX_WORKSPACE_TEXT_BYTES, "text file")?;
        let content =
            String::from_utf8(bytes).map_err(|_| BridgeError::BadRequest("file is not valid UTF-8 text".into()))?;
        return Ok(json!({
            "relativePath": relative_path,
            "kind": text_kind(&name).unwrap_or("document"),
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
        return Ok(json!({
            "relativePath": relative_path,
            "kind": "docx",
            "encoding": "base64",
            "data": STANDARD.encode(bytes),
        }));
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
        let content =
            String::from_utf8(bytes).map_err(|_| BridgeError::BadRequest("file is not valid UTF-8 text".into()))?;
        return Ok(json!({
            "relativePath": relative_path,
            "kind": "document",
            "content": content,
        }));
    }
    Err(BridgeError::BadRequest("unsupported preview file type".into()))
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

    #[test]
    fn guest_callers_cannot_preview_workspace_files() {
        let fixture = Fixture::new("guest");
        let caller = Caller::Device { key: "phone".into(), scopes: vec![] };
        assert!(call(&fixture.hub, &caller, "previewFiles", &json!({"botId": "b1"})).unwrap().is_none());
        assert!(
            call(&fixture.hub, &caller, "previewRead", &json!({"botId": "b1", "relativePath": "a.md"}))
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

        // Default previewFiles keeps preview-only filter intact.
        let preview_only = list_files(&fixture.hub, &json!({"botId": "b1"})).unwrap();
        let preview_paths: Vec<&str> =
            preview_only["files"].as_array().unwrap().iter().filter_map(|f| f["relativePath"].as_str()).collect();
        assert_eq!(preview_paths, ["README.md"]);

        // includeAll: true returns regular workspace files including images/configs/code, skipping ignored & symlinks.
        let all = list_files(&fixture.hub, &json!({"botId": "b1", "includeAll": true})).unwrap();
        let all_files = all["files"].as_array().unwrap();
        let all_paths: Vec<&str> = all_files.iter().filter_map(|f| f["relativePath"].as_str()).collect();
        assert_eq!(all_paths, ["README.md", "config.yaml", "assets/logo.png", "src/main.rs", "package.json"]);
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
        let preview_paths: Vec<&str> = truncated_preview["files"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|f| f["relativePath"].as_str())
            .collect();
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
        std::fs::write(
            fixture.workspace.join(format!("item-{:03}.txt", MAX_ALL_WORKSPACE_FILES - 1)),
            "x",
        )
        .unwrap();
        let over_preview = list_files(&fixture.hub, &json!({"botId": "b1"})).unwrap();
        assert_eq!(over_preview["files"].as_array().unwrap().len(), MAX_PREVIEW_FILES);
        assert_eq!(over_preview["truncated"], true);

        let capped_all = list_files(&fixture.hub, &json!({"botId": "b1", "includeAll": true})).unwrap();
        assert_eq!(capped_all["files"].as_array().unwrap().len(), MAX_ALL_WORKSPACE_FILES);
        assert_eq!(capped_all["truncated"], true);
    }
}
