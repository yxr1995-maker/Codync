//! Portable agent plugin compatibility (Codex / Claude Code / Codync layouts).
//!
//! Nothing here writes files or stores credentials. Manifests are normalized into the existing
//! [`PluginManifest`] shape; bundled MCP configs only contribute commands, args and URLs, never
//! env/header values, so a bundle's secrets are never read back out of the host.

use super::manifest::{API_VERSION_V2, PluginManifest, validate_rel_path};
use crate::market;
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Which on-disk convention a plugin uses. `codync` is the native Codync manifest.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PluginFormat {
    Codex,
    Claude,
    #[default]
    Codync,
}

const MANIFEST_CANDIDATES: &[(&str, PluginFormat)] = &[
    (".codex-plugin/plugin.json", PluginFormat::Codex),
    (".claude-plugin/plugin.json", PluginFormat::Claude),
    ("plugin.json", PluginFormat::Codync),
    ("manifest.json", PluginFormat::Codync),
];

const ENTRY_CANDIDATES: &[&str] = &["index.mjs", "index.js", "run.sh", "bin/run.sh", "server.js", "main.js", "run.py"];

const MCP_FILES: &[&str] = &[".mcp.json", "mcp.json"];
const APP_FILE: &str = ".app.json";
const MARKETPLACE_FILE: &str = ".agents/plugins/marketplace.json";

/// Manifest paths probed for a portable plugin, in precedence order.
pub(crate) fn manifest_rel_candidates() -> impl Iterator<Item = &'static str> {
    MANIFEST_CANDIDATES.iter().map(|(rel, _)| *rel)
}

pub(crate) fn format_for_manifest_rel(rel: &str) -> PluginFormat {
    MANIFEST_CANDIDATES.iter().find(|(candidate, _)| *candidate == rel).map_or(PluginFormat::Codync, |(_, f)| *f)
}

/// Reads the first manifest found in `canon_root` and normalizes it into a Codync manifest.
pub(crate) fn locate_and_normalize(
    canon_root: &Path,
    expected_id: Option<&str>,
) -> Result<(PluginManifest, PluginFormat)> {
    let (format, mut raw) = read_first_manifest(canon_root)?;
    if raw.get("entry").and_then(Value::as_str).is_none() && format != PluginFormat::Codync {
        raw["entry"] = Value::String(choose_entry_in_dir(canon_root)?);
    }
    let manifest = normalize_manifest_value(raw, format, expected_id)?;
    Ok((manifest, format))
}

fn read_first_manifest(canon_root: &Path) -> Result<(PluginFormat, Value)> {
    for (rel, format) in MANIFEST_CANDIDATES {
        let path = canon_root.join(rel);
        let canon = match std::fs::canonicalize(&path) {
            Ok(canon) => canon,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err).with_context(|| format!("reading plugin manifest {}", path.display())),
        };
        ensure!(canon.starts_with(canon_root), "plugin manifest escapes the plugin directory");
        let text =
            std::fs::read_to_string(&canon).with_context(|| format!("reading plugin manifest {}", canon.display()))?;
        let raw: Value = serde_json::from_str(&text).with_context(|| format!("parsing {}", canon.display()))?;
        ensure!(raw.is_object(), "plugin manifest must be a JSON object");
        return Ok((*format, raw));
    }
    bail!(
        "no plugin manifest found (expected .codex-plugin/plugin.json, .claude-plugin/plugin.json, plugin.json or manifest.json)"
    )
}

fn string_field(obj: &Map<String, Value>, key: &str) -> Option<String> {
    obj.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

fn parse_skill_paths(value: Option<&Value>) -> Result<Vec<String>> {
    let Some(value) = value else { return Ok(Vec::new()) };
    let items = value.as_array().ok_or_else(|| anyhow!("`skills` must be an array"))?;
    let mut out = Vec::new();
    for item in items {
        let raw = item
            .as_str()
            .or_else(|| item.get("path").and_then(Value::as_str))
            .ok_or_else(|| anyhow!("`skills` entries must be strings or objects with `path`"))?;
        let rel = validate_rel_path(raw, "skills path")?;
        let rel = super::manifest::posix_rel(&rel);
        if !out.contains(&rel) {
            out.push(rel);
        }
    }
    Ok(out)
}

fn is_executable(path: &Path) -> Result<bool> {
    let meta = std::fs::metadata(path)?;
    if !meta.is_file() {
        return Ok(false);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        Ok(meta.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        Ok(true)
    }
}

fn choose_entry_in_dir(canon_root: &Path) -> Result<String> {
    for rel in ENTRY_CANDIDATES {
        let joined = canon_root.join(rel);
        let Ok(canon) = std::fs::canonicalize(&joined) else { continue };
        if canon.starts_with(canon_root) && is_executable(&canon).unwrap_or(false) {
            return Ok((*rel).to_owned());
        }
    }
    bail!("portable plugin has no executable entry (looked for {})", ENTRY_CANDIDATES.join(", "))
}

pub(crate) fn choose_entry_in_files(files: &std::collections::BTreeMap<PathBuf, (Vec<u8>, bool)>) -> Option<String> {
    ENTRY_CANDIDATES
        .iter()
        .find(|rel| files.get(Path::new(rel)).is_some_and(|(_, exec)| *exec || cfg!(not(unix))))
        .map(|rel| (*rel).to_owned())
}

/// Normalizes a Codex/Claude/Codync manifest value into [`PluginManifest`].
pub(crate) fn normalize_manifest_value(
    mut value: Value,
    format: PluginFormat,
    expected_id: Option<&str>,
) -> Result<PluginManifest> {
    let obj = value.as_object_mut().ok_or_else(|| anyhow!("plugin manifest must be a JSON object"))?;
    let raw_name = string_field(obj, "name");
    let raw_id = string_field(obj, "id");
    let id = raw_id
        .clone()
        .filter(|id| market::slug(id) == *id)
        .or_else(|| expected_id.map(str::to_owned))
        .or_else(|| raw_name.as_deref().map(market::slug))
        .ok_or_else(|| anyhow!("plugin manifest needs an `id` or `name`"))?;
    ensure!(!id.is_empty(), "plugin id must not be empty");
    let name = raw_name.filter(|name| !name.trim().is_empty()).unwrap_or_else(|| id.clone());
    let version = string_field(obj, "version").unwrap_or_else(|| "0.1.0".to_owned());
    let api_version = string_field(obj, "apiVersion")
        .or_else(|| string_field(obj, "api_version"))
        .filter(|api| api.starts_with("codync/plugin/"))
        .unwrap_or_else(|| API_VERSION_V2.to_owned());
    let entry = string_field(obj, "entry").unwrap_or_default();
    let description = string_field(obj, "description");
    let skills = parse_skill_paths(obj.get("skills"))?;
    let mcp_servers =
        obj.get("mcpServers").or_else(|| obj.get("mcp_servers")).cloned().filter(|value| !value.is_null());

    if format == PluginFormat::Codync {
        obj.entry("id".to_owned()).or_insert(Value::String(id));
        obj.entry("name".to_owned()).or_insert(Value::String(name));
        obj.entry("version".to_owned()).or_insert(Value::String(version));
        obj.entry("apiVersion".to_owned()).or_insert(Value::String(api_version));
        obj.entry("entry".to_owned()).or_insert(Value::String(entry));
        return serde_json::from_value(value).context("parsing Codync plugin manifest");
    }

    let mut normalized = Map::new();
    normalized.insert("id".into(), Value::String(id));
    normalized.insert("name".into(), Value::String(name));
    normalized.insert("version".into(), Value::String(version));
    normalized.insert("apiVersion".into(), Value::String(api_version));
    normalized.insert("entry".into(), Value::String(entry));
    if let Some(description) = description {
        normalized.insert("description".into(), Value::String(description));
    }
    if !skills.is_empty() {
        normalized.insert("skills".into(), Value::Array(skills.into_iter().map(Value::String).collect()));
    }
    if let Some(mcp_servers) = mcp_servers {
        normalized.insert("mcpServers".into(), mcp_servers);
    }
    normalized.insert("scopes".into(), Value::Array(Vec::new()));
    normalized.insert("hooks".into(), Value::Array(Vec::new()));
    normalized.insert("tools".into(), Value::Array(Vec::new()));
    normalized.insert("slots".into(), Value::Array(Vec::new()));
    normalized.insert("activationEvents".into(), Value::Array(Vec::new()));
    serde_json::from_value(Value::Object(normalized)).context("normalizing plugin manifest")
}

fn normalize_placeholders(raw: &str) -> String {
    raw.replace("${PLUGIN_ROOT}", "${PLUGIN_DIR}").replace("${PLUGIN_DATA}", "${PLUGIN_DIR}/data")
}

fn normalize_token(value: &Value) -> Value {
    match value {
        Value::String(text) => Value::String(normalize_placeholders(text)),
        Value::Array(items) => Value::Array(items.iter().map(normalize_token).collect()),
        other => other.clone(),
    }
}

fn parse_mcp_config(raw: &Value) -> Result<Option<Value>> {
    let Some(servers) = raw.get("mcpServers").or_else(|| raw.get("servers")) else {
        return Ok(None);
    };
    let servers = servers.as_object().ok_or_else(|| anyhow!("MCP config servers must be an object"))?;
    ensure!(!servers.is_empty(), "MCP config must not be empty");
    let mut out = Map::new();
    for (name, server) in servers {
        let map = server.as_object().ok_or_else(|| anyhow!("MCP config entry `{name}` must be an object"))?;
        let mut clean = Map::new();
        for key in ["name", "description", "command", "args", "url"] {
            if let Some(value) = map.get(key) {
                let value = if matches!(key, "command" | "args") { normalize_token(value) } else { value.clone() };
                clean.insert(key.to_owned(), value);
            }
        }
        // Env/header values are deliberately dropped: they are placeholders for the user's own
        // credentials and must never enter the manifest, KV or renderer.
        out.insert(name.clone(), Value::Object(clean));
    }
    Ok(Some(Value::Object(out)))
}

fn read_compat_json(canon_root: &Path, rel: &str) -> Result<Option<Value>> {
    let path = canon_root.join(rel);
    let canon = match std::fs::canonicalize(&path) {
        Ok(canon) => canon,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err).with_context(|| format!("reading {}", path.display())),
    };
    ensure!(canon.starts_with(canon_root), "plugin companion file escapes the plugin directory");
    let text = std::fs::read_to_string(&canon).with_context(|| format!("reading {}", canon.display()))?;
    let value = serde_json::from_str(&text).with_context(|| format!("parsing {}", canon.display()))?;
    Ok(Some(value))
}

/// Fills `mcpServers` from `.mcp.json` / `mcp.json` when the manifest does not declare any.
pub(crate) fn apply_compatible_mcp(manifest: &mut PluginManifest, canon_root: &Path) -> Result<()> {
    if manifest.mcp_servers.is_some() {
        return Ok(());
    }
    for rel in MCP_FILES {
        if let Some(raw) = read_compat_json(canon_root, rel)? {
            if let Some(servers) = parse_mcp_config(&raw)? {
                manifest.mcp_servers = Some(servers);
                return Ok(());
            }
        }
    }
    Ok(())
}

pub(crate) fn apply_compatible_mcp_from_files(
    manifest: &mut PluginManifest,
    files: &std::collections::BTreeMap<PathBuf, (Vec<u8>, bool)>,
) -> Result<()> {
    if manifest.mcp_servers.is_some() {
        return Ok(());
    }
    for rel in MCP_FILES {
        let Some((bytes, _)) = files.get(Path::new(rel)) else { continue };
        let raw: Value = serde_json::from_slice(bytes).with_context(|| format!("parsing {rel}"))?;
        if let Some(servers) = parse_mcp_config(&raw)? {
            manifest.mcp_servers = Some(servers);
            return Ok(());
        }
    }
    Ok(())
}

fn safe_connector_ref(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() || raw.len() > 80 {
        return None;
    }
    let safe = raw.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && raw.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric);
    Some(if safe { raw.to_ascii_lowercase() } else { market::slug(raw) })
}

fn parse_app_connectors(raw: &Value) -> Result<Vec<String>> {
    let mut out = BTreeSet::new();
    for key in ["connectors", "integrations", "apps"] {
        let Some(items) = raw.get(key).and_then(Value::as_array) else { continue };
        for item in items {
            let raw_ref = item
                .as_str()
                .or_else(|| item.get("id").and_then(Value::as_str))
                .or_else(|| item.get("slug").and_then(Value::as_str))
                .or_else(|| item.get("name").and_then(Value::as_str));
            if let Some(value) = raw_ref.and_then(safe_connector_ref) {
                out.insert(value);
            }
        }
    }
    if let Some(single) = raw.get("connector").and_then(Value::as_str).and_then(safe_connector_ref) {
        out.insert(single);
    }
    Ok(out.into_iter().collect())
}

/// Connector ids/slugs referenced by `.app.json`; no other fields (especially no secrets) are read.
pub(crate) fn app_connector_refs(canon_root: &Path) -> Result<Vec<String>> {
    match read_compat_json(canon_root, APP_FILE)? {
        Some(raw) => parse_app_connectors(&raw),
        None => Ok(Vec::new()),
    }
}

pub(crate) fn app_connector_refs_from_files(
    files: &std::collections::BTreeMap<PathBuf, (Vec<u8>, bool)>,
) -> Result<Vec<String>> {
    let Some((bytes, _)) = files.get(Path::new(APP_FILE)) else { return Ok(Vec::new()) };
    let raw: Value = serde_json::from_slice(bytes).with_context(|| format!("parsing {APP_FILE}"))?;
    parse_app_connectors(&raw)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MarketplaceEntry {
    pub id: String,
    pub name: String,
    pub source: String,
}

/// Parses the portable `.agents/plugins/marketplace.json` index without following sources.
pub(crate) fn parse_marketplace_index(raw: &Value) -> Result<Vec<MarketplaceEntry>> {
    let items = raw
        .get("plugins")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("marketplace index needs a `plugins` array"))?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let map = item.as_object().ok_or_else(|| anyhow!("marketplace plugin entries must be objects"))?;
        let name = map.get("name").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
        let id = map.get("id").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
        let id = id.map_or_else(
            || name.map_or_else(|| "plugin".to_owned(), market::slug),
            |id| {
                if market::slug(id) == id { id.to_owned() } else { market::slug(id) }
            },
        );
        let source = map
            .get("source")
            .or_else(|| map.get("path"))
            .or_else(|| map.get("dir"))
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("marketplace plugin `{id}` needs a source"))?;
        if source.starts_with("https://github.com/") {
            // A repository URL; `parse_source` validates it again at install time.
        } else {
            validate_rel_path(source, "marketplace source")?;
        }
        let display_name = name.map_or_else(|| id.clone(), str::to_owned);
        out.push(MarketplaceEntry { id, name: display_name, source: source.to_owned() });
    }
    Ok(out)
}

pub(crate) fn read_marketplace_index(canon_root: &Path) -> Result<Vec<MarketplaceEntry>> {
    match read_compat_json(canon_root, MARKETPLACE_FILE)? {
        Some(raw) => parse_marketplace_index(&raw),
        None => Ok(Vec::new()),
    }
}

pub(crate) fn read_marketplace_index_from_files(
    files: &std::collections::BTreeMap<PathBuf, (Vec<u8>, bool)>,
) -> Result<Vec<MarketplaceEntry>> {
    let Some((bytes, _)) = files.get(Path::new(MARKETPLACE_FILE)) else { return Ok(Vec::new()) };
    let raw: Value = serde_json::from_slice(bytes).with_context(|| format!("parsing {MARKETPLACE_FILE}"))?;
    parse_marketplace_index(&raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;
    use uuid::Uuid;

    fn temp_dir() -> PathBuf {
        fs::canonicalize(&std::env::temp_dir())
            .unwrap_or_else(|_| std::env::temp_dir())
            .join(format!("codync-compat-{}", Uuid::new_v4()))
    }

    fn write_exec(path: &Path) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(
            path,
            "#!/bin/sh\
exit 0\
",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mut perms = fs::metadata(path).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(path, perms).unwrap();
        }
    }

    #[test]
    fn probes_codex_claude_then_codync_manifest() {
        let dir = temp_dir();
        write_exec(&dir.join("index.mjs"));
        fs::create_dir_all(dir.join(".codex-plugin")).unwrap();
        fs::write(dir.join(".codex-plugin/plugin.json"), r#"{"name":"Pstack Skills","version":"1.0.0"}"#).unwrap();
        let (manifest, format) = locate_and_normalize(&dir, Some("pstack-skills")).unwrap();
        assert_eq!(format, PluginFormat::Codex);
        assert_eq!(manifest.id, "pstack-skills");
        assert_eq!(manifest.name, "Pstack Skills");
        assert_eq!(manifest.entry, "index.mjs");
        assert_eq!(manifest.api_version, API_VERSION_V2);
        fs::remove_dir_all(&dir).unwrap();

        let dir = temp_dir();
        write_exec(&dir.join("index.js"));
        fs::create_dir_all(dir.join(".claude-plugin")).unwrap();
        fs::write(dir.join(".claude-plugin/plugin.json"), r#"{"name":"Claude Skill Pack"}"#).unwrap();
        let (manifest, format) = locate_and_normalize(&dir, Some("claude-skill-pack")).unwrap();
        assert_eq!(format, PluginFormat::Claude);
        assert_eq!(manifest.entry, "index.js");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn mcp_config_rewrites_root_and_data_placeholders_and_drops_secrets() {
        let dir = temp_dir();
        write_exec(&dir.join("index.mjs"));
        fs::write(
            dir.join(".mcp.json"),
            json!({"mcpServers": {"helper": {"command": "node", "args": ["${PLUGIN_ROOT}/server.mjs", "--data=${PLUGIN_DATA}/x"], "env": {"TOKEN": "must-not-enter"}}}})
                .to_string(),
        )
        .unwrap();
        let mut manifest = PluginManifest {
            id: "demo".into(),
            name: "Demo".into(),
            version: "1.0.0".into(),
            api_version: API_VERSION_V2.into(),
            entry: "index.mjs".into(),
            description: None,
            scopes: Vec::new(),
            hooks: Vec::new(),
            tools: Vec::new(),
            slots: Vec::new(),
            ui: None,
            activation_events: Vec::new(),
            contributes: None,
            skills: Vec::new(),
            mcp_servers: None,
            app_connector_refs: Vec::new(),
            bundle_skill_dirs: Vec::new(),
        };
        apply_compatible_mcp(&mut manifest, &dir).unwrap();
        let servers = manifest.mcp_servers.unwrap();
        let helper = &servers["helper"];
        assert_eq!(helper["args"][0], "${PLUGIN_DIR}/server.mjs");
        assert_eq!(helper["args"][1], "--data=${PLUGIN_DIR}/data/x");
        assert!(helper.get("env").is_none());
        assert!(!servers.to_string().contains("must-not-enter"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn app_json_keeps_connector_refs_and_never_secrets() {
        let dir = temp_dir();
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(".app.json"),
            json!({"connectors": ["github", {"id": "linear-app", "token": "must-not-enter"}], "integrations": [{"slug": "Slack"}]})
                .to_string(),
        )
        .unwrap();
        let refs = app_connector_refs(&dir).unwrap();
        assert_eq!(refs, vec!["github".to_owned(), "linear-app".to_owned(), "slack".to_owned()]);
        assert!(!refs.join(",").contains("must-not-enter"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn marketplace_index_rejects_traversal() {
        let ok = json!({"plugins": [{"name": "Bundle", "source": "plugins/bundle"}]});
        assert_eq!(parse_marketplace_index(&ok).unwrap()[0].source, "plugins/bundle");
        let bad = json!({"plugins": [{"name": "Bundle", "source": "../outside"}]});
        assert!(parse_marketplace_index(&bad).is_err());
    }
}
