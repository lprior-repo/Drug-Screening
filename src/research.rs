//! Deterministic research-pack and answer verification primitives.
//!
//! The checked-in registry maps every nonblank line of the owner-supplied
//! framework to its source line, preserving provenance and versioning.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{Error, Result};

pub const REGISTRY_VERSION: &str = "owner-framework-2026-12-03-v1";
pub const MAX_PACK_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_QUESTIONS: usize = 512;
pub const MAX_REGISTRY_BYTES: u64 = 2 * 1024 * 1024;
pub const MAX_ANSWER_WORDS: usize = 60;
pub const MAX_EXCERPT_BYTES: usize = 256 * 1024;

/// Flags are screened on every light card and addressed in the Filter 5 deep
/// pack. Other deep packs have no flag-answer scope.
pub fn carries_flags(stage: &str, filters: &[u8]) -> bool {
    stage == "light" || (stage == "deep" && filters.contains(&5))
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RegistrySource {
    pub kind: String,
    pub reference: String,
    pub authority: String,
    pub content_hash: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Question {
    pub id: String,
    pub text: String,
    pub framework_line: usize,
    pub filter: u8,
    pub stage: String,
    pub source: String,
    #[serde(default)]
    pub owner: bool,
    #[serde(default)]
    pub run_level: bool,
    #[serde(default)]
    pub basis_for_fail: bool,
    #[serde(default)]
    pub repeat_in_deep: bool,
    #[serde(default = "default_answer_required")]
    pub answer_required: bool,
}
fn default_answer_required() -> bool {
    true
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct QuestionRegistry {
    pub version: String,
    pub authority: String,
    pub framework_source: RegistrySource,
    pub questions: Vec<Question>,
}

impl QuestionRegistry {
    pub fn from_authoritative_framework(
        version: String,
        reference: String,
        source_text: &str,
        questions: Vec<Question>,
    ) -> Result<Self> {
        let registry = Self {
            version,
            authority: "owner-supplied authoritative framework".into(),
            framework_source: RegistrySource {
                kind: "owner_framework".into(),
                reference,
                authority: "authoritative".into(),
                content_hash: hash_bytes(source_text.as_bytes())?,
            },
            questions,
        };
        registry.validate()?;
        Ok(registry)
    }
    pub fn load(path: &Path) -> Result<Self> {
        let input = read_bounded(path, MAX_REGISTRY_BYTES)?;
        let registry = Self::parse_toml(&input)?;
        if registry.framework_source.authority == "authoritative" {
            let reference = Path::new(&registry.framework_source.reference);
            let source_path = if reference.is_absolute() {
                reference.to_path_buf()
            } else {
                path.parent()
                    .unwrap_or_else(|| Path::new("."))
                    .join(reference)
            };
            registry.validate_source_lines(&read_bounded(&source_path, MAX_REGISTRY_BYTES)?)?;
        }
        Ok(registry)
    }
    pub fn from_toml(input: &str) -> Result<Self> {
        let registry = Self::parse_toml(input)?;
        if registry.framework_source.authority == "authoritative" {
            let source_path = Path::new(&registry.framework_source.reference);
            registry.validate_source_lines(&read_bounded(source_path, MAX_REGISTRY_BYTES)?)?;
        }
        Ok(registry)
    }
    fn parse_toml(input: &str) -> Result<Self> {
        if u64::try_from(input.len()).map_err(|_| Error::Limit("registry size overflow".into()))?
            > MAX_REGISTRY_BYTES
        {
            return Err(Error::Limit("question registry exceeds 2 MiB".into()));
        }
        let registry: Self = toml::from_str(input)?;
        registry.validate()?;
        Ok(registry)
    }
    pub fn validate(&self) -> Result<()> {
        if self.version.trim().is_empty()
            || self.framework_source.reference.trim().is_empty()
            || !is_sha256(&self.framework_source.content_hash)
        {
            return Err(Error::Invalid(
                "registry must record a version and framework source".into(),
            ));
        }
        if self.questions.is_empty() || self.questions.len() > MAX_QUESTIONS {
            return Err(Error::Limit(
                "registry question count outside bounds".into(),
            ));
        }
        let mut ids = BTreeSet::new();
        let mut lines = BTreeSet::new();
        for q in &self.questions {
            if q.id.is_empty()
                || !q
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                || q.text.trim().is_empty()
                || !(1..=7).contains(&q.filter)
                || !["light", "deep", "run"].contains(&q.stage.as_str())
                || !ids.insert(q.id.as_str())
                || q.framework_line == 0
                || !lines.insert(q.framework_line)
                || q.text.len() > 4_096
                || !["annual_report", "proxy", "computed", "web", "owner"]
                    .contains(&q.source.as_str())
                || q.owner != (q.source == "owner")
                || (q.run_level && (!q.owner || q.stage != "run"))
            {
                return Err(Error::Invalid(format!(
                    "invalid or duplicate registry question {}",
                    q.id
                )));
            }
        }
        Ok(())
    }
    pub fn stage_questions(&self, stage: &str) -> Vec<&Question> {
        self.questions
            .iter()
            .filter(|q| {
                q.stage == stage || (stage == "deep" && q.stage == "light" && q.repeat_in_deep)
            })
            .filter(|q| q.answer_required)
            .collect()
    }
    /// Check an owner-supplied authoritative transcription against its source
    /// bullets, preserving exact text and one-to-one coverage.
    pub fn validate_authoritative_bullets(&self, bullets: &[String]) -> Result<()> {
        if self.framework_source.authority != "authoritative"
            || bullets.len() != self.questions.len()
            || bullets
                .iter()
                .zip(&self.questions)
                .any(|(b, q)| b != &q.text)
        {
            return Err(Error::Integrity(
                "framework bullet transcription does not exactly match authoritative source".into(),
            ));
        }
        Ok(())
    }
    pub fn validate_source_lines(&self, source_text: &str) -> Result<()> {
        if self.framework_source.authority != "authoritative" {
            return Err(Error::Integrity(
                "framework is not marked authoritative".into(),
            ));
        }
        let lines: Vec<&str> = source_text.lines().collect();
        if hash_bytes(source_text.as_bytes())? != self.framework_source.content_hash {
            return Err(Error::Integrity(
                "authoritative framework source hash mismatch".into(),
            ));
        }
        let source_nonblank: Vec<(usize, &str)> = lines
            .iter()
            .enumerate()
            .filter_map(|(i, line)| {
                if line.trim().is_empty() {
                    None
                } else {
                    Some((i.saturating_add(1), line.trim()))
                }
            })
            .collect();
        if source_nonblank.len() != self.questions.len() {
            return Err(Error::Integrity(
                "registry does not cover every nonblank authoritative framework line".into(),
            ));
        }
        for q in &self.questions {
            let Some(line) = q.framework_line.checked_sub(1).and_then(|n| lines.get(n)) else {
                return Err(Error::Integrity(format!(
                    "framework line missing for {}",
                    q.id
                )));
            };
            if line.trim() != q.text {
                return Err(Error::Integrity(format!(
                    "framework text mismatch for {}",
                    q.id
                )));
            }
        }
        for (question, (line_number, source_line)) in self.questions.iter().zip(source_nonblank) {
            if question.framework_line != line_number || question.text != source_line {
                return Err(Error::Integrity(
                    "registry line coverage is incomplete or out of source order".into(),
                ));
            }
        }
        Ok(())
    }
    pub fn canonical_hash(&self) -> Result<String> {
        hash_bytes(&serde_json::to_vec(self)?)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct EvidenceSection {
    pub title: String,
    pub start_line: usize,
    pub end_line: usize,
    #[serde(default = "default_filing_source")]
    pub source: String,
    #[serde(default)]
    pub source_reference: String,
    pub text: String,
}
fn default_filing_source() -> String {
    "annual_report".into()
}

/// Deterministically splits source text by heading lines and selects requested
/// sections. It never guesses content; no match is returned as an extraction gap.
pub fn extract_sections(
    text: &str,
    terms: &[&str],
    max_bytes: usize,
) -> Result<Vec<EvidenceSection>> {
    if text.len() > 32 * 1024 * 1024 || max_bytes == 0 || max_bytes > MAX_EXCERPT_BYTES {
        return Err(Error::Limit("source or excerpt size outside bounds".into()));
    }
    let lines: Vec<&str> = text.lines().collect();
    let mut candidates: Vec<(usize, String)> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if let Some(title) = heading(line) {
            candidates.push((i, title));
        }
    }
    let mut headings: Vec<(usize, String)> = Vec::new();
    let mut skip_toc = false;
    for (candidate_index, (line_index, title)) in candidates.iter().enumerate() {
        let normalized = title.to_ascii_lowercase();
        if normalized.contains("table of contents") {
            skip_toc = true;
            continue;
        }
        if skip_toc {
            if normalized.starts_with("part i") || normalized.starts_with("part 1") {
                skip_toc = false;
            } else {
                let is_relevant = terms
                    .iter()
                    .any(|term| normalized.contains(&term.to_ascii_lowercase()));
                let next_candidate = candidates
                    .get(candidate_index.saturating_add(1))
                    .map_or(lines.len(), |candidate| candidate.0);
                let has_prose_body = lines
                    .iter()
                    .take(next_candidate)
                    .skip(line_index.saturating_add(1))
                    .any(|line| {
                        let words = line.split_whitespace().count();
                        let letters = line.chars().filter(|ch| ch.is_alphabetic()).count();
                        let dot_leader_page = line.contains("...")
                            && line.split_whitespace().last().is_some_and(|suffix| {
                                !suffix.is_empty() && suffix.chars().all(|ch| ch.is_ascii_digit())
                            });
                        words >= 20 && letters >= 80 && !dot_leader_page
                    });
                if !is_relevant || !has_prose_body {
                    continue;
                }
                skip_toc = false;
            }
        }
        headings.push((*line_index, title.clone()));
    }
    let mut out = Vec::new();
    let mut total_bytes = 0usize;
    for (idx, (start, title)) in headings.iter().enumerate() {
        let lower = title.to_ascii_lowercase();
        if !terms
            .iter()
            .any(|term| lower.contains(&term.to_ascii_lowercase()))
        {
            continue;
        }
        let end = headings
            .get(idx.saturating_add(1))
            .map(|v| v.0)
            .unwrap_or(lines.len());
        let mut content = String::new();
        let mut included_lines = 0usize;
        let mut has_body = false;
        let remaining = max_bytes.saturating_sub(total_bytes);
        if remaining == 0 {
            break;
        }
        for (line_index, line) in lines.iter().take(end).skip(*start).enumerate() {
            let needed = line.len().saturating_add(1);
            if content.len().saturating_add(needed) > remaining {
                break;
            }
            content.push_str(line);
            content.push('\n');
            included_lines = included_lines.saturating_add(1);
            has_body |= line_index > 0 && !line.trim().is_empty();
        }
        if has_body && !content.trim().is_empty() {
            total_bytes = total_bytes.saturating_add(content.len());
            out.push(EvidenceSection {
                title: title.clone(),
                start_line: start.saturating_add(1),
                end_line: start.saturating_add(included_lines),
                source: "annual_report".into(),
                source_reference: String::new(),
                text: content,
            });
        }
    }
    if out.is_empty() {
        return Err(Error::NotFound(
            "no requested filing sections were extracted".into(),
        ));
    }
    Ok(out)
}

/// Bounded deterministic HTML-to-text pass for filing documents, followed by
/// the same heading extractor. This is intentionally a transparent lexical
/// extractor rather than a browser or a semantic parser.
pub fn extract_html_sections(
    html: &str,
    terms: &[&str],
    max_bytes: usize,
) -> Result<Vec<EvidenceSection>> {
    if html.len() > 32 * 1024 * 1024 {
        return Err(Error::Limit("filing HTML exceeds 32 MiB".into()));
    }
    let bytes = html.as_bytes();
    let mut out = String::with_capacity(html.len().min(MAX_EXCERPT_BYTES));
    let mut i = 0usize;
    let mut hidden: Option<&str> = None;
    let mut skip_link = false;
    while i < bytes.len() {
        if bytes.get(i).copied() == Some(b'<') {
            let tail = html.get(i..).unwrap_or("");
            let lower_prefix = tail
                .get(..tail.len().min(16))
                .unwrap_or("")
                .to_ascii_lowercase();
            if lower_prefix.starts_with("<script") {
                hidden = Some("script");
            }
            if lower_prefix.starts_with("<style") {
                hidden = Some("style");
            }
            let close = bytes
                .get(i..)
                .unwrap_or(&[])
                .iter()
                .position(|b| *b == b'>')
                .map(|n| i.saturating_add(n));
            let Some(end) = close else {
                break;
            };
            let tag_end = end.saturating_sub(i).saturating_add(1);
            if tag_end > 16_384 {
                return Err(Error::Limit("HTML tag exceeds 16 KiB".into()));
            }
            let lower = tail.get(..tag_end).unwrap_or("").to_ascii_lowercase();
            if let Some(tag) = hidden {
                if lower.starts_with(&format!("</{tag}")) {
                    hidden = None;
                }
            } else if skip_link {
                if lower.starts_with("</a") {
                    skip_link = false;
                }
            } else if lower.starts_with("<a") && lower.contains("href") && lower.contains('#') {
                // SEC tables of contents link to a later in-document target;
                // their link labels are not filing body evidence.
                skip_link = true;
            } else if lower.starts_with("<h1")
                || lower.starts_with("<h2")
                || lower.starts_with("<h3")
                || lower.starts_with("<h4")
            {
                out.push('\n');
                out.push('#');
                out.push(' ');
            } else if lower.starts_with("</h")
                || lower.starts_with("<p")
                || lower.starts_with("</p")
                || lower.starts_with("<div")
                || lower.starts_with("</div")
                || lower.starts_with("<tr")
                || lower.starts_with("</tr")
                || lower.starts_with("<br")
                || lower.starts_with("<li")
            {
                out.push('\n');
            }
            i = end.saturating_add(1);
            continue;
        }
        if hidden.is_none() && !skip_link {
            if html.get(i..).is_some_and(|tail| tail.starts_with('&'))
                && let Some((decoded, entity_len)) = html_entity(html.get(i..).unwrap_or(""))
            {
                if !decoded.is_control() || decoded == '\n' || decoded == '\t' {
                    out.push(decoded);
                }
                if out.len() > MAX_EXCERPT_BYTES.saturating_mul(16) {
                    return Err(Error::Limit("HTML extraction text exceeds bound".into()));
                }
                i = i.saturating_add(entity_len);
                continue;
            }
            let ch = html
                .get(i..)
                .unwrap_or("")
                .chars()
                .next()
                .ok_or_else(|| Error::Invalid("invalid UTF-8 boundary in HTML".into()))?;
            if !ch.is_control() || ch == '\n' || ch == '\t' {
                out.push(ch);
            }
            i = i.saturating_add(ch.len_utf8());
        } else {
            i = i.saturating_add(1);
        }
        if out.len() > MAX_EXCERPT_BYTES.saturating_mul(16) {
            return Err(Error::Limit("HTML extraction text exceeds bound".into()));
        }
    }
    let sections = extract_sections(&out, terms, max_bytes)?;
    if sections.is_empty() {
        return Err(Error::NotFound(
            "no requested filing sections were extracted".into(),
        ));
    }
    Ok(sections)
}

fn html_entity(entity: &str) -> Option<(char, usize)> {
    let named = [
        ("&nbsp;", ' '),
        ("&amp;", '&'),
        ("&quot;", '"'),
        ("&apos;", '\''),
        ("&lt;", '<'),
        ("&gt;", '>'),
        ("&rsquo;", '’'),
        ("&lsquo;", '‘'),
        ("&rdquo;", '”'),
        ("&ldquo;", '“'),
        ("&mdash;", '—'),
        ("&ndash;", '–'),
    ];
    for (encoded, decoded) in named {
        if entity
            .get(..encoded.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(encoded))
        {
            return Some((decoded, encoded.len()));
        }
    }
    let body = entity.strip_prefix("&#")?;
    let (digits, radix, prefix_len) = if body.starts_with('x') || body.starts_with('X') {
        (body.get(1..)?, 16u32, 3usize)
    } else {
        (body, 10u32, 2usize)
    };
    let end = digits
        .as_bytes()
        .iter()
        .take(9)
        .position(|byte| *byte == b';')?;
    if end == 0 || end > 8 {
        return None;
    }
    let value = u32::from_str_radix(digits.get(..end)?, radix).ok()?;
    let decoded = char::from_u32(value)?;
    let decoded = if decoded == '\u{00a0}' { ' ' } else { decoded };
    Some((decoded, prefix_len.saturating_add(end).saturating_add(1)))
}

fn heading(line: &str) -> Option<String> {
    let s = line.trim();
    if s.starts_with('#') {
        return Some(s.trim_start_matches('#').trim().to_string());
    }
    if s.len() <= 120
        && !s.is_empty()
        && (s.ends_with(':')
            || s.chars().all(|c| {
                c.is_ascii_uppercase()
                    || c.is_ascii_digit()
                    || c.is_whitespace()
                    || "&-/(),'.".contains(c)
            }))
    {
        return Some(s.trim_end_matches(':').to_string());
    }
    let lower = s.to_ascii_lowercase();
    if s.len() <= 240 && lower.starts_with("item ") {
        let tail = lower.strip_prefix("item ").unwrap_or("");
        if tail.chars().next().is_some_and(|ch| ch.is_ascii_digit()) {
            return Some(s.to_string());
        }
    }
    None
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct PackQuestion {
    pub id: String,
    pub text: String,
    pub filter: u8,
    pub source: String,
    pub owner: bool,
    pub run_level: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct PackSource {
    pub kind: String,
    pub reference: String,
    pub hash: String,
}

#[derive(Clone, Debug)]
pub struct WebEvidence {
    pub reference: String,
    pub text: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct PackAssemblyInput {
    pub subject_id: String,
    pub stage: String,
    pub group_filters: Vec<u8>,
    pub filing_id: String,
    pub filing_hash: String,
    pub proxy_id: Option<String>,
    pub annual_report_html: Option<Vec<u8>>,
    pub proxy_html: Option<Vec<u8>>,
    pub web_evidence: Vec<WebEvidence>,
    pub computed_facts: BTreeMap<String, String>,
    pub owner_inputs: BTreeMap<String, String>,
    pub raised_flags: Vec<String>,
    pub max_excerpt_bytes: usize,
}

#[derive(Clone, Debug)]
pub struct PackIdentity {
    pub subject_id: String,
    pub filing_id: String,
    pub filing_hash: String,
}

#[derive(Clone, Debug)]
pub struct PackContent {
    pub sections: Vec<EvidenceSection>,
    pub computed_facts: BTreeMap<String, String>,
    pub raised_flags: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct EvidencePack {
    pub schema_version: u32,
    pub registry_version: String,
    pub registry_hash: String,
    pub stage: String,
    pub subject_id: String,
    pub filing_id: String,
    pub filing_hash: String,
    pub source_refs: Vec<PackSource>,
    pub owner_inputs: BTreeMap<String, String>,
    pub scope_filters: Vec<u8>,
    pub sections: Vec<EvidenceSection>,
    pub computed_facts: BTreeMap<String, String>,
    pub raised_flags: Vec<String>,
    pub extraction_gaps: Vec<String>,
    pub questions: Vec<PackQuestion>,
    pub hash: String,
}

impl EvidencePack {
    pub fn build(
        registry: &QuestionRegistry,
        stage: &str,
        identity: PackIdentity,
        content: PackContent,
    ) -> Result<Self> {
        let PackContent {
            sections,
            computed_facts,
            mut raised_flags,
        } = content;
        registry.validate()?;
        if !["light", "deep", "run"].contains(&stage)
            || identity.subject_id.is_empty()
            || identity.filing_id.is_empty()
            || identity.filing_hash.len() != 64
        {
            return Err(Error::Invalid("invalid pack identity or stage".into()));
        }
        raised_flags.sort();
        raised_flags.dedup();
        let source_refs = if sections
            .iter()
            .any(|section| section.source == "annual_report")
        {
            vec![PackSource {
                kind: "annual_report".into(),
                reference: identity.filing_id.clone(),
                hash: identity.filing_hash.clone(),
            }]
        } else {
            Vec::new()
        };
        let questions: Vec<PackQuestion> = registry
            .stage_questions(stage)
            .into_iter()
            .map(|q| PackQuestion {
                id: q.id.clone(),
                text: q.text.clone(),
                filter: q.filter,
                source: q.source.clone(),
                owner: q.owner,
                run_level: q.run_level,
            })
            .collect();
        let scope_filters: BTreeSet<u8> = questions
            .iter()
            .filter_map(|packed| {
                registry
                    .questions
                    .iter()
                    .find(|q| q.id == packed.id)
                    .map(|q| q.filter)
            })
            .collect();
        let mut pack = Self {
            schema_version: 1,
            registry_version: registry.version.clone(),
            registry_hash: registry.canonical_hash()?,
            stage: stage.into(),
            subject_id: identity.subject_id.clone(),
            filing_id: identity.filing_id.clone(),
            filing_hash: identity.filing_hash.clone(),
            source_refs,
            owner_inputs: BTreeMap::new(),
            scope_filters: scope_filters.into_iter().collect(),
            sections,
            computed_facts,
            raised_flags,
            extraction_gaps: Vec::new(),
            questions,
            hash: String::new(),
        };
        let bytes = serde_json::to_vec(&pack)?;
        if bytes.len() > MAX_PACK_BYTES {
            return Err(Error::Limit("evidence pack exceeds 2 MiB".into()));
        }
        pack.hash = hash_bytes(&bytes)?;
        Ok(pack)
    }
    pub fn text(&self) -> Result<String> {
        let mut s = format!(
            "Pack {} | {} | stage={} | registry={} ({})\n",
            self.hash, self.subject_id, self.stage, self.registry_version, self.registry_hash
        );
        for (i, section) in self.sections.iter().enumerate() {
            s.push_str(&format!(
                "\n[section:{} source:{} ref:{} lines:{}-{} title:{}]\n{}",
                i,
                section.source,
                section.source_reference,
                section.start_line,
                section.end_line,
                section.title,
                section.text
            ));
        }
        for (k, v) in &self.computed_facts {
            s.push_str(&format!("\n[computed:{k}] {v}"));
        }
        for flag in &self.raised_flags {
            s.push_str(&format!("\n[raised_flag] {flag}"));
        }
        for gap in &self.extraction_gaps {
            s.push_str(&format!("\n[extraction_gap] {gap}"));
        }
        for question in &self.questions {
            s.push_str(&format!(
                "\n[question:{} source:{} owner:{} run_level:{}] {}",
                question.id, question.source, question.owner, question.run_level, question.text
            ));
        }
        for (id, value) in &self.owner_inputs {
            s.push_str(&format!("\n[owner_input:{id}] {value}"));
        }
        if s.len() > MAX_PACK_BYTES {
            return Err(Error::Limit("rendered pack exceeds 2 MiB".into()));
        }
        Ok(s)
    }

    pub fn assemble(registry: &QuestionRegistry, input: PackAssemblyInput) -> Result<Self> {
        if input.max_excerpt_bytes == 0 || input.max_excerpt_bytes > MAX_EXCERPT_BYTES {
            return Err(Error::Limit("excerpt cap outside configured bound".into()));
        }
        if input.group_filters.is_empty()
            || input.group_filters.iter().any(|f| !(1..=7).contains(f))
        {
            return Err(Error::Invalid(
                "pack assembly requires explicit filter group".into(),
            ));
        }
        if input.web_evidence.len() > 32
            || input.computed_facts.len() > 4_096
            || input.owner_inputs.len() > MAX_QUESTIONS
            || input.raised_flags.len() > MAX_QUESTIONS
        {
            return Err(Error::Limit(
                "pack assembly collection exceeds bound".into(),
            ));
        }
        let scope: BTreeSet<u8> = input.group_filters.iter().copied().collect();
        let questions: Vec<&Question> = registry
            .stage_questions(&input.stage)
            .into_iter()
            .filter(|q| q.answer_required)
            .filter(|q| scope.contains(&q.filter))
            .collect();
        if questions.is_empty() {
            return Err(Error::Invalid(
                "requested pack scope has no registry questions".into(),
            ));
        }
        let mut sections = Vec::new();
        let mut source_refs = Vec::new();
        let mut extraction_gaps = Vec::new();
        let mut web_evidence = input.web_evidence.clone();
        web_evidence.sort_by(|a, b| a.reference.cmp(&b.reference));
        let mut web_ids = BTreeSet::new();
        let mut web_bytes = 0usize;
        for item in &web_evidence {
            web_bytes = web_bytes
                .checked_add(item.text.len())
                .ok_or_else(|| Error::Limit("web evidence size overflow".into()))?;
            if item.reference.is_empty()
                || item.reference.len() > 2_048
                || !web_ids.insert(item.reference.as_str())
            {
                return Err(Error::Invalid(
                    "web evidence references must be unique and named".into(),
                ));
            }
        }
        if web_bytes > 32 * 1024 * 1024 {
            return Err(Error::Limit("aggregate web evidence exceeds 32 MiB".into()));
        }
        let needs_annual = questions.iter().any(|q| q.source == "annual_report");
        let needs_proxy = questions.iter().any(|q| q.source == "proxy");
        let needs_web = questions.iter().any(|q| q.source == "web");
        let required_source_count = [
            needs_annual,
            needs_proxy,
            needs_web && !web_evidence.is_empty(),
        ]
        .iter()
        .filter(|required| **required)
        .count();
        let source_budget = if required_source_count == 0 {
            input.max_excerpt_bytes
        } else {
            input
                .max_excerpt_bytes
                .checked_div(required_source_count)
                .ok_or_else(|| Error::Invalid("no source excerpt budget".into()))?
        };
        if needs_annual {
            let bytes = input.annual_report_html.as_ref().ok_or_else(|| {
                Error::NotFound("annual report text missing for pack scope".into())
            })?;
            let html = std::str::from_utf8(bytes)
                .map_err(|_| Error::Invalid("annual report text is not UTF-8".into()))?;
            if hash_bytes(bytes)? != input.filing_hash {
                return Err(Error::Integrity(
                    "annual report hash does not match pack filing hash".into(),
                ));
            }
            let mut extracted =
                extract_html_sections(html, &section_terms(&input.stage, &scope), source_budget)?;
            for section in &mut extracted {
                section.source_reference = input.filing_id.clone();
            }
            source_refs.push(PackSource {
                kind: "annual_report".into(),
                reference: input.filing_id.clone(),
                hash: input.filing_hash.clone(),
            });
            sections.extend(extracted);
        }
        if needs_proxy {
            let bytes = input.proxy_html.as_ref().ok_or_else(|| {
                Error::NotFound("proxy statement text missing for pack scope".into())
            })?;
            let html = std::str::from_utf8(bytes)
                .map_err(|_| Error::Invalid("proxy statement text is not UTF-8".into()))?;
            let mut extracted =
                extract_html_sections(html, &section_terms(&input.stage, &scope), source_budget)?;
            let proxy_id = input
                .proxy_id
                .as_deref()
                .ok_or_else(|| Error::NotFound("proxy source identifier missing".into()))?;
            for section in &mut extracted {
                section.source = "proxy".into();
                section.source_reference = proxy_id.into();
            }
            source_refs.push(PackSource {
                kind: "proxy".into(),
                reference: proxy_id.into(),
                hash: hash_bytes(bytes)?,
            });
            sections.extend(extracted);
        }
        if needs_web && web_evidence.is_empty() {
            extraction_gaps.push("web evidence not supplied".into());
        }
        if needs_web && !web_evidence.is_empty() {
            for web in &web_evidence {
                let text = std::str::from_utf8(&web.text)
                    .map_err(|_| Error::Invalid("web evidence is not UTF-8".into()))?;
                let remaining = source_budget
                    .checked_div(web_evidence.len())
                    .ok_or_else(|| Error::Invalid("no web evidence excerpt budget".into()))?;
                if remaining == 0 {
                    return Err(Error::Limit(
                        "web evidence allocation below one byte".into(),
                    ));
                }
                let mut extracted = vec![plain_text_section(text, "web", remaining)?];
                for section in &mut extracted {
                    section.source_reference = web.reference.clone();
                }
                source_refs.push(PackSource {
                    kind: "web".into(),
                    reference: web.reference.clone(),
                    hash: hash_bytes(&web.text)?,
                });
                sections.extend(extracted);
            }
        }
        let pack_flags = if carries_flags(&input.stage, &input.group_filters) {
            input.raised_flags
        } else {
            Vec::new()
        };
        let mut pack = if input.stage == "deep" {
            Self::build_group(
                registry,
                PackIdentity {
                    subject_id: input.subject_id.clone(),
                    filing_id: input.filing_id.clone(),
                    filing_hash: input.filing_hash.clone(),
                },
                &input.group_filters,
                PackContent {
                    sections,
                    computed_facts: input.computed_facts,
                    raised_flags: pack_flags,
                },
            )?
        } else {
            Self::build(
                registry,
                &input.stage,
                PackIdentity {
                    subject_id: input.subject_id.clone(),
                    filing_id: input.filing_id.clone(),
                    filing_hash: input.filing_hash.clone(),
                },
                PackContent {
                    sections,
                    computed_facts: input.computed_facts,
                    raised_flags: pack_flags,
                },
            )?
        };
        pack.scope_filters = scope.into_iter().collect();
        pack.source_refs = source_refs;
        pack.extraction_gaps = extraction_gaps;
        for (key, value) in input.owner_inputs {
            let normalized = key.strip_prefix("owner:").unwrap_or(&key).to_string();
            if value.len() > 16 * 1024
                || value.split_whitespace().count() > MAX_ANSWER_WORDS
                || !pack.questions.iter().any(|q| q.id == normalized && q.owner)
            {
                return Err(Error::Invalid(format!(
                    "invalid or oversized owner input {key}"
                )));
            }
            pack.owner_inputs.insert(normalized, value);
        }
        rehash_pack(&mut pack)?;
        Ok(pack)
    }
    pub fn build_group(
        registry: &QuestionRegistry,
        identity: PackIdentity,
        filters: &[u8],
        content: PackContent,
    ) -> Result<Self> {
        if filters.is_empty() || filters.len() > 7 || filters.iter().any(|f| !(1..=7).contains(f)) {
            return Err(Error::Invalid(
                "deep group must name one or more filters in 1..7".into(),
            ));
        }
        let mut pack = Self::build(registry, "deep", identity, content)?;
        let selected: BTreeSet<u8> = filters.iter().copied().collect();
        pack.questions.retain(|q| {
            registry
                .questions
                .iter()
                .any(|x| x.id == q.id && selected.contains(&x.filter))
        });
        pack.scope_filters = filters
            .iter()
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if pack.questions.is_empty() {
            return Err(Error::Invalid(
                "deep group has no registered questions".into(),
            ));
        }
        pack.hash = String::new();
        let bytes = serde_json::to_vec(&pack)?;
        if bytes.len() > MAX_PACK_BYTES {
            return Err(Error::Limit("evidence pack exceeds 2 MiB".into()));
        }
        pack.hash = hash_bytes(&bytes)?;
        Ok(pack)
    }
}

fn plain_text_section(text: &str, source: &str, max_bytes: usize) -> Result<EvidenceSection> {
    if text.len() > 32 * 1024 * 1024 || max_bytes == 0 {
        return Err(Error::Limit("web evidence size outside bounds".into()));
    }
    let mut kept = String::new();
    for line in text.lines() {
        let needed = line.len().saturating_add(1);
        if kept.len().saturating_add(needed) > max_bytes {
            break;
        }
        kept.push_str(line);
        kept.push('\n');
    }
    if kept.trim().is_empty() {
        return Err(Error::NotFound("web evidence contains no text".into()));
    }
    Ok(EvidenceSection {
        title: "Web evidence".into(),
        start_line: 1,
        end_line: kept.lines().count(),
        source: source.into(),
        source_reference: String::new(),
        text: kept,
    })
}

pub(crate) fn section_terms(stage: &str, filters: &BTreeSet<u8>) -> Vec<&'static str> {
    if stage == "light" {
        return vec![
            "business",
            "overview",
            "product",
            "service",
            "customer",
            "competition",
            "risk",
            "management",
            "executive",
            "compensation",
            "governance",
        ];
    }
    let mut terms = Vec::new();
    for filter in filters {
        let candidates: &[&str] = match filter {
            1 => &[
                "business",
                "demand",
                "product",
                "customer",
                "competition",
                "industry",
                "risk",
            ],
            2 => &[
                "business",
                "customer",
                "competition",
                "industry",
                "product",
                "risk",
            ],
            3 => &[
                "management",
                "compensation",
                "director",
                "governance",
                "capital allocation",
                "executive",
                "risk",
            ],
            4 => &[
                "risk",
                "debt",
                "liquidity",
                "asset",
                "earnings",
                "cash",
                "market risk",
            ],
            5 => &[
                "risk",
                "competition",
                "legal",
                "technology",
                "customer",
                "industry",
                "management",
            ],
            6 => &[
                "product",
                "research",
                "development",
                "sales",
                "marketing",
                "employee",
                "management",
                "accounting",
                "industry",
            ],
            _ => &["risk", "market", "competition"],
        };
        terms.extend_from_slice(candidates);
    }
    terms.sort_unstable();
    terms.dedup();
    terms
}

fn rehash_pack(pack: &mut EvidencePack) -> Result<()> {
    pack.hash.clear();
    let bytes = serde_json::to_vec(pack)?;
    if bytes.len() > MAX_PACK_BYTES {
        return Err(Error::Limit("evidence pack exceeds 2 MiB".into()));
    }
    pack.hash = hash_bytes(&bytes)?;
    Ok(())
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Assessment {
    Favorable,
    Unfavorable,
    Neutral,
    Unknown,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    High,
    Medium,
    Low,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Pass,
    Fail,
    Unknown,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CertaintyTier {
    A,
    B,
    C,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Answer {
    pub question_id: String,
    pub answer: String,
    pub assessment: Assessment,
    pub quote: String,
    pub location: String,
    pub confidence: Confidence,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FilterAnswer {
    pub filter: u8,
    pub verdict: Verdict,
    #[serde(default)]
    pub fail_basis: Vec<String>,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AnswerFile {
    pub schema_version: u32,
    pub pack_hash: String,
    pub registry_version: String,
    pub prompt_version: String,
    pub model_name: String,
    pub answered_at: String,
    pub answers: Vec<Answer>,
    pub filters: Vec<FilterAnswer>,
    pub certainty_tier: Option<CertaintyTier>,
    #[serde(default)]
    pub owner_notes: BTreeMap<String, String>,
    pub run_note: Option<String>,
    #[serde(default)]
    pub session_input_tokens: Option<u64>,
    #[serde(default)]
    pub session_output_tokens: Option<u64>,
    #[serde(default)]
    pub flag_answers: BTreeMap<String, String>,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Verification {
    pub answers: Vec<Answer>,
    pub filters: Vec<FilterAnswer>,
    pub issues: Vec<String>,
    pub complete: bool,
    pub certainty_tier: Option<CertaintyTier>,
    pub owner_notes: BTreeMap<String, String>,
    pub run_note: Option<String>,
    pub run_level_complete: bool,
    pub session_input_tokens: Option<u64>,
    pub session_output_tokens: Option<u64>,
}

/// Validates coverage, exact quote presence and fail basis. Any unverifiable
/// quote is downgraded to unknown; unsupported filter fails are downgraded too.
pub fn verify_answers(
    pack: &EvidencePack,
    registry: &QuestionRegistry,
    input: AnswerFile,
) -> Result<Verification> {
    let mut integrity_copy = pack.clone();
    let supplied_hash = integrity_copy.hash.clone();
    integrity_copy.hash.clear();
    if hash_bytes(&serde_json::to_vec(&integrity_copy)?)? != supplied_hash {
        return Err(Error::Integrity(
            "evidence pack content hash mismatch".into(),
        ));
    }
    if input.schema_version != 1
        || input.pack_hash != pack.hash
        || input.registry_version != pack.registry_version
    {
        return Err(Error::Integrity(
            "answer schema, pack hash, or registry version mismatch".into(),
        ));
    }
    if pack.stage == "light" && input.certainty_tier.is_none() {
        return Err(Error::Invalid(
            "light answer must assign a certainty tier".into(),
        ));
    }
    let expected: BTreeSet<String> = pack.questions.iter().map(|q| q.id.clone()).collect();
    if expected
        .iter()
        .any(|id| !registry.questions.iter().any(|q| q.id == *id))
    {
        return Err(Error::Integrity(
            "pack references unregistered question".into(),
        ));
    }
    let registry_expected: BTreeSet<String> = registry
        .stage_questions(&pack.stage)
        .into_iter()
        .filter(|q| pack.scope_filters.contains(&q.filter))
        .map(|q| q.id.clone())
        .collect();
    if expected != registry_expected {
        return Err(Error::Integrity(
            "pack question coverage does not match its registry scope".into(),
        ));
    }
    let mut seen = BTreeSet::new();
    let mut issues = Vec::new();
    let mut answers = input.answers;
    for a in &mut answers {
        if !expected.contains(&a.question_id) || !seen.insert(a.question_id.clone()) {
            return Err(Error::Invalid(format!(
                "unexpected or duplicate answer {}",
                a.question_id
            )));
        }
        if a.answer.split_whitespace().count() > MAX_ANSWER_WORDS {
            return Err(Error::Limit(format!(
                "answer {} exceeds 60 words",
                a.question_id
            )));
        }
        let question = registry
            .questions
            .iter()
            .find(|q| q.id == a.question_id)
            .ok_or_else(|| Error::Integrity("answer question missing from registry".into()))?;
        if question.owner {
            if let Some(owner_text) = pack
                .owner_inputs
                .get(&question.id)
                .filter(|v| !v.trim().is_empty())
            {
                a.assessment = Assessment::Neutral;
                a.answer = owner_text.clone();
                a.quote = owner_text.clone();
                a.location = format!("computed:owner:{}", question.id);
                a.confidence = Confidence::High;
            } else {
                a.assessment = Assessment::Unknown;
                a.answer.clear();
                a.quote.clear();
                a.location.clear();
            }
        }
        let source_matches = match question.source.as_str() {
            "computed" => {
                a.location.starts_with("computed:") && !a.location.starts_with("computed:owner:")
            }
            "owner" => a.location == format!("computed:owner:{}", question.id),
            source => section_source(pack, &a.location) == Some(source),
        };
        let quote_is_empty = a.quote.is_empty() && a.location.is_empty();
        if !quote_is_empty
            && (!quote_location_valid(pack, &a.quote, &a.location) || !source_matches)
            || (a.assessment != Assessment::Unknown
                && !quote_location_valid(pack, &a.quote, &a.location))
        {
            a.assessment = Assessment::Unknown;
            a.quote.clear();
            a.location.clear();
            issues.push(format!(
                "{}: quote not verified; assessment downgraded",
                a.question_id
            ));
        }
        if a.assessment != Assessment::Unknown
            && section_source(pack, &a.location) == Some("web")
            && a.confidence != Confidence::Low
        {
            return Err(Error::Invalid(format!(
                "web-supported answer {} must use low confidence",
                a.question_id
            )));
        }
    }
    for id in expected.difference(&seen) {
        issues.push(format!("missing answer {id}"));
    }
    let assessments: BTreeMap<String, Assessment> = answers
        .iter()
        .map(|a| (a.question_id.clone(), a.assessment.clone()))
        .collect();
    for flag in &pack.raised_flags {
        let Some(id) = input.flag_answers.get(flag) else {
            return Err(Error::Invalid(format!(
                "raised flag {flag} has no named answer"
            )));
        };
        if !expected.contains(id) {
            return Err(Error::Invalid(format!(
                "raised flag {flag} is not mapped to a question in this pack"
            )));
        }
        let flag_addressed = answers
            .iter()
            .find(|answer| answer.question_id == *id)
            .is_some_and(|answer| {
                answer
                    .answer
                    .to_ascii_lowercase()
                    .contains(&flag.to_ascii_lowercase())
            });
        if !flag_addressed {
            return Err(Error::Invalid(format!(
                "raised flag {flag} is not mentioned in its named answer"
            )));
        }
    }
    let qmap: BTreeMap<String, &Question> = registry
        .questions
        .iter()
        .map(|q| (q.id.clone(), q))
        .collect();
    let mut filters = input.filters;
    filters.sort_by_key(|f| f.filter);
    let mut filter_seen = BTreeSet::new();
    let required_filters: BTreeSet<u8> = pack
        .questions
        .iter()
        .filter_map(|id| {
            registry
                .questions
                .iter()
                .find(|q| q.id == id.id)
                .map(|q| q.filter)
        })
        .collect();
    if filters.len() != required_filters.len()
        || filters.iter().map(|f| f.filter).collect::<BTreeSet<_>>() != required_filters
    {
        return Err(Error::Invalid(
            "answer file must include exactly one verdict for each filter in its pack".into(),
        ));
    }
    for f in &mut filters {
        if f.filter == 0 || f.filter > 7 {
            return Err(Error::Invalid("filter outside 1..7".into()));
        }
        if !filter_seen.insert(f.filter) {
            return Err(Error::Invalid(format!(
                "duplicate filter verdict {}",
                f.filter
            )));
        }
        if f.verdict != Verdict::Fail && !f.fail_basis.is_empty() {
            return Err(Error::Invalid(format!(
                "filter {} supplies fail basis without a fail verdict",
                f.filter
            )));
        }
        if f.verdict == Verdict::Fail {
            let supported = !f.fail_basis.is_empty()
                && f.fail_basis.iter().all(|id| {
                    qmap.get(id).is_some_and(|q| {
                        q.filter == f.filter
                            && q.basis_for_fail
                            && ["annual_report", "proxy"].contains(&q.source.as_str())
                    }) && assessments.get(id) == Some(&Assessment::Unfavorable)
                        && answers
                            .iter()
                            .find(|a| a.question_id == *id)
                            .is_some_and(|a| {
                                section_source(pack, &a.location)
                                    == qmap.get(id).map(|q| q.source.as_str())
                            })
                });
            if !supported {
                f.verdict = Verdict::Unknown;
                f.fail_basis.clear();
                issues.push(format!(
                    "filter {} fail unsupported; verdict downgraded",
                    f.filter
                ));
            }
        }
    }
    let complete = expected.iter().all(|id| seen.contains(id));
    if !complete {
        return Err(Error::Invalid(
            "answer file does not cover every registry question for this stage".into(),
        ));
    }
    let run_level_complete = input
        .run_note
        .as_deref()
        .is_some_and(|n| !n.trim().is_empty());
    Ok(Verification {
        answers,
        filters,
        issues,
        complete,
        certainty_tier: input.certainty_tier,
        owner_notes: input.owner_notes,
        run_note: input.run_note,
        run_level_complete,
        session_input_tokens: input.session_input_tokens,
        session_output_tokens: input.session_output_tokens,
    })
}

fn quote_location_valid(pack: &EvidencePack, quote: &str, location: &str) -> bool {
    if quote.is_empty() || location.is_empty() {
        return false;
    }
    pack.sections.iter().enumerate().any(|(i, s)| {
        let Some((section_index, line_number)) = parse_section_location(location) else {
            return false;
        };
        if section_index != i {
            return false;
        }
        let Some(offset) = s.text.find(quote) else {
            return false;
        };
        let quote_line = s
            .start_line
            .saturating_add(s.text.bytes().take(offset).filter(|b| *b == b'\n').count());
        quote_line == line_number
    }) || pack
        .computed_facts
        .iter()
        .any(|(k, v)| location == format!("computed:{k}") && v.contains(quote))
        || pack
            .owner_inputs
            .iter()
            .any(|(k, v)| location == format!("computed:owner:{k}") && v == quote)
}
fn section_source<'a>(pack: &'a EvidencePack, location: &str) -> Option<&'a str> {
    let rest = location.strip_prefix("section:")?;
    let (number, _) = rest.split_once(':')?;
    let index = number.parse::<usize>().ok()?;
    pack.sections.get(index).map(|s| s.source.as_str())
}
fn parse_section_location(location: &str) -> Option<(usize, usize)> {
    let rest = location.strip_prefix("section:")?;
    let (section, line) = rest.split_once(':')?;
    Some((section.parse().ok()?, line.parse().ok()?))
}
fn hash_bytes(b: &[u8]) -> Result<String> {
    let mut h = Sha256::new();
    h.update(b);
    let out = h.finalize();
    let mut s = String::with_capacity(64);
    for byte in out {
        s.push_str(&format!("{byte:02x}"));
    }
    Ok(s)
}
fn read_bounded(path: &Path, limit: u64) -> Result<String> {
    let metadata = fs::metadata(path)?;
    if metadata.len() > limit {
        return Err(Error::Limit(
            "source document exceeds configured bound".into(),
        ));
    }
    Ok(fs::read_to_string(path)?)
}
fn is_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}
