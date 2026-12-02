//! Plugin manifest (`plugin.json`) parsing, schema validation, and path confinement checks.

use anyhow::{Context, Result, anyhow, bail, ensure};
use regex::Regex;
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

pub const API_VERSION: &str = "codync/plugin/v1";
pub const DEFAULT_HOOK_TIMEOUT_MS: u64 = 1500;
pub const MAX_HOOK_TIMEOUT_MS: u64 = 3000;

static PLUGIN_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9._-]{1,62}$").expect("valid plugin id regex"));
static TOOL_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z][a-zA-Z0-9_.-]{0,63}$").expect("valid tool name regex"));

const fn default_hook_timeout_ms() -> u64 {
    DEFAULT_HOOK_TIMEOUT_MS
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginUiSpec {
    pub dir: String,
    pub entry: String,
    #[serde(default)]
    pub slots: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginHookSpec {
    pub event: String,
    #[serde(default = "default_hook_timeout_ms")]
    pub timeout_ms: u64,
    /// Advisory dispatch mode (`fuse` / `readonly`); ignored by the host runtime (verdict still drives Fuse).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
}

impl PluginHookSpec {
    /// Returns the effective timeout clamped to `[1, 3000]` milliseconds.
    pub fn clamped_timeout_ms(&self) -> u64 {
        self.timeout_ms.clamp(1, MAX_HOOK_TIMEOUT_MS)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginToolSpec {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

/// Forward-compatible `plugin.json` manifest (`tools`, `hooks`, `slots`, `scopes`, `ui`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub api_version: String,
    pub entry: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub hooks: Vec<PluginHookSpec>,
    #[serde(default)]
    pub tools: Vec<PluginToolSpec>,
    #[serde(default)]
    pub slots: Vec<Value>,
    #[serde(default)]
    pub ui: Option<PluginUiSpec>,
}

#[derive(Clone, Debug)]
pub struct VerifiedUi {
    pub canon_dir: PathBuf,
    pub entry_rel: String,
    pub slots: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct VerifiedManifest {
    pub manifest: PluginManifest,
    pub plugin_dir: PathBuf,
    pub canon_plugin_dir: PathBuf,
    pub canon_entry: PathBuf,
    pub ui: Option<VerifiedUi>,
}

/// Validates a manifest relative path lexically: forbids empty paths, NUL bytes, backslashes,
/// absolute paths, drive prefixes, and `..` parent traversal.
pub(crate) fn validate_rel_path(raw: &str, field: &str) -> Result<PathBuf> {
    ensure!(!raw.is_empty(), "{field} must not be empty");
    ensure!(!raw.contains('\0'), "{field} contains a NUL byte");
    ensure!(!raw.contains('\\'), "{field} must use '/' separators");
    ensure!(!raw.starts_with('/'), "{field} must be a relative path");
    let bytes = raw.as_bytes();
    ensure!(
        !(bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic()),
        "{field} must not use a drive prefix"
    );

    let mut clean = PathBuf::new();
    for component in Path::new(raw).components() {
        match component {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                bail!("{field} escapes the plugin directory");
            }
        }
    }
    ensure!(!clean.as_os_str().is_empty(), "{field} must point to a file or directory");
    Ok(clean)
}

pub(crate) fn posix_rel(path: &Path) -> String {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(p) => Some(p.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

pub fn validate_plugin_id(id: &str) -> Result<()> {
    ensure!(PLUGIN_ID_RE.is_match(id), "invalid plugin id '{id}'");
    ensure!(!id.contains(".."), "invalid plugin id '{id}'");
    Ok(())
}

/// Loads, parses, and security-verifies `<plugin_dir>/plugin.json`.
pub fn load_and_verify(plugin_dir: &Path, expected_id: Option<&str>) -> Result<VerifiedManifest> {
    let manifest_path = plugin_dir.join("plugin.json");
    let canon_plugin_dir = std::fs::canonicalize(plugin_dir)
        .with_context(|| format!("canonicalizing plugin directory {}", plugin_dir.display()))?;
    ensure!(canon_plugin_dir.is_dir(), "plugin path is not a directory");

    // Ensure `plugin.json` itself is not a symlink escaping the plugin directory.
    let canon_manifest = std::fs::canonicalize(&manifest_path)
        .with_context(|| format!("reading plugin manifest {}", manifest_path.display()))?;
    ensure!(canon_manifest.starts_with(&canon_plugin_dir), "plugin.json escapes the plugin directory");

    let raw =
        std::fs::read_to_string(&canon_manifest).with_context(|| format!("reading {}", canon_manifest.display()))?;
    let mut manifest: PluginManifest =
        serde_json::from_str(&raw).with_context(|| format!("parsing {}", canon_manifest.display()))?;

    validate_plugin_id(&manifest.id)?;
    if let Some(expected) = expected_id {
        ensure!(manifest.id == expected, "manifest id '{}' does not match directory '{expected}'", manifest.id);
    }
    ensure!(!manifest.name.trim().is_empty(), "plugin name must not be empty");
    Version::parse(&manifest.version).with_context(|| format!("invalid semver version '{}'", manifest.version))?;
    ensure!(
        manifest.api_version == API_VERSION,
        "unsupported apiVersion '{}' (expected '{API_VERSION}')",
        manifest.api_version
    );

    for hook in &mut manifest.hooks {
        ensure!(!hook.event.trim().is_empty(), "hook event must not be empty");
        hook.timeout_ms = hook.clamped_timeout_ms();
    }

    let mut seen_tools = std::collections::HashSet::new();
    for tool in &manifest.tools {
        ensure!(TOOL_NAME_RE.is_match(&tool.name), "invalid tool name '{}'", tool.name);
        ensure!(seen_tools.insert(tool.name.as_str()), "duplicate tool name '{}'", tool.name);
        ensure!(!tool.description.trim().is_empty(), "tool '{}' description must not be empty", tool.name);
        ensure!(tool.input_schema.is_object(), "tool '{}' inputSchema must be a JSON object", tool.name);
        if let Some(ty) = tool.input_schema.get("type") {
            ensure!(ty == "object", "tool '{}' inputSchema.type must be 'object'", tool.name);
        }
    }

    let entry_rel = validate_rel_path(&manifest.entry, "entry")?;
    let entry_joined = canon_plugin_dir.join(&entry_rel);
    let canon_entry =
        std::fs::canonicalize(&entry_joined).with_context(|| format!("resolving plugin entry '{}'", manifest.entry))?;
    ensure!(canon_entry.starts_with(&canon_plugin_dir), "plugin entry escapes the plugin directory");
    let entry_meta =
        std::fs::metadata(&canon_entry).with_context(|| format!("inspecting plugin entry '{}'", manifest.entry))?;
    ensure!(entry_meta.is_file(), "plugin entry must be a regular file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = entry_meta.permissions().mode();
        ensure!(mode & 0o111 != 0, "plugin entry must be executable");
    }

    let ui = if let Some(ui) = &manifest.ui {
        let dir_rel = validate_rel_path(&ui.dir, "ui.dir")?;
        let canon_dir = std::fs::canonicalize(canon_plugin_dir.join(&dir_rel))
            .with_context(|| format!("resolving ui.dir '{}'", ui.dir))?;
        ensure!(canon_dir.starts_with(&canon_plugin_dir), "ui.dir escapes the plugin directory");
        ensure!(canon_dir.is_dir(), "ui.dir must be a directory");

        let ui_entry_rel = validate_rel_path(&ui.entry, "ui.entry")?;
        let canon_ui_entry = std::fs::canonicalize(canon_dir.join(&ui_entry_rel))
            .with_context(|| format!("resolving ui.entry '{}'", ui.entry))?;
        ensure!(canon_ui_entry.starts_with(&canon_dir), "ui.entry escapes ui.dir");
        ensure!(canon_ui_entry.starts_with(&canon_plugin_dir), "ui.entry escapes the plugin directory");
        ensure!(canon_ui_entry.is_file(), "ui.entry must be a regular file");

        Some(VerifiedUi { canon_dir, entry_rel: posix_rel(&ui_entry_rel), slots: ui.slots.clone() })
    } else {
        None
    };

    // Validate `data/` if it already exists so it cannot be a symlink escaping the plugin directory.
    let data_dir = plugin_dir.join("data");
    if std::fs::symlink_metadata(&data_dir).is_ok() {
        let canon_data = std::fs::canonicalize(&data_dir).map_err(|e| anyhow!("invalid plugin data directory: {e}"))?;
        ensure!(canon_data.starts_with(&canon_plugin_dir), "plugin data directory escapes the plugin directory");
        ensure!(canon_data.is_dir(), "plugin data path must be a directory");
    }

    Ok(VerifiedManifest { manifest, plugin_dir: plugin_dir.to_path_buf(), canon_plugin_dir, canon_entry, ui })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use uuid::Uuid;

    fn temp_plugin_dir(id: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("codync-manifest-{}", Uuid::new_v4())).join(id);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_exec(path: &Path) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mut perms = fs::metadata(path).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(path, perms).unwrap();
        }
    }

    #[test]
    fn valid_manifest_defaults_scopes_and_clamps_timeout() {
        let dir = temp_plugin_dir("demo.plugin-1");
        write_exec(&dir.join("bin/run.sh"));
        fs::create_dir_all(dir.join("ui")).unwrap();
        fs::write(dir.join("ui/index.html"), "<h1>hi</h1>").unwrap();
        fs::write(
            dir.join("plugin.json"),
            r#"{
                "id": "demo.plugin-1",
                "name": "Demo Plugin",
                "version": "1.2.3",
                "apiVersion": "codync/plugin/v1",
                "entry": "bin/run.sh",
                "hooks": [
                    {"event": "before_turn"},
                    {"event": "after_reply", "timeoutMs": 99999}
                ],
                "tools": [{"name": "ping", "description": "Ping the plugin.", "inputSchema": {"type": "object", "properties": {}}}],
                "slots": [{"slot": "sidebar"}],
                "ui": {"dir": "ui", "entry": "index.html", "slots": ["sidebar"]}
            }"#,
        )
        .unwrap();

        let verified = load_and_verify(&dir, Some("demo.plugin-1")).unwrap();
        assert_eq!(verified.manifest.scopes, Vec::<String>::new());
        assert_eq!(verified.manifest.hooks[0].timeout_ms, 1500);
        assert_eq!(verified.manifest.hooks[1].timeout_ms, 3000);
        assert_eq!(verified.manifest.tools.len(), 1);
        assert_eq!(verified.manifest.tools[0].name, "ping");
        assert_eq!(verified.ui.unwrap().entry_rel, "index.html");
        fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    }

    #[test]
    fn rejects_bad_id_semver_and_api_version() {
        let dir = temp_plugin_dir("Bad_ID");
        write_exec(&dir.join("run.sh"));
        fs::write(
            dir.join("plugin.json"),
            r#"{"id":"Bad_ID","name":"Bad","version":"1.0.0","apiVersion":"codync/plugin/v1","entry":"run.sh"}"#,
        )
        .unwrap();
        assert!(load_and_verify(&dir, Some("Bad_ID")).is_err());

        let dir2 = temp_plugin_dir("good-id");
        write_exec(&dir2.join("run.sh"));
        fs::write(
            dir2.join("plugin.json"),
            r#"{"id":"good-id","name":"Bad","version":"not-semver","apiVersion":"codync/plugin/v1","entry":"run.sh"}"#,
        )
        .unwrap();
        assert!(load_and_verify(&dir2, Some("good-id")).is_err());

        fs::write(
            dir2.join("plugin.json"),
            r#"{"id":"good-id","name":"Bad","version":"1.0.0","apiVersion":"v2","entry":"run.sh"}"#,
        )
        .unwrap();
        assert!(load_and_verify(&dir2, Some("good-id")).is_err());

        fs::remove_dir_all(dir.parent().unwrap()).unwrap();
        fs::remove_dir_all(dir2.parent().unwrap()).unwrap();
    }

    #[test]
    fn rejects_path_traversal_and_symlink_escape() {
        let root = std::env::temp_dir().join(format!("codync-escape-{}", Uuid::new_v4()));
        let plugin = root.join("alpha");
        let outside = root.join("outside.sh");
        fs::create_dir_all(&plugin).unwrap();
        write_exec(&outside);
        write_exec(&plugin.join("ok.sh"));

        // Lexical parent traversal in entry.
        fs::write(
            plugin.join("plugin.json"),
            r#"{"id":"alpha","name":"Alpha","version":"0.1.0","apiVersion":"codync/plugin/v1","entry":"../outside.sh"}"#,
        )
        .unwrap();
        assert!(load_and_verify(&plugin, Some("alpha")).is_err());

        // Absolute path in entry.
        fs::write(
            plugin.join("plugin.json"),
            format!(
                r#"{{"id":"alpha","name":"Alpha","version":"0.1.0","apiVersion":"codync/plugin/v1","entry":"{}"}}"#,
                outside.display()
            ),
        )
        .unwrap();
        assert!(load_and_verify(&plugin, Some("alpha")).is_err());

        // Symlink escape on entry.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, plugin.join("link.sh")).unwrap();
            fs::write(
                plugin.join("plugin.json"),
                r#"{"id":"alpha","name":"Alpha","version":"0.1.0","apiVersion":"codync/plugin/v1","entry":"link.sh"}"#,
            )
            .unwrap();
            assert!(load_and_verify(&plugin, Some("alpha")).is_err());
        }

        // Symlink escape on ui.dir.
        #[cfg(unix)]
        {
            let outside_ui = root.join("outside_ui");
            fs::create_dir_all(&outside_ui).unwrap();
            fs::write(outside_ui.join("index.html"), "bad").unwrap();
            std::os::unix::fs::symlink(&outside_ui, plugin.join("ui")).unwrap();
            fs::write(
                plugin.join("plugin.json"),
                r#"{"id":"alpha","name":"Alpha","version":"0.1.0","apiVersion":"codync/plugin/v1","entry":"ok.sh","ui":{"dir":"ui","entry":"index.html"}}"#,
            )
            .unwrap();
            assert!(load_and_verify(&plugin, Some("alpha")).is_err());
        }

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn rejects_invalid_and_duplicate_tool_specs() {
        let dir = temp_plugin_dir("tool-val");
        write_exec(&dir.join("run.sh"));

        for bad_tools in [
            r#"[{"name":"bad tool!","description":"ok","inputSchema":{"type":"object"}}]"#,
            r#"[{"name":"empty_desc","description":"   ","inputSchema":{"type":"object"}}]"#,
            r#"[{"name":"missing_schema","description":"ok"}]"#,
            r#"[{"name":"bad_schema_type","description":"ok","inputSchema":{"type":"string"}}]"#,
            r#"[{"name":"dup","description":"a","inputSchema":{"type":"object"}},{"name":"dup","description":"b","inputSchema":{"type":"object"}}]"#,
        ] {
            fs::write(
                dir.join("plugin.json"),
                format!(
                    r#"{{"id":"tool-val","name":"Tool Val","version":"1.0.0","apiVersion":"codync/plugin/v1","entry":"run.sh","tools":{bad_tools}}}"#
                ),
            )
            .unwrap();
            assert!(load_and_verify(&dir, Some("tool-val")).is_err(), "should reject {bad_tools}");
        }

        fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    }
}
