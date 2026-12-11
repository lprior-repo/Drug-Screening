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

mod source_acceptance;

pub const REGISTRY_VERSION: &str = "owner-framework-2026-12-03-v1";
pub const MAX_PACK_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_QUESTIONS: usize = 512;
pub const MAX_REGISTRY_BYTES: u64 = 2 * 1024 * 1024;
const MAX_STRUCTURAL_HEADING_SCANS: usize = 256;
const MAX_STRUCTURAL_HEADING_LOOKAHEAD: usize = 8 * 1024;
const MAX_HTML_TAG_BYTES: usize = 16 * 1024;
const MAX_INLINE_XBRL_RELATIONSHIP_TAG_BYTES: usize = 32 * 1024;
const MAX_INLINE_XBRL_HEADER_BYTES: usize = 2 * 1024 * 1024;
const MAX_INLINE_XBRL_TAG_DEPTH: usize = 64;
const MAX_INLINE_XBRL_RELATIONSHIPS: usize = 16;
const MAX_HTML_BYTES: usize = 32 * 1024 * 1024;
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
    /// Parse a caller-supplied registry against its explicitly supplied
    /// authoritative framework source, independent of the process working
    /// directory.
    pub fn from_toml_with_framework(input: &str, source_text: &str) -> Result<Self> {
        let registry = Self::parse_toml(input)?;
        registry.validate_source_lines(source_text)?;
        Ok(registry)
    }
    /// Parse an immutable registry embedded in a frozen run. Its authoritative
    /// source was verified at intake; replay must not consult mutable files or
    /// the caller's current working directory.
    pub fn from_frozen_toml(input: &str) -> Result<Self> {
        Self::parse_toml(input)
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

pub(crate) fn group_source_evidence_acceptable(pack: &EvidencePack) -> bool {
    source_acceptance::pack_is_acceptable(pack)
}

pub(crate) fn light_business_description_candidate(section: &EvidenceSection) -> bool {
    source_acceptance::is_business_description(section)
}

pub(crate) fn group_sections_acceptable(
    stage: &str,
    filters: &[u8],
    annual_sections: &[&EvidenceSection],
) -> bool {
    source_acceptance::validate_sections(stage, filters, annual_sections).is_ok()
}

pub(crate) fn deep12_business_sections_acceptable(annual_sections: &[&EvidenceSection]) -> bool {
    source_acceptance::deep12_business_sections_acceptable(annual_sections)
}

pub(crate) fn current_annual_source_acceptable(
    stage: &str,
    filters: &[u8],
    annual_sections: &[&EvidenceSection],
) -> bool {
    if stage == "deep" && filters == [1, 2] {
        deep12_business_sections_acceptable(annual_sections)
    } else {
        group_sections_acceptable(stage, filters, annual_sections)
    }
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
        let structural_heading = lines
            .get(*start)
            .is_some_and(|line| line.trim_start().starts_with("#@"));
        let remaining = max_bytes.saturating_sub(total_bytes);
        if remaining == 0 {
            break;
        }
        for (line_index, line) in lines.iter().take(end).skip(*start).enumerate() {
            let needed = line.len().saturating_add(1);
            if content.len().saturating_add(needed) > remaining {
                break;
            }
            if line_index == 0 && structural_heading {
                let normalized = line
                    .trim_start()
                    .strip_prefix("#@")
                    .unwrap_or(line)
                    .trim_start();
                content.push_str("# ");
                content.push_str(normalized);
            } else {
                content.push_str(line);
            }
            content.push('\n');
            included_lines = included_lines.saturating_add(1);
            has_body |= line_index > 0 && !line.trim().is_empty();
        }
        let substantive_words = content
            .lines()
            .skip(1)
            .map(|line| line.split_whitespace().count())
            .fold(0usize, usize::saturating_add);
        if has_body
            && !content.trim().is_empty()
            && (!structural_heading || substantive_words >= 40)
        {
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
    match extract_html_sections_legacy(html, terms, max_bytes) {
        Ok(sections) => Ok(sections),
        Err(Error::Limit(detail)) if detail == "HTML tag exceeds 16 KiB" => {
            let Some((start, end)) = validated_inline_xbrl_header(html) else {
                return Err(Error::Limit(detail));
            };
            let Some(without_header) = html.get(..start).zip(html.get(end..)) else {
                return Err(Error::Limit(detail));
            };
            let removed_len = end
                .checked_sub(start)
                .ok_or_else(|| Error::Invalid("validated inline XBRL range is reversed".into()))?;
            let visible_len = html.len().checked_sub(removed_len).ok_or_else(|| {
                Error::Invalid("validated inline XBRL range exceeds source".into())
            })?;
            let mut visible = String::with_capacity(visible_len);
            visible.push_str(without_header.0);
            visible.push_str(without_header.1);
            let Some(visible) = suppress_html_comments(&visible) else {
                return Err(Error::Limit(detail));
            };
            extract_html_sections_legacy(&visible, terms, max_bytes)
        }
        Err(error) => Err(error),
    }
}

/// Extract the issuer's Item 1 business description from the full annual filing.
/// This is a narrow fallback for source review: a linked table-of-contents entry
/// is not a heading, and the candidate must end at the filing's Item 1A risk
/// heading before it can be returned.
pub fn extract_business_body(html: &str, max_bytes: usize) -> Result<EvidenceSection> {
    if max_bytes == 0 || max_bytes > MAX_EXCERPT_BYTES {
        return Err(Error::Limit(
            "business excerpt size outside configured bound".into(),
        ));
    }
    extract_raw_business_body(html, max_bytes)
}

fn extract_raw_business_body(html: &str, max_bytes: usize) -> Result<EvidenceSection> {
    const MAX_FALLBACK_BUSINESS_WINDOW_BYTES: usize = 512 * 1024;
    let headings = business_headings(html)?;
    for start in headings
        .iter()
        .filter(|heading| is_item_one_business_title(&heading.title))
    {
        let end_offset = headings
            .iter()
            .find(|heading| heading.start >= start.end && is_item_one_a_title(&heading.title))
            .or_else(|| {
                headings.iter().find(|heading| {
                    heading.start >= start.end && is_item_one_fallback_end_title(&heading.title)
                })
            })
            .map(|heading| heading.start)
            .unwrap_or_else(|| {
                let mut limit = start
                    .end
                    .saturating_add(MAX_FALLBACK_BUSINESS_WINDOW_BYTES)
                    .min(html.len());
                while limit > start.end && !html.is_char_boundary(limit) {
                    limit = limit.saturating_sub(1);
                }
                if limit < html.len()
                    && let Some(last_gt) = html
                        .as_bytes()
                        .get(start.end..limit)
                        .and_then(|slice| slice.iter().rposition(|byte| *byte == b'>'))
                {
                    start.end.saturating_add(last_gt).saturating_add(1)
                } else {
                    limit
                }
            });
        let body_html = html
            .get(start.end..end_offset)
            .ok_or_else(|| Error::Invalid("business section source range changed".into()))?;
        if body_html.len() > 8 * 1024 * 1024 {
            continue;
        }
        let body = match business_visible_text(body_html) {
            Ok(visible) => normalize_business_text(&visible),
            Err(Error::NotFound(_)) => continue,
            Err(error) => return Err(error),
        };
        if body.trim().is_empty() {
            continue;
        }
        let source_start_line = business_source_line(html, start.end);
        let mut section = EvidenceSection {
            title: start.title.clone(),
            start_line: source_start_line,
            end_line: source_start_line,
            source: "annual_report".into(),
            source_reference: String::new(),
            text: body,
        };
        if section.text.len() > max_bytes {
            truncate_business_section(&mut section, max_bytes);
        }
        section.end_line = business_excerpt_end_line(&section);
        if section.text.trim().is_empty() {
            continue;
        }
        return Ok(section);
    }
    Err(Error::NotFound(
        "no substantive structural Item 1 business body was found".into(),
    ))
}

fn truncate_business_section(section: &mut EvidenceSection, max_bytes: usize) {
    let mut end = max_bytes.min(section.text.len());
    while end > 0 && !section.text.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    if let Some(last_line) = section.text.get(..end).and_then(|text| text.rfind('\n')) {
        end = last_line;
    }
    section.text.truncate(end);
    section.end_line = business_excerpt_end_line(section);
}

fn business_source_line(html: &str, offset: usize) -> usize {
    html.as_bytes()
        .get(..offset.min(html.len()))
        .unwrap_or(&[])
        .iter()
        .filter(|byte| **byte == b'\n')
        .count()
        .saturating_add(1)
}

fn business_excerpt_end_line(section: &EvidenceSection) -> usize {
    let last_content = section
        .text
        .char_indices()
        .rev()
        .find(|(_, character)| !character.is_whitespace())
        .map_or(0, |(offset, _)| offset);
    section.start_line.saturating_add(
        section
            .text
            .get(..last_content)
            .unwrap_or("")
            .bytes()
            .filter(|byte| *byte == b'\n')
            .count(),
    )
}

#[derive(Clone, Debug)]
struct BusinessHeading {
    title: String,
    start: usize,
    end: usize,
}

#[derive(Clone, Debug)]
struct BusinessOpenTag {
    name: String,
    start: usize,
    content_start: usize,
    hidden: bool,
    linked_toc: bool,
    candidate: bool,
}

fn business_headings(html: &str) -> Result<Vec<BusinessHeading>> {
    const MAX_TAG_DEPTH: usize = 128;
    const MAX_CANDIDATES: usize = 256;
    const MAX_TAG_BYTES: usize = 16 * 1024;
    let bytes = html.as_bytes();
    let mut cursor = 0usize;
    let mut stack: Vec<BusinessOpenTag> = Vec::new();
    let mut headings = Vec::new();
    let mut comment = false;
    let mut raw_text: Option<String> = None;
    let xbrl_header = validated_inline_xbrl_header(html);
    while cursor < bytes.len() {
        if xbrl_header.is_some_and(|(start, _)| cursor == start)
            && let Some((_, end)) = xbrl_header
        {
            cursor = end;
            continue;
        }
        if comment {
            let Some(relative_end) = bytes
                .get(cursor..)
                .and_then(|tail| tail.windows(3).position(|window| window == b"-->"))
            else {
                return Err(Error::NotFound("unterminated HTML comment".into()));
            };
            let end = cursor.saturating_add(relative_end).saturating_add(3);
            cursor = end;
            comment = false;
            continue;
        }
        if let Some(name) = raw_text.clone() {
            let needle = format!("</{name}");
            let Some(close) = find_raw_close(bytes, needle.as_bytes(), name.len(), cursor) else {
                return Err(Error::NotFound("unterminated hidden HTML block".into()));
            };
            let Some(end) = find_html_tag_end(bytes, close, MAX_TAG_BYTES) else {
                return Err(Error::Limit("HTML tag exceeds 16 KiB".into()));
            };
            cursor = end.saturating_add(1);
            raw_text = None;
            if let Some(position) = stack.iter().rposition(|entry| entry.name == name) {
                stack.truncate(position);
            }
            continue;
        }
        if bytes.get(cursor..cursor.saturating_add(4)) == Some(b"<!--") {
            cursor = cursor.saturating_add(4);
            comment = true;
            continue;
        }
        if bytes.get(cursor).copied() != Some(b'<') {
            cursor = cursor.saturating_add(1);
            continue;
        }
        let relation_tag = bytes
            .get(cursor..cursor.saturating_add(16))
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"<ix:relationship"));
        let tag_limit = if relation_tag {
            MAX_INLINE_XBRL_RELATIONSHIP_TAG_BYTES
        } else {
            MAX_TAG_BYTES
        };
        let Some(tag_end) = find_html_tag_end(bytes, cursor, tag_limit) else {
            return Err(Error::Limit("HTML tag exceeds 16 KiB".into()));
        };
        let tag = html
            .get(cursor..tag_end.saturating_add(1))
            .ok_or_else(|| Error::Invalid("HTML tag range changed".into()))?;
        let Some((closing, self_closing, name_start, name_end)) = parse_tag_name(tag, cursor)
        else {
            cursor = tag_end.saturating_add(1);
            continue;
        };
        let name = html
            .get(name_start..name_end)
            .ok_or_else(|| Error::Invalid("HTML tag name range changed".into()))?
            .to_ascii_lowercase();
        if tag_end.saturating_add(1).saturating_sub(cursor) > MAX_TAG_BYTES
            && !(relation_tag && name == "ix:relationship" && self_closing)
        {
            return Err(Error::Limit("HTML tag exceeds 16 KiB".into()));
        }
        if closing {
            if let Some(position) = stack.iter().rposition(|entry| entry.name == name) {
                let open = stack
                    .get(position)
                    .cloned()
                    .ok_or_else(|| Error::Invalid("HTML tag stack changed".into()))?;
                stack.truncate(position);
                if open.candidate && !open.hidden && !open.linked_toc {
                    let inner = html.get(open.content_start..cursor).unwrap_or("");
                    if inner.len() <= 2 * 1024
                        && !contains_fragment_link(inner)
                        && let Some(title) = structural_business_title(inner)
                    {
                        if headings.len() >= MAX_CANDIDATES {
                            break;
                        }
                        headings.push(BusinessHeading {
                            title,
                            start: open.start,
                            end: tag_end.saturating_add(1),
                        });
                    }
                }
            }
        } else if business_raw_content_tag(&name) {
            raw_text = Some(name.clone());
        } else if !self_closing && !is_html_void_name(name.as_bytes()) {
            if stack.len() >= MAX_TAG_DEPTH {
                return Err(Error::Limit("HTML nesting exceeds 128 tags".into()));
            }
            let inherited_hidden = stack.iter().any(|entry| entry.hidden);
            let inherited_link = stack.iter().any(|entry| entry.linked_toc);
            let lower_tag = tag.to_ascii_lowercase();
            let hidden = inherited_hidden
                || lower_tag.contains(" hidden")
                || lower_tag.contains("display:none")
                || lower_tag.contains("display: none")
                || lower_tag.contains("visibility:hidden")
                || lower_tag.contains("visibility: hidden")
                || div_style_is_hidden(tag)
                || name == "ix:header"
                || name == "ix:hidden";
            let linked_toc = inherited_link || (name == "a" && contains_fragment_link(tag));
            let candidate = matches!(
                name.as_str(),
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "p" | "div" | "tr" | "td" | "span"
            );
            stack.push(BusinessOpenTag {
                name,
                start: cursor,
                content_start: tag_end.saturating_add(1),
                hidden,
                linked_toc,
                candidate,
            });
        }
        cursor = tag_end.saturating_add(1);
    }
    headings.sort_by_key(|heading| (heading.start, heading.end));
    headings.dedup_by(|left, right| {
        left.start == right.start && left.end == right.end && left.title == right.title
    });
    Ok(headings)
}

fn structural_business_title(inner: &str) -> Option<String> {
    let title = plain_html_text(inner);
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.len() > 160 || title.split_whitespace().count() > 15 {
        return None;
    }
    (is_item_one_business_title(&title)
        || is_item_one_a_title(&title)
        || is_item_one_fallback_end_title(&title))
    .then_some(title)
}

fn contains_fragment_link(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    [
        "href=\"#",
        "href='#",
        "href = \"#",
        "href = '#",
        "href=#",
        "href = #",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn business_visible_text(html: &str) -> Result<String> {
    const MAX_TAG_DEPTH: usize = 128;
    let bytes = html.as_bytes();
    let mut cursor = 0usize;
    let mut stack: Vec<(String, bool)> = Vec::new();
    let mut out = String::with_capacity(html.len().min(8 * 1024 * 1024));
    while cursor < bytes.len() {
        if bytes.get(cursor..cursor.saturating_add(4)) == Some(b"<!--") {
            let Some(end) = html_comment_end(bytes, cursor) else {
                return Err(Error::NotFound("unterminated HTML comment".into()));
            };
            append_source_newlines(&mut out, bytes.get(cursor..end).unwrap_or(&[]));
            cursor = end;
            continue;
        }
        if bytes.get(cursor).copied() == Some(b'<') {
            let Some(end) = find_html_tag_end(bytes, cursor, 16 * 1024) else {
                return Err(Error::Limit("HTML tag exceeds 16 KiB".into()));
            };
            let tag = html
                .get(cursor..end.saturating_add(1))
                .ok_or_else(|| Error::Invalid("HTML tag range changed".into()))?;
            let Some((closing, self_closing, name_start, name_end)) = parse_tag_name(tag, cursor)
            else {
                cursor = end.saturating_add(1);
                continue;
            };
            let name = html
                .get(name_start..name_end)
                .ok_or_else(|| Error::Invalid("HTML tag name range changed".into()))?
                .to_ascii_lowercase();
            let lower = tag.to_ascii_lowercase();
            if closing {
                let was_hidden = stack.iter().any(|(_, hidden)| *hidden);
                if let Some(position) = stack.iter().rposition(|(open, _)| *open == name) {
                    stack.truncate(position);
                }
                append_source_newlines(&mut out, tag.as_bytes());
                if business_block_tag(&name) && !was_hidden {
                    out.push(' ');
                }
            } else {
                let parent_hidden = stack.iter().any(|(_, hidden)| *hidden);
                let hidden = parent_hidden
                    || business_raw_content_tag(&name)
                    || name == "ix:header"
                    || name == "ix:hidden"
                    || lower.contains(" hidden")
                    || lower.contains("display:none")
                    || lower.contains("display: none")
                    || lower.contains("visibility:hidden")
                    || lower.contains("visibility: hidden")
                    || div_style_is_hidden(tag);
                if business_block_tag(&name) && !hidden {
                    out.push(' ');
                }
                append_source_newlines(&mut out, tag.as_bytes());
                if !self_closing && !is_html_void_name(name.as_bytes()) {
                    if stack.len() >= MAX_TAG_DEPTH {
                        return Err(Error::Limit("HTML nesting exceeds 128 tags".into()));
                    }
                    stack.push((name.clone(), hidden));
                }
                if business_block_tag(&name) && !stack.iter().any(|(_, hidden)| *hidden) {
                    out.push(' ');
                }
                if business_raw_content_tag(&name) {
                    let needle = format!("</{name}");
                    let Some(close) =
                        find_raw_close(bytes, needle.as_bytes(), name.len(), end.saturating_add(1))
                    else {
                        return Err(Error::NotFound("unterminated hidden HTML block".into()));
                    };
                    let Some(close_end) = find_html_tag_end(bytes, close, 16 * 1024) else {
                        return Err(Error::Limit("HTML tag exceeds 16 KiB".into()));
                    };
                    append_source_newlines(
                        &mut out,
                        bytes
                            .get(end.saturating_add(1)..close_end.saturating_add(1))
                            .unwrap_or(&[]),
                    );
                    cursor = close_end.saturating_add(1);
                    if let Some(position) = stack.iter().rposition(|(open, _)| *open == name) {
                        stack.truncate(position);
                    }
                    continue;
                }
            }
            cursor = end.saturating_add(1);
            continue;
        }
        let hidden = stack.iter().any(|(_, hidden)| *hidden);
        if !hidden
            && bytes.get(cursor).copied() == Some(b'&')
            && let Some((decoded, length)) = html_entity(html.get(cursor..).unwrap_or(""))
        {
            if matches!(decoded, '\n' | '\r') {
                out.push(' ');
            } else {
                out.push(decoded);
            }
            cursor = cursor.saturating_add(length);
            continue;
        }
        let Some(character) = html.get(cursor..).and_then(|tail| tail.chars().next()) else {
            break;
        };
        if hidden && character == '\n' {
            out.push('\n');
        } else if !hidden && (!character.is_control() || character == '\n' || character == '\t') {
            out.push(character);
        }
        cursor = cursor.saturating_add(character.len_utf8());
    }
    Ok(out)
}

fn append_source_newlines(output: &mut String, source: &[u8]) {
    for _ in 0..source.iter().filter(|byte| **byte == b'\n').count() {
        output.push('\n');
    }
}

fn business_block_tag(name: &str) -> bool {
    matches!(
        name,
        "br" | "p" | "div" | "tr" | "td" | "li" | "table" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6"
    )
}

fn business_raw_content_tag(name: &str) -> bool {
    matches!(
        name,
        "script" | "style" | "textarea" | "template" | "iframe" | "noscript" | "title"
    )
}

fn normalize_business_text(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    let mut line_space = false;
    while let Some(character) = chars.next() {
        if character == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            while out.ends_with(' ') {
                out.pop();
            }
            out.push('\n');
            line_space = false;
        } else if character == '\n' {
            while out.ends_with(' ') {
                out.pop();
            }
            out.push('\n');
            line_space = false;
        } else if character.is_whitespace() {
            line_space = true;
        } else {
            if line_space && !out.is_empty() && !out.ends_with('\n') {
                out.push(' ');
            }
            out.push(character);
            line_space = false;
        }
    }
    out.trim_matches(' ').to_string()
}

fn normalize_heading(value: &str) -> String {
    let mut normalized = String::with_capacity(value.len());
    let mut previous_space = true;
    for character in value.chars() {
        if character.is_ascii_alphanumeric() {
            normalized.push(character.to_ascii_lowercase());
            previous_space = false;
        } else if !previous_space {
            normalized.push(' ');
            previous_space = true;
        }
    }
    normalized.trim().to_string()
}

fn is_item_one_business_title(title: &str) -> bool {
    let normalized = normalize_heading(title);
    let words: Vec<&str> = normalized.split_whitespace().collect();
    let Some(first) = words.first() else {
        return false;
    };
    if *first != "item" && *first != "items" {
        return false;
    }
    if words.get(1).is_none_or(|word| *word != "1") {
        return false;
    }
    if *first == "items" && !words.iter().take(5).any(|word| *word == "2") {
        return false;
    }
    words.iter().take(10).any(|word| *word == "business")
}

fn is_item_one_a_title(title: &str) -> bool {
    let normalized = normalize_heading(title);
    let words: Vec<&str> = normalized.split_whitespace().collect();
    (words.first() == Some(&"item") || words.first() == Some(&"items"))
        && words.get(1).is_some_and(|word| *word == "1a")
        && words.iter().take(6).any(|word| *word == "risk")
        && words.iter().take(8).any(|word| *word == "factors")
}

fn is_item_one_fallback_end_title(title: &str) -> bool {
    let normalized = normalize_heading(title);
    let words: Vec<&str> = normalized.split_whitespace().collect();
    (words.first() == Some(&"item") || words.first() == Some(&"items"))
        && words
            .get(1)
            .is_some_and(|word| matches!(*word, "1b" | "1c" | "2"))
}

fn tag_has_fragment_href(lower_tag: &str) -> bool {
    let bytes = lower_tag.as_bytes();
    let mut cursor = 1usize;
    while bytes
        .get(cursor)
        .is_some_and(|byte| !byte.is_ascii_whitespace() && *byte != b'>' && *byte != b'/')
    {
        cursor = cursor.saturating_add(1);
    }
    while cursor < bytes.len() {
        while bytes
            .get(cursor)
            .is_some_and(|byte| byte.is_ascii_whitespace() || *byte == b'/')
        {
            cursor = cursor.saturating_add(1);
        }
        if bytes.get(cursor).is_none_or(|byte| *byte == b'>') {
            break;
        }
        let name_start = cursor;
        while bytes
            .get(cursor)
            .is_some_and(|byte| byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'_' | b':'))
        {
            cursor = cursor.saturating_add(1);
        }
        if cursor == name_start {
            cursor = cursor.saturating_add(1);
            continue;
        }
        let attr_name = lower_tag.get(name_start..cursor).unwrap_or("");
        while bytes
            .get(cursor)
            .is_some_and(|byte| byte.is_ascii_whitespace())
        {
            cursor = cursor.saturating_add(1);
        }
        if bytes.get(cursor) != Some(&b'=') {
            continue;
        }
        cursor = cursor.saturating_add(1);
        while bytes
            .get(cursor)
            .is_some_and(|byte| byte.is_ascii_whitespace())
        {
            cursor = cursor.saturating_add(1);
        }
        let quote = bytes
            .get(cursor)
            .copied()
            .filter(|byte| matches!(*byte, b'"' | b'\''));
        if quote.is_some() {
            cursor = cursor.saturating_add(1);
        }
        let value_start = cursor;
        while let Some(byte) = bytes.get(cursor).copied() {
            if let Some(delim) = quote {
                if byte == delim {
                    break;
                }
            } else if byte.is_ascii_whitespace() || byte == b'>' || byte == b'/' {
                break;
            }
            cursor = cursor.saturating_add(1);
        }
        let value = lower_tag.get(value_start..cursor).unwrap_or("");
        if quote.is_some() {
            cursor = cursor.saturating_add(1);
        }
        if attr_name == "href" {
            return value.trim_start().starts_with('#');
        }
    }
    false
}

fn extract_html_sections_legacy(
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
    let mut table_depth = 0usize;
    let mut anchor_depth = 0usize;
    let mut structural_scans = 0usize;
    let mut structural_section_end: Option<usize> = None;
    while i < bytes.len() {
        if structural_section_end == Some(i) {
            out.push('\n');
            out.push_str("#@END\n");
            structural_section_end = None;
        }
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
            let structural_block = if html_tag_is(&lower, "div", false) {
                Some("div")
            } else if html_tag_is(&lower, "p", false) {
                Some("p")
            } else {
                None
            };
            if hidden.is_none() {
                if html_tag_is(&lower, "table", true) {
                    table_depth = table_depth.saturating_sub(1);
                } else if html_tag_is(&lower, "table", false) {
                    table_depth = table_depth.saturating_add(1);
                }
                if html_tag_is(&lower, "a", true) {
                    anchor_depth = anchor_depth.saturating_sub(1);
                } else if html_tag_is(&lower, "a", false) && !html_tag_is_self_closing(&lower) {
                    anchor_depth = anchor_depth.saturating_add(1);
                }
            }
            if let Some(tag) = hidden {
                if html_tag_is(&lower, tag, true) {
                    hidden = None;
                }
            } else if skip_link {
                if html_tag_is(&lower, "a", true) {
                    skip_link = false;
                }
            } else if html_tag_is(&lower, "a", false)
                && !html_tag_is_self_closing(&lower)
                && tag_has_fragment_href(&lower)
            {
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
            } else if let Some(block) = structural_block
                && table_depth == 0
                && anchor_depth == 0
                && structural_scans < MAX_STRUCTURAL_HEADING_SCANS
                && filter6_structural_terms(terms)
                && bold_block_candidate(html, i, end, block, terms)
            {
                structural_scans = structural_scans.saturating_add(1);
                if let Some(body_end) = structural_block_heading(html, i, end, block, terms) {
                    out.push('\n');
                    out.push_str("#@ ");
                    structural_section_end = Some(body_end);
                } else {
                    out.push('\n');
                }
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
    if structural_section_end == Some(bytes.len()) {
        out.push('\n');
        out.push_str("#@END\n");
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

/// Recognize the narrow SEC inline-XBRL metadata shape for which the legacy
/// extractor's 16 KiB tag limit can be safely bypassed. The returned range is
/// the complete hidden `ix:header`, never an individual oversized attribute.
fn validated_inline_xbrl_header(html: &str) -> Option<(usize, usize)> {
    if html.len() > MAX_HTML_BYTES {
        return None;
    }
    let bytes = html.as_bytes();
    let mut cursor = 0usize;
    let mut hidden_divs: [bool; MAX_INLINE_XBRL_TAG_DEPTH] = [false; MAX_INLINE_XBRL_TAG_DEPTH];
    let mut hidden_div_starts: [usize; MAX_INLINE_XBRL_TAG_DEPTH] = [0; MAX_INLINE_XBRL_TAG_DEPTH];
    let mut hidden_div_content_starts: [usize; MAX_INLINE_XBRL_TAG_DEPTH] =
        [0; MAX_INLINE_XBRL_TAG_DEPTH];
    let mut div_depth = 0usize;
    let mut hidden_div_count = 0usize;
    let mut header: Option<(usize, Option<usize>)> = None;
    let mut wrapper: Option<(usize, usize, usize)> = None;
    let mut repair_span: Option<(usize, usize)> = None;
    let mut header_stack: [Option<(usize, usize)>; MAX_INLINE_XBRL_TAG_DEPTH] =
        [None; MAX_INLINE_XBRL_TAG_DEPTH];
    let mut stack_depth = 0usize;
    let mut resources = 0usize;
    let mut long_relationships = 0usize;
    let mut hidden_outside = false;

    while cursor < bytes.len() {
        let Some(relative_start) = bytes.get(cursor..)?.iter().position(|byte| *byte == b'<')
        else {
            break;
        };
        let start = cursor.checked_add(relative_start)?;
        if bytes.get(start..start.checked_add(4)?)? == b"<!--" {
            let comment_end = html_comment_end(bytes, start)?;
            if bytes
                .get(start.checked_add(4)?..comment_end.checked_sub(3)?)?
                .contains(&b'>')
            {
                return None;
            }
            cursor = comment_end;
            continue;
        }
        let remaining = bytes.get(start..)?;
        if remaining.len() < 2
            || !remaining.get(1)?.is_ascii_alphabetic() && remaining.get(1)? != &b'/'
        {
            cursor = start.checked_add(1)?;
            continue;
        }
        let in_header = header.is_some_and(|(_, end)| end.is_none());
        let relation_candidate = in_header
            && stack_depth >= 2
            && header_stack.get(stack_depth.checked_sub(1)?)?.is_some_and(
                |(name_start, name_end)| {
                    bytes
                        .get(name_start..name_end)
                        .is_some_and(|name| name.eq_ignore_ascii_case(b"ix:resources"))
                },
            )
            && html_tag_name_is_at(bytes, start, b"ix:relationship");
        let max_tag = if relation_candidate {
            MAX_INLINE_XBRL_RELATIONSHIP_TAG_BYTES
        } else {
            MAX_HTML_TAG_BYTES
        };
        let end = find_html_tag_end(bytes, start, max_tag)?;
        let tag_len = end.checked_sub(start)?.checked_add(1)?;
        if tag_len > MAX_HTML_TAG_BYTES {
            if !relation_candidate || tag_len > MAX_INLINE_XBRL_RELATIONSHIP_TAG_BYTES {
                return None;
            }
            let tag = html.get(start..end.checked_add(1)?)?;
            if !html_tag_is_self_closing(tag) {
                return None;
            }
            long_relationships = long_relationships.checked_add(1)?;
            if long_relationships > MAX_INLINE_XBRL_RELATIONSHIPS {
                return None;
            }
        }
        let tag = html.get(start..end.checked_add(1)?)?;
        let (closing, self_closing, name_start, name_end) = parse_tag_name(tag, start)?;
        let name = bytes.get(name_start..name_end)?;
        if !in_header && !closing {
            let legacy_hidden =
                name.eq_ignore_ascii_case(b"script") || name.eq_ignore_ascii_case(b"style");
            let unsupported_inert = name.eq_ignore_ascii_case(b"textarea")
                || name.eq_ignore_ascii_case(b"title")
                || name.eq_ignore_ascii_case(b"iframe")
                || name.eq_ignore_ascii_case(b"noscript");
            if unsupported_inert && header.is_some() {
                return None;
            }
            if !legacy_hidden && !unsupported_inert {
                // Ordinary elements are consumed by the bounded token scan.
            } else {
                let mut close_name = Vec::with_capacity(name.len().saturating_add(2));
                close_name.extend_from_slice(b"</");
                close_name.extend(name.iter().map(u8::to_ascii_lowercase));
                cursor = find_raw_close(bytes, &close_name, name.len(), end.checked_add(1)?)?;
                continue;
            }
        }
        if in_header {
            let (header_start, _) = header?;
            if start.saturating_sub(header_start) > MAX_INLINE_XBRL_HEADER_BYTES {
                return None;
            }
            if name.eq_ignore_ascii_case(b"script")
                || name.eq_ignore_ascii_case(b"style")
                || name.eq_ignore_ascii_case(b"template")
                || name.eq_ignore_ascii_case(b"iframe")
                || name.eq_ignore_ascii_case(b"noscript")
                || name.eq_ignore_ascii_case(b"textarea")
            {
                return None;
            }
            if closing {
                if name.eq_ignore_ascii_case(b"body") || name.eq_ignore_ascii_case(b"html") {
                    return None;
                }
                let top = stack_depth.checked_sub(1)?;
                let (open_start, open_end) = header_stack.get(top)?.as_ref().copied()?;
                if !bytes.get(open_start..open_end)?.eq_ignore_ascii_case(name) {
                    return None;
                }
                *header_stack.get_mut(top)? = None;
                stack_depth = top;
                if name.eq_ignore_ascii_case(b"ix:resources") {
                    // Resources must be a direct child of the ix:header.
                    if stack_depth != 1 {
                        return None;
                    }
                }
                if name.eq_ignore_ascii_case(b"ix:header") {
                    if stack_depth != 0 || resources != 1 || long_relationships == 0 {
                        return None;
                    }
                    let (_, end_slot) = header.as_mut()?;
                    *end_slot = Some(end.checked_add(1)?);
                    if let Some((_, _, header_end)) = wrapper.as_mut() {
                        *header_end = end.checked_add(1)?;
                    }
                }
            } else {
                if name.eq_ignore_ascii_case(b"ix:resources") {
                    if stack_depth != 1 {
                        return None;
                    }
                    resources = resources.checked_add(1)?;
                    if resources > 1 {
                        return None;
                    }
                }
                if relation_candidate && !self_closing {
                    return None;
                }
                if !self_closing && !is_html_void_name(name) {
                    if stack_depth >= MAX_INLINE_XBRL_TAG_DEPTH {
                        return None;
                    }
                    *header_stack.get_mut(stack_depth)? = Some((name_start, name_end));
                    stack_depth = stack_depth.checked_add(1)?;
                }
            }
        } else {
            if name.eq_ignore_ascii_case(b"ix:hidden") {
                hidden_outside = true;
            }
            if name.eq_ignore_ascii_case(b"template") {
                return None;
            }
            if name.eq_ignore_ascii_case(b"div") {
                if closing {
                    let closed_depth = div_depth.checked_sub(1)?;
                    if wrapper.is_some_and(|(_, target, _)| target == closed_depth) {
                        let (wrapper_start, _, header_end) = wrapper?;
                        let content_start = hidden_div_content_starts.get(closed_depth).copied()?;
                        let header_start = header?.0;
                        if !html.get(content_start..header_start)?.trim().is_empty()
                            || !html.get(header_end..start)?.trim().is_empty()
                        {
                            return None;
                        }
                        repair_span = Some((wrapper_start, end.checked_add(1)?));
                        wrapper = None;
                    }
                    div_depth = closed_depth;
                } else if !self_closing {
                    if div_depth >= hidden_divs.len() {
                        return None;
                    }
                    let inherited =
                        div_depth > 0 && hidden_divs.get(div_depth.checked_sub(1)?).copied()?;
                    let own_hidden = div_style_is_hidden(tag);
                    if own_hidden {
                        hidden_div_count = hidden_div_count.checked_add(1)?;
                        if hidden_div_count > 1 {
                            return None;
                        }
                    }
                    *hidden_divs.get_mut(div_depth)? = inherited || own_hidden;
                    if own_hidden {
                        *hidden_div_starts.get_mut(div_depth)? = start;
                        *hidden_div_content_starts.get_mut(div_depth)? = end.checked_add(1)?;
                    }
                    div_depth = div_depth.checked_add(1)?;
                }
            }
            if name.eq_ignore_ascii_case(b"ix:header") {
                if closing || header.is_some() || hidden_outside {
                    return None;
                }
                let wrapper_depth = (0..div_depth)
                    .rev()
                    .find(|index| hidden_divs.get(*index).copied().unwrap_or(false))?;
                let name_offset = start.checked_add(1)?;
                let name_end_global = name_offset.checked_add(name.len())?;
                header = Some((start, None));
                wrapper = Some((
                    hidden_div_starts.get(wrapper_depth).copied()?,
                    wrapper_depth,
                    0,
                ));
                *header_stack.first_mut()? = Some((name_offset, name_end_global));
                stack_depth = 1;
            }
        }
        cursor = end.checked_add(1)?;
    }
    let (header_start, end) = header?;
    if hidden_outside || stack_depth != 0 || end.is_none() {
        return None;
    }
    let end = end?;
    if end.saturating_sub(header_start) > MAX_INLINE_XBRL_HEADER_BYTES {
        return None;
    }
    repair_span
}

fn find_ascii_case_insensitive(bytes: &[u8], needle: &[u8], start: usize) -> Option<usize> {
    let rest = bytes.get(start..)?;
    rest.windows(needle.len())
        .position(|window| window.eq_ignore_ascii_case(needle))
        .and_then(|offset| start.checked_add(offset))
}

fn find_raw_close(bytes: &[u8], needle: &[u8], name_len: usize, mut start: usize) -> Option<usize> {
    while start < bytes.len() {
        let candidate = find_ascii_case_insensitive(bytes, needle, start)?;
        let after_name = candidate.checked_add(needle.len())?;
        if bytes
            .get(after_name)
            .is_some_and(|byte| byte.is_ascii_whitespace() || *byte == b'>')
        {
            find_html_tag_end(bytes, candidate, MAX_HTML_TAG_BYTES)?;
            return Some(candidate);
        }
        start = candidate.checked_add(name_len)?.checked_add(2)?;
    }
    None
}

fn suppress_html_comments(html: &str) -> Option<String> {
    let bytes = html.as_bytes();
    let mut out = String::with_capacity(html.len());
    let mut cursor = 0usize;
    while cursor < bytes.len() {
        if bytes
            .get(cursor..cursor.checked_add(4)?)
            .is_some_and(|marker| marker == b"<!--")
        {
            let end = html_comment_end(bytes, cursor)?;
            let comment = html.get(cursor..end)?;
            for ch in comment.chars().filter(|ch| *ch == '\n' || *ch == '\r') {
                out.push(ch);
            }
            cursor = end;
            continue;
        }
        let ch = html.get(cursor..)?.chars().next()?;
        out.push(ch);
        cursor = cursor.checked_add(ch.len_utf8())?;
    }
    Some(out)
}

fn parse_tag_name(tag: &str, global_start: usize) -> Option<(bool, bool, usize, usize)> {
    let bytes = tag.as_bytes();
    let mut offset = 1usize;
    let closing = bytes.get(offset).copied() == Some(b'/');
    if closing {
        offset = offset.checked_add(1)?;
    }
    while bytes.get(offset).is_some_and(u8::is_ascii_whitespace) {
        offset = offset.checked_add(1)?;
    }
    let name_start_local = offset;
    while bytes
        .get(offset)
        .is_some_and(|byte| byte.is_ascii_alphanumeric() || matches!(*byte, b':' | b'-' | b'_'))
    {
        offset = offset.checked_add(1)?;
    }
    if offset == name_start_local {
        return None;
    }
    let self_closing = !closing && html_tag_is_self_closing(tag);
    Some((
        closing,
        self_closing,
        global_start.checked_add(name_start_local)?,
        global_start.checked_add(offset)?,
    ))
}

fn is_html_void_name(name: &[u8]) -> bool {
    [
        b"area".as_slice(),
        b"base",
        b"br",
        b"col",
        b"embed",
        b"hr",
        b"img",
        b"input",
        b"link",
        b"meta",
        b"param",
        b"source",
        b"track",
        b"wbr",
    ]
    .iter()
    .any(|void| name.eq_ignore_ascii_case(void))
}

fn div_style_is_hidden(tag: &str) -> bool {
    let bytes = tag.as_bytes();
    let mut cursor = 4usize;
    while bytes.get(cursor).is_some_and(u8::is_ascii_whitespace) {
        cursor = cursor.saturating_add(1);
    }
    while let Some(byte) = bytes.get(cursor).copied() {
        if matches!(byte, b'>' | b'/') {
            return false;
        }
        let name_start = cursor;
        while bytes
            .get(cursor)
            .is_some_and(|byte| !byte.is_ascii_whitespace() && !matches!(*byte, b'=' | b'>' | b'/'))
        {
            cursor = cursor.saturating_add(1);
        }
        let name = bytes.get(name_start..cursor).unwrap_or_default();
        while bytes.get(cursor).is_some_and(u8::is_ascii_whitespace) {
            cursor = cursor.saturating_add(1);
        }
        if bytes.get(cursor).copied() != Some(b'=') {
            continue;
        }
        cursor = cursor.saturating_add(1);
        while bytes.get(cursor).is_some_and(u8::is_ascii_whitespace) {
            cursor = cursor.saturating_add(1);
        }
        let value_start;
        let value_end;
        if let Some(quote @ (b'\'' | b'"')) = bytes.get(cursor).copied() {
            cursor = cursor.saturating_add(1);
            value_start = cursor;
            while bytes.get(cursor).is_some_and(|byte| *byte != quote) {
                cursor = cursor.saturating_add(1);
            }
            if bytes.get(cursor).copied() != Some(quote) {
                return false;
            }
            value_end = cursor;
            cursor = cursor.saturating_add(1);
        } else {
            value_start = cursor;
            while bytes
                .get(cursor)
                .is_some_and(|byte| !byte.is_ascii_whitespace() && *byte != b'>')
            {
                cursor = cursor.saturating_add(1);
            }
            value_end = cursor;
        }
        if name.eq_ignore_ascii_case(b"style") {
            let Some(value) = tag.get(value_start..value_end) else {
                return false;
            };
            return value.split(';').any(|declaration| {
                let Some((property, value)) = declaration.split_once(':') else {
                    return false;
                };
                property.trim().eq_ignore_ascii_case("display")
                    && value.trim().eq_ignore_ascii_case("none")
            });
        }
    }
    false
}

fn filter6_structural_terms(terms: &[&str]) -> bool {
    (terms.contains(&"employee") && terms.contains(&"development"))
        || terms.contains(&"__filter6_proxy_scope__")
}

const FILTER6_PROXY_STRUCTURAL_MARKER: &str = "__filter6_proxy_scope__";

const FILTER6_PROXY_TERMS: &[&str] = &[
    FILTER6_PROXY_STRUCTURAL_MARKER,
    "human capital",
    "human resources",
    "people and culture",
    "employee engagement",
    "employee relations",
    "labor relations",
    "workforce",
    "talent management",
    "talent development",
    "management succession",
    "executive succession",
    "leadership succession",
    "succession planning",
    "leadership development",
    "management depth",
    "executive compensation",
    "compensation discussion and analysis",
    "long-term incentives",
    "performance goals",
    "equity awards",
    "research and development",
    "r&d",
    "product development",
    "new products",
    "innovation",
    "internal control",
    "internal audit",
    "financial reporting",
    "financial statements",
    "accounting policies",
    "accounting practices",
    "audit committee",
    "business conduct",
    "code of ethics",
    "restatement",
    "risk management",
    "risk oversight",
];

/// Proxy evidence for Filter 6 must answer one of the registered management,
/// workforce, innovation, or financial-integrity questions. The ordinary
/// deep filter term list includes generic words such as "management" that
/// pull unrelated compensation, ownership, and proposal sections.
fn extract_proxy_filter6_sections(html: &str, max_bytes: usize) -> Result<Vec<EvidenceSection>> {
    if max_bytes == 0 || max_bytes > MAX_EXCERPT_BYTES {
        return Err(Error::Limit("source or excerpt size outside bounds".into()));
    }
    let candidates = match extract_html_sections(html, FILTER6_PROXY_TERMS, MAX_EXCERPT_BYTES) {
        Ok(sections) => sections,
        Err(Error::NotFound(_)) => Vec::new(),
        Err(error) => return Err(error),
    };
    let mut total_bytes = 0usize;
    let mut selected = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for (line, end_line, paragraph) in
        proxy_filter6_join_continuations(proxy_filter6_paragraphs(html))
    {
        let relevant = proxy_filter6_relevant_sentences(&paragraph);
        if relevant.is_empty() {
            continue;
        }
        let canonical = relevant.join(" ").to_ascii_lowercase();
        let text = format!("# Proxy statement paragraph\n{}\n", relevant.join(" "));
        if !seen.insert(canonical) {
            continue;
        }
        let remaining = max_bytes.saturating_sub(total_bytes);
        if remaining == 0 {
            break;
        }
        if text.len() > remaining {
            continue;
        }
        total_bytes = total_bytes.saturating_add(text.len());
        selected.push(EvidenceSection {
            title: "Proxy statement paragraph".into(),
            // These section bounds address the excerpt's own heading/body
            // lines. Keep the evidence sentence on start_line + 1 so quote
            // locations remain verifiable after inserting the neutral title.
            start_line: line.saturating_sub(1).max(1),
            end_line: end_line.max(line.saturating_sub(1).max(1).saturating_add(1)),
            source: "proxy".into(),
            source_reference: String::new(),
            text,
        });
    }
    for mut section in candidates {
        let body = section.text.lines().skip(1).collect::<Vec<_>>().join(" ");
        let relevant = proxy_filter6_relevant_sentences(&body);
        if relevant.is_empty() {
            continue;
        }
        let canonical = relevant.join(" ").to_ascii_lowercase();
        section.text = format!("# {}\n{}\n", section.title, relevant.join(" "));
        if !seen.insert(canonical) {
            continue;
        }
        let remaining = max_bytes.saturating_sub(total_bytes);
        if remaining == 0 {
            break;
        }
        if section.text.len() > remaining {
            let mut end = remaining.min(section.text.len());
            while end > 0 && !section.text.is_char_boundary(end) {
                end = end.saturating_sub(1);
            }
            if let Some(line_end) = section.text.get(..end).and_then(|text| text.rfind('\n')) {
                end = line_end;
            }
            section.text.truncate(end);
            let line_count = section.text.lines().count();
            section.end_line = section
                .start_line
                .saturating_add(line_count.saturating_sub(1));
            let body = section.text.lines().skip(1).collect::<Vec<_>>().join(" ");
            if proxy_filter6_relevant_sentences(&body).is_empty() {
                break;
            }
        }
        total_bytes = total_bytes.saturating_add(section.text.len());
        selected.push(section);
        if total_bytes == max_bytes {
            break;
        }
    }
    if selected.is_empty() {
        return Err(Error::NotFound(
            "no substantive registered Filter 6 proxy sections were extracted".into(),
        ));
    }
    Ok(selected)
}

/// Select only the sentence that carries a registered Filter 6 fact. Paragraph
/// extraction keeps the filing location; this gate rejects headings, pointers,
/// generic aspirations, and boilerplate role descriptions.
fn proxy_filter6_relevant_sentences(body: &str) -> Vec<String> {
    proxy_filter6_sentence_spans(body)
        .into_iter()
        .map(str::trim)
        .filter(|sentence| proxy_filter6_sentence_is_relevant(sentence))
        .map(ToOwned::to_owned)
        .collect()
}

fn proxy_filter6_sentence_spans(body: &str) -> Vec<&str> {
    let mut spans = Vec::new();
    let mut start = 0usize;
    for (index, ch) in body.char_indices() {
        let next = index.saturating_add(ch.len_utf8());
        let boundary = match ch {
            '?' | '!' | ';' | '\n' => true,
            '.' => {
                let before = body
                    .get(..index)
                    .and_then(|prefix| prefix.chars().next_back());
                let after = body.get(next..).and_then(|suffix| suffix.chars().next());
                let decimal = before.is_some_and(|c| c.is_ascii_digit())
                    && after.is_some_and(|c| c.is_ascii_digit());
                let abbreviation = body.get(..index).is_some_and(|prefix| {
                    let word = prefix
                        .split_whitespace()
                        .last()
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    matches!(
                        word.as_str(),
                        "mr" | "mrs"
                            | "ms"
                            | "dr"
                            | "prof"
                            | "inc"
                            | "co"
                            | "corp"
                            | "ltd"
                            | "vs"
                            | "etc"
                    ) || word.len() == 1 && word.chars().all(|c| c.is_ascii_alphabetic())
                });
                !decimal && !abbreviation && after.is_none_or(char::is_whitespace)
            }
            _ => false,
        };
        if boundary
            && let Some(span) = body.get(start..next)
            && !span.trim().is_empty()
        {
            spans.push(span);
            start = next;
        }
    }
    if start < body.len()
        && let Some(span) = body.get(start..)
        && !span.trim().is_empty()
    {
        spans.push(span);
    }
    spans
}

fn proxy_filter6_join_continuations(
    blocks: Vec<(usize, usize, String)>,
) -> Vec<(usize, usize, String)> {
    let mut joined: Vec<(usize, usize, String)> = Vec::new();
    for (start, end, text) in blocks {
        let continuation = joined
            .last()
            .is_some_and(|(prev_start, prev_end, previous)| {
                start <= prev_end.saturating_add(1)
                    && (proxy_filter6_incomplete_tail(previous)
                        || previous.trim_end().ends_with('.')
                            && previous
                                .trim_end()
                                .chars()
                                .rev()
                                .nth(1)
                                .is_some_and(|ch| ch.is_ascii_digit())
                            && text
                                .trim_start()
                                .chars()
                                .next()
                                .is_some_and(|ch| ch.is_ascii_digit()))
                    && start >= *prev_start
            });
        if continuation && let Some((_, old_end, previous)) = joined.last_mut() {
            previous.push(' ');
            previous.push_str(&text);
            *old_end = end;
        } else {
            joined.push((start, end, text));
        }
    }
    joined
}

fn proxy_filter6_incomplete_tail(text: &str) -> bool {
    let trimmed = text.trim_end().to_ascii_lowercase();
    let token = trimmed
        .split_whitespace()
        .last()
        .unwrap_or("")
        .trim_matches(|ch: char| !ch.is_ascii_alphanumeric());
    matches!(
        token,
        "a" | "an"
            | "and"
            | "as"
            | "at"
            | "by"
            | "for"
            | "from"
            | "in"
            | "into"
            | "of"
            | "on"
            | "or"
            | "the"
            | "to"
            | "with"
    )
}

fn proxy_filter6_sentence_is_relevant(sentence: &str) -> bool {
    let lower = sentence.to_ascii_lowercase();
    let words = lower.split_whitespace().count();
    if words < 9
        || proxy_filter6_incomplete_tail(sentence)
        || lower.contains("see our")
        || lower.contains("refer to")
        || lower.contains("sustainability report")
        || lower.contains("website")
        || lower.contains("tenant")
        || lower.contains("shareholder proposal")
        || lower.contains("ratification")
        || lower.contains("say-on-pay")
        || lower.contains("director nominee")
        || lower.contains("nominee")
        || lower.contains("director skills")
        || (lower.contains("director") && lower.contains("expertise"))
        || lower.contains("annual meeting agenda")
        || lower.contains("pay ratio")
        || lower.contains("median employee")
    {
        return false;
    }
    let action = contains_any(
        &lower,
        &[
            "reviews",
            "reviewed",
            "discusses",
            "discussed",
            "assesses",
            "assessed",
            "evaluates",
            "evaluated",
            "tests",
            "tested",
            "monitors",
            "monitored",
            "plans",
            "planned",
            "conducts",
            "conducted",
            "develops",
            "developed",
            "identifies",
            "identified",
            "reports",
            "reported",
            "launched",
            "launches",
            "trains",
            "trained",
            "measures",
            "measured",
            "analyzes",
            "analyzed",
            "implements",
            "implemented",
            "annual",
            "periodic",
            "tied to",
            "conditioned on",
            "determined by",
            "linked to",
            "grants",
            "granted",
            "sets",
            "set",
            "establishes",
            "established",
            "reduced",
            "reduction",
            "increased",
            "increase",
        ],
    );
    let people = contains_any(
        &lower,
        &[
            "employee",
            "workforce",
            "human capital",
            "labor relations",
            "collective bargaining",
            "talent development",
        ],
    ) && contains_any(
        &lower,
        &[
            "training",
            "retention",
            "turnover",
            "hiring",
            "recruit",
            "safety",
            "survey",
            "bargaining",
            "labor relations",
            "development program",
            "pay equity",
            "metric",
            "measure",
            "succession",
        ],
    ) && action;
    let executive_succession = contains_any(
        &lower,
        &[
            "ceo",
            "chief executive",
            "executive",
            "senior management",
            "senior leadership",
            "key management",
        ],
    ) && contains_any(
        &lower,
        &[
            "succession",
            "successor",
            "leadership development",
            "talent development",
        ],
    ) && (action
        || contains_any(&lower, &["succession plan", "succession process"]));
    let control_process = contains_any(
        &lower,
        &[
            "internal control",
            "internal audit",
            "internal control report",
            "financial reporting",
            "non-gaap",
        ],
    ) && contains_any(
        &lower,
        &[
            "assessment",
            "testing",
            "test",
            "audit plan",
            "audit reports",
            "deficienc",
            "weakness",
            "remediation",
            "integrity of",
            "monitors",
            "monitoring",
            "resource allocation",
            "control design",
        ],
    ) && (action || lower.contains("annual internal audit plan"));
    let innovation = contains_any(
        &lower,
        &[
            "research and development",
            "r&d",
            "new product",
            "product development",
            "innovation",
        ],
    ) && contains_any(
        &lower,
        &[
            "launched",
            "launches",
            "developed",
            "develops",
            "commercialized",
            "commercialize",
            "pipeline",
            "investment",
        ],
    ) && action;
    let executive_incentives = lower.contains("executive")
        && contains_any(
            &lower,
            &[
                "incentive",
                "compensation",
                "award",
                "rsu",
                "performance-based",
                "equity grant",
            ],
        )
        && contains_any(
            &lower,
            &[
                "goal",
                "metric",
                "target",
                "payout",
                "vesting",
                "earned",
                "performance period",
            ],
        )
        && contains_any(
            &lower,
            &[
                "grants",
                "granted",
                "awards",
                "awarded",
                "approves",
                "approved",
                "establishes",
                "established",
                "sets",
                "set",
                "reduces",
                "reduced",
                "increases",
                "increased",
                "determined by",
                "tied to",
                "conditioned on",
                "vests",
                "vested",
                "earns",
                "earned",
            ],
        );
    let cost_accounting = contains_any(
        &lower,
        &[
            "cost analysis",
            "cost accounting",
            "cost allocation",
            "cost structure",
            "profitability analysis",
        ],
    ) && action;
    let ethics_process = contains_any(
        &lower,
        &[
            "code of ethics",
            "code of conduct",
            "ethics hotline",
            "business conduct",
        ],
    ) && contains_any(
        &lower,
        &[
            "reported",
            "investigated",
            "complaint",
            "disciplinary",
            "certification",
            "training",
            "violation",
        ],
    ) && action;
    people
        || executive_succession
        || control_process
        || innovation
        || executive_incentives
        || cost_accounting
        || ethics_process
}

/// Extract visible paragraph-like blocks without treating navigation links,
/// scripts, styles, or comments as prose. The source line is retained for audit.
struct ProxyDivFrame {
    start: usize,
    text: String,
    has_child_block: bool,
    capture: bool,
}

fn proxy_filter6_paragraphs(html: &str) -> Vec<(usize, usize, String)> {
    if html.len() > 32 * 1024 * 1024 {
        return Vec::new();
    }
    let bytes = html.as_bytes();
    let mut cursor = 0usize;
    let mut active: Option<(String, usize, String)> = None;
    let mut div_stack: Vec<ProxyDivFrame> = Vec::new();
    let mut suppressed = 0usize;
    let mut hidden_tags: Vec<(String, usize)> = Vec::new();
    let mut anchor_skip = 0usize;
    let mut out = Vec::new();
    let line_starts = std::iter::once(0usize)
        .chain(
            bytes
                .iter()
                .enumerate()
                .filter_map(|(index, byte)| (*byte == b'\n').then_some(index.saturating_add(1))),
        )
        .collect::<Vec<_>>();
    let line_at = |offset: usize| line_starts.partition_point(|line_start| *line_start <= offset);
    while cursor < bytes.len() {
        if bytes.get(cursor..cursor.saturating_add(4)) == Some(b"<!--") {
            let Some(end) = html_comment_end(bytes, cursor) else {
                break;
            };
            cursor = end;
            continue;
        }
        if bytes.get(cursor).copied() == Some(b'<') {
            let Some(end) = find_html_tag_end(bytes, cursor, 16_384) else {
                break;
            };
            let Some(tag) = html.get(cursor..=end) else {
                break;
            };
            let lower = tag.to_ascii_lowercase();
            let closing = lower.starts_with("</");
            let self_closing = html_tag_is_self_closing(&lower);
            let tag_name = if closing {
                lower
                    .trim_start_matches("</")
                    .split(|ch: char| ch.is_ascii_whitespace() || ch == '>' || ch == '/')
                    .next()
                    .unwrap_or("")
            } else {
                lower
                    .trim_start_matches('<')
                    .split(|ch: char| ch.is_ascii_whitespace() || ch == '>' || ch == '/')
                    .next()
                    .unwrap_or("")
            };
            let is_void = is_html_void_name(tag_name.as_bytes());
            let is_hidden = !closing
                && (html_tag_is(&lower, "script", false)
                    || html_tag_is(&lower, "style", false)
                    || html_tag_is(&lower, "ix:hidden", false)
                    || div_style_is_hidden(&lower)
                    || lower.contains(" hidden")
                    || lower.contains("aria-hidden=\"true\""));
            if !closing && !self_closing && !is_void && !tag_name.is_empty() {
                if is_hidden {
                    hidden_tags.push((tag_name.to_string(), 1));
                } else if let Some((_, depth)) = hidden_tags
                    .last_mut()
                    .filter(|(hidden, _)| hidden == tag_name)
                {
                    *depth = depth.saturating_add(1);
                }
            } else if closing
                && let Some((_, depth)) = hidden_tags
                    .last_mut()
                    .filter(|(hidden, _)| hidden == tag_name)
            {
                if *depth > 1 {
                    *depth = depth.saturating_sub(1);
                } else {
                    hidden_tags.pop();
                }
            }
            if html_tag_is(&lower, "a", false) && !self_closing && tag_has_fragment_href(&lower) {
                suppressed = suppressed.saturating_add(1);
                anchor_skip = anchor_skip.saturating_add(1);
            }
            if html_tag_is(&lower, "a", true) && anchor_skip > 0 {
                anchor_skip = anchor_skip.saturating_sub(1);
                suppressed = suppressed.saturating_sub(1);
            }
            let block_tag = if self_closing {
                None
            } else {
                ["p", "li", "td", "div"]
                    .iter()
                    .find(|name| html_tag_is(&lower, name, closing))
            };
            if let Some(name) = block_tag {
                if *name == "div" {
                    if !closing {
                        if let Some(parent) = div_stack.last_mut() {
                            parent.has_child_block = true;
                            parent.text.clear();
                        }
                        div_stack.push(ProxyDivFrame {
                            start: cursor,
                            text: String::new(),
                            has_child_block: false,
                            capture: active.is_none() && hidden_tags.is_empty() && suppressed == 0,
                        });
                    } else if let Some(frame) = div_stack.pop()
                        && frame.capture
                        && !frame.has_child_block
                    {
                        let clean = frame.text.split_whitespace().collect::<Vec<_>>().join(" ");
                        if !clean.is_empty() {
                            out.push((line_at(frame.start), line_at(cursor), clean));
                        }
                    }
                } else if !closing {
                    if let Some(parent) = div_stack.last_mut() {
                        parent.has_child_block = true;
                        parent.text.clear();
                    }
                    if hidden_tags.is_empty() && suppressed == 0 {
                        active = Some(((*name).to_string(), cursor, String::new()));
                    }
                } else if active.as_ref().is_some_and(|(tag, _, _)| tag == *name)
                    && let Some((_, start, text)) = active.take()
                {
                    let clean = text.split_whitespace().collect::<Vec<_>>().join(" ");
                    if !clean.is_empty() {
                        out.push((line_at(start), line_at(cursor), clean));
                    }
                }
            }
            cursor = end.saturating_add(1);
            continue;
        }
        let next = bytes
            .get(cursor..)
            .unwrap_or_default()
            .iter()
            .position(|byte| *byte == b'<')
            .map(|n| cursor.saturating_add(n))
            .unwrap_or(bytes.len());
        if hidden_tags.is_empty() && suppressed == 0 {
            let target = if let Some((_, _, text)) = active.as_mut() {
                Some(text)
            } else {
                div_stack
                    .last_mut()
                    .filter(|frame| frame.capture && !frame.has_child_block)
                    .map(|frame| &mut frame.text)
            };
            if let Some(text) = target {
                let raw = html.get(cursor..next).unwrap_or("");
                let mut index = 0usize;
                while index < raw.len() {
                    if raw.as_bytes().get(index) == Some(&b'&')
                        && let Some((ch, size)) = raw.get(index..).and_then(html_entity)
                    {
                        text.push(ch);
                        index = index.saturating_add(size);
                    } else if let Some(ch) = raw.get(index..).and_then(|tail| tail.chars().next()) {
                        text.push(ch);
                        index = index.saturating_add(ch.len_utf8());
                    } else {
                        break;
                    }
                }
            }
        }
        cursor = next;
    }
    out
}

fn proxy_filter6_topic(title: &str) -> Option<&'static str> {
    let lower = title.to_ascii_lowercase();
    let excluded = [
        "employee stock",
        "director compensation",
        "non-employee director",
        "security ownership",
        "ratification",
        "independent registered public accounting firm",
        "accounting firm fees",
        "stock ownership",
        "shareholder proposal",
        "management proposal",
    ];
    if excluded.iter().any(|term| lower.contains(term)) {
        return None;
    }
    if lower.contains("board refreshment")
        && !contains_any(
            &lower,
            &[
                "ceo succession",
                "executive succession",
                "management succession",
            ],
        )
    {
        return None;
    }
    if [
        "research and development",
        "r&d",
        "product development",
        "new products",
        "innovation",
    ]
    .iter()
    .any(|term| lower.contains(term))
    {
        return Some("innovation");
    }
    if [
        "human capital",
        "human resources",
        "people and culture",
        "employee engagement",
        "employee relations",
        "labor relations",
        "workforce",
    ]
    .iter()
    .any(|term| lower.contains(term))
    {
        return Some("people");
    }
    if lower.contains("succession")
        && [
            "ceo",
            "executive",
            "senior",
            "leadership",
            "management",
            "talent",
        ]
        .iter()
        .any(|term| lower.contains(term))
    {
        return Some("leadership");
    }
    if [
        "internal control",
        "internal audit",
        "financial reporting",
        "financial statements",
        "accounting policies",
        "accounting practices",
        "code of ethics",
        "business conduct",
    ]
    .iter()
    .any(|term| lower.contains(term))
    {
        return Some("controls");
    }
    // Audit or risk oversight sections are only candidates when their body
    // supplies the concrete internal-control evidence below.
    if lower.contains("audit committee")
        || lower.contains("risk management")
        || lower.contains("risk oversight")
    {
        return Some("controls");
    }
    // Unadorned succession headings are accepted only if their body identifies
    // the senior or executive succession process, rather than board refreshment.
    if lower.contains("succession planning") {
        return Some("leadership");
    }
    None
}

fn proxy_filter6_section_is_relevant(title: &str, text: &str) -> bool {
    let Some(topic) = proxy_filter6_topic(title) else {
        return false;
    };
    let body = text.lines().skip(1).collect::<Vec<_>>().join(" ");
    let words = body.split_whitespace().count();
    let alphabetic = body.chars().filter(|ch| ch.is_alphabetic()).count();
    if words < 30 || alphabetic < 120 {
        return false;
    }
    let lower = body.to_ascii_lowercase();
    match topic {
        "innovation" => {
            contains_any(&lower, &["product", "research", "innovation", "r&d"])
                && contains_any(
                    &lower,
                    &[
                        "develop",
                        "commercial",
                        "pipeline",
                        "investment",
                        "spending",
                        "new product",
                        "research",
                    ],
                )
        }
        "people" => sentence_contains_groups(
            &lower,
            &[
                "employee",
                "workforce",
                "associate",
                "labor",
                "colleague",
                "team member",
            ],
            &[
                "retention",
                "turnover",
                "recruit",
                "hiring",
                "training",
                "safety",
                "labor relations",
                "collective bargaining",
                "union",
                "engagement survey",
                "engagement results",
                "engagement score",
                "engagement program",
                "career development",
                "pay equity",
                "workforce metric",
            ],
        ),
        "leadership" => sentence_contains_groups(
            &lower,
            &["ceo", "executive", "senior leadership", "senior management"],
            &[
                "succession",
                "successor",
                "candidate",
                "transition",
                "leadership development",
            ],
        ),
        "controls" => {
            let specific_control_process = [
                "annual internal control assessment",
                "periodic internal audit reports",
                "annual internal audit plan",
                "internal control deficiencies",
                "material weaknesses",
                "restatement of financial statements",
                "corrective action for control",
            ]
            .iter()
            .any(|term| lower.contains(term))
                || (lower.contains("non-gaap")
                    && lower.contains("integrity")
                    && contains_any(&lower, &["internal control", "financial statements"]));
            let code_enforcement = contains_any(&lower, &["code of ethics", "business conduct"])
                && contains_any(
                    &lower,
                    &[
                        "ethics hotline",
                        "reporting violations",
                        "investigations of alleged",
                        "employee complaints",
                    ],
                );
            specific_control_process || code_enforcement
        }
        _ => false,
    }
}

fn contains_any(text: &str, terms: &[&str]) -> bool {
    terms.iter().any(|term| text.contains(term))
}

fn sentence_contains_groups(text: &str, first: &[&str], second: &[&str]) -> bool {
    text.split(['.', ';', '\n'])
        .any(|sentence| contains_any(sentence, first) && contains_any(sentence, second))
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

pub(crate) fn html_tag_is(tag: &str, name: &str, closing: bool) -> bool {
    let prefix = if closing { "</" } else { "<" };
    let Some(rest) = tag.strip_prefix(prefix) else {
        return false;
    };
    let Some(after_name) = rest.strip_prefix(name) else {
        return false;
    };
    after_name
        .chars()
        .next()
        .is_some_and(|ch| ch.is_ascii_whitespace() || ch == '/' || ch == '>')
}

fn html_tag_name_is_at(bytes: &[u8], start: usize, name: &[u8]) -> bool {
    let Some(name_start) = start.checked_add(1) else {
        return false;
    };
    if bytes.get(start).copied() != Some(b'<') {
        return false;
    }
    let Some(name_end) = name_start.checked_add(name.len()) else {
        return false;
    };
    bytes
        .get(name_start..name_end)
        .is_some_and(|actual| actual.eq_ignore_ascii_case(name))
        && bytes
            .get(name_end)
            .is_some_and(|next| next.is_ascii_whitespace() || matches!(*next, b'/' | b'>'))
}

pub(crate) fn find_html_tag_end(bytes: &[u8], start: usize, max_bytes: usize) -> Option<usize> {
    let limit = start.checked_add(max_bytes)?.min(bytes.len());
    let mut quote = None;
    let mut cursor = start;
    while cursor < limit {
        let byte = *bytes.get(cursor)?;
        if let Some(delimiter) = quote {
            if byte == delimiter {
                quote = None;
            }
        } else if matches!(byte, b'\'' | b'"') {
            quote = Some(byte);
        } else if byte == b'>' {
            return Some(cursor);
        }
        cursor = cursor.checked_add(1)?;
    }
    None
}

fn html_tag_is_self_closing(tag: &str) -> bool {
    tag.strip_suffix('>')
        .is_some_and(|body| body.trim_end().ends_with('/'))
}

fn html_comment_end(bytes: &[u8], start: usize) -> Option<usize> {
    let content_start = start.checked_add(4)?;
    let relative_end = bytes
        .get(content_start..)?
        .windows(3)
        .position(|window| window == b"-->")?;
    content_start.checked_add(relative_end)?.checked_add(3)
}

fn find_html_tag(html: &str, name: &str, closing: bool) -> Option<usize> {
    let mut offset = 0usize;
    while let Some(relative_start) = html.get(offset..)?.find('<') {
        let start = offset.checked_add(relative_start)?;
        let end = html
            .get(start..)?
            .as_bytes()
            .iter()
            .take(16_384)
            .position(|byte| *byte == b'>')?
            .checked_add(start)?
            .checked_add(1)?;
        let tag = html.get(start..end)?;
        if html_tag_is(tag, name, closing) {
            return Some(start);
        }
        offset = end;
    }
    None
}

pub(crate) fn tag_has_bold_weight(tag: &str) -> bool {
    let lower = tag.to_ascii_lowercase();
    let Some(weight) = lower.find("font-weight") else {
        return false;
    };
    let Some(value) = lower
        .get(weight.saturating_add("font-weight".len())..)
        .and_then(|tail| {
            tail.find(':')
                .and_then(|colon| tail.get(colon.saturating_add(1)..))
        })
    else {
        return false;
    };
    let value =
        value.trim_start_matches(|ch: char| ch.is_ascii_whitespace() || ch == '"' || ch == '\'');
    value.starts_with("bold")
        || value.starts_with("700")
        || value.starts_with("800")
        || value.starts_with("900")
}

fn structural_block_title(
    html: &str,
    start: usize,
    start_end: usize,
    block: &str,
) -> Option<String> {
    let after_open = start_end.checked_add(1)?;
    let open_tag = html.get(start..after_open)?;
    let mut child_start = after_open;
    while html
        .get(child_start..)
        .and_then(|tail| tail.chars().next())
        .is_some_and(|ch| ch.is_ascii_whitespace())
    {
        child_start = html
            .get(child_start..)
            .and_then(|tail| tail.chars().next())
            .map_or(child_start, |ch| child_start.saturating_add(ch.len_utf8()));
    }
    let bold_block = tag_has_bold_weight(open_tag);
    let title = if bold_block {
        let scan_end = child_start.checked_add(1024)?.min(html.len());
        let mut bound = scan_end;
        while bound > child_start && !html.is_char_boundary(bound) {
            bound = bound.saturating_sub(1);
        }
        let content = html.get(child_start..bound)?;
        let lower = content.to_ascii_lowercase();
        let close = find_html_tag(&lower, block, true)?;
        let content = content.get(..close)?;
        if contains_html_tag(content, block)
            || contains_html_tag(content, "table")
            || contains_html_tag(content, "tr")
            || contains_html_tag(content, "td")
            || contains_html_tag(content, "a")
        {
            return None;
        }
        plain_html_text(content)
    } else {
        let tail = html.get(child_start..)?;
        let span_tag_end = tail
            .as_bytes()
            .iter()
            .take(16_384)
            .position(|byte| *byte == b'>')?;
        let span_tag = tail.get(..span_tag_end.saturating_add(1))?;
        if !html_tag_is(&span_tag.to_ascii_lowercase(), "span", false) {
            return None;
        }
        let span_content_start = child_start.saturating_add(span_tag_end).saturating_add(1);
        let span_scan_end = span_content_start.checked_add(512)?.min(html.len());
        let mut span_bound = span_scan_end;
        while span_bound > span_content_start && !html.is_char_boundary(span_bound) {
            span_bound = span_bound.saturating_sub(1);
        }
        let span_content = html.get(span_content_start..span_bound)?;
        let span_end = matching_html_close(span_content, "span")?;
        let content = span_content.get(..span_end)?;
        let after_span = span_content.get(span_end..)?;
        let close_span_end = after_span
            .find('>')?
            .saturating_add(span_end)
            .saturating_add(1);
        let after_span = span_content.get(close_span_end..)?;
        let after_span_lower = after_span.to_ascii_lowercase();
        let end_block = find_html_tag(&after_span_lower, block, true)?;
        if !plain_html_text(after_span.get(..end_block)?)
            .trim()
            .is_empty()
        {
            return None;
        }
        if tag_has_bold_weight(span_tag) {
            plain_html_text(content)
        } else {
            nested_bold_inline_title(content)?
        }
    };
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    (!title.is_empty() && title.len() <= 120).then_some(title)
}

fn nested_bold_inline_title(content: &str) -> Option<String> {
    let mut start = 0usize;
    while content
        .get(start..)
        .and_then(|tail| tail.chars().next())
        .is_some_and(char::is_whitespace)
    {
        start = start.saturating_add(content.get(start..)?.chars().next()?.len_utf8());
    }
    let tail = content.get(start..)?;
    let open_end = tail
        .as_bytes()
        .iter()
        .take(1024)
        .position(|byte| *byte == b'>')?;
    let open = tail.get(..open_end.saturating_add(1))?;
    let lower_open = open.to_ascii_lowercase();
    let closing_name = if html_tag_is(&lower_open, "span", false) && tag_has_bold_weight(open) {
        "span"
    } else if html_tag_is(&lower_open, "b", false) {
        "b"
    } else if html_tag_is(&lower_open, "strong", false) {
        "strong"
    } else {
        return None;
    };
    let text_start = start.saturating_add(open_end).saturating_add(1);
    let text_tail = content.get(text_start..)?;
    let lower_tail = text_tail.to_ascii_lowercase();
    let text_end = find_html_tag(&lower_tail, closing_name, true)?;
    let text = text_tail.get(..text_end)?;
    if contains_html_tag(text, "a")
        || contains_html_tag(text, "span")
        || contains_html_tag(text, "b")
        || contains_html_tag(text, "strong")
    {
        return None;
    }
    let close_start = text_start.saturating_add(text_end);
    let close_tail = content.get(close_start..)?;
    let close_end = close_tail.find('>')?.saturating_add(1);
    if !plain_html_text(content.get(close_start.saturating_add(close_end)..)?)
        .trim()
        .is_empty()
    {
        return None;
    }
    let title = plain_html_text(text);
    (!title.trim().is_empty()).then_some(title)
}

pub(crate) fn matching_html_close(html: &str, name: &str) -> Option<usize> {
    let mut depth = 1usize;
    let mut offset = 0usize;
    while let Some(relative_start) = html.get(offset..)?.find('<') {
        let start = offset.checked_add(relative_start)?;
        let relative_end = html
            .get(start..)?
            .as_bytes()
            .iter()
            .take(16_384)
            .position(|byte| *byte == b'>')?;
        let end = start.checked_add(relative_end)?.checked_add(1)?;
        let tag = html.get(start..end)?.to_ascii_lowercase();
        if html_tag_is(&tag, name, true) {
            depth = depth.checked_sub(1)?;
            if depth == 0 {
                return Some(start);
            }
        } else if html_tag_is(&tag, name, false) && !tag.ends_with("/>") {
            depth = depth.checked_add(1)?;
        }
        offset = end;
    }
    None
}

fn structural_title_is_relevant(title: &str, terms: &[&str]) -> bool {
    if terms.contains(&FILTER6_PROXY_STRUCTURAL_MARKER) {
        return proxy_filter6_topic(title).is_some();
    }
    let lower = title.to_ascii_lowercase();
    let proposal_or_compensation = [
        "benefit",
        "award",
        "committee",
        "compensation",
        "director",
        "election",
        "proposal",
        "shareholder",
        "stock",
        "vote",
    ]
    .iter()
    .any(|term| lower.contains(term));
    let matches_requested = terms
        .iter()
        .any(|term| lower.contains(&term.to_ascii_lowercase()));
    let people_topic = [
        "employee",
        "employees",
        "human capital",
        "leadership",
        "talent",
        "workforce",
        "labor",
        "management succession",
    ]
    .iter()
    .any(|topic| lower.starts_with(topic) || lower.starts_with(&format!("our {topic}")));
    matches_requested && people_topic && !proposal_or_compensation
}

fn bold_block_candidate(html: &str, start: usize, end: usize, block: &str, terms: &[&str]) -> bool {
    let Some(near_text_start) = end.checked_add(1) else {
        return false;
    };
    let Some(near_text_end) = near_text_start.checked_add(256) else {
        return false;
    };
    let mut near_bound = near_text_end.min(html.len());
    while near_bound > near_text_start && !html.is_char_boundary(near_bound) {
        near_bound = near_bound.saturating_sub(1);
    }
    let Some(near_text) = html.get(near_text_start..near_bound) else {
        return false;
    };
    let near_lower = near_text.to_ascii_lowercase();
    let has_people_topic = [
        "employee",
        "employees",
        "human capital",
        "leadership",
        "talent",
        "workforce",
        "labor",
        "management succession",
    ]
    .iter()
    .any(|topic| near_lower.contains(topic));
    let has_requested_topic = terms
        .iter()
        .filter(|term| **term != FILTER6_PROXY_STRUCTURAL_MARKER)
        .any(|term| near_lower.contains(&term.to_ascii_lowercase()));
    if !has_people_topic && !has_requested_topic {
        return false;
    }
    structural_block_title(html, start, end, block)
        .is_some_and(|title| structural_title_is_relevant(&title, terms))
}

fn structural_block_heading(
    html: &str,
    start: usize,
    start_end: usize,
    block: &str,
    terms: &[&str],
) -> Option<usize> {
    let after_open = start_end.checked_add(1)?;
    let scan_end = start.checked_add(MAX_STRUCTURAL_HEADING_LOOKAHEAD)?;
    let mut bound = scan_end.min(html.len());
    while bound > after_open && !html.is_char_boundary(bound) {
        bound = bound.saturating_sub(1);
    }
    let inner = html.get(after_open..bound)?;
    let lower_inner = inner.to_ascii_lowercase();
    let relative_close = find_html_tag(&lower_inner, block, true)?;
    let content = inner.get(..relative_close)?;
    if [block, "table", "tr", "td", "a", "script", "style"]
        .iter()
        .any(|name| contains_html_tag(content, name))
    {
        return None;
    }
    let title = structural_block_title(html, start, start_end, block)?;
    if !structural_title_is_relevant(&title, terms) {
        return None;
    }

    let close_abs = after_open.checked_add(relative_close)?;
    let close_tail = html.get(close_abs..)?;
    let close_tag_len = close_tail.find('>')?;
    let mut sibling_start = close_abs.saturating_add(close_tag_len).saturating_add(1);
    while html
        .get(sibling_start..)
        .and_then(|tail| tail.chars().next())
        .is_some_and(|ch| ch.is_ascii_whitespace())
    {
        sibling_start = html
            .get(sibling_start..)
            .and_then(|tail| tail.chars().next())
            .map_or(sibling_start, |ch| {
                sibling_start.saturating_add(ch.len_utf8())
            });
    }
    let sibling_tail = html.get(sibling_start..)?;
    let sibling_open_end = sibling_tail
        .as_bytes()
        .iter()
        .take(16_384)
        .position(|byte| *byte == b'>')?;
    let sibling_tag = sibling_tail.get(..sibling_open_end.saturating_add(1))?;
    if !html_tag_is(&sibling_tag.to_ascii_lowercase(), block, false) {
        return None;
    }
    let body_start = sibling_start
        .saturating_add(sibling_open_end)
        .saturating_add(1);
    let body_scan_end = sibling_start.checked_add(MAX_STRUCTURAL_HEADING_LOOKAHEAD)?;
    let mut body_bound = body_scan_end.min(html.len());
    while body_bound > body_start && !html.is_char_boundary(body_bound) {
        body_bound = body_bound.saturating_sub(1);
    }
    let body_region = html.get(body_start..body_bound)?;
    let body_lower = body_region.to_ascii_lowercase();
    let body_close = find_html_tag(&body_lower, block, true)?;
    let body_html = body_region.get(..body_close)?;
    if [block, "table", "tr", "td", "a", "script", "style"]
        .iter()
        .any(|name| contains_html_tag(body_html, name))
    {
        return None;
    }
    let visible_body = plain_html_text(body_html);
    let words = visible_body.split_whitespace().count();
    let has_prose_line = visible_body.lines().any(|line| {
        let word_count = line.split_whitespace().count();
        let alpha_count = line.chars().filter(|ch| ch.is_alphabetic()).count();
        let dot_leader_page = line.contains("...")
            && line.split_whitespace().last().is_some_and(|suffix| {
                !suffix.is_empty() && suffix.chars().all(|ch| ch.is_ascii_digit())
            });
        word_count >= 20 && alpha_count >= 80 && !dot_leader_page
    });
    let visible_body_lower = visible_body.to_ascii_lowercase();
    let body_aligned = if terms.contains(&FILTER6_PROXY_STRUCTURAL_MARKER) {
        let excerpt = format!("# {title}\n{visible_body}");
        proxy_filter6_section_is_relevant(&title, &excerpt)
    } else {
        ["employee", "development", "succession"]
            .iter()
            .any(|term| visible_body_lower.contains(term))
    };
    if words < 40 || !has_prose_line || !body_aligned {
        return None;
    }
    let body_close_abs = body_start.checked_add(body_close)?;
    let closing_tail = html.get(body_close_abs..)?;
    let closing_end = closing_tail.find('>')?;
    body_close_abs.checked_add(closing_end)?.checked_add(1)
}

pub(crate) fn contains_html_tag(html: &str, name: &str) -> bool {
    let mut offset = 0usize;
    while let Some(relative_start) = html.get(offset..).and_then(|tail| tail.find('<')) {
        let start = offset.saturating_add(relative_start);
        let Some(relative_end) = html.get(start..).and_then(|tail| {
            tail.as_bytes()
                .iter()
                .take(16_384)
                .position(|byte| *byte == b'>')
        }) else {
            return false;
        };
        let end = start.saturating_add(relative_end).saturating_add(1);
        let Some(tag) = html.get(start..end) else {
            return false;
        };
        let lower = tag.to_ascii_lowercase();
        if html_tag_is(&lower, name, false) || html_tag_is(&lower, name, true) {
            return true;
        }
        offset = end;
    }
    false
}

pub(crate) fn plain_html_text(html: &str) -> String {
    let bytes = html.as_bytes();
    let mut out = String::with_capacity(html.len().min(MAX_STRUCTURAL_HEADING_LOOKAHEAD));
    let mut index = 0usize;
    let mut hidden: Option<&str> = None;
    while index < bytes.len() {
        if bytes.get(index).copied() == Some(b'<') {
            let Some(relative_end) = bytes
                .get(index..)
                .and_then(|tail| tail.iter().take(16_384).position(|byte| *byte == b'>'))
            else {
                break;
            };
            let tag_end = index.saturating_add(relative_end).saturating_add(1);
            let Some(tag) = html.get(index..tag_end) else {
                break;
            };
            let lower = tag.to_ascii_lowercase();
            if lower.starts_with("<script") {
                hidden = Some("script");
            } else if lower.starts_with("<style") {
                hidden = Some("style");
            } else if hidden.is_some_and(|name| lower.starts_with(&format!("</{name}"))) {
                hidden = None;
            } else if hidden.is_none()
                && (lower.starts_with("<div")
                    || lower.starts_with("</div")
                    || lower.starts_with("<p")
                    || lower.starts_with("</p")
                    || lower.starts_with("<br")
                    || lower.starts_with("<tr")
                    || lower.starts_with("</tr"))
            {
                out.push('\n');
            } else if hidden.is_none() {
                out.push(' ');
            }
            index = tag_end;
            continue;
        }
        if hidden.is_none()
            && html.get(index..).is_some_and(|tail| tail.starts_with('&'))
            && let Some((decoded, length)) = html_entity(html.get(index..).unwrap_or(""))
        {
            if !decoded.is_control() || decoded == '\n' || decoded == '\t' {
                out.push(decoded);
            }
            index = index.saturating_add(length);
            continue;
        }
        let Some(ch) = html.get(index..).and_then(|tail| tail.chars().next()) else {
            break;
        };
        if hidden.is_none() && (!ch.is_control() || ch == '\n' || ch == '\t') {
            out.push(ch);
        }
        index = index.saturating_add(ch.len_utf8());
    }
    out
}

#[cfg(test)]
mod structural_heading_tests {
    use super::{
        bold_block_candidate, structural_block_heading, structural_block_title,
        structural_title_is_relevant,
    };

    #[test]
    fn styled_employee_div_is_a_structural_candidate() {
        let body = "Employees across the company receive training in technical specialties, customer service, operations, leadership, safety, and product development. Managers review progress each quarter and identify opportunities for mentoring, professional growth, and deeper expertise in the markets and industries the company serves. Employees also receive continuing education, peer guidance, and career planning support.";
        let html = format!(
            "<article><div><span style=\"font-weight:700\">Our Employees</span></div><div><span>{body}</span></div></article>"
        );
        let start = html.find("<div>").unwrap_or(0);
        let end = html
            .get(start..)
            .and_then(|tail| tail.find('>'))
            .map(|n| start + n)
            .unwrap_or(0);
        let title = structural_block_title(&html, start, end, "div");
        assert!(title.is_some());
        assert!(title.is_some_and(|title| structural_title_is_relevant(&title, &["employee"])));
        assert!(bold_block_candidate(
            &html,
            start,
            end,
            "div",
            &["employee"]
        ));
        assert!(structural_block_heading(&html, start, end, "div", &["employee"]).is_some());
    }
}

#[cfg(test)]
mod filter6_proxy_extraction_tests {
    use super::{
        EvidencePack, MAX_EXCERPT_BYTES, extract_proxy_filter6_sections,
        proxy_filter6_relevant_sentences, quote_location_valid, source_excerpt_budget,
    };
    use std::collections::BTreeMap;

    fn body(words: &str) -> String {
        let repeated = words.repeat(8);
        repeated
    }

    #[test]
    fn extracts_substantive_people_succession_and_control_sections() {
        let html = format!(
            "<h2>Human Capital Matters</h2><p>{}</p><h2>CEO and Senior Leadership Succession Planning</h2><p>{}</p><h2>Risk Management and Internal Controls</h2><p>{}</p>",
            body(
                "Our workforce engagement and retention strategy develops employees through training and opportunities. "
            ),
            body(
                "The board reviews CEO and senior executive succession plans and develops internal candidates to support leadership transition. "
            ),
            body(
                "The audit committee reviews the annual internal control assessment, periodic internal audit reports, and the annual internal audit plan for financial reporting. "
            ),
        );
        let sections = extract_proxy_filter6_sections(&html, 8_192).unwrap_or_default();
        assert_eq!(sections.len(), 3);
        let text = sections
            .iter()
            .map(|section| section.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(text.contains("workforce engagement and retention"));
        assert!(text.contains("senior executive succession plans"));
        assert!(text.contains("annual internal control assessment"));
        assert!(
            sections
                .iter()
                .all(|section| section.text.lines().count() > 1)
        );
    }

    #[test]
    fn rejects_compensation_ratification_sales_toc_and_heading_only() {
        let html = format!(
            "<h1>Table of Contents</h1><h2>Human Capital Management</h2>...... 40\n<h1>Part I</h1><h2>Human Capital Management and Compensation Committee</h2><p>{}</p><h2>Ratification of Independent Registered Public Accounting Firm</h2><p>{}</p><h2>Organic Sales Growth</h2><p>{}</p><h2>Leadership Succession Planning</h2>",
            body(
                "The committee reviews compensation arrangements for named executive officers and makes recommendations on incentive awards. "
            ),
            body(
                "The board recommends ratification of the appointment of the independent registered public accounting firm for the coming year. "
            ),
            body(
                "Organic sales grew in the current year as customers purchased more products across multiple markets and channels. "
            ),
        );
        assert!(extract_proxy_filter6_sections(&html, 8_192).is_err());
    }

    #[test]
    fn rejects_generic_risk_heading_without_internal_control_content() {
        let html = format!(
            "<h2>Risk Management</h2><p>{}</p>",
            body(
                "The board regularly reviews market conditions, business strategy and enterprise risks with senior management. "
            ),
        );
        assert!(extract_proxy_filter6_sections(&html, 8_192).is_err());
    }

    #[test]
    fn rejects_board_refreshment_and_aspirational_people_culture() {
        let board_only = format!(
            "<h2>Board Refreshment and Succession Planning</h2><p>{}</p>",
            body(
                "The committee evaluates current and future board needs, identifies director candidates, and recommends nominees to the board. Senior management may refer candidates for board service, but the section describes director succession rather than executive succession. "
            ),
        );
        assert!(extract_proxy_filter6_sections(&board_only, 8_192).is_err());

        let aspirational = "<h2>People and Culture</h2><p>As a global company, our success is rooted in a work culture that values broad perspectives, respect for others and strong engagement across the company. We are an equal opportunity employer and believe employees are encouraged to leverage their collective talents.</p>";
        assert!(extract_proxy_filter6_sections(aspirational, 8_192).is_err());
    }

    #[test]
    fn accepts_company_specific_non_gaap_control_monitoring() {
        let html = "<h2>The Audit Committee is responsible for, among other things</h2><p>The committee monitors the integrity of Akamai’s consolidated financial statements, including use of non-GAAP measures and metrics. It oversees the company’s system of internal controls and internal audit function, which reports directly to the committee, and evaluates qualifications, independence and performance.</p>";
        let sections = extract_proxy_filter6_sections(html, 8_192).unwrap_or_default();
        assert_eq!(sections.len(), 1);
    }

    #[test]
    fn rejects_executive_ownership_eligibility_without_issuer_practice_evidence() {
        let ownership_only = "<p>Equity interests that count toward the satisfaction of the ownership guideline include shares owned directly or indirectly by the executive, including restricted or unrestricted shares or stock units (excluding unearned restricted shares or stock units that remain subject to achievement of performance goals), and shares owned in savings plans or acquired through an employee stock purchase plan.</p>";
        assert!(extract_proxy_filter6_sections(ownership_only, 4_096).is_err());

        let substantive_alternatives = concat!(
            "<p>The Compensation Committee granted named executive officers performance-based RSUs with payouts determined by three-year relative total shareholder return targets.</p>",
            "<p>The Audit Committee reviewed the annual internal control assessment and periodic internal audit reports, and approved the annual internal audit plan.</p>"
        );
        assert_eq!(
            extract_proxy_filter6_sections(substantive_alternatives, 4_096)
                .unwrap_or_default()
                .len(),
            2
        );
    }

    #[test]
    fn retrieves_product_and_executive_incentive_practices_but_not_pay_boilerplate() {
        let relevant = concat!(
            "<p>The company launched a new financial product and invested in research and development to expand the commercial pipeline.</p>",
            "<p>The committee granted named executives performance awards tied to annual revenue and cash-flow targets.</p>"
        );
        let sections = extract_proxy_filter6_sections(relevant, 4_096).unwrap_or_default();
        assert_eq!(sections.len(), 2);
        let generic = "<p>The committee reviews executive compensation and considers market data when setting salaries and benefits.</p>";
        assert!(extract_proxy_filter6_sections(generic, 4_096).is_err());
    }

    #[test]
    fn preserves_decimals_and_rejects_unfinished_sentence_fragments() {
        let source = "The committee reduced the maximum performance award payout factor from 3.0x to 2.5x of target for named executive officers.";
        let sections =
            extract_proxy_filter6_sections(&format!("<p>{source}</p>"), 4_096).unwrap_or_default();
        assert_eq!(sections.len(), 1);
        assert!(sections[0].text.contains("3.0x to 2.5x of target"));
        assert!(
            proxy_filter6_relevant_sentences(
                "The committee chose these as measures for the 2023 PSUs in"
            )
            .is_empty()
        );
    }

    #[test]
    fn retrieves_scoped_visible_paragraphs_without_a_topic_heading() {
        let html = concat!(
            "<html><body><a href='#succession'>CEO succession</a>",
            "<p>The committee conducts an annual review of CEO and senior executive succession, identifies internal successors, and evaluates leadership development plans.</p>",
            "<p>The report describes the annual internal audit plan, periodic audit reports, and the company's internal control assessment for financial reporting.</p>",
            "<p>For more information, see our Sustainability Report for human capital details.</p>",
            "</body></html>"
        );
        let sections = extract_proxy_filter6_sections(html, 4_096).unwrap_or_default();
        assert_eq!(sections.len(), 2);
        assert!(
            sections
                .iter()
                .all(|section| section.start_line > 0 && section.end_line >= section.start_line)
        );
        assert!(
            !sections
                .iter()
                .any(|section| section.text.contains("Sustainability Report"))
        );
        let paragraph = sections
            .iter()
            .find(|section| section.title == "Proxy statement paragraph")
            .expect("substantive paragraph was recovered");
        let quote = "The committee conducts an annual review of CEO and senior executive succession, identifies internal successors, and evaluates leadership development plans.";
        assert!(paragraph.text.contains(quote));
        assert_eq!(paragraph.end_line, paragraph.start_line + 1);
        let pack = EvidencePack {
            schema_version: 1,
            registry_version: "r1".into(),
            registry_hash: "0".repeat(64),
            stage: "deep".into(),
            subject_id: "issuer".into(),
            filing_id: "accession".into(),
            filing_hash: "0".repeat(64),
            source_refs: Vec::new(),
            owner_inputs: BTreeMap::new(),
            scope_filters: vec![6],
            sections: vec![paragraph.clone()],
            computed_facts: BTreeMap::new(),
            raised_flags: Vec::new(),
            extraction_gaps: Vec::new(),
            questions: Vec::new(),
            hash: String::new(),
        };
        assert!(quote_location_valid(
            &pack,
            quote,
            &format!("section:0:{}", paragraph.start_line + 1)
        ));
        assert!(!quote_location_valid(
            &pack,
            quote,
            &format!("section:0:{}", paragraph.start_line)
        ));
    }

    #[test]
    fn retains_substantive_talent_development_heading_and_rejects_director_only() {
        let valid = "<h2>Talent Development</h2><p>The committee reviews CEO succession and management development with the chief human resources officer at each meeting, and evaluates successor candidates for executive roles.</p>";
        assert!(
            !extract_proxy_filter6_sections(valid, 4_096)
                .unwrap_or_default()
                .is_empty()
        );
        let director_only = "<h2>Board Refreshment and Succession Planning</h2><p>The committee reviews director succession, evaluates board candidates and recommends nominees to the board. Senior management may refer candidates for board service.</p>";
        assert!(extract_proxy_filter6_sections(director_only, 4_096).is_err());
    }

    #[test]
    fn ignores_hidden_content_and_pay_ratio_calculations() {
        let html = concat!(
            "<div style='display:none'><p>The audit committee conducts an annual internal control assessment and periodic internal audit testing.</p></div>",
            "<ix:hidden><p>The board reviews CEO and senior executive succession planning each year.</p></ix:hidden>",
            "<p>We calculate the median employee's annual compensation and compare it with the CEO pay ratio.</p>",
            "<p>Nominees should have expertise in overseeing senior executive succession and research and development.</p>",
            "<p>Our tenants developed innovative products and invested in research pipelines.</p>"
        );
        assert!(extract_proxy_filter6_sections(html, 4_096).is_err());
    }

    #[test]
    fn self_closing_table_cells_do_not_swallow_later_evidence_blocks() {
        let html = concat!(
            "<table><tr><td>Page number</td><td colspan='3' style='padding:0 1pt'/></tr></table>",
            "<div style='margin-bottom:2pt'><span>The Nominating and Governance Committee is responsible for succession planning for senior management, including the Chief Executive Officer;</span></div>"
        );
        let sections = extract_proxy_filter6_sections(html, 4_096).unwrap_or_default();
        assert_eq!(sections.len(), 1);
        assert!(
            sections[0]
                .text
                .contains("succession planning for senior management")
        );
    }

    #[test]
    fn rejects_boilerplate_audit_committee_report_but_keeps_specific_control_program() {
        let boilerplate = format!(
            "<h2>Report of the Audit Committee</h2><p>{}</p>",
            body(
                "The audit committee reviewed the financial statements with management and the independent registered public accounting firm. The auditor reports on effectiveness of internal control over financial reporting. "
            ),
        );
        assert!(extract_proxy_filter6_sections(&boilerplate, 8_192).is_err());

        let specific = format!(
            "<h2>Risk Oversight</h2><p>{}</p>",
            body(
                "The committee discusses risks to internal controls through its annual internal control assessment, periodic internal audit reports, and annual internal audit plan. "
            ),
        );
        let sections = extract_proxy_filter6_sections(&specific, 8_192).unwrap_or_default();
        assert_eq!(sections.len(), 1);
    }

    #[test]
    fn excerpt_budget_is_enforced_and_oversized_budget_rejected() {
        let html = format!(
            "<h2>Human Capital Management</h2><p>{}</p>",
            body(
                "Employees receive training and the company regularly monitors engagement and retention. "
            ),
        );
        assert!(extract_proxy_filter6_sections(&html, 64).is_err());
        assert!(extract_proxy_filter6_sections(&html, MAX_EXCERPT_BYTES + 1).is_err());
    }

    #[test]
    fn source_budgets_match_assembly_with_each_amendment_source() {
        assert!(matches!(
            source_excerpt_budget(12_000, true, true, false, 2),
            Ok(3_000)
        ));
        assert!(matches!(
            source_excerpt_budget(12_000, true, true, false, 0),
            Ok(6_000)
        ));
        assert!(source_excerpt_budget(3, true, true, false, 2).is_err());
    }
}

#[cfg(test)]
mod current_html_visibility_tests {
    use std::collections::BTreeSet;

    use super::{
        extract_html_sections, extract_source_sections_for_engine, without_inert_html_regions,
    };

    #[test]
    fn current_renderer_excludes_hidden_heading_body_and_inline_descendants() {
        let terms = ["succession"];
        let hidden = concat!(
            "<h2 style='display:none'>CEO Succession Planning</h2>",
            "<p hidden>The board reviews CEO and senior executive succession plans and identifies internal successors for leadership transition.</p>",
            "<h2>Other Governance</h2><p>Visible governance text without the requested evidence.</p>"
        );
        assert!(extract_html_sections(hidden, &terms, 4_096).is_ok());
        let visible = without_inert_html_regions(hidden).unwrap_or_default();
        assert!(visible.len() < hidden.len());
        assert_eq!(visible.matches('\n').count(), hidden.matches('\n').count());
        assert!(extract_html_sections(&visible, &terms, 4_096).is_err());
        assert!(
            extract_source_sections_for_engine(
                "deep",
                &BTreeSet::from([6]),
                "annual_report",
                hidden,
                4_096,
                true,
            )
            .is_err()
        );

        let mixed = concat!(
            "<h2>CEO Succession Planning</h2><p>The committee reviews CEO and senior executive succession plans, ",
            "<span style='visibility:hidden'>and identifies internal successors</span> ",
            "while discussing leadership transition with management.</p>"
        );
        let visible = without_inert_html_regions(mixed).unwrap_or_default();
        let sections = extract_html_sections(&visible, &terms, 4_096).unwrap_or_default();
        assert_eq!(sections.len(), 1);
        assert!(
            sections[0]
                .text
                .contains("CEO and senior executive succession plans")
        );
        assert!(!sections[0].text.contains("identifies internal successors"));

        let legacy = extract_html_sections(mixed, &terms, 4_096).unwrap_or_default();
        assert!(legacy[0].text.contains("identifies internal successors"));
        assert!(
            extract_source_sections_for_engine(
                "deep",
                &BTreeSet::from([5]),
                "annual_report",
                mixed,
                4_096,
                true,
            )
            .is_err()
        );
    }

    #[test]
    fn current_renderer_handles_aria_hidden_and_ix_hidden_containers() {
        let html = concat!(
            "<div aria-hidden='true'><h2>CEO Succession Planning</h2><p>The committee reviews CEO and senior executive succession plans and discusses leadership transition.</p></div>",
            "<ix:hidden><h2>CEO Succession Planning</h2><p>The committee reviews CEO and senior executive succession plans and discusses leadership transition.</p></ix:hidden>"
        );
        let visible = without_inert_html_regions(html).unwrap_or_default();
        assert!(extract_html_sections(&visible, &["succession"], 4_096).is_err());

        let data_attribute = "<h2>CEO Succession Planning</h2><p data-hidden='true'>The committee reviews CEO and senior executive succession plans and discusses leadership transition.</p>";
        let visible = without_inert_html_regions(data_attribute).unwrap_or_default();
        assert!(visible.contains("The committee reviews"));

        let relationship = format!(
            "<div style='display:none'><ix:header><ix:resources><ix:relationship ref='{}'/></ix:resources></ix:header></div><h2>Business</h2><p>The company provides products and services to customers in its markets.</p>",
            "x".repeat(22 * 1024)
        );
        let visible = without_inert_html_regions(&relationship)
            .expect("bounded oversized tag inside hidden metadata is discarded");
        assert!(visible.contains("The company provides products"));
        assert!(!visible.contains("relationship"));
    }
}

#[cfg(test)]
mod amendment_pack_tests {
    use std::collections::BTreeMap;

    use crate::research::{
        AnnualReportAmendmentEvidence, Answer, AnswerFile, Assessment, Confidence, EvidencePack,
        FilterAnswer, PackAssemblyInput, QuestionRegistry, Verdict, hash_bytes, verify_answers,
    };

    const RISK_BODY: &str = "The company's exposure to competition, technology change, supplier dependence, product quality, and customer demand could reduce sales. Management monitors these conditions and maintains operating plans to respond to disruptions. A prolonged recession or failure to execute product improvements may compress margins, weaken customer retention, and diminish the value of the franchise.";

    fn input(annual: Vec<u8>) -> PackAssemblyInput {
        PackAssemblyInput {
            subject_id: "issuer-1".into(),
            stage: "deep".into(),
            group_filters: vec![5],
            filing_id: "original-accession/annual.htm".into(),
            filing_hash: hash_bytes(&annual).unwrap_or_default(),
            proxy_id: None,
            annual_report_html: Some(annual),
            proxy_html: None,
            web_evidence: Vec::new(),
            computed_facts: BTreeMap::new(),
            owner_inputs: BTreeMap::new(),
            raised_flags: Vec::new(),
            max_excerpt_bytes: 8_192,
            current_extraction: false,
        }
    }

    fn deep12_input(annual: Vec<u8>) -> PackAssemblyInput {
        let mut input = input(annual);
        input.group_filters = vec![1, 2];
        input.current_extraction = true;
        input
    }

    #[test]
    fn amendment_body_is_separately_referenced_and_missing_section_is_named() {
        let registry = QuestionRegistry::load(std::path::Path::new("questions.toml"));
        assert!(registry.is_ok());
        let Some(registry) = registry.ok() else {
            return;
        };
        let annual =
            format!("<h2>Risk Factors</h2><p>Original evidence. {RISK_BODY}</p>").into_bytes();
        let amendment =
            format!("<h2>Risk Factors</h2><p>Amended evidence. {RISK_BODY}</p>").into_bytes();
        let hash = hash_bytes(&amendment).unwrap_or_default();
        let assembled = EvidencePack::assemble_with_amendments(
            &registry,
            input(annual),
            vec![AnnualReportAmendmentEvidence {
                reference: "amendment-accession/annual.htm".into(),
                filing_date: "2026-02-04".into(),
                hash,
                html: amendment,
                chronology_ambiguous: false,
            }],
        );
        assert!(assembled.is_ok(), "{assembled:?}");
        let Some(pack) = assembled.ok() else {
            return;
        };
        assert!(pack.source_refs.iter().any(|source| {
            source.kind == "annual_report_amendment"
                && source.reference == "amendment-accession/annual.htm"
        }));
        assert!(pack.sections.iter().any(|section| {
            section.source == "annual_report"
                && section.source_reference == "amendment-accession/annual.htm"
        }));

        let unresolved = EvidencePack::assemble_with_amendments(
            &registry,
            input(
                format!("<h2>Risk Factors</h2><p>Original evidence. {RISK_BODY}</p>").into_bytes(),
            ),
            vec![AnnualReportAmendmentEvidence {
                reference: "amendment-without-scope/annual.htm".into(),
                filing_date: "2026-02-04".into(),
                hash: hash_bytes(b"<h2>Exhibits</h2><p>Unrelated exhibit text.</p>")
                    .unwrap_or_default(),
                html: b"<h2>Exhibits</h2><p>Unrelated exhibit text.</p>".to_vec(),
                chronology_ambiguous: true,
            }],
        );
        assert!(unresolved.is_ok(), "{unresolved:?}");
        let Some(pack) = unresolved.ok() else {
            return;
        };
        assert!(
            pack.extraction_gaps.iter().any(|gap| {
                gap.starts_with("annual_report_amendment_without_requested_section:")
            })
        );
        assert!(
            pack.extraction_gaps
                .iter()
                .any(|gap| { gap.starts_with("annual_report_amendment_chronology_ambiguous:") })
        );
    }

    #[test]
    fn original_only_answer_is_unknown_when_managed_amendment_exists() {
        let registry = QuestionRegistry::load(std::path::Path::new("questions.toml"));
        assert!(registry.is_ok());
        let Some(registry) = registry.ok() else {
            return;
        };
        let annual =
            format!("<h2>Risk Factors</h2><p>Original evidence. {RISK_BODY}</p>").into_bytes();
        let amendment =
            format!("<h2>Risk Factors</h2><p>Amended evidence. {RISK_BODY}</p>").into_bytes();
        let assembled = EvidencePack::assemble_with_amendments(
            &registry,
            input(annual),
            vec![AnnualReportAmendmentEvidence {
                reference: "amendment-accession/annual.htm".into(),
                filing_date: "2026-02-04".into(),
                hash: hash_bytes(&amendment).unwrap_or_default(),
                html: amendment,
                chronology_ambiguous: false,
            }],
        );
        assert!(assembled.is_ok(), "{assembled:?}");
        let Some(pack) = assembled.ok() else {
            return;
        };
        let original = pack
            .sections
            .iter()
            .position(|section| section.source_reference == "original-accession/annual.htm");
        assert!(original.is_some());
        let Some(original) = original else {
            return;
        };
        let section = &pack.sections[original];
        let quote = "Original evidence";
        let offset = section.text.find(quote);
        assert!(offset.is_some());
        let Some(offset) = offset else {
            return;
        };
        let line = section.start_line.saturating_add(
            section
                .text
                .bytes()
                .take(offset)
                .filter(|byte| *byte == b'\n')
                .count(),
        );
        let answers = pack
            .questions
            .iter()
            .map(|question| Answer {
                question_id: question.id.clone(),
                answer: "The cited original text supports this assessment.".into(),
                assessment: Assessment::Favorable,
                quote: if question.source == "annual_report" {
                    quote.into()
                } else {
                    String::new()
                },
                location: if question.source == "annual_report" {
                    format!("section:{original}:{line}")
                } else {
                    String::new()
                },
                confidence: Confidence::High,
            })
            .collect();
        let verification = verify_answers(
            &pack,
            &registry,
            AnswerFile {
                schema_version: 1,
                pack_hash: pack.hash.clone(),
                registry_version: pack.registry_version.clone(),
                prompt_version: "test".into(),
                model_name: "test".into(),
                answered_at: "2026-12-03".into(),
                answers,
                filters: vec![FilterAnswer {
                    filter: 5,
                    verdict: Verdict::Unknown,
                    fail_basis: Vec::new(),
                }],
                certainty_tier: None,
                owner_notes: BTreeMap::new(),
                run_note: None,
                session_input_tokens: None,
                session_output_tokens: None,
                flag_answers: BTreeMap::new(),
            },
        );
        assert!(verification.is_ok(), "{verification:?}");
        if let Ok(verified) = verification {
            assert!(
                verified
                    .answers
                    .iter()
                    .filter(|answer| {
                        pack.questions.iter().any(|question| {
                            question.id == answer.question_id && question.source == "annual_report"
                        })
                    })
                    .all(|answer| answer.assessment == Assessment::Unknown)
            );
        }
    }

    #[test]
    fn current_deep12_checks_original_and_each_amendment_independently() {
        let registry = QuestionRegistry::load(std::path::Path::new("questions.toml"));
        assert!(registry.is_ok());
        let Some(registry) = registry.ok() else {
            return;
        };
        let original = b"<h2>Description of Business</h2><p>We operate local commerce delivery marketplaces and provide delivery and merchant services to local restaurants and retailers.</p>".to_vec();
        let bad_amendments = [
            (
                "dvn-amendment/annual.htm",
                "<h2>Compensation Program and Risk-Taking</h2><p>Our incentive plans motivate executives to achieve near-term and long-term objectives and encourage prudent risk-taking.</p>",
            ),
            (
                "echo-amendment/annual.htm",
                "<h2>Risk Assessment</h2><p>Our compensation program combines fixed salary, variable cash bonuses, and equity awards to encourage executive performance while avoiding excessive risk.</p>",
            ),
            (
                "tesla-amendment/annual.htm",
                "<h2>Code of Business Ethics and Corporate Governance Guidelines</h2><p>Directors and employees follow ethical standards, and the compensation committee reviews incentive risk and related policies.</p>",
            ),
        ];
        let mut amendments: Vec<_> = bad_amendments
            .iter()
            .map(|(reference, text)| AnnualReportAmendmentEvidence {
                reference: (*reference).into(),
                filing_date: "2026-03-01".into(),
                hash: hash_bytes(text.as_bytes()).unwrap_or_default(),
                html: text.as_bytes().to_vec(),
                chronology_ambiguous: false,
            })
            .collect();
        let dash = "<h2>Description of Business</h2><p>We operate local commerce delivery marketplaces and provide delivery and merchant services for restaurants, retailers, and consumers in our markets.</p>";
        amendments.push(AnnualReportAmendmentEvidence {
            reference: "dash-amendment/annual.htm".into(),
            filing_date: "2026-03-02".into(),
            hash: hash_bytes(dash.as_bytes()).unwrap_or_default(),
            html: dash.as_bytes().to_vec(),
            chronology_ambiguous: false,
        });
        let assembled =
            EvidencePack::assemble_with_amendments(&registry, deep12_input(original), amendments);
        assert!(assembled.is_ok(), "{assembled:?}");
        let Some(pack) = assembled.ok() else {
            return;
        };
        for (reference, _) in bad_amendments {
            assert!(pack.extraction_gaps.iter().any(|gap| {
                gap == &format!("annual_report_amendment_without_requested_section:{reference}")
            }));
            assert!(
                !pack
                    .sections
                    .iter()
                    .any(|section| section.source_reference == reference)
            );
        }
        assert!(pack.sections.iter().any(|section| {
            section.source_reference == "dash-amendment/annual.htm"
                && section.text.contains("delivery marketplaces")
        }));
        assert!(pack.sections.iter().any(|section| {
            section.source_reference == "original-accession/annual.htm"
                && section.text.contains("delivery marketplaces")
        }));
    }

    #[test]
    fn current_deep12_amendment_cannot_rescue_an_unqualified_original() {
        let registry = QuestionRegistry::load(std::path::Path::new("questions.toml"));
        assert!(registry.is_ok());
        let Some(registry) = registry.ok() else {
            return;
        };
        let original = b"<h2>Risk Assessment</h2><p>Our executive compensation program uses equity awards and ethics rules to encourage responsible executive behavior.</p>".to_vec();
        let dash = b"<h2>Description of Business</h2><p>We operate local commerce delivery marketplaces and provide delivery and merchant services for restaurants, retailers, and consumers.</p>".to_vec();
        let assembled = EvidencePack::assemble_with_amendments(
            &registry,
            deep12_input(original),
            vec![AnnualReportAmendmentEvidence {
                reference: "dash-amendment/annual.htm".into(),
                filing_date: "2026-03-02".into(),
                hash: hash_bytes(&dash).unwrap_or_default(),
                html: dash,
                chronology_ambiguous: false,
            }],
        );
        assert!(matches!(assembled, Err(crate::error::Error::NotFound(_))));
    }

    #[test]
    fn historical_deep12_pack_generation_keeps_pre_gate_behavior() {
        let registry = QuestionRegistry::load(std::path::Path::new("questions.toml"));
        assert!(registry.is_ok());
        let Some(registry) = registry.ok() else {
            return;
        };
        let original = b"<h2>Risk Assessment</h2><p>Our executive compensation program uses equity awards and ethics rules to encourage responsible executive behavior.</p>".to_vec();
        let mut legacy = deep12_input(original);
        legacy.current_extraction = false;
        let assembled = EvidencePack::assemble(&registry, legacy);
        assert!(assembled.is_ok(), "{assembled:?}");
    }
}

fn heading(line: &str) -> Option<String> {
    let s = line.trim();
    if let Some(title) = s.strip_prefix("#@") {
        return Some(title.trim().to_string());
    }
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
pub struct AnnualReportAmendmentEvidence {
    pub reference: String,
    pub filing_date: String,
    pub hash: String,
    pub html: Vec<u8>,
    pub chronology_ambiguous: bool,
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
    /// Apply current visibility handling. Historical engines keep the original
    /// parser output so archived answers and packs remain replayable.
    pub current_extraction: bool,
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
            for key in computed_fact_keys(&question.id).unwrap_or_default() {
                if let Some(value) = self.computed_facts.get(*key) {
                    s.push_str(&format!(
                        "\n[computed_basis:{} key:{}] {}",
                        question.id, key, value
                    ));
                }
            }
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
        Self::assemble_with_amendments(registry, input, Vec::new())
    }

    pub fn assemble_with_amendments(
        registry: &QuestionRegistry,
        input: PackAssemblyInput,
        mut amendments: Vec<AnnualReportAmendmentEvidence>,
    ) -> Result<Self> {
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
        if amendments.len() > 4 {
            return Err(Error::Limit(
                "annual amendment sources exceed the bounded pack limit".into(),
            ));
        }
        amendments.sort_by(|left, right| {
            (&left.filing_date, &left.reference).cmp(&(&right.filing_date, &right.reference))
        });
        let mut amendment_references = BTreeSet::new();
        for amendment in &amendments {
            if amendment.reference.is_empty()
                || amendment.reference.len() > 2_048
                || amendment.reference == input.filing_id
                || amendment.html.len() > 32 * 1024 * 1024
                || !is_sha256(&amendment.hash)
                || !amendment_references.insert(amendment.reference.as_str())
                || hash_bytes(&amendment.html)? != amendment.hash
            {
                return Err(Error::Integrity(
                    "annual amendment reference or content hash is invalid".into(),
                ));
            }
        }
        let scope: BTreeSet<u8> = input.group_filters.iter().copied().collect();
        let canonical_filters: Vec<u8> = scope.iter().copied().collect();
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
        let source_budget = source_excerpt_budget(
            input.max_excerpt_bytes,
            needs_annual,
            needs_proxy,
            needs_web && !web_evidence.is_empty(),
            amendments.len(),
        )?;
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
            let mut extracted = extract_source_sections_for_engine(
                &input.stage,
                &scope,
                "annual_report",
                html,
                source_budget,
                input.current_extraction,
            )?;
            if input.current_extraction
                && !current_annual_source_acceptable(
                    &input.stage,
                    &canonical_filters,
                    &extracted.iter().collect::<Vec<_>>(),
                )
            {
                return Err(Error::NotFound(
                    "annual source does not satisfy this group’s evidence contract".into(),
                ));
            }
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
        if needs_annual {
            if amendments
                .iter()
                .any(|amendment| amendment.chronology_ambiguous)
            {
                extraction_gaps.push(
                    "annual_report_amendment_chronology_ambiguous: same-day amendments cannot be ordered".into(),
                );
            }
            for amendment in &amendments {
                let html = std::str::from_utf8(&amendment.html)
                    .map_err(|_| Error::Invalid("annual amendment text is not UTF-8".into()))?;
                source_refs.push(PackSource {
                    kind: "annual_report_amendment".into(),
                    reference: amendment.reference.clone(),
                    hash: amendment.hash.clone(),
                });
                let mut extracted = match extract_source_sections_for_engine(
                    &input.stage,
                    &scope,
                    "annual_report",
                    html,
                    source_budget,
                    input.current_extraction,
                ) {
                    Ok(sections) => sections,
                    Err(Error::NotFound(_)) => {
                        extraction_gaps.push(format!(
                            "annual_report_amendment_without_requested_section:{}",
                            amendment.reference
                        ));
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                for section in &mut extracted {
                    section.source = "annual_report".into();
                    section.source_reference = amendment.reference.clone();
                }
                if input.current_extraction
                    && !current_annual_source_acceptable(
                        &input.stage,
                        &canonical_filters,
                        &extracted.iter().collect::<Vec<_>>(),
                    )
                {
                    extraction_gaps.push(format!(
                        "annual_report_amendment_without_requested_section:{}",
                        amendment.reference
                    ));
                    continue;
                }
                sections.extend(extracted);
            }
        }
        if needs_proxy {
            let bytes = input.proxy_html.as_ref().ok_or_else(|| {
                Error::NotFound("proxy statement text missing for pack scope".into())
            })?;
            let html = std::str::from_utf8(bytes)
                .map_err(|_| Error::Invalid("proxy statement text is not UTF-8".into()))?;
            let mut extracted = extract_source_sections_for_engine(
                &input.stage,
                &scope,
                "proxy",
                html,
                source_budget,
                input.current_extraction,
            )?;
            let proxy_id = input
                .proxy_id
                .as_deref()
                .ok_or_else(|| Error::NotFound("proxy source identifier missing".into()))?;
            if proxy_id.is_empty() || proxy_id.len() > 2_048 {
                return Err(Error::Invalid(
                    "proxy source identifier is empty or exceeds size bound".into(),
                ));
            }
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
        if input.stage != "deep" {
            pack.questions.retain(|q| scope.contains(&q.filter));
            if pack.questions.is_empty() {
                return Err(Error::Invalid(format!(
                    "stage {} scope matches no registered questions",
                    input.stage
                )));
            }
        }
        pack.scope_filters = scope.into_iter().collect();
        pack.source_refs = source_refs;
        pack.extraction_gaps = extraction_gaps;
        if input.current_extraction {
            source_acceptance::validate_pack(&pack)?;
        }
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

pub(crate) fn extract_source_sections(
    stage: &str,
    filters: &BTreeSet<u8>,
    source: &str,
    html: &str,
    max_bytes: usize,
) -> Result<Vec<EvidenceSection>> {
    if source == "proxy" && stage == "deep" && filters.len() == 1 && filters.contains(&6) {
        extract_proxy_filter6_sections(html, max_bytes)
    } else if source == "annual_report" {
        crate::research_annual::extract_annual_source_sections(stage, filters, html, max_bytes)
    } else {
        extract_html_sections(html, &section_terms(stage, filters), max_bytes)
    }
}

pub(crate) fn extract_source_sections_for_engine(
    stage: &str,
    filters: &BTreeSet<u8>,
    source: &str,
    html: &str,
    max_bytes: usize,
    current_evidence: bool,
) -> Result<Vec<EvidenceSection>> {
    if !current_evidence {
        return extract_html_sections(html, &section_terms(stage, filters), max_bytes);
    }
    let visible = without_inert_html_regions(html)?;
    extract_source_sections(stage, filters, source, &visible, max_bytes)
}

/// Preserve source byte and line coordinates while blanking explicitly hidden
/// or inert HTML regions for current evidence extraction. This is deliberately
/// limited to structural HTML signals; it does not attempt to evaluate CSS.
fn without_inert_html_regions(html: &str) -> Result<String> {
    if html.len() > 32 * 1024 * 1024 {
        return Err(Error::Limit("filing HTML exceeds 32 MiB".into()));
    }
    let bytes = html.as_bytes();
    let mut visible = Vec::with_capacity(bytes.len());
    let mut cursor = 0usize;
    let mut copied_through = 0usize;
    while cursor < bytes.len() {
        if bytes.get(cursor..cursor.saturating_add(4)) == Some(b"<!--") {
            cursor = html_comment_end(bytes, cursor).unwrap_or(bytes.len());
            continue;
        }
        if bytes.get(cursor) != Some(&b'<') {
            cursor = cursor.saturating_add(1);
            continue;
        }
        let Some(tag_end) = find_html_tag_end(bytes, cursor, 16 * 1024) else {
            return Err(Error::Limit(
                "HTML tag exceeds 16 KiB or is unterminated".into(),
            ));
        };
        let Some(tag) = html.get(cursor..=tag_end) else {
            return Err(Error::Invalid(
                "HTML tag boundary is not UTF-8 aligned".into(),
            ));
        };
        let Some(name) = html_tag_name(tag) else {
            cursor = tag_end.saturating_add(1);
            continue;
        };
        if tag.starts_with("</") {
            cursor = tag_end.saturating_add(1);
            continue;
        }
        let inert = matches!(
            name.as_str(),
            "script"
                | "style"
                | "template"
                | "noscript"
                | "iframe"
                | "textarea"
                | "title"
                | "ix:hidden"
        ) || tag_has_boolean_attribute(tag, "hidden")
            || tag_attribute_value(tag, "aria-hidden")
                .is_some_and(|value| value.eq_ignore_ascii_case("true"))
            || tag_attribute_value(tag, "style").is_some_and(inline_style_is_hidden);
        let tag_after = tag_end.saturating_add(1);
        if !inert {
            cursor = tag_after;
            continue;
        }
        let region_end = if html_tag_is_self_closing(tag) || html_void_element(&name) {
            tag_after
        } else {
            matching_element_end(bytes, tag_after, &name).unwrap_or(bytes.len())
        };
        visible.extend_from_slice(
            bytes
                .get(copied_through..cursor)
                .ok_or_else(|| Error::Invalid("hidden HTML range precedes copied source".into()))?,
        );
        for byte in bytes.get(cursor..region_end).unwrap_or_default() {
            if matches!(*byte, b'\n' | b'\r') {
                visible.push(*byte);
            }
        }
        copied_through = region_end;
        cursor = region_end;
    }
    visible.extend_from_slice(bytes.get(copied_through..).unwrap_or_default());
    String::from_utf8(visible)
        .map_err(|_| Error::Invalid("hidden HTML masking changed UTF-8 validity".into()))
}

fn raw_text_element_end(bytes: &[u8], mut cursor: usize, name: &str) -> Option<usize> {
    let needle = format!("</{name}");
    let needle_bytes = needle.as_bytes();
    while cursor < bytes.len() {
        let relative = bytes.get(cursor..)?.iter().position(|byte| *byte == b'<')?;
        cursor = cursor.checked_add(relative)?;
        let candidate_end = cursor.checked_add(needle_bytes.len())?;
        if let Some(slice) = bytes.get(cursor..candidate_end)
            && slice.eq_ignore_ascii_case(needle_bytes)
            && let Some(next_byte) = bytes.get(candidate_end)
            && (next_byte.is_ascii_whitespace() || *next_byte == b'>' || *next_byte == b'/')
            && let Some(close_rel) = bytes
                .get(candidate_end..)?
                .iter()
                .position(|byte| *byte == b'>')
        {
            return candidate_end.checked_add(close_rel)?.checked_add(1);
        }
        cursor = cursor.checked_add(1)?;
    }
    None
}

fn matching_element_end(bytes: &[u8], mut cursor: usize, name: &str) -> Option<usize> {
    if matches!(name, "script" | "style" | "textarea" | "title" | "xmp") {
        return raw_text_element_end(bytes, cursor, name);
    }
    let mut depth = 1usize;
    while cursor < bytes.len() {
        let relative = bytes.get(cursor..)?.iter().position(|byte| *byte == b'<')?;
        cursor = cursor.checked_add(relative)?;
        if bytes.get(cursor..cursor.checked_add(4)?) == Some(b"<!--") {
            cursor = html_comment_end(bytes, cursor)?;
            continue;
        }
        // Oversized tags are tolerated only while locating the end of a region
        // already classified as hidden; their attributes are never extracted.
        let end = find_html_tag_end(bytes, cursor, 32 * 1024)?;
        let raw = std::str::from_utf8(bytes.get(cursor..=end)?).ok()?;
        if html_tag_is(raw, name, true) {
            depth = depth.checked_sub(1)?;
            let after = end.checked_add(1)?;
            if depth == 0 {
                return Some(after);
            }
            cursor = after;
            continue;
        }
        if html_tag_is(raw, "script", false) {
            cursor = raw_text_element_end(bytes, end.checked_add(1)?, "script")?;
            continue;
        }
        if html_tag_is(raw, "style", false) {
            cursor = raw_text_element_end(bytes, end.checked_add(1)?, "style")?;
            continue;
        }
        if html_tag_is(raw, name, false) && !html_tag_is_self_closing(raw) {
            depth = depth.checked_add(1)?;
        }
        cursor = end.checked_add(1)?;
    }
    None
}

fn html_tag_name(tag: &str) -> Option<String> {
    let body = tag.strip_prefix('<')?;
    let body = body.strip_prefix('/').unwrap_or(body);
    let name = body
        .chars()
        .take_while(|ch| ch.is_ascii_alphanumeric() || matches!(*ch, ':' | '-'))
        .collect::<String>();
    (!name.is_empty()).then(|| name.to_ascii_lowercase())
}

fn tag_attribute_value<'a>(tag: &'a str, attribute: &str) -> Option<&'a str> {
    let bytes = tag.as_bytes();
    let mut cursor = 1usize;
    while bytes
        .get(cursor)
        .is_some_and(|byte| byte.is_ascii_alphanumeric() || matches!(*byte, b':' | b'-'))
    {
        cursor = cursor.saturating_add(1);
    }
    while cursor < bytes.len() {
        while bytes
            .get(cursor)
            .is_some_and(|byte| byte.is_ascii_whitespace())
        {
            cursor = cursor.saturating_add(1);
        }
        let start = cursor;
        while bytes
            .get(cursor)
            .is_some_and(|byte| byte.is_ascii_alphanumeric() || matches!(*byte, b':' | b'-' | b'_'))
        {
            cursor = cursor.saturating_add(1);
        }
        if start == cursor {
            cursor = cursor.saturating_add(1);
            continue;
        }
        let name = tag.get(start..cursor)?;
        while bytes
            .get(cursor)
            .is_some_and(|byte| byte.is_ascii_whitespace())
        {
            cursor = cursor.saturating_add(1);
        }
        if bytes.get(cursor) != Some(&b'=') {
            continue;
        }
        cursor = cursor.saturating_add(1);
        while bytes
            .get(cursor)
            .is_some_and(|byte| byte.is_ascii_whitespace())
        {
            cursor = cursor.saturating_add(1);
        }
        let (value_start, value_end) =
            if let Some(quote @ (b'\'' | b'"')) = bytes.get(cursor).copied() {
                cursor = cursor.saturating_add(1);
                let value_start = cursor;
                while bytes.get(cursor).is_some_and(|byte| *byte != quote) {
                    cursor = cursor.saturating_add(1);
                }
                let value_end = cursor;
                cursor = cursor.saturating_add(1);
                (value_start, value_end)
            } else {
                let value_start = cursor;
                while bytes
                    .get(cursor)
                    .is_some_and(|byte| !byte.is_ascii_whitespace() && *byte != b'>')
                {
                    cursor = cursor.saturating_add(1);
                }
                (value_start, cursor)
            };
        if name.eq_ignore_ascii_case(attribute) {
            return tag.get(value_start..value_end);
        }
    }
    None
}

fn tag_has_boolean_attribute(tag: &str, attribute: &str) -> bool {
    let bytes = tag.as_bytes();
    let mut cursor = 1usize;
    while bytes
        .get(cursor)
        .is_some_and(|byte| byte.is_ascii_alphanumeric() || matches!(*byte, b':' | b'-'))
    {
        cursor = cursor.saturating_add(1);
    }
    while cursor < bytes.len() {
        while bytes
            .get(cursor)
            .is_some_and(|byte| byte.is_ascii_whitespace())
        {
            cursor = cursor.saturating_add(1);
        }
        let start = cursor;
        while bytes
            .get(cursor)
            .is_some_and(|byte| byte.is_ascii_alphanumeric() || matches!(*byte, b':' | b'-' | b'_'))
        {
            cursor = cursor.saturating_add(1);
        }
        if start == cursor {
            cursor = cursor.saturating_add(1);
            continue;
        }
        let name = tag.get(start..cursor).unwrap_or_default();
        while bytes
            .get(cursor)
            .is_some_and(|byte| byte.is_ascii_whitespace())
        {
            cursor = cursor.saturating_add(1);
        }
        if name.eq_ignore_ascii_case(attribute) && bytes.get(cursor) != Some(&b'=') {
            return true;
        }
        if bytes.get(cursor) == Some(&b'=') {
            cursor = cursor.saturating_add(1);
            while bytes
                .get(cursor)
                .is_some_and(|byte| byte.is_ascii_whitespace())
            {
                cursor = cursor.saturating_add(1);
            }
            if let Some(quote @ (b'\'' | b'"')) = bytes.get(cursor).copied() {
                cursor = cursor.saturating_add(1);
                while bytes.get(cursor).is_some_and(|byte| *byte != quote) {
                    cursor = cursor.saturating_add(1);
                }
                cursor = cursor.saturating_add(1);
            } else {
                while bytes
                    .get(cursor)
                    .is_some_and(|byte| !byte.is_ascii_whitespace() && *byte != b'>')
                {
                    cursor = cursor.saturating_add(1);
                }
            }
        }
    }
    false
}

fn inline_style_is_hidden(style: &str) -> bool {
    style.split(';').any(|declaration| {
        let Some((name, value)) = declaration.split_once(':') else {
            return false;
        };
        let name = name.trim();
        let value = value.trim();
        (name.eq_ignore_ascii_case("display") && value.eq_ignore_ascii_case("none"))
            || (name.eq_ignore_ascii_case("visibility") && value.eq_ignore_ascii_case("hidden"))
    })
}

fn html_void_element(name: &str) -> bool {
    matches!(
        name,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

pub(crate) fn source_excerpt_budget(
    max_bytes: usize,
    needs_annual: bool,
    needs_proxy: bool,
    needs_web: bool,
    amendment_sources: usize,
) -> Result<usize> {
    if max_bytes == 0 || max_bytes > MAX_EXCERPT_BYTES {
        return Err(Error::Limit("excerpt cap outside configured bound".into()));
    }
    let count = usize::from(needs_annual)
        .saturating_add(usize::from(needs_proxy))
        .saturating_add(usize::from(needs_web))
        .saturating_add(if needs_annual { amendment_sources } else { 0 });
    if count == 0 {
        return Ok(max_bytes);
    }
    let budget = max_bytes
        .checked_div(count)
        .ok_or_else(|| Error::Invalid("no source excerpt budget".into()))?;
    if budget == 0 {
        return Err(Error::Limit(
            "source excerpt allocation below one byte".into(),
        ));
    }
    Ok(budget)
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
    #[serde(default)]
    pub certainty_tier: Option<CertaintyTier>,
    #[serde(default)]
    pub owner_notes: BTreeMap<String, String>,
    #[serde(default)]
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
    verify_answers_with_semantics(pack, registry, input, false)
}

/// Historical validator used only for archived 0.2.0–0.2.2 replay.
pub fn verify_answers_legacy(
    pack: &EvidencePack,
    registry: &QuestionRegistry,
    input: AnswerFile,
) -> Result<Verification> {
    verify_answers_with_semantics(pack, registry, input, true)
}

fn verify_answers_with_semantics(
    pack: &EvidencePack,
    registry: &QuestionRegistry,
    input: AnswerFile,
    legacy: bool,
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
    if !legacy
        && (input.prompt_version.trim().is_empty()
            || input.model_name.trim().is_empty()
            || input.answered_at.trim().is_empty())
    {
        return Err(Error::Invalid(
            "answer prompt version, model name, and answered-at value must be nonempty".into(),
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
    let annual_amendment_refs: Vec<&str> = pack
        .source_refs
        .iter()
        .filter(|source| source.kind == "annual_report_amendment")
        .map(|source| source.reference.as_str())
        .collect();
    let annual_amendment_chronology_ambiguous = pack
        .extraction_gaps
        .iter()
        .any(|gap| gap.starts_with("annual_report_amendment_chronology_ambiguous:"));
    let latest_applicable_amendment = annual_amendment_refs
        .iter()
        .rev()
        .find(|reference| {
            !pack.extraction_gaps.iter().any(|gap| {
                gap.strip_prefix("annual_report_amendment_without_requested_section:")
                    .is_some_and(|missing| missing == **reference)
            })
        })
        .copied();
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
        if !legacy && a.answer.chars().count() > 1_000 {
            return Err(Error::Limit(format!(
                "answer {} exceeds 1000 characters",
                a.question_id
            )));
        }
        if !legacy && a.answer.split_whitespace().count() > MAX_ANSWER_WORDS {
            return Err(Error::Limit(format!(
                "answer {} exceeds 60 words after owner evidence substitution",
                a.question_id
            )));
        }
        let source_matches = match question.source.as_str() {
            "computed" => {
                if legacy {
                    a.location.starts_with("computed:")
                        && !a.location.starts_with("computed:owner:")
                } else if let Some(keys) = computed_fact_keys(&question.id) {
                    keys.iter()
                        .any(|key| a.location == format!("computed:{key}"))
                } else {
                    a.location.starts_with("computed:")
                        && !a.location.starts_with("computed:owner:")
                }
            }
            "owner" => a.location == format!("computed:owner:{}", question.id),
            source => section_source(pack, &a.location) == Some(source),
        };
        let quote_is_empty = a.quote.is_empty() && a.location.is_empty();
        if !quote_is_empty
            && (!quote_location_valid_with_semantics(pack, &a.quote, &a.location, legacy)
                || !source_matches)
            || (a.assessment != Assessment::Unknown
                && !quote_location_valid_with_semantics(pack, &a.quote, &a.location, legacy))
        {
            a.assessment = Assessment::Unknown;
            a.quote.clear();
            a.location.clear();
            issues.push(format!(
                "{}: quote not verified; assessment downgraded",
                a.question_id
            ));
        }
        if question.source == "annual_report"
            && a.assessment != Assessment::Unknown
            && (annual_amendment_chronology_ambiguous
                || (latest_applicable_amendment.is_some()
                    && section_reference(pack, &a.location) != latest_applicable_amendment))
        {
            a.assessment = Assessment::Unknown;
            a.quote.clear();
            a.location.clear();
            issues.push(format!(
                "{}: latest annual amendment evidence is unavailable or uncited; assessment downgraded",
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
        if f.verdict == Verdict::Pass
            && latest_applicable_amendment.is_some()
            && pack.questions.iter().any(|question| {
                question.filter == f.filter
                    && question.source == "annual_report"
                    && assessments.get(&question.id) == Some(&Assessment::Unknown)
            })
        {
            f.verdict = Verdict::Unknown;
            issues.push(format!(
                "filter {} annual amendment support unresolved; verdict downgraded",
                f.filter
            ));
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

#[cfg(test)]
fn quote_location_valid(pack: &EvidencePack, quote: &str, location: &str) -> bool {
    quote_location_valid_with_semantics(pack, quote, location, false)
}

/// Exact Rust-computed evidence allowed to support each computed framework
/// question. This prevents an arbitrary fact (for example a ticker symbol)
/// from being cited as an answer to a valuation calculation.
fn computed_fact_keys(question_id: &str) -> Option<&'static [&'static str]> {
    match question_id {
        "framework_line_081" => Some(&["normalized_operating_income"]),
        "framework_line_082" => Some(&["ncav_per_share"]),
        "framework_line_083" => Some(&[
            "normalized_operating_income",
            "net_debt_to_operating_income_before_depreciation",
            "no_growth",
            "valuation_lenses",
        ]),
        "framework_line_087" => Some(&["price", "valuation_lenses"]),
        "framework_line_088" | "framework_line_089" => Some(&["valuation_lenses"]),
        "framework_line_093" => Some(&["anchors", "ig_yield"]),
        "framework_line_094" => Some(&["anchors"]),
        _ => None,
    }
}

fn quote_location_valid_with_semantics(
    pack: &EvidencePack,
    quote: &str,
    location: &str,
    legacy: bool,
) -> bool {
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
        if legacy {
            let Some(offset) = s.text.find(quote) else {
                return false;
            };
            s.start_line
                .saturating_add(s.text.bytes().take(offset).filter(|b| *b == b'\n').count())
                == line_number
        } else {
            let Some(relative_line) = line_number.checked_sub(s.start_line) else {
                return false;
            };
            let offset = s
                .text
                .split_inclusive('\n')
                .take(relative_line)
                .map(str::len)
                .sum::<usize>();
            s.text.get(offset..).is_some_and(|tail| {
                tail.find(quote)
                    .and_then(|quote_offset| tail.get(..quote_offset))
                    .is_some_and(|before_quote| !before_quote.contains('\n'))
            })
        }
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
fn section_reference<'a>(pack: &'a EvidencePack, location: &str) -> Option<&'a str> {
    let rest = location.strip_prefix("section:")?;
    let (number, _) = rest.split_once(':')?;
    let index = number.parse::<usize>().ok()?;
    pack.sections
        .get(index)
        .map(|section| section.source_reference.as_str())
}
fn parse_section_location(location: &str) -> Option<(usize, usize)> {
    let rest = location.strip_prefix("section:")?;
    let (section, line) = rest.split_once(':')?;
    Some((section.parse().ok()?, line.parse().ok()?))
}

#[cfg(test)]
mod quote_location_tests {
    use super::{EvidencePack, EvidenceSection, extract_business_body, quote_location_valid};
    use std::collections::BTreeMap;

    #[test]
    fn repeated_quote_can_be_bound_to_later_matching_line() {
        let pack = EvidencePack {
            schema_version: 1,
            registry_version: "r1".into(),
            registry_hash: "0".repeat(64),
            stage: "deep".into(),
            subject_id: "i1".into(),
            filing_id: "f1".into(),
            filing_hash: "0".repeat(64),
            source_refs: Vec::new(),
            owner_inputs: BTreeMap::new(),
            scope_filters: vec![1],
            sections: vec![EvidenceSection {
                title: "Section".into(),
                start_line: 20,
                end_line: 22,
                source: "annual_report".into(),
                source_reference: "f1".into(),
                text: "Repeated text.\nOther line.\nRepeated text.".into(),
            }],
            computed_facts: BTreeMap::new(),
            raised_flags: Vec::new(),
            extraction_gaps: Vec::new(),
            questions: Vec::new(),
            hash: String::new(),
        };
        assert!(quote_location_valid(
            &pack,
            "Repeated text.",
            "section:0:22"
        ));
        assert!(!quote_location_valid(
            &pack,
            "Repeated text.",
            "section:0:21"
        ));
    }

    #[test]
    fn raw_business_body_quotes_keep_physical_lines_through_truncation() {
        let minified = format!(
            "{}<h2>Item 1. Business</h2><p>Our company sells essential products to customers. Quote target is on this single physical line, followed by additional operating context that exceeds the excerpt cap.</p><h2>Item 1A. Risk Factors</h2>",
            "\n".repeat(8)
        );
        let section = extract_business_body(&minified, 120).unwrap();
        assert_eq!(section.start_line, 9);
        assert_eq!(section.end_line, 9);
        assert!(section.text.contains("Quote target"));
        let pack = evidence_pack_with_section(section);
        assert!(quote_location_valid(&pack, "Quote target", "section:0:9"));
        assert!(!quote_location_valid(&pack, "Quote target", "section:0:10"));

        let multiline = concat!(
            "<h2>Item 1. Business</h2>\n",
            "<p>Introductory issuer description.</p>\n",
            "<p>Multiline quote target is on line three.</p>\n",
            "<p>Additional operating context follows beyond the excerpt budget with enough prose to force truncation.</p>\n",
            "<h2>Item 1A. Risk Factors</h2>"
        );
        let section = extract_business_body(multiline, 90).unwrap();
        assert_eq!(section.start_line, 1);
        assert_eq!(section.end_line, 3);
        assert!(section.text.contains("Multiline quote target"));
        let pack = evidence_pack_with_section(section);
        assert!(quote_location_valid(
            &pack,
            "Multiline quote target",
            "section:0:3"
        ));
        assert!(!quote_location_valid(
            &pack,
            "Multiline quote target",
            "section:0:4"
        ));
    }

    fn evidence_pack_with_section(section: EvidenceSection) -> EvidencePack {
        EvidencePack {
            schema_version: 1,
            registry_version: "r1".into(),
            registry_hash: "0".repeat(64),
            stage: "light".into(),
            subject_id: "i1".into(),
            filing_id: "f1".into(),
            filing_hash: "0".repeat(64),
            source_refs: Vec::new(),
            owner_inputs: BTreeMap::new(),
            scope_filters: vec![1],
            sections: vec![section],
            computed_facts: BTreeMap::new(),
            raised_flags: Vec::new(),
            extraction_gaps: Vec::new(),
            questions: Vec::new(),
            hash: String::new(),
        }
    }
}

#[cfg(test)]
mod answer_wire_tests {
    use super::{AnswerFile, CertaintyTier};

    fn answer(tier: &str) -> String {
        format!(
            r#"{{"schema_version":1,"pack_hash":"{}","registry_version":"r1","prompt_version":"p1","model_name":"m1","answered_at":"2026-12-04","answers":[],"filters":[],"certainty_tier":{tier}}}"#,
            "0".repeat(64)
        )
    }

    #[test]
    fn lower_case_tiers_and_null_match_wire_format() {
        let parsed: AnswerFile = serde_json::from_str(&answer("\"a\"")).unwrap();
        assert_eq!(parsed.certainty_tier, Some(CertaintyTier::A));
        let parsed: AnswerFile = serde_json::from_str(&answer("null")).unwrap();
        assert_eq!(parsed.certainty_tier, None);
        // The field is optional in the published schema too.
        let omitted = answer("null").replace(",\"certainty_tier\":null", "");
        assert!(serde_json::from_str::<AnswerFile>(&omitted).is_ok());
    }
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

#[cfg(test)]
mod business_body_tests {
    use super::extract_business_body;

    const OPERATING_DESCRIPTION: &str = "We design and manufacture products for customers in several markets. We operate facilities across the country and provide services through our business segments. Our products serve industrial and commercial customers. We develop systems, deliver support, and sell equipment through a network of distributors. Our operations include research, production, and maintenance activities that are performed by employees in multiple regions. We continue to invest in the products and services that support our customers.";

    #[test]
    fn returns_actual_business_body_and_excludes_linked_toc_and_item_1a() {
        let html = format!(
            "<table><tr><td><a href=\"#item1\">Item 1. Business</a></td></tr><tr><td><a href=\"#item1a\">Item 1A. Risk Factors</a></td></tr></table>\n<h2 id=\"item1\">Items 1 and 2. Business and Properties</h2>\n<p>{OPERATING_DESCRIPTION}</p>\n<h2 id=\"item1a\">Item 1A. Risk Factors</h2>\n<p>Excluded risk discussion follows.</p>"
        );
        let body = extract_business_body(&html, 4_000).unwrap();
        assert!(body.title.to_ascii_lowercase().contains("business"));
        assert!(body.text.contains("manufacture products"));
        assert_eq!(body.start_line, 2);
        assert_eq!(body.end_line, 3);
        assert!(!body.text.contains("Excluded risk discussion"));
        assert!(!body.text.contains("href"));
    }

    #[test]
    fn handles_headings_joined_across_inline_markup() {
        let html = format!(
            "<p><strong>Item 1.</strong><span> Business</span></p><p>We manu<span>facture</span> products for customers and operate facilities across the country. {OPERATING_DESCRIPTION}</p><p><strong>Item 1A.</strong><span> Risk Factors</span></p>"
        );
        let body = extract_business_body(&html, 4_000).unwrap();
        assert!(body.text.contains("customers"));
        assert!(body.text.contains("manufacture products"));
    }

    #[test]
    fn does_not_apply_a_minimum_word_count() {
        let html = "<h2>Item 1. Business</h2><p>We design products for customers and operate facilities across three regions.</p><h2>Item 1A. Risk Factors</h2>";
        let body = extract_business_body(html, 1_000);
        assert!(body.is_ok());
    }

    #[test]
    fn truncation_keeps_physical_bounds_for_one_line_filings() {
        let html = format!(
            "<h2>Item 1. Business</h2><p>{OPERATING_DESCRIPTION}</p><p>{OPERATING_DESCRIPTION}</p><h2>Item 1A. Risk Factors</h2>"
        );
        let body = extract_business_body(&html, 180).unwrap();
        assert!(body.text.len() <= 180);
        assert_eq!(body.start_line, 1);
        assert_eq!(body.end_line, 1);
    }

    #[test]
    fn rejects_empty_heading_and_cross_reference_only() {
        let empty = "<h2>Item 1. Business</h2><h2>Item 1A. Risk Factors</h2>";
        assert!(extract_business_body(empty, 4_000).is_err());
        let cross_reference = format!(
            "<p>See Item 1. Business for a description of the issuer.</p><h2>Item 1A. Risk Factors</h2>{OPERATING_DESCRIPTION}"
        );
        assert!(extract_business_body(&cross_reference, 4_000).is_err());
    }

    #[test]
    fn safely_bounds_safe_harbor_and_definition_candidates_for_shared_gate() {
        let safe_harbor = "<h2>Item 1. Business</h2><p>Forward-looking statements are subject to risks and uncertainties. Readers should review the filing's cautionary language and other disclosure for a discussion of assumptions and factors that could cause future results to differ from expectations.</p><h2>Item 1A. Risk Factors</h2>";
        let safe_harbor_body = extract_business_body(safe_harbor, 4_000).unwrap();
        assert!(safe_harbor_body.text.contains("Forward-looking statements"));
        let definitions = "<h2>Item 1. Business</h2><p>Definitions: the terms used in this report describe the issuer's subsidiaries and the meanings of their legal names. These definitions explain abbreviations and cross references throughout the filing. They do not describe products, customers, facilities, sales, or operations.</p><h2>Item 1A. Risk Factors</h2>";
        let definitions_body = extract_business_body(definitions, 4_000).unwrap();
        assert!(definitions_body.text.contains("Definitions"));
    }

    #[test]
    fn keeps_aptv_like_reorganization_candidate_for_shared_rejection() {
        let aptv_like = "<h2>Item 1. Business</h2><p>In December, the former parent completed a reorganization transaction. A newly listed parent was established and shares were exchanged on a one-for-one basis. The former parent became a wholly owned subsidiary, and its shareholders became shareholders of the new parent. The section describes the transaction structure and the resulting corporate ownership relationships, but does not describe issuer operations, products, services, customers, or facilities.</p><h2>Item 1A. Risk Factors</h2>";
        let candidate = extract_business_body(aptv_like, 4_000).unwrap();
        assert!(candidate.text.contains("reorganization transaction"));
    }
}
