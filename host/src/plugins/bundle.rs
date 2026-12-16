//! Bundle assets declared by `plugin.json`: skills and sign-in-required MCP placeholders.
//!
//! Durable state stays in the existing SQLite `kv` table (`skills`, `connectors` vault and the
//! `plugin_bundles_v1` ownership ledger): no schema migration. No credentials, env values or
//! header values are ever stored or returned by this module.

use super::PluginManager;
use super::manifest::{API_VERSION_V2, PluginManifest, VerifiedManifest, validate_rel_path};
use crate::LockExt as _;
use crate::market;
use crate::store::Store;
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use uuid::Uuid;

const BUNDLES_KEY: &str = "plugin_bundles_v1";
const MAX_SKILL_PREVIEW_DEPTH: usize = 6;
const MAX_SKILL_MD_BYTES: usize = 256 * 1024;

/// A plugin's actual bundle registrations, keyed by plugin id in `plugin_bundles_v1`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BundleLedger {
    pub(crate) plugins: BTreeMap<String, BundleRecord>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BundleRecord {
    pub(crate) skill_ids: Vec<String>,
    pub(crate) connector_ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BundleSkill {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) description: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BundleConnector {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) kind: &'static str,
    pub(crate) needs_sign_in: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BundlePreview {
    pub(crate) skills: Vec<BundleSkill>,
    pub(crate) mcp_servers: Vec<BundleConnector>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ResolvedMcpServer {
    name: String,
    description: String,
    command: Option<String>,
    args: Vec<String>,
    url: Option<String>,
}

pub(crate) fn read_ledger(store: &Store) -> Result<BundleLedger> {
    match store.kv_get(BUNDLES_KEY) {
        Some(raw) => serde_json::from_str(&raw).context("reading plugin bundle ledger"),
        None => Ok(BundleLedger::default()),
    }
}

pub(crate) fn has_connectors(store: &Store, plugin_id: &str) -> Result<bool> {
    Ok(read_ledger(store)?.plugins.get(plugin_id).is_some_and(|record| !record.connector_ids.is_empty()))
}

fn write_ledger(store: &Store, ledger: &BundleLedger) -> Result<()> {
    store.kv_set(BUNDLES_KEY, &serde_json::to_string(ledger)?)
}

fn reject_drive_prefix_in_components(path: &Path, server_name: &str) -> Result<()> {
    for component in path.components() {
        if let Component::Normal(part) = component
            && let Some(text) = part.to_str()
        {
            let bytes = text.as_bytes();
            ensure!(
                !(bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic()),
                "mcpServers entry '{server_name}' must not use a drive prefix"
            );
        }
    }
    Ok(())
}

/// Validates and (when `canon_root` is `Some`) expands `${PLUGIN_DIR}` in a command or argument token.
fn validate_and_expand_mcp_token(
    server_name: &str,
    token: &str,
    allow_flag_prefix: bool,
    canon_root: Option<&Path>,
) -> Result<String> {
    ensure!(!token.contains('\0'), "mcpServers entry '{server_name}' contains a NUL byte");
    ensure!(!token.contains('\\'), "mcpServers entry '{server_name}' must use '/' separators");

    if !token.contains("${PLUGIN_DIR}") {
        ensure!(!token.contains("${"), "mcpServers entry '{server_name}' uses an unsupported variable");
        let check_part = |part: &str| -> Result<()> {
            for component in Path::new(part).components() {
                match component {
                    Component::ParentDir | Component::Prefix(_) => {
                        bail!("mcpServers entry '{server_name}' escapes the plugin directory");
                    }
                    Component::Normal(_) | Component::CurDir | Component::RootDir => {}
                }
            }
            reject_drive_prefix_in_components(Path::new(part), server_name)
        };
        if allow_flag_prefix && let Some((flag, value)) = token.split_once('=') {
            ensure!(
                !flag.contains("..") && !flag.contains(['/', '\\', '\0']),
                "mcpServers entry '{server_name}' escapes the plugin directory"
            );
            check_part(value)?;
        } else {
            check_part(token)?;
        }
        return Ok(token.to_owned());
    }

    let (before, after) = token
        .split_once("${PLUGIN_DIR}")
        .ok_or_else(|| anyhow!("mcpServers entry '{server_name}' invalid `${{PLUGIN_DIR}}` placeholder"))?;
    ensure!(
        !before.contains("${") && !after.contains("${"),
        "mcpServers entry '{server_name}' uses an unsupported variable or multiple placeholders"
    );

    if !before.is_empty() {
        ensure!(allow_flag_prefix, "mcpServers entry '{server_name}' command cannot prefix `${{PLUGIN_DIR}}`");
        let Some(flag) = before.strip_suffix('=') else {
            bail!("mcpServers entry '{server_name}' has an invalid prefix before `${{PLUGIN_DIR}}`");
        };
        ensure!(
            !flag.is_empty()
                && !flag.contains("..")
                && flag.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')),
            "mcpServers entry '{server_name}' has an invalid flag before `${{PLUGIN_DIR}}`"
        );
    }

    if after.is_empty() {
        return Ok(match canon_root {
            Some(root) => format!("{before}{}", root.to_string_lossy()),
            None => token.to_owned(),
        });
    }

    let Some(rel_raw) = after.strip_prefix('/') else {
        bail!("mcpServers entry '{server_name}' must separate `${{PLUGIN_DIR}}` with '/'");
    };
    let rel_clean = validate_rel_path(rel_raw, "mcpServers path")?;
    reject_drive_prefix_in_components(&rel_clean, server_name)?;

    let Some(root) = canon_root else {
        return Ok(token.to_owned());
    };

    let mut cur = root.to_path_buf();
    for component in rel_clean.components() {
        let Component::Normal(part) = component else {
            bail!("mcpServers entry '{server_name}' escapes the plugin directory");
        };
        cur.push(part);
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) => {
                ensure!(!meta.file_type().is_symlink(), "mcpServers entry '{server_name}' resolves through a symlink");
                let canon_cur = std::fs::canonicalize(&cur)
                    .with_context(|| format!("resolving mcpServers path `{}`", cur.display()))?;
                ensure!(canon_cur.starts_with(root), "mcpServers entry '{server_name}' escapes the plugin directory");
                cur = canon_cur;
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(err).with_context(|| format!("inspecting mcpServers path `{}`", cur.display()));
            }
        }
    }
    ensure!(cur.starts_with(root), "mcpServers entry '{server_name}' escapes the plugin directory");
    Ok(format!("{before}{}", cur.to_string_lossy()))
}

fn resolve_mcp_servers(manifest: &PluginManifest, canon_root: Option<&Path>) -> Result<Vec<ResolvedMcpServer>> {
    let Some(mcp_value) = &manifest.mcp_servers else {
        return Ok(Vec::new());
    };
    let servers = mcp_value.as_object().ok_or_else(|| anyhow!("mcpServers must be an object"))?;
    ensure!(!servers.is_empty(), "mcpServers must not be empty");

    let mut out = Vec::with_capacity(servers.len());
    for (name, server) in servers {
        ensure!(!name.trim().is_empty(), "mcpServers names must not be empty");
        ensure!(name.len() <= 80, "mcpServers name '{name}' is too long");
        let map = server.as_object().ok_or_else(|| anyhow!("mcpServers entry '{name}' must be an object"))?;
        ensure!(
            map.keys().all(|k| matches!(
                k.as_str(),
                "name" | "description" | "command" | "args" | "env" | "url" | "headers" | "authMode"
            )),
            "mcpServers entry '{name}' declares an unsupported field"
        );

        let description = match server.get("description") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(text)) => text.clone(),
            Some(_) => bail!("mcpServers entry '{name}' description must be a string"),
        };

        let has_command = server.get("command").is_some_and(|v| !v.is_null());
        let has_url = server.get("url").is_some_and(|v| !v.is_null());
        ensure!(has_command ^ has_url, "mcpServers entry '{name}' must specify either `command` or `url`");

        if has_url {
            ensure!(
                server.get("args").is_none_or(Value::is_null),
                "mcpServers remote entry '{name}' cannot declare `args`"
            );
            let url = server
                .get("url")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("mcpServers entry '{name}' url must be a string"))?;
            ensure!(
                !url.contains("${") && !url.contains('\0') && !url.contains('\\'),
                "mcpServers URL escapes the plugin"
            );
            market::validate_url(url).with_context(|| format!("validating mcpServers entry '{name}' url"))?;
            out.push(ResolvedMcpServer {
                name: name.clone(),
                description,
                command: None,
                args: Vec::new(),
                url: Some(url.to_owned()),
            });
            continue;
        }

        let cmd_raw = server
            .get("command")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("mcpServers entry '{name}' command must be a string"))?;
        let (cmd_opt, raw_args) = market::split_command(cmd_raw, server.get("args"))
            .with_context(|| format!("parsing mcpServers entry '{name}' command"))?;
        let cmd_token = cmd_opt.ok_or_else(|| anyhow!("mcpServers entry '{name}' command must not be empty"))?;
        let command = validate_and_expand_mcp_token(name, &cmd_token, false, canon_root)?;
        let mut args = Vec::with_capacity(raw_args.len());
        for arg in &raw_args {
            args.push(validate_and_expand_mcp_token(name, arg, true, canon_root)?);
        }
        out.push(ResolvedMcpServer { name: name.clone(), description, command: Some(command), args, url: None });
    }

    Ok(out)
}

/// Validates bundle declarations at manifest load time (v2 only). `${PLUGIN_DIR}` is the only
/// accepted placeholder; path escapes and arbitrary environment variables are refused.
pub(crate) fn validate_bundle(manifest: &mut PluginManifest, canon_root: Option<&Path>) -> Result<()> {
    let mut declared = manifest.skills.clone();
    if let Some(root) = canon_root {
        // Portable agent plugins keep their skills in `skills/<name>/SKILL.md` without declaring
        // the folder in the manifest. Discover it, but only when it is a real confined directory.
        let implicit = root.join("skills");
        if let Ok(meta) = std::fs::symlink_metadata(&implicit)
            && meta.is_dir()
        {
            let canon = std::fs::canonicalize(&implicit).context("resolving implicit skills directory")?;
            ensure!(canon.starts_with(root), "skills directory escapes the plugin directory");
            if !declared.iter().any(|raw| raw == "skills") {
                declared.push("skills".to_owned());
            }
        }
    }

    let is_v2 = manifest.api_version == API_VERSION_V2;
    ensure!(
        is_v2 || declared.is_empty() && manifest.mcp_servers.is_none(),
        "bundle fields require apiVersion `{API_VERSION_V2}`"
    );

    let mut dirs = Vec::new();
    for raw in &declared {
        let rel = validate_rel_path(raw, "skills path")?;
        if let Some(root) = canon_root {
            let canon =
                std::fs::canonicalize(root.join(&rel)).with_context(|| format!("resolving skills path '{raw}'"))?;
            ensure!(canon.starts_with(root) && canon.is_dir(), "skills path '{raw}' escapes the plugin directory");
            if !dirs.contains(&canon) {
                dirs.push(canon);
            }
        }
    }

    resolve_mcp_servers(manifest, canon_root)?;

    manifest.bundle_skill_dirs = dirs;
    Ok(())
}

/// Skill ids a bundle actually contributes, from the same `SKILL.md` front matter import uses.
pub(crate) fn collect_skill_ids(dirs: &[PathBuf]) -> Vec<String> {
    let mut ids = Vec::new();
    for dir in dirs {
        let Ok(files) = scan_skill_folders(dir) else { continue };
        for file in files {
            let Ok(md) = std::fs::read(&file) else { continue };
            let fallback =
                file.parent().and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let Ok(skill) = parse_skill_preview(&md, fallback) else { continue };
            if !ids.contains(&skill.id) {
                ids.push(skill.id);
            }
        }
    }
    ids
}

pub(crate) fn mcp_server_names(manifest: &PluginManifest) -> Vec<String> {
    manifest
        .mcp_servers
        .as_ref()
        .and_then(Value::as_object)
        .map(|servers| servers.keys().cloned().collect())
        .unwrap_or_default()
}

pub(crate) fn mcp_connector_ids(manifest: &PluginManifest) -> Vec<String> {
    let mut ids = Vec::new();
    for name in mcp_server_names(manifest) {
        let id = market::slug(&name);
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}

fn build_preview_value(manifest: &PluginManifest, skills: Vec<BundleSkill>) -> Result<Value> {
    let resolved = resolve_mcp_servers(manifest, None)?;
    let mut seen = BTreeSet::new();
    let mut mcp_servers = Vec::new();
    for server in resolved {
        let id = market::slug(&server.name);
        if !seen.insert(id.clone()) {
            continue;
        }
        let kind = if server.command.is_some() { "local" } else { "remote" };
        mcp_servers.push(BundleConnector { id, name: server.name, kind, needs_sign_in: true });
    }

    let bundle = BundlePreview { skills, mcp_servers };
    Ok(json!({
        "preview": true,
        "plugins": 1,
        "skills": bundle.skills.len(),
        "skillItems": bundle.skills,
        "mcpServers": bundle.mcp_servers,
    }))
}

fn parse_skill_preview(md_bytes: &[u8], fallback: String) -> Result<BundleSkill> {
    ensure!(md_bytes.len() <= MAX_SKILL_MD_BYTES, "SKILL.md exceeds the size limit");
    let text = std::str::from_utf8(md_bytes).context("SKILL.md is not valid UTF-8")?;
    let (name, description) = market::front_matter(text);
    Ok(BundleSkill {
        id: market::slug(name.as_deref().unwrap_or(&fallback)),
        name: name.unwrap_or(fallback),
        description: description.unwrap_or_default(),
    })
}

/// Preview parses a local plugin directory read-only without touching skills, connectors, KV, or staging.
/// Credential-looking fields are never read or returned.
pub(crate) fn preview(verified: &VerifiedManifest) -> Result<Value> {
    let manifest = &verified.manifest;
    let mut skills = Vec::new();
    for dir in &manifest.bundle_skill_dirs {
        for file in scan_skill_folders(dir)? {
            let md = std::fs::read(&file).with_context(|| format!("reading {}", file.display()))?;
            let fallback =
                file.parent().and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            skills.push(parse_skill_preview(&md, fallback)?);
        }
    }
    build_preview_value(manifest, skills)
}

/// Preview parses an in-memory archive without writing any file or directory to disk.
pub(crate) fn preview_in_memory(
    manifest: &PluginManifest,
    files: &BTreeMap<PathBuf, (Vec<u8>, bool)>,
    dirs: &BTreeSet<PathBuf>,
) -> Result<Value> {
    let mut skill_roots = Vec::new();
    for raw in &manifest.skills {
        let root = validate_rel_path(raw, "skills path")?;
        let exists_as_dir = dirs.contains(&root)
            || files.keys().any(|path| path.parent().is_some_and(|parent| parent.starts_with(&root)));
        ensure!(exists_as_dir, "resolving skills path '{raw}': directory does not exist");
        if !skill_roots.contains(&root) {
            skill_roots.push(root);
        }
    }
    if manifest.skills.is_empty() && dirs.iter().any(|dir| dir == Path::new("skills")) {
        skill_roots.push(PathBuf::from("skills"));
    }

    let mut skills = Vec::new();
    for root in skill_roots {
        for skill_md_path in scan_memory_skill_folders(&root, files, dirs)? {
            let (md_bytes, _) =
                files.get(&skill_md_path).ok_or_else(|| anyhow!("missing in-memory {}", skill_md_path.display()))?;
            let fallback = skill_md_path
                .parent()
                .and_then(Path::file_name)
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            skills.push(parse_skill_preview(md_bytes, fallback)?);
        }
    }

    build_preview_value(manifest, skills)
}

fn scan_memory_skill_folders(
    root: &Path,
    files: &BTreeMap<PathBuf, (Vec<u8>, bool)>,
    dirs: &BTreeSet<PathBuf>,
) -> Result<Vec<PathBuf>> {
    let mut all_dirs: BTreeSet<PathBuf> = BTreeSet::new();
    all_dirs.insert(root.to_path_buf());
    for d in dirs {
        if d.starts_with(root) {
            all_dirs.insert(d.clone());
        }
    }
    for file in files.keys() {
        if file.starts_with(root) {
            let mut cur = file.parent();
            while let Some(dir) = cur {
                if !dir.starts_with(root) {
                    break;
                }
                all_dirs.insert(dir.to_path_buf());
                cur = dir.parent();
            }
        }
    }

    let mut found = Vec::new();
    let mut pending = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = pending.pop() {
        ensure!(depth <= MAX_SKILL_PREVIEW_DEPTH, "skills directory is too deep");
        let skill_md = dir.join("SKILL.md");
        if files.contains_key(&skill_md) {
            found.push(skill_md);
            continue;
        }
        let target_components = dir.components().count();
        for candidate in &all_dirs {
            if candidate != &dir
                && candidate.parent() == Some(dir.as_path())
                && candidate.components().count() == target_components + 1
            {
                pending.push((candidate.clone(), depth + 1));
            }
        }
    }
    found.sort();
    Ok(found)
}

fn scan_skill_folders(root: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut pending = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = pending.pop() {
        ensure!(depth <= MAX_SKILL_PREVIEW_DEPTH, "skills directory is too deep");
        let mut has_skill_md = false;
        let mut subdirs = Vec::new();
        for entry in std::fs::read_dir(&dir).with_context(|| format!("reading {}", dir.display()))? {
            let path = entry?.path();
            let meta = std::fs::symlink_metadata(&path)?;
            ensure!(!meta.file_type().is_symlink(), "skills directory contains a symlink");
            if meta.is_dir() {
                subdirs.push(path);
            } else if path.file_name().and_then(|n| n.to_str()) == Some("SKILL.md") {
                has_skill_md = true;
                found.push(path);
            }
        }
        if !has_skill_md {
            for subdir in subdirs {
                pending.push((subdir, depth + 1));
            }
        }
    }
    found.sort();
    Ok(found)
}

type ImportSkillsFn<'a> = Box<dyn FnMut(&Store, &Path, &str) -> Result<market::ImportSkillsResult> + Send + 'a>;
type RemoveSkillFn<'a> = Box<dyn FnMut(&Store, &str) -> Result<()> + Send + 'a>;
type RestoreSkillFn<'a> = Box<dyn FnMut(&Store, &market::Skill) -> Result<()> + Send + 'a>;
type ConnectorsMutator = Box<dyn FnOnce(&mut Vec<market::Connector>) -> Result<()> + Send>;
type UpdateConnectorsFn<'a> = Box<dyn FnMut(&Store, ConnectorsMutator) -> Result<()> + Send + 'a>;
type WriteLedgerFn<'a> = Box<dyn FnMut(&Store, &BundleLedger) -> Result<()> + Send + 'a>;

pub(crate) struct BundleOps<'a> {
    pub(crate) import_skills: ImportSkillsFn<'a>,
    pub(crate) remove_skill: RemoveSkillFn<'a>,
    pub(crate) restore_skill: RestoreSkillFn<'a>,
    pub(crate) update_connectors: UpdateConnectorsFn<'a>,
    pub(crate) write_ledger: WriteLedgerFn<'a>,
}

impl Default for BundleOps<'_> {
    fn default() -> Self {
        Self {
            import_skills: Box::new(market::import_plugin_skills_from_dir),
            remove_skill: Box::new(market::remove_skill),
            restore_skill: Box::new(market::restore_plugin_skill),
            update_connectors: Box::new(|store, mutate| market::update_connectors(store, mutate)),
            write_ledger: Box::new(write_ledger),
        }
    }
}

/// Token tracking all bundle mutations made by one install call so either commit or full atomic rollback
/// can run without dropping or duplicating assets or leaving partial state behind.
#[derive(Debug)]
pub(crate) struct BundleRollbackToken {
    plugin_id: String,
    old_record: Option<BundleRecord>,
    old_connectors: Vec<market::Connector>,
    created_skill_ids: Vec<String>,
    created_connector_ids: Vec<String>,
    backed_up_stale_skills: Vec<(market::Skill, Option<PathBuf>)>,
    connectors_mutated: bool,
    ledger_mutated: bool,
    settled: bool,
}

impl BundleRollbackToken {
    /// Finalizes a successful bundle registration by removing temporary backups of stale skills.
    pub(crate) fn commit(mut self) -> Result<()> {
        if self.settled {
            return Ok(());
        }
        self.settled = true;
        let mut errors = Vec::new();
        for (_skill, backup_opt) in self.backed_up_stale_skills.drain(..) {
            if let Some(backup_dir) = backup_opt
                && backup_dir.exists()
                && let Err(err) = std::fs::remove_dir_all(&backup_dir)
            {
                errors.push(format!("removing stale skill backup {}: {err:#}", backup_dir.display()));
            }
        }
        if errors.is_empty() { Ok(()) } else { bail!("{}", errors.join("; ")) }
    }

    /// Reverts every skill, connector, stale-skill removal, and ledger mutation performed by this token.
    pub(crate) fn rollback(self, store: &Store) -> Result<()> {
        let mut ops = BundleOps::default();
        self.rollback_with_ops(store, &mut ops)
    }

    pub(crate) fn rollback_with_ops(mut self, store: &Store, ops: &mut BundleOps<'_>) -> Result<()> {
        if self.settled {
            return Ok(());
        }
        self.settled = true;
        let _guard = SKILLS_LOCK_PLUGIN.locked();
        self.rollback_locked(store, ops)
    }

    fn rollback_locked(&mut self, store: &Store, ops: &mut BundleOps<'_>) -> Result<()> {
        let mut errors = Vec::new();

        for id in self.created_skill_ids.drain(..) {
            if let Err(err) = (ops.remove_skill)(store, &id) {
                errors.push(format!("removing newly registered skill `{id}`: {err:#}"));
            }
        }

        for (skill, backup_opt) in self.backed_up_stale_skills.drain(..) {
            if let Some(backup_dir) = backup_opt
                && backup_dir.exists()
            {
                let dest = skill.dir();
                if let Err(err) = (|| -> Result<()> {
                    if dest.exists() {
                        std::fs::remove_dir_all(&dest)?;
                    } else if let Some(parent) = dest.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    std::fs::rename(&backup_dir, &dest)?;
                    Ok(())
                })() {
                    errors.push(format!("restoring skill files for `{}`: {err:#}", skill.id));
                }
            }
            if let Err(err) = (ops.restore_skill)(store, &skill) {
                errors.push(format!("restoring skill record `{}`: {err:#}", skill.id));
            }
        }

        if self.connectors_mutated {
            let created = std::mem::take(&mut self.created_connector_ids);
            let old_connectors = std::mem::take(&mut self.old_connectors);
            if let Err(err) = (ops.update_connectors)(
                store,
                Box::new(move |items| {
                    items.retain(|c| !created.contains(&c.id));
                    for old in old_connectors {
                        if let Some(pos) = items.iter().position(|c| c.id == old.id) {
                            items[pos] = old;
                        } else {
                            items.push(old);
                        }
                    }
                    Ok(())
                }),
            ) {
                errors.push(format!("restoring connector vault: {err:#}"));
            }
        }

        if self.ledger_mutated {
            match read_ledger(store) {
                Ok(mut ledger) => {
                    match &self.old_record {
                        Some(old) => {
                            ledger.plugins.insert(self.plugin_id.clone(), old.clone());
                        }
                        None => {
                            ledger.plugins.remove(&self.plugin_id);
                        }
                    }
                    if let Err(err) = (ops.write_ledger)(store, &ledger) {
                        errors.push(format!("restoring bundle ledger: {err:#}"));
                    }
                }
                Err(err) => {
                    errors.push(format!("reading bundle ledger for rollback: {err:#}"));
                }
            }
        }

        if errors.is_empty() { Ok(()) } else { bail!("{}", errors.join("; ")) }
    }
}

/// Registers one plugin's bundle assets atomically. On any error, all partial mutations are rolled back
/// before returning `Err`; on success, returns a [`BundleRollbackToken`] that the caller can commit or roll back.
pub(crate) fn register(store: &Store, plugin_id: &str, verified: &VerifiedManifest) -> Result<BundleRollbackToken> {
    register_with_ops(store, plugin_id, verified, BundleOps::default())
}

pub(crate) fn register_with_ops(
    store: &Store,
    plugin_id: &str,
    verified: &VerifiedManifest,
    mut ops: BundleOps<'_>,
) -> Result<BundleRollbackToken> {
    let _guard = SKILLS_LOCK_PLUGIN.locked();
    let manifest = &verified.manifest;
    let source = format!("plugin:{plugin_id}");
    let mut ledger = read_ledger(store)?;
    let old_record = ledger.plugins.get(plugin_id).cloned();
    let old_skill_ids = old_record.as_ref().map(|r| r.skill_ids.clone()).unwrap_or_default();
    let old_connector_ids = old_record.as_ref().map(|r| r.connector_ids.clone()).unwrap_or_default();

    let resolved_servers = resolve_mcp_servers(manifest, Some(&verified.canon_plugin_dir))?;
    let needs_connectors = !resolved_servers.is_empty() || !old_connector_ids.is_empty();

    let existing_connectors = if needs_connectors { market::connectors(store)? } else { Vec::new() };
    let old_connectors: Vec<market::Connector> =
        existing_connectors.iter().filter(|c| old_connector_ids.contains(&c.id)).cloned().collect();
    let old_skills_map: BTreeMap<String, market::Skill> = market::skills(store)
        .into_iter()
        .filter(|s| s.source == source && old_skill_ids.contains(&s.id))
        .map(|s| (s.id.clone(), s))
        .collect();

    let mut token = BundleRollbackToken {
        plugin_id: plugin_id.to_owned(),
        old_record: old_record.clone(),
        old_connectors,
        created_skill_ids: Vec::new(),
        created_connector_ids: Vec::new(),
        backed_up_stale_skills: Vec::new(),
        connectors_mutated: false,
        ledger_mutated: false,
        settled: false,
    };

    let outcome: Result<()> = (|| {
        let mut record = BundleRecord::default();
        let stored_before = market::skills(store);

        let mut skill_dirs = Vec::new();
        if manifest.skills.is_empty() && manifest.bundle_skill_dirs.is_empty() {
            let implicit = verified.canon_plugin_dir.join("skills");
            if let Ok(meta) = std::fs::symlink_metadata(&implicit)
                && meta.is_dir()
            {
                let canon = std::fs::canonicalize(&implicit).context("resolving implicit skills directory")?;
                ensure!(canon.starts_with(&verified.canon_plugin_dir), "skills directory escapes the plugin directory");
                skill_dirs.push(canon);
            }
        }
        if !manifest.skills.is_empty() {
            skill_dirs.extend(manifest.bundle_skill_dirs.iter().cloned());
        }
        for dir in skill_dirs {
            let result = (ops.import_skills)(store, &dir, &source)?;
            for added in &result.added {
                if let Some(id) = added["id"].as_str() {
                    token.created_skill_ids.push(id.to_owned());
                    if !record.skill_ids.iter().any(|existing| existing == id) {
                        record.skill_ids.push(id.to_owned());
                    }
                }
            }
            for skipped in &result.skipped {
                if let Some(id) = &skipped.id
                    && old_skill_ids.contains(id)
                    && stored_before.iter().any(|s| s.id == *id && s.source == source)
                    && !record.skill_ids.iter().any(|existing| existing == id)
                {
                    record.skill_ids.push(id.clone());
                }
            }
            if !result.errors.is_empty() {
                let details =
                    result.errors.iter().map(|e| format!("{}: {}", e.path, e.error)).collect::<Vec<_>>().join("; ");
                bail!("importing bundled skills from '{}' failed: {details}", dir.display());
            }
        }

        if needs_connectors {
            let mut used_ids: Vec<String> = existing_connectors.iter().map(|c| c.id.clone()).collect();
            let mut updated_connectors: Vec<market::Connector> = Vec::new();
            let mut new_connectors: Vec<market::Connector> = Vec::new();

            for server in resolved_servers {
                let reused_id = old_connector_ids
                    .iter()
                    .find(|id| existing_connectors.iter().find(|c| &c.id == *id).is_some_and(|c| c.name == server.name))
                    .cloned();
                let id = if let Some(id) = reused_id {
                    if let Some(existing) = existing_connectors.iter().find(|c| c.id == id) {
                        let mut next = existing.clone();
                        next.description = server.description;
                        next.command = server.command;
                        next.args = server.args;
                        if next.url != server.url {
                            next.url = server.url;
                            next.new_auth_revision();
                        }
                        updated_connectors.push(next);
                    }
                    id
                } else {
                    let id = market::unique_connector_id(&server.name, &used_ids);
                    used_ids.push(id.clone());
                    token.created_connector_ids.push(id.clone());
                    new_connectors.push(market::Connector {
                        id: id.clone(),
                        name: server.name,
                        description: server.description,
                        registry_name: None,
                        command: server.command,
                        args: server.args,
                        env: BTreeMap::new(),
                        url: server.url,
                        headers: BTreeMap::new(),
                        oauth: None,
                        auth_revision: String::new(),
                    });
                    id
                };
                record.connector_ids.push(id);
            }

            let keep_connectors: BTreeSet<&str> = record.connector_ids.iter().map(String::as_str).collect();
            let stale_connectors: Vec<String> =
                old_connector_ids.iter().filter(|id| !keep_connectors.contains(id.as_str())).cloned().collect();

            (ops.update_connectors)(
                store,
                Box::new(move |items| {
                    items.retain(|c| !stale_connectors.contains(&c.id));
                    for updated in updated_connectors {
                        if let Some(pos) = items.iter().position(|c| c.id == updated.id) {
                            items[pos] = updated;
                        }
                    }
                    items.extend(new_connectors);
                    Ok(())
                }),
            )?;
            token.connectors_mutated = true;
        }

        let keep_skills: BTreeSet<&str> = record.skill_ids.iter().map(String::as_str).collect();
        for stale_id in old_skill_ids.iter().filter(|id| !keep_skills.contains(id.as_str())) {
            if let Some(skill) = old_skills_map.get(stale_id) {
                let src_dir = skill.dir();
                let backup_opt = if src_dir.exists() {
                    let parent = src_dir.parent().ok_or_else(|| anyhow!("skill directory has no parent"))?;
                    let backup = parent.join(format!(".backup-bundle-{}-{}", Uuid::new_v4(), skill.id));
                    std::fs::rename(&src_dir, &backup).with_context(|| {
                        format!("backing up stale bundled skill {} -> {}", src_dir.display(), backup.display())
                    })?;
                    Some(backup)
                } else {
                    None
                };
                token.backed_up_stale_skills.push((skill.clone(), backup_opt));
                (ops.remove_skill)(store, &skill.id)?;
            }
        }

        let has_assets = !record.skill_ids.is_empty() || !record.connector_ids.is_empty();
        if has_assets {
            ledger.plugins.insert(plugin_id.to_owned(), record);
        } else {
            ledger.plugins.remove(plugin_id);
        }
        if has_assets || old_record.is_some() {
            (ops.write_ledger)(store, &ledger)?;
            token.ledger_mutated = true;
        }

        Ok(())
    })();

    if let Err(err) = outcome {
        token.settled = true;
        if let Err(rb_err) = token.rollback_locked(store, &mut ops) {
            return Err(anyhow!("{err:#}; bundle rollback failed: {rb_err:#}"));
        }
        return Err(err);
    }

    Ok(token)
}

/// Removes ledger-owned connectors and disables owned skills, but keeps skills in the library.
pub(crate) fn uninstall(store: &Store, plugin_id: &str) -> Result<Value> {
    let _guard = SKILLS_LOCK_PLUGIN.locked();
    let mut ledger = read_ledger(store)?;
    let Some(record) = ledger.plugins.remove(plugin_id) else {
        return Ok(uninstall_summary(0, 0));
    };
    let mut retained = 0usize;
    for id in &record.skill_ids {
        if PluginManager::plugin_skill_disable(store, id) {
            retained += 1;
        }
    }
    if !record.connector_ids.is_empty() {
        market::update_connectors(store, |all| {
            all.retain(|c| !record.connector_ids.contains(&c.id));
            Ok(())
        })?;
    }
    write_ledger(store, &ledger)?;
    Ok(uninstall_summary(retained, record.connector_ids.len()))
}

fn uninstall_summary(retained_skills: usize, removed_connectors: usize) -> Value {
    json!({
        "retainedSkills": retained_skills,
        "removedConnectors": removed_connectors,
        "promptMcpCredentialCleanup": removed_connectors > 0,
    })
}

static SKILLS_LOCK_PLUGIN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;
    use anyhow::bail;

    struct TempDirGuard(PathBuf);

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn base_manifest(id: &str, mcp_servers: Option<Value>, skills: Vec<&str>) -> PluginManifest {
        PluginManifest {
            id: id.into(),
            name: format!("Test {id}"),
            version: "1.0.0".into(),
            api_version: API_VERSION_V2.into(),
            entry: "run.sh".into(),
            description: None,
            scopes: Vec::new(),
            hooks: Vec::new(),
            tools: Vec::new(),
            slots: Vec::new(),
            ui: None,
            activation_events: Vec::new(),
            contributes: None,
            skills: skills.into_iter().map(str::to_owned).collect(),
            mcp_servers,
            app_connector_refs: Vec::new(),
            bundle_skill_dirs: Vec::new(),
        }
    }

    fn make_verified_plugin(
        root: &Path,
        id: &str,
        mcp_servers: Option<&Value>,
        skills: &[(&str, bool)],
    ) -> VerifiedManifest {
        std::fs::create_dir_all(root).unwrap();
        std::fs::write(root.join("run.sh"), "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(root.join("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut skill_roots = Vec::new();
        if !skills.is_empty() {
            skill_roots.push("skills".to_owned());
            for (name, valid) in skills {
                let folder = root.join("skills").join(name);
                std::fs::create_dir_all(&folder).unwrap();
                if *valid {
                    std::fs::write(
                        folder.join("SKILL.md"),
                        format!("---\nname: {name} skill\ndescription: Skill {name}\n---\nBody {name}\n"),
                    )
                    .unwrap();
                } else {
                    std::fs::write(folder.join("SKILL.md"), [0xff, 0xfe, 0xfd]).unwrap();
                }
            }
        }
        let manifest_val = json!({
            "id": id,
            "name": format!("Test {id}"),
            "version": "1.0.0",
            "apiVersion": API_VERSION_V2,
            "entry": "run.sh",
            "skills": skill_roots,
            "mcpServers": mcp_servers,
        });
        std::fs::write(root.join("plugin.json"), serde_json::to_string_pretty(&manifest_val).unwrap()).unwrap();
        crate::plugins::manifest::load_and_verify(root, Some(id)).unwrap()
    }

    #[test]
    fn ledger_round_trips_without_schema_changes() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        let mut ledger = BundleLedger::default();
        ledger.plugins.insert(
            "demo".into(),
            BundleRecord { skill_ids: vec!["demo-skill".into()], connector_ids: vec!["demo-mcp".into()] },
        );
        write_ledger(&store, &ledger).unwrap();
        assert_eq!(read_ledger(&store).unwrap(), ledger);
    }

    #[test]
    fn plugin_dir_rejects_traversal_and_separator_variants() {
        let bad_args = [
            "${PLUGIN_DIR}/safe/../../outside.mjs",
            "${PLUGIN_DIR}/../outside.mjs",
            "${PLUGIN_DIR}\\..\\outside.mjs",
            "${PLUGIN_DIR}/..\\outside.mjs",
            "${PLUGIN_DIR}//etc/passwd",
            "${PLUGIN_DIR}/",
            "${PLUGIN_DIR}evil/index.mjs",
            "../${PLUGIN_DIR}/mcp/index.mjs",
            "/${PLUGIN_DIR}/mcp/index.mjs",
            "C:${PLUGIN_DIR}/mcp/index.mjs",
            "${PLUGIN_DIR}/C:/outside.mjs",
            "${PLUGIN_DIR}/a\0b.mjs",
            "--config=${PLUGIN_DIR}/safe/../../outside.json",
            "${HOME}/mcp/index.mjs",
            "${PLUGIN_DIR}/${OTHER}",
            "safe/../../outside.mjs",
            "--config=../outside.json",
        ];
        for arg in bad_args {
            let mut m = base_manifest("bundle.badarg", Some(json!({"s": {"command": "node", "args": [arg]}})), vec![]);
            assert!(validate_bundle(&mut m, None).is_err(), "arg `{arg}` must be rejected");
        }

        for cmd in [
            "${PLUGIN_DIR}/safe/../../outside",
            "${PLUGIN_DIR}\\outside",
            "--prefix=${PLUGIN_DIR}/bin/srv",
            "${HOME}/bin/srv",
        ] {
            let mut m = base_manifest("bundle.badcmd", Some(json!({"s": {"command": cmd}})), vec![]);
            assert!(validate_bundle(&mut m, None).is_err(), "command `{cmd}` must be rejected");
        }
    }

    #[test]
    fn plugin_dir_expands_command_and_args_and_rejects_symlink_escape() {
        let temp = TempDirGuard(std::env::temp_dir().join(format!("codync-bundle-b1-{}", Uuid::new_v4())));
        let plugin_dir = temp.0.join("plugin");
        let outside = temp.0.join("outside.mjs");
        std::fs::create_dir_all(plugin_dir.join("mcp")).unwrap();
        std::fs::create_dir_all(plugin_dir.join("bin")).unwrap();
        std::fs::write(plugin_dir.join("mcp/index.mjs"), "console.log('ok');").unwrap();
        std::fs::write(plugin_dir.join("mcp/cfg.json"), "{}").unwrap();
        std::fs::write(plugin_dir.join("bin/srv"), "#!/bin/sh\n").unwrap();
        std::fs::write(&outside, "evil").unwrap();

        let verified = make_verified_plugin(
            &plugin_dir,
            "bundle.expand",
            Some(&json!({
                "local-bin": {
                    "command": "${PLUGIN_DIR}/bin/srv",
                    "args": ["${PLUGIN_DIR}/mcp/index.mjs", "--config=${PLUGIN_DIR}/mcp/cfg.json", "--port=8080"]
                }
            })),
            &[],
        );

        let store = Store::open(Path::new(":memory:")).unwrap();
        let token = register(&store, "bundle.expand", &verified).unwrap();
        token.commit().unwrap();

        let connectors = market::connectors(&store).unwrap();
        assert_eq!(connectors.len(), 1);
        let c = &connectors[0];
        let canon = verified.canon_plugin_dir.to_string_lossy();
        assert_eq!(c.command.as_deref(), Some(format!("{canon}/bin/srv").as_str()));
        assert_eq!(
            c.args,
            vec![format!("{canon}/mcp/index.mjs"), format!("--config={canon}/mcp/cfg.json"), "--port=8080".to_owned()]
        );
        assert!(!format!("{:?}", (&c.command, &c.args)).contains("${PLUGIN_DIR}"));

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, plugin_dir.join("mcp/escape.mjs")).unwrap();
            let err = validate_and_expand_mcp_token(
                "local-bin",
                "${PLUGIN_DIR}/mcp/escape.mjs",
                true,
                Some(&verified.canon_plugin_dir),
            )
            .unwrap_err();
            assert!(format!("{err:#}").contains("symlink"), "unexpected error: {err:#}");
        }
    }

    #[test]
    fn broken_skill_in_bundle_fails_install_and_rolls_back_all_assets() {
        let temp = TempDirGuard(std::env::temp_dir().join(format!("codync-bundle-b4-{}", Uuid::new_v4())));
        let plugin_dir = temp.0.join("plugin");
        let verified = make_verified_plugin(
            &plugin_dir,
            "bundle.broken.skill",
            Some(&json!({"helper": {"command": "node", "args": ["${PLUGIN_DIR}/mcp/index.mjs"]}})),
            &[("aaa-valid", true), ("zzz-broken", false)],
        );
        let store = Store::open(Path::new(":memory:")).unwrap();
        let err = register(&store, "bundle.broken.skill", &verified).unwrap_err();
        assert!(format!("{err:#}").contains("not valid UTF-8"), "unexpected error: {err:#}");
        assert!(market::skills(&store).is_empty(), "partial valid skill must be rolled back");
        assert!(market::connectors(&store).unwrap().is_empty(), "connector must not be written");
        assert_eq!(read_ledger(&store).unwrap(), BundleLedger::default());
    }

    #[test]
    fn ledger_failure_and_rollback_restore_exact_connectors_and_skills() {
        let temp = TempDirGuard(std::env::temp_dir().join(format!("codync-bundle-b2-{}", Uuid::new_v4())));
        let store = Store::open(Path::new(":memory:")).unwrap();

        // Pre-existing user connector that must never be touched by bundle upgrades/rollbacks.
        let user_conn = market::Connector {
            id: "user-mcp".into(),
            name: "User MCP".into(),
            description: "User owned".into(),
            registry_name: None,
            command: Some("npx".into()),
            args: vec!["user-srv".into()],
            env: BTreeMap::from([("API_KEY".into(), "user-secret".into())]),
            url: None,
            headers: BTreeMap::new(),
            oauth: None,
            auth_revision: "rev-user".into(),
        };
        market::save_connectors(&store, std::slice::from_ref(&user_conn)).unwrap();

        let v1_dir = temp.0.join("v1");
        let v1 = make_verified_plugin(
            &v1_dir,
            "bundle.atomic",
            Some(&json!({
                "helper": {"command": "node", "args": ["${PLUGIN_DIR}/v1.mjs"], "description": "v1 helper"},
                "legacy": {"url": "https://legacy.example.test/mcp", "description": "v1 legacy"}
            })),
            &[("alpha", true), ("beta-old", true)],
        );
        register(&store, "bundle.atomic", &v1).unwrap().commit().unwrap();

        // Simulate user adding credentials to v1's `helper` connector so rollback must restore them field-by-field.
        market::update_connectors(&store, |items| {
            let helper = items.iter_mut().find(|c| c.name == "helper").unwrap();
            helper.env.insert("TOKEN".into(), "keep-v1-token".into());
            helper.auth_revision = "rev-v1-helper".into();
            Ok(())
        })
        .unwrap();

        let before_connectors = market::connectors(&store).unwrap();
        let before_skills = market::skills(&store);
        let before_ledger = read_ledger(&store).unwrap();
        assert_eq!(before_connectors.len(), 3);
        assert_eq!(before_skills.len(), 2);

        let v2_dir = temp.0.join("v2");
        let v2 = make_verified_plugin(
            &v2_dir,
            "bundle.atomic",
            Some(&json!({
                "helper": {"command": "node", "args": ["${PLUGIN_DIR}/v2.mjs"], "description": "v2 helper"},
                "fresh": {"url": "https://fresh.example.test/mcp", "description": "v2 fresh"}
            })),
            &[("alpha", true), ("gamma-new", true)],
        );

        // Fault 1: fail inside `write_ledger` after skills & connectors & stale-skill cleanup ran.
        let ops = BundleOps { write_ledger: Box::new(|_, _| bail!("simulated ledger failure")), ..Default::default() };
        let err = register_with_ops(&store, "bundle.atomic", &v2, ops).unwrap_err();
        assert!(format!("{err:#}").contains("simulated ledger failure"));

        assert_eq!(market::connectors(&store).unwrap(), before_connectors);
        assert_eq!(market::skills(&store), before_skills);
        assert_eq!(read_ledger(&store).unwrap(), before_ledger);
        for s in &before_skills {
            assert!(s.dir().join("SKILL.md").exists(), "stale skill `{}` files must be restored", s.id);
        }

        // Fault 2: register succeeds and returns token, then post-register step triggers explicit rollback.
        let token = register(&store, "bundle.atomic", &v2).unwrap();
        assert_ne!(market::connectors(&store).unwrap(), before_connectors);
        assert_ne!(read_ledger(&store).unwrap(), before_ledger);
        token.rollback(&store).unwrap();

        assert_eq!(market::connectors(&store).unwrap(), before_connectors);
        assert_eq!(market::skills(&store), before_skills);
        assert_eq!(read_ledger(&store).unwrap(), before_ledger);
        for s in &before_skills {
            assert!(s.dir().join("SKILL.md").exists(), "stale skill `{}` files must survive rollback", s.id);
        }

        // Fault 3: rollback error is propagated rather than swallowed.
        let mut fail_ops =
            BundleOps { remove_skill: Box::new(|_, id| bail!("cannot delete skill {id}")), ..Default::default() };
        let token2 = register(&store, "bundle.atomic", &v2).unwrap();
        let rb_err = token2.rollback_with_ops(&store, &mut fail_ops).unwrap_err();
        assert!(format!("{rb_err:#}").contains("cannot delete skill"), "unexpected error: {rb_err:#}");
    }
}
