//! Skills: the anthropics/skills catalog, downloads, hand-written skills and the profile's skills block.

use super::{SKILLS_REPO, Skill, TIMEOUT, UA, save, skills, skills_dir, slug, unique_id};
use crate::LockExt;
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::future::Future;
use std::io::{Cursor, Read as _};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use zip::ZipArchive;

static SKILL_CATALOG: Mutex<Option<(Instant, Value)>> = Mutex::new(None);
static SKILLS_LOCK: Mutex<()> = Mutex::new(());

/// `Skill::source` of a skill written in Codync rather than downloaded.
const CUSTOM: &str = "custom";

/// `name` and `description` from a SKILL.md front matter, including a folded `description: >` block.
pub(crate) fn front_matter(md: &str) -> (Option<String>, Option<String>) {
    let mut name = None;
    let mut description = None;
    let mut lines = md.lines();
    if lines.next().map(str::trim) != Some("---") {
        return (None, None);
    }
    let mut lines = lines.take_while(|l| l.trim() != "---").peekable();
    while let Some(line) = lines.next() {
        let Some((key, v)) = line.split_once(':').filter(|(k, _)| matches!(*k, "name" | "description")) else {
            continue;
        };
        let mut v = v.trim().trim_matches('"').to_owned();
        // A YAML block (`>`, `|-`, …): the indented lines under it.
        if matches!(v.as_str(), ">" | "|" | ">-" | "|-" | ">+" | "|+") {
            let mut parts = vec![];
            while let Some(next) = lines.next_if(|l| l.starts_with([' ', '\t']) || l.trim().is_empty()) {
                parts.push(next.trim());
            }
            v = parts.into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ");
        }
        if key == "name" { name = Some(v) } else { description = Some(v) }
    }
    (name, description)
}

/// `SKILL.md` without its front matter: what a skill tells the agent to do.
pub(crate) fn body(md: &str) -> &str {
    let mut lines = md.split_inclusive('\n');
    if lines.next().map(str::trim) != Some("---") {
        return md.trim();
    }
    let mut at = md.find('\n').map_or(md.len(), |i| i + 1);
    for line in lines {
        at += line.len();
        if line.trim() == "---" {
            return md[at..].trim();
        }
    }
    ""
}

/// One entry on a public GitHub tree page.
struct TreeEntry {
    name: String,
    path: String,
    dir: bool,
}

/// Folders and files on the public tree page. The contents API shares a 60-request hour
/// with every other unauthenticated call from this computer, and answers 403 once that
/// quota is spent, so the catalog never uses it.
async fn tree_entries(repo_path: &str) -> Result<Vec<TreeEntry>> {
    let url = format!("https://github.com/{SKILLS_REPO}/tree/main/{repo_path}");
    // github.com sometimes answers the first handshake with a non-TLS record. One try
    // then surfaces as the red error under the list, so the catalog tries again.
    let mut last = anyhow!("listing skills on GitHub");
    for attempt in 0u64..3 {
        match fetch_tree_page(&url).await {
            Ok(html) => return parse_tree_entries(&html).context("listing skills on GitHub"),
            Err(e) if attempt < 2 => {
                last = e;
                tokio::time::sleep(Duration::from_millis(300 * (attempt + 1))).await;
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

async fn fetch_tree_page(url: &str) -> Result<String> {
    let response = crate::http()
        .get(url)
        .header("user-agent", UA)
        .timeout(TIMEOUT)
        .send()
        .await
        .context("listing skills on GitHub")?;
    response.text().await.context("listing skills on GitHub")
}

/// `items` in the tree page's embedded catalog: name, path, and whether it is a directory.
fn parse_tree_entries(html: &str) -> Result<Vec<TreeEntry>> {
    const MARK: &str = r#"data-target="react-app.embeddedData">"#;
    let start = html.find(MARK).context("the skill list page has no catalog")?;
    let json = &html[start + MARK.len()..];
    let end = json.find("</script>").context("the skill list page has no catalog")?;
    let value: Value = serde_json::from_str(&json[..end]).context("the skill list page")?;
    let items = value["payload"]["codeViewTreeRoute"]["tree"]["items"]
        .as_array()
        .context("the skill list page has no catalog")?
        .clone();
    Ok(items
        .into_iter()
        .filter_map(|item| {
            let name = item["name"].as_str()?.to_owned();
            let path = item["path"].as_str()?.to_owned();
            // Names become paths: plain file names only.
            if name.is_empty() || name.starts_with('.') || name.contains(['/', '\\']) {
                return None;
            }
            Some(TreeEntry { name, path, dir: item["contentType"] == "directory" })
        })
        .collect())
}

/// Skills published in anthropics/skills, with their `SKILL.md` body (cached for an hour).
async fn catalog() -> Result<Value> {
    let cached = SKILL_CATALOG
        .locked()
        .as_ref()
        .filter(|(at, _)| at.elapsed() < Duration::from_hours(1))
        .map(|(_, v)| v.clone());
    let catalog = if let Some(v) = cached {
        v
    } else {
        let names: Vec<String> =
            tree_entries("skills").await?.into_iter().filter(|entry| entry.dir).map(|entry| entry.name).collect();
        let fetches = names.iter().map(|dir| async move {
            let url = format!("https://raw.githubusercontent.com/{SKILLS_REPO}/main/skills/{dir}/SKILL.md");
            let md = crate::http().get(&url).header("user-agent", UA).timeout(TIMEOUT).send().await.ok()?.text().await.ok()?;
            let (name, description) = front_matter(&md);
            Some(json!({"source": dir, "name": name.unwrap_or_else(|| dir.clone()), "description": description.unwrap_or_default(), "body": body(&md)}))
        });
        let v = Value::Array(futures::future::join_all(fetches).await.into_iter().flatten().collect());
        *SKILL_CATALOG.locked() = Some((Instant::now(), v.clone()));
        v
    };
    Ok(catalog)
}

/// The anthropics/skills catalog for the Marketplace (bodies come one at a time from `skill_details`).
pub async fn browse_skills(store: &crate::store::Store) -> Result<Value> {
    let installed: Vec<String> = skills(store).into_iter().filter(|s| s.source == SKILLS_REPO).map(|s| s.id).collect();
    let items: Vec<Value> = catalog()
        .await?
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| {
            let mut s = s.clone();
            if let Some(o) = s.as_object_mut() {
                o.remove("body");
            }
            // The id `install_skill` gives it, which clients match against the installed list for its Added mark.
            let id = slug(s["source"].as_str().unwrap_or_default());
            // Only for apps before 2.56.2: newer ones read Added from the installed list. Goes at the next minApp raise.
            s["installed"] = json!(installed.contains(&id));
            s["installedId"] = json!(id);
            s
        })
        .collect();
    Ok(json!({"items": items}))
}

/// A skill's instructions for its details sheet: an installed one by `id` (read from disk),
/// a catalog one by `source`. Only names from those lists are looked up, never a path.
pub async fn skill_details(store: &crate::store::Store, b: &Value) -> Result<Value> {
    const MAX: usize = 256 * 1024;
    let mut markdown = if let Some(id) = b["id"].as_str() {
        let s = skills(store).into_iter().find(|s| s.id == id).ok_or_else(|| anyhow!("Unknown skill"))?;
        let md = tokio::fs::read_to_string(s.dir().join("SKILL.md")).await.context("reading the skill")?;
        body(&md).to_owned()
    } else {
        let source = b["source"].as_str().ok_or_else(|| anyhow!("`id` or `source` is required"))?;
        let catalog = catalog().await?;
        let s = catalog.as_array().into_iter().flatten().find(|s| s["source"] == source);
        s.ok_or_else(|| anyhow!("Unknown skill"))?["body"].as_str().unwrap_or_default().to_owned()
    };
    if markdown.len() > MAX {
        let mut end = MAX;
        while !markdown.is_char_boundary(end) {
            end -= 1;
        }
        markdown.truncate(end);
        markdown.push_str("\n\n…");
    }
    Ok(json!({"markdown": markdown}))
}

const MAX_SKILL_FILE: usize = 1_000_000;

/// One skill file, or nothing when it is over [`MAX_SKILL_FILE`]. Reading stops at the limit.
async fn skill_file(url: &str) -> Result<Option<Vec<u8>>> {
    let mut response = crate::http().get(url).header("user-agent", UA).timeout(TIMEOUT).send().await?;
    if response.content_length().is_some_and(|size| size > MAX_SKILL_FILE as u64) {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if bytes.len().saturating_add(chunk.len()) > MAX_SKILL_FILE {
            return Ok(None);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(Some(bytes))
}

/// Downloads a skill folder from anthropics/skills (files up to 1 MB, two levels deep).
async fn download_dir(repo_path: &str, dest: &std::path::Path, depth: u8) -> Result<()> {
    let listing = tree_entries(repo_path).await?;
    tokio::fs::create_dir_all(dest).await?;
    for entry in listing {
        // The page's path has to be the folder we asked for, not somewhere else.
        if entry.path != format!("{repo_path}/{}", entry.name) {
            continue;
        }
        if entry.dir {
            if depth > 0 {
                Box::pin(download_dir(&entry.path, &dest.join(&entry.name), depth - 1)).await?;
            }
            continue;
        }
        let url = format!("https://raw.githubusercontent.com/{SKILLS_REPO}/main/{}", entry.path);
        if let Some(bytes) = skill_file(&url).await? {
            tokio::fs::write(dest.join(entry.name), &bytes).await?;
        }
    }
    Ok(())
}

/// Read/modify/write of the installed list, one at a time, so a skill a bot saves while another
/// downloads can't drop either.
fn update_skills<T>(store: &crate::store::Store, change: impl FnOnce(&mut Vec<Skill>) -> Result<T>) -> Result<T> {
    let _guard = SKILLS_LOCK.locked();
    let mut all = skills(store);
    let result = change(&mut all)?;
    save(store, "skills", &all)?;
    Ok(result)
}

/// The downloaded skill already installed as `id`, or `None` once its folder is taken for the download (under the
/// lock, so a skill written meanwhile picks another id). A written skill that has the id blocks the download.
fn reserve_download(store: &crate::store::Store, id: &str) -> Result<Option<Value>> {
    let _guard = SKILLS_LOCK.locked();
    match skills(store).into_iter().find(|s| s.id == id) {
        Some(s) if s.source == SKILLS_REPO => Ok(Some(s.public())),
        Some(s) => bail!("The skill {} written in Codync has the id {id}: remove it to add this one", s.name),
        None => {
            std::fs::create_dir_all(skills_dir().join(id))?;
            Ok(None)
        }
    }
}

pub async fn install_skill(store: &crate::store::Store, source: &str) -> Result<Value> {
    let id = slug(source);
    if let Some(installed) = reserve_download(store, &id)? {
        return Ok(installed);
    }
    let dest = skills_dir().join(&id);
    download_dir(&format!("skills/{source}"), &dest, 2).await.context("downloading the skill")?;
    let md = tokio::fs::read_to_string(dest.join("SKILL.md")).await.context("the skill has no SKILL.md")?;
    let (name, description) = front_matter(&md);
    let s = Skill {
        id,
        name: name.unwrap_or_else(|| source.to_owned()),
        description: description.unwrap_or_default(),
        source: SKILLS_REPO.into(),
        written_by: None,
    };
    update_skills(store, |all| {
        if !all.iter().any(|x| x.id == s.id) {
            all.push(s.clone());
        }
        Ok(s.public())
    })
}

/// A skill written in Codync (by the user, or by the bot `written_by`): a name, when to use it, and the instructions.
pub fn add_custom_skill(
    store: &crate::store::Store,
    name: &str,
    description: &str,
    body: &str,
    written_by: Option<&str>,
) -> Result<Skill> {
    let name = name.trim();
    if name.is_empty() {
        bail!("`name` is required");
    }
    update_skills(store, |all| {
        // A folder the list doesn't have yet (a download in progress) is taken too.
        let folders = std::fs::read_dir(skills_dir()).into_iter().flatten().flatten();
        let taken: Vec<String> =
            all.iter().map(|s| s.id.clone()).chain(folders.filter_map(|f| f.file_name().into_string().ok())).collect();
        let s = Skill {
            id: unique_id(name, &taken),
            name: one_line(name),
            description: one_line(description),
            source: CUSTOM.into(),
            written_by: written_by.map(str::to_owned),
        };
        write_skill_md(&s, body)?;
        all.push(s.clone());
        Ok(s)
    })
}

/// New text for a skill `bot` wrote; files beside its `SKILL.md` stay. The user's and other bots' skills stay as
/// they are.
pub fn update_custom_skill(
    store: &crate::store::Store,
    bot: &str,
    id: &str,
    name: &str,
    description: &str,
    body: &str,
) -> Result<Skill> {
    update_skills(store, |all| {
        let s = all.iter_mut().find(|s| s.id == id).ok_or_else(|| anyhow!("There's no skill with the id {id}"))?;
        if s.written_by.as_deref() != Some(bot) {
            bail!("{} wasn't saved by you: only skills you saved can be changed", s.name);
        }
        s.name = one_line(name);
        s.description = one_line(description);
        write_skill_md(s, body)?;
        Ok(s.clone())
    })
}

/// A name or description for the front matter, which takes one line each.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn write_skill_md(s: &Skill, body: &str) -> Result<()> {
    std::fs::create_dir_all(s.dir())?;
    std::fs::write(
        s.dir().join("SKILL.md"),
        format!("---\nname: {}\ndescription: {}\n---\n\n{}\n", s.name, s.description, body.trim()),
    )?;
    Ok(())
}

pub fn list_skills(store: &crate::store::Store) -> Value {
    json!({"items": skills(store).iter().map(Skill::public).collect::<Vec<_>>()})
}

pub fn remove_skill(store: &crate::store::Store, id: &str) -> Result<()> {
    update_skills(store, |all| {
        if let Some(s) = all.iter().find(|s| s.id == id) {
            let _ = std::fs::remove_dir_all(s.dir());
        }
        all.retain(|s| s.id != id);
        Ok(())
    })
}

pub(crate) fn restore_plugin_skill(store: &crate::store::Store, skill: &Skill) -> Result<()> {
    update_skills(store, |all| {
        if !all.iter().any(|s| s.id == skill.id) {
            all.push(skill.clone());
        }
        Ok(())
    })
}

const MAX_SKILL_MD: usize = 256 * 1024;
const MAX_SKILL_FILES: usize = 256;
const MAX_SKILL_BYTES: usize = 16 * 1024 * 1024;
const MAX_SCAN_DEPTH: usize = 6;
const MAX_NAME_CHARS: usize = 64;
const MAX_DESCRIPTION_CHARS: usize = 1024;
const MAX_ARCHIVE_BYTES: usize = 32 * 1024 * 1024;
const MAX_ZIP_ENTRIES: usize = 5_000;
const MAX_ZIP_INFLATED_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Clone, Debug, serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ImportSkipped {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub reason: String,
}

#[derive(Clone, Debug, serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ImportError {
    pub path: String,
    pub error: String,
}

#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportSkillsResult {
    pub added: Vec<Value>,
    pub skipped: Vec<ImportSkipped>,
    pub errors: Vec<ImportError>,
}

#[derive(Debug, PartialEq, Eq)]
enum ImportSource {
    GitHub { owner: String, repo: String, branch: Option<String>, subpath: Option<String>, normalized_source: String },
    Local { canonical_root: PathBuf, scan_root: PathBuf, normalized_source: String },
}

/// Imports a batch of skills from a whitelisted GitHub repository URL or an existing local directory.
/// Skills are added to the library (`written_by: None`) without auto-enabling on existing bots.
pub async fn import_skills(
    store: &crate::store::Store,
    source: &str,
    subpath: Option<&str>,
) -> Result<ImportSkillsResult> {
    import_skills_with(store, source, subpath, fetch_github_zip).await
}

struct PreparedSkill {
    rel_label: String,
    name: String,
    description: String,
    md_bytes: Vec<u8>,
    companions: Vec<(PathBuf, Vec<u8>)>,
}

struct PreparedBatch {
    skills: Vec<PreparedSkill>,
    errors: Vec<ImportError>,
}

async fn import_skills_with<F, Fut>(
    store: &crate::store::Store,
    source: &str,
    subpath: Option<&str>,
    fetch_zip: F,
) -> Result<ImportSkillsResult>
where
    F: FnOnce(String, String, Option<String>) -> Fut,
    Fut: Future<Output = Result<Vec<u8>>>,
{
    let (normalized_source, batch) = match parse_import_source(source, subpath)? {
        ImportSource::GitHub { owner, repo, branch, subpath, normalized_source } => {
            let bytes = fetch_zip(owner, repo.clone(), branch).await?;
            let batch =
                tokio::task::spawn_blocking(move || prepare_from_zip_bytes(&bytes, subpath.as_deref(), true, &repo))
                    .await??;
            (normalized_source, batch)
        }
        ImportSource::Local { canonical_root, scan_root, normalized_source } => {
            let batch =
                tokio::task::spawn_blocking(move || prepare_from_local_dir(&canonical_root, &scan_root)).await?;
            (normalized_source, batch)
        }
    };
    install_prepared_batch(store, &normalized_source, batch)
}

fn install_prepared_batch(
    store: &crate::store::Store,
    normalized_source: &str,
    batch: PreparedBatch,
) -> Result<ImportSkillsResult> {
    install_prepared_batch_with(store, normalized_source, batch, write_prepared_skill_files)
}

/// Imports bundled skills from a directory already confinement-checked by the plugin manifest.
/// The only difference from a regular local import is the caller-chosen `source` label
/// (`plugin:<id>`); nothing is enabled on any bot.
pub(crate) fn import_plugin_skills_from_dir(
    store: &crate::store::Store,
    dir: &std::path::Path,
    source: &str,
) -> Result<ImportSkillsResult> {
    let canonical = std::fs::canonicalize(dir).context("bundled skill directory does not exist")?;
    ensure!(canonical.is_dir(), "bundled skill path is not a directory");
    let batch = prepare_from_local_dir(&canonical, &canonical);
    if !batch.errors.is_empty() {
        return Ok(ImportSkillsResult { added: Vec::new(), skipped: Vec::new(), errors: batch.errors });
    }
    install_prepared_batch(store, source, batch)
}

fn install_prepared_batch_with<W>(
    store: &crate::store::Store,
    normalized_source: &str,
    batch: PreparedBatch,
    mut write_files: W,
) -> Result<ImportSkillsResult>
where
    W: FnMut(&std::path::Path, &PreparedSkill) -> Result<()>,
{
    let mut added = Vec::new();
    let mut skipped = Vec::new();
    let mut errors = batch.errors;

    for item in batch.skills {
        let registered = match register_imported_skill(store, &item.name, &item.description, normalized_source)? {
            RegisterOutcome::Skipped(skip) => {
                skipped.push(skip);
                continue;
            }
            RegisterOutcome::Registered(s) => s,
        };
        let dest = registered.dir();
        if let Err(e) = write_files(&dest, &item) {
            let _ = remove_skill(store, &registered.id);
            errors.push(ImportError { path: item.rel_label, error: e.to_string() });
            continue;
        }
        added.push(registered.public());
    }

    Ok(ImportSkillsResult { added, skipped, errors })
}

fn write_prepared_skill_files(dest: &std::path::Path, item: &PreparedSkill) -> Result<()> {
    std::fs::write(dest.join("SKILL.md"), &item.md_bytes)?;
    for (rel, data) in &item.companions {
        let target = dest.join(rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&target, data)?;
    }
    Ok(())
}

fn normalize_subpath(subpath: Option<&str>) -> Result<Option<String>> {
    let Some(raw) = subpath.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if raw.starts_with('/') || raw.starts_with('\\') || raw.contains(['\\', ':', '\0']) {
        bail!("`subpath` must be a relative path inside the source");
    }
    let trimmed = raw.trim_end_matches('/');
    let mut parts = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            bail!("`subpath` contains an invalid path segment");
        }
        parts.push(seg);
    }
    Ok((!parts.is_empty()).then(|| parts.join("/")))
}

fn is_valid_github_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && seg.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn parse_import_source(source: &str, subpath: Option<&str>) -> Result<ImportSource> {
    let source = source.trim();
    if source.is_empty() {
        bail!("`source` is required");
    }
    let extra_subpath = normalize_subpath(subpath)?;

    if source.contains("://") || source.starts_with("http:") || source.starts_with("https:") {
        let parsed = url::Url::parse(source).context("invalid repository URL")?;
        if parsed.scheme() != "https"
            || parsed.host_str() != Some("github.com")
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.port().is_some()
            || parsed.query().is_some()
        {
            bail!("only https://github.com/<owner>/<repo> URLs are allowed");
        }
        let segments: Vec<&str> = parsed.path_segments().into_iter().flatten().filter(|s| !s.is_empty()).collect();
        if segments.len() < 2 {
            bail!("GitHub URL must include owner and repository");
        }
        let owner = segments[0];
        let repo = segments[1].strip_suffix(".git").unwrap_or(segments[1]);
        if !is_valid_github_segment(owner) || !is_valid_github_segment(repo) {
            bail!("GitHub URL contains an invalid owner or repository name");
        }
        let (branch, url_subpath) = match &segments[2..] {
            [] => (None, None),
            ["tree", branch, rest @ ..] => {
                if branch.is_empty()
                    || *branch == "."
                    || *branch == ".."
                    || branch.chars().any(|c| c.is_control() || c.is_whitespace() || matches!(c, '/' | '\\'))
                {
                    bail!("GitHub URL contains an invalid branch name");
                }
                let sub = if rest.is_empty() { None } else { normalize_subpath(Some(&rest.join("/")))? };
                (Some((*branch).to_owned()), sub)
            }
            _ => bail!("GitHub URL must point to a repository root or /tree/<branch>/<subpath>"),
        };
        let combined_subpath = match (url_subpath, extra_subpath) {
            (None, None) => None,
            (Some(a), None) | (None, Some(a)) => Some(a),
            (Some(a), Some(b)) => Some(format!("{a}/{b}")),
        };
        return Ok(ImportSource::GitHub {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            branch,
            subpath: combined_subpath,
            normalized_source: format!("github:{owner}/{repo}"),
        });
    }

    let raw_path = std::path::Path::new(source);
    let canonical_root = std::fs::canonicalize(raw_path).context("source directory does not exist")?;
    if !canonical_root.is_dir() {
        bail!("source path is not a directory");
    }
    let scan_root = match extra_subpath {
        Some(ref sub) => {
            let candidate = canonical_root.join(sub);
            let canonical_sub = std::fs::canonicalize(&candidate).context("subpath directory does not exist")?;
            if !canonical_sub.starts_with(&canonical_root) || !canonical_sub.is_dir() {
                bail!("subpath escapes source directory or is not a directory");
            }
            canonical_sub
        }
        None => canonical_root.clone(),
    };
    let digest = Sha256::digest(canonical_root.to_string_lossy().as_bytes());
    let mut hex = String::with_capacity(32);
    for byte in &digest[..16] {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    Ok(ImportSource::Local { canonical_root, scan_root, normalized_source: format!("local:{hex}") })
}

fn github_archive_client() -> Result<reqwest::Client> {
    let policy = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 4 {
            return attempt.error("too many redirects");
        }
        let target = attempt.url();
        let allowed = target.scheme() == "https"
            && matches!(target.host_str(), Some("github.com" | "codeload.github.com"))
            && target.port().is_none()
            && target.username().is_empty()
            && target.password().is_none();
        if allowed { attempt.follow() } else { attempt.error("refused redirect outside GitHub") }
    });
    reqwest::Client::builder().redirect(policy).timeout(TIMEOUT).build().context("building GitHub archive client")
}

async fn download_limited_zip(client: &reqwest::Client, url: &str) -> Result<Option<Vec<u8>>> {
    let mut response = client.get(url).header("user-agent", UA).timeout(TIMEOUT).send().await?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !response.status().is_success() {
        bail!("GitHub returned HTTP {}", response.status().as_u16());
    }
    if response.content_length().is_some_and(|len| len > MAX_ARCHIVE_BYTES as u64) {
        bail!("repository archive exceeds {} MB limit", MAX_ARCHIVE_BYTES / (1024 * 1024));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if bytes.len().saturating_add(chunk.len()) > MAX_ARCHIVE_BYTES {
            bail!("repository archive exceeds {} MB limit", MAX_ARCHIVE_BYTES / (1024 * 1024));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(Some(bytes))
}

async fn fetch_github_zip(owner: String, repo: String, branch: Option<String>) -> Result<Vec<u8>> {
    let client = github_archive_client()?;
    let candidates = match branch {
        Some(b) => vec![
            format!("https://codeload.github.com/{owner}/{repo}/zip/refs/heads/{b}"),
            format!("https://codeload.github.com/{owner}/{repo}/zip/{b}"),
        ],
        None => vec![
            format!("https://codeload.github.com/{owner}/{repo}/zip/HEAD"),
            format!("https://codeload.github.com/{owner}/{repo}/zip/refs/heads/main"),
            format!("https://codeload.github.com/{owner}/{repo}/zip/refs/heads/master"),
        ],
    };
    for url in candidates {
        if let Some(bytes) = download_limited_zip(&client, &url).await? {
            return Ok(bytes);
        }
    }
    bail!("could not download repository archive from GitHub")
}

fn is_ignored_dir_name(name: &str) -> bool {
    name.eq_ignore_ascii_case(".git")
        || name.eq_ignore_ascii_case("node_modules")
        || name.eq_ignore_ascii_case("target")
        || name == "__MACOSX"
}

fn is_ignored_rel_path(rel: &str) -> bool {
    let mut parts = rel.split('/');
    let file = rel.rsplit('/').next().unwrap_or_default();
    if file == ".DS_Store" {
        return true;
    }
    parts.any(is_ignored_dir_name)
}

fn validate_skill_md(bytes: &[u8], fallback_name: &str) -> Result<(String, String)> {
    if bytes.len() > MAX_SKILL_MD {
        bail!("SKILL.md exceeds {} KB limit", MAX_SKILL_MD / 1024);
    }
    let md = std::str::from_utf8(bytes).context("SKILL.md is not valid UTF-8")?;
    let (fm_name, fm_desc) = front_matter(md);
    let raw_name = fm_name.unwrap_or_else(|| fallback_name.to_owned());
    let name = one_line(&raw_name);
    if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
        bail!("skill name must be 1..={MAX_NAME_CHARS} characters");
    }
    let description = one_line(&fm_desc.unwrap_or_default());
    if description.chars().count() > MAX_DESCRIPTION_CHARS {
        bail!("skill description must be at most {MAX_DESCRIPTION_CHARS} characters");
    }
    Ok((name, description))
}

enum RegisterOutcome {
    Registered(Skill),
    Skipped(ImportSkipped),
}

fn register_imported_skill(
    store: &crate::store::Store,
    name: &str,
    description: &str,
    normalized_source: &str,
) -> Result<RegisterOutcome> {
    let candidate_slug = slug(name);
    update_skills(store, |all| {
        if let Some(existing) = all
            .iter()
            .find(|s| s.source == normalized_source && (slug(&s.name) == candidate_slug || s.id == candidate_slug))
        {
            return Ok(RegisterOutcome::Skipped(ImportSkipped {
                name: existing.name.clone(),
                id: Some(existing.id.clone()),
                reason: "already installed from the same source".to_owned(),
            }));
        }
        let folders = std::fs::read_dir(skills_dir()).into_iter().flatten().flatten();
        let taken: Vec<String> =
            all.iter().map(|s| s.id.clone()).chain(folders.filter_map(|f| f.file_name().into_string().ok())).collect();
        let s = Skill {
            id: unique_id(name, &taken),
            name: one_line(name),
            description: one_line(description),
            source: normalized_source.to_owned(),
            written_by: None,
        };
        std::fs::create_dir_all(s.dir())?;
        all.push(s.clone());
        Ok(RegisterOutcome::Registered(s))
    })
}

fn rel_display(path: &std::path::Path, root: &std::path::Path) -> String {
    path.strip_prefix(root)
        .ok()
        .map(|rel| rel.to_string_lossy().replace('\\', "/"))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| ".".to_owned())
}

fn discover_local_skills(
    dir: &std::path::Path,
    scan_root: &std::path::Path,
    depth: usize,
    visited: &mut HashSet<PathBuf>,
    found: &mut Vec<PathBuf>,
    errors: &mut Vec<ImportError>,
) {
    let Ok(canonical_dir) = std::fs::canonicalize(dir) else {
        errors.push(ImportError { path: rel_display(dir, scan_root), error: "unreadable directory".to_owned() });
        return;
    };
    if !canonical_dir.starts_with(scan_root) {
        errors.push(ImportError {
            path: rel_display(dir, scan_root),
            error: "refused symlink escaping scan root".to_owned(),
        });
        return;
    }
    if !visited.insert(canonical_dir) {
        return;
    }

    let skill_md = dir.join("SKILL.md");
    if let Ok(meta) = std::fs::symlink_metadata(&skill_md) {
        if meta.file_type().is_symlink() {
            let Ok(target) = std::fs::canonicalize(&skill_md) else {
                errors.push(ImportError {
                    path: rel_display(&skill_md, scan_root),
                    error: "refused broken symlink SKILL.md".to_owned(),
                });
                return;
            };
            if !target.starts_with(scan_root) {
                errors.push(ImportError {
                    path: rel_display(&skill_md, scan_root),
                    error: "refused symlink escaping scan root".to_owned(),
                });
                return;
            }
        }
        if std::fs::metadata(&skill_md).is_ok_and(|m| m.is_file()) {
            found.push(dir.to_path_buf());
            return;
        }
    }

    if depth >= MAX_SCAN_DEPTH {
        return;
    }
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        errors.push(ImportError { path: rel_display(dir, scan_root), error: "failed to read directory".to_owned() });
        return;
    };
    let mut children: Vec<PathBuf> = read_dir.flatten().map(|entry| entry.path()).collect();
    children.sort();

    for child in children {
        let Some(name) = child.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if is_ignored_dir_name(name) {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&child) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            let Ok(target) = std::fs::canonicalize(&child) else {
                errors.push(ImportError {
                    path: rel_display(&child, scan_root),
                    error: "refused broken symlink".to_owned(),
                });
                continue;
            };
            if !target.starts_with(scan_root) {
                errors.push(ImportError {
                    path: rel_display(&child, scan_root),
                    error: "refused symlink escaping scan root".to_owned(),
                });
                continue;
            }
            if target.is_dir() {
                discover_local_skills(&child, scan_root, depth + 1, visited, found, errors);
            }
        } else if meta.is_dir() {
            discover_local_skills(&child, scan_root, depth + 1, visited, found, errors);
        }
    }
}

struct CopyBudget {
    files: usize,
    bytes: usize,
}

fn collect_local_tree(
    src_dir: &std::path::Path,
    canonical_skill_root: &std::path::Path,
    rel_prefix: &std::path::Path,
    depth: usize,
    budget: &mut CopyBudget,
    out: &mut Vec<(PathBuf, Vec<u8>)>,
) -> Result<()> {
    if depth > 16 {
        bail!("skill directory nesting exceeds depth limit");
    }
    let entries = std::fs::read_dir(src_dir)?;
    let mut children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    children.sort();
    for child in children {
        let Some(name) = child.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if is_ignored_dir_name(name) || name == ".DS_Store" {
            continue;
        }
        if depth == 0 && name == "SKILL.md" {
            continue;
        }
        let meta = std::fs::symlink_metadata(&child)?;
        let resolved = if meta.file_type().is_symlink() {
            let target = std::fs::canonicalize(&child).context("broken symlink inside skill directory")?;
            if !target.starts_with(canonical_skill_root) {
                bail!("refused symlink escaping skill directory");
            }
            target
        } else {
            child.clone()
        };
        let target_meta = std::fs::metadata(&resolved)?;
        let rel_child = rel_prefix.join(name);
        if target_meta.is_dir() {
            collect_local_tree(&resolved, canonical_skill_root, &rel_child, depth + 1, budget, out)?;
        } else if target_meta.is_file() {
            let len = usize::try_from(target_meta.len()).unwrap_or(usize::MAX);
            if len > MAX_SKILL_FILE {
                bail!("skill file exceeds {} KB limit", MAX_SKILL_FILE / 1024);
            }
            budget.files = budget.files.saturating_add(1);
            budget.bytes = budget.bytes.saturating_add(len);
            if budget.files > MAX_SKILL_FILES {
                bail!("skill exceeds {MAX_SKILL_FILES} files limit");
            }
            if budget.bytes > MAX_SKILL_BYTES {
                bail!("skill exceeds {} MB limit", MAX_SKILL_BYTES / (1024 * 1024));
            }
            let data = std::fs::read(&resolved)?;
            if data.len() > MAX_SKILL_FILE {
                bail!("skill file exceeds {} KB limit", MAX_SKILL_FILE / 1024);
            }
            out.push((rel_child, data));
        }
    }
    Ok(())
}

fn read_local_skill_md(skill_dir: &std::path::Path, canonical_skill_root: &std::path::Path) -> Result<Vec<u8>> {
    let md_path = skill_dir.join("SKILL.md");
    let meta = std::fs::symlink_metadata(&md_path)?;
    let resolved = if meta.file_type().is_symlink() {
        let target = std::fs::canonicalize(&md_path).context("broken symlink SKILL.md")?;
        if !target.starts_with(canonical_skill_root) {
            bail!("refused symlink escaping skill directory");
        }
        target
    } else {
        md_path
    };
    let target_meta = std::fs::metadata(&resolved)?;
    if !target_meta.is_file() {
        bail!("SKILL.md is not a regular file");
    }
    if target_meta.len() > MAX_SKILL_MD as u64 {
        bail!("SKILL.md exceeds {} KB limit", MAX_SKILL_MD / 1024);
    }
    Ok(std::fs::read(&resolved)?)
}

fn prepare_from_local_dir(canonical_root: &std::path::Path, scan_root: &std::path::Path) -> PreparedBatch {
    let mut found = Vec::new();
    let mut errors = Vec::new();
    let mut visited = HashSet::new();
    discover_local_skills(scan_root, scan_root, 0, &mut visited, &mut found, &mut errors);
    found.sort();

    let mut skills_out = Vec::new();
    for skill_dir in found {
        let rel = rel_display(&skill_dir, canonical_root);
        let fallback_name =
            skill_dir.file_name().and_then(|n| n.to_str()).filter(|s| !s.is_empty()).unwrap_or("skill").to_owned();
        let Ok(canonical_skill_root) = std::fs::canonicalize(&skill_dir) else {
            errors.push(ImportError { path: rel, error: "unreadable skill directory".to_owned() });
            continue;
        };
        let md_bytes = match read_local_skill_md(&skill_dir, &canonical_skill_root) {
            Ok(bytes) => bytes,
            Err(e) => {
                errors.push(ImportError { path: format!("{rel}/SKILL.md"), error: e.to_string() });
                continue;
            }
        };
        let (name, description) = match validate_skill_md(&md_bytes, &fallback_name) {
            Ok(pair) => pair,
            Err(e) => {
                errors.push(ImportError { path: format!("{rel}/SKILL.md"), error: e.to_string() });
                continue;
            }
        };
        let mut budget = CopyBudget { files: 1, bytes: md_bytes.len() };
        let mut companions = Vec::new();
        if let Err(e) = collect_local_tree(
            &skill_dir,
            &canonical_skill_root,
            std::path::Path::new(""),
            0,
            &mut budget,
            &mut companions,
        ) {
            errors.push(ImportError { path: rel, error: e.to_string() });
            continue;
        }
        skills_out.push(PreparedSkill { rel_label: rel, name, description, md_bytes, companions });
    }

    PreparedBatch { skills: skills_out, errors }
}

fn sanitize_rel_display(raw: &str) -> String {
    let cleaned: String = raw.chars().map(|c| if c.is_control() { '?' } else { c }).collect();
    if cleaned.is_empty() { "<empty>".to_owned() } else { cleaned }
}

fn prepare_from_zip_bytes(
    bytes: &[u8],
    subpath: Option<&str>,
    strip_top_wrapper: bool,
    default_root_name: &str,
) -> Result<PreparedBatch> {
    let mut zip = ZipArchive::new(Cursor::new(bytes)).context("downloaded payload is not a valid zip archive")?;
    if zip.len() > MAX_ZIP_ENTRIES {
        bail!("archive has more than {MAX_ZIP_ENTRIES} entries");
    }

    let mut files: BTreeMap<String, (usize, u64)> = BTreeMap::new();
    let mut unsafe_entries: Vec<String> = Vec::new();
    let mut errors: Vec<ImportError> = Vec::new();
    let mut total_inflated = 0u64;

    for index in 0..zip.len() {
        let entry = zip.by_index(index)?;
        let raw_name = entry.name()?.into_owned();
        if raw_name.starts_with("__MACOSX/") && !raw_name.contains("..") {
            continue;
        }
        let is_unsafe = entry.is_symlink()
            || raw_name.contains(['\\', '\0'])
            || raw_name.starts_with('/')
            || raw_name.split('/').any(|s| s == "..")
            || entry.enclosed_name().is_none();
        if is_unsafe {
            let safe_label = sanitize_rel_display(&raw_name);
            unsafe_entries.push(safe_label.clone());
            errors.push(ImportError {
                path: safe_label,
                error: "refused unsafe archive entry (path traversal or symlink)".to_owned(),
            });
            continue;
        }
        if entry.is_dir() {
            continue;
        }
        let Some(enclosed) = entry.enclosed_name() else {
            continue;
        };
        let norm = enclosed.to_string_lossy().replace('\\', "/");
        if is_ignored_rel_path(&norm) {
            continue;
        }
        total_inflated = total_inflated.saturating_add(entry.size());
        if total_inflated > MAX_ZIP_INFLATED_BYTES {
            bail!("archive exceeds maximum uncompressed size limit");
        }
        files.insert(norm, (index, entry.size()));
    }

    if strip_top_wrapper && let Some(first) = files.keys().next().and_then(|p| p.split('/').next()).map(str::to_owned) {
        let prefix = format!("{first}/");
        if files.keys().all(|p| p.starts_with(&prefix)) {
            files = files
                .into_iter()
                .filter_map(|(k, v)| k.strip_prefix(&prefix).map(|rest| (rest.to_owned(), v)))
                .collect();
            unsafe_entries =
                unsafe_entries.into_iter().map(|p| p.strip_prefix(&prefix).map_or(p.clone(), str::to_owned)).collect();
        }
    }

    if let Some(sub) = subpath {
        let prefix = format!("{sub}/");
        files =
            files.into_iter().filter_map(|(k, v)| k.strip_prefix(&prefix).map(|rest| (rest.to_owned(), v))).collect();
        unsafe_entries.retain(|p| p.starts_with(&prefix));
        unsafe_entries =
            unsafe_entries.into_iter().filter_map(|p| p.strip_prefix(&prefix).map(str::to_owned)).collect();
        if files.is_empty() && unsafe_entries.is_empty() {
            bail!("subpath `{sub}` was not found in the repository");
        }
    }

    let mut candidates: Vec<String> =
        files
            .keys()
            .filter_map(|p| {
                if p == "SKILL.md" { Some(String::new()) } else { p.strip_suffix("/SKILL.md").map(str::to_owned) }
            })
            .collect();
    candidates.sort_by_key(|dir| {
        let depth = if dir.is_empty() { 0 } else { dir.matches('/').count() + 1 };
        (depth, dir.clone())
    });

    let mut accepted_dirs: Vec<String> = Vec::new();
    for dir in candidates {
        let depth = if dir.is_empty() { 0 } else { dir.matches('/').count() + 1 };
        if depth > MAX_SCAN_DEPTH {
            continue;
        }
        let nested_in_accepted =
            accepted_dirs.iter().any(|parent| parent.is_empty() || dir.starts_with(&format!("{parent}/")));
        if !nested_in_accepted {
            accepted_dirs.push(dir);
        }
    }
    accepted_dirs.sort();

    let unsafe_set: BTreeSet<String> = unsafe_entries.into_iter().collect();
    let mut skills_out = Vec::new();

    for dir in accepted_dirs {
        let prefix = if dir.is_empty() { String::new() } else { format!("{dir}/") };
        let skill_label = if dir.is_empty() { ".".to_owned() } else { dir.clone() };
        let unsafe_inside = unsafe_set.iter().any(|u| {
            if prefix.is_empty() {
                !u.starts_with("../")
                    && !u.starts_with('/')
                    && !u.contains(['\\', '\0'])
                    && !u.split('/').any(|s| s == "..")
            } else {
                u.starts_with(&prefix)
            }
        });
        if unsafe_inside {
            errors.push(ImportError {
                path: skill_label,
                error: "refused skill containing unsafe archive entry".to_owned(),
            });
            continue;
        }

        let skill_md_key = format!("{prefix}SKILL.md");
        let Some(&(md_index, md_size)) = files.get(&skill_md_key) else {
            continue;
        };
        if md_size > MAX_SKILL_MD as u64 {
            errors.push(ImportError {
                path: skill_md_key,
                error: format!("SKILL.md exceeds {} KB limit", MAX_SKILL_MD / 1024),
            });
            continue;
        }
        let mut md_bytes = Vec::new();
        {
            let entry = zip.by_index(md_index)?;
            entry.take((MAX_SKILL_MD + 1) as u64).read_to_end(&mut md_bytes)?;
        }
        let fallback = if dir.is_empty() {
            default_root_name.to_owned()
        } else {
            dir.rsplit('/').next().unwrap_or("skill").to_owned()
        };
        let (name, description) = match validate_skill_md(&md_bytes, &fallback) {
            Ok(pair) => pair,
            Err(e) => {
                errors.push(ImportError { path: skill_md_key, error: e.to_string() });
                continue;
            }
        };

        let mut budget = CopyBudget { files: 1, bytes: md_bytes.len() };
        let mut companions = Vec::new();
        let skill_files: Vec<(String, usize, u64)> = files
            .iter()
            .filter_map(|(path, &(idx, sz))| {
                let rel = path.strip_prefix(&prefix)?;
                if rel.is_empty() || rel == "SKILL.md" { None } else { Some((rel.to_owned(), idx, sz)) }
            })
            .collect();
        let mut failed = None;
        for (rel, idx, sz) in skill_files {
            let sz_usize = usize::try_from(sz).unwrap_or(usize::MAX);
            if sz_usize > MAX_SKILL_FILE {
                failed = Some(format!("skill file exceeds {} KB limit", MAX_SKILL_FILE / 1024));
                break;
            }
            budget.files = budget.files.saturating_add(1);
            budget.bytes = budget.bytes.saturating_add(sz_usize);
            if budget.files > MAX_SKILL_FILES {
                failed = Some(format!("skill exceeds {MAX_SKILL_FILES} files limit"));
                break;
            }
            if budget.bytes > MAX_SKILL_BYTES {
                failed = Some(format!("skill exceeds {} MB limit", MAX_SKILL_BYTES / (1024 * 1024)));
                break;
            }
            let mut buf = Vec::new();
            {
                let entry = zip.by_index(idx)?;
                entry.take((MAX_SKILL_FILE + 1) as u64).read_to_end(&mut buf)?;
            }
            if buf.len() > MAX_SKILL_FILE {
                failed = Some(format!("skill file exceeds {} KB limit", MAX_SKILL_FILE / 1024));
                break;
            }
            companions.push((PathBuf::from(rel), buf));
        }
        if let Some(err) = failed {
            errors.push(ImportError { path: skill_label, error: err });
            continue;
        }
        skills_out.push(PreparedSkill { rel_label: skill_label, name, description, md_bytes, companions });
    }

    Ok(PreparedBatch { skills: skills_out, errors })
}

/// `/name rest` → `name` and the rest; the rest is `None` while the name is still being typed.
pub fn slash_command(text: &str) -> Option<(&str, Option<&str>)> {
    let body = text.strip_prefix('/')?;
    Some(match body.split_once(char::is_whitespace) {
        Some((name, rest)) => (name, Some(rest)),
        None => (body, None),
    })
}

/// The `/<id>` words of a message: each starts the text or follows whitespace, and runs to the next
/// whitespace. The composer shows the ones naming a skill as chips anywhere in the text.
fn slash_words(text: &str) -> impl Iterator<Item = &str> {
    text.split(char::is_whitespace).filter_map(|word| word.strip_prefix('/')).filter(|id| !id.is_empty())
}

/// Whose a message's words are, which decides which of its `/<id>` words ask for a skill.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Words {
    /// The user's own (typed or pasted into their box, where the desktop draws a skill word as a chip): one anywhere.
    User,
    /// The host's (a task's brief) or an outside app's (`work::external`): only a `/<id>` starting it.
    Written,
}

impl Words {
    /// The words of a saved user message's `data`.
    pub fn of(data: &Value) -> Self {
        if data["from"] == "host" || data.get("mcp").is_some() { Self::Written } else { Self::User }
    }
}

/// The skills on (`enabled`) a message names as `/<id>` words, each once, in the order written. None when it starts
/// with a `/name` that isn't one of them (one of the agent's own commands, a path): that message goes as typed.
fn asked_ids<'a>(enabled: &[String], text: &'a str, words: Words) -> Vec<&'a str> {
    let leading = slash_command(text).map(|(id, _)| id);
    if leading.is_some_and(|id| !enabled.iter().any(|e| e == id)) {
        return Vec::new();
    }
    let mut ids: Vec<&str> = Vec::new();
    for id in slash_words(text) {
        let asks = Some(id) == leading || words == Words::User;
        if asks && enabled.iter().any(|e| e == id) && !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}

/// Where a message asked for a skill: a `/<id>` starting it, or only later in the text (a composer chip).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillPlace {
    Start,
    Text,
}

/// Where `text` asks for skills the bot has on, and how many, for analytics; `None` when it asks for none.
pub fn asked_skills(enabled: &[String], text: &str, words: Words) -> Option<(SkillPlace, usize)> {
    let ids = asked_ids(enabled, text, words);
    let first = ids.first()?;
    let starts = slash_command(text).is_some_and(|(id, _)| id == *first);
    Some((if starts { SkillPlace::Start } else { SkillPlace::Text }, ids.len()))
}

/// A message naming `/<skill id>`s of skills the bot has on, at its start or later in the text, asks for those skills:
/// the agent gets told to read each first. One that starts the message is taken off it (the rest is the task); one
/// later in the text stays where it was written. A message that starts with another `/name` (the agent's own command)
/// asks for none, and so does a later one the user didn't write (`Words`). `None` sends the message as written.
pub fn expand_command(store: &crate::store::Store, enabled: &[String], text: &str, words: Words) -> Option<String> {
    let ids = asked_ids(enabled, text, words);
    if ids.is_empty() {
        return None;
    }
    let installed = skills(store);
    let picked: Vec<&Skill> = ids.iter().filter_map(|id| installed.iter().find(|s| s.id == *id)).collect();
    if picked.is_empty() {
        return None;
    }
    let note = picked
        .iter()
        .map(|s| {
            format!(
                "[Codync: the user picked the \"{}\" skill for this message. Read {} first and follow it.]",
                s.name,
                s.dir().join("SKILL.md").display()
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let task = match slash_command(text) {
        Some((id, rest)) if picked.iter().any(|s| s.id == id) => rest.unwrap_or_default(),
        _ => text,
    };
    Some(match task.trim() {
        "" => note,
        task => format!("{note}\n\n{task}"),
    })
}

/// Skills used to start off for every bot; installs now turn them on everywhere, so the ones
/// installed before that are turned on once too.
pub fn turn_on_installed_once(store: &crate::store::Store) -> Result<()> {
    const DONE: &str = "skillsOnForEveryBot";
    if store.kv_get(DONE).is_some() {
        return Ok(());
    }
    let ids = super::Installed::Skills.ids(store)?;
    for row in store.bots()? {
        let mut cfg = row.config;
        if row.deleted || cfg.is_group() || ids.iter().all(|id| cfg.skills.contains(id)) {
            continue;
        }
        for id in &ids {
            if !cfg.skills.contains(id) {
                cfg.skills.push(id.clone());
            }
        }
        store.save_bot(&cfg)?;
    }
    store.kv_set(DONE, "1")
}

/// The skills block of a bot's profile: what each is for and where to read it.
pub fn skills_brief(store: &crate::store::Store, enabled: &[String]) -> Option<String> {
    let lines: Vec<String> = skills(store)
        .iter()
        .filter(|s| enabled.contains(&s.id))
        .map(|s| {
            format!("- {}: {} (read {} before using it)", s.name, s.description, s.dir().join("SKILL.md").display())
        })
        .collect();
    (!lines.is_empty()).then(|| format!("Skills you can use when they fit the request:\n{}", lines.join("\n")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serves `/declared` (a Content-Length over the limit), `/streamed` (chunks past the limit, no
    /// length) and anything else as a five-byte body.
    async fn file_server() -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a local port");
        let base = format!("http://{}", listener.local_addr().expect("a bound address"));
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut request = [0u8; 1024];
                    let read = socket.read(&mut request).await.unwrap_or(0);
                    let head = String::from_utf8_lossy(&request[..read]).into_owned();
                    // The client hangs up as soon as it sees too much; later writes may fail.
                    if head.starts_with("GET /declared") {
                        let _ = socket.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2000000\r\n\r\n").await;
                    } else if head.starts_with("GET /streamed") {
                        let _ = socket.write_all(b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n").await;
                        let chunk = vec![b'x'; 65_536];
                        for _ in 0..17 {
                            let _ = socket.write_all(b"10000\r\n").await;
                            let _ = socket.write_all(&chunk).await;
                            let _ = socket.write_all(b"\r\n").await;
                        }
                        let _ = socket.write_all(b"0\r\n\r\n").await;
                    } else {
                        let _ = socket.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 5\r\n\r\nhello").await;
                    }
                });
            }
        });
        base
    }

    #[tokio::test]
    async fn a_skill_file_over_the_limit_is_skipped_without_reading_it_all() {
        let base = file_server().await;
        assert_eq!(skill_file(&format!("{base}/declared")).await.expect("declared"), None);
        assert_eq!(skill_file(&format!("{base}/streamed")).await.expect("streamed"), None);
        assert_eq!(skill_file(&format!("{base}/small")).await.expect("small").as_deref(), Some(&b"hello"[..]));
    }

    #[test]
    fn the_public_tree_page_lists_skill_folders() {
        let html = r#"<script type="application/json" data-target="react-app.embeddedData">{"payload":{"codeViewTreeRoute":{"tree":{"items":[
            {"name":"pdf","path":"skills/pdf","contentType":"directory"},
            {"name":"SKILL.md","path":"skills/pdf/SKILL.md","contentType":"file"},
            {"name":".claude-plugin","path":"skills/.claude-plugin","contentType":"directory"},
            {"name":"../etc","path":"skills/../etc","contentType":"file"}
        ]}}}}</script>"#;
        let entries = parse_tree_entries(html).expect("tree page");
        assert_eq!(entries.len(), 2);
        assert!(entries[0].dir && entries[0].name == "pdf" && entries[0].path == "skills/pdf");
        assert!(!entries[1].dir && entries[1].name == "SKILL.md");
    }

    #[test]
    fn front_matter_is_read() {
        let md = "---\nname: pdf\ndescription: \"Work with PDFs\"\n---\n# PDF";
        assert_eq!(front_matter(md), (Some("pdf".into()), Some("Work with PDFs".into())));
        assert_eq!(front_matter("# no front matter"), (None, None));
        let folded = "---\nname: guide\ndescription: >\n  Walks you\n  through it.\nlicense: MIT\n---\n";
        assert_eq!(front_matter(folded), (Some("guide".into()), Some("Walks you through it.".into())));
    }

    #[test]
    fn the_body_leaves_out_the_front_matter() {
        assert_eq!(body("---\nname: pdf\ndescription: x\n---\n\n# PDF\nUse it.\n"), "# PDF\nUse it.");
        assert_eq!(body("# No front matter\n"), "# No front matter");
        assert_eq!(body("---\nname: open\n"), "", "an unclosed front matter has no body");
    }

    #[test]
    fn slash_commands_name_an_enabled_skill() {
        assert_eq!(slash_command("/pd"), Some(("pd", None)));
        assert_eq!(slash_command("/pdf merge\nthese"), Some(("pdf", Some("merge\nthese"))));
        assert_eq!(slash_command("hi /pdf"), None);

        let store = crate::store::Store::open(std::path::Path::new(":memory:")).expect("memory store");
        let pdf: Skill =
            serde_json::from_value(json!({"id": "pdf", "name": "PDF", "source": "custom"})).expect("skill");
        save(&store, "skills", std::slice::from_ref(&pdf)).expect("save skills");
        let on = ["pdf".to_owned()];
        let asked = expand_command(&store, &on, "/pdf  merge these ", Words::User).expect("an enabled skill");
        assert!(asked.starts_with("[Codync: the user picked the \"PDF\" skill"), "{asked}");
        assert!(asked.contains(&pdf.dir().join("SKILL.md").display().to_string()));
        assert!(asked.ends_with("]\n\nmerge these"), "{asked}");
        assert!(expand_command(&store, &on, "/pdf", Words::User).expect("no task").ends_with("follow it.]"));
        assert_eq!(expand_command(&store, &[], "/pdf merge", Words::User), None, "a skill the bot has off");
        assert_eq!(expand_command(&store, &on, "/compact", Words::User), None, "the agent's own commands pass through");
        assert_eq!(expand_command(&store, &on, "/pdfx", Words::User), None);
        assert_eq!(expand_command(&store, &on, "see https://x/pdf", Words::User), None, "a URL's slash");
    }

    #[test]
    fn a_skill_later_in_the_text_asks_for_it_too() {
        let store = crate::store::Store::open(std::path::Path::new(":memory:")).expect("memory store");
        let pdf: Skill =
            serde_json::from_value(json!({"id": "pdf", "name": "PDF", "source": "custom"})).expect("skill");
        let xlsx: Skill =
            serde_json::from_value(json!({"id": "xlsx", "name": "Sheets", "source": "custom"})).expect("skill");
        save(&store, "skills", &[pdf, xlsx]).expect("save skills");
        let on = ["pdf".to_owned(), "xlsx".to_owned()];
        let asked = expand_command(&store, &on, "merge these with /pdf please", Words::User).expect("a skill mid-text");
        assert!(asked.starts_with("[Codync: the user picked the \"PDF\" skill"), "{asked}");
        assert!(asked.ends_with("]\n\nmerge these with /pdf please"), "the words stay as written: {asked}");
        let both = expand_command(&store, &on, "/pdf then\n/xlsx and /pdf again", Words::User).expect("two skills");
        assert_eq!(both.matches("[Codync: the user picked").count(), 2, "each skill once: {both}");
        assert!(both.ends_with("]\n\nthen\n/xlsx and /pdf again"), "{both}");
        assert_eq!(expand_command(&store, &on, "a/pdf", Words::User), None, "inside a word");
        assert_eq!(
            expand_command(&store, &on, "/compact keep /pdf notes", Words::User),
            None,
            "the agent's own command goes as typed"
        );
        assert_eq!(asked_skills(&on, "/review with /pdf", Words::User), None);
        assert_eq!(asked_skills(&on, "/pdf and /xlsx", Words::User), Some((SkillPlace::Start, 2)));
        assert_eq!(asked_skills(&on, "use /xlsx", Words::User), Some((SkillPlace::Text, 1)));
        assert_eq!(asked_skills(&on, "no skill /compact", Words::User), None);
    }

    #[test]
    fn only_the_users_words_ask_for_a_skill_later_in_the_text() {
        let store = crate::store::Store::open(std::path::Path::new(":memory:")).expect("memory store");
        let health: Skill =
            serde_json::from_value(json!({"id": "health", "name": "Health", "source": "custom"})).expect("skill");
        save(&store, "skills", &[health]).expect("save skills");
        let on = ["health".to_owned()];
        let text = "why does GET /health 500?";
        let app = json!({"text": text, "mcp": {"label": "Linear", "client": "c"}, "pasted": [text]});
        assert_eq!(expand_command(&store, &on, text, Words::of(&app)), None, "an outside app's words");
        let brief = json!({"text": text, "from": "host"});
        assert_eq!(expand_command(&store, &on, text, Words::of(&brief)), None, "the host's brief");
        assert!(expand_command(&store, &on, "/health check", Words::of(&brief)).is_some(), "a leading one still asks");
        // The known limit: a path the user writes into their box that matches a skill id asks for it too.
        assert!(expand_command(&store, &on, text, Words::User).is_some(), "the user's own words");
    }

    #[test]
    fn installed_skills_turn_on_once() {
        let store = crate::store::Store::open(std::path::Path::new(":memory:")).expect("memory store");
        let pdf: Skill =
            serde_json::from_value(json!({"id": "pdf", "name": "PDF", "source": "custom"})).expect("skill");
        save(&store, "skills", &[pdf]).expect("save skills");
        let mut cfg: crate::store::BotConfig = serde_json::from_value(
            json!({"id": "a", "name": "a", "backend": "fixture", "command": "true", "cwd": "/tmp", "notify": false}),
        )
        .expect("bot config");
        store.save_bot(&cfg).expect("save bot");
        let skills_of = |store: &crate::store::Store| store.bot("a").expect("read").expect("bot").config.skills;
        turn_on_installed_once(&store).expect("turn on");
        assert_eq!(skills_of(&store), ["pdf"]);
        cfg.skills.clear();
        store.save_bot(&cfg).expect("save bot");
        turn_on_installed_once(&store).expect("second run");
        assert!(skills_of(&store).is_empty(), "a skill turned off afterwards stays off");
    }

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

    struct SkillsCleanup(Vec<String>);

    impl Drop for SkillsCleanup {
        fn drop(&mut self) {
            let dir = skills_dir();
            for id in &self.0 {
                let _ = std::fs::remove_dir_all(dir.join(id));
            }
        }
    }

    #[test]
    fn install_prepared_batch_rolls_back_via_remove_skill_on_write_failure() {
        let tag = uuid::Uuid::new_v4().simple().to_string();
        let name = format!("rollback-{tag}");
        let expected_id = slug(&name);
        let store = crate::store::Store::open(std::path::Path::new(":memory:")).expect("memory store");
        let _cleanup = SkillsCleanup(vec![expected_id.clone()]);

        let batch = PreparedBatch {
            skills: vec![PreparedSkill {
                rel_label: "skills/rollback".to_owned(),
                name,
                description: "should roll back".to_owned(),
                md_bytes: b"---\nname: rollback\n---\n".to_vec(),
                companions: Vec::new(),
            }],
            errors: Vec::new(),
        };

        let res = install_prepared_batch_with(&store, "local:rollback-test", batch, |_dest, _item| {
            bail!("simulated disk write failure")
        })
        .expect("batch returns errors without crashing");
        assert_eq!(res.added, Vec::<Value>::new());
        assert_eq!(res.errors.len(), 1);
        assert!(res.errors[0].error.contains("simulated disk write failure"));
        assert!(!skills(&store).iter().any(|s| s.id == expected_id), "skill entry must be rolled back");
        assert!(!skills_dir().join(&expected_id).exists(), "skill directory must be removed on rollback");
    }

    fn build_zip(entries: &[(&str, &[u8], bool)]) -> Vec<u8> {
        use std::io::Write as _;
        use zip::ZipWriter;
        use zip::write::SimpleFileOptions;

        let mut cursor = Cursor::new(Vec::new());
        {
            let mut writer = ZipWriter::new(&mut cursor);
            for (name, data, is_symlink) in entries {
                if *is_symlink {
                    let target = std::str::from_utf8(data).expect("utf8 symlink target");
                    writer.add_symlink(*name, target, SimpleFileOptions::default()).expect("add zip symlink");
                } else {
                    writer.start_file(*name, SimpleFileOptions::default()).expect("start zip entry");
                    writer.write_all(data).expect("write zip entry");
                }
            }
            writer.finish().expect("finish zip");
        }
        cursor.into_inner()
    }

    #[tokio::test]
    async fn import_skills_supports_multi_layout_local_dir_and_copies_companions_verbatim() {
        let tmp = TempDirGuard::new("codync-skills-multi");
        let pack = tmp.0.join("pack");
        let tag = uuid::Uuid::new_v4().simple().to_string();
        let name_a = format!("alpha-{tag}");
        let name_b = format!("beta-{tag}");
        let name_p = format!("plugin-skill-{tag}");

        let raw_a = format!(
            "---\nname: {name_a}\ndescription: \"First multi-layout skill\"\n---\n\n# Alpha\nUse scripts/run.sh\n"
        );
        let dir_a = pack.join("skills").join("alpha");
        std::fs::create_dir_all(dir_a.join("scripts")).expect("mkdir scripts");
        std::fs::create_dir_all(dir_a.join("references")).expect("mkdir refs");
        std::fs::write(dir_a.join("SKILL.md"), raw_a.as_bytes()).expect("write a");
        std::fs::write(dir_a.join("scripts/run.sh"), b"#!/bin/sh\nexit 1\n").expect("write script");
        std::fs::write(dir_a.join("references/doc.md"), b"ref-content\n").expect("write ref");
        // Nested SKILL.md inside references must NOT be treated as a separate skill.
        std::fs::create_dir_all(dir_a.join("references/nested")).expect("mkdir nested");
        std::fs::write(
            dir_a.join("references/nested/SKILL.md"),
            b"---\nname: should-not-split\ndescription: \"nested\"\n---\n",
        )
        .expect("write nested");

        let dir_b = pack.join("skills").join("beta");
        std::fs::create_dir_all(dir_b.join("playbooks")).expect("mkdir playbooks");
        std::fs::write(
            dir_b.join("SKILL.md"),
            format!("---\nname: {name_b}\ndescription: \"Second skill\"\n---\n\n# Beta\n"),
        )
        .expect("write b");
        std::fs::write(dir_b.join("playbooks/flow.md"), b"step1 -> step2\n").expect("write playbook");

        let dir_p = pack.join(".claude-plugin/pstack/helper");
        std::fs::create_dir_all(&dir_p).expect("mkdir plugin skill");
        std::fs::write(
            dir_p.join("SKILL.md"),
            format!("---\nname: {name_p}\ndescription: \"Plugin nested skill\"\n---\n\n# Plugin\n"),
        )
        .expect("write plugin skill");

        // Ignored .git directory containing SKILL.md must be skipped.
        std::fs::create_dir_all(pack.join(".git/hooks")).expect("mkdir .git");
        std::fs::write(pack.join(".git/hooks/SKILL.md"), b"---\nname: git-ignored\n---\n").expect("write .git");

        let store = crate::store::Store::open(std::path::Path::new(":memory:")).expect("memory store");
        let bot: crate::store::BotConfig = serde_json::from_value(
            json!({"id": "existing-bot", "name": "existing", "backend": "fixture", "command": "true", "cwd": tmp.0, "notify": false}),
        )
        .expect("bot cfg");
        store.save_bot(&bot).expect("save bot");

        let mut cleanup = SkillsCleanup(Vec::new());
        let res = import_skills(&store, &pack.to_string_lossy(), None).await.expect("import multi-layout");
        assert!(res.errors.is_empty(), "unexpected errors: {:?}", res.errors);
        assert_eq!(res.skipped, Vec::<ImportSkipped>::new());
        assert_eq!(res.added.len(), 3, "expected 3 skills, got {:?}", res.added);
        for item in &res.added {
            cleanup.0.push(item["id"].as_str().expect("id").to_owned());
        }

        // Verify verbatim SKILL.md + companion folders on disk.
        let installed_a = skills(&store).into_iter().find(|s| s.name == name_a).expect("skill a");
        assert!(installed_a.written_by.is_none());
        assert_eq!(std::fs::read_to_string(installed_a.dir().join("SKILL.md")).expect("read a"), raw_a);
        assert_eq!(
            std::fs::read_to_string(installed_a.dir().join("scripts/run.sh")).expect("read script"),
            "#!/bin/sh\nexit 1\n"
        );
        assert_eq!(
            std::fs::read_to_string(installed_a.dir().join("references/doc.md")).expect("read ref"),
            "ref-content\n"
        );
        assert!(skills(&store).iter().all(|s| s.name != "should-not-split" && s.name != "git-ignored"));

        // Verify existing bot was NOT auto-enabled.
        let bot_skills = store.bot("existing-bot").expect("read").expect("row").config.skills;
        assert!(bot_skills.is_empty(), "existing bot must stay untouched");

        // Re-import same source -> idempotent skipped, no `-2` duplicate.
        let second = import_skills(&store, &pack.to_string_lossy(), None).await.expect("re-import");
        assert!(second.added.is_empty(), "second import must add nothing");
        assert_eq!(second.skipped.len(), 3);
        assert_eq!(skills(&store).len(), 3);
    }

    #[tokio::test]
    async fn import_skills_rejects_invalid_and_unsafe_inputs_cleanly() {
        let tmp = TempDirGuard::new("codync-skills-neg");
        let pack = tmp.0.join("pack");
        let outside = tmp.0.join("outside-secret.txt");
        std::fs::write(&outside, b"TOP_SECRET").expect("write outside");

        let tag = uuid::Uuid::new_v4().simple().to_string();
        let good_name = format!("good-{tag}");

        // 1. Valid skill
        let good_dir = pack.join("skills/good");
        std::fs::create_dir_all(&good_dir).expect("mkdir good");
        std::fs::write(
            good_dir.join("SKILL.md"),
            format!("---\nname: {good_name}\ndescription: \"ok\"\n---\n# Good\n"),
        )
        .expect("write good");

        // 2. name > 64 chars
        let long_name_dir = pack.join("skills/long-name");
        std::fs::create_dir_all(&long_name_dir).expect("mkdir long-name");
        let over_64 = "a".repeat(65);
        std::fs::write(long_name_dir.join("SKILL.md"), format!("---\nname: {over_64}\ndescription: \"ok\"\n---\n"))
            .expect("write long name");

        // 3. description > 1024 chars
        let long_desc_dir = pack.join("skills/long-desc");
        std::fs::create_dir_all(&long_desc_dir).expect("mkdir long-desc");
        let over_1024 = "b".repeat(1025);
        std::fs::write(
            long_desc_dir.join("SKILL.md"),
            format!("---\nname: desc-{tag}\ndescription: \"{over_1024}\"\n---\n"),
        )
        .expect("write long desc");

        // 4. non-UTF-8 SKILL.md
        let non_utf8_dir = pack.join("skills/non-utf8");
        std::fs::create_dir_all(&non_utf8_dir).expect("mkdir non-utf8");
        std::fs::write(non_utf8_dir.join("SKILL.md"), [0xff, 0xfe, 0x00, 0x80]).expect("write invalid utf8");

        // 5. escaping symlink inside companion dir (tests rollback via remove_skill)
        #[cfg(unix)]
        {
            let sym_dir = pack.join("skills").join(format!("sym-rollback-{tag}"));
            std::fs::create_dir_all(sym_dir.join("references")).expect("mkdir sym");
            std::fs::write(
                sym_dir.join("SKILL.md"),
                format!("---\nname: sym-rollback-{tag}\ndescription: \"bad link\"\n---\n# Sym\n"),
            )
            .expect("write sym SKILL.md");
            std::os::unix::fs::symlink(&outside, sym_dir.join("references/leak.txt")).expect("symlink");

            let top_escape_dir = pack.join("skills");
            std::os::unix::fs::symlink(tmp.0.as_path(), top_escape_dir.join("escape-dir")).expect("top symlink");
        }

        let store = crate::store::Store::open(std::path::Path::new(":memory:")).expect("memory store");
        let mut cleanup = SkillsCleanup(Vec::new());
        let res = import_skills(&store, &pack.to_string_lossy(), None).await.expect("run import");
        for item in &res.added {
            cleanup.0.push(item["id"].as_str().expect("id").to_owned());
        }

        assert_eq!(res.added.len(), 1);
        assert_eq!(res.added[0]["name"], good_name);
        #[cfg(unix)]
        assert!(res.errors.len() >= 5, "expected validation and symlink errors, got {:?}", res.errors);
        #[cfg(not(unix))]
        assert_eq!(res.errors.len(), 3);

        // Ensure failed rollback skill was NOT persisted in Store or on disk.
        let rolled_back_id = slug(&format!("sym-rollback-{tag}"));
        assert!(!skills(&store).iter().any(|s| s.id == rolled_back_id));
        assert!(!skills_dir().join(&rolled_back_id).exists());

        // Top-level invalid subpath & SSRF URLs are rejected before any IO.
        assert!(import_skills(&store, &pack.to_string_lossy(), Some("../etc")).await.is_err());
        assert!(import_skills(&store, &pack.to_string_lossy(), Some("/abs")).await.is_err());
        assert!(import_skills(&store, "http://127.0.0.1:8080/org/repo", None).await.is_err());
        assert!(import_skills(&store, "https://169.254.169.254/latest", None).await.is_err());
        assert!(import_skills(&store, "https://github.com.evil.com/org/repo", None).await.is_err());
    }

    #[tokio::test]
    async fn import_skills_offline_github_zip_handles_layouts_subpath_and_zip_slip() {
        let tag = uuid::Uuid::new_v4().simple().to_string();
        let root_skill = format!("root-gh-{tag}");
        let plugin_skill = format!("plugin-gh-{tag}");
        let sub_skill = format!("sub-gh-{tag}");

        // 1. Root-level SKILL.md zip with companion script + Zip Slip traversal entry.
        let root_zip = build_zip(&[
            (
                "pack-main/SKILL.md",
                format!("---\nname: {root_skill}\ndescription: \"Root GitHub skill\"\n---\n# Root\n").as_bytes(),
                false,
            ),
            ("pack-main/scripts/helper.py", b"print('safe-copy-only')\n", false),
            ("pack-main/../../etc/passwd", b"evil", false),
        ]);

        let store = crate::store::Store::open(std::path::Path::new(":memory:")).expect("memory store");
        let mut cleanup = SkillsCleanup(Vec::new());

        let res = import_skills_with(
            &store,
            "https://github.com/acme/pack/tree/main",
            None,
            move |_owner, _repo, _branch| async move { Ok(root_zip) },
        )
        .await
        .expect("offline github root import");
        for item in &res.added {
            cleanup.0.push(item["id"].as_str().expect("id").to_owned());
        }
        assert_eq!(res.added.len(), 1);
        assert_eq!(res.added[0]["name"], root_skill);
        assert_eq!(res.added[0]["source"], "github:acme/pack");
        assert!(!res.errors.is_empty(), "expected Zip Slip error");
        let root_id = res.added[0]["id"].as_str().expect("id");
        assert_eq!(
            std::fs::read_to_string(skills_dir().join(root_id).join("scripts/helper.py")).expect("helper.py"),
            "print('safe-copy-only')\n"
        );

        // 2. Multi-layout zip with .claude-plugin + subpath + zip symlink inside sub/nested.
        let multi_zip = build_zip(&[
            (
                "multi-main/.claude-plugin/p/SKILL.md",
                format!("---\nname: {plugin_skill}\ndescription: \"Plugin GitHub skill\"\n---\n# Plugin\n").as_bytes(),
                false,
            ),
            (
                "multi-main/sub/nested/SKILL.md",
                format!("---\nname: {sub_skill}\ndescription: \"Subpath skill\"\n---\n# Sub\n").as_bytes(),
                false,
            ),
            ("multi-main/sub/nested/badlink", b"/etc/passwd", true),
        ]);

        let multi_clone = multi_zip.clone();
        let res_sub = import_skills_with(
            &store,
            "https://github.com/acme/multi",
            Some("sub"),
            move |_owner, _repo, _branch| async move { Ok(multi_clone) },
        )
        .await
        .expect("offline github subpath import");
        assert!(res_sub.added.is_empty(), "skill containing zip symlink must be rejected");
        assert!(!skills(&store).iter().any(|s| s.name == sub_skill));

        let res_multi = import_skills_with(
            &store,
            "https://github.com/acme/multi",
            None,
            move |_owner, _repo, _branch| async move { Ok(multi_zip) },
        )
        .await
        .expect("offline github multi import");
        for item in &res_multi.added {
            cleanup.0.push(item["id"].as_str().expect("id").to_owned());
        }
        assert_eq!(res_multi.added.len(), 1);
        assert_eq!(res_multi.added[0]["name"], plugin_skill);
    }
}
