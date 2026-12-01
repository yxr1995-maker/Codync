//! Deterministic plugin UI bundle hashing and confined static asset serving.

use super::manifest::{posix_rel, validate_rel_path};
use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

pub const CACHE_CONTROL_IMMUTABLE: &str = "public, max-age=31536000, immutable";

#[derive(Debug)]
pub struct UiAsset {
    pub content_type: &'static str,
    pub cache_control: &'static str,
    pub bytes: Vec<u8>,
}

#[derive(Debug)]
pub enum UiAssetError {
    InvalidPath(String),
    ForbiddenPath(String),
    NotFound(String),
    Internal(anyhow::Error),
}

impl std::fmt::Display for UiAssetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidPath(msg) | Self::ForbiddenPath(msg) | Self::NotFound(msg) => f.write_str(msg),
            Self::Internal(err) => write!(f, "{err:#}"),
        }
    }
}

impl std::error::Error for UiAssetError {}

/// Computes a deterministic SHA-256 hex digest over sorted relative paths and contents in `canon_ui_dir`.
pub fn compute_bundle_hash(canon_ui_dir: &Path, canon_plugin_dir: &Path) -> Result<String> {
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    let mut visited_dirs: HashSet<PathBuf> = HashSet::new();
    visited_dirs.insert(canon_ui_dir.to_path_buf());
    collect_files(canon_ui_dir, canon_ui_dir, canon_plugin_dir, &mut visited_dirs, &mut files)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut hasher = Sha256::new();
    for (rel, path) in files {
        let bytes = std::fs::read(&path).with_context(|| format!("reading UI asset {}", path.display()))?;
        hasher.update(rel.as_bytes());
        hasher.update(b"\0");
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(&bytes);
        hasher.update(b"\0");
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    Ok(hex)
}

fn collect_files(
    dir: &Path,
    canon_ui_dir: &Path,
    canon_plugin_dir: &Path,
    visited_dirs: &mut HashSet<PathBuf>,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<()> {
    for entry in std::fs::read_dir(dir).with_context(|| format!("reading UI directory {}", dir.display()))? {
        let entry = entry?;
        let path = entry.path();
        let meta = std::fs::symlink_metadata(&path)?;
        let is_symlink = meta.file_type().is_symlink();
        let canon = std::fs::canonicalize(&path).with_context(|| format!("resolving UI path {}", path.display()))?;
        ensure!(
            canon.starts_with(canon_ui_dir) && canon.starts_with(canon_plugin_dir),
            "UI asset {} escapes ui directory",
            path.display()
        );
        let target_meta = std::fs::metadata(&canon)?;
        if target_meta.is_dir() {
            if is_symlink {
                bail!("directory symlink inside UI bundle is not allowed: {}", path.display());
            }
            if visited_dirs.insert(canon.clone()) {
                collect_files(&canon, canon_ui_dir, canon_plugin_dir, visited_dirs, out)?;
            }
        } else if target_meta.is_file() {
            let rel_path = path.strip_prefix(canon_ui_dir).with_context(|| "computing UI relative path")?;
            out.push((posix_rel(rel_path), canon));
        }
    }
    Ok(())
}

/// Safely reads one UI asset from `canon_ui_dir`, enforcing hash equality, lexical sanity, and symlink confinement.
pub fn read_asset(
    canon_ui_dir: &Path,
    canon_plugin_dir: &Path,
    active_hash: &str,
    default_entry: &str,
    requested_hash: &str,
    requested_path: &str,
) -> Result<UiAsset, UiAssetError> {
    if requested_hash.is_empty() || requested_hash != active_hash {
        return Err(UiAssetError::NotFound("plugin UI bundle hash is missing or stale".into()));
    }

    let trimmed = requested_path.trim_start_matches('/');
    let rel_str = if trimmed.is_empty() { default_entry } else { trimmed };
    let lower = rel_str.to_ascii_lowercase();
    if rel_str.contains("..")
        || rel_str.contains('\\')
        || rel_str.contains('\0')
        || lower.contains("%2e")
        || lower.contains("%5c")
        || lower.contains("%00")
    {
        return Err(UiAssetError::InvalidPath("invalid UI asset path".into()));
    }
    let rel = validate_rel_path(rel_str, "path").map_err(|e| UiAssetError::InvalidPath(format!("{e:#}")))?;

    // Walk component-by-component to catch any intermediate or leaf symlink escaping `canon_ui_dir`.
    let mut cursor = canon_ui_dir.to_path_buf();
    for component in rel.components() {
        cursor.push(component);
        match std::fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                let is_symlink = meta.file_type().is_symlink();
                match std::fs::canonicalize(&cursor) {
                    Ok(canon) => {
                        if !canon.starts_with(canon_ui_dir) || !canon.starts_with(canon_plugin_dir) {
                            return Err(UiAssetError::ForbiddenPath("UI asset path escapes plugin directory".into()));
                        }
                    }
                    Err(err) if is_symlink => {
                        return Err(UiAssetError::ForbiddenPath(format!("forbidden UI symlink: {err}")));
                    }
                    Err(err) => return Err(UiAssetError::Internal(err.into())),
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(UiAssetError::NotFound("UI asset not found".into()));
            }
            Err(err) => return Err(UiAssetError::Internal(err.into())),
        }
    }

    let canon_file = std::fs::canonicalize(&cursor).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            UiAssetError::NotFound("UI asset not found".into())
        } else {
            UiAssetError::Internal(err.into())
        }
    })?;
    if !canon_file.starts_with(canon_ui_dir) || !canon_file.starts_with(canon_plugin_dir) {
        return Err(UiAssetError::ForbiddenPath("UI asset path escapes plugin directory".into()));
    }
    let meta = std::fs::metadata(&canon_file).map_err(|e| UiAssetError::Internal(e.into()))?;
    if !meta.is_file() {
        return Err(UiAssetError::NotFound("UI asset is not a regular file".into()));
    }
    let bytes = std::fs::read(&canon_file).map_err(|e| UiAssetError::Internal(e.into()))?;
    Ok(UiAsset { content_type: mime_type(&canon_file), cache_control: CACHE_CONTROL_IMMUTABLE, bytes })
}

fn mime_type(path: &Path) -> &'static str {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
    match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "wasm" => "application/wasm",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use uuid::Uuid;

    #[test]
    fn bundle_hash_is_deterministic_and_changes_on_content_edit() {
        let root = std::env::temp_dir().join(format!("codync-ui-{}", Uuid::new_v4()));
        let ui = root.join("ui");
        fs::create_dir_all(ui.join("assets")).unwrap();
        fs::write(ui.join("index.html"), "<html>v1</html>").unwrap();
        fs::write(ui.join("assets/app.js"), "console.log(1);").unwrap();

        let canon_root = fs::canonicalize(&root).unwrap();
        let canon_ui = fs::canonicalize(&ui).unwrap();
        let h1 = compute_bundle_hash(&canon_ui, &canon_root).unwrap();
        let h2 = compute_bundle_hash(&canon_ui, &canon_root).unwrap();
        assert_eq!(h1, h2);
        assert_eq!(h1.len(), 64);

        let asset = read_asset(&canon_ui, &canon_root, &h1, "index.html", &h1, "assets/app.js").unwrap();
        assert_eq!(asset.content_type, "application/javascript; charset=utf-8");
        assert_eq!(asset.cache_control, CACHE_CONTROL_IMMUTABLE);
        assert_eq!(asset.bytes, b"console.log(1);");

        // Stale hash returns NotFound.
        assert!(matches!(
            read_asset(&canon_ui, &canon_root, &h1, "index.html", "0000", "index.html"),
            Err(UiAssetError::NotFound(_))
        ));
        // Lexical traversal returns InvalidPath.
        assert!(matches!(
            read_asset(&canon_ui, &canon_root, &h1, "index.html", &h1, "../secret.txt"),
            Err(UiAssetError::InvalidPath(_))
        ));

        fs::write(ui.join("index.html"), "<html>v2</html>").unwrap();
        let h3 = compute_bundle_hash(&canon_ui, &canon_root).unwrap();
        assert_ne!(h1, h3);

        #[cfg(unix)]
        {
            let secret = root.join("secret.txt");
            fs::write(&secret, "top-secret").unwrap();
            std::os::unix::fs::symlink(&secret, ui.join("leak.txt")).unwrap();
            assert!(matches!(
                read_asset(&canon_ui, &canon_root, &h3, "index.html", &h3, "leak.txt"),
                Err(UiAssetError::ForbiddenPath(_))
            ));
            assert!(compute_bundle_hash(&canon_ui, &canon_root).is_err());
        }

        fs::remove_dir_all(&root).unwrap();
    }
}
