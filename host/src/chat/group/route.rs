//! Admission-time routing. Only the persisted envelope may activate room members.
use super::{GroupMember, MemberKind, handles, mention_boundary};
use crate::store::EntryKind;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) struct Envelope {
    version: u8,
    pub targets: Vec<String>,
    pub explicit: bool,
    #[serde(default)]
    pub all: bool,
    pub missing: Vec<String>,
}

pub(super) fn read(data: &Value) -> Option<Envelope> {
    Envelope::deserialize(data.get("route")?).ok().filter(|route| route.version == 1)
}

/// Strip non-addressing Markdown before all lexical matching, keeping line boundaries.
/// Code, quotes and link labels/destinations are evidence, not requests to activate bots.
fn prose(text: &str) -> String {
    let mut out = String::new();
    let mut fence: Option<(char, usize)> = None;
    for line in text.lines() {
        let trimmed = line.trim_start();
        let marker = trimmed.chars().next().filter(|c| matches!(c, '`' | '~'));
        let run = marker.map_or(0, |c| trimmed.chars().take_while(|next| *next == c).count());
        if run >= 3 {
            if fence.is_some_and(|(c, count)| marker == Some(c) && run >= count) {
                fence = None;
            } else if fence.is_none() {
                fence = marker.map(|c| (c, run));
            }
            out.push('\n');
            continue;
        }
        if fence.is_some() || trimmed.starts_with('>') || line.starts_with("    ") || line.starts_with('\t') {
            out.push('\n');
            continue;
        }
        let chars: Vec<char> = line.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            match chars[i] {
                '`' => {
                    let start = i;
                    while i < chars.len() && chars[i] == '`' {
                        i += 1;
                    }
                    let count = i - start;
                    while i < chars.len() {
                        if chars[i] != '`' {
                            i += 1;
                            continue;
                        }
                        let end = i;
                        while i < chars.len() && chars[i] == '`' {
                            i += 1;
                        }
                        if i - end == count {
                            break;
                        }
                    }
                    out.push(' ');
                }
                '[' => {
                    // Conservatively ignore bracketed labels as well as their destination.
                    i += 1;
                    while i < chars.len() && chars[i] != ']' {
                        i += 1;
                    }
                    i = (i + 1).min(chars.len());
                    if chars.get(i) == Some(&'(') || chars.get(i) == Some(&'[') {
                        let close = if chars[i] == '(' { ')' } else { ']' };
                        i += 1;
                        while i < chars.len() && chars[i] != close {
                            i += 1;
                        }
                        i = (i + 1).min(chars.len());
                    }
                    out.push(' ');
                }
                '<' => {
                    while i < chars.len() && chars[i] != '>' {
                        i += 1;
                    }
                    i = (i + 1).min(chars.len());
                    out.push(' ');
                }
                '\\' if chars.get(i + 1) == Some(&'@') => {
                    i += 2;
                    out.push(' ');
                }
                c => {
                    out.push(c);
                    i += 1;
                }
            }
        }
        out.push('\n');
    }
    // URLs and email tokens must not contribute mentions (including URL userinfo).
    out.split_inclusive(char::is_whitespace)
        .map(|word| if word.contains("://") || word.starts_with("www.") { " ".to_owned() } else { word.to_owned() })
        .collect()
}

fn starts_mention(text: &str, at: usize) -> bool {
    !text[..at]
        .chars()
        .next_back()
        .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '/' | '\\' | '@'))
}

fn matches_handle(text: &str, at: usize, handle: &str) -> bool {
    let needle = format!("@{handle}");
    let end = at + needle.len();
    text.get(at..end) == Some(needle.as_str()) && mention_boundary(text, end, !handle.contains('@'))
}

fn aliases(member: &GroupMember) -> Vec<String> {
    let mut handles = handles(&member.name);
    handles.push(member.id.to_lowercase());
    if let MemberKind::Remote { address, .. } = &member.kind {
        handles.push(address.agent.to_lowercase());
    }
    handles.sort();
    handles.dedup();
    handles
}

struct Scan {
    prose: String,
    mentions: Vec<(usize, Vec<usize>)>,
}

impl Scan {
    fn new(text: &str, members: &[GroupMember]) -> Self {
        let prose = prose(text).to_lowercase();
        let aliases: Vec<_> = members.iter().map(aliases).collect();
        let mentions = prose
            .match_indices('@')
            .filter(|(at, _)| starts_mention(&prose, *at))
            .map(|(at, _)| {
                let matching = aliases
                    .iter()
                    .enumerate()
                    .filter(|(_, handles)| handles.iter().any(|handle| matches_handle(&prose, at, handle)))
                    .map(|(index, _)| index)
                    .collect();
                (at, matching)
            })
            .collect();
        Self { prose, mentions }
    }

    fn member_matches(&self, index: usize) -> bool {
        self.mentions.iter().any(|(_, matching)| matching.contains(&index))
    }

    /// Structured targets disambiguate bare aliases without waking same-named peers.
    fn mentioned_members(
        &self,
        members: &[GroupMember],
        structured: Option<&Vec<Value>>,
    ) -> std::collections::HashSet<usize> {
        let mut mentioned = std::collections::HashSet::new();
        for (_, matched) in &self.mentions {
            let structured_disambiguates = matched.len() > 1
                && structured.is_some_and(|ids| {
                    ids.iter()
                        .filter_map(Value::as_str)
                        .any(|id| matched.iter().any(|index| members[*index].id.eq_ignore_ascii_case(id)))
                });
            if !structured_disambiguates {
                mentioned.extend(matched.iter().copied());
            }
        }
        mentioned
    }
}

pub(super) fn names(text: &str, member: &GroupMember) -> bool {
    let scan = Scan::new(text, std::slice::from_ref(member));
    scan.member_matches(0)
}

fn has_ambiguous_names(scan: &Scan) -> bool {
    scan.mentions.iter().any(|(_, matched)| matched.len() > 1)
}

#[cfg(test)]
pub(super) fn missing(members: &[GroupMember], text: &str) -> Vec<String> {
    missing_scan(&Scan::new(text, members))
}

fn missing_scan(scan: &Scan) -> Vec<String> {
    let mut missing = Vec::new();
    for (at, matched) in &scan.mentions {
        if !matched.is_empty() || ["all", "everyone"].iter().any(|h| matches_handle(&scan.prose, *at, h)) {
            continue;
        }
        let raw = scan.prose[*at + 1..]
            .split(|c: char| c.is_whitespace() || ",，!！?？:：;；()[]「」".contains(c))
            .next()
            .unwrap_or_default()
            .trim_end_matches('.');
        // A qualified remote handle that didn't match an exact member address (for example
        // @coder@other while this room has coder@laptop) is not an invitation to broadcast.
        if raw.is_empty() || raw.contains(['@', '/', '\\', '.']) {
            continue;
        }
        if !missing.iter().any(|seen: &String| seen == raw) {
            missing.push(raw.to_owned());
        }
    }
    missing
}

fn has_unmatched_qualified(scan: &Scan) -> bool {
    scan.mentions.iter().any(|(at, matched)| {
        let raw = scan.prose[*at + 1..]
            .split(|c: char| c.is_whitespace() || ",，!！?？:：;；()[]「」".contains(c))
            .next()
            .unwrap_or_default();
        raw.contains('@') && matched.is_empty()
    })
}

pub(super) fn admit(
    members: &[GroupMember],
    kind: EntryKind,
    data: &Value,
    admin: &str,
    use_default: bool,
) -> Envelope {
    let author = (kind == EntryKind::Agent).then(|| data["author"].as_str()).flatten();
    let text = data["text"].as_str().unwrap_or_default();
    let structured = data["mentions"].as_array();
    let scan = Scan::new(text, members);
    let all = structured.is_some_and(|a| {
        a.iter()
            .filter_map(Value::as_str)
            .any(|id| id.eq_ignore_ascii_case("all") || id.eq_ignore_ascii_case("everyone"))
    }) || scan
        .mentions
        .iter()
        .any(|(at, _)| ["all", "everyone"].iter().any(|h| matches_handle(&scan.prose, *at, h)));
    let mut missing = missing_scan(&scan);
    let unmatched_qualified = has_unmatched_qualified(&scan);
    let ambiguous_names = has_ambiguous_names(&scan);
    if let Some(structured) = structured {
        for id in structured.iter().filter_map(Value::as_str) {
            if !["all", "everyone"].iter().any(|h| id.eq_ignore_ascii_case(h))
                && !members.iter().any(|m| m.id.eq_ignore_ascii_case(id))
            {
                // No raw structured identifier in a notice: only the count is rendered.
                missing.push(String::new());
            }
        }
    }
    let textual_targets = scan.mentioned_members(members, structured);
    let mut targets = Vec::new();
    for (index, member) in members.iter().enumerate() {
        if (all
            || data["replyTo"]["author"] == member.id
            || structured
                .is_some_and(|a| a.iter().filter_map(Value::as_str).any(|id| id.eq_ignore_ascii_case(&member.id)))
            || textual_targets.contains(&index))
            && !targets.contains(&member.id)
        {
            targets.push(member.id.clone());
        }
    }
    let explicit = data["directed"] == true
        || structured.is_some_and(|mentions| !mentions.is_empty())
        || !textual_targets.is_empty()
        || !missing.is_empty()
        || unmatched_qualified
        || ambiguous_names;
    if !explicit
        && use_default
        && let Some(default) = members
            .iter()
            .filter(|m| Some(m.id.as_str()) != author)
            .find(|m| m.id == admin)
            .or_else(|| members.iter().filter(|m| Some(m.id.as_str()) != author).find(|m| m.lead))
            .or_else(|| members.iter().find(|m| Some(m.id.as_str()) != author))
    {
        if !targets.contains(&default.id) {
            targets.push(default.id.clone());
        }
    }
    Envelope { version: 1, targets, explicit, all, missing }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::group::tests::bot;
    use serde_json::json;

    #[test]
    fn lexer_ignores_quoted_code_links_emails_and_prefixes() {
        let bob = GroupMember::local(bot("b", "Bob"));
        for text in [
            "`@Bob`",
            "```rs\n@Bob\n```",
            "> @Bob",
            "[ask @Bob](https://host)",
            "https://host/@Bob",
            "x@Bob",
            "@Bob.md",
            "@Bob/a",
            "@Bobby",
            "\\@Bob",
        ] {
            assert!(!names(text, &bob), "{text}");
        }
        assert!(names("请@Bob：检查", &bob));
        assert!(names("@Bob.", &bob));
    }

    #[test]
    fn admission_freezes_default_or_all_explicit_targets() {
        let members = [GroupMember::local(bot("a", "Alice")), GroupMember::local(bot("b", "Bob"))];
        let default = admit(&members, EntryKind::User, &json!({"text":"hello"}), "b", true);
        assert_eq!(default.targets, ["b"]);
        assert!(!default.explicit);
        let quote_reply = admit(
            &members,
            EntryKind::Agent,
            &json!({"text":"", "replyTo":{"id":"m1", "author":"b", "text":"quoted"}}),
            "b",
            true,
        );
        assert_eq!(quote_reply.targets, ["b"]);
        assert!(!quote_reply.explicit, "a quote reply alone does not activate its author again");
        let mixed = admit(
            &members,
            EntryKind::User,
            &json!({"text":"@Alice inspect", "mentions":["b"], "directed":true}),
            "",
            true,
        );
        assert_eq!(mixed.targets, ["a", "b"], "structured and body mentions are combined");
        assert!(mixed.explicit);
        assert_eq!(
            admit(&members, EntryKind::User, &json!({"text":"@coder@other hi"}), "", true).missing,
            Vec::<String>::new()
        );
        assert_eq!(
            admit(&members, EntryKind::User, &json!({"text":"@tester@server hi"}), "", true).missing,
            Vec::<String>::new()
        );
        assert_eq!(
            admit(&members, EntryKind::User, &json!({"text":"@Bobby"}), "b", true).targets,
            Vec::<String>::new()
        );
        assert_eq!(admit(&members, EntryKind::User, &json!({"text":"@Alice @Bob"}), "", true).targets, ["a", "b"]);
    }
}
