//! Plugin manifest (`plugin.json`) parsing, schema validation, and path confinement checks.

use anyhow::{Context, Result, anyhow, bail, ensure};
use regex::Regex;
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

pub const API_VERSION: &str = "codync/plugin/v1";
pub const API_VERSION_V1: &str = "codync/plugin/v1";
pub const API_VERSION_V2: &str = "codync/plugin/v2";
pub const SUPPORTED_API_VERSIONS: &[&str] = &[API_VERSION_V1, API_VERSION_V2];
pub const DEFAULT_HOOK_TIMEOUT_MS: u64 = 1500;
pub const MAX_HOOK_TIMEOUT_MS: u64 = 3000;

static PLUGIN_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9._-]{1,62}$").expect("valid plugin id regex"));
static TOOL_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z][a-zA-Z0-9_.-]{0,63}$").expect("valid tool name regex"));
static COMMAND_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9._-]{0,47}$").expect("valid command regex"));
static SETTINGS_KEY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$").expect("valid settings key regex"));
static EXTENSION_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9*][a-z0-9.*+-]{0,15}$").expect("valid extension regex"));

const BANNED_SLOTS: &[&str] = &["nav-rail", "navrail", "root", "shell", "app-root", "application-root", "window-root"];
const KNOWN_SLOTS: &[&str] = &[
    "message-card",
    "chat-right-panel",
    "attachment-viewer",
    "attachment-editor",
    "commands",
    "settings",
    "message-actions",
    "group-details-tab",
    "floating-window",
    "main-nav",
    "sidebar",
    "right-panel",
    "composer",
    "input-dock",
    "fullscreen",
    "pip",
];
const COMMAND_TARGETS: &[&str] = &["chat-right-panel", "floating-window", "fullscreen", "pip", "draft", "rpc"];
const MESSAGE_ACTION_TARGETS: &[&str] = &["chat-right-panel", "floating-window", "fullscreen", "pip", "mcp-ui"];
const SAFE_WHEN_IDENTIFIERS: &[&str] = &[
    "chatKind",
    "messageRole",
    "hasSelection",
    "fileExt",
    "attachment.ext",
    "attachment.mime",
    "botId",
    "platform",
    "message.role",
    "message.hasAttachments",
    "conversation.isGroup",
    "selection.nonEmpty",
];
const SETTINGS_PROPERTY_KEYS: &[&str] =
    &["type", "title", "description", "default", "enum", "minimum", "maximum", "minLength", "maxLength", "format"];
const SETTINGS_SCHEMA_KEYS: &[&str] =
    &["type", "title", "description", "properties", "required", "additionalProperties"];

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
    /// MCP tool metadata. `_meta.ui.resourceUri` points at an MCP App (`ui://…`) resource.
    #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
}

/// One declarative `/` command contributed by a v2 plugin.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginCommandSpec {
    #[serde(alias = "name")]
    pub command: String,
    #[serde(default)]
    pub title: String,
    #[serde(default, alias = "description", skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, alias = "panel", alias = "slot", skip_serializing_if = "Option::is_none")]
    pub slot_target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
}

/// One attachment editor/viewer a v2 plugin claims (by extension or MIME type).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginAttachmentEditorSpec {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<String>,
    #[serde(default)]
    pub extensions: Vec<String>,
    #[serde(default)]
    pub mime_types: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<i64>,
    #[serde(default)]
    pub modes: Vec<String>,
}

/// One action a v2 plugin adds to a message's context menu.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginMessageActionSpec {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_slot: Option<String>,
}

/// The thin declarative shell contributions of a `codync/plugin/v2` manifest.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginContributesSpec {
    #[serde(default)]
    pub commands: Vec<PluginCommandSpec>,
    /// JSON Schema subset for host-rendered native settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<Value>,
    #[serde(default)]
    pub attachment_editors: Vec<PluginAttachmentEditorSpec>,
    #[serde(default)]
    pub message_actions: Vec<PluginMessageActionSpec>,
    /// Reserved v2 extension point; validated but not rendered in this slice.
    #[serde(default)]
    pub group_details_tabs: Vec<Value>,
    /// Reserved v2 extension point; validated but not rendered in this slice.
    #[serde(default)]
    pub floating_windows: Vec<Value>,
    #[serde(default)]
    pub slots: Vec<Value>,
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
    #[serde(default)]
    pub activation_events: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contributes: Option<PluginContributesSpec>,
    /// Optional skill directories bundled with a v2 plugin (a `SKILL.md` in each folder).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    /// Optional MCP servers bundled with a v2 plugin, registered as sign-in-required placeholders.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_servers: Option<Value>,
    /// Connector ids/slugs referenced by a portable `.app.json`; no credentials are carried.
    #[serde(skip)]
    pub app_connector_refs: Vec<String>,
    /// Filled in by validation: canonical, confinement-checked skill directories.
    #[serde(skip)]
    pub bundle_skill_dirs: Vec<PathBuf>,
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
    pub plugin_format: super::compat::PluginFormat,
    pub included_skills: Vec<String>,
    pub included_connectors: Vec<String>,
    pub mcp_servers: Vec<String>,
}

impl VerifiedManifest {
    pub fn is_v2(&self) -> bool {
        self.manifest.api_version == API_VERSION_V2
    }

    /// A v2 plugin without resident hooks or `onStartup` is indexed at boot and spawned on first use.
    pub fn is_lazy(&self) -> bool {
        self.is_v2()
            && self.manifest.hooks.is_empty()
            && !self
                .manifest
                .activation_events
                .iter()
                .any(|event| event == "onStartup" || event.starts_with("onStartup:"))
    }

    #[cfg(test)]
    pub fn declares_attachment_editor(&self) -> bool {
        self.manifest.contributes.as_ref().is_some_and(|contributes| !contributes.attachment_editors.is_empty())
            || self.manifest.slots.iter().any(|slot| slot_name(slot) == Some("attachment-viewer"))
            || self.manifest.ui.as_ref().is_some_and(|ui| ui.slots.iter().any(|slot| slot == "attachment-viewer"))
    }
}

pub fn slot_name(value: &Value) -> Option<&str> {
    value.as_str().or_else(|| value.get("slot").and_then(Value::as_str))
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

/// Validates a `ui://<pluginId>/<path>` MCP App resource URI without touching the filesystem.
pub fn validate_ui_uri(uri: &str) -> Result<()> {
    validate_ui_uri_with_owner(uri, validate_plugin_id)
}

/// Validates a third-party `ui://<owner>/<path>` MCP App resource URI without touching the filesystem.
pub fn validate_third_party_ui_uri(uri: &str) -> Result<()> {
    validate_ui_uri_with_owner(uri, validate_ui_uri_owner)
}

fn validate_ui_uri_with_owner(uri: &str, check_owner: fn(&str) -> Result<()>) -> Result<()> {
    let rest = uri.strip_prefix("ui://").ok_or_else(|| anyhow!("UI resource URI must start with `ui://`"))?;
    ensure!(!rest.contains('\0'), "UI resource URI contains a NUL byte");
    ensure!(!rest.contains('\\'), "UI resource URI must use '/' separators");
    ensure!(!rest.contains('?') && !rest.contains('#'), "UI resource URI must not carry a query or fragment");
    let (owner, path) = rest.split_once('/').ok_or_else(|| anyhow!("UI resource URI needs `<owner>/<path>`"))?;
    check_owner(owner)?;
    ensure!(!path.is_empty(), "UI resource URI path must not be empty");
    validate_rel_path(path, "UI resource URI path")?;
    Ok(())
}

fn validate_ui_uri_owner(owner: &str) -> Result<()> {
    ensure!(!owner.is_empty() && owner.len() <= 128, "invalid UI resource owner");
    ensure!(
        owner.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.')),
        "invalid UI resource owner"
    );
    ensure!(!owner.contains(".."), "invalid UI resource owner");
    Ok(())
}

const MAX_WHEN_LENGTH: usize = 512;
const MAX_WHEN_DEPTH: usize = 32;

fn validate_safe_when(when: &str) -> Result<()> {
    let trimmed = when.trim();
    ensure!(!trimmed.is_empty(), "`when` predicate must not be empty");
    ensure!(trimmed.len() <= MAX_WHEN_LENGTH, "`when` predicate exceeds {MAX_WHEN_LENGTH} byte limit");
    let bytes = trimmed.as_bytes();
    let mut i = 0;
    let mut expect_operand = true;
    let mut paren_depth = 0usize;
    let mut unary_depth = 0usize;
    while i < bytes.len() {
        let ch = bytes[i] as char;
        if ch.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if ch == '(' {
            ensure!(expect_operand, "unexpected `(` in `when` predicate `{when}`");
            paren_depth += 1;
            ensure!(
                paren_depth + unary_depth <= MAX_WHEN_DEPTH,
                "`when` predicate exceeds {MAX_WHEN_DEPTH} nesting limit"
            );
            i += 1;
            continue;
        }
        if ch == ')' {
            ensure!(!expect_operand && paren_depth > 0, "unbalanced `)` in `when` predicate `{when}`");
            paren_depth -= 1;
            unary_depth = 0;
            i += 1;
            continue;
        }
        if ch == '!' && bytes.get(i + 1) != Some(&b'=') {
            ensure!(expect_operand, "unexpected `!` in `when` predicate `{when}`");
            unary_depth += 1;
            ensure!(
                paren_depth + unary_depth <= MAX_WHEN_DEPTH,
                "`when` predicate exceeds {MAX_WHEN_DEPTH} nesting limit"
            );
            i += 1;
            continue;
        }
        if (ch == '=' && bytes.get(i + 1) == Some(&b'='))
            || (ch == '!' && bytes.get(i + 1) == Some(&b'='))
            || (ch == '&' && bytes.get(i + 1) == Some(&b'&'))
            || (ch == '|' && bytes.get(i + 1) == Some(&b'|'))
        {
            ensure!(!expect_operand, "unexpected operator in `when` predicate `{when}`");
            expect_operand = true;
            i += 2;
            continue;
        }
        ensure!(expect_operand, "missing operator in `when` predicate `{when}`");
        if ch == '\'' || ch == '"' {
            let quote = bytes[i];
            i += 1;
            while i < bytes.len() && bytes[i] != quote {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                } else {
                    i += 1;
                }
            }
            ensure!(i < bytes.len() && bytes[i] == quote, "unterminated string in `when` predicate `{when}`");
            i += 1;
            unary_depth = 0;
            expect_operand = false;
            continue;
        }
        if ch.is_ascii_digit() {
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            unary_depth = 0;
            expect_operand = false;
            continue;
        }
        if ch.is_ascii_alphabetic() || ch == '_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'.') {
                i += 1;
            }
            let ident = &trimmed[start..i];
            ensure!(
                ident == "true" || ident == "false" || SAFE_WHEN_IDENTIFIERS.contains(&ident),
                "unsupported `when` identifier `{ident}` in `{when}`"
            );
            unary_depth = 0;
            expect_operand = false;
            continue;
        }
        bail!("unsupported character in `when` predicate `{when}`");
    }
    ensure!(!expect_operand && paren_depth == 0, "incomplete `when` predicate `{when}`");
    Ok(())
}

fn validate_slots(slots: &[Value], strict: bool) -> Result<()> {
    for slot in slots {
        let name = slot_name(slot).ok_or_else(|| anyhow!("slot declaration must name a slot"))?;
        ensure!(!name.trim().is_empty(), "slot name must not be empty");
        if strict {
            // v2 hard-bans shell takeovers and only accepts the declared v2 slot vocabulary.
            ensure!(!BANNED_SLOTS.contains(&name), "slot `{name}` is not allowed");
            ensure!(KNOWN_SLOTS.contains(&name), "unknown v2 slot `{name}`");
        }
        if let Some(object) = slot.as_object() {
            if let Some(title) = object.get("title").and_then(Value::as_str) {
                ensure!(!title.trim().is_empty(), "slot `{name}` title must not be empty");
            }
            if strict {
                if let Some(entry) = object.get("entry").and_then(Value::as_str) {
                    validate_rel_path(entry, "slot.entry")?;
                }
                if let Some(uri) = object.get("uri").or_else(|| object.get("resourceUri")).and_then(Value::as_str) {
                    validate_ui_uri(uri)?;
                }
                if let Some(when) = object.get("when").and_then(Value::as_str) {
                    validate_safe_when(when)?;
                }
            }
        }
    }
    Ok(())
}

fn validate_ui_slots(slots: &[String], strict: bool) -> Result<()> {
    for name in slots {
        ensure!(!name.trim().is_empty(), "ui slot name must not be empty");
        if strict {
            ensure!(!BANNED_SLOTS.contains(&name.as_str()), "slot `{name}` is not allowed");
            ensure!(KNOWN_SLOTS.contains(&name.as_str()), "unknown v2 slot `{name}`");
        }
    }
    Ok(())
}

fn settings_value_matches_type(ty: &str, value: &Value) -> bool {
    match ty {
        "boolean" => value.is_boolean(),
        "string" => value.is_string(),
        "number" => value.is_number(),
        "integer" => {
            value.as_i64().is_some() || value.as_u64().is_some() || value.as_f64().is_some_and(|v| v.fract() == 0.0)
        }
        _ => false,
    }
}

fn validate_settings_constraints(name: &str, property: &serde_json::Map<String, Value>, value: &Value) -> Result<()> {
    if let Some(values) = property.get("enum") {
        let values = values.as_array().ok_or_else(|| anyhow!("setting `{name}` enum must be an array"))?;
        ensure!(values.contains(value), "setting `{name}` is not one of the declared enum values");
    }
    if let Some(number) = value.as_f64() {
        if let Some(minimum) = property.get("minimum").and_then(Value::as_f64) {
            ensure!(number >= minimum, "setting `{name}` must be at least {minimum}");
        }
        if let Some(maximum) = property.get("maximum").and_then(Value::as_f64) {
            ensure!(number <= maximum, "setting `{name}` must be at most {maximum}");
        }
    }
    if let Some(text) = value.as_str() {
        let length = u64::try_from(text.chars().count()).unwrap_or(u64::MAX);
        if let Some(minimum) = property.get("minLength").and_then(Value::as_u64) {
            ensure!(length >= minimum, "setting `{name}` must be at least {minimum} characters");
        }
        if let Some(maximum) = property.get("maxLength").and_then(Value::as_u64) {
            ensure!(length <= maximum, "setting `{name}` must be at most {maximum} characters");
        }
    }
    Ok(())
}

fn validate_settings_property(name: &str, property: &Value) -> Result<()> {
    let object = property.as_object().ok_or_else(|| anyhow!("setting `{name}` schema must be an object"))?;
    for key in object.keys() {
        ensure!(
            SETTINGS_PROPERTY_KEYS.contains(&key.as_str()),
            "setting `{name}` uses unsupported schema field `{key}`"
        );
    }
    let ty = object.get("type").and_then(Value::as_str).ok_or_else(|| anyhow!("setting `{name}` needs a `type`"))?;
    ensure!(matches!(ty, "boolean" | "string" | "number" | "integer"), "setting `{name}` has unsupported type `{ty}`");
    for key in ["title", "description", "format"] {
        if let Some(value) = object.get(key) {
            ensure!(value.is_string(), "setting `{name}`.{key} must be a string");
        }
    }
    if let Some(default) = object.get("default") {
        ensure!(settings_value_matches_type(ty, default), "setting `{name}` default does not match type `{ty}`");
        validate_settings_constraints(name, object, default)?;
    }
    if let Some(values) = object.get("enum") {
        let values = values.as_array().ok_or_else(|| anyhow!("setting `{name}` enum must be an array"))?;
        ensure!(!values.is_empty(), "setting `{name}` enum must not be empty");
        let mut seen = std::collections::HashSet::new();
        for value in values {
            ensure!(settings_value_matches_type(ty, value), "setting `{name}` enum value does not match type `{ty}`");
            ensure!(seen.insert(value), "setting `{name}` enum values must be unique");
        }
    }
    if let Some(minimum) = object.get("minimum") {
        ensure!(minimum.is_number(), "setting `{name}` minimum must be a number");
    }
    if let Some(maximum) = object.get("maximum") {
        ensure!(maximum.is_number(), "setting `{name}` maximum must be a number");
    }
    if let (Some(min), Some(max)) = (object.get("minimum"), object.get("maximum")) {
        ensure!(
            min.as_f64().zip(max.as_f64()).is_some_and(|(min, max)| min <= max),
            "setting `{name}` minimum must not exceed maximum"
        );
    }
    for key in ["minLength", "maxLength"] {
        if let Some(value) = object.get(key) {
            ensure!(value.as_u64().is_some(), "setting `{name}`.{key} must be a non-negative integer");
        }
    }
    if let (Some(min), Some(max)) = (object.get("minLength"), object.get("maxLength")) {
        ensure!(
            min.as_u64().zip(max.as_u64()).is_some_and(|(min, max)| min <= max),
            "setting `{name}` minLength must not exceed maxLength"
        );
    }
    Ok(())
}

/// Validates the supported JSON Schema subset used by `contributes.settings`.
pub fn validate_settings_schema(schema: &Value) -> Result<()> {
    let object = schema.as_object().ok_or_else(|| anyhow!("settings schema must be a JSON object"))?;
    for key in object.keys() {
        ensure!(SETTINGS_SCHEMA_KEYS.contains(&key.as_str()), "settings schema uses unsupported field `{key}`");
    }
    if let Some(ty) = object.get("type") {
        ensure!(ty == "object", "settings schema type must be 'object'");
    }
    if let Some(additional) = object.get("additionalProperties") {
        ensure!(additional == &Value::Bool(false), "settings schema additionalProperties must be false");
    }
    let empty = serde_json::Map::new();
    let properties = object
        .get("properties")
        .map(|properties| properties.as_object().ok_or_else(|| anyhow!("settings schema properties must be an object")))
        .transpose()?
        .unwrap_or(&empty);
    for (name, property) in properties {
        ensure!(SETTINGS_KEY_RE.is_match(name), "invalid settings property name `{name}`");
        validate_settings_property(name, property)?;
    }
    if let Some(required) = object.get("required") {
        let required = required.as_array().ok_or_else(|| anyhow!("settings schema required must be an array"))?;
        let mut seen = std::collections::HashSet::new();
        for name in required {
            let name = name.as_str().ok_or_else(|| anyhow!("settings schema required entries must be strings"))?;
            ensure!(properties.contains_key(name), "required setting `{name}` is not declared");
            ensure!(seen.insert(name), "settings schema required entries must be unique");
        }
    }
    Ok(())
}

/// Validates one settings object against the declared `contributes.settings` schema.
pub fn validate_settings_value(schema: &Value, value: &Value) -> Result<()> {
    validate_settings_schema(schema)?;
    let object = value.as_object().ok_or_else(|| anyhow!("settings value must be a JSON object"))?;
    let empty = serde_json::Map::new();
    let properties = schema.get("properties").and_then(Value::as_object).unwrap_or(&empty);
    if let Some(required) = schema.get("required").and_then(Value::as_array) {
        for name in required.iter().filter_map(Value::as_str) {
            ensure!(object.contains_key(name), "required setting `{name}` is missing");
        }
    }
    for (name, value) in object {
        let property =
            properties.get(name).and_then(Value::as_object).ok_or_else(|| anyhow!("unknown setting `{name}`"))?;
        let ty = property.get("type").and_then(Value::as_str).unwrap_or_default();
        ensure!(settings_value_matches_type(ty, value), "setting `{name}` must be a `{ty}`");
        validate_settings_constraints(name, property, value)?;
    }
    Ok(())
}

fn validate_activation_events(events: &[String]) -> Result<()> {
    for event in events {
        let event = event.trim();
        if event == "onStartup" {
            continue;
        }
        if let Some(command) = event.strip_prefix("onCommand:") {
            ensure!(COMMAND_RE.is_match(command), "invalid `onCommand` activation event `{event}`");
        } else if let Some(glob) = event.strip_prefix("onAttachment:") {
            ensure!(!glob.is_empty(), "`onAttachment` activation event needs a glob");
            ensure!(
                !glob.contains(['\0', '\\']) && !glob.contains(".."),
                "invalid `onAttachment` activation glob `{glob}`"
            );
        } else if let Some(uri) = event.strip_prefix("onToolUi:") {
            validate_ui_uri(uri)?;
        } else if let Some(slot) = event.strip_prefix("onSlot:") {
            ensure!(!BANNED_SLOTS.contains(&slot), "`onSlot` activation names a disallowed slot `{slot}`");
            ensure!(KNOWN_SLOTS.contains(&slot), "`onSlot` activation names an unknown slot `{slot}`");
        } else if let Some(action) = event.strip_prefix("onMessageAction:") {
            ensure!(COMMAND_RE.is_match(action), "invalid `onMessageAction` activation event `{event}`");
        } else {
            bail!("unsupported activation event `{event}`");
        }
    }
    Ok(())
}

fn validate_tool_meta(name: &str, meta: Option<&Value>) -> Result<()> {
    let Some(meta) = meta else { return Ok(()) };
    ensure!(meta.is_object(), "tool `{name}` _meta must be a JSON object");
    let Some(ui) = meta.get("ui") else { return Ok(()) };
    ensure!(ui.is_object(), "tool `{name}` _meta.ui must be a JSON object");
    if let Some(uri) = ui.get("resourceUri").and_then(Value::as_str) {
        validate_ui_uri(uri)?;
    }
    Ok(())
}

fn validate_protocol_extensions(manifest: &mut PluginManifest) -> Result<()> {
    if manifest.api_version != API_VERSION_V2 {
        // v1 manifests keep their original behavior: unknown activation events and slots are ignored.
        ensure!(
            manifest.contributes.is_none()
                && manifest.activation_events.is_empty()
                && manifest.skills.is_empty()
                && manifest.mcp_servers.is_none(),
            "v2-only fields require apiVersion `{API_VERSION_V2}`"
        );
        validate_slots(&manifest.slots, false)?;
        if let Some(ui) = &manifest.ui {
            validate_ui_slots(&ui.slots, false)?;
        }
        return Ok(());
    }
    validate_activation_events(&manifest.activation_events)?;
    validate_slots(&manifest.slots, manifest.api_version == API_VERSION_V2)?;
    if let Some(ui) = &manifest.ui {
        validate_ui_slots(&ui.slots, manifest.api_version == API_VERSION_V2)?;
    }

    for tool in &manifest.tools {
        if let Some(uri) = tool.meta.as_ref().and_then(|meta| meta["ui"]["resourceUri"].as_str()) {
            let declared = uri.strip_prefix("ui://").and_then(|rest| rest.split_once('/')).map(|(id, _)| id);
            ensure!(
                declared == Some(manifest.id.as_str()),
                "tool UI resource `{uri}` must belong to plugin `{}`",
                manifest.id
            );
        }
    }

    let Some(contributes) = &mut manifest.contributes else { return Ok(()) };
    validate_slots(&contributes.slots, true)?;
    let mut seen_group_tabs = std::collections::HashSet::new();
    for tab in &mut contributes.group_details_tabs {
        if let Some(object) = tab.as_object_mut() {
            object.entry("slot".to_owned()).or_insert_with(|| Value::String("group-details-tab".to_owned()));
            if let Some(slot_val) = object.get("slot").and_then(Value::as_str) {
                ensure!(
                    slot_val == "group-details-tab",
                    "groupDetailsTabs item must target `group-details-tab`, got `{slot_val}`"
                );
            }
            if let Some(id) = object.get("id").and_then(Value::as_str) {
                ensure!(COMMAND_RE.is_match(id), "invalid groupDetailsTab id `{id}`");
                ensure!(seen_group_tabs.insert(id.to_owned()), "duplicate groupDetailsTab id `{id}`");
            }
            if let Some(title) = object.get("title").and_then(Value::as_str) {
                ensure!(!title.trim().is_empty(), "groupDetailsTab title must not be empty");
            }
        }
        validate_slots(std::slice::from_ref(tab), true)?;
    }
    for slot in &contributes.floating_windows {
        validate_slots(std::slice::from_ref(slot), true)?;
    }

    let mut seen_commands = std::collections::HashSet::new();
    for command in &mut contributes.commands {
        if command.title.is_empty() {
            command.title = command.command.clone();
        }
        ensure!(COMMAND_RE.is_match(&command.command), "invalid command name `{}`", command.command);
        ensure!(!command.title.trim().is_empty(), "command `{}` title must not be empty", command.command);
        ensure!(seen_commands.insert(command.command.as_str()), "duplicate command `{}`", command.command);
        if let Some(target) = &command.slot_target {
            ensure!(COMMAND_TARGETS.contains(&target.as_str()), "invalid command slotTarget `{target}`");
        }
        if let Some(when) = &command.when {
            validate_safe_when(when)?;
        }
    }

    if let Some(schema) = &contributes.settings {
        validate_settings_schema(schema)?;
    }

    let mut seen_editors = std::collections::HashSet::new();
    for editor in &contributes.attachment_editors {
        ensure!(COMMAND_RE.is_match(&editor.id), "invalid attachment editor id `{}`", editor.id);
        ensure!(seen_editors.insert(editor.id.as_str()), "duplicate attachment editor `{}`", editor.id);
        ensure!(!editor.title.trim().is_empty(), "attachment editor `{}` title must not be empty", editor.id);
        ensure!(
            !editor.extensions.is_empty() || !editor.mime_types.is_empty(),
            "attachment editor `{}` needs extensions or mimeTypes",
            editor.id
        );
        for extension in &editor.extensions {
            ensure!(EXTENSION_RE.is_match(extension), "invalid attachment extension `{extension}`");
        }
        for mime in &editor.mime_types {
            let mut parts = mime.split('/');
            ensure!(
                parts.next().is_some_and(|p| !p.is_empty())
                    && parts.next().is_some_and(|p| !p.is_empty())
                    && parts.next().is_none(),
                "invalid attachment MIME type `{mime}`"
            );
        }
        for mode in &editor.modes {
            ensure!(matches!(mode.as_str(), "uploads" | "shared-files"), "invalid attachment editor mode `{mode}`");
        }
        if let Some(entry) = &editor.entry {
            validate_rel_path(entry, "attachmentEditor.entry")?;
        }
    }

    let mut seen_actions = std::collections::HashSet::new();
    for action in &contributes.message_actions {
        ensure!(COMMAND_RE.is_match(&action.id), "invalid message action id `{}`", action.id);
        ensure!(seen_actions.insert(action.id.as_str()), "duplicate message action `{}`", action.id);
        ensure!(!action.title.trim().is_empty(), "message action `{}` title must not be empty", action.id);
        if let Some(target) = &action.target_slot {
            ensure!(MESSAGE_ACTION_TARGETS.contains(&target.as_str()), "invalid targetSlot `{target}`");
        }
        if let Some(when) = &action.when {
            validate_safe_when(when)?;
        }
    }

    let declares_viewer =
        contributes.attachment_editors.iter().any(|editor| editor.modes.iter().any(|mode| mode == "shared-files"))
            || manifest.slots.iter().any(|slot| slot_name(slot) == Some("attachment-viewer"))
            || manifest.ui.as_ref().is_some_and(|ui| ui.slots.iter().any(|slot| slot == "attachment-viewer"));
    if declares_viewer {
        ensure!(
            manifest.scopes.iter().any(|scope| scope == "chat:attachments:read"),
            "attachment viewers/editors require the `chat:attachments:read` scope"
        );
    }
    Ok(())
}

/// Validates `plugin.json` metadata, tools, hooks, and v2 protocol extensions without disk writes.
pub(crate) fn validate_manifest_fields(manifest: &mut PluginManifest, expected_id: Option<&str>) -> Result<()> {
    validate_plugin_id(&manifest.id)?;
    for scope in &manifest.scopes {
        ensure!(!scope.trim().is_empty(), "plugin scope must not be empty");
    }
    if let Some(expected) = expected_id {
        ensure!(manifest.id == expected, "manifest id '{}' does not match directory '{expected}'", manifest.id);
    }
    ensure!(!manifest.name.trim().is_empty(), "plugin name must not be empty");
    Version::parse(&manifest.version).with_context(|| format!("invalid semver version '{}'", manifest.version))?;
    ensure!(
        SUPPORTED_API_VERSIONS.contains(&manifest.api_version.as_str()),
        "unsupported apiVersion '{}' (expected one of {})",
        manifest.api_version,
        SUPPORTED_API_VERSIONS.join(", ")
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
        validate_tool_meta(&tool.name, tool.meta.as_ref())?;
    }
    validate_protocol_extensions(manifest)?;
    Ok(())
}

/// Loads, parses, and security-verifies a plugin manifest (Codex, Claude Code or Codync layout).
pub fn load_and_verify(plugin_dir: &Path, expected_id: Option<&str>) -> Result<VerifiedManifest> {
    let canon_plugin_dir = std::fs::canonicalize(plugin_dir)
        .with_context(|| format!("canonicalizing plugin directory {}", plugin_dir.display()))?;
    ensure!(canon_plugin_dir.is_dir(), "plugin path is not a directory");

    let (mut manifest, plugin_format) = super::compat::locate_and_normalize(&canon_plugin_dir, expected_id)?;

    validate_manifest_fields(&mut manifest, expected_id)?;
    super::compat::apply_compatible_mcp(&mut manifest, &canon_plugin_dir)?;
    manifest.app_connector_refs = super::compat::app_connector_refs(&canon_plugin_dir)?;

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

    super::bundle::validate_bundle(&mut manifest, Some(&canon_plugin_dir))?;
    let _marketplace = super::compat::read_marketplace_index(&canon_plugin_dir)?;

    let included_skills = super::bundle::collect_skill_ids(&manifest.bundle_skill_dirs);
    let mcp_servers = super::bundle::mcp_server_names(&manifest);
    let mut included_connectors = super::bundle::mcp_connector_ids(&manifest);
    for connector in &manifest.app_connector_refs {
        if !included_connectors.iter().any(|existing| existing == connector) {
            included_connectors.push(connector.clone());
        }
    }

    Ok(VerifiedManifest {
        manifest,
        plugin_dir: plugin_dir.to_path_buf(),
        canon_plugin_dir,
        canon_entry,
        ui,
        plugin_format,
        included_skills,
        included_connectors,
        mcp_servers,
    })
}

/// Pre-validates a `.staging-*` directory before atomic activation: verifies `plugin.json`
/// without constraining the folder name and rejects any symlinks or escaping paths inside.
pub(crate) fn validate_staging_dir(staging_dir: &Path) -> Result<VerifiedManifest> {
    let root_meta = std::fs::symlink_metadata(staging_dir)
        .with_context(|| format!("inspecting staging directory {}", staging_dir.display()))?;
    ensure!(!root_meta.file_type().is_symlink(), "staging plugin directory must not be a symlink");
    ensure!(root_meta.is_dir(), "staging plugin path must be a directory");

    let verified = load_and_verify(staging_dir, None)?;
    verify_no_symlinks_under(staging_dir, &verified.canon_plugin_dir, 0)?;
    Ok(verified)
}

fn verify_no_symlinks_under(dir: &Path, canon_root: &Path, depth: usize) -> Result<()> {
    ensure!(depth <= 32, "plugin directory nesting exceeds limit");
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = std::fs::symlink_metadata(&path)?;
        ensure!(!meta.file_type().is_symlink(), "plugin package must not contain symlinks");
        let canon = std::fs::canonicalize(&path)?;
        ensure!(canon.starts_with(canon_root), "plugin package path escapes root");
        if meta.is_dir() {
            verify_no_symlinks_under(&path, canon_root, depth + 1)?;
        } else {
            ensure!(meta.is_file(), "plugin package contains unsupported file type");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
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

    fn v2_plugin(dir: &Path, extra: &str) {
        write_exec(&dir.join("run.sh"));
        fs::create_dir_all(dir.join("ui")).unwrap();
        fs::write(dir.join("ui/index.html"), "<h1>v2</h1>").unwrap();
        fs::write(
            dir.join("plugin.json"),
            format!(
                r#"{{
                    "id": "v2.demo",
                    "name": "V2 Demo",
                    "version": "1.0.0",
                    "apiVersion": "codync/plugin/v2",
                    "entry": "run.sh",
                    "ui": {{"dir": "ui", "entry": "index.html", "slots": ["chat-right-panel"]}},
                    "tools": [{{"name": "render", "description": "Render a chart.", "inputSchema": {{"type": "object"}}, "_meta": {{"ui": {{"resourceUri": "ui://v2.demo/chart.html"}}}}}}],
                    {extra}
                }}"#
            ),
        )
        .unwrap();
    }

    #[test]
    fn v2_command_supports_name_description_panel_and_static_when() {
        let dir = temp_plugin_dir("v2.cmd");
        write_exec(&dir.join("run.sh"));
        fs::create_dir_all(dir.join("ui")).unwrap();
        fs::write(dir.join("ui/index.html"), "<h1>v2</h1>").unwrap();
        fs::write(
            dir.join("plugin.json"),
            r#"{
                "id": "v2.cmd",
                "name": "Cmd",
                "version": "1.0.0",
                "apiVersion": "codync/plugin/v2",
                "entry": "run.sh",
                "ui": {"dir": "ui", "entry": "index.html", "slots": ["chat-right-panel"]},
                "contributes": {
                    "commands": [
                        {
                            "name": "summarize",
                            "description": "Summarize thread",
                            "panel": "chat-right-panel",
                            "when": "chatKind != 'group' && messageRole == 'agent'"
                        }
                    ]
                }
            }"#,
        )
        .unwrap();
        let verified = load_and_verify(&dir, Some("v2.cmd")).unwrap();
        let cmd = &verified.manifest.contributes.as_ref().unwrap().commands[0];
        assert_eq!(cmd.command, "summarize");
        assert_eq!(cmd.title, "summarize");
        assert_eq!(cmd.detail.as_deref(), Some("Summarize thread"));
        assert_eq!(cmd.slot_target.as_deref(), Some("chat-right-panel"));
        let too_long = format!("botId == '{}'", "a".repeat(MAX_WHEN_LENGTH));
        assert!(validate_safe_when(&too_long).is_err());
        let too_deep =
            format!("{}chatKind == 'single'{}", "(".repeat(MAX_WHEN_DEPTH + 1), ")".repeat(MAX_WHEN_DEPTH + 1));
        assert!(validate_safe_when(&too_deep).is_err());
        let ok_nested = format!("{}chatKind == 'single'{}", "(".repeat(MAX_WHEN_DEPTH), ")".repeat(MAX_WHEN_DEPTH));
        assert!(validate_safe_when(&ok_nested).is_ok());
        fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    }

    #[test]
    fn v2_manifest_validates_and_is_lazy_without_startup_hooks() {
        let dir = temp_plugin_dir("v2.demo");
        v2_plugin(
            &dir,
            r#"
                "activationEvents": ["onCommand:v2.demo.open", "onToolUi:ui://v2.demo/chart.html"],
                "contributes": {
                    "commands": [{"command": "v2.demo.open", "title": "Open", "slotTarget": "chat-right-panel"}],
                    "settings": {"type": "object", "properties": {"limit": {"type": "integer", "default": 5, "minimum": 1, "maximum": 10}}, "required": ["limit"], "additionalProperties": false},
                    "messageActions": [{"id": "v2.demo.pin", "title": "Pin", "when": "message.hasAttachments", "targetSlot": "mcp-ui"}],
                    "groupDetailsTabs": [{"slot": "group-details-tab", "title": "V2"}],
                    "floatingWindows": [{"slot": "floating-window", "title": "V2"}],
                    "slots": [{"slot": "message-card"}, {"slot": "settings"}]
                }
            "#,
        );
        let verified = load_and_verify(&dir, Some("v2.demo")).unwrap();
        assert!(verified.is_v2());
        assert!(verified.is_lazy());
        assert_eq!(verified.manifest.activation_events.len(), 2);
        assert_eq!(verified.manifest.tools[0].meta.as_ref().unwrap()["ui"]["resourceUri"], "ui://v2.demo/chart.html");
        let schema = verified.manifest.contributes.as_ref().unwrap().settings.as_ref().unwrap();
        assert!(validate_settings_value(schema, &json!({"limit": 7})).is_ok());
        assert!(validate_settings_value(schema, &json!({"limit": 11})).is_err());
        assert!(validate_settings_value(schema, &json!({"limit": "many"})).is_err());
        fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    }

    #[test]
    fn v2_attachment_viewer_requires_attachment_scope() {
        let dir = temp_plugin_dir("v2.demo");
        v2_plugin(
            &dir,
            r#""contributes": {"attachmentEditors": [{"id": "v2.demo.csv", "title": "CSV", "extensions": ["csv"], "modes": ["uploads", "shared-files"]}]}"#,
        );
        let err = load_and_verify(&dir, Some("v2.demo")).unwrap_err();
        assert!(err.to_string().contains("chat:attachments:read"), "{err:#}");

        let raw = fs::read_to_string(dir.join("plugin.json")).unwrap();
        fs::write(
            dir.join("plugin.json"),
            raw.replace("\"entry\": \"run.sh\",", "\"entry\": \"run.sh\", \"scopes\": [\"chat:attachments:read\"],"),
        )
        .unwrap();
        let verified = load_and_verify(&dir, Some("v2.demo")).unwrap();
        assert!(verified.declares_attachment_editor());
        fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    }

    #[test]
    fn v2_rejects_banned_slots_and_invalid_ui_uris() {
        let dir = temp_plugin_dir("v2.demo");
        v2_plugin(&dir, r#""contributes": {"slots": [{"slot": "nav-rail"}]}"#);
        assert!(load_and_verify(&dir, Some("v2.demo")).is_err());

        v2_plugin(&dir, r#""contributes": {"slots": [{"slot": "root"}]}"#);
        assert!(load_and_verify(&dir, Some("v2.demo")).is_err());

        v2_plugin(&dir, r#""activationEvents": ["onToolUi:ui://v2.demo/../../secret.html"]"#);
        assert!(load_and_verify(&dir, Some("v2.demo")).is_err());

        v2_plugin(&dir, r#""contributes": {"messageActions": [{"id": "x", "title": "X", "when": "eval('bad')"}]}"#);
        assert!(load_and_verify(&dir, Some("v2.demo")).is_err());
        fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    }

    #[test]
    fn v2_rejects_invalid_settings_schema() {
        let dir = temp_plugin_dir("v2.demo");
        for schema in [
            r#"{"type": "array"}"#,
            r#"{"type": "object", "properties": {"x": {"type": "object"}}}"#,
            r#"{"type": "object", "properties": {"x": {"type": "integer", "minimum": 9, "maximum": 2}}}"#,
            r#"{"type": "object", "properties": {"x": {"type": "string", "default": 7}}}"#,
            r#"{"type": "object", "properties": {"x": {"type": "string"}}, "required": ["missing"]}"#,
        ] {
            v2_plugin(&dir, &format!("\"contributes\": {{\"settings\": {schema}}}"));
            assert!(load_and_verify(&dir, Some("v2.demo")).is_err(), "should reject {schema}");
        }
        fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    }

    #[test]
    fn v2_with_startup_hook_is_not_lazy() {
        let dir = temp_plugin_dir("v2.demo");
        write_exec(&dir.join("run.sh"));
        fs::write(
            dir.join("plugin.json"),
            r#"{"id":"v2.demo","name":"V2","version":"1.0.0","apiVersion":"codync/plugin/v2","entry":"run.sh","hooks":[{"event":"before_turn"}]}"#,
        )
        .unwrap();
        let verified = load_and_verify(&dir, Some("v2.demo")).unwrap();
        assert!(!verified.is_lazy());
        fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    }

    #[test]
    fn v1_legacy_slots_still_load_while_v2_bans_shell_takeover() {
        let dir = temp_plugin_dir("legacy.v1");
        write_exec(&dir.join("run.sh"));
        fs::write(
            dir.join("plugin.json"),
            r#"{"id":"legacy.v1","name":"Legacy","version":"1.0.0","apiVersion":"codync/plugin/v1","entry":"run.sh","slots":[{"slot":"nav-rail","title":"Legacy nav"},{"slot":"root","entry":"ui/index.html"}],"ui":{"dir":"ui","entry":"index.html","slots":["nav-rail","legacy-panel"]}}"#,
        )
        .unwrap();
        fs::create_dir_all(dir.join("ui")).unwrap();
        fs::write(dir.join("ui/index.html"), "<html>legacy</html>").unwrap();
        let verified = load_and_verify(&dir, Some("legacy.v1")).unwrap();
        assert_eq!(verified.manifest.api_version, API_VERSION_V1);
        assert_eq!(verified.manifest.slots.len(), 2);
        assert_eq!(verified.ui.unwrap().slots, vec!["nav-rail", "legacy-panel"]);
        fs::remove_dir_all(dir.parent().unwrap()).unwrap();

        let dir2 = temp_plugin_dir("v2.demo");
        v2_plugin(&dir2, r#", "contributes": {"slots": [{"slot": "root"}]}"#);
        assert!(load_and_verify(&dir2, Some("v2.demo")).is_err());
        fs::remove_dir_all(dir2.parent().unwrap()).unwrap();
    }
}
