//! Narrow structural recovery for SEC annual-report headings that the
//! ordinary text pass cannot see. The original HTML remains the source of the
//! excerpt; this module only marks a validated heading boundary before using
//! the standard bounded extractor.

use std::collections::BTreeSet;

use crate::{
    error::{Error, Result},
    research::{
        EvidenceSection, MAX_EXCERPT_BYTES, current_annual_source_acceptable,
        extract_html_sections, section_terms,
    },
};

const MAX_HTML_BYTES: usize = 32 * 1024 * 1024;
const MAX_TAG_BYTES: usize = 16 * 1024;
const MAX_DEPTH: usize = 128;
const MAX_RECOVERED_HEADINGS: usize = 64;
const MAX_TITLE_BYTES: usize = 160;
const MAX_SIBLING_SCAN_BYTES: usize = 32 * 1024;

#[derive(Clone, Debug)]
struct OpenTag {
    name: String,
    bold: bool,
    anchor: bool,
    table: bool,
    hidden: bool,
    start: usize,
    content_start: usize,
}

#[derive(Clone, Debug)]
struct Tag {
    name: String,
    closing: bool,
    self_closing: bool,
    end: usize,
    bold: bool,
    hidden: bool,
}

#[derive(Clone, Debug)]
struct Candidate {
    start: usize,
    end: usize,
    section_end: usize,
    title: String,
}

#[derive(Clone, Copy, Debug)]
struct Ancestors {
    nested_anchor: bool,
    nested_table: bool,
    hidden: bool,
}

/// Extract the requested annual-report sections, adding tightly bounded
/// heading markers for visible, standalone SEC filing headings whose markup is
/// known not to use an `h1`-`h4` element. Existing normal extraction remains
/// byte-for-byte unchanged when it already supplies the relevant headings.
pub(crate) fn extract_annual_source_sections(
    stage: &str,
    filters: &BTreeSet<u8>,
    html: &str,
    max_bytes: usize,
) -> Result<Vec<EvidenceSection>> {
    if html.len() > MAX_HTML_BYTES || max_bytes == 0 || max_bytes > MAX_EXCERPT_BYTES {
        return Err(Error::Limit(
            "annual HTML or excerpt exceeds configured bound".into(),
        ));
    }
    let terms = section_terms(stage, filters);
    let ordinary = extract_html_sections(html, &terms, max_bytes);
    if let Err(error) = &ordinary
        && !matches!(error, Error::NotFound(_))
    {
        return ordinary;
    }
    let ordinary_sections = ordinary.as_ref().ok();
    let filter_values: Vec<u8> = filters.iter().copied().collect();
    let acceptance_required =
        stage == "light" || (stage == "deep" && (filter_values == [5] || filter_values == [1, 2]));
    let ordinary_acceptable = ordinary_sections.is_some_and(|sections| {
        let references: Vec<&EvidenceSection> = sections.iter().collect();
        current_annual_source_acceptable(stage, &filter_values, &references)
    });
    if ordinary_sections.is_some() && (!acceptance_required || ordinary_acceptable) {
        return ordinary;
    }
    if stage == "light" && !ordinary_acceptable {
        match crate::research::extract_business_body(html, max_bytes) {
            Ok(mut section) => {
                if crate::research::light_business_description_candidate(&section)
                    && crate::research::group_sections_acceptable(
                        stage,
                        &filter_values,
                        &[&section],
                    )
                {
                    section.source = "annual_report".into();
                    return Ok(vec![section]);
                }
            }
            Err(Error::NotFound(_)) => {}
            Err(error) => return Err(error),
        }
    }

    let candidates = recoverable_headings(html, &terms, stage == "light")?;
    if candidates.is_empty() {
        return ordinary;
    }
    let mut non_overlapping = Vec::new();
    let mut next_start = 0usize;
    for candidate in candidates {
        if candidate.start < next_start {
            continue;
        }
        next_start = candidate.end;
        non_overlapping.push(candidate);
    }
    let mut recovered = Vec::new();
    let mut recovered_bytes = 0usize;
    for candidate in &non_overlapping {
        let remaining = max_bytes.saturating_sub(recovered_bytes);
        if remaining == 0 {
            break;
        }
        let end = candidate.section_end;
        let Some(suffix) = html.get(candidate.end..end) else {
            continue;
        };
        let escaped_title = escape_html(&candidate.title);
        let mut candidate_html =
            String::with_capacity(suffix.len().saturating_add(escaped_title.len()));
        candidate_html.push_str("<h2>");
        candidate_html.push_str(&escaped_title);
        candidate_html.push_str("</h2>");
        candidate_html.push_str(suffix);
        if let Ok(sections) = extract_html_sections(&candidate_html, &terms, remaining)
            && let Some(section) = sections.into_iter().find(|section| {
                section.title.eq_ignore_ascii_case(&candidate.title)
                    && is_recovered_title(&section.title, stage == "light")
            })
            && !recovered.iter().any(|prior: &EvidenceSection| {
                prior.title.eq_ignore_ascii_case(&section.title) && prior.text == section.text
            })
        {
            let source_line_start = source_line(html, candidate.start);
            let mut section = section;
            section.start_line = source_line_start;
            section.end_line = source_line(html, candidate.section_end).max(source_line_start);
            recovered_bytes = recovered_bytes.saturating_add(section.text.len());
            recovered.push(section);
        }
    }
    if acceptance_required {
        let references: Vec<&EvidenceSection> = recovered.iter().collect();
        if !current_annual_source_acceptable(stage, &filter_values, &references) {
            return ordinary;
        }
    }
    match ordinary {
        Ok(mut existing) => {
            if acceptance_required && !ordinary_acceptable {
                existing.clear();
            }
            let mut total = existing
                .iter()
                .map(|section| section.text.len())
                .fold(0usize, usize::saturating_add);
            for section in recovered {
                if !is_recovered_title(&section.title, stage == "light")
                    || existing.iter().any(|prior| {
                        prior.title.eq_ignore_ascii_case(&section.title)
                            && prior.text == section.text
                    })
                {
                    continue;
                }
                let remaining = max_bytes.saturating_sub(total);
                if remaining == 0 {
                    break;
                }
                let mut section = section;
                if section.text.len() > remaining {
                    truncate_section(&mut section, remaining);
                }
                if section.text.trim().is_empty() {
                    continue;
                }
                total = total.saturating_add(section.text.len());
                existing.push(section);
            }
            Ok(existing)
        }
        Err(original_error) => {
            if recovered.is_empty() {
                Err(original_error)
            } else {
                Ok(recovered)
            }
        }
    }
}

fn truncate_section(section: &mut EvidenceSection, max_bytes: usize) {
    let mut end = max_bytes.min(section.text.len());
    while end > 0 && !section.text.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    if let Some(last_line) = section.text.get(..end).and_then(|text| text.rfind('\n')) {
        end = last_line;
    }
    section.text.truncate(end);
    let lines = section.text.lines().count();
    section.end_line = section.start_line.saturating_add(lines.saturating_sub(1));
}

fn recoverable_headings(html: &str, terms: &[&str], business_mode: bool) -> Result<Vec<Candidate>> {
    let bytes = html.as_bytes();
    let mut cursor = 0usize;
    let mut stack: Vec<OpenTag> = Vec::new();
    let mut candidates = Vec::new();
    let mut comment = false;
    let mut raw_text: Option<String> = None;
    while cursor < bytes.len() {
        if comment {
            let Some(relative_end) = bytes
                .get(cursor..)
                .and_then(|tail| tail.windows(3).position(|window| window == b"-->"))
            else {
                return Ok(Vec::new());
            };
            cursor = cursor
                .checked_add(relative_end)
                .and_then(|n| n.checked_add(3))
                .ok_or_else(|| Error::Invalid("HTML comment cursor overflow".into()))?;
            comment = false;
            continue;
        }
        if let Some(raw_name) = &raw_text {
            let Some(close_start) = find_exact_close(bytes, cursor, raw_name.as_bytes()) else {
                return Ok(Vec::new());
            };
            let Some(tag) = parse_tag(bytes, close_start)? else {
                return Ok(Vec::new());
            };
            cursor = tag.end;
            raw_text = None;
            continue;
        }
        if bytes.get(cursor..cursor.saturating_add(4)) == Some(b"<!--") {
            cursor = cursor
                .checked_add(4)
                .ok_or_else(|| Error::Invalid("HTML comment cursor overflow".into()))?;
            comment = true;
            continue;
        }
        if bytes.get(cursor).copied() != Some(b'<') {
            cursor = cursor.saturating_add(1);
            continue;
        }
        let Some(tag) = parse_tag(bytes, cursor)? else {
            return Ok(Vec::new());
        };
        if tag.closing {
            let Some(last) = stack.last() else {
                cursor = tag.end;
                continue;
            };
            if last.name == tag.name {
                let node = stack
                    .pop()
                    .ok_or_else(|| Error::Invalid("annual structural tag stack changed".into()))?;
                let inner_end = cursor;
                if matches!(node.name.as_str(), "div" | "span" | "p" | "tr")
                    && let Some(title) = is_heading_candidate(
                        html,
                        &node,
                        inner_end,
                        terms,
                        business_mode,
                        Ancestors {
                            nested_anchor: stack.iter().any(|item| item.anchor),
                            nested_table: stack.iter().any(|item| item.table),
                            hidden: node.hidden || stack.iter().any(|item| item.hidden),
                        },
                    )
                    && let Some(section_end) = has_adjacent_body(
                        html,
                        tag.end,
                        &node.name,
                        stack.last().map(|parent| parent.name.as_str()),
                    )?
                {
                    if candidates.len() >= MAX_RECOVERED_HEADINGS {
                        break;
                    }
                    candidates.push(Candidate {
                        start: node.content_start,
                        end: inner_end,
                        section_end,
                        title,
                    });
                }
            } else if let Some(pos) = stack.iter().rposition(|item| item.name == tag.name) {
                stack.truncate(pos);
            }
            cursor = tag.end;
            continue;
        }
        if matches!(
            tag.name.as_str(),
            "script" | "style" | "textarea" | "template" | "iframe" | "noscript" | "title"
        ) {
            raw_text = Some(tag.name);
            cursor = tag.end;
            continue;
        }
        if !tag.self_closing && !is_void_tag(&tag.name) {
            if stack.len() >= MAX_DEPTH {
                return Ok(Vec::new());
            }
            let parent_bold = stack.last().is_some_and(|item| item.bold);
            stack.push(OpenTag {
                name: tag.name.clone(),
                bold: tag.bold || parent_bold || matches!(tag.name.as_str(), "b" | "strong"),
                anchor: tag.name == "a" || stack.iter().any(|item| item.anchor),
                table: tag.name == "table" || stack.iter().any(|item| item.table),
                hidden: tag.hidden || stack.iter().any(|item| item.hidden),
                start: cursor,
                content_start: tag.end,
            });
        }
        cursor = tag.end;
    }
    candidates.sort_by_key(|candidate| candidate.start);
    candidates.dedup_by(|a, b| a.start == b.start && a.end == b.end && a.title == b.title);
    Ok(candidates)
}

fn is_heading_candidate(
    html: &str,
    node: &OpenTag,
    inner_end: usize,
    terms: &[&str],
    business_mode: bool,
    ancestors: Ancestors,
) -> Option<String> {
    let inner = html.get(node.start..inner_end)?;
    if inner.len() > 8 * 1024 || ancestors.nested_anchor {
        return None;
    }
    let row_heading = node.name == "tr";
    if ancestors.nested_table && !row_heading {
        return None;
    }
    if row_heading && !row_contains_item_1a_risk_title(inner) {
        return None;
    }
    let lower_inner = inner.to_ascii_lowercase();
    if [
        "<script",
        "<style",
        "<template",
        "<textarea",
        "<iframe",
        "<noscript",
        "<!--",
    ]
    .iter()
    .any(|marker| lower_inner.contains(marker))
    {
        return None;
    }
    if !row_heading && !node.bold && !contains_bold_markup(inner) {
        return None;
    }
    if has_forbidden_heading_child(inner, row_heading) {
        return None;
    }
    let title = plain_html_text(inner);
    if title.is_empty() || title.len() > MAX_TITLE_BYTES || title.split_whitespace().count() > 20 {
        return None;
    }
    let lower = title.to_ascii_lowercase();
    if !terms.iter().any(|term| lower.contains(term)) {
        return None;
    }
    (!ancestors.hidden && is_recovered_title(&title, business_mode)).then_some(title)
}

fn is_recovered_title(title: &str, business_mode: bool) -> bool {
    let lower = title.to_ascii_lowercase();
    if [
        "we ",
        "our ",
        "the company ",
        "the following ",
        "management as ",
        "net sales",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix))
    {
        return false;
    }
    if business_mode {
        [
            "business",
            "product",
            "service",
            "customer",
            "market",
            "overview",
            "operations",
        ]
        .iter()
        .any(|term| lower.contains(term))
            && ![
                "acquisition",
                "divestiture",
                "audit",
                "glossary",
                "definition",
            ]
            .iter()
            .any(|term| lower.contains(term))
    } else {
        true
    }
}

fn row_contains_item_1a_risk_title(inner: &str) -> bool {
    let lower = inner.to_ascii_lowercase();
    let text = plain_html_text(inner).to_ascii_lowercase();
    if !text.contains("item 1a") || !text.contains("risk factors") {
        return false;
    }
    let anchors = tag_attribute_values(inner, "href");
    anchors.iter().all(|href| href == "#")
        && !lower.contains("item1a")
        && !lower.contains("page")
        && inner.matches("<td").count() >= 2
}

fn contains_bold_markup(inner: &str) -> bool {
    let lower = inner.to_ascii_lowercase();
    lower.contains("<b>")
        || lower.contains("<b ")
        || lower.contains("<strong>")
        || lower.contains("font-weight:bold")
        || lower.contains("font-weight: bold")
        || lower.contains("font-weight:700")
        || lower.contains("font-weight: 700")
        || lower.contains("font-size:20pt")
}

fn has_forbidden_heading_child(inner: &str, row_heading: bool) -> bool {
    let content_start = inner
        .as_bytes()
        .iter()
        .take(MAX_TAG_BYTES)
        .position(|byte| *byte == b'>')
        .map_or(0, |index| index.saturating_add(1));
    let lower = inner
        .get(content_start..)
        .unwrap_or_default()
        .to_ascii_lowercase();
    if row_heading {
        ["<table", "<a href=\"#item", "<a href='#item", "<p", "<div"]
            .iter()
            .any(|tag| lower.contains(tag))
    } else {
        ["<p", "<div", "<table", "<tr", "<td", "<a"]
            .iter()
            .any(|tag| lower.contains(tag))
    }
}

fn has_adjacent_body(
    html: &str,
    mut cursor: usize,
    heading_tag: &str,
    parent_tag: Option<&str>,
) -> Result<Option<usize>> {
    let end_bound = cursor
        .saturating_add(MAX_SIBLING_SCAN_BYTES)
        .min(html.len());
    let bytes = html.as_bytes();
    let mut empty_spacers = 0usize;
    let mut last_body_end: Option<usize> = None;
    while cursor < end_bound {
        while bytes
            .get(cursor)
            .is_some_and(|byte| byte.is_ascii_whitespace())
        {
            cursor = cursor.saturating_add(1);
        }
        if cursor >= end_bound {
            break;
        }
        if bytes.get(cursor..cursor.saturating_add(4)) == Some(b"<!--") {
            let Some(relative_end) = bytes
                .get(cursor..)
                .and_then(|tail| tail.windows(3).position(|window| window == b"-->"))
            else {
                break;
            };
            cursor = cursor
                .checked_add(relative_end)
                .and_then(|n| n.checked_add(3))
                .ok_or_else(|| Error::Invalid("body sibling cursor overflow".into()))?;
            continue;
        }
        if bytes.get(cursor).copied() != Some(b'<') {
            break;
        }
        let Some(tag) = parse_tag(bytes, cursor)? else {
            break;
        };
        if tag.closing {
            if tag.name == heading_tag
                || parent_tag.is_some_and(|parent| parent == tag.name && parent != "table")
            {
                break;
            }
            cursor = tag.end;
            continue;
        }
        if tag.name == "br" || (tag.self_closing && matches!(tag.name.as_str(), "p" | "div")) {
            if empty_spacers < 3 {
                cursor = tag.end;
                empty_spacers = empty_spacers.saturating_add(1);
                continue;
            }
            break;
        }
        if tag.name == "section" && last_body_end.is_some() {
            break;
        }
        if !matches!(
            tag.name.as_str(),
            "p" | "div" | "span" | "section" | "ul" | "ol"
        ) || tag.self_closing
            || tag.hidden
        {
            break;
        }
        let remaining = end_bound.saturating_sub(tag.end);
        let Some(close_start) = matching_close(bytes, tag.end, &tag.name, remaining) else {
            break;
        };
        if contains_hidden_descendant(bytes, tag.end, close_start)? {
            break;
        }
        let body = html.get(tag.end..close_start).unwrap_or_default();
        let lower_body = body.to_ascii_lowercase();
        if lower_body.contains("display:none") || lower_body.contains("display: none") {
            break;
        }
        let text = plain_html_text(body);
        if text.is_empty() {
            if matches!(tag.name.as_str(), "p" | "div") && empty_spacers < 3 {
                let Some(close) = parse_tag(bytes, close_start)? else {
                    break;
                };
                cursor = close.end;
                empty_spacers = empty_spacers.saturating_add(1);
                continue;
            }
            break;
        }
        if is_navigation_or_reference(&text) {
            break;
        }
        if last_body_end.is_some()
            && matches!(tag.name.as_str(), "div" | "p" | "span")
            && (tag.bold || contains_bold_markup(body))
            && text.len() <= MAX_TITLE_BYTES
            && text.split_whitespace().count() <= 15
            && !text.ends_with('.')
            && !has_forbidden_heading_child(
                html.get(cursor..close_start).unwrap_or_default(),
                false,
            )
        {
            break;
        }
        let Some(close) = parse_tag(bytes, close_start)? else {
            break;
        };
        last_body_end = Some(close.end);
        empty_spacers = 0;
        cursor = close.end;
        if tag.name == "section" {
            break;
        }
    }
    Ok(last_body_end)
}

fn source_line(html: &str, byte_offset: usize) -> usize {
    html.get(..byte_offset)
        .map(|prefix| {
            prefix
                .bytes()
                .filter(|byte| *byte == b'\n')
                .count()
                .saturating_add(1)
        })
        .unwrap_or(1)
}

fn contains_hidden_descendant(bytes: &[u8], start: usize, end: usize) -> Result<bool> {
    let mut cursor = start;
    while cursor < end {
        let Some(relative) = bytes
            .get(cursor..end)
            .and_then(|tail| tail.iter().position(|byte| *byte == b'<'))
        else {
            return Ok(false);
        };
        cursor = cursor.saturating_add(relative);
        if bytes.get(cursor..cursor.saturating_add(4)) == Some(b"<!--") {
            let Some(comment_end) = bytes
                .get(cursor..end)
                .and_then(|tail| tail.windows(3).position(|window| window == b"-->"))
            else {
                return Ok(true);
            };
            cursor = cursor.saturating_add(comment_end).saturating_add(3);
            continue;
        }
        let Some(tag) = parse_tag(bytes, cursor)? else {
            return Ok(true);
        };
        if !tag.closing
            && (tag.hidden
                || matches!(
                    tag.name.as_str(),
                    "script" | "style" | "template" | "textarea" | "iframe" | "noscript" | "title"
                ))
        {
            return Ok(true);
        }
        cursor = tag.end;
    }
    Ok(false)
}

fn is_navigation_or_reference(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let normalized = lower.split_whitespace().collect::<Vec<_>>().join(" ");
    normalized.is_empty()
        || normalized.starts_with("pages ")
        || normalized.starts_with("see ")
        || normalized.starts_with("refer to ")
        || (normalized.contains("incorporated by reference") && normalized.len() < 200)
        || normalized
            .chars()
            .all(|ch| ch.is_ascii_digit() || ch.is_ascii_punctuation() || ch.is_whitespace())
}

fn parse_tag(bytes: &[u8], start: usize) -> Result<Option<Tag>> {
    let Some(relative_end) = bytes
        .get(start..)
        .and_then(|tail| find_tag_end(tail, MAX_TAG_BYTES))
    else {
        return Ok(None);
    };
    let end = start
        .checked_add(relative_end)
        .and_then(|n| n.checked_add(1))
        .ok_or_else(|| Error::Invalid("HTML tag end overflow".into()))?;
    let raw = std::str::from_utf8(bytes.get(start..end).unwrap_or_default())
        .map_err(|_| Error::Invalid("HTML tag is not valid UTF-8".into()))?;
    let body = raw
        .strip_prefix('<')
        .and_then(|tag| tag.strip_suffix('>'))
        .unwrap_or_default()
        .trim();
    if body.starts_with('!') || body.starts_with('?') {
        return Ok(Some(Tag {
            name: String::new(),
            closing: false,
            self_closing: true,
            end,
            bold: false,
            hidden: false,
        }));
    }
    let closing = body.starts_with('/');
    let name_body = body.strip_prefix('/').unwrap_or(body);
    let name: String = name_body
        .chars()
        .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == ':' || *ch == '-')
        .collect::<String>()
        .to_ascii_lowercase();
    if name.is_empty() {
        return Ok(Some(Tag {
            name,
            closing,
            self_closing: true,
            end,
            bold: false,
            hidden: false,
        }));
    }
    let lower = raw.to_ascii_lowercase();
    let bold = lower.contains("font-weight:bold")
        || lower.contains("font-weight: bold")
        || lower.contains("font-weight:700")
        || lower.contains("font-weight: 700")
        || matches!(name.as_str(), "b" | "strong");
    let hidden = style_is_display_none(raw) || has_boolean_attribute(raw, "hidden");
    Ok(Some(Tag {
        name,
        closing,
        self_closing: body.ends_with('/'),
        end,
        bold,
        hidden,
    }))
}

fn find_tag_end(bytes: &[u8], max_len: usize) -> Option<usize> {
    let mut quote = None;
    for (index, byte) in bytes.iter().take(max_len).enumerate() {
        if let Some(delimiter) = quote {
            if *byte == delimiter {
                quote = None;
            }
        } else if matches!(*byte, b'\'' | b'"') {
            quote = Some(*byte);
        } else if *byte == b'>' {
            return Some(index);
        }
    }
    None
}

fn is_void_tag(name: &str) -> bool {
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

fn matching_close(bytes: &[u8], start: usize, name: &str, max_bytes: usize) -> Option<usize> {
    let mut cursor = start;
    let mut depth = 1usize;
    let bound = start.saturating_add(max_bytes).min(bytes.len());
    while cursor < bound {
        let relative = bytes
            .get(cursor..bound)?
            .iter()
            .position(|byte| *byte == b'<')?;
        cursor = cursor.checked_add(relative)?;
        if bytes.get(cursor..cursor.checked_add(4)?) == Some(b"<!--") {
            let comment_end = bytes
                .get(cursor..)?
                .windows(3)
                .position(|window| window == b"-->")?;
            cursor = cursor.checked_add(comment_end)?.checked_add(3)?;
            continue;
        }
        let tag = parse_tag(bytes, cursor).ok()??;
        if tag.name == name {
            if tag.closing {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(cursor);
                }
            } else if !tag.self_closing {
                depth = depth.checked_add(1)?;
            }
        }
        cursor = tag.end;
    }
    None
}

fn find_exact_close(bytes: &[u8], start: usize, name: &[u8]) -> Option<usize> {
    let mut cursor = start;
    while cursor < bytes.len() {
        let relative = bytes
            .get(cursor..)?
            .windows(name.len().saturating_add(3))
            .position(|w| {
                w.first() == Some(&b'<')
                    && w.get(1) == Some(&b'/')
                    && w.get(2..2usize.saturating_add(name.len()))
                        .is_some_and(|found| found.eq_ignore_ascii_case(name))
                    && w.get(2usize.saturating_add(name.len()))
                        .is_some_and(|delimiter| {
                            matches!(*delimiter, b'>' | b'/' | b' ' | b'\t' | b'\r' | b'\n')
                        })
            })?;
        let found = cursor.checked_add(relative)?;
        let tag = parse_tag(bytes, found).ok()??;
        if tag.closing {
            return Some(found);
        }
        cursor = tag.end;
    }
    None
}

fn plain_html_text(html: &str) -> String {
    let mut out = String::new();
    let bytes = html.as_bytes();
    let mut cursor = 0usize;
    let mut space = false;
    while cursor < bytes.len() {
        if bytes.get(cursor..cursor.saturating_add(4)) == Some(b"<!--") {
            let Some(comment_end) = bytes
                .get(cursor..)
                .and_then(|tail| tail.windows(3).position(|window| window == b"-->"))
            else {
                break;
            };
            cursor = cursor.saturating_add(comment_end).saturating_add(3);
            space = true;
            continue;
        }
        if bytes.get(cursor).copied() == Some(b'<')
            && let Some(end) = find_tag_end(bytes.get(cursor..).unwrap_or_default(), MAX_TAG_BYTES)
        {
            cursor = cursor.saturating_add(end).saturating_add(1);
            space = true;
            continue;
        }
        if bytes.get(cursor).copied() == Some(b'&') {
            let tail = html.get(cursor..).unwrap_or_default();
            let decoded = [
                ("&nbsp;", ' '),
                ("&#160;", ' '),
                ("&amp;", '&'),
                ("&quot;", '"'),
                ("&lt;", '<'),
                ("&gt;", '>'),
                ("&rsquo;", '’'),
                ("&mdash;", '—'),
            ]
            .iter()
            .find(|(entity, _)| {
                tail.get(..entity.len())
                    .is_some_and(|v| v.eq_ignore_ascii_case(entity))
            });
            if let Some((entity, ch)) = decoded {
                append_visible(&mut out, *ch, &mut space);
                cursor = cursor.saturating_add(entity.len());
                continue;
            }
        }
        let Some(ch) = html.get(cursor..).and_then(|tail| tail.chars().next()) else {
            break;
        };
        append_visible(&mut out, ch, &mut space);
        cursor = cursor.saturating_add(ch.len_utf8());
    }
    out.trim().to_string()
}

fn style_is_display_none(tag: &str) -> bool {
    let bytes = tag.as_bytes();
    let Some(mut cursor) = tag.find(char::is_whitespace) else {
        return false;
    };
    while cursor < bytes.len() {
        while bytes
            .get(cursor)
            .is_some_and(|byte| byte.is_ascii_whitespace() || matches!(*byte, b'/' | b'>'))
        {
            cursor = cursor.saturating_add(1);
        }
        if cursor >= bytes.len() {
            return false;
        }
        let name_start = cursor;
        while bytes
            .get(cursor)
            .is_some_and(|byte| !byte.is_ascii_whitespace() && !matches!(*byte, b'=' | b'/' | b'>'))
        {
            cursor = cursor.saturating_add(1);
        }
        let Some(name) = tag.get(name_start..cursor) else {
            return false;
        };
        while bytes
            .get(cursor)
            .is_some_and(|byte| byte.is_ascii_whitespace())
        {
            cursor = cursor.saturating_add(1);
        }
        if bytes.get(cursor).copied() != Some(b'=') {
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
            .filter(|byte| matches!(*byte, b'\'' | b'"'));
        if quote.is_some() {
            cursor = cursor.saturating_add(1);
        }
        let value_start = cursor;
        while let Some(byte) = bytes.get(cursor) {
            if quote.is_some_and(|delimiter| *byte == delimiter)
                || quote.is_none() && (byte.is_ascii_whitespace() || *byte == b'>')
            {
                break;
            }
            cursor = cursor.saturating_add(1);
        }
        let value = tag.get(value_start..cursor).unwrap_or_default();
        if quote.is_some() {
            cursor = cursor.saturating_add(1);
        }
        if name.eq_ignore_ascii_case("style") {
            let lower = value.to_ascii_lowercase();
            return lower.split(';').any(|declaration| {
                declaration
                    .split_once(':')
                    .is_some_and(|(property, setting)| {
                        property.trim() == "display"
                            && setting.trim().split('!').next().unwrap_or_default().trim() == "none"
                    })
            });
        }
    }
    false
}

fn has_boolean_attribute(tag: &str, attribute: &str) -> bool {
    let bytes = tag.as_bytes();
    let mut cursor = 1usize;
    while bytes
        .get(cursor)
        .is_some_and(|byte| !byte.is_ascii_whitespace() && *byte != b'>')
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
            .is_some_and(|byte| byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'_' | b':'))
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

fn append_visible(out: &mut String, ch: char, needs_space: &mut bool) {
    if ch.is_whitespace() {
        *needs_space = true;
    } else {
        if *needs_space && !out.is_empty() {
            out.push(' ');
        }
        out.push(ch);
        *needs_space = false;
    }
}

fn escape_html(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

fn tag_attribute_values(html: &str, attribute: &str) -> Vec<String> {
    let lower = html.to_ascii_lowercase();
    let needle = format!("{attribute}=");
    let mut values = Vec::new();
    let mut cursor = 0usize;
    while let Some(relative) = lower.get(cursor..).and_then(|tail| tail.find(&needle)) {
        let start = cursor.saturating_add(relative).saturating_add(needle.len());
        let Some(remaining) = html.get(start..) else {
            break;
        };
        let quote = remaining.chars().next();
        let value = if matches!(quote, Some('\'' | '"')) {
            let delimiter = quote.unwrap_or('"');
            remaining
                .get(1..)
                .and_then(|tail| tail.find(delimiter).and_then(|end| tail.get(..end)))
        } else {
            remaining
                .split(|ch: char| ch.is_ascii_whitespace() || ch == '>')
                .next()
        };
        if let Some(value) = value {
            values.push(value.to_ascii_lowercase());
        }
        cursor = start.saturating_add(1);
    }
    values
}

#[cfg(test)]
mod tests {
    use super::extract_annual_source_sections;
    use crate::error::Error;
    use std::collections::BTreeSet;

    fn extract(
        stage: &str,
        filters: &[u8],
        html: &str,
    ) -> Result<Vec<crate::research::EvidenceSection>, crate::error::Error> {
        extract_annual_source_sections(
            stage,
            &filters.iter().copied().collect::<BTreeSet<_>>(),
            html,
            4096,
        )
    }

    #[test]
    fn recovers_standalone_risk_title_with_body_and_skips_navigation() {
        let html = "<div>TABLE OF CONTENTS</div><div><a href=\"#risk\">Item 1A Risk Factors .... 3</a></div><div style=\"position:absolute;font-weight:bold\">ITEM 1A. Risk Factors</div><div>Customers, products, and operations face changing demand, regulatory and supplier risks during the current reporting period.</div>";
        let sections =
            extract("deep", &[1, 2, 5, 6], html).expect("body risk heading should recover");
        assert!(
            sections
                .iter()
                .any(|section| section.title.to_ascii_lowercase().contains("risk factors"))
        );
        assert!(
            sections
                .iter()
                .any(|section| section.text.contains("changing demand"))
        );
    }

    #[test]
    fn recovers_run_in_risk_title_and_adjacent_body() {
        let html = "<div><span style=\"font-weight:bold\">RISK FACTORS.</span><span>Supply disruptions may materially affect customer demand, operating costs, and expected results in the markets served by the company.</span></div>";
        let sections = extract("deep", &[5], html).expect("run-in risk heading should recover");
        assert!(
            sections
                .iter()
                .any(|section| section.text.contains("Supply disruptions"))
        );
    }

    #[test]
    fn recovers_colored_standalone_risk_title_and_keeps_source_line_base() {
        let html = "<div>front matter</div>\n<div style=\"color:red;font-size:20pt\">Risk Factors</div>\n<div>Customer demand changes and supplier disruptions may increase costs and reduce our operating results.</div>";
        let sections = extract("deep", &[5], html).expect("colored risk title should recover");
        let section = sections
            .iter()
            .find(|section| section.title.eq_ignore_ascii_case("Risk Factors"))
            .expect("risk title should be retained");
        assert_eq!(section.start_line, 2);
        assert_eq!(section.end_line, 3);
        assert!(section.text.contains("supplier disruptions"));
    }

    #[test]
    fn recovered_end_line_uses_raw_source_boundaries() {
        let html = "<div style=\"font-weight:bold\">Risk Factors</div>\n<p>Suppliers, customers, and operations face material risks.\nThese risks may increase costs and reduce demand.</p>\n<section><p>Unrelated content.</p></section>";
        let sections = extract("deep", &[5], html).expect("bounded visible body");
        let section = sections
            .iter()
            .find(|section| section.title.eq_ignore_ascii_case("Risk Factors"))
            .expect("recovered risk section");
        assert_eq!(section.start_line, 1);
        assert_eq!(section.end_line, 3);
        assert!(!section.text.contains("Unrelated content"));
    }

    #[test]
    fn recovers_two_cell_item_1a_title_but_not_linked_toc_or_reference_table() {
        let body = "<table><tr><td><a href=\"#\">Item 1A.</a></td><td><b>Risk Factors</b></td></tr></table><p></p><p>These risks may reduce customer demand, disrupt products, and affect our financial results when suppliers, customers, or competitors change their practices.</p>";
        let sections = extract("deep", &[1, 2], body).expect("two-cell body title should recover");
        assert!(
            sections
                .iter()
                .any(|section| section.text.contains("reduce customer demand"))
        );

        let toc = "<table><tr><td><a href=\"#item1a\">Item 1A Risk Factors</a></td><td>12</td></tr></table><p>See Item 1A incorporated by reference.</p>";
        assert!(
            super::recoverable_headings(toc, &["risk"], false)
                .expect("scan linked TOC")
                .is_empty()
        );

        let reference = "<table><tr><td>Item 1A.</td><td><b>Risk Factors</b></td></tr></table><p>Incorporated by reference from the annual report.</p>";
        assert!(
            super::recoverable_headings(reference, &["risk"], false)
                .expect("scan reference row")
                .is_empty()
        );
    }

    #[test]
    fn deep12_falls_back_from_amendment_style_pay_to_business_economics() {
        let html = concat!(
            "<div style=\"font-weight:bold\">Compensation Committee Report</div><div>Our executive compensation program links salary, equity awards, and ethics rules to responsible conduct.</div>",
            "<div style=\"font-weight:bold\">Business</div>",
            "<div>We operate an online marketplace connecting merchants with consumers and provide delivery, advertising, and commerce services.</div>"
        );
        let sections = extract("deep", &[1, 2], html)
            .expect("substantive business section should replace pay-only section");
        assert!(sections.iter().any(|section| {
            section.title.eq_ignore_ascii_case("Business")
                && section.text.contains("online marketplace")
        }));

        let compensation_only = "<div style=\"font-weight:bold\">Compensation Committee Report</div><div>Our executive compensation program links salary, equity awards, and ethics rules to responsible conduct.</div>";
        assert!(extract("deep", &[1, 2], compensation_only).is_err());
    }

    #[test]
    fn structural_fallback_never_uses_body_inside_link_or_hidden_markup() {
        let linked = "<div><a href=\"#risk\"><span style=\"font-weight:bold\">Risk Factors</span></a></div><div>Risk exposures may affect customers and suppliers across our business.</div>";
        assert!(extract("deep", &[5], linked).is_err());

        let hidden = "<div style=\"display:none\"><div style=\"font-weight:bold\">Risk Factors</div><div>Risk exposures may affect customers and suppliers across our business.</div></div>";
        assert!(extract("deep", &[5], hidden).is_err());

        let data_attribute = "<div data-style=\"display:none\"><div style=\"font-weight:bold\">Risk Factors</div><div>Risk exposures may affect customers and suppliers across our business.</div></div>";
        let visible_data_attribute = extract("deep", &[5], data_attribute)
            .expect("data-style is not an HTML visibility rule");
        assert!(
            visible_data_attribute
                .iter()
                .any(|section| section.text.contains("Risk exposures"))
        );

        let borrowed_body = "<section><div style=\"font-weight:bold\">Risk Factors</div></section><p>Risk exposure affects suppliers and customers throughout operations.</p>";
        assert!(
            super::recoverable_headings(borrowed_body, &["risk"], false)
                .expect("scan unrelated following body")
                .is_empty()
        );

        let reference = "<div style=\"font-weight:bold\">Risk Factors</div><p>See the annual report and incorporated information for the listed risks.</p><p>Risk events may reduce demand and increase costs for our products.</p>";
        assert!(
            super::recoverable_headings(reference, &["risk"], false)
                .expect("scan reference-first section")
                .is_empty()
        );

        let nested_hidden = "<div style=\"font-weight:bold\">Risk Factors</div><p><span hidden>hidden narrative about risk exposures, customers, and suppliers</span></p>";
        assert!(
            super::recoverable_headings(nested_hidden, &["risk"], false)
                .expect("scan nested hidden body")
                .is_empty()
        );

        let parent_boundary = "<section><div style=\"font-weight:bold\">Risk Factors</div><p>General.</p></section><section><p>Risk exposures affect suppliers, customers, and operations across our business.</p></section>";
        let scoped = super::recoverable_headings(parent_boundary, &["risk"], false)
            .expect("scan bounded body");
        assert_eq!(scoped.len(), 1);
        assert!(
            parent_boundary
                .get(scoped[0].section_end..)
                .is_some_and(|suffix| suffix.contains("Risk exposures")),
            "the candidate boundary must stop before the unrelated sibling section"
        );

        let script = "<script>const fake = '<div style=\\\"font-weight:bold\\\">Risk Factors</div>';</script><div style=\"font-weight:bold\">Risk Factors</div><p>Supply risks can affect customer demand and product availability.</p>";
        let sections = extract("deep", &[5], script).expect("visible section after script");
        assert!(
            sections
                .iter()
                .any(|section| section.text.contains("Supply risks"))
        );

        let overlong_tag = format!(
            "<div style=\"font-weight:bold\" data-x=\"{}\">Risk Factors</div><p>Supply risks can affect customer demand and product availability.</p>",
            "x".repeat(16 * 1024)
        );
        assert!(matches!(
            extract("deep", &[5], &overlong_tag),
            Err(Error::Limit(_))
        ));
    }

    #[test]
    fn light_fallback_keeps_business_like_bodies_and_excludes_deal_labels() {
        let business = "<div style=\"font-weight:bold\">Products and Services</div><div>Our software platform serves customers in the energy and manufacturing markets and supports their operating workflows.</div>";
        let sections = extract("light", &[], business).expect("business section should recover");
        assert!(
            sections
                .iter()
                .any(|section| section.title.contains("Products"))
        );

        let deal = "<div style=\"font-weight:bold\">Business Acquisition</div><div>The transaction was completed during the year after the buyer acquired a regional distributor and transferred employees and customer contracts.</div>";
        assert!(extract("light", &[], deal).is_err());
    }

    #[test]
    fn light_business_body_limit_error_propagates_without_fallback() {
        let deep_nest = format!(
            "<div>{}<p>Our software platform serves customers in the energy and manufacturing markets.</p>{}</div>",
            "<div>".repeat(140),
            "</div>".repeat(140)
        );
        assert!(matches!(
            extract("light", &[1, 2], &deep_nest),
            Err(Error::Limit(_))
        ));
    }
}
