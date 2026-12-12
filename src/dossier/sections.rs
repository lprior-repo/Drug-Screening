//! Item-section extraction from 10-K and 10-Q primary documents (XHTML/iXBRL).
//!
//! One streaming pass over the document renders visible text into lines. Lines
//! that look like `Item N.` or `PART N` headings then cut the lines into bodies.
//! No DOM is built, and every buffer is bounded.
use std::collections::BTreeMap;

use quick_xml::Reader;
use quick_xml::events::{BytesEnd, BytesStart, Event};
use sha2::{Digest, Sha256};

use super::ixbrl::is_void_element;
use super::types::FilingSection;
use crate::error::{Error, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SectionForm {
    TenK,
    TenQ,
}

/// Largest accepted primary document in bytes.
const MAX_INPUT_BYTES: usize = 64 * 1024 * 1024;
/// Most rendered text lines retained across the whole document.
const MAX_LINES: usize = 2_000_000;
/// Per-section character cap applied after joining the body.
const MAX_SECTION_CHARS: usize = 400_000;
/// A winning body shorter than this drops its item label.
const MIN_BODY_CHARS: usize = 40;
/// Heading lines longer than this are running text, never headings.
const MAX_HEADING_CHARS: usize = 200;
/// A heading title longer than this reads as a sentence, not a title.
const MAX_TITLE_CHARS: usize = 120;

/// Elements whose subtrees never contribute visible text.
const SKIPPED_LOCAL_TAGS: &[&[u8]] = &[b"script", b"style", b"head"];
/// Elements that end the current rendered line.
const BLOCK_TAGS: &[&[u8]] = &[
    b"p", b"div", b"br", b"tr", b"li", b"h1", b"h2", b"h3", b"h4", b"h5", b"h6", b"table",
    b"section", b"ul", b"ol",
];

/// Extract the `Item N` sections of a 10-K or 10-Q primary document.
///
/// Sections are returned in document order. Each label keeps the occurrence with
/// the longest body, so table-of-contents entries lose to the real headings.
pub fn extract_sections(bytes: &[u8], form: SectionForm) -> Result<Vec<FilingSection>> {
    if bytes.len() > MAX_INPUT_BYTES {
        return Err(Error::Limit(format!(
            "primary document is {} bytes; limit is {MAX_INPUT_BYTES}",
            bytes.len()
        )));
    }
    let lines = render_lines(bytes)?;
    let headings = find_headings(&lines, form);
    Ok(select_sections(&lines, &headings))
}

fn malformed(position: u64, err: impl std::fmt::Display) -> Error {
    Error::Invalid(format!("malformed XML at byte {position}: {err}"))
}

fn render_lines(bytes: &[u8]) -> Result<Vec<String>> {
    let mut reader = Reader::from_reader(bytes);
    reader.config_mut().check_end_names = false;
    reader.config_mut().trim_text(false);
    let mut renderer = Renderer::default();
    let mut buf = Vec::new();
    loop {
        let event = reader
            .read_event_into(&mut buf)
            .map_err(|e| malformed(reader.error_position(), e))?;
        match event {
            Event::Eof => break,
            Event::Start(e) => renderer.open(&e, is_void_element(e.local_name().as_ref()))?,
            Event::Empty(e) => renderer.open(&e, true)?,
            // Void elements never open, so their end tags are stray and ignored.
            Event::End(e) if is_void_element(e.local_name().as_ref()) => {}
            Event::End(e) => renderer.close(&e)?,
            Event::Text(t) => {
                let s = t
                    .decode()
                    .map_err(|e| malformed(reader.error_position(), e))?;
                renderer.text(&s)?;
            }
            Event::CData(c) => {
                let s = c
                    .decode()
                    .map_err(|e| malformed(reader.error_position(), e))?;
                renderer.text(&s)?;
            }
            Event::GeneralRef(g) => renderer.reference(reference_char(&g)),
            _ => {}
        }
        buf.clear();
    }
    renderer.end_line()?;
    Ok(renderer.lines)
}

/// Resolve one general or character reference to the single character it renders as.
/// Unknown named references and unparsable numbers become a space, never an error.
fn reference_char(g: &quick_xml::events::BytesRef<'_>) -> char {
    if g.is_char_ref() {
        return match g.resolve_char_ref() {
            Ok(Some(c)) => c,
            _ => ' ',
        };
    }
    match g.decode().as_deref() {
        Ok("amp") => '&',
        Ok("lt") => '<',
        Ok("gt") => '>',
        Ok("quot") => '"',
        Ok("apos") => '\'',
        _ => ' ',
    }
}

#[derive(Default)]
struct Renderer {
    lines: Vec<String>,
    /// Line under construction; never has leading whitespace or a double space.
    cur: String,
    /// Depth inside a skipped subtree; zero when rendering.
    skip_depth: usize,
    /// Cells already opened in the current table row.
    row_cells: usize,
}

impl Renderer {
    fn open(&mut self, e: &BytesStart<'_>, empty: bool) -> Result<()> {
        if self.skip_depth > 0 {
            if !empty {
                self.skip_depth = self.skip_depth.saturating_add(1);
            }
            return Ok(());
        }
        let full = e.name();
        let local = e.local_name();
        if is_skipped(full.as_ref(), local.as_ref()) || has_display_none(e)? {
            if !empty {
                self.skip_depth = 1;
            }
            return Ok(());
        }
        let local = local.as_ref();
        if is_block(local) {
            self.end_line()?;
        }
        if local.eq_ignore_ascii_case(b"tr") {
            self.row_cells = 0;
        } else if local.eq_ignore_ascii_case(b"td") || local.eq_ignore_ascii_case(b"th") {
            if self.row_cells > 0 && !self.cur.is_empty() {
                let kept = self.cur.trim_end().len();
                self.cur.truncate(kept);
                self.cur.push_str(" | ");
            }
            self.row_cells = self.row_cells.saturating_add(1);
        }
        Ok(())
    }

    fn close(&mut self, e: &BytesEnd<'_>) -> Result<()> {
        if self.skip_depth > 0 {
            self.skip_depth = self.skip_depth.saturating_sub(1);
            return Ok(());
        }
        if is_block(e.local_name().as_ref()) {
            self.end_line()?;
        }
        Ok(())
    }

    fn text(&mut self, s: &str) -> Result<()> {
        if self.skip_depth == 0 {
            for c in s.chars() {
                self.push_char(c);
            }
        }
        Ok(())
    }

    fn reference(&mut self, c: char) {
        if self.skip_depth == 0 {
            self.push_char(c);
        }
    }

    fn push_char(&mut self, c: char) {
        if c.is_whitespace() {
            if !self.cur.is_empty() && !self.cur.ends_with(' ') {
                self.cur.push(' ');
            }
        } else {
            self.cur.push(c);
        }
    }

    fn end_line(&mut self) -> Result<()> {
        let trimmed = self.cur.trim();
        if !trimmed.is_empty() {
            if self.lines.len() >= MAX_LINES {
                return Err(Error::Limit(format!("more than {MAX_LINES} text lines")));
            }
            self.lines.push(trimmed.to_owned());
        }
        self.cur.clear();
        Ok(())
    }
}

fn is_skipped(full: &[u8], local: &[u8]) -> bool {
    full.eq_ignore_ascii_case(b"ix:header")
        || SKIPPED_LOCAL_TAGS
            .iter()
            .any(|tag| local.eq_ignore_ascii_case(tag))
}

fn is_block(local: &[u8]) -> bool {
    BLOCK_TAGS.iter().any(|tag| local.eq_ignore_ascii_case(tag))
}

fn has_display_none(e: &BytesStart<'_>) -> Result<bool> {
    let mut attrs = e.attributes();
    attrs.with_checks(false);
    for attr in attrs {
        let attr = attr.map_err(|err| Error::Invalid(format!("malformed attribute: {err:?}")))?;
        if attr.key.as_ref().eq_ignore_ascii_case(b"style") {
            let compact: String = attr
                .value
                .iter()
                .filter(|b| !b.is_ascii_whitespace())
                .map(|b| char::from(b.to_ascii_lowercase()))
                .collect();
            if compact.contains("display:none") {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// A recognised heading line.
#[derive(Debug, PartialEq, Eq)]
enum Entry {
    /// `label` is the raw item label before any part prefix is applied.
    Item { label: String, title: String },
    /// Upper-case roman numeral of a `PART` line.
    Part(&'static str),
}

#[derive(Debug)]
struct Heading {
    line: usize,
    entry: Entry,
}

/// Classify one rendered (already trimmed) line as a heading, if it is one.
fn classify(line: &str) -> Option<Entry> {
    if line.chars().count() > MAX_HEADING_CHARS {
        return None;
    }
    if let Some(rest) = strip_keyword(line, "item") {
        return parse_item(rest);
    }
    parse_part(line)
}

/// Strip a case-insensitive keyword followed by at least one whitespace character.
fn strip_keyword<'a>(s: &'a str, word: &str) -> Option<&'a str> {
    let head = s.get(..word.len())?;
    if !head.eq_ignore_ascii_case(word) {
        return None;
    }
    let rest = s.get(word.len()..)?;
    let trimmed = rest.trim_start();
    (trimmed.len() < rest.len()).then_some(trimmed)
}

/// Parse the text after `Item `: `\d{1,2}[A-C]?`, optional punctuation, then the title.
fn parse_item(rest: &str) -> Option<Entry> {
    let digit_count = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digit_count == 0 || digit_count > 2 {
        return None;
    }
    let number = rest.get(..digit_count)?;
    let after_digits = rest.get(digit_count..)?;
    let (letter, after) = match after_digits.chars().next() {
        Some(c) if matches!(c.to_ascii_uppercase(), 'A'..='C') => {
            (Some(c.to_ascii_uppercase()), after_digits.get(1..)?)
        }
        _ => (None, after_digits),
    };
    // The label must end at a word boundary: `Item 1Ab` and `Item 1Dog` are not headings.
    if after.chars().next().is_some_and(char::is_alphanumeric) {
        return None;
    }
    let after_space = after.trim_start();
    let title = after_space
        .strip_prefix(['.', ':', '-', '\u{2013}', '\u{2014}'])
        .unwrap_or(after_space)
        .trim();
    if title.chars().count() > MAX_TITLE_CHARS {
        return None;
    }
    let mut label = number.to_owned();
    if let Some(c) = letter {
        label.push(c);
    }
    Some(Entry::Item {
        label,
        title: title.to_owned(),
    })
}

fn parse_part(s: &str) -> Option<Entry> {
    let rest = strip_keyword(s, "part")?;
    let token: String = rest
        .chars()
        .take_while(char::is_ascii_alphanumeric)
        .collect();
    let roman = match token.to_ascii_lowercase().as_str() {
        "i" => "I",
        "ii" => "II",
        "iii" => "III",
        "iv" => "IV",
        _ => return None,
    };
    Some(Entry::Part(roman))
}

/// Find every heading line in document order. For `TenQ`, item labels take the
/// current part as a prefix (`I.1`, `II.1`), defaulting to `I` before any PART line.
fn find_headings(lines: &[String], form: SectionForm) -> Vec<Heading> {
    let mut part = "I";
    let mut out = Vec::new();
    for (line_idx, line) in lines.iter().enumerate() {
        match classify(line) {
            Some(Entry::Item { label, title }) => {
                let label = match form {
                    SectionForm::TenK => label,
                    SectionForm::TenQ => format!("{part}.{label}"),
                };
                out.push(Heading {
                    line: line_idx,
                    entry: Entry::Item { label, title },
                });
            }
            Some(Entry::Part(roman)) => {
                part = roman;
                out.push(Heading {
                    line: line_idx,
                    entry: Entry::Part(roman),
                });
            }
            None => {}
        }
    }
    out
}

/// Character length of the body `counts[start..end]` as it appears once joined by blank lines.
fn body_chars(counts: &[usize], start: usize, end: usize) -> usize {
    let Some(body) = counts.get(start..end) else {
        return 0;
    };
    let text = body.iter().fold(0usize, |acc, &n| acc.saturating_add(n));
    let separators = body.len().saturating_sub(1).saturating_mul(2);
    text.saturating_add(separators)
}

/// Choose, per item label, the heading whose body is longest (later wins ties),
/// then emit the winners in document order.
fn select_sections(lines: &[String], headings: &[Heading]) -> Vec<FilingSection> {
    let counts: Vec<usize> = lines.iter().map(|l| l.chars().count()).collect();
    let mut best: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    for (h, heading) in headings.iter().enumerate() {
        let Entry::Item { label, .. } = &heading.entry else {
            continue;
        };
        let end = headings
            .get(h.saturating_add(1))
            .map_or(lines.len(), |n| n.line);
        let score = body_chars(&counts, heading.line.saturating_add(1), end);
        if best.get(label.as_str()).is_none_or(|&(s, _)| score >= s) {
            best.insert(label.as_str(), (score, h));
        }
    }

    let mut out = Vec::new();
    for (h, heading) in headings.iter().enumerate() {
        let Entry::Item { label, title } = &heading.entry else {
            continue;
        };
        let wins = best
            .get(label.as_str())
            .is_some_and(|&(score, idx)| idx == h && score >= MIN_BODY_CHARS);
        if !wins {
            continue;
        }
        let start = heading.line.saturating_add(1);
        let end = headings
            .get(h.saturating_add(1))
            .map_or(lines.len(), |n| n.line);
        let body = lines.get(start..end).unwrap_or_default();
        out.push(build_section(label, title, body));
    }
    out
}

fn build_section(label: &str, title: &str, body: &[String]) -> FilingSection {
    let mut text = String::new();
    for (i, line) in body.iter().enumerate() {
        if i > 0 {
            text.push_str("\n\n");
        }
        text.push_str(line);
    }
    let total = text.chars().count();
    let truncated = total > MAX_SECTION_CHARS;
    let char_count = if truncated {
        text = text.chars().take(MAX_SECTION_CHARS).collect();
        MAX_SECTION_CHARS
    } else {
        total
    };
    let sha256 = sha256_hex(text.as_bytes());
    FilingSection {
        item: label.to_owned(),
        title: title.to_owned(),
        text,
        char_count,
        truncated,
        sha256,
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sections(xml: &str, form: SectionForm) -> Result<Vec<FilingSection>> {
        extract_sections(xml.as_bytes(), form)
    }

    fn labels(secs: &[FilingSection]) -> Vec<&str> {
        secs.iter().map(|s| s.item.as_str()).collect()
    }

    #[test]
    fn toc_entries_lose_to_the_body_occurrence() -> Result<()> {
        let xml = "<html><body>\
            <p>Table of Contents</p>\
            <p>Item 1. Business 3</p>\
            <p>Item 1A. Risk Factors 9</p>\
            <p>Item 2. Properties 20</p>\
            <div><p>Item 1. Business</p>\
            <p>We design and sell widgets to retail customers across North America.</p></div>\
            <div><p>Item 1A. Risk Factors</p>\
            <p>Demand for widgets may decline sharply if consumer spending weakens.</p></div>\
            <div><p>Item 2. Properties</p>\
            <p>We lease our headquarters and one warehouse facility.</p></div>\
            </body></html>";
        let secs = sections(xml, SectionForm::TenK)?;
        assert_eq!(labels(&secs), ["1", "1A", "2"]);
        assert_eq!(
            secs.first().map(|s| s.text.as_str()),
            Some("We design and sell widgets to retail customers across North America.")
        );
        assert_eq!(secs.first().map(|s| s.title.as_str()), Some("Business"));
        assert_eq!(secs.get(1).map(|s| s.title.as_str()), Some("Risk Factors"));
        Ok(())
    }

    #[test]
    fn heading_split_across_spans_with_nbsp_is_detected() -> Result<()> {
        let xml = "<div><p><span>Item&nbsp;1A.</span><span>Risk Factors</span></p>\
            <p>Demand may decline sharply if consumer spending weakens across markets.</p></div>";
        let secs = sections(xml, SectionForm::TenK)?;
        assert_eq!(labels(&secs), ["1A"]);
        assert_eq!(secs.first().map(|s| s.title.as_str()), Some("Risk Factors"));
        Ok(())
    }

    #[test]
    fn table_cells_join_with_pipe_and_entities_resolve() -> Result<()> {
        let xml = "<p>Item 7. MD&amp;A</p>\
            <table><tr><td>Net revenue for fiscal year</td><td>1,250.5 million</td></tr>\
            <tr><td>Costs</td><td>40</td></tr></table>";
        let secs = sections(xml, SectionForm::TenK)?;
        assert_eq!(labels(&secs), ["7"]);
        assert_eq!(secs.first().map(|s| s.title.as_str()), Some("MD&A"));
        assert_eq!(
            secs.first().map(|s| s.text.as_str()),
            Some("Net revenue for fiscal year | 1,250.5 million\n\nCosts | 40")
        );
        Ok(())
    }

    #[test]
    fn hidden_ix_header_and_display_none_are_excluded() -> Result<()> {
        let xml = "<html><head><title>HIDDEN_TITLE</title></head><body>\
            <div style=\"display:none\"><p>HIDDEN_DIV</p></div>\
            <ix:header><ix:hidden><ix:nonNumeric>HIDDEN_HDR</ix:nonNumeric></ix:hidden></ix:header>\
            <p>Item 1. Business</p>\
            <p><span style=\"DISPLAY: none\">HIDDEN_SPAN</span>Visible operating paragraph with plenty of characters for the body.</p>\
            </body></html>";
        let secs = sections(xml, SectionForm::TenK)?;
        assert_eq!(labels(&secs), ["1"]);
        assert_eq!(
            secs.first().map(|s| s.text.as_str()),
            Some("Visible operating paragraph with plenty of characters for the body.")
        );
        Ok(())
    }

    #[test]
    fn ten_q_items_are_prefixed_by_part() -> Result<()> {
        let xml = "<p>PART I - FINANCIAL INFORMATION</p>\
            <p>Item 1. Financial Statements</p>\
            <p>Condensed balance sheet figures for the quarter ended September thirty.</p>\
            <p>PART II - OTHER INFORMATION</p>\
            <p>Item 1. Legal Proceedings</p>\
            <p>No material legal proceedings are pending against the company today.</p>";
        let secs = sections(xml, SectionForm::TenQ)?;
        assert_eq!(labels(&secs), ["I.1", "II.1"]);
        assert_eq!(
            secs.first().map(|s| s.title.as_str()),
            Some("Financial Statements")
        );
        assert_eq!(
            secs.get(1).map(|s| s.title.as_str()),
            Some("Legal Proceedings")
        );
        Ok(())
    }

    #[test]
    fn in_paragraph_cross_reference_and_sentence_lines_are_not_headings() -> Result<()> {
        let long = "word ".repeat(30);
        let xml = format!(
            "<p>Item 1. Business</p>\
             <p>Our products are described in Item 1A above and in the notes.</p>\
             <p>Item 2 {long}</p>"
        );
        let secs = sections(&xml, SectionForm::TenK)?;
        assert_eq!(labels(&secs), ["1"]);
        let text = secs.first().map(|s| s.text.as_str()).unwrap_or_default();
        assert!(text.contains("Item 1A above"));
        assert!(text.contains("Item 2 word"));
        Ok(())
    }

    #[test]
    fn oversized_section_is_truncated_and_flagged() -> Result<()> {
        let xml = format!(
            "<p>Item 1. Business</p><p>{}</p>",
            "x".repeat(MAX_SECTION_CHARS.saturating_add(10))
        );
        let secs = sections(&xml, SectionForm::TenK)?;
        let sec = secs
            .first()
            .ok_or_else(|| Error::Invalid("no section".into()))?;
        assert!(sec.truncated);
        assert_eq!(sec.char_count, MAX_SECTION_CHARS);
        assert_eq!(sec.text.chars().count(), MAX_SECTION_CHARS);
        Ok(())
    }

    #[test]
    fn sha256_is_lower_hex_of_final_text() -> Result<()> {
        let body = "Lorem ipsum dolor sit amet, consectetur adipiscing elit.";
        let xml = format!("<p>Item 1. Business</p><p>{body}</p>");
        let secs = sections(&xml, SectionForm::TenK)?;
        let sec = secs
            .first()
            .ok_or_else(|| Error::Invalid("no section".into()))?;
        assert_eq!(sec.text, body);
        assert_eq!(sec.char_count, body.len());
        assert_eq!(
            sec.sha256,
            "a58dd8680234c1f8cc2ef2b325a43733605a7f16f288e072de8eae81fd8d6433"
        );
        Ok(())
    }

    #[test]
    fn equal_length_bodies_pick_the_later_occurrence() -> Result<()> {
        let xml = format!(
            "<p>Item 1. Business</p><p>{:_<50}</p><p>Item 1. Business</p><p>{:_<50}</p>",
            "alpha", "beta"
        );
        let secs = sections(&xml, SectionForm::TenK)?;
        assert_eq!(secs.len(), 1);
        assert_eq!(
            secs.first().map(|s| s.text.as_str()),
            Some(format!("{:_<50}", "beta").as_str())
        );
        Ok(())
    }

    #[test]
    fn body_under_minimum_drops_the_label() -> Result<()> {
        let secs = sections(
            "<p>Item 1. Business</p><p>Too short.</p>",
            SectionForm::TenK,
        )?;
        assert!(secs.is_empty());
        Ok(())
    }

    #[test]
    fn unknown_named_entities_become_spaces_without_error() -> Result<()> {
        let xml = "<p>Item 1. Business</p>\
            <p>Revenue&mdash;growth and &copy; margin, R&amp;D spend, expansion across regions.</p>";
        let secs = sections(xml, SectionForm::TenK)?;
        assert_eq!(
            secs.first().map(|s| s.text.as_str()),
            Some("Revenue growth and margin, R&D spend, expansion across regions.")
        );
        Ok(())
    }

    #[test]
    fn malformed_xml_is_an_invalid_error_with_position() {
        let result = sections("<p>Item 1. Business</p></p>", SectionForm::TenK);
        assert!(matches!(&result, Err(Error::Invalid(m)) if m.contains("byte")));
    }

    #[test]
    fn empty_document_yields_no_sections() -> Result<()> {
        assert_eq!(sections("", SectionForm::TenK)?, Vec::new());
        Ok(())
    }

    #[test]
    fn void_tags_leave_headings_and_hidden_subtrees_intact() -> Result<()> {
        let xml = "<html><body>\
            <p>Item 1. Business<br></p>\
            <div><span style=\"display:none\">HIDDEN<br>HIDDEN_TOO</span>Visible operating paragraph with plenty of characters for the body.</div>\
            <p>Item 2. Properties<br></p>\
            <p>We lease our headquarters and one warehouse facility for operations.</p>\
            </body></html>";
        let secs = sections(xml, SectionForm::TenK)?;
        assert_eq!(labels(&secs), ["1", "2"]);
        assert_eq!(
            secs.first().map(|s| s.text.as_str()),
            Some("Visible operating paragraph with plenty of characters for the body.")
        );
        Ok(())
    }
}
