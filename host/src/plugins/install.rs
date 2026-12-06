//! Safe, transaction-staged plugin package installation (`LOCAL_ONLY`, GitHub whitelist + local dirs).

use super::bridge::BridgeError;
use super::bundle::{self, BundleRollbackToken};
use super::manifest::{self, VerifiedManifest, validate_plugin_id, validate_rel_path};
use super::{PluginEntry, PluginManager, PluginState, PluginSummary, PluginsSnapshot, refresh_entry_manifest};
use crate::LockExt as _;
use crate::hub::Hub;
use crate::store::{PluginKvRecord, Store};
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::io::{Cursor, Read as _};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;
use zip::ZipArchive;

const MAX_ARCHIVE_BYTES: usize = 32 * 1024 * 1024;
const MAX_PLUGIN_BYTES: u64 = 100 * 1024 * 1024;
const MAX_PLUGIN_FILES: usize = 2_000;
const MAX_WALK_DEPTH: usize = 32;
const GITHUB_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, Default, serde::Deserialize)]
pub struct InstallPluginRequest {
    pub source: String,
    pub subpath: Option<String>,
    pub overwrite: bool,
    pub enable: bool,
    /// `"install"` (default, backward compatible) or `"preview"` (no writes at all).
    #[serde(default)]
    pub action: Option<InstallAction>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InstallAction {
    #[default]
    Install,
    Preview,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallPluginResult {
    /// Present only for `action == "preview"`; no writes happen in that case.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<PluginSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<PluginsSnapshot>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GitHubSource {
    pub(crate) owner: String,
    pub(crate) repo: String,
    pub(crate) branch: Option<String>,
    pub(crate) subpath: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ParsedSource {
    GitHub(GitHubSource),
    Local { root: PathBuf, subpath: Option<PathBuf> },
}

fn default_rename_dir(from: &Path, to: &Path) -> Result<()> {
    std::fs::rename(from, to).with_context(|| format!("renaming {} -> {}", from.display(), to.display()))
}

fn default_remove_dir(path: &Path) -> Result<()> {
    std::fs::remove_dir_all(path).with_context(|| format!("removing directory {}", path.display()))
}

fn remove_dir_if_exists<R>(path: &Path, remove_dir: &mut R) -> Result<()>
where
    R: FnMut(&Path) -> Result<()>,
{
    match std::fs::symlink_metadata(path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).with_context(|| format!("inspecting directory {}", path.display())),
        Ok(_) => remove_dir(path),
    }
}

type PostSwapCheckFn<'a> = Box<dyn FnMut(&Path) -> Result<()> + Send + 'a>;
type ReadPluginsStateFn<'a> = Box<dyn FnMut(&Store, &str) -> Result<Option<PluginKvRecord>> + Send + 'a>;
type WritePluginsStateFn<'a> = Box<dyn FnMut(&Store, &str, bool) -> Result<PluginKvRecord> + Send + 'a>;
type RestorePluginsStateFn<'a> = Box<dyn FnMut(&Store, &str, Option<&PluginKvRecord>) -> Result<()> + Send + 'a>;
type RenameDirFn<'a> = Box<dyn FnMut(&Path, &Path) -> Result<()> + Send + 'a>;
type RemoveDirFn<'a> = Box<dyn FnMut(&Path) -> Result<()> + Send + 'a>;

pub(crate) struct InstallOps<'a> {
    pub(crate) post_swap_check: PostSwapCheckFn<'a>,
    pub(crate) post_register_check: PostSwapCheckFn<'a>,
    pub(crate) read_plugins_state: ReadPluginsStateFn<'a>,
    pub(crate) write_plugins_state: WritePluginsStateFn<'a>,
    pub(crate) restore_plugins_state: RestorePluginsStateFn<'a>,
    pub(crate) rename_dir: RenameDirFn<'a>,
    pub(crate) remove_dir: RemoveDirFn<'a>,
}

impl<'a> InstallOps<'a> {
    fn real_with_post_swap<V>(mut post_swap_check: V) -> Self
    where
        V: FnMut(&Path) -> Result<()> + Send + 'a,
    {
        Self {
            post_swap_check: Box::new(move |dir| post_swap_check(dir)),
            post_register_check: Box::new(|_| Ok(())),
            read_plugins_state: Box::new(|store, plugin_id| Ok(store.plugins_state()?.plugins.get(plugin_id).cloned())),
            write_plugins_state: Box::new(|store, plugin_id, enable| {
                let (kv, _) = store.update_plugins_state(|state| {
                    state.plugins.insert(plugin_id.to_owned(), PluginKvRecord { enabled: enable, crash_count: 0 });
                    true
                })?;
                Ok(kv.plugins.get(plugin_id).cloned().unwrap_or_default())
            }),
            restore_plugins_state: Box::new(|store, plugin_id, prev_record| {
                store.update_plugins_state(|state| {
                    match prev_record {
                        Some(prev) => {
                            state.plugins.insert(plugin_id.to_owned(), prev.clone());
                        }
                        None => {
                            state.plugins.remove(plugin_id);
                        }
                    }
                    true
                })?;
                Ok(())
            }),
            rename_dir: Box::new(default_rename_dir),
            remove_dir: Box::new(default_remove_dir),
        }
    }
}

struct StagingGuard {
    path: PathBuf,
    active: bool,
}

impl StagingGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, active: true }
    }

    fn is_active(&self) -> bool {
        self.active
    }

    fn disarm(&mut self) {
        self.active = false;
    }

    fn cleanup_with<R>(&mut self, remove_dir: &mut R) -> Result<()>
    where
        R: FnMut(&Path) -> Result<()>,
    {
        if !self.active {
            return Ok(());
        }
        self.active = false;
        remove_dir_if_exists(&self.path, remove_dir)
            .with_context(|| format!("cleaning up staging directory {}", self.path.display()))
    }
}

impl Drop for StagingGuard {
    fn drop(&mut self) {
        if let Err(err) = self.cleanup_with(&mut default_remove_dir) {
            tracing::warn!(path = %self.path.display(), error = %format!("{err:#}"), "failed to clean up staging directory on drop");
        }
    }
}

struct BackupGuard {
    backup_path: PathBuf,
    target_dir: PathBuf,
    active: bool,
}

impl BackupGuard {
    fn new(backup_path: PathBuf, target_dir: PathBuf) -> Self {
        Self { backup_path, target_dir, active: true }
    }

    fn rollback_with<Rn, Rm>(&mut self, rename_dir: &mut Rn, remove_dir: &mut Rm) -> Result<()>
    where
        Rn: FnMut(&Path, &Path) -> Result<()>,
        Rm: FnMut(&Path) -> Result<()>,
    {
        if !self.active {
            return Ok(());
        }
        self.active = false;
        remove_dir_if_exists(&self.target_dir, remove_dir)
            .with_context(|| format!("removing partial plugin directory {}", self.target_dir.display()))?;
        rename_dir(&self.backup_path, &self.target_dir).with_context(|| {
            format!("restoring plugin backup {} -> {}", self.backup_path.display(), self.target_dir.display())
        })?;
        Ok(())
    }

    fn commit_with<Rm>(&mut self, remove_dir: &mut Rm) -> Result<()>
    where
        Rm: FnMut(&Path) -> Result<()>,
    {
        if !self.active {
            return Ok(());
        }
        self.active = false;
        remove_dir_if_exists(&self.backup_path, remove_dir)
            .with_context(|| format!("removing backup directory {}", self.backup_path.display()))
    }
}

impl Drop for BackupGuard {
    fn drop(&mut self) {
        if let Err(err) = self.rollback_with(&mut default_rename_dir, &mut default_remove_dir) {
            tracing::warn!(
                backup = %self.backup_path.display(),
                target = %self.target_dir.display(),
                error = %format!("{err:#}"),
                "failed to roll back backup directory on drop"
            );
        }
    }
}

fn is_safe_git_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg.len() <= 128
        && seg != "."
        && seg != ".."
        && seg.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn join_rel(mut out: PathBuf, b: &Path) -> PathBuf {
    for c in b.components() {
        if let Component::Normal(p) = c {
            out.push(p);
        }
    }
    out
}

fn parse_source(raw_source: &str, raw_subpath: Option<&str>) -> Result<ParsedSource> {
    let trimmed = raw_source.trim();
    ensure!(!trimmed.is_empty(), "plugin `source` is required");

    let explicit_subpath = match raw_subpath.map(str::trim).filter(|s| !s.is_empty()) {
        Some(sub) => Some(validate_rel_path(sub, "subpath")?),
        None => None,
    };

    let lower = trimmed.to_ascii_lowercase();
    if trimmed.contains("://")
        || lower.starts_with("file:")
        || lower.starts_with("http:")
        || lower.starts_with("https:")
        || lower.starts_with("ftp:")
    {
        let url = reqwest::Url::parse(trimmed).map_err(|_| anyhow!("invalid plugin source URL"))?;
        ensure!(url.scheme() == "https", "only https://github.com plugin URLs are allowed");
        ensure!(url.host_str() == Some("github.com"), "only github.com plugin URLs are allowed");
        ensure!(
            url.port().is_none() && url.username().is_empty() && url.password().is_none(),
            "GitHub plugin URL must not contain port or credentials"
        );
        ensure!(
            url.query().is_none() && url.fragment().is_none(),
            "GitHub plugin URL must not contain query or fragment"
        );

        let segments: Vec<&str> = url
            .path_segments()
            .ok_or_else(|| anyhow!("GitHub plugin URL must name owner/repo"))?
            .filter(|s| !s.is_empty())
            .collect();
        ensure!(segments.len() >= 2, "GitHub plugin URL must name owner/repo");
        let owner = segments[0];
        let repo = segments[1].strip_suffix(".git").unwrap_or(segments[1]);
        ensure!(is_safe_git_segment(owner) && is_safe_git_segment(repo), "invalid GitHub owner or repository");

        let (branch, url_subpath) = if segments.len() == 2 {
            (None, None)
        } else if segments.len() >= 4 && segments[2] == "tree" {
            let br = segments[3];
            ensure!(is_safe_git_segment(br), "invalid GitHub branch name");
            let rest = if segments.len() > 4 {
                Some(validate_rel_path(&segments[4..].join("/"), "url subpath")?)
            } else {
                None
            };
            (Some(br.to_owned()), rest)
        } else {
            bail!("GitHub URL must be `https://github.com/<owner>/<repo>` or `/tree/<branch>[/<subpath>]`");
        };

        let combined_subpath = match (url_subpath, explicit_subpath) {
            (Some(u), Some(e)) => Some(join_rel(u, &e)),
            (Some(u), None) => Some(u),
            (None, Some(e)) => Some(e),
            (None, None) => None,
        };

        return Ok(ParsedSource::GitHub(GitHubSource {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            branch,
            subpath: combined_subpath,
        }));
    }

    let canon_root = std::fs::canonicalize(trimmed).map_err(|_| anyhow!("plugin source directory does not exist"))?;
    ensure!(canon_root.is_dir(), "plugin source path must be a directory");
    if let Some(sub) = &explicit_subpath {
        let joined = canon_root.join(sub);
        let canon_sub = std::fs::canonicalize(&joined).map_err(|_| anyhow!("plugin subpath does not exist"))?;
        ensure!(canon_sub.starts_with(&canon_root), "plugin subpath escapes source directory");
        ensure!(canon_sub.is_dir(), "plugin subpath must be a directory");
    }
    Ok(ParsedSource::Local { root: canon_root, subpath: explicit_subpath })
}

fn github_http_client() -> Result<reqwest::Client> {
    let policy = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 5 {
            return attempt.error("too many redirects");
        }
        let u = attempt.url();
        let host_ok = matches!(u.host_str(), Some("github.com" | "codeload.github.com"));
        if u.scheme() == "https" && host_ok && u.port().is_none() && u.username().is_empty() && u.password().is_none() {
            attempt.follow()
        } else {
            attempt.error("redirect target blocked by SSRF policy")
        }
    });
    reqwest::Client::builder()
        .timeout(GITHUB_TIMEOUT)
        .redirect(policy)
        .user_agent("codync-host-plugin-installer")
        .build()
        .context("building GitHub HTTP client")
}

async fn fetch_github_zip(gh: GitHubSource) -> Result<Vec<u8>> {
    let client = github_http_client()?;
    let candidates = match &gh.branch {
        Some(branch) => vec![format!("https://codeload.github.com/{}/{}/zip/refs/heads/{branch}", gh.owner, gh.repo)],
        None => vec![
            format!("https://codeload.github.com/{}/{}/zip/HEAD", gh.owner, gh.repo),
            format!("https://codeload.github.com/{}/{}/zip/refs/heads/main", gh.owner, gh.repo),
            format!("https://codeload.github.com/{}/{}/zip/refs/heads/master", gh.owner, gh.repo),
        ],
    };

    for url in candidates {
        let Ok(mut resp) = client.get(&url).send().await else {
            tracing::warn!("GitHub plugin archive request failed");
            bail!("failed to download plugin archive from GitHub");
        };
        if resp.status() == reqwest::StatusCode::NOT_FOUND && gh.branch.is_none() {
            continue;
        }
        if !resp.status().is_success() {
            bail!("GitHub archive download returned HTTP {}", resp.status().as_u16());
        }
        if let Some(len) = resp.content_length()
            && len > MAX_ARCHIVE_BYTES as u64
        {
            bail!("plugin archive exceeds {} MiB limit", MAX_ARCHIVE_BYTES / (1024 * 1024));
        }

        let mut buf = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|_| anyhow!("reading GitHub archive stream failed"))? {
            ensure!(
                buf.len().saturating_add(chunk.len()) <= MAX_ARCHIVE_BYTES,
                "plugin archive exceeds {} MiB limit",
                MAX_ARCHIVE_BYTES / (1024 * 1024)
            );
            buf.extend_from_slice(&chunk);
        }
        return Ok(buf);
    }
    bail!("GitHub repository or branch archive was not found");
}

fn should_skip_entry(name: &str) -> bool {
    matches!(name, ".git" | "__MACOSX" | ".DS_Store")
}

fn copy_file_with_safe_mode(
    src: &Path,
    dst: &Path,
    #[cfg_attr(not(unix), allow(unused_variables, reason = "executable bit only applied on unix"))] executable: bool,
) -> Result<()> {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::copy(src, dst)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = if executable { 0o755 } else { 0o644 };
        std::fs::set_permissions(dst, std::fs::Permissions::from_mode(mode))?;
    }
    Ok(())
}

fn copy_local_dir_to_staging(
    src_root: &Path,
    staging_dir: &Path,
    depth: usize,
    file_count: &mut usize,
    total_bytes: &mut u64,
    canon_root: &Path,
) -> Result<()> {
    ensure!(depth <= MAX_WALK_DEPTH, "plugin directory nesting exceeds limit");
    for item in std::fs::read_dir(src_root)? {
        let item = item?;
        let name = item.file_name();
        let Some(name_str) = name.to_str() else {
            bail!("plugin directory contains non-UTF-8 entry name");
        };
        if should_skip_entry(name_str) {
            continue;
        }
        let src_path = item.path();
        let meta = std::fs::symlink_metadata(&src_path)?;
        ensure!(!meta.file_type().is_symlink(), "refusing symlink in plugin directory");
        let canon = std::fs::canonicalize(&src_path)?;
        ensure!(canon.starts_with(canon_root), "plugin source entry escapes directory");

        let rel = canon.strip_prefix(canon_root).context("computing relative path")?;
        let dst_path = staging_dir.join(rel);
        if meta.is_dir() {
            std::fs::create_dir_all(&dst_path)?;
            copy_local_dir_to_staging(&src_path, staging_dir, depth + 1, file_count, total_bytes, canon_root)?;
        } else if meta.is_file() {
            *file_count += 1;
            ensure!(*file_count <= MAX_PLUGIN_FILES, "plugin exceeds {MAX_PLUGIN_FILES} file limit");
            *total_bytes = total_bytes.saturating_add(meta.len());
            ensure!(*total_bytes <= MAX_PLUGIN_BYTES, "plugin exceeds {} MiB limit", MAX_PLUGIN_BYTES / (1024 * 1024));
            #[cfg(unix)]
            let executable = {
                use std::os::unix::fs::PermissionsExt as _;
                meta.permissions().mode() & 0o111 != 0
            };
            #[cfg(not(unix))]
            let executable = false;
            copy_file_with_safe_mode(&canon, &dst_path, executable)?;
        } else {
            bail!("unsupported file type inside plugin directory");
        }
    }
    Ok(())
}

fn normalize_zip_rel(raw_name: &str) -> Result<Option<PathBuf>> {
    ensure!(!raw_name.contains('\0'), "plugin archive entry contains NUL byte");
    ensure!(!raw_name.contains('\\'), "plugin archive entry must use '/' separators");
    ensure!(!raw_name.starts_with('/'), "plugin archive entry must not be absolute");
    let trimmed = raw_name.trim_end_matches('/');
    if trimmed.is_empty() {
        return Ok(None);
    }
    let rel = validate_rel_path(trimmed, "archive entry")?;
    Ok(Some(rel))
}

fn is_ignored_zip_path(rel: &Path) -> bool {
    rel.components().any(|c| match c {
        Component::Normal(p) => p.to_str().is_some_and(should_skip_entry),
        _ => false,
    })
}

struct ZipPackageIndex {
    file_paths: Vec<(usize, PathBuf, bool)>,
    dir_paths: Vec<PathBuf>,
    strip_prefix: PathBuf,
}

fn parse_zip_index(archive: &mut ZipArchive<Cursor<&[u8]>>, subpath: Option<&Path>) -> Result<ZipPackageIndex> {
    let mut file_paths: Vec<(usize, PathBuf, bool)> = Vec::new();
    let mut dir_paths: Vec<PathBuf> = Vec::new();
    let mut top_dirs: BTreeSet<String> = BTreeSet::new();

    for idx in 0..archive.len() {
        let entry = archive.by_index(idx).context("reading plugin zip entry")?;
        ensure!(!entry.is_symlink(), "refusing symlink in plugin archive");
        let enclosed = entry.enclosed_name().ok_or_else(|| anyhow!("unsafe path in plugin archive"))?;
        let entry_name = entry.name().context("reading plugin zip entry name")?;
        let Some(rel) = normalize_zip_rel(&entry_name)? else {
            continue;
        };
        ensure!(enclosed == rel, "unsafe path in plugin archive");
        if is_ignored_zip_path(&rel) {
            continue;
        }
        if let Some(Component::Normal(first)) = rel.components().next()
            && let Some(first_str) = first.to_str()
        {
            top_dirs.insert(first_str.to_owned());
        }
        if entry.is_dir() {
            dir_paths.push(rel);
        } else {
            let executable = entry.unix_mode().is_some_and(|m| m & 0o111 != 0);
            file_paths.push((idx, rel, executable));
        }
    }

    let has_manifest_path = |prefix: &Path, rel: &str| -> bool {
        let target = if prefix.as_os_str().is_empty() { PathBuf::from(rel) } else { prefix.join(rel) };
        file_paths.iter().any(|(_, candidate, _)| candidate == &target)
    };

    let strip_prefix: PathBuf = match subpath {
        None => {
            if super::compat::manifest_rel_candidates().any(|rel| has_manifest_path(Path::new(""), rel)) {
                PathBuf::new()
            } else if top_dirs.len() == 1 {
                let top = top_dirs.iter().next().expect("checked len == 1");
                let candidate = PathBuf::from(top);
                ensure!(
                    super::compat::manifest_rel_candidates().any(|rel| has_manifest_path(&candidate, rel)),
                    "plugin manifest not found in archive"
                );
                candidate
            } else {
                bail!("plugin manifest not found in archive root");
            }
        }
        Some(sub) => {
            if super::compat::manifest_rel_candidates().any(|rel| has_manifest_path(sub, rel)) {
                sub.to_path_buf()
            } else if top_dirs.len() == 1 {
                let top = top_dirs.iter().next().expect("checked len == 1");
                let candidate = Path::new(top).join(sub);
                ensure!(
                    super::compat::manifest_rel_candidates().any(|rel| has_manifest_path(&candidate, rel)),
                    "plugin manifest not found at subpath in archive"
                );
                candidate
            } else {
                bail!("plugin manifest not found at subpath in archive");
            }
        }
    };

    Ok(ZipPackageIndex { file_paths, dir_paths, strip_prefix })
}

fn read_zip_entry_limited<R: std::io::Read>(
    entry: &mut zip::read::ZipFile<'_, R>,
    total_bytes: &mut u64,
) -> Result<Vec<u8>> {
    let remaining = MAX_PLUGIN_BYTES.saturating_sub(*total_bytes);
    let mut data = Vec::new();
    entry
        .by_ref()
        .take(remaining.saturating_add(1))
        .read_to_end(&mut data)
        .context("extracting plugin archive entry")?;
    *total_bytes = total_bytes.saturating_add(data.len() as u64);
    ensure!(*total_bytes <= MAX_PLUGIN_BYTES, "plugin exceeds {} MiB limit", MAX_PLUGIN_BYTES / (1024 * 1024));
    Ok(data)
}

fn extract_zip_to_staging(bytes: &[u8], subpath: Option<&Path>, staging_dir: &Path) -> Result<()> {
    let mut archive = ZipArchive::new(Cursor::new(bytes)).context("opening plugin zip archive")?;
    let index = parse_zip_index(&mut archive, subpath)?;

    let mut file_count = 0usize;
    let mut total_bytes = 0u64;
    for (idx, rel, executable) in index.file_paths {
        let Ok(stripped) = rel.strip_prefix(&index.strip_prefix) else {
            continue;
        };
        if stripped.as_os_str().is_empty() {
            continue;
        }
        file_count += 1;
        ensure!(file_count <= MAX_PLUGIN_FILES, "plugin exceeds {MAX_PLUGIN_FILES} file limit");

        let mut entry = archive.by_index(idx).context("re-opening plugin zip entry")?;
        let data = read_zip_entry_limited(&mut entry, &mut total_bytes)?;

        let dst = staging_dir.join(stripped);
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&dst, &data)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = if executable { 0o755 } else { 0o644 };
            std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(mode))?;
        }
        #[cfg(not(unix))]
        let _ = executable;
    }

    Ok(())
}

fn verify_local_dir_read_only(
    src_root: &Path,
    depth: usize,
    file_count: &mut usize,
    total_bytes: &mut u64,
    canon_root: &Path,
) -> Result<()> {
    ensure!(depth <= MAX_WALK_DEPTH, "plugin directory nesting exceeds limit");
    for item in std::fs::read_dir(src_root)? {
        let item = item?;
        let name = item.file_name();
        let Some(name_str) = name.to_str() else {
            bail!("plugin directory contains non-UTF-8 entry name");
        };
        if should_skip_entry(name_str) {
            continue;
        }
        let src_path = item.path();
        let meta = std::fs::symlink_metadata(&src_path)?;
        ensure!(!meta.file_type().is_symlink(), "refusing symlink in plugin directory");
        let canon = std::fs::canonicalize(&src_path)?;
        ensure!(canon.starts_with(canon_root), "plugin source entry escapes directory");

        if meta.is_dir() {
            verify_local_dir_read_only(&canon, depth + 1, file_count, total_bytes, canon_root)?;
        } else if meta.is_file() {
            *file_count += 1;
            ensure!(*file_count <= MAX_PLUGIN_FILES, "plugin exceeds {MAX_PLUGIN_FILES} file limit");
            *total_bytes = total_bytes.saturating_add(meta.len());
            ensure!(*total_bytes <= MAX_PLUGIN_BYTES, "plugin exceeds {} MiB limit", MAX_PLUGIN_BYTES / (1024 * 1024));
        } else {
            bail!("unsupported file type inside plugin directory");
        }
    }
    Ok(())
}

fn preview_zip_in_memory(bytes: &[u8], subpath: Option<&Path>) -> Result<Value> {
    let mut archive = ZipArchive::new(Cursor::new(bytes)).context("opening plugin zip archive")?;
    let index = parse_zip_index(&mut archive, subpath)?;

    let mut dirs = BTreeSet::new();
    for dir in index.dir_paths {
        if let Ok(stripped) = dir.strip_prefix(&index.strip_prefix)
            && !stripped.as_os_str().is_empty()
        {
            dirs.insert(stripped.to_path_buf());
        }
    }

    let mut files: BTreeMap<PathBuf, (Vec<u8>, bool)> = BTreeMap::new();
    let mut file_count = 0usize;
    let mut total_bytes = 0u64;
    for (idx, rel, executable) in index.file_paths {
        let Ok(stripped) = rel.strip_prefix(&index.strip_prefix) else {
            continue;
        };
        if stripped.as_os_str().is_empty() {
            continue;
        }
        file_count += 1;
        ensure!(file_count <= MAX_PLUGIN_FILES, "plugin exceeds {MAX_PLUGIN_FILES} file limit");

        let mut entry = archive.by_index(idx).context("re-opening plugin zip entry")?;
        let data = read_zip_entry_limited(&mut entry, &mut total_bytes)?;
        files.insert(stripped.to_path_buf(), (data, executable));
    }

    let (manifest_path, manifest_bytes) = super::compat::manifest_rel_candidates()
        .find_map(|rel| files.get(Path::new(rel)).map(|(bytes, _)| (rel, bytes)))
        .ok_or_else(|| anyhow!("plugin manifest not found in archive"))?;
    let mut manifest = super::compat::normalize_manifest_value(
        serde_json::from_slice(manifest_bytes).with_context(|| format!("parsing {manifest_path}"))?,
        super::compat::format_for_manifest_rel(manifest_path),
        None,
    )?;
    manifest::validate_manifest_fields(&mut manifest, None)?;
    super::compat::apply_compatible_mcp_from_files(&mut manifest, &files)?;
    manifest.app_connector_refs = super::compat::app_connector_refs_from_files(&files)?;
    if manifest.entry.is_empty() {
        manifest.entry = super::compat::choose_entry_in_files(&files)
            .ok_or_else(|| anyhow!("portable plugin has no executable entry in the archive"))?;
    }

    let entry_rel = validate_rel_path(&manifest.entry, "entry")?;
    let (_entry_bytes, entry_exec) =
        files.get(&entry_rel).ok_or_else(|| anyhow!("resolving plugin entry '{}': file not found", manifest.entry))?;
    #[cfg(unix)]
    ensure!(*entry_exec, "plugin entry must be executable");
    #[cfg(not(unix))]
    let _ = entry_exec;

    if let Some(ui) = &manifest.ui {
        let dir_rel = validate_rel_path(&ui.dir, "ui.dir")?;
        let ui_entry_rel = validate_rel_path(&ui.entry, "ui.entry")?;
        ensure!(files.contains_key(&dir_rel.join(&ui_entry_rel)), "resolving ui.entry '{}': file not found", ui.entry);
    }

    bundle::validate_bundle(&mut manifest, None)?;
    let _marketplace = super::compat::read_marketplace_index_from_files(&files)?;
    bundle::preview_in_memory(&manifest, &files, &dirs)
}

fn preview_source(source: &ParsedSource, zip_bytes: Option<&[u8]>) -> Result<Value> {
    match source {
        ParsedSource::Local { root: src_root, subpath } => {
            let effective = match subpath {
                Some(sub) => std::fs::canonicalize(src_root.join(sub))?,
                None => src_root.clone(),
            };
            let mut file_count = 0usize;
            let mut total_bytes = 0u64;
            verify_local_dir_read_only(&effective, 0, &mut file_count, &mut total_bytes, &effective)?;
            let verified = manifest::load_and_verify(&effective, None)?;
            validate_plugin_id(&verified.manifest.id)?;
            bundle::preview(&verified)
        }
        ParsedSource::GitHub(gh) => {
            let bytes = zip_bytes.ok_or_else(|| anyhow!("missing downloaded plugin archive"))?;
            preview_zip_in_memory(bytes, gh.subpath.as_deref())
        }
    }
}

struct StoppedOldPlugin {
    entry: Arc<PluginEntry>,
    had_running: bool,
    was_disabled: bool,
}

struct RollbackState<'a> {
    mgr: &'a Arc<PluginManager>,
    hub: &'a Arc<Hub>,
    plugin_id: &'a str,
    target_dir: &'a Path,
    stopped_old: Option<&'a StoppedOldPlugin>,
    prev_kv_record: Option<&'a Option<PluginKvRecord>>,
    kv_mutated: bool,
    backup_guard: Option<BackupGuard>,
    staging_guard: &'a mut StagingGuard,
    bundle_tx: Option<BundleRollbackToken>,
}

async fn rollback_install_tx(
    state: RollbackState<'_>,
    ops: &mut InstallOps<'_>,
    primary_err: anyhow::Error,
) -> anyhow::Error {
    let mut rollback_errors = Vec::new();
    let mut backup_guard = state.backup_guard;

    if let Some(mut bg) = backup_guard.take() {
        if let Err(rb_err) = bg.rollback_with(&mut ops.rename_dir, &mut ops.remove_dir) {
            tracing::error!(
                plugin = %state.plugin_id,
                error = %format!("{rb_err:#}"),
                "plugin backup rollback failed"
            );
            rollback_errors.push(format!("{rb_err:#}"));
        }
    } else if !state.staging_guard.is_active()
        && let Err(rm_err) = remove_dir_if_exists(state.target_dir, &mut ops.remove_dir)
            .with_context(|| format!("removing failed plugin directory {}", state.target_dir.display()))
    {
        tracing::error!(
            plugin = %state.plugin_id,
            error = %format!("{rm_err:#}"),
            "plugin target cleanup failed"
        );
        rollback_errors.push(format!("{rm_err:#}"));
    }

    if let Err(st_err) = state.staging_guard.cleanup_with(&mut ops.remove_dir) {
        tracing::error!(
            plugin = %state.plugin_id,
            error = %format!("{st_err:#}"),
            "plugin staging cleanup failed"
        );
        rollback_errors.push(format!("{st_err:#}"));
    }

    if state.kv_mutated
        && let Some(prev_opt) = state.prev_kv_record
        && let Err(kv_err) = (ops.restore_plugins_state)(&state.hub.store, state.plugin_id, prev_opt.as_ref())
    {
        tracing::error!(
            plugin = %state.plugin_id,
            error = %format!("{kv_err:#}"),
            "plugin KV rollback failed"
        );
        rollback_errors.push(format!("restoring KV state: {kv_err:#}"));
    }

    if let Some(token) = state.bundle_tx
        && let Err(err) = token.rollback(&state.hub.store)
    {
        tracing::error!(plugin = %state.plugin_id, error = %format!("{err:#}"), "bundle rollback failed");
        rollback_errors.push(format!("rolling back plugin bundle: {err:#}"));
    }

    if let Some(old) = state.stopped_old {
        let restored_rec = match state.prev_kv_record {
            Some(Some(rec)) => rec.clone(),
            Some(None) | None => PluginKvRecord { enabled: old.had_running || !old.was_disabled, crash_count: 0 },
        };
        refresh_entry_manifest(&old.entry, &restored_rec);
        let restored_lazy = {
            let rt = old.entry.runtime.locked();
            rt.verified.as_ref().is_some_and(VerifiedManifest::is_lazy)
        };
        if (old.had_running || restored_rec.enabled) && !restored_lazy {
            *state.mgr.hub_ref.locked() = Some(Arc::downgrade(state.hub));
            state.mgr.start_entry_locked(state.hub, &old.entry).await;
        }
    } else {
        state.mgr.entries.locked().remove(state.plugin_id);
    }

    if rollback_errors.is_empty() {
        primary_err
    } else {
        anyhow!("{primary_err:#}; rollback/cleanup failed: {}", rollback_errors.join("; "))
    }
}

fn cleanup_staging_on_err(
    staging_guard: &mut StagingGuard,
    remove_dir: &mut impl FnMut(&Path) -> Result<()>,
    primary_err: anyhow::Error,
) -> anyhow::Error {
    match staging_guard.cleanup_with(remove_dir) {
        Ok(()) => primary_err,
        Err(cleanup_err) => {
            tracing::error!(error = %format!("{cleanup_err:#}"), "plugin staging cleanup failed");
            anyhow!("{primary_err:#}; cleanup failed: {cleanup_err:#}")
        }
    }
}

fn prepare_staging_dir(
    root: &Path,
    source: &ParsedSource,
    zip_bytes: Option<&[u8]>,
) -> Result<(StagingGuard, VerifiedManifest)> {
    std::fs::create_dir_all(root).with_context(|| format!("creating plugins root {}", root.display()))?;
    let root_meta = std::fs::symlink_metadata(root)?;
    ensure!(!root_meta.file_type().is_symlink(), "plugins root must not be a symlink");

    let staging_dir = root.join(format!(".staging-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&staging_dir)?;
    let mut guard = StagingGuard::new(staging_dir.clone());

    let res = (|| -> Result<VerifiedManifest> {
        match source {
            ParsedSource::Local { root: src_root, subpath } => {
                let effective = match subpath {
                    Some(sub) => std::fs::canonicalize(src_root.join(sub))?,
                    None => src_root.clone(),
                };
                let mut file_count = 0usize;
                let mut total_bytes = 0u64;
                copy_local_dir_to_staging(&effective, &staging_dir, 0, &mut file_count, &mut total_bytes, &effective)?;
            }
            ParsedSource::GitHub(gh) => {
                let bytes = zip_bytes.ok_or_else(|| anyhow!("missing downloaded plugin archive"))?;
                extract_zip_to_staging(bytes, gh.subpath.as_deref(), &staging_dir)?;
            }
        }
        manifest::validate_staging_dir(&staging_dir)
    })();

    match res {
        Ok(verified) => Ok((guard, verified)),
        Err(err) => Err(cleanup_staging_on_err(&mut guard, &mut default_remove_dir, err)),
    }
}

pub(crate) async fn install_plugin(
    mgr: &Arc<PluginManager>,
    hub: &Arc<Hub>,
    req: InstallPluginRequest,
) -> Result<InstallPluginResult> {
    install_plugin_with(mgr, hub, req, fetch_github_zip, |_| Ok(())).await
}

pub(crate) async fn install_plugin_with<F, Fut, V>(
    mgr: &Arc<PluginManager>,
    hub: &Arc<Hub>,
    req: InstallPluginRequest,
    fetch_zip: F,
    post_swap_check: V,
) -> Result<InstallPluginResult>
where
    F: FnOnce(GitHubSource) -> Fut,
    Fut: Future<Output = Result<Vec<u8>>>,
    V: FnMut(&Path) -> Result<()> + Send,
{
    install_plugin_with_ops(mgr, hub, req, fetch_zip, InstallOps::real_with_post_swap(post_swap_check)).await
}

pub(crate) async fn install_plugin_with_ops<F, Fut>(
    mgr: &Arc<PluginManager>,
    hub: &Arc<Hub>,
    req: InstallPluginRequest,
    fetch_zip: F,
    mut ops: InstallOps<'_>,
) -> Result<InstallPluginResult>
where
    F: FnOnce(GitHubSource) -> Fut,
    Fut: Future<Output = Result<Vec<u8>>>,
{
    let parsed = parse_source(&req.source, req.subpath.as_deref())?;
    let zip_bytes = match &parsed {
        ParsedSource::GitHub(gh) => Some(fetch_zip(gh.clone()).await?),
        ParsedSource::Local { .. } => None,
    };

    if req.action == Some(InstallAction::Preview) {
        let preview = tokio::task::spawn_blocking(move || preview_source(&parsed, zip_bytes.as_deref()))
            .await
            .context("joining plugin preview task")??;
        return Ok(InstallPluginResult { preview: Some(preview), plugin: None, snapshot: None });
    }

    let root_for_stage = mgr.root.clone();
    let (mut staging_guard, verified) =
        tokio::task::spawn_blocking(move || prepare_staging_dir(&root_for_stage, &parsed, zip_bytes.as_deref()))
            .await
            .context("joining plugin staging task")??;

    let plugin_id = verified.manifest.id.clone();
    if let Err(err) = validate_plugin_id(&plugin_id) {
        return Err(cleanup_staging_on_err(&mut staging_guard, &mut ops.remove_dir, err));
    }

    let _install_guard = mgr.install_lock.lock().await;
    let canon_root = match std::fs::canonicalize(&mgr.root)
        .with_context(|| format!("canonicalizing plugins root {}", mgr.root.display()))
    {
        Ok(canon) => canon,
        Err(err) => return Err(cleanup_staging_on_err(&mut staging_guard, &mut ops.remove_dir, err)),
    };
    let target_dir = mgr.root.join(&plugin_id);

    let existing_entry = mgr.entries.locked().get(&plugin_id).cloned();
    let disk_exists = std::fs::symlink_metadata(&target_dir).is_ok();
    if (existing_entry.is_some() || disk_exists) && !req.overwrite {
        let conflict = anyhow::Error::new(BridgeError::Conflict(format!("plugin `{plugin_id}` is already installed")));
        return Err(cleanup_staging_on_err(&mut staging_guard, &mut ops.remove_dir, conflict));
    }

    if disk_exists {
        let check_existing: Result<()> = (|| {
            let meta = std::fs::symlink_metadata(&target_dir)?;
            ensure!(!meta.file_type().is_symlink(), "refusing to overwrite symlinked plugin directory");
            let canon_target = std::fs::canonicalize(&target_dir)?;
            ensure!(
                canon_target.parent() == Some(canon_root.as_path()) && canon_target.is_dir(),
                "existing plugin path is invalid"
            );
            Ok(())
        })();
        if let Err(err) = check_existing {
            return Err(cleanup_staging_on_err(&mut staging_guard, &mut ops.remove_dir, err));
        }
    }

    let previous_bundle = match bundle::read_ledger(&hub.store) {
        Ok(ledger) => ledger.plugins.get(&plugin_id).cloned(),
        Err(err) => return Err(cleanup_staging_on_err(&mut staging_guard, &mut ops.remove_dir, err)),
    };
    let needs_vault = verified.manifest.mcp_servers.is_some()
        || previous_bundle.as_ref().is_some_and(|prev| !prev.connector_ids.is_empty());
    if needs_vault && let Err(err) = crate::market::vault::unlock(Arc::clone(hub)).await {
        return Err(cleanup_staging_on_err(&mut staging_guard, &mut ops.remove_dir, err));
    }

    // Hold old lifecycle lock across stop -> read KV -> backup -> swap -> commit/rollback.
    let existing_lifecycle_guard = match &existing_entry {
        Some(old_entry) => Some(old_entry.lifecycle_lock.lock().await),
        None => None,
    };

    let stopped_old = if let Some(old_entry) = &existing_entry {
        mgr.bridge.revoke_plugin(&plugin_id);
        let (handle, had_running, was_disabled) = {
            let mut rt = old_entry.runtime.locked();
            let had_running = rt.running.is_some();
            let was_disabled = rt.state == PluginState::Disabled;
            rt.state = PluginState::Draining;
            (rt.running.take(), had_running, was_disabled)
        };
        if let Some(handle) = handle {
            handle.stop().await;
        }
        Some(StoppedOldPlugin { entry: Arc::clone(old_entry), had_running, was_disabled })
    } else {
        None
    };

    let mut prev_kv_record: Option<Option<PluginKvRecord>> = None;
    let mut kv_mutated = false;
    let mut backup_guard: Option<BackupGuard> = None;
    let mut bundle_tx: Option<BundleRollbackToken> = None;

    let tx_res: Result<(Arc<PluginEntry>, bool)> = (|| {
        let prev_record = (ops.read_plugins_state)(&hub.store, &plugin_id)
            .with_context(|| format!("reading plugin state before installing `{plugin_id}`"))?;
        prev_kv_record = Some(prev_record);

        if disk_exists {
            let backup_path = mgr.root.join(format!(".backup-{plugin_id}-{}", Uuid::new_v4()));
            (ops.rename_dir)(&target_dir, &backup_path)
                .with_context(|| format!("backing up existing plugin `{plugin_id}`"))?;
            backup_guard = Some(BackupGuard::new(backup_path, target_dir.clone()));
        }

        (ops.rename_dir)(&staging_guard.path, &target_dir)
            .with_context(|| format!("activating staged plugin `{plugin_id}`"))?;
        staging_guard.disarm();

        let _verified_target = manifest::load_and_verify(&target_dir, Some(&plugin_id))?;
        (ops.post_swap_check)(&target_dir)?;

        let record = (ops.write_plugins_state)(&hub.store, &plugin_id, req.enable)?;
        kv_mutated = true;

        let installed_verified = manifest::load_and_verify(&target_dir, Some(&plugin_id))?;
        let token = bundle::register(&hub.store, &plugin_id, &installed_verified)
            .with_context(|| format!("registering bundle assets for plugin `{plugin_id}`"))?;
        bundle_tx = Some(token);
        (ops.post_register_check)(&target_dir)?;

        let entry = match &existing_entry {
            Some(old) => Arc::clone(old),
            None => PluginEntry::new(plugin_id.clone(), target_dir.clone()),
        };
        refresh_entry_manifest(&entry, &record);

        let (is_degraded, last_err, is_lazy) = {
            let rt = entry.runtime.locked();
            (
                rt.state == PluginState::Degraded || rt.verified.is_none(),
                rt.last_error.clone(),
                rt.verified.as_ref().is_some_and(VerifiedManifest::is_lazy),
            )
        };
        if is_degraded {
            bail!(
                "installed plugin `{plugin_id}` failed verification: {}",
                last_err.unwrap_or_else(|| "unknown error".into())
            );
        }

        if existing_entry.is_none() {
            mgr.entries.locked().insert(plugin_id.clone(), Arc::clone(&entry));
        }

        Ok((entry, is_lazy))
    })();

    let (entry, is_lazy) = match tx_res {
        Ok(ok) => ok,
        Err(err) => {
            return Err(rollback_install_tx(
                RollbackState {
                    mgr,
                    hub,
                    plugin_id: &plugin_id,
                    target_dir: &target_dir,
                    stopped_old: stopped_old.as_ref(),
                    prev_kv_record: prev_kv_record.as_ref(),
                    kv_mutated,
                    backup_guard,
                    staging_guard: &mut staging_guard,
                    bundle_tx,
                },
                &mut ops,
                err,
            )
            .await);
        }
    };

    if let Some(token) = bundle_tx.take()
        && let Err(cleanup_err) = token.commit()
    {
        tracing::error!(
            plugin = %plugin_id,
            error = %format!("{cleanup_err:#}"),
            "plugin installed but stale bundle skill cleanup failed"
        );
        return Err(anyhow!("installed plugin `{plugin_id}`, but stale bundle skill cleanup failed: {cleanup_err:#}"));
    }

    if let Some(mut bg) = backup_guard.take()
        && let Err(cleanup_err) = bg.commit_with(&mut ops.remove_dir)
    {
        tracing::error!(
            plugin = %plugin_id,
            error = %format!("{cleanup_err:#}"),
            "plugin upgraded but backup directory cleanup failed"
        );
        return Err(anyhow!("installed plugin `{plugin_id}`, but backup cleanup failed: {cleanup_err:#}"));
    }

    if req.enable && !is_lazy {
        *mgr.hub_ref.locked() = Some(Arc::downgrade(hub));
        if existing_lifecycle_guard.is_some() {
            mgr.start_entry_locked(hub, &entry).await;
        } else {
            let _guard = entry.lifecycle_lock.lock().await;
            mgr.start_entry_locked(hub, &entry).await;
        }
    }

    let summary = PluginManager::summary_for(&hub.store, &entry)?;
    let snapshot = mgr.broadcast_changed(hub)?;
    Ok(InstallPluginResult { preview: None, plugin: Some(summary), snapshot: Some(snapshot) })
}

#[cfg(test)]
mod tests {
    use super::bundle::BundleRecord;
    use super::*;
    use crate::store::Store;
    use std::io::Write as _;
    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    struct TempDirGuard(PathBuf);

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn test_hub(dir: &Path) -> Arc<Hub> {
        std::fs::create_dir_all(dir).expect("temp dir");
        let store = Store::open(Path::new(":memory:")).expect("in-memory store");
        let identity = crate::remote::identity::Identity::load_or_create(dir).expect("identity");
        Hub::new(store, "plugin-install-test".into(), identity, "test".into(), 0)
    }

    fn assert_no_hidden_stage_or_backup(root: &Path) {
        if !root.exists() {
            return;
        }
        for entry in std::fs::read_dir(root).unwrap() {
            let name = entry.unwrap().file_name();
            let s = name.to_string_lossy();
            assert!(!s.starts_with(".staging-") && !s.starts_with(".backup-"), "leftover temp dir: {s}");
        }
    }

    fn write_exec_plugin(dir: &Path, id: &str, version: &str, api_version: &str, marker: Option<&Path>) {
        std::fs::create_dir_all(dir.join("ui")).unwrap();
        std::fs::write(dir.join("ui/index.html"), format!("<h1>{id}@{version}</h1>")).unwrap();
        let marker_line = marker.map_or_else(String::new, |m| {
            format!("open({:?}, 'a', encoding='utf-8').write('{version}\\n')\n", m.to_string_lossy())
        });
        let script = format!(
            "#!/usr/bin/env python3\nimport json, sys\n{marker_line}for line in sys.stdin:\n    line = line.strip()\n    if not line:\n        continue\n    msg = json.loads(line)\n    ident = msg.get('id')\n    method = msg.get('method')\n    if method == 'initialize':\n        print(json.dumps({{'jsonrpc': '2.0', 'id': ident, 'result': {{'ok': True}}}}), flush=True)\n    elif method == 'shutdown':\n        raise SystemExit(0)\n"
        );
        let entry_path = dir.join("run.py");
        std::fs::write(&entry_path, script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&entry_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let manifest = serde_json::json!({
            "id": id,
            "name": format!("Test {id}"),
            "version": version,
            "apiVersion": api_version,
            "entry": "run.py",
            "ui": {"dir": "ui", "entry": "index.html"}
        });
        std::fs::write(dir.join("plugin.json"), serde_json::to_string_pretty(&manifest).unwrap()).unwrap();
    }

    fn build_zip(files: &[(&str, &[u8], bool)], symlinks: &[(&str, &str)]) -> Vec<u8> {
        let mut buf = Cursor::new(Vec::new());
        {
            let mut zw = ZipWriter::new(&mut buf);
            for (path, data, exec) in files {
                let mode = if *exec { 0o100_755 } else { 0o100_644 };
                let opts = SimpleFileOptions::default().unix_permissions(mode);
                zw.start_file(*path, opts).unwrap();
                zw.write_all(data).unwrap();
            }
            for (path, target) in symlinks {
                zw.add_symlink(*path, *target, SimpleFileOptions::default()).unwrap();
            }
            zw.finish().unwrap();
        }
        buf.into_inner()
    }

    fn write_bundle_plugin(dir: &Path, id: &str, version: &str) {
        write_exec_plugin(dir, id, version, manifest::API_VERSION_V2, None);
        for name in ["alpha", "beta"] {
            let folder = dir.join("skills").join(name);
            std::fs::create_dir_all(folder.join("references")).unwrap();
            std::fs::write(
                folder.join("SKILL.md"),
                format!("---\nname: {name} skill\ndescription: Local {name} helper\n---\nUse {name}.\n"),
            )
            .unwrap();
            std::fs::write(folder.join("references").join("note.txt"), name).unwrap();
        }
        let manifest_path = dir.join("plugin.json");
        let mut manifest: Value = serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
        manifest["skills"] = serde_json::json!(["skills"]);
        manifest["mcpServers"] = serde_json::json!({
            "bundle-helper": {"command": "node", "args": ["${PLUGIN_DIR}/mcp/index.mjs"], "env": {"SECRET_TOKEN": "do-not-persist"}},
            "bundle-remote": {"url": "https://mcp.example.test/mcp", "headers": {"Authorization": "Bearer do-not-persist"}}
        });
        std::fs::write(&manifest_path, serde_json::to_string_pretty(&manifest).unwrap()).unwrap();
    }

    fn bundle_record(hub: &Hub, id: &str) -> BundleRecord {
        bundle::read_ledger(&hub.store).unwrap().plugins.get(id).cloned().unwrap_or_default()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn preview_never_writes_skills_connectors_kv_or_staging() {
        let temp = TempDirGuard(std::env::temp_dir().join(format!("codync-bundle-preview-{}", Uuid::new_v4())));
        let src = temp.0.join("src");
        write_bundle_plugin(&src, "bundle.preview", "1.0.0");
        let hub = test_hub(&temp.0);
        let mgr = PluginManager::new(temp.0.join("plugins"), hub.events.clone());

        let result = mgr
            .install(
                &hub,
                InstallPluginRequest {
                    source: src.to_string_lossy().into_owned(),
                    action: Some(InstallAction::Preview),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let preview = result.preview.unwrap();
        assert_eq!(preview["preview"], true);
        assert_eq!(preview["plugins"], 1);
        assert_eq!(preview["skills"], 2);
        assert_eq!(preview["skillItems"].as_array().unwrap().len(), 2);
        assert_eq!(preview["mcpServers"].as_array().unwrap().len(), 2);
        for server in preview["mcpServers"].as_array().unwrap() {
            assert_eq!(server["needsSignIn"], true);
        }
        let serialized = preview.to_string();
        assert!(!serialized.contains("do-not-persist"), "preview leaked a credential: {serialized}");
        assert!(!serialized.contains("SECRET_TOKEN"), "preview leaked an env key value: {serialized}");
        assert_eq!(crate::market::skills(&hub.store).len(), 0);
        assert_eq!(crate::market::connectors(&hub.store).unwrap().len(), 0);
        assert_eq!(bundle_record(&hub, "bundle.preview"), BundleRecord::default());
        assert!(!temp.0.join("plugins").join("bundle.preview").exists());
        assert_no_hidden_stage_or_backup(&temp.0.join("plugins"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn install_registers_bundle_without_enabling_any_bot() {
        let temp = TempDirGuard(std::env::temp_dir().join(format!("codync-bundle-install-{}", Uuid::new_v4())));
        let src = temp.0.join("src");
        write_bundle_plugin(&src, "bundle.install", "1.0.0");
        let hub = test_hub(&temp.0);
        let mgr = PluginManager::new(temp.0.join("plugins"), hub.events.clone());

        let result = mgr
            .install(&hub, InstallPluginRequest { source: src.to_string_lossy().into_owned(), ..Default::default() })
            .await
            .unwrap();
        assert_eq!(result.plugin.unwrap().id, "bundle.install");
        let record = bundle_record(&hub, "bundle.install");
        assert_eq!(record.skill_ids.len(), 2);
        assert_eq!(record.connector_ids.len(), 2);
        for skill in crate::market::skills(&hub.store) {
            assert_eq!(skill.source, "plugin:bundle.install");
        }
        let connectors = crate::market::connectors(&hub.store).unwrap();
        let canon_installed = std::fs::canonicalize(temp.0.join("plugins").join("bundle.install")).unwrap();
        let helper = connectors.iter().find(|c| c.name == "bundle-helper").unwrap();
        assert_eq!(helper.command.as_deref(), Some("node"));
        assert_eq!(helper.args, vec![format!("{}/mcp/index.mjs", canon_installed.to_string_lossy())]);
        for connector in &connectors {
            assert!(
                connector.env.is_empty() && connector.headers.is_empty(),
                "credential placeholders must stay empty"
            );
        }
        let raw = hub.store.kv_get("connectors").unwrap_or_default();
        assert!(!raw.contains("do-not-persist"), "vault leaked a bundled secret");
        for row in hub.store.bots().unwrap() {
            assert!(row.config.skills.is_empty(), "bundle skills must not be auto-enabled");
            assert!(row.config.connectors.is_empty(), "bundle connectors must not be auto-enabled");
        }
        assert_no_hidden_stage_or_backup(&temp.0.join("plugins"));
        mgr.shutdown_all().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn overwrite_and_failed_install_roll_back_bundle_registration() {
        let temp = TempDirGuard(std::env::temp_dir().join(format!("codync-bundle-rollback-{}", Uuid::new_v4())));
        let v1 = temp.0.join("v1");
        let v2 = temp.0.join("v2");
        write_bundle_plugin(&v1, "bundle.rollback", "1.0.0");
        write_bundle_plugin(&v2, "bundle.rollback", "2.0.0");
        let hub = test_hub(&temp.0);
        let mgr = PluginManager::new(temp.0.join("plugins"), hub.events.clone());
        let src = |dir: &Path| InstallPluginRequest {
            source: dir.to_string_lossy().into_owned(),
            overwrite: true,
            ..Default::default()
        };

        mgr.install(&hub, src(&v1)).await.unwrap();
        let first = bundle_record(&hub, "bundle.rollback");
        mgr.install(&hub, src(&v2)).await.unwrap();
        let upgraded = bundle_record(&hub, "bundle.rollback");
        assert_eq!(upgraded.skill_ids.len(), 2);
        assert_eq!(upgraded.connector_ids.len(), 2);
        assert_eq!(crate::market::skills(&hub.store).len(), 2, "upgrade must not duplicate skills");

        let mut ops = InstallOps::real_with_post_swap(|_| Ok(()));
        ops.write_plugins_state = Box::new(|_, _, _| bail!("simulated write failure"));
        let err = install_plugin_with_ops(&mgr, &hub, src(&v2), |_| async { unreachable!() }, ops).await.unwrap_err();
        assert!(format!("{err:#}").contains("simulated write failure"));
        let restored = bundle_record(&hub, "bundle.rollback");
        assert_eq!(restored, first, "bundle ledger must return to the pre-failure state");
        assert_eq!(crate::market::skills(&hub.store).len(), 2);
        assert_eq!(crate::market::connectors(&hub.store).unwrap().len(), 2);
        assert_no_hidden_stage_or_backup(&temp.0.join("plugins"));
        mgr.shutdown_all().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn uninstall_retains_skills_and_returns_bundle_summary() {
        let temp = TempDirGuard(std::env::temp_dir().join(format!("codync-bundle-uninstall-{}", Uuid::new_v4())));
        let src = temp.0.join("src");
        write_bundle_plugin(&src, "bundle.uninstall", "1.0.0");
        let hub = test_hub(&temp.0);
        let mgr = PluginManager::new(temp.0.join("plugins"), hub.events.clone());
        mgr.install(&hub, InstallPluginRequest { source: src.to_string_lossy().into_owned(), ..Default::default() })
            .await
            .unwrap();

        let snap = mgr.uninstall(&hub, "bundle.uninstall").await.unwrap();
        let summary = snap.bundle.unwrap();
        assert_eq!(summary["retainedSkills"], 2);
        assert_eq!(summary["removedConnectors"], 2);
        assert_eq!(summary["promptMcpCredentialCleanup"], true);
        assert_eq!(crate::market::skills(&hub.store).len(), 2, "uninstall keeps bundle skills in the library");
        assert_eq!(crate::market::connectors(&hub.store).unwrap().len(), 0);
        assert_eq!(bundle_record(&hub, "bundle.uninstall"), BundleRecord::default());
        assert!(!temp.0.join("plugins").join("bundle.uninstall").exists());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn preview_makes_zero_writes_for_local_and_zip_with_nonexistent_or_readonly_roots() {
        let temp = TempDirGuard(std::env::temp_dir().join(format!("codync-bundle-b3-{}", Uuid::new_v4())));
        let src = temp.0.join("src");
        write_bundle_plugin(&src, "bundle.zero.write", "1.0.0");
        let hub = test_hub(&temp.0);

        // 1. Local preview when plugins root does not exist at all: root must remain absent (no `.staging-*`).
        let missing_root = temp.0.join("never-created-plugins-root");
        let mgr_missing = PluginManager::new(missing_root.clone(), hub.events.clone());
        let local_res = mgr_missing
            .install(
                &hub,
                InstallPluginRequest {
                    source: src.to_string_lossy().into_owned(),
                    action: Some(InstallAction::Preview),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(local_res.preview.as_ref().unwrap()["skills"], 2);
        assert!(!missing_root.exists(), "preview must not create plugins_root or staging dirs");

        // 2. GitHub zip preview strictly in-memory when plugins root does not exist at all.
        let manifest_bytes = std::fs::read(src.join("plugin.json")).unwrap();
        let entry_bytes = std::fs::read(src.join("run.py")).unwrap();
        let ui_bytes = std::fs::read(src.join("ui/index.html")).unwrap();
        let alpha_md = std::fs::read(src.join("skills/alpha/SKILL.md")).unwrap();
        let beta_md = std::fs::read(src.join("skills/beta/SKILL.md")).unwrap();
        let zip_bytes = build_zip(
            &[
                ("repo-main/plugin.json", &manifest_bytes, false),
                ("repo-main/run.py", &entry_bytes, true),
                ("repo-main/ui/index.html", &ui_bytes, false),
                ("repo-main/skills/alpha/SKILL.md", &alpha_md, false),
                ("repo-main/skills/beta/SKILL.md", &beta_md, false),
            ],
            &[],
        );
        let zip_res = install_plugin_with(
            &mgr_missing,
            &hub,
            InstallPluginRequest {
                source: "https://github.com/acme/bundle-zero".into(),
                action: Some(InstallAction::Preview),
                ..Default::default()
            },
            |_| async move { Ok(zip_bytes) },
            |_| Ok(()),
        )
        .await
        .unwrap();
        let zip_preview = zip_res.preview.unwrap();
        assert_eq!(zip_preview["preview"], true);
        assert_eq!(zip_preview["skills"], 2);
        assert_eq!(zip_preview["mcpServers"].as_array().unwrap().len(), 2);
        let serialized = zip_preview.to_string();
        assert!(!serialized.contains("do-not-persist"), "zip preview leaked secret: {serialized}");
        assert!(!missing_root.exists(), "zip preview must not create plugins_root or staging dirs");

        // 3. Existing read-only (0o555) plugins root & source dir: preview succeeds without modifying directories.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let ro_root = temp.0.join("ro-plugins");
            std::fs::create_dir_all(&ro_root).unwrap();
            std::fs::set_permissions(&ro_root, std::fs::Permissions::from_mode(0o555)).unwrap();
            std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o555)).unwrap();
            let mgr_ro = PluginManager::new(ro_root.clone(), hub.events.clone());
            let ro_res = mgr_ro
                .install(
                    &hub,
                    InstallPluginRequest {
                        source: src.to_string_lossy().into_owned(),
                        action: Some(InstallAction::Preview),
                        ..Default::default()
                    },
                )
                .await;
            std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::set_permissions(&ro_root, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert_eq!(ro_res.unwrap().preview.unwrap()["skills"], 2);
            assert_eq!(std::fs::read_dir(&ro_root).unwrap().count(), 0);
        }

        assert_eq!(crate::market::skills(&hub.store), [] as [crate::market::Skill; 0]);
        assert_eq!(crate::market::connectors(&hub.store).unwrap(), [] as [crate::market::Connector; 0]);
        assert_eq!(bundle_record(&hub, "bundle.zero.write"), BundleRecord::default());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn install_rejects_plugin_dir_traversal_and_broken_skill_rolls_back() {
        let temp = TempDirGuard(std::env::temp_dir().join(format!("codync-bundle-b1-b4-{}", Uuid::new_v4())));
        let traversal_src = temp.0.join("traversal");
        write_bundle_plugin(&traversal_src, "bundle.traversal", "1.0.0");
        let manifest_path = traversal_src.join("plugin.json");
        let mut manifest: Value = serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
        manifest["mcpServers"]["bundle-helper"]["args"] = serde_json::json!(["${PLUGIN_DIR}/safe/../../outside.mjs"]);
        std::fs::write(&manifest_path, serde_json::to_string_pretty(&manifest).unwrap()).unwrap();

        let hub = test_hub(&temp.0);
        let mgr = PluginManager::new(temp.0.join("plugins"), hub.events.clone());
        let err = mgr
            .install(
                &hub,
                InstallPluginRequest { source: traversal_src.to_string_lossy().into_owned(), ..Default::default() },
            )
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("escapes the plugin directory"), "unexpected error: {err:#}");
        assert_eq!(crate::market::skills(&hub.store), [] as [crate::market::Skill; 0]);
        assert_eq!(crate::market::connectors(&hub.store).unwrap(), [] as [crate::market::Connector; 0]);

        let broken_src = temp.0.join("broken");
        write_bundle_plugin(&broken_src, "bundle.broken", "1.0.0");
        std::fs::write(broken_src.join("skills/beta/SKILL.md"), [0xff, 0xfe, 0x00]).unwrap();
        let err2 = mgr
            .install(
                &hub,
                InstallPluginRequest { source: broken_src.to_string_lossy().into_owned(), ..Default::default() },
            )
            .await
            .unwrap_err();
        assert!(format!("{err2:#}").contains("not valid UTF-8"), "unexpected error: {err2:#}");
        assert!(crate::market::skills(&hub.store).is_empty(), "valid skill must be rolled back");
        assert!(crate::market::connectors(&hub.store).unwrap().is_empty(), "connectors must be empty");
        assert_eq!(bundle_record(&hub, "bundle.broken"), BundleRecord::default());
        assert!(!temp.0.join("plugins").join("bundle.broken").exists());
        assert_no_hidden_stage_or_backup(&temp.0.join("plugins"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn post_register_failure_rolls_back_bundle_connectors_and_skills_field_for_field() {
        let temp = TempDirGuard(std::env::temp_dir().join(format!("codync-bundle-postreg-{}", Uuid::new_v4())));
        let v1 = temp.0.join("v1");
        let v2 = temp.0.join("v2");
        write_bundle_plugin(&v1, "bundle.postreg", "1.0.0");
        write_bundle_plugin(&v2, "bundle.postreg", "2.0.0");
        // v2 removes `beta`, adds `gamma`, removes `bundle-remote`, adds `bundle-new`, updates `bundle-helper`.
        std::fs::remove_dir_all(v2.join("skills/beta")).unwrap();
        let gamma = v2.join("skills/gamma");
        std::fs::create_dir_all(&gamma).unwrap();
        std::fs::write(
            gamma.join("SKILL.md"),
            "---
name: gamma skill
description: New gamma
---
Use gamma.
",
        )
        .unwrap();
        let v2_manifest_path = v2.join("plugin.json");
        let mut v2_manifest: Value =
            serde_json::from_str(&std::fs::read_to_string(&v2_manifest_path).unwrap()).unwrap();
        v2_manifest["mcpServers"] = serde_json::json!({
            "bundle-helper": {"command": "node", "args": ["${PLUGIN_DIR}/mcp/v2.mjs"], "description": "v2 updated"},
            "bundle-new": {"url": "https://new.example.test/mcp", "description": "v2 new"}
        });
        std::fs::write(&v2_manifest_path, serde_json::to_string_pretty(&v2_manifest).unwrap()).unwrap();

        let hub = test_hub(&temp.0);
        let mgr = PluginManager::new(temp.0.join("plugins"), hub.events.clone());

        let user_conn = crate::market::Connector {
            id: "user-owned".into(),
            name: "User Owned".into(),
            description: "Keep intact".into(),
            registry_name: None,
            command: Some("npx".into()),
            args: vec!["user-tool".into()],
            env: BTreeMap::from([("USER_TOKEN".into(), "keep-me".into())]),
            url: None,
            headers: BTreeMap::new(),
            oauth: None,
            auth_revision: "user-rev".into(),
        };
        crate::market::save_connectors(&hub.store, std::slice::from_ref(&user_conn)).unwrap();

        mgr.install(&hub, InstallPluginRequest { source: v1.to_string_lossy().into_owned(), ..Default::default() })
            .await
            .unwrap();
        // Customize v1 connector env/revision so rollback must restore exact fields, not empty placeholders.
        crate::market::update_connectors(&hub.store, |items| {
            let helper = items.iter_mut().find(|c| c.name == "bundle-helper").unwrap();
            helper.env.insert("API_KEY".into(), "v1-secret".into());
            helper.auth_revision = "rev-v1".into();
            Ok(())
        })
        .unwrap();

        let before_connectors = crate::market::connectors(&hub.store).unwrap();
        let before_skills = crate::market::skills(&hub.store);
        let before_ledger = bundle_record(&hub, "bundle.postreg");
        assert_eq!(before_connectors.len(), 3);
        assert_eq!(before_skills.len(), 2);

        let mut ops = InstallOps::real_with_post_swap(|_| Ok(()));
        ops.post_register_check = Box::new(|_| bail!("simulated post-register failure"));
        let err = install_plugin_with_ops(
            &mgr,
            &hub,
            InstallPluginRequest { source: v2.to_string_lossy().into_owned(), overwrite: true, ..Default::default() },
            |_| async { unreachable!() },
            ops,
        )
        .await
        .unwrap_err();
        assert!(format!("{err:#}").contains("simulated post-register failure"));

        assert_eq!(crate::market::connectors(&hub.store).unwrap(), before_connectors);
        assert_eq!(crate::market::skills(&hub.store), before_skills);
        assert_eq!(bundle_record(&hub, "bundle.postreg"), before_ledger);
        for s in &before_skills {
            assert!(s.dir().join("SKILL.md").exists(), "skill `{}` files must survive rollback", s.id);
        }
        assert_eq!(mgr.snapshot(&hub.store).unwrap().plugins[0].version, "1.0.0");
        assert_no_hidden_stage_or_backup(&temp.0.join("plugins"));
        mgr.shutdown_all().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn installs_local_v1_eager_v2_lazy_and_disabled_cleanly() {
        let temp = TempDirGuard(std::env::temp_dir().join(format!("codync-plug-inst-local-{}", Uuid::new_v4())));
        let root = temp.0.join("plugins");
        let hub = test_hub(&temp.0);
        let mgr = PluginManager::new(root.clone(), hub.events.clone());

        let v1_src = temp.0.join("src-v1");
        let v1_marker = temp.0.join("v1.started");
        write_exec_plugin(&v1_src, "demo.v1", "1.0.0", super::super::API_VERSION, Some(&v1_marker));

        let res1 = mgr
            .install(
                &hub,
                InstallPluginRequest {
                    source: v1_src.to_string_lossy().into_owned(),
                    subpath: None,
                    overwrite: false,
                    enable: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(res1.plugin.as_ref().unwrap().id, "demo.v1");
        assert_eq!(res1.plugin.as_ref().unwrap().state, PluginState::Running);
        assert!(res1.plugin.as_ref().unwrap().enabled);
        assert!(v1_marker.exists(), "v1 plugin should start eagerly");

        let v2_src = temp.0.join("src-v2");
        let v2_marker = temp.0.join("v2.started");
        write_exec_plugin(&v2_src, "demo.v2", "1.0.0", super::super::API_VERSION_V2, Some(&v2_marker));

        let res2 = mgr
            .install(
                &hub,
                InstallPluginRequest {
                    source: v2_src.to_string_lossy().into_owned(),
                    subpath: None,
                    overwrite: false,
                    enable: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(res2.plugin.as_ref().unwrap().id, "demo.v2");
        assert_eq!(res2.plugin.as_ref().unwrap().state, PluginState::Verified);
        assert!(!v2_marker.exists(), "v2 lazy plugin must not spawn eagerly on install");

        let dis_src = temp.0.join("src-disabled");
        let dis_marker = temp.0.join("dis.started");
        write_exec_plugin(&dis_src, "demo.disabled", "1.0.0", super::super::API_VERSION, Some(&dis_marker));
        let res3 = mgr
            .install(
                &hub,
                InstallPluginRequest {
                    source: dis_src.to_string_lossy().into_owned(),
                    subpath: None,
                    overwrite: false,
                    enable: false,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(res3.plugin.as_ref().unwrap().state, PluginState::Disabled);
        assert!(!res3.plugin.as_ref().unwrap().enabled);
        assert!(!dis_marker.exists());
        assert_eq!(res3.snapshot.as_ref().unwrap().plugins.len(), 3);

        assert_no_hidden_stage_or_backup(&root);
        mgr.shutdown_all().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn installs_github_zip_with_subpath_and_wrapper_dir_offline() {
        let temp = TempDirGuard(std::env::temp_dir().join(format!("codync-plug-inst-zip-{}", Uuid::new_v4())));
        let root = temp.0.join("plugins");
        let hub = test_hub(&temp.0);
        let mgr = PluginManager::new(root.clone(), hub.events.clone());

        let manifest = serde_json::to_vec(&serde_json::json!({
            "id": "gh.zip-plugin",
            "name": "GitHub Zip Plugin",
            "version": "0.2.0",
            "apiVersion": "codync/plugin/v2",
            "entry": "bin/run.sh",
            "ui": {"dir": "ui", "entry": "index.html"}
        }))
        .unwrap();
        let zip_bytes = build_zip(
            &[
                ("repo-main/README.md", b"ignored outside subpath", false),
                ("repo-main/packages/plug/plugin.json", &manifest, false),
                ("repo-main/packages/plug/bin/run.sh", b"#!/bin/sh\nexit 0\n", true),
                ("repo-main/packages/plug/ui/index.html", b"<p>ok</p>", false),
            ],
            &[],
        );

        let res = install_plugin_with(
            &mgr,
            &hub,
            InstallPluginRequest {
                source: "https://github.com/acme/repo/tree/main/packages".into(),
                subpath: Some("plug".into()),
                overwrite: false,
                enable: true,
                ..Default::default()
            },
            move |gh| async move {
                assert_eq!(gh.owner, "acme");
                assert_eq!(gh.repo, "repo");
                assert_eq!(gh.branch.as_deref(), Some("main"));
                assert_eq!(gh.subpath.as_deref(), Some(Path::new("packages/plug")));
                Ok(zip_bytes)
            },
            |_| Ok(()),
        )
        .await
        .unwrap();

        assert_eq!(res.plugin.as_ref().unwrap().id, "gh.zip-plugin");
        assert_eq!(res.plugin.as_ref().unwrap().version, "0.2.0");
        assert!(root.join("gh.zip-plugin/ui/index.html").is_file());
        assert!(!root.join("gh.zip-plugin/README.md").exists());
        assert_no_hidden_stage_or_backup(&root);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rejects_ssrf_traversal_symlinks_zip_slip_and_bad_manifests_without_staging_leaks() {
        let temp = TempDirGuard(std::env::temp_dir().join(format!("codync-plug-inst-sec-{}", Uuid::new_v4())));
        let root = temp.0.join("plugins");
        let hub = test_hub(&temp.0);
        let mgr = PluginManager::new(root.clone(), hub.events.clone());

        for bad_url in [
            "",
            "http://github.com/acme/repo",
            "file:///etc/passwd",
            "https://evil.example/acme/repo",
            "https://user:secret@github.com/acme/repo",
            "https://github.com:8443/acme/repo",
            "https://github.com/acme/repo?token=abc",
            "https://github.com/acme/repo#frag",
            "https://github.com/acme/repo/blob/main/file",
        ] {
            assert!(parse_source(bad_url, None).is_err(), "expected URL rejection for {bad_url:?}");
        }

        // Traversal in subpath.
        let valid_src = temp.0.join("valid-src");
        write_exec_plugin(&valid_src, "safe.plug", "1.0.0", super::super::API_VERSION_V2, None);
        assert!(
            mgr.install(
                &hub,
                InstallPluginRequest {
                    source: valid_src.to_string_lossy().into_owned(),
                    subpath: Some("../escape".into()),
                    overwrite: false,
                    enable: true,
                    ..Default::default()
                },
            )
            .await
            .is_err()
        );

        // Symlink inside local source directory.
        #[cfg(unix)]
        {
            let sym_src = temp.0.join("sym-src");
            write_exec_plugin(&sym_src, "sym.plug", "1.0.0", super::super::API_VERSION_V2, None);
            let outside = temp.0.join("outside-secret.txt");
            std::fs::write(&outside, "secret").unwrap();
            std::os::unix::fs::symlink(&outside, sym_src.join("leak.txt")).unwrap();
            assert!(
                mgr.install(
                    &hub,
                    InstallPluginRequest {
                        source: sym_src.to_string_lossy().into_owned(),
                        subpath: None,
                        overwrite: false,
                        enable: true,
                        ..Default::default()
                    },
                )
                .await
                .is_err()
            );
            assert!(!root.join("sym.plug").exists());
        }

        // Zip Slip & symlink in zip archive.
        let manifest = serde_json::to_vec(&serde_json::json!({
            "id": "zip.evil",
            "name": "Evil",
            "version": "1.0.0",
            "apiVersion": "codync/plugin/v2",
            "entry": "run.sh"
        }))
        .unwrap();
        let zip_slip = build_zip(
            &[("plugin.json", &manifest, false), ("run.sh", b"#!/bin/sh\n", true), ("../../etc/passwd", b"x", false)],
            &[],
        );
        assert!(
            install_plugin_with(
                &mgr,
                &hub,
                InstallPluginRequest {
                    source: "https://github.com/acme/evil".into(),
                    subpath: None,
                    overwrite: false,
                    enable: true,
                    ..Default::default()
                },
                move |_| async move { Ok(zip_slip) },
                |_| Ok(()),
            )
            .await
            .is_err()
        );

        let zip_sym = build_zip(
            &[("plugin.json", &manifest, false), ("run.sh", b"#!/bin/sh\n", true)],
            &[("ui/link", "/etc/passwd")],
        );
        assert!(
            install_plugin_with(
                &mgr,
                &hub,
                InstallPluginRequest {
                    source: "https://github.com/acme/evil".into(),
                    subpath: None,
                    overwrite: false,
                    enable: true,
                    ..Default::default()
                },
                move |_| async move { Ok(zip_sym) },
                |_| Ok(()),
            )
            .await
            .is_err()
        );

        // Invalid plugin.json.
        let bad_manifest_dir = temp.0.join("bad-manifest");
        std::fs::create_dir_all(&bad_manifest_dir).unwrap();
        std::fs::write(bad_manifest_dir.join("plugin.json"), r#"{"id":"../bad"}"#).unwrap();
        assert!(
            mgr.install(
                &hub,
                InstallPluginRequest {
                    source: bad_manifest_dir.to_string_lossy().into_owned(),
                    subpath: None,
                    overwrite: false,
                    enable: true,
                    ..Default::default()
                },
            )
            .await
            .is_err()
        );

        assert!(!root.join("zip.evil").exists());
        assert_no_hidden_stage_or_backup(&root);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn overwrite_upgrades_running_plugin_and_rolls_back_on_verification_failure() {
        let temp = TempDirGuard(std::env::temp_dir().join(format!("codync-plug-inst-over-{}", Uuid::new_v4())));
        let root = temp.0.join("plugins");
        let hub = test_hub(&temp.0);
        let mgr = PluginManager::new(root.clone(), hub.events.clone());

        let v1_src = temp.0.join("v1");
        let started_marker = temp.0.join("runs.log");
        write_exec_plugin(&v1_src, "up.plug", "1.0.0", super::super::API_VERSION, Some(&started_marker));

        let installed = mgr
            .install(
                &hub,
                InstallPluginRequest {
                    source: v1_src.to_string_lossy().into_owned(),
                    subpath: None,
                    overwrite: false,
                    enable: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(installed.plugin.as_ref().unwrap().version, "1.0.0");
        assert_eq!(installed.plugin.as_ref().unwrap().state, PluginState::Running);

        // Conflict when overwrite=false.
        let v2_src = temp.0.join("v2");
        write_exec_plugin(&v2_src, "up.plug", "2.0.0", super::super::API_VERSION, Some(&started_marker));
        let conflict = mgr
            .install(
                &hub,
                InstallPluginRequest {
                    source: v2_src.to_string_lossy().into_owned(),
                    subpath: None,
                    overwrite: false,
                    enable: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(conflict.downcast_ref::<BridgeError>(), Some(BridgeError::Conflict(_))));
        assert_eq!(mgr.snapshot(&hub.store).unwrap().plugins[0].version, "1.0.0");

        // Simulated post-swap failure rolls back cleanly to 1.0.0.
        let rollback_err = install_plugin_with(
            &mgr,
            &hub,
            InstallPluginRequest {
                source: v2_src.to_string_lossy().into_owned(),
                subpath: None,
                overwrite: true,
                enable: true,
                ..Default::default()
            },
            |_| async { unreachable!() },
            |_| bail!("simulated post-swap check failure"),
        )
        .await
        .unwrap_err();
        assert!(rollback_err.to_string().contains("simulated post-swap check failure"));
        let snap_after_rollback = mgr.snapshot(&hub.store).unwrap();
        assert_eq!(snap_after_rollback.plugins.len(), 1);
        assert_eq!(snap_after_rollback.plugins[0].version, "1.0.0");
        assert_eq!(snap_after_rollback.plugins[0].state, PluginState::Running);
        let ui_html = std::fs::read_to_string(root.join("up.plug/ui/index.html")).unwrap();
        assert!(ui_html.contains("up.plug@1.0.0"));
        assert_no_hidden_stage_or_backup(&root);

        // Real overwrite=true succeeds and upgrades to 2.0.0.
        let upgraded = mgr
            .install(
                &hub,
                InstallPluginRequest {
                    source: v2_src.to_string_lossy().into_owned(),
                    subpath: None,
                    overwrite: true,
                    enable: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(upgraded.plugin.as_ref().unwrap().version, "2.0.0");
        assert_eq!(upgraded.plugin.as_ref().unwrap().state, PluginState::Running);
        let ui_html_v2 = std::fs::read_to_string(root.join("up.plug/ui/index.html")).unwrap();
        assert!(ui_html_v2.contains("up.plug@2.0.0"));
        assert_no_hidden_stage_or_backup(&root);

        let log_content = std::fs::read_to_string(&started_marker).unwrap();
        assert!(log_content.contains("1.0.0\n"));
        assert!(log_content.contains("2.0.0\n"));

        mgr.shutdown_all().await;
    }

    fn setup_running_v1(
        temp: &TempDirGuard,
        plugin_id: &str,
    ) -> (PathBuf, Arc<Hub>, Arc<PluginManager>, PathBuf, PathBuf) {
        let root = temp.0.join("plugins");
        let hub = test_hub(&temp.0);
        let mgr = PluginManager::new(root.clone(), hub.events.clone());
        let v1_src = temp.0.join("v1");
        let v2_src = temp.0.join("v2");
        let started_marker = temp.0.join("runs.log");
        write_exec_plugin(&v1_src, plugin_id, "1.0.0", super::super::API_VERSION, Some(&started_marker));
        write_exec_plugin(&v2_src, plugin_id, "2.0.0", super::super::API_VERSION, Some(&started_marker));
        (root, hub, mgr, v1_src, v2_src)
    }

    fn assert_v1_restored(mgr: &PluginManager, hub: &Hub, root: &Path, plugin_id: &str, marker: &Path) {
        let snap = mgr.snapshot(&hub.store).unwrap();
        assert_eq!(snap.plugins.len(), 1);
        assert_eq!(snap.plugins[0].id, plugin_id);
        assert_eq!(snap.plugins[0].version, "1.0.0");
        assert_eq!(snap.plugins[0].state, PluginState::Running);
        assert!(snap.plugins[0].enabled);
        let ui_html = std::fs::read_to_string(root.join(plugin_id).join("ui/index.html")).unwrap();
        assert!(ui_html.contains(&format!("{plugin_id}@1.0.0")));
        let log_content = std::fs::read_to_string(marker).unwrap();
        assert!(
            log_content.matches("1.0.0\n").count() >= 2,
            "expected v1 plugin to be restarted after rollback, marker was: {log_content:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn overwrite_rolls_back_and_restarts_old_plugin_on_kv_read_failure() {
        let temp = TempDirGuard(std::env::temp_dir().join(format!("codync-plug-inst-kvfail-{}", Uuid::new_v4())));
        let (root, hub, mgr, v1_src, v2_src) = setup_running_v1(&temp, "kvfail.plug");
        let marker = temp.0.join("runs.log");

        let installed = mgr
            .install(
                &hub,
                InstallPluginRequest {
                    source: v1_src.to_string_lossy().into_owned(),
                    subpath: None,
                    overwrite: false,
                    enable: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(installed.plugin.as_ref().unwrap().state, PluginState::Running);

        let mut ops = InstallOps::real_with_post_swap(|_| Ok(()));
        ops.read_plugins_state = Box::new(|_, _| bail!("simulated kv read failure"));

        let err = install_plugin_with_ops(
            &mgr,
            &hub,
            InstallPluginRequest {
                source: v2_src.to_string_lossy().into_owned(),
                subpath: None,
                overwrite: true,
                enable: true,
                ..Default::default()
            },
            |_| async { unreachable!() },
            ops,
        )
        .await
        .unwrap_err();
        assert!(format!("{err:#}").contains("simulated kv read failure"), "unexpected error: {err:#}");
        assert_v1_restored(&mgr, &hub, &root, "kvfail.plug", &marker);
        assert_no_hidden_stage_or_backup(&root);

        mgr.shutdown_all().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn overwrite_rolls_back_and_restarts_old_plugin_on_backup_rename_failure() {
        let temp = TempDirGuard(std::env::temp_dir().join(format!("codync-plug-inst-bakfail-{}", Uuid::new_v4())));
        let (root, hub, mgr, v1_src, v2_src) = setup_running_v1(&temp, "bakfail.plug");
        let marker = temp.0.join("runs.log");

        mgr.install(
            &hub,
            InstallPluginRequest {
                source: v1_src.to_string_lossy().into_owned(),
                subpath: None,
                overwrite: false,
                enable: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let mut ops = InstallOps::real_with_post_swap(|_| Ok(()));
        ops.rename_dir = Box::new(|from, to| {
            if to.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(".backup-")) {
                bail!("simulated backup rename failure");
            }
            default_rename_dir(from, to)
        });

        let err = install_plugin_with_ops(
            &mgr,
            &hub,
            InstallPluginRequest {
                source: v2_src.to_string_lossy().into_owned(),
                subpath: None,
                overwrite: true,
                enable: true,
                ..Default::default()
            },
            |_| async { unreachable!() },
            ops,
        )
        .await
        .unwrap_err();
        assert!(format!("{err:#}").contains("simulated backup rename failure"), "unexpected error: {err:#}");
        assert_v1_restored(&mgr, &hub, &root, "bakfail.plug", &marker);
        assert_no_hidden_stage_or_backup(&root);

        mgr.shutdown_all().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn overwrite_rolls_back_and_restarts_old_plugin_on_swap_rename_failure() {
        let temp = TempDirGuard(std::env::temp_dir().join(format!("codync-plug-inst-swapfail-{}", Uuid::new_v4())));
        let (root, hub, mgr, v1_src, v2_src) = setup_running_v1(&temp, "swapfail.plug");
        let marker = temp.0.join("runs.log");

        mgr.install(
            &hub,
            InstallPluginRequest {
                source: v1_src.to_string_lossy().into_owned(),
                subpath: None,
                overwrite: false,
                enable: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let mut ops = InstallOps::real_with_post_swap(|_| Ok(()));
        ops.rename_dir = Box::new(|from, to| {
            if from.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(".staging-")) {
                bail!("simulated swap rename failure");
            }
            default_rename_dir(from, to)
        });

        let err = install_plugin_with_ops(
            &mgr,
            &hub,
            InstallPluginRequest {
                source: v2_src.to_string_lossy().into_owned(),
                subpath: None,
                overwrite: true,
                enable: true,
                ..Default::default()
            },
            |_| async { unreachable!() },
            ops,
        )
        .await
        .unwrap_err();
        assert!(format!("{err:#}").contains("simulated swap rename failure"), "unexpected error: {err:#}");
        assert_v1_restored(&mgr, &hub, &root, "swapfail.plug", &marker);
        assert_no_hidden_stage_or_backup(&root);

        mgr.shutdown_all().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn install_propagates_staging_and_backup_cleanup_failures() {
        let temp = TempDirGuard(std::env::temp_dir().join(format!("codync-plug-inst-cleanfail-{}", Uuid::new_v4())));
        let (root, hub, mgr, v1_src, v2_src) = setup_running_v1(&temp, "cleanfail.plug");
        let marker = temp.0.join("runs.log");

        mgr.install(
            &hub,
            InstallPluginRequest {
                source: v1_src.to_string_lossy().into_owned(),
                subpath: None,
                overwrite: false,
                enable: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        // 1. Swap rename fails AND staging cleanup fails -> both errors must propagate, while backup rollback & v1 restart succeed.
        let mut ops_staging_fail = InstallOps::real_with_post_swap(|_| Ok(()));
        ops_staging_fail.rename_dir = Box::new(|from, to| {
            if from.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(".staging-")) {
                bail!("simulated swap rename failure");
            }
            default_rename_dir(from, to)
        });
        ops_staging_fail.remove_dir = Box::new(|path| {
            if path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(".staging-")) {
                bail!("simulated staging cleanup failure");
            }
            default_remove_dir(path)
        });

        let err = install_plugin_with_ops(
            &mgr,
            &hub,
            InstallPluginRequest {
                source: v2_src.to_string_lossy().into_owned(),
                subpath: None,
                overwrite: true,
                enable: true,
                ..Default::default()
            },
            |_| async { unreachable!() },
            ops_staging_fail,
        )
        .await
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("simulated swap rename failure"), "missing primary err: {msg}");
        assert!(msg.contains("simulated staging cleanup failure"), "cleanup err was swallowed: {msg}");
        assert_v1_restored(&mgr, &hub, &root, "cleanfail.plug", &marker);

        // Clean up the intentionally un-deleted `.staging-*` dir before testing backup commit cleanup failure.
        for entry in std::fs::read_dir(&root).unwrap().flatten() {
            let name = entry.file_name();
            if name.to_str().is_some_and(|n| n.starts_with(".staging-")) {
                std::fs::remove_dir_all(entry.path()).unwrap();
            }
            assert!(!name.to_str().is_some_and(|n| n.starts_with(".backup-")));
        }

        // 2. Swap & KV succeed, but BackupGuard::commit_with cleanup fails -> error must propagate, not be swallowed.
        let mut ops_backup_clean_fail = InstallOps::real_with_post_swap(|_| Ok(()));
        ops_backup_clean_fail.remove_dir = Box::new(|path| {
            if path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(".backup-")) {
                bail!("simulated backup cleanup failure");
            }
            default_remove_dir(path)
        });

        let err2 = install_plugin_with_ops(
            &mgr,
            &hub,
            InstallPluginRequest {
                source: v2_src.to_string_lossy().into_owned(),
                subpath: None,
                overwrite: true,
                enable: true,
                ..Default::default()
            },
            |_| async { unreachable!() },
            ops_backup_clean_fail,
        )
        .await
        .unwrap_err();
        let msg2 = format!("{err2:#}");
        assert!(msg2.contains("backup cleanup failed"), "missing backup cleanup context: {msg2}");
        assert!(msg2.contains("simulated backup cleanup failure"), "backup cleanup err was swallowed: {msg2}");

        mgr.shutdown_all().await;
    }
}
