//! Markdown workspace file reference scanner and disk verifier.
//!
//! Scans chat Markdown for inline code spans and Markdown links, ignores fenced code blocks and HTML tags,
//! resolves optional anchors (`:L42`, `:42`, `#page=3`, `#sheet=Sheet1`), and verifies each target against
//! `workspace_root` with strict traversal, symlink, and sensitive-file protections.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::OpenOptions;
use std::path::{Component, Path, PathBuf};

/// Maximum deduplicated verified file references returned for a single message.
pub const MAX_VERIFIED_FILE_REFS: usize = 32;

/// A workspace file reference extracted from Markdown and verified on disk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifiedWorkspaceFile {
    pub raw: String,
    pub relative_path: String,
    pub name: String,
    pub kind: String,
    pub size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paragraph: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sheet: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page: Option<u32>,
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedCandidate {
    parts: Vec<String>,
    relative_path: String,
    name: String,
    line: Option<u32>,
    paragraph: Option<u32>,
    sheet: Option<String>,
    page: Option<u32>,
}

type VerifiedFileKey = (String, Option<u32>, Option<u32>, Option<String>, Option<u32>);

/// Scans `markdown` for file references and returns up to `MAX_VERIFIED_FILE_REFS` deduplicated entries
/// that exist as regular files inside `workspace_root` and pass all security checks.
pub fn extract_verified_workspace_files(markdown: &str, workspace_root: &Path) -> Vec<VerifiedWorkspaceFile> {
    let Ok(root_meta) = std::fs::symlink_metadata(workspace_root) else {
        return Vec::new();
    };
    if !root_meta.is_dir() {
        return Vec::new();
    }
    let Ok(canon_root) = std::fs::canonicalize(workspace_root) else {
        return Vec::new();
    };

    let candidates = scan_markdown_candidates(markdown);
    let mut results = Vec::new();
    let mut seen: HashSet<VerifiedFileKey> = HashSet::new();

    for raw in candidates {
        if results.len() >= MAX_VERIFIED_FILE_REFS {
            break;
        }
        let Some(parsed) = parse_candidate(&raw) else {
            continue;
        };
        let dedup_key =
            (parsed.relative_path.clone(), parsed.line, parsed.paragraph, parsed.sheet.clone(), parsed.page);
        if seen.contains(&dedup_key) {
            continue;
        }
        let Some(size) = verify_regular_workspace_file(&canon_root, &parsed.parts) else {
            continue;
        };
        let kind = classify_file_kind(&parsed.name).to_owned();
        seen.insert(dedup_key);
        results.push(VerifiedWorkspaceFile {
            raw,
            relative_path: parsed.relative_path,
            name: parsed.name,
            kind,
            size,
            line: parsed.line,
            paragraph: parsed.paragraph,
            sheet: parsed.sheet,
            page: parsed.page,
        });
    }

    results
}

/// Attaches verified workspace file references (`verifiedFiles`) onto an agent message payload when
/// `workspace_root` is present and at least one file reference resolves safely inside it.
pub fn apply_to_entry_data(data: &mut serde_json::Value, workspace_root: Option<&Path>) {
    let Some(root) = workspace_root else {
        return;
    };
    let Some(text) = data.get("text").and_then(serde_json::Value::as_str) else {
        return;
    };
    let hits = extract_verified_workspace_files(text, root);
    if hits.is_empty() {
        return;
    }
    if let Ok(value) = serde_json::to_value(&hits) {
        data["verifiedFiles"] = value;
    }
}

/// Resolves `bot_id` workspace root (including group threads) and attaches `verifiedFiles` if any.
pub fn apply_for_bot(hub: &crate::hub::Hub, bot_id: &str, data: &mut serde_json::Value) {
    let root = crate::plugins::bridge::resolve_bot_workspace_root(hub, bot_id).ok();
    apply_to_entry_data(data, root.as_deref());
}

/// Classifies a verified filename into one of `pdf`, `docx`, `sheet`, `image`, `document`, or `code`.
pub fn classify_file_kind(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    let ext = Path::new(&lower).extension().and_then(|e| e.to_str()).unwrap_or_default();
    if ext == "pdf" {
        return "pdf";
    }
    if ext == "docx" {
        return "docx";
    }
    if matches!(ext, "csv" | "tsv" | "xlsx" | "xls" | "ods") {
        return "sheet";
    }
    if matches!(ext, "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "ico" | "avif" | "tif" | "tiff") {
        return "image";
    }
    if matches!(
        ext,
        "md" | "markdown" | "txt" | "rst" | "adoc" | "org" | "rtf" | "tex" | "log" | "doc" | "odt" | "epub"
    ) {
        return "document";
    }
    if matches!(
        ext,
        "rs" | "ts"
            | "tsx"
            | "js"
            | "jsx"
            | "mjs"
            | "cjs"
            | "mts"
            | "cts"
            | "py"
            | "pyi"
            | "go"
            | "java"
            | "kt"
            | "kts"
            | "swift"
            | "c"
            | "cc"
            | "cpp"
            | "cxx"
            | "h"
            | "hh"
            | "hpp"
            | "cs"
            | "rb"
            | "php"
            | "sh"
            | "bash"
            | "zsh"
            | "fish"
            | "ps1"
            | "sql"
            | "json"
            | "jsonc"
            | "yaml"
            | "yml"
            | "toml"
            | "xml"
            | "html"
            | "htm"
            | "css"
            | "scss"
            | "sass"
            | "less"
            | "vue"
            | "svelte"
            | "astro"
            | "lua"
            | "r"
            | "dart"
            | "ex"
            | "exs"
            | "erl"
            | "hrl"
            | "hs"
            | "ml"
            | "mli"
            | "scala"
            | "zig"
            | "nim"
            | "proto"
            | "graphql"
            | "gql"
            | "tf"
            | "hcl"
            | "ini"
            | "conf"
            | "cfg"
            | "cmake"
            | "gradle"
            | "lock"
            | "mod"
            | "sum"
            | "ipynb"
    ) || matches!(
        lower.as_str(),
        "makefile" | "dockerfile" | "containerfile" | "justfile" | "rakefile" | "gemfile" | "procfile"
    ) {
        return "code";
    }
    "document"
}

fn scan_markdown_candidates(markdown: &str) -> Vec<String> {
    let mut non_fenced_lines = Vec::new();
    let mut active_fence: Option<(char, usize)> = None;

    for raw_line in markdown.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if let Some((fence_ch, fence_len)) = active_fence {
            if is_closing_fence(line, fence_ch, fence_len) {
                active_fence = None;
            }
            continue;
        }
        if let Some((fence_ch, fence_len)) = parse_opening_fence(line) {
            active_fence = Some((fence_ch, fence_len));
            continue;
        }
        non_fenced_lines.push(line);
    }

    let joined = non_fenced_lines.join("\n");
    scan_inline_and_links(&joined)
}

fn parse_opening_fence(line: &str) -> Option<(char, usize)> {
    let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
    if leading_spaces > 3 {
        return None;
    }
    let rest = &line[leading_spaces..];
    let first = rest.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = rest.chars().take_while(|&c| c == first).count();
    if count < 3 {
        return None;
    }
    let info = &rest[count..];
    if first == '`' && info.contains('`') {
        return None;
    }
    Some((first, count))
}

fn is_closing_fence(line: &str, fence_ch: char, min_len: usize) -> bool {
    let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
    if leading_spaces > 3 {
        return false;
    }
    let rest = &line[leading_spaces..];
    let count = rest.chars().take_while(|&c| c == fence_ch).count();
    if count < min_len {
        return false;
    }
    rest[count..].trim().is_empty()
}

fn scan_inline_and_links(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;

    while i < bytes.len() {
        // Skip HTML comments <!-- ... -->
        if text[i..].starts_with("<!--") {
            if let Some(end_rel) = text[i + 4..].find("-->") {
                i = i + 4 + end_rel + 3;
            } else {
                break;
            }
            continue;
        }

        // Skip HTML tags <...> (and raw <script>/<style>/<pre> blocks)
        if bytes[i] == b'<'
            && i + 1 < bytes.len()
            && (bytes[i + 1].is_ascii_alphabetic() || matches!(bytes[i + 1], b'/' | b'!' | b'?'))
            && let Some(tag_end) = find_html_tag_end(text, i)
        {
            let tag_slice = &text[i + 1..tag_end];
            let self_closing = tag_slice.trim_end().ends_with('/');
            let tag_name = tag_slice
                .trim_start()
                .split(|c: char| c.is_ascii_whitespace() || c == '/' || c == '>')
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase();
            i = tag_end + 1;
            if !self_closing
                && matches!(tag_name.as_str(), "script" | "style" | "pre" | "code" | "a")
                && let Some(close_rel) = find_ascii_case_insensitive(&text[i..], &format!("</{tag_name}>"))
            {
                i += close_rel + tag_name.len() + 3;
            }
            continue;
        }

        // Inline code spans: `...` or ``...``
        if bytes[i] == b'`' {
            let mut tick_end = i;
            while tick_end < bytes.len() && bytes[tick_end] == b'`' {
                tick_end += 1;
            }
            let tick_len = tick_end - i;
            if let Some((content, after)) = find_closing_backticks(text, tick_end, tick_len) {
                let candidate = content.trim();
                if !candidate.is_empty() && !candidate.contains('\n') {
                    out.push(candidate.to_owned());
                }
                i = after;
                continue;
            }
            i = tick_end;
            continue;
        }

        // Markdown links: [label](target)
        if bytes[i] == b'['
            && let Some((target, after)) = parse_markdown_link(text, i)
        {
            if !target.is_empty() {
                out.push(target);
            }
            i = after;
            continue;
        }

        // Advance by one UTF-8 character.
        let ch_len = text[i..].chars().next().map_or(1, char::len_utf8);
        i += ch_len;
    }

    out
}

fn find_ascii_case_insensitive(haystack: &str, needle: &str) -> Option<usize> {
    let h = haystack.to_ascii_lowercase();
    h.find(&needle.to_ascii_lowercase())
}

fn find_html_tag_end(text: &str, start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut i = start + 1;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'>' {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn find_closing_backticks(text: &str, start: usize, tick_len: usize) -> Option<(&str, usize)> {
    let bytes = text.as_bytes();
    let mut i = start;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            // Do not span blank lines; stop at newline for inline file references.
            return None;
        }
        if bytes[i] == b'`' {
            let mut end = i;
            while end < bytes.len() && bytes[end] == b'`' {
                end += 1;
            }
            if end - i == tick_len {
                return Some((&text[start..i], end));
            }
            i = end;
            continue;
        }
        i += 1;
    }
    None
}

fn parse_markdown_link(text: &str, start: usize) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    let mut i = start + 1;
    let mut bracket_depth = 1_usize;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            return None;
        }
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == b'[' {
            bracket_depth += 1;
        } else if bytes[i] == b']' {
            bracket_depth -= 1;
            if bracket_depth == 0 {
                break;
            }
        }
        i += 1;
    }
    if bracket_depth != 0 || i + 1 >= bytes.len() || bytes[i + 1] != b'(' {
        return None;
    }

    let mut j = i + 2;
    let mut paren_depth = 1_usize;
    while j < bytes.len() {
        if bytes[j] == b'\n' {
            return None;
        }
        if bytes[j] == b'\\' && j + 1 < bytes.len() {
            j += 2;
            continue;
        }
        if bytes[j] == b'(' {
            paren_depth += 1;
        } else if bytes[j] == b')' {
            paren_depth -= 1;
            if paren_depth == 0 {
                break;
            }
        }
        j += 1;
    }
    if paren_depth != 0 {
        return None;
    }

    let inner = text[i + 2..j].trim();
    let target = extract_link_destination(inner)?;
    Some((target, j + 1))
}

fn extract_link_destination(inner: &str) -> Option<String> {
    if inner.is_empty() {
        return None;
    }
    if let Some(rest) = inner.strip_prefix('<') {
        let close = rest.find('>')?;
        let dest = rest[..close].trim();
        return (!dest.is_empty()).then(|| dest.to_owned());
    }
    // Split off optional title after whitespace (`path "title"`).
    let dest = inner.split_whitespace().next().unwrap_or_default();
    (!dest.is_empty()).then(|| dest.to_owned())
}

fn has_uri_scheme(raw: &str) -> bool {
    let Some(colon) = raw.find(':') else {
        return false;
    };
    let prefix = &raw[..colon];
    if prefix.is_empty() {
        return false;
    }
    // Drive letters (`C:`) are handled separately; URI schemes have `scheme://` or known schemes.
    let rest = &raw[colon + 1..];
    if rest.starts_with("//") {
        return prefix.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
    }
    matches!(
        prefix.to_ascii_lowercase().as_str(),
        "mailto" | "tel" | "data" | "javascript" | "vbscript" | "codync-preview" | "about"
    )
}

fn parse_candidate(raw: &str) -> Option<ParsedCandidate> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') || has_uri_scheme(trimmed) {
        return None;
    }

    let (before_hash, fragment) = match trimmed.split_once('#') {
        Some((left, right)) => (left, Some(right)),
        None => (trimmed, None),
    };
    if before_hash.is_empty() {
        return None;
    }

    let mut page: Option<u32> = None;
    let mut sheet: Option<String> = None;
    let mut line: Option<u32> = None;
    let mut paragraph: Option<u32> = None;

    if let Some(frag) = fragment {
        let frag_trim = frag.trim();
        let frag_lower = frag_trim.to_ascii_lowercase();
        if let Some(rest) = frag_lower.strip_prefix("page=") {
            if let Ok(num) = rest.parse::<u32>()
                && num > 0
            {
                page = Some(num);
            }
        } else if frag_lower.starts_with("sheet=") {
            let val = frag_trim[6..].trim();
            if !val.is_empty() {
                sheet = Some(percent_decode_lossy(val));
            }
        } else if let Some(rest) = frag_lower.strip_prefix('p') {
            let num_part = rest.split('-').next().unwrap_or_default();
            if let Ok(num) = num_part.parse::<u32>()
                && num > 0
            {
                paragraph = Some(num);
            }
        } else if let Some(rest) = frag_lower.strip_prefix('l') {
            let num_part = rest.split('-').next().unwrap_or_default();
            if let Ok(num) = num_part.parse::<u32>()
                && num > 0
            {
                line = Some(num);
            }
        }
    }

    let (path_str, suffix_line, suffix_para) = strip_line_or_para_suffix(before_hash);
    if line.is_none() {
        line = suffix_line;
    }
    if paragraph.is_none() {
        paragraph = suffix_para;
    }

    let mut clean_path = path_str.trim();
    while let Some(stripped) = clean_path.strip_prefix("./") {
        clean_path = stripped;
    }

    let parts = parse_safe_rel_parts(clean_path)?;
    let relative_path = parts.join("/");
    let name = parts.last()?.clone();

    Some(ParsedCandidate { parts, relative_path, name, line, paragraph, sheet, page })
}

fn strip_line_or_para_suffix(raw: &str) -> (&str, Option<u32>, Option<u32>) {
    // Handle `:L42`, `:42`, `:L42:10`, `:42:10`, `:L42-L50`, `:42-50`, and `:P5`.
    let Some((head, tail)) = raw.rsplit_once(':') else {
        return (raw, None, None);
    };
    if let Some(para) = parse_para_token(tail) {
        return (head, None, Some(para));
    }
    if let Some(parsed) = parse_line_token(tail) {
        return (head, Some(parsed), None);
    }
    // Check for `path:line:col` where tail is numeric column.
    if !tail.is_empty()
        && tail.bytes().all(|b| b.is_ascii_digit())
        && let Some((head2, line_tok)) = head.rsplit_once(':')
        && let Some(parsed) = parse_line_token(line_tok)
    {
        return (head2, Some(parsed), None);
    }
    (raw, None, None)
}

fn parse_para_token(token: &str) -> Option<u32> {
    let start_tok = token.split('-').next().unwrap_or(token);
    let digits = start_tok.strip_prefix('P').or_else(|| start_tok.strip_prefix('p'))?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let num = digits.parse::<u32>().ok()?;
    (num > 0).then_some(num)
}

fn parse_line_token(token: &str) -> Option<u32> {
    let start_tok = token.split('-').next().unwrap_or(token);
    let digits = start_tok.strip_prefix('L').or_else(|| start_tok.strip_prefix('l')).unwrap_or(start_tok);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let num = digits.parse::<u32>().ok()?;
    (num > 0).then_some(num)
}

fn percent_decode_lossy(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

const fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn is_sensitive_segment(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == ".git"
        || lower == ".env"
        || lower.starts_with(".env.")
        || lower == ".ssh"
        || lower == ".gnupg"
        || lower == ".aws"
        || lower.starts_with("id_rsa")
        || lower.starts_with("id_ed25519")
        || lower.starts_with("id_ecdsa")
        || lower.starts_with("id_dsa")
        || Path::new(&lower)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| matches!(ext, "pem" | "key" | "p12" | "pfx" | "jks" | "keystore"))
}

fn parse_safe_rel_parts(raw: &str) -> Option<Vec<String>> {
    if raw.is_empty() || raw.contains('\0') || raw.contains('\\') || raw.starts_with('/') {
        return None;
    }
    let bytes = raw.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        return None;
    }
    let mut parts = Vec::new();
    for component in Path::new(raw).components() {
        match component {
            Component::Normal(os) => {
                let s = os.to_str()?;
                if s.is_empty() || is_sensitive_segment(s) {
                    return None;
                }
                parts.push(s.to_owned());
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    (!parts.is_empty()).then_some(parts)
}

fn verify_regular_workspace_file(canon_root: &Path, parts: &[String]) -> Option<u64> {
    let mut cur: PathBuf = canon_root.to_path_buf();
    let last_idx = parts.len().checked_sub(1)?;
    for (idx, part) in parts.iter().enumerate() {
        cur.push(part);
        let meta = std::fs::symlink_metadata(&cur).ok()?;
        if meta.file_type().is_symlink() {
            return None;
        }
        if idx < last_idx {
            if !meta.is_dir() {
                return None;
            }
        } else if !meta.is_file() {
            return None;
        }
    }

    let canon_target = std::fs::canonicalize(&cur).ok()?;
    if !canon_target.starts_with(canon_root) {
        return None;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        let file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(&cur).ok()?;
        let fmeta = file.metadata().ok()?;
        if !fmeta.is_file() {
            return None;
        }
        Some(fmeta.len())
    }
    #[cfg(not(unix))]
    {
        let meta = std::fs::symlink_metadata(&cur).ok()?;
        meta.is_file().then(|| meta.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempWorkspace {
        base: PathBuf,
        root: PathBuf,
    }

    impl TempWorkspace {
        fn new(tag: &str) -> Self {
            let base = std::env::temp_dir().join(format!("codync-file-refs-{tag}-{}", uuid::Uuid::new_v4()));
            let root = base.join("ws");
            std::fs::create_dir_all(&root).unwrap();
            Self { base, root }
        }

        fn write(&self, rel: &str, bytes: &[u8]) {
            let full = self.root.join(rel);
            if let Some(parent) = full.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(full, bytes).unwrap();
        }
    }

    impl Drop for TempWorkspace {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }

    #[test]
    fn verifies_inline_code_and_links_with_anchors_and_kinds() {
        let ws = TempWorkspace::new("basic");
        ws.write("src/main.rs", b"fn main() {}\n");
        ws.write("docs/spec.pdf", b"%PDF-1.4\n");
        ws.write("docs/brief.docx", b"PK\x03\x04");
        ws.write("data/sales.xlsx", b"PK\x03\x04");
        ws.write("assets/chart.png", b"\x89PNG\r\n\x1a\n");
        ws.write("README.md", b"# Hello\n");

        let md = "\
Check `src/main.rs:L42` and [older line](src/main.rs:12),
also see `docs/spec.pdf#page=3`, [brief](docs/brief.docx),
[sheet](data/sales.xlsx#sheet=Sheet%201), `assets/chart.png`,
and `README.md`. Duplicate `README.md` should collapse.
Nonexistent `missing/file.rs` is ignored.
";
        let hits = extract_verified_workspace_files(md, &ws.root);
        assert_eq!(hits.len(), 7);

        assert_eq!(hits[0].relative_path, "src/main.rs");
        assert_eq!(hits[0].kind, "code");
        assert_eq!(hits[0].line, Some(42));

        assert_eq!(hits[1].relative_path, "src/main.rs");
        assert_eq!(hits[1].line, Some(12));

        assert_eq!(hits[2].relative_path, "docs/spec.pdf");
        assert_eq!(hits[2].kind, "pdf");
        assert_eq!(hits[2].page, Some(3));

        assert_eq!(hits[3].relative_path, "docs/brief.docx");
        assert_eq!(hits[3].kind, "docx");

        assert_eq!(hits[4].relative_path, "data/sales.xlsx");
        assert_eq!(hits[4].kind, "sheet");
        assert_eq!(hits[4].sheet.as_deref(), Some("Sheet 1"));

        assert_eq!(hits[5].relative_path, "assets/chart.png");
        assert_eq!(hits[5].kind, "image");

        assert_eq!(hits[6].relative_path, "README.md");
        assert_eq!(hits[6].kind, "document");
    }

    #[test]
    fn skips_fenced_code_blocks_and_html_tags() {
        let ws = TempWorkspace::new("fences");
        ws.write("real.rs", b"pub fn ok() {}");
        ws.write("inside_fence.rs", b"fn hidden() {}");
        ws.write("inside_tilde.rs", b"fn hidden2() {}");
        ws.write("inside_html.rs", b"fn hidden3() {}");

        let md = "\
```rust
// `inside_fence.rs` and [link](inside_fence.rs) must be skipped
```

~~~markdown
`inside_tilde.rs`
~~~

<!-- `inside_html.rs` -->
<a href=\"inside_html.rs\" data-x=\"`inside_html.rs`\">[ignored](inside_html.rs)</a>
<script>const x = \"`inside_html.rs`\";</script>

Only `real.rs` outside fences and HTML is verified.
";
        let hits = extract_verified_workspace_files(md, &ws.root);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].relative_path, "real.rs");
    }

    #[test]
    fn rejects_traversal_symlinks_and_sensitive_paths() {
        let ws = TempWorkspace::new("security");
        ws.write("ok.txt", b"safe");
        ws.write(".env", b"SECRET=1");
        ws.write(".env.local", b"SECRET=2");
        ws.write(".git/config", b"[core]");
        ws.write(".ssh/id_ed25519", b"PRIVATE");
        ws.write("certs/server.key", b"KEY");

        let outside = ws.base.join("outside.txt");
        std::fs::write(&outside, b"outside secret").unwrap();

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, ws.root.join("link_file.txt")).unwrap();
            let outside_dir = ws.base.join("outside_dir");
            std::fs::create_dir_all(&outside_dir).unwrap();
            std::fs::write(outside_dir.join("nested.txt"), b"nested").unwrap();
            std::os::unix::fs::symlink(&outside_dir, ws.root.join("link_dir")).unwrap();
        }

        let md = "\
`../outside.txt`
[escape](../outside.txt)
`./../../etc/passwd`
`/etc/passwd`
`link_file.txt`
`link_dir/nested.txt`
`.env`
`.env.local`
`.git/config`
`.ssh/id_ed25519`
`certs/server.key`
`https://example.com/ok.txt`
`ok.txt`
";
        let hits = extract_verified_workspace_files(md, &ws.root);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].relative_path, "ok.txt");
    }

    #[test]
    fn enforces_max_32_deduplicated_hits_per_message() {
        use std::fmt::Write as _;
        let ws = TempWorkspace::new("cap32");
        let mut md = String::new();
        for idx in 0..40 {
            let rel = format!("files/f{idx:02}.txt");
            ws.write(&rel, b"x");
            let _ = write!(md, "`{rel}` ");
        }
        let hits = extract_verified_workspace_files(&md, &ws.root);
        assert_eq!(hits.len(), MAX_VERIFIED_FILE_REFS);
        assert_eq!(hits[0].relative_path, "files/f00.txt");
        assert_eq!(hits[31].relative_path, "files/f31.txt");
    }

    #[test]
    fn apply_to_entry_data_skips_missing_workspace_or_empty_hits_and_attaches_valid_refs() {
        let ws = TempWorkspace::new("apply");
        ws.write("docs/summary.pdf", b"%PDF-1.4\n");
        let mut data = serde_json::json!({
            "text": "See `docs/summary.pdf#page=2` and `../secret.txt`.",
            "final": true
        });

        let mut no_ws = data.clone();
        apply_to_entry_data(&mut no_ws, None);
        assert!(no_ws.get("verifiedFiles").is_none());

        let mut empty_hits = serde_json::json!({"text": "No workspace files here."});
        apply_to_entry_data(&mut empty_hits, Some(&ws.root));
        assert!(empty_hits.get("verifiedFiles").is_none());

        apply_to_entry_data(&mut data, Some(&ws.root));
        let verified = data["verifiedFiles"].as_array().unwrap();
        assert_eq!(verified.len(), 1);
        assert_eq!(verified[0]["relativePath"], "docs/summary.pdf");
        assert_eq!(verified[0]["page"], 2);
        assert_eq!(verified[0]["kind"], "pdf");
    }

    #[test]
    fn parses_docx_paragraph_anchors() {
        let ws = TempWorkspace::new("para");
        ws.write("contracts/msa.docx", b"PK\x03\x04");
        let hits = extract_verified_workspace_files(
            "Clause check: `contracts/msa.docx#P5` and `contracts/msa.docx:P12`.",
            &ws.root,
        );
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].paragraph, Some(5));
        assert_eq!(hits[1].paragraph, Some(12));
    }
}
