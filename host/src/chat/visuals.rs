//! Native inline visual cards (`codync-visual` fenced blocks) for agent replies.
//! Validates card payloads against a strict schema, sanitizes URLs, generates deterministic plain-text
//! fallbacks for iOS/older clients, and preserves any invalid or oversized blocks verbatim as code blocks.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;

/// Maximum UTF-8 byte size of a single ```` ```codync-visual ```` JSON payload (24 KiB).
pub const MAX_CARD_JSON_BYTES: usize = 24 * 1024;
/// Maximum number of visual cards extracted from one message.
pub const MAX_CARDS_PER_MESSAGE: usize = 4;

/// Concise system-prompt instructions for automatic inline visual cards and live HTML canvases.
pub const BRIEF: &str = "Visuals: when visual structure clarifies your answer, automatically embed a fenced \
```codync-visual``` JSON card—no user command needed (`\"version\": 1`, <= 24 KiB each, max 4 cards/message; \
plain-text fallbacks are generated automatically): \
- `compare` (multi-option tradeoffs, 2-4 columns, 1-12 rows): `columns:[{label,sub?,url?}]`, \
`rows:[{label,values,best?,amounts?}]`, optional `winner`, `verdict`, `note`. \
- `diagram` (flows/architecture/state, 1-20 nodes, <=32 edges): `nodes:[{id,label,detail?}]`, \
`edges:[{from,to,label?}]`, optional `note`. \
- `metrics` (KPIs/status overview): optional `status:{label,tone:\"neutral|good|warn|bad\"}`, plus \
`stats:[{label,value,sub?}]` (1-6) and/or `items:[{label,value,copy?,strong?}]` (1-16), optional `note`. \
- `pick` (structured choices for the user to click & reply, 1-12 options): \
`options:[{id,label,sub?,badge?,value?}]`, optional `question`, `multiple`, `allowCustom`, `note`. \
Every card requires `version: 1`, `type`, and `title` (`url` accepts only `https://`, `http://`, or `codync-preview:`). \
For multi-chart dashboards, reports over one screen, or custom interactive prototypes, write a self-contained \
single-file HTML page and deliver it via `publish_artifact` instead. \
Don't overuse visual cards for simple Q&A, short prose, or one-line replies.";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum BubbleVisualCard {
    Compare(VisualCompareCard),
    Diagram(VisualDiagramCard),
    Metrics(VisualMetricsCard),
    Pick(VisualPickCard),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisualCompareCard {
    pub version: u8,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub winner: Option<usize>,
    pub columns: Vec<VisualCompareColumn>,
    pub rows: Vec<VisualCompareRow>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisualCompareColumn {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisualCompareRow {
    pub label: String,
    pub values: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub best: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amounts: Option<Vec<f64>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisualDiagramCard {
    pub version: u8,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub nodes: Vec<VisualDiagramNode>,
    pub edges: Vec<VisualDiagramEdge>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisualDiagramNode {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisualDiagramEdge {
    pub from: String,
    pub to: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum VisualMetricTone {
    Neutral,
    Good,
    Warn,
    Bad,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisualMetricStatus {
    pub label: String,
    pub tone: VisualMetricTone,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisualMetricStat {
    pub label: String,
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisualMetricItem {
    pub label: String,
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strong: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisualMetricsCard {
    pub version: u8,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<VisualMetricStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<Vec<VisualMetricStat>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<Vec<VisualMetricItem>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisualPickOption {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub badge: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisualPickCard {
    pub version: u8,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub multiple: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_custom: Option<bool>,
    pub options: Vec<VisualPickOption>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExtractedVisuals {
    pub text: String,
    pub visuals: Vec<BubbleVisualCard>,
    pub fallback_only: bool,
}

fn non_empty_trimmed(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn opt_trimmed(raw: Option<String>) -> Option<String> {
    raw.and_then(|s| non_empty_trimmed(&s))
}

/// Whitelists only `https://`, `http://`, and `codync-preview:` URLs; rejects control chars, whitespace,
/// and dangerous schemes (`javascript:`, `data:`, `file:`, etc.).
pub fn sanitize_visual_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("https://").or_else(|| lower.strip_prefix("http://")) {
        return (!rest.is_empty()).then(|| trimmed.to_owned());
    }
    if let Some(rest) = lower.strip_prefix("codync-preview:") {
        return (!rest.is_empty()).then(|| trimmed.to_owned());
    }
    None
}

pub fn parse_and_validate_card(raw_json: &str) -> Option<BubbleVisualCard> {
    let trimmed = raw_json.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_CARD_JSON_BYTES {
        return None;
    }
    let parsed: BubbleVisualCard = serde_json::from_str(trimmed).ok()?;
    validate_card(parsed)
}

pub fn validate_card(card: BubbleVisualCard) -> Option<BubbleVisualCard> {
    match card {
        BubbleVisualCard::Compare(mut c) => {
            if c.version != 1 {
                return None;
            }
            c.title = non_empty_trimmed(&c.title)?;
            c.verdict = opt_trimmed(c.verdict);
            c.note = opt_trimmed(c.note);
            if !(2..=4).contains(&c.columns.len()) || !(1..=12).contains(&c.rows.len()) {
                return None;
            }
            if let Some(w) = c.winner
                && w >= c.columns.len()
            {
                return None;
            }
            for col in &mut c.columns {
                col.label = non_empty_trimmed(&col.label)?;
                col.sub = opt_trimmed(col.sub.take());
                col.url = col.url.take().and_then(|u| sanitize_visual_url(&u));
            }
            for row in &mut c.rows {
                row.label = non_empty_trimmed(&row.label)?;
                if row.values.len() != c.columns.len() {
                    return None;
                }
                for val in &mut row.values {
                    *val = val.trim().to_owned();
                }
                if let Some(best) = row.best
                    && best >= c.columns.len()
                {
                    return None;
                }
                if let Some(amounts) = &row.amounts {
                    if amounts.len() != c.columns.len() || amounts.iter().any(|v| !v.is_finite() || *v < 0.0) {
                        return None;
                    }
                }
            }
            Some(BubbleVisualCard::Compare(c))
        }
        BubbleVisualCard::Diagram(mut d) => {
            if d.version != 1 {
                return None;
            }
            d.title = non_empty_trimmed(&d.title)?;
            d.note = opt_trimmed(d.note);
            if !(1..=20).contains(&d.nodes.len()) || d.edges.len() > 32 {
                return None;
            }
            let mut ids = HashSet::with_capacity(d.nodes.len());
            for node in &mut d.nodes {
                node.id = non_empty_trimmed(&node.id)?;
                node.label = non_empty_trimmed(&node.label)?;
                node.detail = opt_trimmed(node.detail.take());
                if !ids.insert(node.id.clone()) {
                    return None;
                }
            }
            for edge in &mut d.edges {
                edge.from = non_empty_trimmed(&edge.from)?;
                edge.to = non_empty_trimmed(&edge.to)?;
                edge.label = opt_trimmed(edge.label.take());
                if !ids.contains(&edge.from) || !ids.contains(&edge.to) {
                    return None;
                }
            }
            Some(BubbleVisualCard::Diagram(d))
        }
        BubbleVisualCard::Metrics(mut m) => {
            if m.version != 1 {
                return None;
            }
            m.title = non_empty_trimmed(&m.title)?;
            m.note = opt_trimmed(m.note);
            if let Some(status) = &mut m.status {
                status.label = non_empty_trimmed(&status.label)?;
            }
            if let Some(stats) = &mut m.stats {
                if !(1..=6).contains(&stats.len()) {
                    return None;
                }
                for stat in stats {
                    stat.label = non_empty_trimmed(&stat.label)?;
                    stat.value = non_empty_trimmed(&stat.value)?;
                    stat.sub = opt_trimmed(stat.sub.take());
                }
            }
            if let Some(items) = &mut m.items {
                if !(1..=16).contains(&items.len()) {
                    return None;
                }
                for item in items {
                    item.label = non_empty_trimmed(&item.label)?;
                    item.value = non_empty_trimmed(&item.value)?;
                }
            }
            if m.stats.is_none() && m.items.is_none() {
                return None;
            }
            Some(BubbleVisualCard::Metrics(m))
        }
        BubbleVisualCard::Pick(mut p) => {
            if p.version != 1 {
                return None;
            }
            p.title = non_empty_trimmed(&p.title)?;
            p.question = opt_trimmed(p.question);
            p.note = opt_trimmed(p.note);
            if !(1..=12).contains(&p.options.len()) {
                return None;
            }
            let mut ids = HashSet::with_capacity(p.options.len());
            for opt in &mut p.options {
                opt.id = non_empty_trimmed(&opt.id)?;
                opt.label = non_empty_trimmed(&opt.label)?;
                opt.sub = opt_trimmed(opt.sub.take());
                opt.badge = opt_trimmed(opt.badge.take());
                opt.value = opt_trimmed(opt.value.take());
                if !ids.insert(opt.id.clone()) {
                    return None;
                }
            }
            Some(BubbleVisualCard::Pick(p))
        }
    }
}

fn escape_table_cell(raw: &str) -> String {
    let single_line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let escaped = single_line.replace('|', "\\|");
    if escaped.is_empty() { "—".to_owned() } else { escaped }
}

/// Generates a deterministic, clean plain-text/Markdown fallback for iOS, legacy clients, search, and copy.
pub fn visual_to_plain_text(card: &BubbleVisualCard) -> String {
    let mut lines: Vec<String> = Vec::new();
    match card {
        BubbleVisualCard::Compare(c) => {
            lines.push(format!("**{}**", c.title));
            if let Some(verdict) = &c.verdict {
                lines.push(String::new());
                lines.push(verdict.clone());
            }
            lines.push(String::new());
            let mut header = Vec::with_capacity(c.columns.len() + 1);
            header.push(String::new());
            for (idx, col) in c.columns.iter().enumerate() {
                let mut cell = col.label.clone();
                if let Some(sub) = &col.sub {
                    cell.push_str(&format!(" ({sub})"));
                }
                if c.winner == Some(idx) {
                    cell.push_str(" ★");
                }
                header.push(escape_table_cell(&cell));
            }
            lines.push(format!("| {} |", header.join(" | ")));
            let sep = vec!["---"; c.columns.len() + 1].join(" | ");
            lines.push(format!("| {sep} |"));
            for row in &c.rows {
                let mut cells = Vec::with_capacity(c.columns.len() + 1);
                cells.push(escape_table_cell(&row.label));
                for (idx, val) in row.values.iter().enumerate() {
                    let mut text = val.clone();
                    if row.best == Some(idx) && !text.is_empty() {
                        text.push_str(" ★");
                    }
                    cells.push(escape_table_cell(&text));
                }
                lines.push(format!("| {} |", cells.join(" | ")));
            }
            let linked: Vec<String> = c
                .columns
                .iter()
                .filter_map(|col| col.url.as_ref().map(|u| format!("- {}: {u}", col.label)))
                .collect();
            if !linked.is_empty() {
                lines.push(String::new());
                lines.extend(linked);
            }
            if let Some(note) = &c.note {
                lines.push(String::new());
                lines.push(note.clone());
            }
        }
        BubbleVisualCard::Diagram(d) => {
            lines.push(format!("**{}**", d.title));
            lines.push(String::new());
            for node in &d.nodes {
                if let Some(detail) = &node.detail {
                    lines.push(format!("- **{}** — {detail}", node.label));
                } else {
                    lines.push(format!("- **{}**", node.label));
                }
            }
            if !d.edges.is_empty() {
                lines.push(String::new());
                for edge in &d.edges {
                    let from_label = d.nodes.iter().find(|n| n.id == edge.from).map_or(edge.from.as_str(), |n| n.label.as_str());
                    let to_label = d.nodes.iter().find(|n| n.id == edge.to).map_or(edge.to.as_str(), |n| n.label.as_str());
                    if let Some(label) = &edge.label {
                        lines.push(format!("- {from_label} -> {to_label} ({label})"));
                    } else {
                        lines.push(format!("- {from_label} -> {to_label}"));
                    }
                }
            }
            if let Some(note) = &d.note {
                lines.push(String::new());
                lines.push(note.clone());
            }
        }
        BubbleVisualCard::Metrics(m) => {
            if let Some(status) = &m.status {
                lines.push(format!("**{}** [{}]", m.title, status.label));
            } else {
                lines.push(format!("**{}**", m.title));
            }
            if let Some(stats) = &m.stats {
                lines.push(String::new());
                for stat in stats {
                    if let Some(sub) = &stat.sub {
                        lines.push(format!("- {}: **{}** ({sub})", stat.label, stat.value));
                    } else {
                        lines.push(format!("- {}: **{}**", stat.label, stat.value));
                    }
                }
            }
            if let Some(items) = &m.items {
                lines.push(String::new());
                for item in items {
                    if item.strong == Some(true) {
                        lines.push(format!("- **{}**: **{}**", item.label, item.value));
                    } else {
                        lines.push(format!("- {}: {}", item.label, item.value));
                    }
                }
            }
            if let Some(note) = &m.note {
                lines.push(String::new());
                lines.push(note.clone());
            }
        }
        BubbleVisualCard::Pick(p) => {
            lines.push(format!("**{}**", p.title));
            if let Some(q) = &p.question {
                lines.push(String::new());
                lines.push(q.clone());
            }
            lines.push(String::new());
            for (idx, opt) in p.options.iter().enumerate() {
                let mut line = format!("{}. {}", idx + 1, opt.label);
                if let Some(badge) = &opt.badge {
                    line.push_str(&format!(" [{badge}]"));
                }
                if let Some(sub) = &opt.sub {
                    line.push_str(&format!(" — {sub}"));
                }
                lines.push(line);
            }
            if let Some(note) = &p.note {
                lines.push(String::new());
                lines.push(note.clone());
            }
        }
    }
    lines.join("\n")
}

struct OpenFence {
    start_byte: usize,
    ticks: usize,
    is_visual: bool,
    body_start: usize,
}

/// Extracts valid ```` ```codync-visual ```` blocks from `source`, replacing them with clean plain-text
/// fallbacks. Invalid, >24 KiB, unclosed, or >4th blocks are left untouched in the source text.
pub fn extract_visuals(source: &str) -> ExtractedVisuals {
    let mut visuals: Vec<BubbleVisualCard> = Vec::new();
    let mut replacements: Vec<(usize, usize, String)> = Vec::new();
    let mut fence: Option<OpenFence> = None;

    let mut pos = 0usize;
    for raw_with_nl in source.split_inclusive('\n') {
        let line_start = pos;
        let line_end_with_nl = pos + raw_with_nl.len();
        pos = line_end_with_nl;
        let line = raw_with_nl.trim_end_matches(&['\r', '\n'][..]);
        let trimmed = line.trim();

        match &fence {
            None => {
                if trimmed.starts_with("```") {
                    let ticks = trimmed.bytes().take_while(|&b| b == b'`').count();
                    let info = trimmed[ticks..].trim();
                    if !info.contains('`') {
                        fence = Some(OpenFence {
                            start_byte: line_start,
                            ticks,
                            is_visual: info == "codync-visual",
                            body_start: line_end_with_nl,
                        });
                    }
                }
            }
            Some(open) => {
                if !trimmed.is_empty() && trimmed.bytes().all(|b| b == b'`') && trimmed.len() >= open.ticks {
                    let open_start = open.start_byte;
                    let is_visual = open.is_visual;
                    let body_start = open.body_start;
                    fence = None;

                    if is_visual && visuals.len() < MAX_CARDS_PER_MESSAGE && body_start <= line_start {
                        let json_slice = &source[body_start..line_start];
                        if let Some(card) = parse_and_validate_card(json_slice) {
                            let plain = visual_to_plain_text(&card);
                            replacements.push((open_start, line_start + line.len(), plain));
                            visuals.push(card);
                        }
                    }
                }
            }
        }
    }

    if visuals.is_empty() {
        return ExtractedVisuals {
            text: source.to_owned(),
            visuals,
            fallback_only: false,
        };
    }

    let mut fallback_only = true;
    let mut out = String::with_capacity(source.len());
    let mut cursor = 0usize;
    for (start, end, plain) in &replacements {
        let gap = &source[cursor..*start];
        if !gap.trim().is_empty() {
            fallback_only = false;
        }
        out.push_str(gap);
        out.push_str(plain);
        cursor = *end;
    }
    let tail = &source[cursor..];
    if !tail.trim().is_empty() {
        fallback_only = false;
    }
    out.push_str(tail);

    if fallback_only {
        out = out.trim().to_owned();
    }

    ExtractedVisuals {
        text: out,
        visuals,
        fallback_only,
    }
}

/// Applies visual extraction to an `EntryKind::Agent` `data` object when finalizing a message.
pub fn apply_to_entry_data(data: &mut Value) {
    let Some(text) = data.get("text").and_then(Value::as_str).map(str::to_owned) else {
        return;
    };
    let extracted = extract_visuals(&text);
    if extracted.visuals.is_empty() {
        return;
    }
    data["text"] = Value::String(extracted.text);
    data["visuals"] = json!(extracted.visuals);
    if extracted.fallback_only {
        data["visualFallbackOnly"] = Value::Bool(true);
    } else if let Some(obj) = data.as_object_mut() {
        obj.remove("visualFallbackOnly");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_compare_and_sanitizes_urls() {
        let msg = concat!(
            "Here is the comparison:\n\n",
            "```codync-visual\n",
            "{\n",
            "  \"version\": 1,\n",
            "  \"type\": \"compare\",\n",
            "  \"title\": \"Database Options\",\n",
            "  \"verdict\": \"Postgres fits better\",\n",
            "  \"winner\": 0,\n",
            "  \"columns\": [\n",
            "    { \"label\": \"Postgres\", \"sub\": \"v16\", \"url\": \"https://postgresql.org\" },\n",
            "    { \"label\": \"Evil\", \"url\": \"javascript:alert(1)\" },\n",
            "    { \"label\": \"Local\", \"url\": \"codync-preview:docs/spec.md\" }\n",
            "  ],\n",
            "  \"rows\": [\n",
            "    { \"label\": \"Latency\", \"values\": [\"2 ms\", \"9 ms\", \"5 ms\"], \"best\": 0, \"amounts\": [2, 9, 5] }\n",
            "  ],\n",
            "  \"note\": \"Measured on local SSD\"\n",
            "}\n",
            "```\n\n",
            "Let me know."
        );
        let extracted = extract_visuals(msg);
        assert!(!extracted.fallback_only);
        assert_eq!(extracted.visuals.len(), 1);
        let BubbleVisualCard::Compare(c) = &extracted.visuals[0] else {
            panic!("expected compare");
        };
        assert_eq!(c.columns[0].url.as_deref(), Some("https://postgresql.org"));
        assert_eq!(c.columns[1].url, None, "javascript: URL must be stripped");
        assert_eq!(c.columns[2].url.as_deref(), Some("codync-preview:docs/spec.md"));
        assert!(extracted.text.contains("Here is the comparison:"));
        assert!(extracted.text.contains("|  | Postgres (v16) ★ | Evil | Local |"));
        assert!(extracted.text.contains("| Latency | 2 ms ★ | 9 ms | 5 ms |"));
        assert!(extracted.text.contains("Let me know."));
        assert!(!extracted.text.contains("codync-visual"));
    }

    #[test]
    fn rejects_invalid_json_and_oversized_blocks_without_swallowing() {
        let invalid = "Intro\n\n```codync-visual\n{not json\n```\n";
        let res_invalid = extract_visuals(invalid);
        assert!(res_invalid.visuals.is_empty());
        assert_eq!(res_invalid.text, invalid);

        let big_note = "x".repeat(MAX_CARD_JSON_BYTES + 100);
        let oversized = format!(
            "```codync-visual\n{{\"version\":1,\"type\":\"metrics\",\"title\":\"Big\",\"note\":\"{big_note}\",\"stats\":[{{\"label\":\"a\",\"value\":\"1\"}}]}}\n```"
        );
        let res_big = extract_visuals(&oversized);
        assert!(res_big.visuals.is_empty());
        assert_eq!(res_big.text, oversized);
    }

    #[test]
    fn rejects_diagram_dangling_edge_and_allows_cycle() {
        let dangling = r#"```codync-visual
{"version":1,"type":"diagram","title":"Bad","nodes":[{"id":"a","label":"A"}],"edges":[{"from":"a","to":"missing"}]}
```"#;
        assert!(extract_visuals(dangling).visuals.is_empty());

        let cycle = r#"```codync-visual
{"version":1,"type":"diagram","title":"Retry Loop","nodes":[{"id":"a","label":"Run","detail":"Executes step"},{"id":"b","label":"Check"}],"edges":[{"from":"a","to":"b"},{"from":"b","to":"a","label":"retry"}]}
```"#;
        let res = extract_visuals(cycle);
        assert!(res.fallback_only);
        assert_eq!(res.visuals.len(), 1);
        assert!(res.text.contains("**Retry Loop**"));
        assert!(res.text.contains("- **Run** — Executes step"));
        assert!(res.text.contains("- Check -> Run (retry)"));
    }

    #[test]
    fn renders_plain_text_for_metrics_and_pick_and_caps_at_four() {
        let metrics = r#"```codync-visual
{"version":1,"type":"metrics","title":"Build Health","status":{"label":"Passing","tone":"good"},"stats":[{"label":"Tests","value":"957","sub":"100%"}],"items":[{"label":"Commit","value":"4f198160","copy":true,"strong":true}]}
```"#;
        let res_m = extract_visuals(metrics);
        assert!(res_m.fallback_only);
        assert!(res_m.text.contains("**Build Health** [Passing]"));
        assert!(res_m.text.contains("- Tests: **957** (100%)"));
        assert!(res_m.text.contains("- **Commit**: **4f198160**"));

        let pick = r#"```codync-visual
{"version":1,"type":"pick","title":"Deploy Target","question":"Where should this go?","multiple":true,"allowCustom":true,"options":[{"id":"s","label":"Staging","badge":"Safe","sub":"Internal preview"},{"id":"p","label":"Production"}]}
```"#;
        let res_p = extract_visuals(pick);
        assert!(res_p.fallback_only);
        assert!(res_p.text.contains("1. Staging [Safe] — Internal preview"));
        assert!(res_p.text.contains("2. Production"));

        let five = (1..=5)
            .map(|i| format!("```codync-visual\n{{\"version\":1,\"type\":\"metrics\",\"title\":\"M{i}\",\"stats\":[{{\"label\":\"k\",\"value\":\"{i}\"}}]}}\n```"))
            .collect::<Vec<_>>()
            .join("\n\n");
        let res_five = extract_visuals(&five);
        assert_eq!(res_five.visuals.len(), 4);
        assert!(!res_five.fallback_only, "5th block remains as code block");
        assert!(res_five.text.contains("```codync-visual"));
    }

    #[test]
    fn strips_dangerous_url_schemes() {
        assert_eq!(sanitize_visual_url("https://example.com/a?b=1"), Some("https://example.com/a?b=1".to_owned()));
        assert_eq!(sanitize_visual_url("http://localhost:3000"), Some("http://localhost:3000".to_owned()));
        assert_eq!(sanitize_visual_url("codync-preview:src/main.rs#L10"), Some("codync-preview:src/main.rs#L10".to_owned()));
        assert_eq!(sanitize_visual_url("javascript:alert(1)"), None);
        assert_eq!(sanitize_visual_url("data:text/html,<script>"), None);
        assert_eq!(sanitize_visual_url("file:///etc/passwd"), None);
        assert_eq!(sanitize_visual_url("https://bad url"), None);
    }

    #[test]
    fn apply_to_entry_data_sets_visuals_and_fallback_flag() {
        let mut data = json!({
            "text": "```codync-visual\n{\"version\":1,\"type\":\"metrics\",\"title\":\"Summary\",\"stats\":[{\"label\":\"OK\",\"value\":\"1\"}]}\n```",
            "final": true
        });
        apply_to_entry_data(&mut data);
        assert_eq!(data["visualFallbackOnly"], json!(true));
        assert_eq!(data["visuals"].as_array().map(Vec::len), Some(1));
        assert!(data["text"].as_str().unwrap().contains("**Summary**"));
    }
}
