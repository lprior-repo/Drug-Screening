//! Accession-bound evidence for amendments and explicit comparative restatements.
use std::collections::BTreeMap;

use rust_decimal::Decimal;

use crate::error::{Error, Result};
use crate::model::{Dataset, FilingEvidence, RawPayload, sha256};

use super::{FilingChoice, parse_date};

struct ConsolidatedContext<'a> {
    start: &'a str,
    end: &'a str,
}

pub(super) struct FilingDocument<'a> {
    pub(super) hash: String,
    pub(super) filing: FilingChoice,
    pub(super) issuer_cik: String,
    note: String,
    pub(super) no_common_dividends: Option<&'static str>,
    pub(super) html: &'a str,
    consolidated_contexts: BTreeMap<&'a str, ConsolidatedContext<'a>>,
    pub(super) monetary_units: BTreeMap<String, String>,
}

pub(super) fn filing_documents<'a>(
    cik: &str,
    subject: &str,
    filings: &[FilingEvidence],
    payloads: &'a [RawPayload],
    as_of: &str,
) -> Result<BTreeMap<String, FilingDocument<'a>>> {
    let mut documents = BTreeMap::new();
    for filing in filings.iter().filter(|filing| {
        (super::is_annual_form(&filing.form) || matches!(filing.form.as_str(), "10-Q" | "10-Q/A"))
            && filing.filing_date.as_str() <= as_of
    }) {
        let dataset = if matches!(filing.form.as_str(), "10-Q" | "10-Q/A") {
            Dataset::QuarterlyReport
        } else if filing.amended_annual {
            Dataset::AnnualReportAmendment
        } else {
            Dataset::AnnualReport
        };
        let source = format!(
            "sec/Archives/edgar/data/{}/{}/{}",
            cik.trim_start_matches('0'),
            filing.accession.replace('-', ""),
            filing.primary_document
        );
        let mut matches = payloads.iter().filter(|payload| {
            payload.reference.dataset == dataset
                && payload.reference.subject.as_deref() == Some(subject)
                && payload
                    .reference
                    .source
                    .strip_prefix("synthetic:")
                    .map_or(payload.reference.source.as_str(), |value| value)
                    == source
        });
        let Some(payload) = matches.next() else {
            continue;
        };
        if matches.next().is_some() {
            continue;
        }
        if sha256(&payload.bytes) != payload.reference.hash {
            return Err(Error::Integrity(
                "SEC filing document payload hash differs from its receipt".into(),
            ));
        }
        let Ok(html) = std::str::from_utf8(&payload.bytes) else {
            continue;
        };
        let text = leading_text(html);
        let note = text
            .split_once("explanatory note")
            .or_else(|| text.split_once("e xplanatory note"))
            .map_or("", |(_, note)| note);
        documents.insert(
            filing.accession.clone(),
            FilingDocument {
                hash: payload.reference.hash.clone(),
                filing: FilingChoice::from(filing),
                issuer_cik: cik.to_owned(),
                note: note.chars().take(4_500).collect(),
                no_common_dividends: no_common_dividend_disclosure(&text),
                html,
                consolidated_contexts: parse_consolidated_contexts(html),
                monetary_units: super::balance_html::monetary_units(html),
            },
        );
    }
    Ok(documents)
}

fn skipped_tag_close(after_lt: &str) -> Option<&'static str> {
    for (open, close) in [
        ("ix:header", "</ix:header>"),
        ("head", "</head>"),
        ("style", "</style>"),
        ("script", "</script>"),
    ] {
        if let Some(prefix) = after_lt.get(..open.len())
            && prefix.eq_ignore_ascii_case(open)
            && after_lt
                .as_bytes()
                .get(open.len())
                .is_some_and(|byte| matches!(byte, b'>' | b' ' | b'\t' | b'\n' | b'\r' | b'/'))
        {
            return Some(close);
        }
    }
    None
}

fn find_closing_tag_end(haystack: &str, closing: &str) -> Option<usize> {
    let mut offset = 0;
    while let Some(rel) = haystack.get(offset..)?.find("</") {
        let pos = offset.checked_add(rel)?;
        let end = pos.checked_add(closing.len())?;
        if haystack
            .get(pos..end)
            .is_some_and(|candidate| candidate.eq_ignore_ascii_case(closing))
        {
            return Some(end);
        }
        offset = pos.checked_add(2)?;
    }
    None
}

fn leading_text(html: &str) -> String {
    // EDGAR notes use inline layout markup. Whitespace normalization allows
    // dates and prose spread over several elements to be compared literally.
    let mut text = String::new();
    let mut cursor = html;
    let mut tag_count: usize = 0;
    while let Some(lt) = cursor.find('<') {
        let Some(after_lt) = lt.checked_add(1).and_then(|start| cursor.get(start..)) else {
            break;
        };
        if let Some(close_tag) = skipped_tag_close(after_lt) {
            let Some(gt) = after_lt.find('>') else {
                break;
            };
            let self_closing = gt
                .checked_sub(1)
                .and_then(|idx| after_lt.as_bytes().get(idx))
                == Some(&b'/');
            let Some(after_open) = gt.checked_add(1).and_then(|start| after_lt.get(start..)) else {
                break;
            };
            if self_closing {
                cursor = after_open;
                continue;
            }
            let Some(close_end) = find_closing_tag_end(after_open, close_tag) else {
                break;
            };
            cursor = after_open.get(close_end..).unwrap_or("");
            continue;
        }
        tag_count = tag_count.saturating_add(1);
        if tag_count > 50_000 {
            break;
        }
        let Some(gt) = after_lt.find('>') else {
            break;
        };
        let Some(after_gt) = gt.checked_add(1).and_then(|start| after_lt.get(start..)) else {
            break;
        };
        let (content, next_cursor) = match after_gt.find('<') {
            Some(next_lt) => (
                after_gt.get(..next_lt).unwrap_or(""),
                after_gt.get(next_lt..).unwrap_or(""),
            ),
            None => (after_gt, ""),
        };
        if !content.is_empty() {
            text.push(' ');
            text.push_str(content);
        }
        if text.len() > 120_000 {
            break;
        }
        cursor = next_cursor;
    }
    text.replace("&#160;", " ")
        .replace("&nbsp;", " ")
        .replace("&#8217;", "'")
        .replace("&#x2019;", "'")
        .replace("&rsquo;", "'")
        .replace("&apos;", "'")
        .replace('’', "'")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn no_common_dividend_disclosure(text: &str) -> Option<&'static str> {
    // “Never paid” covers the selected fiscal period. Bare statements about
    // current policy, future intent, or a recent quarter establish no zero.
    const STATEMENTS: &[&str] = &[
        "we have never paid dividends on our common stock",
        "we have never paid cash dividends on our common stock",
        "we have never paid any cash dividends on our common stock",
        "we have never declared or paid dividends on our common stock",
        "we have never declared or paid any dividends on our common stock",
        "we have never declared or paid any cash dividend on our common stock",
        "we have never declared or paid any cash dividends on our common stock",
        "we have never declared or paid cash dividends on our common stock",
        "we have not declared or paid any cash dividends on our common stock since our inception",
        "we have not declared or paid any cash dividends on our common stock during any period for which financial information is provided in this report",
        "the company has not declared or paid any dividends on its common stock in its past three fiscal years",
    ];
    STATEMENTS.iter().copied().find(|sentence| {
        text.match_indices(sentence).any(|(start, found)| {
            let ending = start
                .checked_add(found.len())
                .and_then(|end| text.get(end..));
            let preceding = text
                .get(..start)
                .and_then(|before| before.chars().next_back());
            matches!(preceding, None | Some(' ' | '.' | ';' | ':'))
                && ending.is_some_and(|after| {
                    let after = after.trim_start();
                    after.is_empty()
                        || after.starts_with(['.', ',', ';'])
                        || after.starts_with("and ")
                })
        })
    })
}

impl FilingDocument<'_> {
    /// Read the fiscal label from a bound annual cover when Company Facts omit it.
    pub(super) fn filed_fiscal_year(&self, period_end: &str) -> Option<i32> {
        let end = parse_date(period_end).ok()?;
        let mut values = self
            .cover_strings("DocumentFiscalYearFocus")
            .filter_map(|(context, text)| Some((context, text.parse::<i32>().ok()?)));
        let (context, year) = values.next()?;
        if values.any(|(_, other)| year != other) || year.abs_diff(end.year()) > 1 {
            return None;
        }
        let long = format!("{} {}, {}", end.month(), end.day(), end.year()).to_ascii_lowercase();
        let abbreviated: String = end.month().to_string().chars().take(3).collect();
        let short = format!("{abbreviated} {}, {}", end.day(), end.year()).to_ascii_lowercase();
        self.cover_strings("DocumentPeriodEndDate")
            .any(|(candidate, text)| {
                candidate == context
                    && [period_end, long.as_str(), short.as_str()].contains(&text.as_str())
            })
            .then_some(year)
    }

    fn cover_strings<'a>(
        &'a self,
        concept: &'a str,
    ) -> impl Iterator<Item = (&'a str, String)> + 'a {
        self.html
            .match_indices("name=\"dei:")
            .take(512)
            .filter_map(move |(position, _)| {
                let start = self.html.get(..position)?.rfind('<')?;
                let (tag, data) = self.html.get(start..)?.split_once('>')?;
                if !tag.starts_with("<ix:nonNumeric ")
                    || tag_attribute(tag, "name")?.strip_prefix("dei:")? != concept
                {
                    return None;
                }
                let context = tag_attribute(tag, "contextRef")?;
                let (raw, _) = data.split_once("</ix:nonNumeric>")?;
                Some((context, super::balance_html::rendered_text(raw)))
            })
    }

    pub(super) fn leaves_financial_statements_unchanged(&self) -> bool {
        let note = &self.note;
        if note.contains("should no longer be relied upon")
            || note.contains("restated consolidated financial statements")
            || note.contains("restatement of the consolidated financial statements")
        {
            return false;
        }
        let untouched = [
            "does not otherwise change or update any of the disclosures",
            "does not otherwise amend or update",
            "does not amend or otherwise update any other information",
            "does not otherwise change, modify or update",
            "does not amend, update or change any other",
            "does not modify or update in any way",
            "no other changes have been made to the original annual report",
        ]
        .iter()
        .any(|phrase| note.contains(phrase));
        let governance = note.contains("part iii")
            && [
                "filed solely to",
                "sole purpose of this amendment",
                "items 10 through 14",
                "to amend part iii",
            ]
            .iter()
            .any(|phrase| note.contains(phrase));
        let unincorporated_proxy = note.contains("instruction g(3) to form 10-k")
            && note.contains("part iii information not previously included therein")
            && note.contains("no attempt has been made in this form 10-k amendment to modify or update the other disclosures");
        let exhibit = note.contains("to correct the hyperlink for exhibit")
            || (note.contains("item 15") && note.contains("rule 3-09"));
        let narrative = note.contains("solely for the purpose of correcting")
            && (note.contains("management's discussion and analysis")
                || (note.contains("item 9a") && note.contains("opinion date")));
        let shareholders = note.contains("number of shareholders of record")
            && note.contains("this amendment does not include financial statements");
        (untouched && (governance || exhibit || narrative || shareholders))
            || unincorporated_proxy
            || (exhibit && note.contains("item 15 is the only portion"))
    }

    fn restates(&self, period_end: &str) -> bool {
        let Ok(date) = parse_date(period_end) else {
            return false;
        };
        let spoken =
            format!("{} {}, {}", date.month(), date.day(), date.year()).to_ascii_lowercase();
        let period = format!("year ended {spoken}");
        let Some((withdrawal, remaining)) = self.note.split_once("should no longer be relied upon")
        else {
            return false;
        };
        withdrawal.contains("previously issued")
            && withdrawal.contains(&period)
            && remaining.contains("restated consolidated financial statements as of and for")
            && remaining.contains(spoken.as_str())
    }
}

pub(super) fn restatement<'a>(
    documents: &'a BTreeMap<String, FilingDocument<'_>>,
    filings: &'a [FilingEvidence],
    original: &FilingChoice,
    period_end: &str,
    as_of: &str,
) -> Option<(&'a FilingEvidence, &'a FilingDocument<'a>)> {
    let mut candidates = filings.iter().filter_map(|filing| {
        let document = documents.get(&filing.accession)?;
        (filing.filing_date > original.filing_date
            && filing.filing_date.as_str() <= as_of
            && filing
                .report_date
                .as_deref()
                .is_some_and(|date| date > period_end)
            && document.restates(period_end))
        .then_some((filing, document))
    });
    let first = candidates.next()?;
    candidates.next().is_none().then_some(first)
}

pub(super) fn resolved_notice(
    documents: &BTreeMap<String, FilingDocument<'_>>,
    filings: &[FilingEvidence],
    notice: &FilingEvidence,
    period_end: &str,
) -> bool {
    filings.iter().any(|filing| {
        filing.filing_date >= notice.filing_date
            && documents
                .get(&filing.accession)
                .is_some_and(|document| document.restates(period_end))
    })
}

pub(super) struct StatementFact {
    pub(super) raw: Decimal,
    pub(super) inline_scale: u32,
    pub(super) header: String,
    pub(super) element_id: String,
    pub(super) row_offset: usize,
}

#[derive(Clone, Copy)]
pub(super) enum Statement {
    Income,
    ContinuingInvesting,
    Financing,
    Investing,
    Operating,
}

impl FilingDocument<'_> {
    /// Match a literal fact in a primary consolidated income statement table.
    /// Require the exact undimensioned annual XBRL start and end context.
    pub(super) fn statement_fact(
        &self,
        concept: &str,
        start: &str,
        end: &str,
        label_prefixes: &[&str],
        statement: Statement,
    ) -> Option<StatementFact> {
        let needle = format!("name=\"us-gaap:{concept}\"");
        self.html
            .match_indices(&needle)
            .take(512)
            .find_map(|(index, _)| {
                self.statement_candidate(index, start, end, label_prefixes, statement)
            })
    }

    fn statement_candidate(
        &self,
        index: usize,
        start: &str,
        end: &str,
        label_prefixes: &[&str],
        statement: Statement,
    ) -> Option<StatementFact> {
        let before = self.html.get(..index)?;
        let element_start = before.rfind("<ix:nonFraction")?;
        let (tag, value) = self.html.get(element_start..)?.split_once('>')?;
        if index >= element_start.checked_add(tag.len())?.checked_add(1)? {
            return None;
        }
        if tag_attribute(tag, "format").is_some_and(|format| {
            let local = format.rsplit_once(':').map_or(format, |(_, local)| local);
            !matches!(local, "num-dot-decimal" | "numdotdecimal")
        }) {
            return None;
        }
        let context = tag_attribute(tag, "contextRef")?;
        if !self.consolidated_context(context, start, end) {
            return None;
        }
        let row_start = before.rfind("<tr")?;
        let after = self.html.get(index..)?;
        let row_end = index.checked_add(after.find("</tr>")?)?;
        let row = leading_text(self.html.get(row_start..row_end)?);
        if !label_prefixes.iter().any(|label| row.starts_with(label)) {
            return None;
        }
        let before_row = self.html.get(..row_start)?;
        let table_start = before_row.rfind("<table")?;
        let table_end = before_row
            .get(table_start..)?
            .find('>')?
            .checked_add(table_start)?;
        let head = self.html.get(..table_end)?;
        let mut header_start = table_start.saturating_sub(16_000);
        while !head.is_char_boundary(header_start) {
            header_start = header_start.checked_add(1)?;
        }
        let header = leading_text(head.get(header_start..)?);
        let heading_index = header.rfind("consolidated statement")?;
        let heading = header.get(heading_index..)?;
        let heading_words = heading.split_whitespace().take(9);
        let table_before_row = self.html.get(table_start..row_start)?;
        match statement {
            Statement::Income => {
                if !heading_words
                    .into_iter()
                    .any(|word| matches!(word, "income" | "earnings" | "operations"))
                {
                    return None;
                }
            }
            Statement::ContinuingInvesting
            | Statement::Financing
            | Statement::Investing
            | Statement::Operating => {
                if !heading.starts_with("consolidated statements of cash flows")
                    && !heading.starts_with("consolidated statement of cash flows")
                {
                    return None;
                }
                let previous = leading_text(table_before_row);
                let matches_section = match statement {
                    Statement::ContinuingInvesting => previous
                        .rsplit_once("cash flows from ")
                        .is_some_and(|(_, section)| {
                            section.starts_with("investing activities from continuing operations")
                        }),
                    Statement::Financing => {
                        cashflow_section(&previous).is_some_and(|section| section == "financing")
                    }
                    Statement::Investing => {
                        cashflow_section(&previous).is_some_and(|section| section == "investing")
                    }
                    Statement::Operating => cashflow_section(&previous) == Some("operating"),
                    Statement::Income => false,
                };
                if !matches_section {
                    return None;
                }
            }
        }
        let table_caption = table_before_row
            .split("</tr>")
            .take(2)
            .map(leading_text)
            .collect::<Vec<_>>()
            .join(" ");
        let header = format!("{heading} {table_caption}");
        let (raw_body, _) = value.split_once("</ix:nonFraction>")?;
        let mut number = String::new();
        let mut in_tag = false;
        for ch in raw_body.chars() {
            match ch {
                '<' => in_tag = true,
                '>' => in_tag = false,
                _ if !in_tag => number.push(ch),
                _ => {}
            }
        }
        let raw = Decimal::from_str_exact(&number.trim().replace(',', "")).ok()?;
        let raw = if tag_attribute(tag, "sign") == Some("-") {
            raw.checked_mul(Decimal::NEGATIVE_ONE)?
        } else {
            raw
        };
        let inline_scale =
            tag_attribute(tag, "scale").map_or(Some(0), |value| value.parse().ok())?;
        let element_id = tag_attribute(tag, "id")
            .filter(|id| !id.is_empty())
            .map_or_else(|| format!("offset-{element_start}"), str::to_owned);
        Some(StatementFact {
            raw,
            inline_scale,
            header,
            element_id,
            row_offset: row_start,
        })
    }

    fn consolidated_context(&self, id: &str, start: &str, end: &str) -> bool {
        self.consolidated_contexts
            .get(id)
            .is_some_and(|ctx| ctx.start == start && ctx.end == end)
    }
}

fn cashflow_section(text: &str) -> Option<&str> {
    ["operating", "investing", "financing"]
        .into_iter()
        .filter_map(|section| {
            text.rmatch_indices(section).find_map(|(position, _)| {
                let end = position.checked_add(section.len())?;
                let suffix = text.get(end..)?;
                suffix
                    .starts_with(" activities")
                    .then_some((position, section))
            })
        })
        .max_by_key(|(position, _)| *position)
        .map(|(_, section)| section)
}

fn parse_consolidated_contexts<'a>(html: &'a str) -> BTreeMap<&'a str, ConsolidatedContext<'a>> {
    let mut contexts = BTreeMap::new();
    let mut cursor = html;
    while let Some((_, rest)) = cursor.split_once("<xbrli:context") {
        let Some((open_tag, after_open)) = rest.split_once('>') else {
            break;
        };
        let Some((context, after_close)) = after_open.split_once("</xbrli:context>") else {
            break;
        };
        cursor = after_close;
        if context.contains("<xbrli:segment") || context.contains("<xbrli:scenario") {
            continue;
        }
        let Some(id) = tag_attribute(open_tag, "id") else {
            continue;
        };
        if id.is_empty()
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            continue;
        }
        let Some(start) = context
            .split_once("<xbrli:startDate>")
            .and_then(|(_, tail)| tail.split_once("</xbrli:startDate>"))
            .map(|(value, _)| value.trim())
        else {
            continue;
        };
        let Some(end) = context
            .split_once("<xbrli:endDate>")
            .and_then(|(_, tail)| tail.split_once("</xbrli:endDate>"))
            .map(|(value, _)| value.trim())
        else {
            continue;
        };
        contexts.insert(id, ConsolidatedContext { start, end });
    }
    contexts
}

fn tag_attribute<'a>(tag: &'a str, attribute: &str) -> Option<&'a str> {
    super::balance_html::attribute(tag, attribute)
}

#[cfg(test)]
mod payout_tests {
    use super::*;

    #[test]
    fn annual_amendment_scope_handles_encoded_apostrophes_and_proxy_language() {
        let filing = FilingChoice::new(
            "2026-02-04".into(),
            "10-K/A".into(),
            "0000000001-26-000021".into(),
        );
        let cases = [
            (
                "<p>Solely for the purpose of correcting the Management&#8217;s Discussion and Analysis. This amendment does not amend, update or change any other disclosures.</p>",
                true,
            ),
            (
                "<p>In reliance upon and as permitted by Instruction G(3) to Form 10-K, the Company files to include the Part III information not previously included therein. No attempt has been made in this Form 10-K Amendment to modify or update the other disclosures.</p>",
                true,
            ),
            (
                "<p>In reliance upon Instruction G(3) to Form 10-K, the Company files to include the Part III information not previously included therein. It also contains restated consolidated financial statements.</p>",
                false,
            ),
            (
                "<p>Solely for the purpose of correcting the Management&rsquo;s Discussion and Analysis and the consolidated financial statements.</p>",
                false,
            ),
        ];
        for (html, unchanged) in cases {
            let document = FilingDocument {
                hash: String::new(),
                issuer_cik: "0000000001".into(),
                filing: filing.clone(),
                note: leading_text(html),
                no_common_dividends: None,
                html,
                consolidated_contexts: parse_consolidated_contexts(html),
                monetary_units: BTreeMap::new(),
            };
            assert_eq!(document.leaves_financial_statements_unchanged(), unchanged);
        }
    }

    #[test]
    fn explicit_dividend_absence_covers_the_whole_fiscal_period() {
        assert!(
            no_common_dividend_disclosure(
                "we have never declared or paid any cash dividends on our common stock."
            )
            .is_some()
        );
        assert!(
            no_common_dividend_disclosure(
                "we have not paid a dividend during the current quarter."
            )
            .is_none()
        );
        assert!(
            no_common_dividend_disclosure(
                "we have never paid dividends on our common stock outside of fiscal 2025."
            )
            .is_none()
        );
        assert!(
            no_common_dividend_disclosure(
                "we do not expect to pay cash dividends on our common stock."
            )
            .is_none()
        );
    }

    #[test]
    fn resolved_notice_is_scoped_to_specific_restated_period() {
        let filing_2024 = FilingEvidence {
            form: "10-K".into(),
            accession: "0001-25-000001".into(),
            filing_date: "2025-02-20".into(),
            report_date: Some("2024-12-31".into()),
            primary_document: "k24.htm".into(),
            non_reliance: false,
            amended_annual: false,
            items: None,
        };
        let filing_2025 = FilingEvidence {
            form: "10-K".into(),
            accession: "0001-26-000001".into(),
            filing_date: "2026-02-20".into(),
            report_date: Some("2025-12-31".into()),
            primary_document: "k25.htm".into(),
            non_reliance: false,
            amended_annual: false,
            items: None,
        };
        let notice = FilingEvidence {
            form: "8-K".into(),
            accession: "0001-26-000002".into(),
            filing_date: "2026-02-20".into(),
            report_date: None,
            primary_document: "k8.htm".into(),
            non_reliance: true,
            amended_annual: false,
            items: Some("4.02".into()),
        };
        let filings = vec![filing_2024, filing_2025.clone(), notice.clone()];
        let doc = FilingDocument {
            hash: "0".repeat(64),
            filing: FilingChoice::from(&filing_2025),
            issuer_cik: "0000000001".into(),
            note: "our previously issued financial statements for the year ended december 31, 2024 should no longer be relied upon. this filing includes restated consolidated financial statements as of and for the year ended december 31, 2024.".into(),
            no_common_dividends: None,
            html: "",
            consolidated_contexts: BTreeMap::new(),
            monetary_units: BTreeMap::new(),
        };
        let documents = BTreeMap::from([(filing_2025.accession.clone(), doc)]);
        assert!(resolved_notice(&documents, &filings, &notice, "2024-12-31"));
        assert!(!resolved_notice(
            &documents,
            &filings,
            &notice,
            "2023-12-31"
        ));
    }

    #[test]
    fn filing_documents_rejects_tampered_payload_hash_with_integrity_error() {
        let filing = FilingEvidence {
            form: "10-K".into(),
            accession: "0000000001-26-000001".into(),
            filing_date: "2026-02-20".into(),
            report_date: Some("2025-12-31".into()),
            primary_document: "k25.htm".into(),
            non_reliance: false,
            amended_annual: false,
            items: None,
        };
        let mut raw = RawPayload::new(
            "sec/Archives/edgar/data/1/000000000126000001/k25.htm",
            Dataset::AnnualReport,
            Some("cik:0000000001".into()),
            "2026-02-21T00:00:00Z",
            b"<html>original</html>".to_vec(),
        )
        .expect("build payload");
        raw.bytes = b"<html>tampered</html>".to_vec();
        let payloads = [raw];
        let err = filing_documents(
            "0000000001",
            "cik:0000000001",
            &[filing],
            &payloads,
            "2026-03-01",
        );
        assert!(matches!(err, Err(Error::Integrity(_))));
    }
}
