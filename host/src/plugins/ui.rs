//! Deterministic plugin UI bundle hashing and confined static asset serving.

use super::manifest::{posix_rel, validate_rel_path};
use anyhow::{Context, Result, anyhow, bail, ensure};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fmt::Write as _;
use std::io::Read as _;
use std::path::{Path, PathBuf};

pub const CACHE_CONTROL_IMMUTABLE: &str = "public, max-age=31536000, immutable";
pub const MAX_UI_FILE_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_UI_BUNDLE_BYTES: u64 = 64 * 1024 * 1024;
const HASH_CHUNK_BYTES: usize = 64 * 1024;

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
    PayloadTooLarge(String),
    Internal(anyhow::Error),
}

impl std::fmt::Display for UiAssetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidPath(msg) | Self::ForbiddenPath(msg) | Self::NotFound(msg) | Self::PayloadTooLarge(msg) => {
                f.write_str(msg)
            }
            Self::Internal(err) => write!(f, "{err:#}"),
        }
    }
}

impl std::error::Error for UiAssetError {}

/// Computes a deterministic SHA-256 hex digest over sorted relative paths and contents in `canon_ui_dir`,
/// streaming files in chunks and enforcing [`MAX_UI_FILE_BYTES`] and [`MAX_UI_BUNDLE_BYTES`].
pub fn compute_bundle_hash(canon_ui_dir: &Path, canon_plugin_dir: &Path) -> Result<String> {
    compute_bundle_hash_with_limits(canon_ui_dir, canon_plugin_dir, MAX_UI_FILE_BYTES, MAX_UI_BUNDLE_BYTES)
}

fn compute_bundle_hash_with_limits(
    canon_ui_dir: &Path,
    canon_plugin_dir: &Path,
    max_file_bytes: u64,
    max_bundle_bytes: u64,
) -> Result<String> {
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    let mut visited_dirs: HashSet<PathBuf> = HashSet::new();
    visited_dirs.insert(canon_ui_dir.to_path_buf());
    let mut collected_total: u64 = 0;
    collect_files(
        canon_ui_dir,
        canon_ui_dir,
        canon_plugin_dir,
        max_file_bytes,
        max_bundle_bytes,
        &mut collected_total,
        &mut visited_dirs,
        &mut files,
    )?;
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; HASH_CHUNK_BYTES];
    let mut streamed_total: u64 = 0;
    for (rel, path) in files {
        let meta = std::fs::metadata(&path).with_context(|| format!("inspecting UI asset {}", path.display()))?;
        let expected_len = meta.len();
        ensure!(
            expected_len <= max_file_bytes,
            "UI asset {} ({expected_len} bytes) exceeds max file limit ({max_file_bytes} bytes)",
            path.display()
        );
        hasher.update(rel.as_bytes());
        hasher.update(b"\0");
        hasher.update(expected_len.to_le_bytes());

        let mut file = std::fs::File::open(&path).with_context(|| format!("opening UI asset {}", path.display()))?;
        let mut file_read: u64 = 0;
        loop {
            let n = file.read(&mut buf).with_context(|| format!("reading UI asset {}", path.display()))?;
            if n == 0 {
                break;
            }
            let chunk_len = u64::try_from(n).unwrap_or(u64::MAX);
            file_read = file_read.checked_add(chunk_len).ok_or_else(|| anyhow!("UI asset size overflow"))?;
            ensure!(
                file_read <= max_file_bytes,
                "UI asset {} exceeds max file limit ({max_file_bytes} bytes)",
                path.display()
            );
            streamed_total = streamed_total.checked_add(chunk_len).ok_or_else(|| anyhow!("UI bundle size overflow"))?;
            ensure!(streamed_total <= max_bundle_bytes, "UI bundle exceeds max total size ({max_bundle_bytes} bytes)");
            hasher.update(&buf[..n]);
        }
        ensure!(file_read == expected_len, "UI asset {} changed concurrently while hashing", path.display());
        hasher.update(b"\0");
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    Ok(hex)
}

#[allow(
    clippy::too_many_arguments,
    reason = "internal recursive walker carrying confinement roots and cumulative limits"
)]
fn collect_files(
    dir: &Path,
    canon_ui_dir: &Path,
    canon_plugin_dir: &Path,
    max_file_bytes: u64,
    max_bundle_bytes: u64,
    total_bytes: &mut u64,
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
                collect_files(
                    &canon,
                    canon_ui_dir,
                    canon_plugin_dir,
                    max_file_bytes,
                    max_bundle_bytes,
                    total_bytes,
                    visited_dirs,
                    out,
                )?;
            }
        } else if target_meta.is_file() {
            let file_size = target_meta.len();
            ensure!(
                file_size <= max_file_bytes,
                "UI asset {} ({file_size} bytes) exceeds max file limit ({max_file_bytes} bytes)",
                path.display()
            );
            *total_bytes = total_bytes.checked_add(file_size).ok_or_else(|| anyhow!("UI bundle size overflow"))?;
            ensure!(*total_bytes <= max_bundle_bytes, "UI bundle exceeds max total size ({max_bundle_bytes} bytes)");
            let rel_path = path.strip_prefix(canon_ui_dir).with_context(|| "computing UI relative path")?;
            out.push((posix_rel(rel_path), canon));
        }
    }
    Ok(())
}

/// Safely reads one UI asset from `canon_ui_dir`, enforcing hash equality, lexical sanity,
/// symlink confinement, and [`MAX_UI_FILE_BYTES`] size bounds.
pub fn read_asset(
    canon_ui_dir: &Path,
    canon_plugin_dir: &Path,
    active_hash: &str,
    default_entry: &str,
    requested_hash: &str,
    requested_path: &str,
) -> Result<UiAsset, UiAssetError> {
    read_asset_with_limit(
        canon_ui_dir,
        canon_plugin_dir,
        active_hash,
        default_entry,
        requested_hash,
        requested_path,
        MAX_UI_FILE_BYTES,
    )
}

fn read_asset_with_limit(
    canon_ui_dir: &Path,
    canon_plugin_dir: &Path,
    active_hash: &str,
    default_entry: &str,
    requested_hash: &str,
    requested_path: &str,
    max_file_bytes: u64,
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
    if meta.len() > max_file_bytes {
        return Err(UiAssetError::PayloadTooLarge(format!(
            "UI asset exceeds maximum allowed size ({max_file_bytes} bytes)"
        )));
    }
    let file = std::fs::File::open(&canon_file).map_err(|e| UiAssetError::Internal(e.into()))?;
    let initial_cap = usize::try_from(meta.len().min(max_file_bytes)).unwrap_or(0);
    let mut bytes = Vec::with_capacity(initial_cap);
    file.take(max_file_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| UiAssetError::Internal(e.into()))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > max_file_bytes {
        return Err(UiAssetError::PayloadTooLarge(format!(
            "UI asset exceeds maximum allowed size ({max_file_bytes} bytes)"
        )));
    }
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

    #[test]
    fn oversize_single_file_and_cumulative_bundle_are_rejected() {
        let root = std::env::temp_dir().join(format!("codync-ui-limit-{}", Uuid::new_v4()));
        let ui = root.join("ui");
        fs::create_dir_all(&ui).unwrap();
        fs::write(ui.join("index.html"), "<h1>ok</h1>").unwrap();

        let canon_root = fs::canonicalize(&root).unwrap();
        let canon_ui = fs::canonicalize(&ui).unwrap();
        let ok_hash = compute_bundle_hash(&canon_ui, &canon_root).unwrap();

        // 1. Single sparse file > MAX_UI_FILE_BYTES (16 MiB) is rejected without unbounded read.
        let huge_path = ui.join("huge.bin");
        let huge = fs::File::create(&huge_path).unwrap();
        huge.set_len(MAX_UI_FILE_BYTES + 1).unwrap();
        assert!(compute_bundle_hash(&canon_ui, &canon_root).is_err());
        assert!(matches!(
            read_asset(&canon_ui, &canon_root, &ok_hash, "index.html", &ok_hash, "huge.bin"),
            Err(UiAssetError::PayloadTooLarge(_))
        ));
        fs::remove_file(&huge_path).unwrap();

        // 2. Multiple sparse files each <= 16 MiB totaling > MAX_UI_BUNDLE_BYTES (64 MiB) are rejected.
        for idx in 0..5 {
            let chunk = fs::File::create(ui.join(format!("part-{idx}.bin"))).unwrap();
            chunk.set_len(15 * 1024 * 1024).unwrap();
        }
        assert!(compute_bundle_hash(&canon_ui, &canon_root).is_err());

        // 3. Also verify bounded read/hash with small concrete limits on real written bytes.
        let small_root = root.join("small");
        let small_ui = small_root.join("ui");
        fs::create_dir_all(&small_ui).unwrap();
        fs::write(small_ui.join("a.bin"), vec![b'a'; 200]).unwrap();
        let canon_small_root = fs::canonicalize(&small_root).unwrap();
        let canon_small_ui = fs::canonicalize(&small_ui).unwrap();
        assert!(compute_bundle_hash_with_limits(&canon_small_ui, &canon_small_root, 128, 1024).is_err());
        let h_small = compute_bundle_hash_with_limits(&canon_small_ui, &canon_small_root, 256, 256).unwrap();
        assert!(matches!(
            read_asset_with_limit(&canon_small_ui, &canon_small_root, &h_small, "a.bin", &h_small, "a.bin", 128),
            Err(UiAssetError::PayloadTooLarge(_))
        ));

        fs::remove_dir_all(&root).unwrap();
    }
}
