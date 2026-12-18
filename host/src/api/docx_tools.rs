//! Pure-Rust OOXML (`.docx`) inspection, paragraph patching, template filling, and Markdown export helpers.

use crate::plugins::BridgeError;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;
use std::io::{Cursor, Read as _, Write as _};
use std::path::Path;
use std::sync::LazyLock;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

const MAX_DOCX_UNCOMPRESSED_BYTES: u64 = 32 * 1024 * 1024;
const MAX_DOCX_COMMENTS: usize = 200;
const MAX_DOCX_REVISIONS: usize = 400;
const MAX_DOCX_PARAGRAPHS: usize = 2_000;

static PLACEHOLDER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\{\{\s*([A-Za-z0-9_.\-\u{4e00}-\u{9fff} ]{1,64})\s*\}\}|\{([A-Za-z0-9_.\-\u{4e00}-\u{9fff} ]{2,48})\}|【([^【】\r\n]{1,48})】|\[([A-Za-z\u{4e00}-\u{9fff}][A-Za-z0-9_.\-\u{4e00}-\u{9fff} ]{1,48})\]")
        .expect("valid placeholder regex")
});

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DocxComment {
    pub id: String,
    pub author: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    pub text: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DocxRevision {
    pub id: String,
    pub kind: String,
    pub author: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    pub text: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DocxParagraph {
    pub index: usize,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<String>,
    pub in_table: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DocxMetadata {
    pub comments: Vec<DocxComment>,
    pub revisions: Vec<DocxRevision>,
    pub paragraphs: Vec<DocxParagraph>,
    pub placeholders: Vec<String>,
    pub table_count: usize,
    pub header_count: usize,
    pub footer_count: usize,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocxParagraphPatch {
    pub paragraph_index: usize,
    #[serde(default)]
    pub expected_old_text: Option<String>,
    pub new_text: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TemplateInspectResult {
    pub placeholders: Vec<String>,
    pub paragraph_count: usize,
    pub table_count: usize,
    pub header_count: usize,
    pub footer_count: usize,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TemplateFillReport {
    pub replaced_count: usize,
    pub unfilled_placeholders: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DocxLayoutIssue {
    pub severity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<usize>,
    pub code: String,
    pub message: String,
}

fn read_zip_entries(bytes: &[u8]) -> Result<Vec<(String, Vec<u8>)>, BridgeError> {
    let mut archive = ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| BridgeError::BadRequest(format!("invalid DOCX archive: {e}")))?;
    let mut inflated = 0_u64;
    let mut entries = Vec::with_capacity(archive.len());
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| BridgeError::BadRequest(format!("invalid DOCX entry: {e}")))?;
        let name = entry
            .enclosed_name()
            .map(|p| p.to_string_lossy().into_owned())
            .ok_or_else(|| BridgeError::BadRequest("unsafe DOCX entry path".into()))?;
        if entry.is_dir() {
            continue;
        }
        let mut buf = Vec::new();
        let remaining = MAX_DOCX_UNCOMPRESSED_BYTES.saturating_sub(inflated);
        let read = entry
            .by_ref()
            .take(remaining.saturating_add(1))
            .read_to_end(&mut buf)
            .map_err(|e| BridgeError::BadRequest(format!("failed reading DOCX entry `{name}`: {e}")))?;
        inflated = inflated.saturating_add(read as u64);
        if inflated > MAX_DOCX_UNCOMPRESSED_BYTES {
            return Err(BridgeError::PayloadTooLarge("DOCX expands beyond 32 MB safety limit".into()));
        }
        entries.push((name, buf));
    }
    Ok(entries)
}

fn write_zip_entries(entries: &[(String, Vec<u8>)]) -> Result<Vec<u8>, BridgeError> {
    let mut out = Vec::new();
    {
        let mut writer = ZipWriter::new(Cursor::new(&mut out));
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for (name, data) in entries {
            writer
                .start_file(name, opts)
                .map_err(|e| BridgeError::Internal(anyhow::anyhow!("failed writing zip entry `{name}`: {e}")))?;
            writer
                .write_all(data)
                .map_err(|e| BridgeError::Internal(anyhow::anyhow!("failed writing zip bytes `{name}`: {e}")))?;
        }
        writer.finish().map_err(|e| BridgeError::Internal(anyhow::anyhow!("failed finalizing DOCX zip: {e}")))?;
    }
    Ok(out)
}

fn find_entry_text(entries: &[(String, Vec<u8>)], name: &str) -> Option<String> {
    entries.iter().find(|(k, _)| k == name).and_then(|(_, v)| String::from_utf8(v.clone()).ok())
}

pub fn xml_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

pub fn xml_unescape(input: &str) -> String {
    if !input.contains('&') {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp..];
        if let Some(semi) = after.find(';')
            && semi <= 12
        {
            let entity = &after[1..semi];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16).ok().and_then(char::from_u32)
                }
                _ if entity.starts_with('#') => entity[1..].parse::<u32>().ok().and_then(char::from_u32),
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = &rest[amp + 1..];
    }
    out.push_str(rest);
    out
}

fn parse_xml_attr(attrs: &str, name: &str) -> Option<String> {
    let mut rest = attrs;
    while let Some(pos) = rest.find(name) {
        let before_ok = pos == 0 || rest[..pos].ends_with(char::is_whitespace);
        let after = &rest[pos + name.len()..];
        if before_ok && let Some(after_eq) = after.trim_start().strip_prefix('=') {
            let trimmed = after_eq.trim_start();
            if let Some(quote) = trimmed.chars().next().filter(|&c| c == '"' || c == '\'')
                && let Some(end) = trimmed[1..].find(quote)
            {
                return Some(xml_unescape(&trimmed[1..=end]));
            }
        }
        rest = &rest[pos + name.len()..];
    }
    None
}

/// Finds exact byte spans `(start, end)` of balanced `<tag ...>...</tag>` or self-closing `<tag .../>` elements.
fn find_element_spans(xml: &str, tag: &str) -> Vec<(usize, usize)> {
    let open_prefix = format!("<{tag}");
    let close_tag = format!("</{tag}>");
    let mut spans = Vec::new();
    let mut pos = 0;

    while pos < xml.len() {
        let Some(rel_start) = xml[pos..].find(&open_prefix) else {
            break;
        };
        let start = pos + rel_start;
        let after_name = start + open_prefix.len();
        let next_ch = xml[after_name..].chars().next();
        if !matches!(next_ch, Some('>' | '/' | ' ' | '\t' | '\r' | '\n')) {
            pos = after_name;
            continue;
        }
        let Some(gt_rel) = xml[after_name..].find('>') else {
            break;
        };
        let open_end = after_name + gt_rel + 1;
        if xml[after_name..open_end - 1].trim_end().ends_with('/') {
            spans.push((start, open_end));
            pos = open_end;
            continue;
        }
        let mut depth = 1_usize;
        let mut scan = open_end;
        let mut found_end = None;
        while scan < xml.len() {
            let next_open = xml[scan..].find(&open_prefix).map(|d| scan + d);
            let next_close = xml[scan..].find(&close_tag).map(|d| scan + d);
            match (next_open, next_close) {
                (_, None) => break,
                (Some(o), Some(c)) if o < c => {
                    let o_after = o + open_prefix.len();
                    let ok = matches!(xml[o_after..].chars().next(), Some('>' | '/' | ' ' | '\t' | '\r' | '\n'));
                    if ok && let Some(gt) = xml[o_after..].find('>') {
                        let o_end = o_after + gt + 1;
                        if !xml[o_after..o_end - 1].trim_end().ends_with('/') {
                            depth += 1;
                        }
                        scan = o_end;
                    } else {
                        scan = o_after;
                    }
                }
                (_, Some(c)) => {
                    depth -= 1;
                    let c_end = c + close_tag.len();
                    if depth == 0 {
                        found_end = Some(c_end);
                        break;
                    }
                    scan = c_end;
                }
            }
        }
        if let Some(end) = found_end {
            spans.push((start, end));
            pos = end;
        } else {
            pos = open_end;
        }
    }
    spans
}

fn extract_tag_text(xml: &str, tag: &str) -> String {
    let mut out = String::new();
    for (start, end) in find_element_spans(xml, tag) {
        let elem = &xml[start..end];
        if let Some(gt) = elem.find('>') {
            let inner_end = elem.rfind("</").unwrap_or(elem.len());
            if gt + 1 < inner_end {
                out.push_str(&xml_unescape(&elem[gt + 1..inner_end]));
            }
        }
    }
    out
}

fn paragraph_plain_text(p_xml: &str) -> String {
    // Strip deleted tracked-change runs (`<w:del>...</w:del>`) from the active paragraph text.
    let mut active = String::with_capacity(p_xml.len());
    let del_spans = find_element_spans(p_xml, "w:del");
    let mut cursor = 0;
    for (ds, de) in del_spans {
        if ds > cursor {
            active.push_str(&p_xml[cursor..ds]);
        }
        cursor = de;
    }
    if cursor < p_xml.len() {
        active.push_str(&p_xml[cursor..]);
    }
    let normalized =
        active.replace("<w:tab/>", "\t").replace("<w:tab />", "\t").replace("<w:br/>", "\n").replace("<w:br />", "\n");
    extract_tag_text(&normalized, "w:t")
}

fn paragraph_style(p_xml: &str) -> Option<String> {
    let marker = "<w:pStyle";
    let start = p_xml.find(marker)?;
    let gt = p_xml[start..].find('>')?;
    parse_xml_attr(&p_xml[start + marker.len()..start + gt], "w:val")
}

fn extract_comments(comments_xml: &str) -> Vec<DocxComment> {
    let mut out = Vec::new();
    for (start, end) in find_element_spans(comments_xml, "w:comment") {
        let block = &comments_xml[start..end];
        let Some(gt) = block.find('>') else { continue };
        let attrs = &block["<w:comment".len()..gt];
        let id = parse_xml_attr(attrs, "w:id").or_else(|| parse_xml_attr(attrs, "id")).unwrap_or_default();
        let author = parse_xml_attr(attrs, "w:author").unwrap_or_default();
        let date = parse_xml_attr(attrs, "w:date");
        let text = paragraph_plain_text(block).trim().to_owned();
        if id.is_empty() || text.is_empty() {
            continue;
        }
        out.push(DocxComment { id, author, date, text });
        if out.len() >= MAX_DOCX_COMMENTS {
            break;
        }
    }
    out
}

fn extract_revisions(doc_xml: &str) -> Vec<DocxRevision> {
    let mut items: Vec<(usize, DocxRevision)> = Vec::new();
    for (tag, kind, text_tag) in [("w:ins", "insert", "w:t"), ("w:del", "delete", "w:delText")] {
        for (start, end) in find_element_spans(doc_xml, tag) {
            let block = &doc_xml[start..end];
            let Some(gt) = block.find('>') else { continue };
            let attrs = &block[1 + tag.len()..gt];
            let id = parse_xml_attr(attrs, "w:id").unwrap_or_else(|| format!("{kind}-{start}"));
            let author = parse_xml_attr(attrs, "w:author").unwrap_or_default();
            let date = parse_xml_attr(attrs, "w:date");
            let text = extract_tag_text(block, text_tag).trim().to_owned();
            if text.is_empty() {
                continue;
            }
            items.push((start, DocxRevision { id, kind: kind.to_owned(), author, date, text }));
        }
    }
    items.sort_by_key(|(pos, _)| *pos);
    items.into_iter().take(MAX_DOCX_REVISIONS).map(|(_, rev)| rev).collect()
}

fn collect_placeholders_from_text(text: &str, out: &mut BTreeSet<String>) {
    for caps in PLACEHOLDER_RE.captures_iter(text) {
        for idx in 1..=4 {
            if let Some(m) = caps.get(idx) {
                let name = m.as_str().trim();
                if !name.is_empty() && !name.chars().all(|c| c.is_ascii_digit()) {
                    out.insert(name.to_owned());
                }
                break;
            }
        }
    }
}

fn is_header_or_footer(name: &str) -> bool {
    (name.starts_with("word/header") || name.starts_with("word/footer"))
        && Path::new(name).extension().is_some_and(|ext| ext.eq_ignore_ascii_case("xml"))
}

pub fn extract_docx_metadata(bytes: &[u8]) -> Result<DocxMetadata, BridgeError> {
    let entries = read_zip_entries(bytes)?;
    let doc_xml = find_entry_text(&entries, "word/document.xml")
        .ok_or_else(|| BridgeError::BadRequest("missing word/document.xml".into()))?;
    let comments_xml = find_entry_text(&entries, "word/comments.xml").unwrap_or_default();
    let comments = if comments_xml.is_empty() { Vec::new() } else { extract_comments(&comments_xml) };
    let revisions = extract_revisions(&doc_xml);

    let table_spans = find_element_spans(&doc_xml, "w:tbl");
    let p_spans = find_element_spans(&doc_xml, "w:p");
    let mut paragraphs = Vec::new();
    let mut placeholders = BTreeSet::new();

    for (index, &(start, end)) in p_spans.iter().enumerate() {
        let p_xml = &doc_xml[start..end];
        let text = paragraph_plain_text(p_xml);
        collect_placeholders_from_text(&text, &mut placeholders);
        if paragraphs.len() < MAX_DOCX_PARAGRAPHS {
            let in_table = table_spans.iter().any(|&(ts, te)| start >= ts && end <= te);
            paragraphs.push(DocxParagraph { index, text, style: paragraph_style(p_xml), in_table });
        }
    }

    let mut header_count = 0_usize;
    let mut footer_count = 0_usize;
    for (name, data) in &entries {
        if is_header_or_footer(name) {
            if name.starts_with("word/header") {
                header_count += 1;
            } else {
                footer_count += 1;
            }
            if let Ok(xml) = std::str::from_utf8(data) {
                for (ps, pe) in find_element_spans(xml, "w:p") {
                    collect_placeholders_from_text(&paragraph_plain_text(&xml[ps..pe]), &mut placeholders);
                }
            }
        }
    }

    Ok(DocxMetadata {
        comments,
        revisions,
        paragraphs,
        placeholders: placeholders.into_iter().collect(),
        table_count: table_spans.len(),
        header_count,
        footer_count,
    })
}

pub fn inspect_docx_template(bytes: &[u8]) -> Result<TemplateInspectResult, BridgeError> {
    let meta = extract_docx_metadata(bytes)?;
    Ok(TemplateInspectResult {
        placeholders: meta.placeholders,
        paragraph_count: meta.paragraphs.len(),
        table_count: meta.table_count,
        header_count: meta.header_count,
        footer_count: meta.footer_count,
    })
}

fn first_run_rpr(p_xml: &str) -> String {
    for (rs, re) in find_element_spans(p_xml, "w:r") {
        let run = &p_xml[rs..re];
        if let Some((ps, pe)) = find_element_spans(run, "w:rPr").into_iter().next() {
            return run[ps..pe].to_owned();
        }
    }
    String::new()
}

fn build_text_run(text: &str, rpr: &str) -> String {
    let mut out = String::from("<w:r>");
    out.push_str(rpr);
    let lines: Vec<&str> = text.split('\n').collect();
    for (idx, line) in lines.iter().enumerate() {
        if idx > 0 {
            out.push_str("<w:br/>");
        }
        out.push_str("<w:t xml:space=\"preserve\">");
        out.push_str(&xml_escape(line));
        out.push_str("</w:t>");
    }
    out.push_str("</w:r>");
    out
}

fn rebuild_paragraph_with_text(p_xml: &str, new_text: &str) -> String {
    let Some(gt) = p_xml.find('>') else {
        return p_xml.to_owned();
    };
    let open_tag = &p_xml[..=gt];
    if open_tag.ends_with("/>") {
        let prefix = open_tag.trim_end_matches("/>");
        return format!("{prefix}>{}</w:p>", build_text_run(new_text, ""));
    }
    let ppr =
        find_element_spans(p_xml, "w:pPr").into_iter().next().map(|(s, e)| p_xml[s..e].to_owned()).unwrap_or_default();
    let rpr = first_run_rpr(p_xml);
    format!("{open_tag}{ppr}{}</w:p>", build_text_run(new_text, &rpr))
}

fn normalize_ws(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Surgically updates targeted `<w:p>` paragraphs in `word/document.xml` while keeping styles, headers, footers, and tables intact.
pub fn patch_docx_paragraphs(bytes: &[u8], patches: &[DocxParagraphPatch]) -> Result<Vec<u8>, BridgeError> {
    if patches.is_empty() {
        return Err(BridgeError::BadRequest("at least one paragraph patch is required".into()));
    }
    let mut entries = read_zip_entries(bytes)?;
    let doc_idx = entries
        .iter()
        .position(|(name, _)| name == "word/document.xml")
        .ok_or_else(|| BridgeError::BadRequest("missing word/document.xml".into()))?;
    let doc_xml = String::from_utf8(entries[doc_idx].1.clone())
        .map_err(|_| BridgeError::BadRequest("word/document.xml is not valid UTF-8".into()))?;

    let spans = find_element_spans(&doc_xml, "w:p");
    let mut patch_map: HashMap<usize, &DocxParagraphPatch> = HashMap::new();
    for patch in patches {
        let Some(&(ps, pe)) = spans.get(patch.paragraph_index) else {
            return Err(BridgeError::BadRequest(format!(
                "paragraph index {} out of range ({} paragraphs)",
                patch.paragraph_index,
                spans.len()
            )));
        };
        if let Some(expected) = patch.expected_old_text.as_deref() {
            let current = paragraph_plain_text(&doc_xml[ps..pe]);
            if normalize_ws(&current) != normalize_ws(expected) {
                return Err(BridgeError::Conflict(
                    "paragraph changed on disk since it was opened; reload and review before patching".into(),
                ));
            }
        }
        patch_map.insert(patch.paragraph_index, patch);
    }

    let mut rebuilt = String::with_capacity(doc_xml.len() + 256);
    let mut cursor = 0;
    for (idx, &(ps, pe)) in spans.iter().enumerate() {
        if ps < cursor {
            // Nested paragraph already handled inside an outer patched paragraph.
            continue;
        }
        rebuilt.push_str(&doc_xml[cursor..ps]);
        if let Some(patch) = patch_map.get(&idx) {
            rebuilt.push_str(&rebuild_paragraph_with_text(&doc_xml[ps..pe], &patch.new_text));
        } else {
            rebuilt.push_str(&doc_xml[ps..pe]);
        }
        cursor = pe;
    }
    rebuilt.push_str(&doc_xml[cursor..]);
    entries[doc_idx].1 = rebuilt.into_bytes();
    write_zip_entries(&entries)
}

fn collect_direct_t_spans(p_xml: &str) -> Vec<(usize, usize)> {
    // Collect `<w:t>` spans belonging directly to this `<w:p>`, skipping nested `<w:txbxContent>` / `<w:del>`.
    let mut excluded: Vec<(usize, usize)> = Vec::new();
    excluded.extend(find_element_spans(p_xml, "w:txbxContent"));
    excluded.extend(find_element_spans(p_xml, "w:del"));
    find_element_spans(p_xml, "w:t")
        .into_iter()
        .filter(|&(ts, te)| !excluded.iter().any(|&(xs, xe)| ts >= xs && te <= xe))
        .collect()
}

struct TSegment {
    tag_start: usize,
    tag_end: usize,
    text_start: usize,
    text_end: usize,
    plain: String,
}

fn replace_placeholders_in_paragraph(p_xml: &str, values: &HashMap<String, String>, replaced: &mut usize) -> String {
    let t_spans = collect_direct_t_spans(p_xml);
    if t_spans.is_empty() {
        return p_xml.to_owned();
    }

    let mut segments = Vec::with_capacity(t_spans.len());
    let mut full_text = String::new();
    for (ts, te) in t_spans {
        let elem = &p_xml[ts..te];
        let plain = if let Some(gt) = elem.find('>') {
            let inner_end = elem.rfind("</").unwrap_or(elem.len());
            if gt + 1 < inner_end { xml_unescape(&elem[gt + 1..inner_end]) } else { String::new() }
        } else {
            String::new()
        };
        let text_start = full_text.len();
        full_text.push_str(&plain);
        let text_end = full_text.len();
        segments.push(TSegment { tag_start: ts, tag_end: te, text_start, text_end, plain });
    }

    if !PLACEHOLDER_RE.is_match(&full_text) {
        return p_xml.to_owned();
    }

    let mut replacements: Vec<(usize, usize, String)> = Vec::new();
    for caps in PLACEHOLDER_RE.captures_iter(&full_text) {
        let Some(whole) = caps.get(0) else { continue };
        let key = (1..=4).filter_map(|i| caps.get(i)).map(|m| m.as_str().trim()).find(|s| !s.is_empty()).unwrap_or("");
        if let Some(val) = values.get(key) {
            replacements.push((whole.start(), whole.end(), val.clone()));
            *replaced += 1;
        }
    }
    if replacements.is_empty() {
        return p_xml.to_owned();
    }

    // Rewrite each touched `<w:t>` tag in-place so `<w:pPr>`, `<w:rPr>`, `<w:drawing>`, `<w:pict>`, `<w:tab/>`, and `<w:txbxContent>` remain intact.
    let mut out = String::with_capacity(p_xml.len() + 64);
    let mut cursor = 0;
    for seg in &segments {
        let overlapping: Vec<&(usize, usize, String)> =
            replacements.iter().filter(|&&(ms, me, _)| ms < seg.text_end && me > seg.text_start).collect();
        if overlapping.is_empty() {
            continue;
        }

        let mut next_plain = String::new();
        let mut local_cursor = 0;
        for &&(ms, me, ref val) in &overlapping {
            let rel_start = ms.saturating_sub(seg.text_start).min(seg.plain.len());
            let rel_end = me.saturating_sub(seg.text_start).min(seg.plain.len());
            if rel_start > local_cursor {
                next_plain.push_str(&seg.plain[local_cursor..rel_start]);
            }
            if ms >= seg.text_start && ms < seg.text_end {
                next_plain.push_str(val);
            }
            local_cursor = local_cursor.max(rel_end);
        }
        if local_cursor < seg.plain.len() {
            next_plain.push_str(&seg.plain[local_cursor..]);
        }

        out.push_str(&p_xml[cursor..seg.tag_start]);
        let _ = write!(out, "<w:t xml:space=\"preserve\">{}</w:t>", xml_escape(&next_plain));
        cursor = seg.tag_end;
    }
    out.push_str(&p_xml[cursor..]);
    out
}

fn replace_placeholders_in_xml(xml: &str, values: &HashMap<String, String>, replaced: &mut usize) -> String {
    // First recurse into nested `<w:txbxContent>` blocks if present, then patch direct `<w:p>` elements.
    let txbx_spans = find_element_spans(xml, "w:txbxContent");
    let xml_with_txbx = if txbx_spans.is_empty() {
        xml.to_owned()
    } else {
        let mut buf = String::with_capacity(xml.len() + 64);
        let mut cursor = 0;
        for (xs, xe) in txbx_spans {
            if xs < cursor {
                continue;
            }
            buf.push_str(&xml[cursor..xs]);
            let block = &xml[xs..xe];
            if let Some(gt) = block.find('>')
                && let Some(close) = block.rfind("</w:txbxContent>")
                && gt < close
            {
                buf.push_str(&block[..=gt]);
                buf.push_str(&replace_placeholders_in_xml(&block[gt + 1..close], values, replaced));
                buf.push_str(&block[close..]);
            } else {
                buf.push_str(block);
            }
            cursor = xe;
        }
        buf.push_str(&xml[cursor..]);
        buf
    };

    let p_spans = find_element_spans(&xml_with_txbx, "w:p");
    if p_spans.is_empty() {
        return xml_with_txbx;
    }
    let mut out = String::with_capacity(xml_with_txbx.len() + 256);
    let mut cursor = 0;
    for &(ps, pe) in &p_spans {
        if ps < cursor {
            continue;
        }
        out.push_str(&xml_with_txbx[cursor..ps]);
        out.push_str(&replace_placeholders_in_paragraph(&xml_with_txbx[ps..pe], values, replaced));
        cursor = pe;
    }
    out.push_str(&xml_with_txbx[cursor..]);
    out
}

pub fn fill_docx_template(
    bytes: &[u8],
    values: &HashMap<String, String>,
) -> Result<(Vec<u8>, TemplateFillReport), BridgeError> {
    let mut entries = read_zip_entries(bytes)?;
    let mut replaced_count = 0_usize;
    for (name, data) in &mut entries {
        if name == "word/document.xml" || is_header_or_footer(name) {
            let xml = String::from_utf8(data.clone())
                .map_err(|_| BridgeError::BadRequest(format!("{name} is not valid UTF-8")))?;
            let updated = replace_placeholders_in_xml(&xml, values, &mut replaced_count);
            *data = updated.into_bytes();
        }
    }
    let filled = write_zip_entries(&entries)?;
    let meta = extract_docx_metadata(&filled)?;
    Ok((filled, TemplateFillReport { replaced_count, unfilled_placeholders: meta.placeholders }))
}

pub fn inspect_docx_layout(bytes: &[u8]) -> Result<Vec<DocxLayoutIssue>, BridgeError> {
    let entries = read_zip_entries(bytes)?;
    let doc_xml = find_entry_text(&entries, "word/document.xml")
        .ok_or_else(|| BridgeError::BadRequest("missing word/document.xml".into()))?;
    let meta = extract_docx_metadata(bytes)?;
    let mut issues = Vec::new();

    if !meta.placeholders.is_empty() {
        issues.push(DocxLayoutIssue {
            severity: "warning".into(),
            page: None,
            code: "unfilled_placeholders".into(),
            message: format!("Unfilled placeholders remaining: {}", meta.placeholders.join(", ")),
        });
    }

    // Detect consecutive manual page breaks or trailing empty paragraphs that produce blank pages.
    let explicit_breaks = doc_xml.matches("w:type=\"page\"").count();
    let empty_runs = meta.paragraphs.windows(4).filter(|w| w.iter().all(|p| p.text.trim().is_empty())).count();
    if empty_runs > 0 {
        issues.push(DocxLayoutIssue {
            severity: "warning".into(),
            page: None,
            code: "consecutive_blank_paragraphs".into(),
            message: format!(
                "Found {empty_runs} runs of 4+ consecutive blank paragraphs that may cause blank gaps or extra pages."
            ),
        });
    }
    if explicit_breaks > 0 && meta.paragraphs.last().is_some_and(|p| p.text.trim().is_empty()) {
        issues.push(DocxLayoutIssue {
            severity: "warning".into(),
            page: None,
            code: "trailing_blank_paragraph".into(),
            message: "Document ends with an empty paragraph after page breaks, which can leave a blank final page."
                .into(),
        });
    }

    // Check tables with >= 7 columns or fixed grid widths beyond ~9500 dxa (typical A4 usable width).
    for (idx, (ts, te)) in find_element_spans(&doc_xml, "w:tbl").into_iter().enumerate() {
        let tbl = &doc_xml[ts..te];
        let cols = tbl.matches("<w:gridCol").count();
        if cols >= 7 {
            issues.push(DocxLayoutIssue {
                severity: "warning".into(),
                page: None,
                code: "wide_table".into(),
                message: format!("Table #{} has {} columns and may overflow portrait page margins.", idx + 1, cols),
            });
        }
    }

    Ok(issues)
}

pub fn docx_paragraphs_snapshot(bytes: &[u8]) -> Result<String, BridgeError> {
    let meta = extract_docx_metadata(bytes)?;
    Ok(meta.paragraphs.into_iter().map(|p| p.text).collect::<Vec<_>>().join("\n"))
}

fn push_inline_runs(out: &mut String, line: &str) {
    let mut rest = line;
    while !rest.is_empty() {
        let bold_pos = rest.find("**").and_then(|s| rest[s + 2..].find("**").filter(|&l| l > 0).map(|l| (s, l)));
        let code_pos = rest.find('`').and_then(|s| rest[s + 1..].find('`').filter(|&l| l > 0).map(|l| (s, l)));
        let italic_pos = rest
            .find('*')
            .filter(|&s| !rest[s..].starts_with("**"))
            .and_then(|s| rest[s + 1..].find('*').filter(|&l| l > 0).map(|l| (s, l)));

        let earliest = [
            bold_pos.map(|(s, l)| (s, l, 'b')),
            code_pos.map(|(s, l)| (s, l, 'c')),
            italic_pos.map(|(s, l)| (s, l, 'i')),
        ]
        .into_iter()
        .flatten()
        .min_by_key(|&(s, _, _)| s);

        let Some((start, len, kind)) = earliest else {
            let _ = write!(out, "<w:r><w:t xml:space=\"preserve\">{}</w:t></w:r>", xml_escape(rest));
            break;
        };
        if start > 0 {
            let _ = write!(out, "<w:r><w:t xml:space=\"preserve\">{}</w:t></w:r>", xml_escape(&rest[..start]));
        }
        match kind {
            'b' => {
                let inner = &rest[start + 2..start + 2 + len];
                let _ = write!(
                    out,
                    "<w:r><w:rPr><w:b/></w:rPr><w:t xml:space=\"preserve\">{}</w:t></w:r>",
                    xml_escape(inner)
                );
                rest = &rest[start + 4 + len..];
            }
            'c' => {
                let inner = &rest[start + 1..start + 1 + len];
                let _ = write!(
                    out,
                    "<w:r><w:rPr><w:rFonts w:ascii=\"Menlo\" w:hAnsi=\"Menlo\"/><w:shd w:val=\"clear\" w:fill=\"F4F4F5\"/></w:rPr><w:t xml:space=\"preserve\">{}</w:t></w:r>",
                    xml_escape(inner)
                );
                rest = &rest[start + 2 + len..];
            }
            _ => {
                let inner = &rest[start + 1..start + 1 + len];
                let _ = write!(
                    out,
                    "<w:r><w:rPr><w:i/></w:rPr><w:t xml:space=\"preserve\">{}</w:t></w:r>",
                    xml_escape(inner)
                );
                rest = &rest[start + 2 + len..];
            }
        }
    }
}

fn is_md_table_sep(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.starts_with('|') && trimmed.contains('-') && trimmed.chars().all(|c| "|:- \t".contains(c))
}

fn parse_md_table_row(line: &str) -> Vec<String> {
    let trimmed = line.trim().trim_matches('|');
    trimmed.split('|').map(|c| c.trim().to_owned()).collect()
}

fn parse_ordered_list_item(trimmed: &str) -> Option<(&str, &str)> {
    let dot = trimmed.find(". ")?;
    if dot == 0 || dot > 4 || !trimmed[..dot].bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((&trimmed[..dot], trimmed[dot + 2..].trim()))
}

/// Converts Markdown / plain UTF-8 text into a cleanly formatted A4 `.docx` archive.
pub fn markdown_to_docx(title: &str, markdown: &str) -> Result<Vec<u8>, BridgeError> {
    let mut body = String::new();
    let lines: Vec<&str> = markdown.lines().collect();
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        if trimmed.is_empty() {
            body.push_str("<w:p/>");
            i += 1;
            continue;
        }
        if trimmed == "---pagebreak---" || trimmed == "\u{000c}" {
            body.push_str("<w:p><w:r><w:br w:type=\"page\"/></w:r></w:p>");
            i += 1;
            continue;
        }
        if trimmed == "---" || trimmed == "***" {
            body.push_str("<w:p><w:pPr><w:pBdr><w:bottom w:val=\"single\" w:sz=\"6\" w:space=\"4\" w:color=\"E4E4E7\"/></w:pBdr></w:pPr></w:p>");
            i += 1;
            continue;
        }
        if trimmed.starts_with("```") {
            let mut code_lines = Vec::new();
            i += 1;
            while i < lines.len() && !lines[i].trim().starts_with("```") {
                code_lines.push(lines[i]);
                i += 1;
            }
            if i < lines.len() {
                i += 1;
            }
            body.push_str(
                "<w:p><w:pPr><w:shd w:val=\"clear\" w:fill=\"F4F4F5\"/><w:ind w:left=\"180\" w:right=\"180\"/></w:pPr>",
            );
            body.push_str(&build_text_run(
                &code_lines.join("\n"),
                "<w:rPr><w:rFonts w:ascii=\"Menlo\" w:hAnsi=\"Menlo\"/><w:sz w:val=\"19\"/></w:rPr>",
            ));
            body.push_str("</w:p>");
            continue;
        }

        // Markdown pipe table block.
        if trimmed.starts_with('|') && i + 1 < lines.len() && is_md_table_sep(lines[i + 1]) {
            let mut rows = vec![parse_md_table_row(trimmed)];
            i += 2;
            while i < lines.len() && lines[i].trim().starts_with('|') {
                rows.push(parse_md_table_row(lines[i]));
                i += 1;
            }
            let cols = rows.iter().map(Vec::len).max().unwrap_or(1).max(1);
            let col_w = 9000 / cols;
            body.push_str("<w:tbl><w:tblPr><w:tblW w:w=\"9000\" w:type=\"dxa\"/><w:tblBorders>");
            for border in ["top", "left", "bottom", "right", "insideH", "insideV"] {
                let _ = write!(body, "<w:{border} w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>");
            }
            body.push_str("</w:tblBorders></w:tblPr>");
            for (r_idx, row) in rows.iter().enumerate() {
                body.push_str("<w:tr>");
                for c_idx in 0..cols {
                    let cell = row.get(c_idx).map_or("", String::as_str);
                    let _ = write!(body, "<w:tc><w:tcPr><w:tcW w:w=\"{col_w}\" w:type=\"dxa\"/></w:tcPr><w:p>");
                    if r_idx == 0 {
                        let _ = write!(
                            body,
                            "<w:r><w:rPr><w:b/></w:rPr><w:t xml:space=\"preserve\">{}</w:t></w:r>",
                            xml_escape(cell)
                        );
                    } else {
                        push_inline_runs(&mut body, cell);
                    }
                    body.push_str("</w:p></w:tc>");
                }
                body.push_str("</w:tr>");
            }
            body.push_str("</w:tbl>");
            continue;
        }

        if let Some(h1) = trimmed.strip_prefix("# ") {
            let _ = write!(
                body,
                "<w:p><w:pPr><w:pStyle w:val=\"Heading1\"/></w:pPr><w:r><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>",
                xml_escape(h1.trim())
            );
        } else if let Some(h2) = trimmed.strip_prefix("## ") {
            let _ = write!(
                body,
                "<w:p><w:pPr><w:pStyle w:val=\"Heading2\"/></w:pPr><w:r><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>",
                xml_escape(h2.trim())
            );
        } else if let Some(h3) = trimmed.strip_prefix("### ") {
            let _ = write!(
                body,
                "<w:p><w:pPr><w:pStyle w:val=\"Heading3\"/></w:pPr><w:r><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>",
                xml_escape(h3.trim())
            );
        } else if let Some(quote) = trimmed.strip_prefix("> ") {
            body.push_str("<w:p><w:pPr><w:pBdr><w:left w:val=\"single\" w:sz=\"18\" w:space=\"8\" w:color=\"CBD5E1\"/></w:pBdr><w:shd w:val=\"clear\" w:fill=\"F8FAFC\"/><w:ind w:left=\"280\"/></w:pPr>");
            push_inline_runs(&mut body, quote.trim());
            body.push_str("</w:p>");
        } else if let Some(bullet) = trimmed.strip_prefix("- ").or_else(|| trimmed.strip_prefix("* ")) {
            body.push_str("<w:p><w:pPr><w:ind w:left=\"360\"/></w:pPr><w:r><w:t xml:space=\"preserve\">• </w:t></w:r>");
            push_inline_runs(&mut body, bullet.trim());
            body.push_str("</w:p>");
        } else if let Some((num, item)) = parse_ordered_list_item(trimmed) {
            let _ = write!(
                body,
                "<w:p><w:pPr><w:ind w:left=\"360\"/></w:pPr><w:r><w:t xml:space=\"preserve\">{}. </w:t></w:r>",
                xml_escape(num)
            );
            push_inline_runs(&mut body, item);
            body.push_str("</w:p>");
        } else {
            body.push_str("<w:p>");
            push_inline_runs(&mut body, trimmed);
            body.push_str("</w:p>");
        }
        i += 1;
    }

    let content_types = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-officedocument.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
  <Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/>
  <Override PartName="/word/footer1.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.footer+xml"/>
</Types>"#;

    let root_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;

    let doc_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/footer" Target="footer1.xml"/>
</Relationships>"#;

    let footer_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:ftr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:p>
    <w:pPr><w:jc w:val="right"/></w:pPr>
    <w:r><w:rPr><w:color w:val="71717A"/><w:sz w:val="18"/></w:rPr><w:t xml:space="preserve">{} · </w:t></w:r>
    <w:r><w:fldChar w:fldCharType="begin"/></w:r>
    <w:r><w:instrText xml:space="preserve"> PAGE </w:instrText></w:r>
    <w:r><w:fldChar w:fldCharType="separate"/></w:r>
    <w:r><w:rPr><w:color w:val="71717A"/><w:sz w:val="18"/></w:rPr><w:t>1</w:t></w:r>
    <w:r><w:fldChar w:fldCharType="end"/></w:r>
    <w:r><w:rPr><w:color w:val="71717A"/><w:sz w:val="18"/></w:rPr><w:t xml:space="preserve"> / </w:t></w:r>
    <w:r><w:fldChar w:fldCharType="begin"/></w:r>
    <w:r><w:instrText xml:space="preserve"> NUMPAGES </w:instrText></w:r>
    <w:r><w:fldChar w:fldCharType="separate"/></w:r>
    <w:r><w:rPr><w:color w:val="71717A"/><w:sz w:val="18"/></w:rPr><w:t>1</w:t></w:r>
    <w:r><w:fldChar w:fldCharType="end"/></w:r>
  </w:p>
</w:ftr>"#,
        xml_escape(title)
    );

    let styles_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:docDefaults><w:rPrDefault><w:rPr><w:rFonts w:ascii="Calibri" w:eastAsia="PingFang SC" w:hAnsi="Calibri"/><w:sz w:val="22"/><w:szCs w:val="22"/></w:rPr></w:rPrDefault><w:pPrDefault><w:pPr><w:spacing w:after="120" w:line="300" w:lineRule="auto"/></w:pPr></w:pPrDefault></w:docDefaults>
  <w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style>
  <w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:pPr><w:spacing w:before="240" w:after="120"/></w:pPr><w:rPr><w:b/><w:sz w:val="36"/></w:rPr></w:style>
  <w:style w:type="paragraph" w:styleId="Heading2"><w:name w:val="heading 2"/><w:pPr><w:spacing w:before="200" w:after="100"/></w:pPr><w:rPr><w:b/><w:sz w:val="28"/></w:rPr></w:style>
  <w:style w:type="paragraph" w:styleId="Heading3"><w:name w:val="heading 3"/><w:pPr><w:spacing w:before="160" w:after="80"/></w:pPr><w:rPr><w:b/><w:sz w:val="24"/></w:rPr></w:style>
</w:styles>"#;

    let document_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <w:body>{body}<w:sectPr><w:footerReference w:type="default" r:id="rId2"/><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr></w:body>
</w:document>"#
    );

    write_zip_entries(&[
        ("[Content_Types].xml".into(), content_types.as_bytes().to_vec()),
        ("_rels/.rels".into(), root_rels.as_bytes().to_vec()),
        ("word/_rels/document.xml.rels".into(), doc_rels.as_bytes().to_vec()),
        ("word/styles.xml".into(), styles_xml.as_bytes().to_vec()),
        ("word/footer1.xml".into(), footer_xml.into_bytes()),
        ("word/document.xml".into(), document_xml.into_bytes()),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_docx(doc_xml: &str, comments_xml: Option<&str>, header_xml: Option<&str>) -> Vec<u8> {
        let mut entries = vec![
            ("word/document.xml".to_owned(), doc_xml.as_bytes().to_vec()),
            ("word/styles.xml".to_owned(), b"<w:styles/>".to_vec()),
        ];
        if let Some(c) = comments_xml {
            entries.push(("word/comments.xml".to_owned(), c.as_bytes().to_vec()));
        }
        if let Some(h) = header_xml {
            entries.push(("word/header1.xml".to_owned(), h.as_bytes().to_vec()));
        }
        write_zip_entries(&entries).unwrap()
    }

    #[test]
    fn extracts_comments_revisions_and_split_placeholders() {
        let doc = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>
            <w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Contract for </w:t></w:r><w:r><w:rPr><w:b/></w:rPr><w:t>{{</w:t></w:r><w:r><w:t>client_name}}</w:t></w:r></w:p>
            <w:p><w:ins w:id="1" w:author="Alice" w:date="2026-12-01T10:00:00Z"><w:r><w:t>Added clause</w:t></w:r></w:ins><w:del w:id="2" w:author="Bob"><w:r><w:delText>Old clause</w:delText></w:r></w:del></w:p>
        </w:body></w:document>"#;
        let comments = r#"<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:comment w:id="10" w:author="Reviewer" w:date="2026-12-02"><w:p><w:r><w:t>Check indemnity cap</w:t></w:r></w:p></w:comment></w:comments>"#;
        let header = r#"<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:p><w:r><w:t>Doc ID: 【doc_id】</w:t></w:r></w:p></w:hdr>"#;

        let bytes = make_docx(doc, Some(comments), Some(header));
        let meta = extract_docx_metadata(&bytes).unwrap();
        assert_eq!(meta.comments.len(), 1);
        assert_eq!(meta.comments[0].author, "Reviewer");
        assert_eq!(meta.comments[0].text, "Check indemnity cap");
        assert_eq!(meta.revisions.len(), 2);
        assert_eq!(meta.revisions[0].kind, "insert");
        assert_eq!(meta.revisions[0].text, "Added clause");
        assert_eq!(meta.revisions[1].kind, "delete");
        assert_eq!(meta.revisions[1].text, "Old clause");
        assert_eq!(meta.placeholders, vec!["client_name", "doc_id"]);
        assert_eq!(meta.paragraphs.len(), 2);
        assert_eq!(meta.paragraphs[0].style.as_deref(), Some("Heading1"));
    }

    #[test]
    fn patches_single_paragraph_preserving_styles_and_other_paragraphs() {
        let doc = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>
            <w:p><w:pPr><w:pStyle w:val="Title"/></w:pPr><w:r><w:rPr><w:b/></w:rPr><w:t>Original Title</w:t></w:r></w:p>
            <w:p><w:r><w:t>Second paragraph stays intact</w:t></w:r></w:p>
        </w:body></w:document>"#;
        let bytes = make_docx(doc, None, Some("<w:hdr><w:p><w:r><w:t>Keep Header</w:t></w:r></w:p></w:hdr>"));
        let patched = patch_docx_paragraphs(
            &bytes,
            &[DocxParagraphPatch {
                paragraph_index: 0,
                expected_old_text: Some("Original Title".into()),
                new_text: "Updated Title".into(),
            }],
        )
        .unwrap();

        let meta = extract_docx_metadata(&patched).unwrap();
        assert_eq!(meta.paragraphs[0].text, "Updated Title");
        assert_eq!(meta.paragraphs[0].style.as_deref(), Some("Title"));
        assert_eq!(meta.paragraphs[1].text, "Second paragraph stays intact");
        assert_eq!(meta.header_count, 1);

        let entries = read_zip_entries(&patched).unwrap();
        let updated_xml = find_entry_text(&entries, "word/document.xml").unwrap();
        assert!(updated_xml.contains("<w:b/>"), "run bold formatting preserved");
    }

    #[test]
    fn fills_split_placeholders_and_reports_unfilled() {
        let doc = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>
            <w:p><w:r><w:t>Party: {{</w:t></w:r><w:r><w:t>party_a}}</w:t></w:r><w:r><w:t>, Amount: {{amount}}</w:t></w:r></w:p>
        </w:body></w:document>"#;
        let bytes = make_docx(doc, None, Some("<w:hdr><w:p><w:r><w:t>{{party_a}}</w:t></w:r></w:p></w:hdr>"));
        let values = HashMap::from([("party_a".to_owned(), "Acme Corp".to_owned())]);
        let (filled, report) = fill_docx_template(&bytes, &values).unwrap();
        assert_eq!(report.replaced_count, 2);
        assert_eq!(report.unfilled_placeholders, vec!["amount"]);

        let meta = extract_docx_metadata(&filled).unwrap();
        assert_eq!(meta.paragraphs[0].text, "Party: Acme Corp, Amount: {{amount}}");
    }

    #[test]
    fn fills_split_placeholders_preserving_red_header_drawings_and_textboxes() {
        let doc = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>
            <w:p><w:r><w:drawing><w:inline/></w:drawing></w:r><w:r><w:rPr><w:color w:val="CC0000"/></w:rPr><w:t>{{发文</w:t></w:r><w:r><w:rPr><w:color w:val="CC0000"/></w:rPr><w:t>机关}}</w:t></w:r><w:r><w:pict><w:txbxContent><w:p><w:r><w:t>文号：【文号】</w:t></w:r></w:p></w:txbxContent></w:pict></w:r></w:p>
        </w:body></w:document>"#;
        let bytes = make_docx(doc, None, None);
        let values = HashMap::from([
            ("发文机关".to_owned(), "某市政府办公厅".to_owned()),
            ("文号".to_owned(), "〔2026〕12号".to_owned()),
        ]);
        let (filled, report) = fill_docx_template(&bytes, &values).unwrap();
        assert_eq!(report.replaced_count, 2);
        assert!(report.unfilled_placeholders.is_empty());

        let entries = read_zip_entries(&filled).unwrap();
        let xml = find_entry_text(&entries, "word/document.xml").unwrap();
        assert!(xml.contains("<w:drawing><w:inline/></w:drawing>"), "drawing preserved");
        assert!(xml.contains("w:val=\"CC0000\""), "red-header run color preserved");
        assert!(xml.contains("某市政府办公厅"), "split placeholder replaced");
        assert!(xml.contains("文号：〔2026〕12号"), "nested textbox placeholder replaced");
    }

    #[test]
    fn markdown_to_docx_creates_valid_archive() {
        let bytes = markdown_to_docx(
            "Brief",
            "# 标题\n\n> 引用摘要\n\n1. 第一项\n- 无序项 *斜体* `code`\n\n正文 **加粗**\n\n```\nlet x = 1;\n```\n\n| 列1 | 列2 |\n| --- | --- |\n| A | B |\n",
        )
        .unwrap();
        let meta = extract_docx_metadata(&bytes).unwrap();
        assert!(meta.paragraphs.iter().any(|p| p.text == "标题"));
        assert!(meta.paragraphs.iter().any(|p| p.text.contains("引用摘要")));
        assert!(meta.paragraphs.iter().any(|p| p.text.contains("1. 第一项")));
        assert!(meta.paragraphs.iter().any(|p| p.text.contains("加粗")));
        assert_eq!(meta.table_count, 1);
        assert_eq!(meta.footer_count, 1);
    }

    #[test]
    fn fills_gbt9704_red_header_template_preserving_all_structural_elements() {
        // Synthetic GB/T 9704-2012 style official red-header fixture containing:
        // page borders (pgBorders), issuer emblem PNG + drawing, split red-header banner,
        // VML textbox (发文字号/签发人), header/footer with fields, body table, and 版记 table.
        let png_1x1: Vec<u8> = vec![
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00,
            0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53, 0xDE, 0x00, 0x00, 0x00,
            0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18,
            0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        let content_types = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Default Extension="png" ContentType="image/png"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
  <Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/>
  <Override PartName="/word/header1.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.header+xml"/>
  <Override PartName="/word/footer1.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.footer+xml"/>
</Types>"#;
        let root_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
        let doc_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdStyles" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
  <Relationship Id="rIdHdr1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/header" Target="header1.xml"/>
  <Relationship Id="rIdFtr1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/footer" Target="footer1.xml"/>
  <Relationship Id="rIdEmblem" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/emblem.png"/>
</Relationships>"#;
        let styles_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style>
  <w:style w:type="paragraph" w:styleId="RedHeaderBanner"><w:name w:val="RedHeaderBanner"/><w:pPr><w:jc w:val="center"/></w:pPr><w:rPr><w:rFonts w:eastAsia="方正小标宋简体"/><w:color w:val="CC0000"/><w:sz w:val="44"/></w:rPr></w:style>
  <w:style w:type="paragraph" w:styleId="DocTitle"><w:name w:val="DocTitle"/><w:pPr><w:jc w:val="center"/><w:spacing w:before="360" w:after="240"/></w:pPr><w:rPr><w:rFonts w:eastAsia="黑体"/><w:b/><w:sz w:val="44"/></w:rPr></w:style>
  <w:style w:type="paragraph" w:styleId="FangSongBody"><w:name w:val="FangSongBody"/><w:pPr><w:ind w:firstLine="640"/><w:spacing w:line="560" w:lineRule="exact"/></w:pPr><w:rPr><w:rFonts w:eastAsia="仿宋_GB2312"/><w:sz w:val="32"/></w:rPr></w:style>
  <w:style w:type="paragraph" w:styleId="BanJiText"><w:name w:val="BanJiText"/><w:rPr><w:rFonts w:eastAsia="仿宋_GB2312"/><w:sz w:val="24"/></w:rPr></w:style>
</w:styles>"#;
        let header_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:p><w:pPr><w:pBdr><w:bottom w:val="single" w:sz="4" w:space="1" w:color="CC0000"/></w:pBdr><w:jc w:val="right"/></w:pPr><w:r><w:rPr><w:sz w:val="20"/></w:rPr><w:t xml:space="preserve">密级：{{密级}} · 保密期限：{{保密期限}}</w:t></w:r></w:p>
</w:hdr>"#;
        let footer_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:ftr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:p><w:pPr><w:jc w:val="center"/></w:pPr><w:r><w:t xml:space="preserve">{{发文机关}} · 第 </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> PAGE </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t xml:space="preserve"> 页 / 共 </w:t></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> NUMPAGES </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t> 页</w:t></w:r></w:p>
</w:ftr>"#;
        let drawing_xml = r#"<w:drawing><wp:inline distT="0" distB="0" distL="0" distR="0"><wp:extent cx="685800" cy="685800"/><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:pic><pic:blipFill><a:blip r:embed="rIdEmblem"/></pic:blipFill></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing>"#;
        let body_tbl_pr = r#"<w:tblPr><w:tblW w:w="8840" w:type="dxa"/><w:tblBorders><w:top w:val="single" w:sz="6" w:color="000000"/><w:left w:val="single" w:sz="6" w:color="000000"/><w:bottom w:val="single" w:sz="6" w:color="000000"/><w:right w:val="single" w:sz="6" w:color="000000"/><w:insideH w:val="single" w:sz="4" w:color="000000"/><w:insideV w:val="single" w:sz="4" w:color="000000"/></w:tblBorders></w:tblPr><w:tblGrid><w:gridCol w:w="2800"/><w:gridCol w:w="6040"/></w:tblGrid>"#;
        let banji_tbl_pr = r#"<w:tblPr><w:tblW w:w="8840" w:type="dxa"/><w:tblBorders><w:top w:val="single" w:sz="12" w:color="000000"/><w:bottom w:val="single" w:sz="12" w:color="000000"/><w:insideH w:val="single" w:sz="4" w:color="000000"/></w:tblBorders></w:tblPr><w:tblGrid><w:gridCol w:w="8840"/></w:tblGrid>"#;
        let sect_pr = r#"<w:sectPr><w:headerReference w:type="default" r:id="rIdHdr1"/><w:footerReference w:type="default" r:id="rIdFtr1"/><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="2098" w:right="1474" w:bottom="1985" w:left="1588"/><w:pgBorders w:offsetFrom="page"><w:top w:val="single" w:sz="12" w:space="24" w:color="CC0000"/><w:left w:val="single" w:sz="12" w:space="24" w:color="CC0000"/><w:bottom w:val="single" w:sz="12" w:space="24" w:color="CC0000"/><w:right w:val="single" w:sz="12" w:space="24" w:color="CC0000"/></w:pgBorders></w:sectPr>"#;
        let doc_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture" xmlns:v="urn:schemas-microsoft-com:vml">
  <w:body>
    <w:p><w:pPr><w:pStyle w:val="RedHeaderBanner"/><w:pBdr><w:bottom w:val="single" w:sz="18" w:space="4" w:color="CC0000"/></w:pBdr></w:pPr><w:r>{drawing_xml}</w:r><w:r><w:rPr><w:color w:val="CC0000"/><w:sz w:val="44"/></w:rPr><w:t>{{{{发文</w:t></w:r><w:r><w:rPr><w:color w:val="CC0000"/><w:sz w:val="44"/></w:rPr><w:t>机关}}}}文件</w:t></w:r></w:p>
    <w:p><w:r><w:pict><v:shape id="RedDocBox" style="width:415pt;height:28pt"><v:textbox><w:txbxContent><w:p><w:pPr><w:jc w:val="center"/></w:pPr><w:r><w:rPr><w:rFonts w:eastAsia="仿宋_GB2312"/><w:sz w:val="32"/></w:rPr><w:t xml:space="preserve">发文字号：【文号】 签发人：{{{{签发人}}}}</w:t></w:r></w:p></w:txbxContent></v:textbox></v:shape></w:pict></w:r></w:p>
    <w:p><w:pPr><w:pStyle w:val="DocTitle"/></w:pPr><w:r><w:t>{{{{公文标题}}}}</w:t></w:r></w:p>
    <w:p><w:pPr><w:pStyle w:val="FangSongBody"/></w:pPr><w:r><w:t xml:space="preserve">主送：{{{{主送单位}}}}。{{{{正文摘要}}}}</w:t></w:r></w:p>
    <w:tbl>{body_tbl_pr}<w:tr><w:tc><w:p><w:r><w:t>承办部门</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>{{{{承办部门}}}}</w:t></w:r></w:p></w:tc></w:tr><w:tr><w:tc><w:p><w:r><w:t>联系人</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>{{{{联系人}}}}</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
    <w:tbl>{banji_tbl_pr}<w:tr><w:tc><w:p><w:pPr><w:pStyle w:val="BanJiText"/></w:pPr><w:r><w:t>抄送：{{{{抄送单位}}}}</w:t></w:r></w:p></w:tc></w:tr><w:tr><w:tc><w:p><w:pPr><w:pStyle w:val="BanJiText"/></w:pPr><w:r><w:t xml:space="preserve">印发机关：{{{{印发机关}}}} 印发日期：{{{{印发日期}}}}</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
    {sect_pr}
  </w:body>
</w:document>"#
        );

        let template_bytes = write_zip_entries(&[
            ("[Content_Types].xml".into(), content_types.as_bytes().to_vec()),
            ("_rels/.rels".into(), root_rels.as_bytes().to_vec()),
            ("word/_rels/document.xml.rels".into(), doc_rels.as_bytes().to_vec()),
            ("word/media/emblem.png".into(), png_1x1.clone()),
            ("word/styles.xml".into(), styles_xml.as_bytes().to_vec()),
            ("word/header1.xml".into(), header_xml.as_bytes().to_vec()),
            ("word/footer1.xml".into(), footer_xml.as_bytes().to_vec()),
            ("word/document.xml".into(), doc_xml.as_bytes().to_vec()),
        ])
        .unwrap();

        let inspected = inspect_docx_template(&template_bytes).unwrap();
        assert_eq!(inspected.table_count, 2);
        assert_eq!(inspected.header_count, 1);
        assert_eq!(inspected.footer_count, 1);
        assert_eq!(inspected.placeholders.len(), 13);

        let values = HashMap::from([
            ("密级".to_owned(), "公开".to_owned()),
            ("保密期限".to_owned(), "无".to_owned()),
            ("发文机关".to_owned(), "某省人民政府办公厅".to_owned()),
            ("文号".to_owned(), "某政办发〔2026〕18号".to_owned()),
            ("签发人".to_owned(), "张明".to_owned()),
            ("公文标题".to_owned(), "关于推进政务文书规范化的通知".to_owned()),
            ("主送单位".to_owned(), "各市人民政府".to_owned()),
            ("正文摘要".to_owned(), "现将有关事项通知如下。".to_owned()),
            ("承办部门".to_owned(), "政务公开处".to_owned()),
            ("联系人".to_owned(), "李华 010-55550100".to_owned()),
            ("抄送单位".to_owned(), "省办公厅档案室".to_owned()),
            ("印发机关".to_owned(), "某省人民政府办公厅".to_owned()),
            ("印发日期".to_owned(), "2026年12月17日".to_owned()),
        ]);

        let (filled_bytes, report) = fill_docx_template(&template_bytes, &values).unwrap();
        assert_eq!(report.replaced_count, 14);
        assert!(report.unfilled_placeholders.is_empty());

        let before_meta = extract_docx_metadata(&template_bytes).unwrap();
        let after_meta = extract_docx_metadata(&filled_bytes).unwrap();
        assert_eq!(after_meta.table_count, before_meta.table_count);
        assert_eq!(after_meta.header_count, before_meta.header_count);
        assert_eq!(after_meta.footer_count, before_meta.footer_count);
        assert_eq!(after_meta.paragraphs.len(), before_meta.paragraphs.len());
        for (before_p, after_p) in before_meta.paragraphs.iter().zip(after_meta.paragraphs.iter()) {
            assert_eq!(after_p.style, before_p.style, "paragraph style preserved at {}", before_p.index);
            assert_eq!(after_p.in_table, before_p.in_table, "table placement preserved at {}", before_p.index);
        }

        let entries = read_zip_entries(&filled_bytes).unwrap();
        // Media, styles, relationships, and content types are preserved byte-for-byte.
        assert_eq!(entries.iter().find(|(k, _)| k == "word/media/emblem.png").unwrap().1, png_1x1);
        assert_eq!(find_entry_text(&entries, "word/styles.xml").unwrap(), styles_xml);
        assert_eq!(find_entry_text(&entries, "word/_rels/document.xml.rels").unwrap(), doc_rels);
        assert_eq!(find_entry_text(&entries, "[Content_Types].xml").unwrap(), content_types);

        let filled_doc = find_entry_text(&entries, "word/document.xml").unwrap();
        let filled_hdr = find_entry_text(&entries, "word/header1.xml").unwrap();
        let filled_ftr = find_entry_text(&entries, "word/footer1.xml").unwrap();

        // Structural OOXML blocks stay byte-identical and unshifted.
        assert!(filled_doc.contains(drawing_xml), "issuer emblem drawing preserved");
        assert!(filled_doc.contains(body_tbl_pr), "body table properties & grid preserved");
        assert!(filled_doc.contains(banji_tbl_pr), "版记 double-border table properties preserved");
        assert!(filled_doc.contains(sect_pr), "page borders (pgBorders), margins, and header/footer refs preserved");
        assert!(
            filled_doc
                .contains(r#"<w:pBdr><w:bottom w:val="single" w:sz="18" w:space="4" w:color="CC0000"/></w:pBdr>"#)
        );
        assert!(
            filled_doc
                .contains(r#"<v:shape id="RedDocBox" style="width:415pt;height:28pt"><v:textbox><w:txbxContent>"#)
        );

        // All placeholders in banner, textbox, body, body table, 版记, header, and footer are filled.
        assert!(filled_doc.contains("某省人民政府办公厅"));
        assert!(filled_doc.contains("发文字号：某政办发〔2026〕18号 签发人：张明"));
        assert!(filled_doc.contains("关于推进政务文书规范化的通知"));
        assert!(filled_doc.contains("主送：各市人民政府。现将有关事项通知如下。"));
        assert!(filled_doc.contains("政务公开处"));
        assert!(filled_doc.contains("李华 010-55550100"));
        assert!(filled_doc.contains("抄送：省办公厅档案室"));
        assert!(filled_doc.contains("印发机关：某省人民政府办公厅 印发日期：2026年12月17日"));

        assert!(filled_hdr.contains("密级：公开 · 保密期限：无"));
        assert!(filled_hdr.contains(r#"<w:bottom w:val="single" w:sz="4" w:space="1" w:color="CC0000"/>"#));
        assert!(filled_ftr.contains("某省人民政府办公厅 · 第 "));
        assert!(filled_ftr.contains("NUMPAGES"));
    }
}
