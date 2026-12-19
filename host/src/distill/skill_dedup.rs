//! Local skill library scanning, bilingual similarity deduplication, and proposal assembly.

use super::model::{
    DedupPolicy, ProposalStatus, SkillProposal, SkillProposalAction, StepOutcome, Trajectory, TriggerDecision,
};
use super::redact::{redact_trajectory, sanitize_markdown, sanitize_single_line};
use super::trigger::is_rollback_step;
use super::workflow_distill::prune_success_path;
use crate::market;
use crate::store::Store;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

const MAX_SCAN_SKILL_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug)]
pub struct LocalSkillSnapshot {
    pub id: String,
    pub name: String,
    pub description: String,
    pub body: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DedupMatch {
    pub skill_id: String,
    pub skill_name: String,
    pub score: f64,
    pub matched_terms: Vec<String>,
}

const STOPWORDS: [&str; 28] = [
    "the", "and", "for", "with", "that", "this", "from", "into", "when", "use", "used", "using", "step", "steps",
    "task", "tool", "how", "to", "in", "of", "on", "at", "by", "an", "or", "is", "are", "be",
];

fn is_cjk(ch: char) -> bool {
    matches!(ch, '\u{4E00}'..='\u{9FFF}' | '\u{3400}'..='\u{4DBF}')
}

/// Tokenizes mixed English/CJK text into normalized terms (ASCII words + overlapping CJK bigrams).
pub(crate) fn tokenize(text: &str) -> BTreeSet<String> {
    let mut tokens = BTreeSet::new();
    let mut ascii_buf = String::new();
    let mut cjk_buf: Vec<char> = Vec::new();

    let flush_ascii = |buf: &mut String, out: &mut BTreeSet<String>| {
        if buf.len() >= 2 && !buf.chars().all(|c| c.is_ascii_digit()) && !STOPWORDS.contains(&buf.as_str()) {
            out.insert(buf.clone());
        }
        buf.clear();
    };
    let flush_cjk = |buf: &mut Vec<char>, out: &mut BTreeSet<String>| {
        if buf.len() == 1 {
            out.insert(buf[0].to_string());
        } else {
            for win in buf.windows(2) {
                let mut gram = String::with_capacity(6);
                gram.push(win[0]);
                gram.push(win[1]);
                out.insert(gram);
            }
        }
        buf.clear();
    };

    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            flush_cjk(&mut cjk_buf, &mut tokens);
            ascii_buf.push(ch.to_ascii_lowercase());
        } else if is_cjk(ch) {
            flush_ascii(&mut ascii_buf, &mut tokens);
            cjk_buf.push(ch);
        } else {
            flush_ascii(&mut ascii_buf, &mut tokens);
            flush_cjk(&mut cjk_buf, &mut tokens);
        }
    }
    flush_ascii(&mut ascii_buf, &mut tokens);
    flush_cjk(&mut cjk_buf, &mut tokens);
    tokens
}

pub fn scan_local_skills(store: &Store) -> Vec<LocalSkillSnapshot> {
    market::skills(store)
        .into_iter()
        .map(|skill| {
            let body = std::fs::read_to_string(skill.dir().join("SKILL.md"))
                .ok()
                .map(|raw| {
                    let body = market::skill_body(&raw);
                    if body.len() > MAX_SCAN_SKILL_BYTES {
                        let mut end = MAX_SCAN_SKILL_BYTES;
                        while !body.is_char_boundary(end) {
                            end -= 1;
                        }
                        body[..end].to_owned()
                    } else {
                        body.to_owned()
                    }
                })
                .unwrap_or_default();
            LocalSkillSnapshot { id: skill.id, name: skill.name, description: skill.description, body }
        })
        .collect()
}

fn token_similarity(a: &BTreeSet<String>, b: &BTreeSet<String>) -> (f64, Vec<String>) {
    if a.is_empty() || b.is_empty() {
        return (0.0, Vec::new());
    }
    let matched: Vec<String> = a.intersection(b).cloned().collect();
    if matched.is_empty() {
        return (0.0, Vec::new());
    }
    let overlap = matched.len() as f64;
    let dice = (2.0 * overlap) / ((a.len() + b.len()) as f64);
    let containment = overlap / (a.len().min(b.len()) as f64);
    (0.7 * dice + 0.3 * containment, matched)
}

pub fn find_best_match(
    name: &str,
    description: &str,
    keywords: &[String],
    existing: &[LocalSkillSnapshot],
    policy: &DedupPolicy,
) -> Option<DedupMatch> {
    let candidate_slug = market::slug(name);
    let cand_name_tokens = tokenize(name);
    let cand_desc_tokens = tokenize(description);
    let mut cand_kw_tokens = BTreeSet::new();
    for kw in keywords {
        cand_kw_tokens.extend(tokenize(kw));
    }

    let mut best: Option<DedupMatch> = None;
    for skill in existing {
        let skill_name_tokens = tokenize(&format!("{} {}", skill.name, skill.id.replace('-', " ")));
        let skill_desc_tokens = tokenize(&format!("{} {}", skill.name, skill.description));
        let body_head = if skill.body.len() > 1500 {
            let mut end = 1500;
            while !skill.body.is_char_boundary(end) {
                end -= 1;
            }
            &skill.body[..end]
        } else {
            skill.body.as_str()
        };
        let skill_all_tokens = tokenize(&format!("{} {} {} {}", skill.id, skill.name, skill.description, body_head));

        let (name_sim, name_terms) = token_similarity(&cand_name_tokens, &skill_name_tokens);
        let (desc_sim, desc_terms) = token_similarity(&cand_desc_tokens, &skill_desc_tokens);
        let (kw_sim, kw_terms) = token_similarity(&cand_kw_tokens, &skill_all_tokens);

        let weighted = 0.45 * name_sim + 0.35 * desc_sim + 0.20 * kw_sim;
        let mut score = weighted.max(name_sim * 0.95).max(desc_sim * 0.85);
        if candidate_slug == skill.id || (!skill.name.is_empty() && name.eq_ignore_ascii_case(&skill.name)) {
            score = 1.0;
        }
        if score < policy.similarity_threshold {
            continue;
        }
        let mut matched_set = BTreeSet::new();
        matched_set.extend(name_terms);
        matched_set.extend(desc_terms);
        matched_set.extend(kw_terms);
        let matched_terms: Vec<String> = matched_set.into_iter().take(12).collect();

        let replace = match &best {
            None => true,
            Some(prev) => score > prev.score + 1e-9 || ((score - prev.score).abs() <= 1e-9 && skill.id < prev.skill_id),
        };
        if replace {
            best = Some(DedupMatch {
                skill_id: skill.id.clone(),
                skill_name: skill.name.clone(),
                score: (score * 1000.0).round() / 1000.0,
                matched_terms,
            });
        }
    }
    best
}

pub fn build_skill_proposal(
    trajectory: &Trajectory,
    decision: &TriggerDecision,
    existing: &[LocalSkillSnapshot],
    policy: &DedupPolicy,
    now: i64,
) -> SkillProposal {
    let clean = redact_trajectory(trajectory);
    let name = derive_skill_name(&clean);
    let description = derive_skill_description(&clean);
    let instructions = derive_skill_instructions(&clean);
    let keywords = derive_keywords(&clean, &name, &description);

    let action = match find_best_match(&name, &description, &keywords, existing, policy) {
        Some(matched) => {
            let patch_summary = sanitize_single_line(
                &format!(
                    "Update existing skill `{}` (similarity {:.2}): add converged steps and pitfalls from `{}`",
                    matched.skill_id, matched.score, name
                ),
                240,
            );
            let patch_markdown =
                sanitize_markdown(&format!("## Distilled Update: {name}\n\n{instructions}"), 32 * 1024);
            SkillProposalAction::UpdateExisting {
                target_skill: matched.skill_id,
                target_skill_name: matched.skill_name,
                similarity_score: matched.score,
                matched_terms: matched.matched_terms,
                patch_summary,
                patch_markdown,
            }
        }
        None => SkillProposalAction::CreateNew { suggested_slug: market::slug(&name) },
    };

    SkillProposal {
        id: format!("skp_{}", uuid::Uuid::new_v4().simple()),
        status: ProposalStatus::Pending,
        source_task_id: clean.task_id,
        source_bot_id: clean.bot_id,
        source_title: clean.title,
        pattern_fingerprint: decision.pattern_fingerprint.clone(),
        trigger_reasons: decision.reasons.clone(),
        action,
        name,
        description,
        instructions,
        keywords,
        created_at: now,
        updated_at: now,
        applied_skill_id: None,
        applied_at: None,
        dismiss_reason: None,
    }
}

pub fn merge_skill_body(existing_body: &str, patch_markdown: &str) -> String {
    let existing = existing_body.trim();
    let patch = patch_markdown.trim();
    if existing.is_empty() {
        return patch.to_owned();
    }
    if patch.is_empty() || existing.contains(patch) {
        return existing.to_owned();
    }
    format!("{existing}\n\n{patch}")
}

fn derive_skill_name(trajectory: &Trajectory) -> String {
    let raw = if !trajectory.title.trim().is_empty() {
        trajectory.title.as_str()
    } else if !trajectory.brief.trim().is_empty() {
        trajectory.brief.lines().next().unwrap_or("Distilled workflow skill")
    } else {
        "Distilled workflow skill"
    };
    let name = sanitize_single_line(raw, 64);
    if name.is_empty() { "Distilled workflow skill".to_owned() } else { name }
}

/// The language the task was written in, which the skill is written in too.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tongue {
    English,
    Chinese,
}

impl Tongue {
    /// Chinese when the task's own words are mostly Chinese characters.
    fn of(text: &str) -> Self {
        let cjk = text.chars().filter(|c| is_cjk(*c)).count();
        let latin = text.chars().filter(char::is_ascii_alphabetic).count();
        if cjk > latin { Self::Chinese } else { Self::English }
    }

    /// The English or the Chinese wording, whichever the task is in.
    fn pick(self, english: &'static str, chinese: &'static str) -> &'static str {
        match self {
            Self::English => english,
            Self::Chinese => chinese,
        }
    }
}

/// The description says when to use the skill, in the words of the work itself: what was asked for. It is what
/// a bot reads to decide whether to open the skill, so it names the job and nothing else — not the tools that
/// happened to be used, and not a fixed phrase in front of every task.
fn derive_skill_description(trajectory: &Trajectory) -> String {
    let goal = if trajectory.brief.trim().is_empty() { trajectory.title.trim() } else { trajectory.brief.trim() };
    let tongue = Tongue::of(&format!("{} {}", trajectory.title, trajectory.brief));
    let (lead, fallback) = match tongue {
        Tongue::English => ("When asked to ", "For work like this task, done the way it was done here."),
        Tongue::Chinese => ("当用户要求", "按本任务的做法完成同类工作。"),
    };
    let desc = sanitize_single_line(&format!("{lead}{goal}"), 1024);
    if desc.is_empty() { fallback.to_owned() } else { desc }
}

/// A file, address or other thing the work took as input: named in the brief, or read by a step.
fn derive_inputs(trajectory: &Trajectory) -> Vec<String> {
    let mut inputs: Vec<String> = Vec::new();
    let add = |text: &str, out: &mut Vec<String>| {
        let text = sanitize_single_line(text, 120);
        if !text.is_empty() && !out.iter().any(|x| x.eq_ignore_ascii_case(&text)) && out.len() < 6 {
            out.push(text);
        }
    };
    // What the steps that only read took in, first: a path or an address is what the work needs.
    for step in &trajectory.steps {
        if step.outcome == StepOutcome::Succeeded && step.tool_kind.trim().eq_ignore_ascii_case("read") {
            add(&step.input, &mut inputs);
        }
    }
    // Then a name with an extension that the brief mentions (`data.csv`, `report.pdf`).
    for word in trajectory.brief.split_whitespace() {
        let is_name = word.rsplit_once('.').is_some_and(|(_, ext)| {
            let len = ext.chars().count();
            (1..=5).contains(&len) && ext.chars().all(|c| c.is_ascii_alphanumeric())
        });
        if is_name {
            add(
                word.trim_matches(|c: char| !c.is_alphanumeric() && c != '.' && c != '/' && c != '-' && c != '_'),
                &mut inputs,
            );
        }
    }
    inputs
}

/// The skill's instructions: when to use it, what it needs, what to do in order, what went wrong on the way,
/// and how to tell it worked. Each part comes from the task itself — the brief, the steps that succeeded and
/// the commands they ran, the ones that failed, and the result the user was left with — so a skill never
/// claims a step or a check that didn't happen.
fn derive_skill_instructions(trajectory: &Trajectory) -> String {
    let (kept, _) = prune_success_path(&trajectory.steps);
    let tongue = Tongue::of(&format!("{} {}", trajectory.title, trajectory.brief));
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{}\n{}",
        tongue.pick("## When to use", "## 使用时机"),
        sanitize_single_line(&trajectory.brief, 400)
    );

    let inputs = derive_inputs(trajectory);
    if !inputs.is_empty() {
        let _ = writeln!(out, "\n{}", tongue.pick("## You need", "## 准备"));
        for input in &inputs {
            let _ = writeln!(out, "- {input}");
        }
    }

    out.push('\n');
    out.push_str(tongue.pick("## Steps", "## 步骤"));
    out.push('\n');
    if kept.is_empty() {
        out.push_str(tongue.pick(
            "1. Do the work as the task asks, and check the result before reporting it done.",
            "1. 按任务要求完成工作，并在报告完成前检查结果。",
        ));
        out.push('\n');
    } else {
        for (idx, step) in kept.iter().enumerate() {
            let goal = if step.title.is_empty() { step.tool.as_str() } else { step.title.as_str() };
            let goal = sanitize_single_line(goal, 120);
            // The command that worked is kept as the way this was done, beside what it was for.
            let input = sanitize_single_line(&step.input, 200);
            let line = if input.is_empty() {
                format!("{}. {}", idx + 1, goal)
            } else {
                format!("{}. {} For example: `{}`", idx + 1, goal, input)
            };
            out.push_str(&sanitize_markdown(&line, 600));
            out.push('\n');
        }
    }

    let went_wrong: Vec<String> = trajectory
        .steps
        .iter()
        .filter(|s| {
            matches!(s.outcome, StepOutcome::Failed | StepOutcome::Retried | StepOutcome::RolledBack)
                || is_rollback_step(s)
        })
        .map(|s| {
            let what = sanitize_single_line(if s.title.is_empty() { &s.tool } else { &s.title }, 120);
            let how = sanitize_single_line(&s.input, 160);
            let why = sanitize_single_line(&s.output, 160);
            let mut line = format!("- {what}");
            if !how.is_empty() {
                let _ = write!(line, " (`{how}`)");
            }
            if !why.is_empty() {
                let _ = write!(line, ": {why}");
            }
            line
        })
        .collect();
    if !went_wrong.is_empty() {
        let _ = writeln!(out, "\n{}", tongue.pick("## Watch out", "## 注意"));
        for line in went_wrong.into_iter().take(8) {
            out.push_str(&sanitize_markdown(&line, 600));
            out.push('\n');
        }
    }

    if !trajectory.result.trim().is_empty() {
        let _ = writeln!(
            out,
            "\n{}\n{}",
            tongue.pick("## Check", "## 检查"),
            sanitize_single_line(&trajectory.result, 300)
        );
    }
    sanitize_markdown(&out, 60 * 1024)
}

fn derive_keywords(trajectory: &Trajectory, name: &str, description: &str) -> Vec<String> {
    let mut freq: BTreeMap<String, usize> = BTreeMap::new();
    for src in [name, description, &trajectory.tags.join(" ")] {
        for tok in tokenize(src) {
            *freq.entry(tok).or_insert(0) += 1;
        }
    }
    for step in &trajectory.steps {
        for tok in tokenize(&step.tool) {
            *freq.entry(tok).or_insert(0) += 1;
        }
    }
    let mut items: Vec<(String, usize)> = freq.into_iter().collect();
    items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    items.into_iter().take(12).map(|(tok, _)| tok).collect()
}
