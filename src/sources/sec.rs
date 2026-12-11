//! SEC source collection only; filing sections and research are later slices.
//!
//! Submissions: <https://data.sec.gov/submissions/CIK##########.json>, documented
//! at <https://www.sec.gov/search-filings/edgar-application-programming-interfaces>.
//! Primary documents: <https://www.sec.gov/Archives/edgar/data/{cik}/{accession_without_dashes}/{primaryDocument}>,
//! documented at <https://www.sec.gov/search-filings/edgar-search-assistance/accessing-edgar-data>.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::error::{Error, Result};
use crate::model::{Dataset, FilingEvidence, RawPayload, validate_date};

use super::parse;
use super::transport::{Request, Service};

// The SEC recent list can grow above 5,000 for frequent filers. Keep the
// parser bound above the largest captured current-list (26,505 rows) while
// remaining bounded by the 32 MiB payload ceiling.
const MAX_RECENT_FILINGS: usize = 30_000;
const MAX_HISTORY_FILES: usize = 1_000;
const MAX_TICKER_ROWS: usize = 20_000;
const MAX_ANNUAL_AMENDMENTS: usize = 4;

pub(super) struct TickerMap {
    symbols: BTreeMap<String, BTreeMap<String, BTreeMap<String, String>>>,
}

pub(super) enum TickerResolution {
    Missing,
    Found {
        cik: String,
        source_symbol: String,
        source_index: String,
    },
    Ambiguous,
}

pub(super) fn ticker_map(payload: &RawPayload) -> Result<TickerMap> {
    let value = parse::json(payload)?;
    let rows = value
        .as_object()
        .ok_or_else(|| Error::Source("SEC ticker map must be an indexed object".into()))?;
    if rows.is_empty() || rows.len() > MAX_TICKER_ROWS {
        return Err(Error::Limit("SEC ticker map row count".into()));
    }
    let mut symbols = BTreeMap::new();
    for (index, row) in rows {
        let parsed_index = index
            .parse::<usize>()
            .map_err(|_| Error::Source("SEC ticker map has a nonnumeric row index".into()))?;
        if parsed_index >= MAX_TICKER_ROWS {
            return Err(Error::Limit("SEC ticker map row index".into()));
        }
        let ticker = parse::ticker(&parse::required_string(row, "ticker")?)?;
        let cik = parse::cik(row.get("cik_str"))
            .ok_or_else(|| Error::Source("SEC ticker map has an invalid CIK".into()))?;
        parse::required_string(row, "title")?;
        symbols
            .entry(canonical_ticker(&ticker))
            .or_insert_with(BTreeMap::<String, BTreeMap<String, String>>::new)
            .entry(ticker)
            .or_insert_with(BTreeMap::new)
            .entry(cik)
            .or_insert_with(|| index.clone());
    }
    Ok(TickerMap { symbols })
}

pub(super) fn resolve_ticker(map: &TickerMap, ticker: &str) -> TickerResolution {
    let Some(symbols) = map.symbols.get(&canonical_ticker(ticker)) else {
        return TickerResolution::Missing;
    };
    let candidate = symbols.get_key_value(ticker).or_else(|| {
        (symbols.len() == 1)
            .then(|| symbols.iter().next())
            .flatten()
    });
    let Some((source_symbol, ciks)) = candidate else {
        return TickerResolution::Ambiguous;
    };
    if ciks.len() != 1 {
        return TickerResolution::Ambiguous;
    }
    ciks.iter()
        .next()
        .map_or(TickerResolution::Missing, |(cik, index)| {
            TickerResolution::Found {
                cik: cik.clone(),
                source_symbol: source_symbol.clone(),
                source_index: index.clone(),
            }
        })
}

fn canonical_ticker(ticker: &str) -> String {
    ticker
        .trim()
        .to_ascii_uppercase()
        .replace(['.', ' ', '/'], "-")
}

pub(super) struct Document {
    accession: String,
    primary: String,
    filing_date: String,
}

impl From<&FilingEvidence> for Document {
    fn from(filing: &FilingEvidence) -> Self {
        Self {
            accession: filing.accession.clone(),
            primary: filing.primary_document.clone(),
            filing_date: filing.filing_date.clone(),
        }
    }
}

pub(super) struct Documents {
    pub annual: Option<Document>,
    pub annual_amendments: Vec<Document>,
    pub annual_selection_issue: Option<String>,
    pub proxy: Option<Document>,
    pub filings: Vec<FilingEvidence>,
    pub history_files: Vec<HistoryFile>,
    pub history_complete: bool,
    unresolved_filing_rows: bool,
    annual_missing_primary: bool,
    oldest_recent_date: Option<String>,
}

#[derive(Clone)]
pub(super) struct HistoryFile {
    name: String,
    from: String,
    to: String,
}

/// The issuer's SEC Standard Industrial Classification as `SIC dddd Name`,
/// read from the submissions document. Used only when no provider industry
/// exists; the `SIC` prefix keeps it distinct from provider industry names.
pub(super) fn sic_industry(payload: &RawPayload) -> Option<String> {
    let body: Value = serde_json::from_slice(&payload.bytes).ok()?;
    let raw = match body.get("sic")? {
        Value::String(text) => text.trim().to_owned(),
        Value::Number(number) => number.to_string(),
        _ => return None,
    };
    if !(raw.len() == 3 || raw.len() == 4) || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let code = if raw.len() == 3 {
        format!("0{raw}")
    } else {
        raw
    };
    let name: String = body
        .get("sicDescription")
        .and_then(Value::as_str)
        .unwrap_or("")
        .chars()
        .filter(|character| !character.is_control())
        .take(80)
        .collect();
    Some(format!("SIC {code} {}", name.trim()).trim().to_owned())
}

pub(super) fn validate_companyfacts(payload: &RawPayload, cik: &str) -> Result<()> {
    let value = parse::json(payload)?;
    if parse::cik(value.get("cik")).as_deref() != Some(cik) {
        return Err(Error::Source(
            "SEC companyfacts CIK does not match issuer".into(),
        ));
    }
    if value.get("facts").and_then(Value::as_object).is_none() {
        return Err(Error::Source("SEC companyfacts facts object absent".into()));
    }
    Ok(())
}

pub(super) fn index(
    payload: &RawPayload,
    cik: &str,
    as_of: &str,
    history_start: &str,
) -> Result<Documents> {
    let value = parse::json(payload)?;
    if parse::cik(value.get("cik")).as_deref() != Some(cik) {
        return Err(Error::Source(
            "SEC submissions CIK does not match issuer".into(),
        ));
    }
    let filings = value
        .get("filings")
        .ok_or_else(|| Error::Source("SEC filings object absent".into()))?;
    let recent = filings
        .get("recent")
        .ok_or_else(|| Error::Source("SEC recent filings absent".into()))?;
    let mut selected = parse_filing_rows(recent, as_of, None, Some(history_start))?;
    let files = filings
        .get("files")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::Source("SEC historical-files list absent".into()))?;
    if files.len() > MAX_HISTORY_FILES {
        return Err(Error::Limit("SEC historical file list".into()));
    }
    let mut history_files = Vec::new();
    for file in files {
        let name = text(
            file.get("name")
                .ok_or_else(|| Error::Source("SEC historical filename absent".into()))?,
        )?;
        validate_history_filename(name, cik)?;
        let from = text(
            file.get("filingFrom")
                .ok_or_else(|| Error::Source("SEC historical filingFrom absent".into()))?,
        )?;
        let to = text(
            file.get("filingTo")
                .ok_or_else(|| Error::Source("SEC historical filingTo absent".into()))?,
        )?;
        validate_date(from)?;
        validate_date(to)?;
        if from > to {
            return Err(Error::Source(
                "SEC historical filing range is inverted".into(),
            ));
        }
        if to >= history_start && from <= as_of {
            history_files.push(HistoryFile {
                name: name.into(),
                from: from.into(),
                to: to.into(),
            });
        }
    }
    history_files.sort_by(|left, right| left.from.cmp(&right.from));
    let oldest_recent_date = selected.oldest_recent_date.clone();
    let coverage_complete = if oldest_recent_date
        .as_deref()
        .is_some_and(|date| date <= history_start)
    {
        true
    } else {
        history_coverage(history_start, oldest_recent_date.as_deref(), &history_files)?
    };
    selected.history_complete = coverage_complete && !selected.unresolved_filing_rows;
    selected.history_files = history_files;
    selected.oldest_recent_date = oldest_recent_date;
    Ok(selected)
}

pub(super) fn history_request(file: &HistoryFile, issuer_id: &str) -> Request {
    Request {
        dataset: Dataset::SecSubmissionHistory,
        subject: Some(issuer_id.into()),
        service: Service::Sec,
        endpoint: format!("submissions/{}", file.name),
        query: Vec::new(),
    }
}

pub(super) fn history(
    payload: &RawPayload,
    cik: &str,
    as_of: &str,
    history_start: &str,
) -> Result<Documents> {
    let value = parse::json(payload)?;
    if value
        .get("cik")
        .is_some_and(|value| parse::cik(Some(value)).as_deref() != Some(cik))
    {
        return Err(Error::Source(
            "SEC historical submissions CIK does not match issuer".into(),
        ));
    }
    let recent = value
        .get("filings")
        .and_then(|filings| filings.get("recent"))
        .unwrap_or(&value);
    parse_filing_rows(recent, as_of, Some(history_start), Some(history_start))
}

pub(super) fn merge(target: &mut Documents, newer: Documents) {
    if newer.proxy.as_ref().is_some_and(|candidate| {
        target
            .proxy
            .as_ref()
            .is_none_or(|current| candidate.filing_date > current.filing_date)
    }) {
        target.proxy = newer.proxy;
    }
    target.unresolved_filing_rows |= newer.unresolved_filing_rows;
    target.annual_missing_primary |= newer.annual_missing_primary;
    target.history_complete &= !newer.unresolved_filing_rows;
    target.filings.extend(newer.filings);
    target.filings.sort();
    target
        .filings
        .dedup_by(|left, right| left.accession == right.accession);
    select_annual(target);
}

/// Recover indexed 10-Q rows from the issuer's archived submissions response.
pub fn companyfacts_quarterly_filings(
    payload: &RawPayload,
    cik: &str,
    as_of: &str,
) -> Result<Vec<FilingEvidence>> {
    let documents = index(payload, cik, as_of, as_of)?;
    Ok(documents
        .filings
        .into_iter()
        .filter(|filing| {
            matches!(
                filing.form.as_str(),
                "10-Q" | "10-Q/A" | "10-QT" | "10-QT/A"
            )
        })
        .collect())
}

fn parse_filing_rows(
    rows: &Value,
    as_of: &str,
    history_start: Option<&str>,
    notice_start: Option<&str>,
) -> Result<Documents> {
    let forms = column(rows, "form")?;
    let accessions = column(rows, "accessionNumber")?;
    let dates = column(rows, "filingDate")?;
    let documents = column(rows, "primaryDocument")?;
    if forms.len() != accessions.len()
        || forms.len() != dates.len()
        || forms.len() != documents.len()
    {
        return Err(Error::Source(
            "SEC filing columns have inconsistent lengths".into(),
        ));
    }
    let mut selected = Documents {
        annual: None,
        annual_amendments: Vec::new(),
        annual_selection_issue: None,
        proxy: None,
        filings: Vec::new(),
        history_files: Vec::new(),
        history_complete: false,
        unresolved_filing_rows: false,
        annual_missing_primary: false,
        oldest_recent_date: None,
    };
    for (index, (((form, accession), date), document)) in forms
        .iter()
        .zip(accessions)
        .zip(dates)
        .zip(documents)
        .enumerate()
    {
        let form = text(form)?;
        let filing_date = text(date)?;
        validate_date(filing_date)?;
        if filing_date > as_of || history_start.is_some_and(|cutoff| filing_date < cutoff) {
            continue;
        }
        if selected
            .oldest_recent_date
            .as_deref()
            .is_none_or(|oldest| filing_date < oldest)
        {
            selected.oldest_recent_date = Some(filing_date.into());
        }
        let report_date = column_optional_text(rows, "reportDate", forms.len(), index)?;
        let items = column_optional_items(rows, forms.len(), index)?;
        let annual = annual_form_base(form).is_some();
        let proxy = form == "DEF 14A";
        let quarterly = matches!(form, "10-Q" | "10-Q/A" | "10-QT" | "10-QT/A");
        let current_report = matches!(form, "8-K" | "8-K/A");
        if current_report
            && notice_start.is_none_or(|cutoff| filing_date >= cutoff)
            && items.as_deref().is_none_or(str::is_empty)
        {
            selected.unresolved_filing_rows = true;
        }
        let non_reliance = current_report
            && items
                .as_deref()
                .is_some_and(|value| value.split(',').any(|item| item.trim() == "4.02"));
        let corporate_event_8k = current_report
            && items.as_deref().is_some_and(|value| {
                value
                    .split(',')
                    .any(|item| matches!(item.trim(), "2.01" | "2.05"))
            });
        let form10 = form == "10" || form.starts_with("10-12B") || form.starts_with("10-12G");
        if !(annual || quarterly || proxy || non_reliance || corporate_event_8k || form10) {
            continue;
        }
        if let Some(report_date) = report_date.as_deref().filter(|value| !value.is_empty()) {
            validate_date(report_date)?;
            if (annual || quarterly) && report_date > filing_date {
                return Err(Error::Source(
                    "SEC report date is later than its filing date".into(),
                ));
            }
        }
        let accession = text(accession)?;
        let primary = text(document)?;
        if primary.is_empty() {
            if annual {
                selected.annual_missing_primary = true;
            }
            if annual || quarterly || proxy {
                selected.unresolved_filing_rows = true;
            }
            continue;
        }
        validate_document(accession, primary)?;
        selected.filings.push(FilingEvidence {
            form: form.into(),
            accession: accession.into(),
            filing_date: filing_date.into(),
            report_date: report_date.filter(|value| !value.is_empty()),
            primary_document: primary.into(),
            items: items.filter(|value| !value.is_empty()),
            amended_annual: matches!(form, "10-K/A" | "10-KT/A" | "20-F/A" | "40-F/A"),
            non_reliance,
        });
        if proxy
            && selected
                .proxy
                .as_ref()
                .is_none_or(|previous| filing_date > previous.filing_date.as_str())
        {
            selected.proxy = Some(Document {
                accession: accession.into(),
                primary: primary.into(),
                filing_date: filing_date.into(),
            });
        }
    }
    selected.filings.sort();
    select_annual(&mut selected);
    Ok(selected)
}

fn annual_form_base(form: &str) -> Option<&str> {
    match form {
        "10-K" | "10-K/A" => Some("10-K"),
        "10-KT" | "10-KT/A" => Some("10-KT"),
        "20-F" | "20-F/A" => Some("20-F"),
        "40-F" | "40-F/A" => Some("40-F"),
        _ => None,
    }
}

fn select_annual(documents: &mut Documents) {
    documents.annual = None;
    documents.annual_amendments.clear();
    documents.annual_selection_issue = None;
    if documents.annual_missing_primary {
        documents.annual_selection_issue =
            Some("an annual filing row has no indexed primary document".into());
        return;
    }
    let annuals: Vec<&FilingEvidence> = documents
        .filings
        .iter()
        .filter(|filing| annual_form_base(&filing.form).is_some())
        .collect();
    if annuals.is_empty() {
        return;
    }
    let Some(latest_period) = annuals
        .iter()
        .filter_map(|filing| filing.report_date.as_deref())
        .max()
    else {
        documents.annual_selection_issue =
            Some("annual filing reporting period is unavailable".into());
        return;
    };
    let originals: Vec<&FilingEvidence> = annuals
        .iter()
        .copied()
        .filter(|filing| {
            !filing.amended_annual && filing.report_date.as_deref() == Some(latest_period)
        })
        .collect();
    if originals.len() != 1 {
        documents.annual_selection_issue = Some(if originals.is_empty() {
            "latest annual reporting period has no indexed original filing".into()
        } else {
            "latest annual reporting period has multiple indexed original filings".into()
        });
        return;
    }
    let Some(original) = originals.first().copied() else {
        documents.annual_selection_issue =
            Some("latest annual original could not be selected".into());
        return;
    };
    let original_form = annual_form_base(&original.form).unwrap_or_default();
    if annuals
        .iter()
        .any(|filing| filing.report_date.is_none() && filing.filing_date.as_str() >= latest_period)
    {
        documents.annual_selection_issue = Some(
            "an annual filing at or after the latest original has no report date; period applicability is unresolved"
                .into(),
        );
        return;
    }
    let same_period_amendments: Vec<&FilingEvidence> = annuals
        .iter()
        .copied()
        .filter(|filing| {
            filing.amended_annual && filing.report_date.as_deref() == Some(latest_period)
        })
        .collect();
    if same_period_amendments
        .iter()
        .any(|filing| annual_form_base(&filing.form) != Some(original_form))
    {
        documents.annual_selection_issue =
            Some("same-period annual amendment does not match the original form".into());
        return;
    }
    if same_period_amendments
        .iter()
        .any(|filing| filing.filing_date < original.filing_date)
    {
        documents.annual_selection_issue =
            Some("same-period annual amendment predates its indexed original".into());
        return;
    }
    if same_period_amendments.len() > MAX_ANNUAL_AMENDMENTS {
        documents.annual_selection_issue =
            Some("same-period annual amendment count exceeds the bounded capture limit".into());
        return;
    }
    documents.annual = Some(Document {
        accession: original.accession.clone(),
        primary: original.primary_document.clone(),
        filing_date: original.filing_date.clone(),
    });
    documents.annual_amendments = same_period_amendments
        .into_iter()
        .map(|filing| Document {
            accession: filing.accession.clone(),
            primary: filing.primary_document.clone(),
            filing_date: filing.filing_date.clone(),
        })
        .collect();
    documents.annual_amendments.sort_by(|left, right| {
        (&left.filing_date, &left.accession).cmp(&(&right.filing_date, &right.accession))
    });
}

fn history_coverage(
    start: &str,
    recent_start: Option<&str>,
    files: &[HistoryFile],
) -> Result<bool> {
    let Some(recent_start) = recent_start else {
        return Ok(false);
    };
    let required_through = previous_date(recent_start)?;
    let mut covered_to: Option<String> = None;
    for file in files {
        if file.to.as_str() < start {
            continue;
        }
        if covered_to.is_none() {
            if file.from.as_str() > start {
                return Ok(false);
            }
            covered_to = Some(file.to.clone());
        } else if let Some(current) = &covered_to {
            let next_day = next_date(current)?;
            if file.from.as_str() > next_day.as_str() {
                return Ok(false);
            }
            if file.to > *current {
                covered_to = Some(file.to.clone());
            }
        }
        if covered_to
            .as_deref()
            .is_some_and(|date| date >= required_through.as_str())
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn previous_date(value: &str) -> Result<String> {
    let format = time::format_description::parse_borrowed::<2>("[year]-[month]-[day]")
        .map_err(|_| Error::Invalid("SEC date format".into()))?;
    let date =
        time::Date::parse(value, &format).map_err(|_| Error::Invalid("SEC filing date".into()))?;
    date.checked_sub(time::Duration::days(1))
        .ok_or_else(|| Error::Invalid("SEC coverage date underflow".into()))?
        .format(&format)
        .map_err(|_| Error::Invalid("SEC coverage date formatting".into()))
}

fn next_date(value: &str) -> Result<String> {
    let format = time::format_description::parse_borrowed::<2>("[year]-[month]-[day]")
        .map_err(|_| Error::Invalid("SEC date format".into()))?;
    let date =
        time::Date::parse(value, &format).map_err(|_| Error::Invalid("SEC filing date".into()))?;
    date.checked_add(time::Duration::days(1))
        .ok_or_else(|| Error::Invalid("SEC coverage date overflow".into()))?
        .format(&format)
        .map_err(|_| Error::Invalid("SEC coverage date formatting".into()))
}

fn validate_history_filename(name: &str, cik: &str) -> Result<()> {
    let prefix = format!("CIK{cik}-submissions-");
    if !name.starts_with(&prefix)
        || !name.ends_with(".json")
        || name.len() > 128
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.'))
    {
        return Err(Error::Source(
            "invalid SEC historical submissions filename".into(),
        ));
    }
    Ok(())
}

fn column_optional_text(
    recent: &Value,
    name: &str,
    expected: usize,
    index: usize,
) -> Result<Option<String>> {
    let Some(values) = recent.get(name).and_then(Value::as_array) else {
        return Ok(None);
    };
    if values.len() != expected {
        return Err(Error::Source(format!(
            "SEC column {name} has inconsistent length"
        )));
    }
    let value = values
        .get(index)
        .ok_or_else(|| Error::Source(format!("SEC column {name} row absent")))?;
    match value {
        Value::Null => Ok(None),
        Value::String(text) if text.len() <= 256 && !text.chars().any(char::is_control) => {
            Ok(Some(text.clone()))
        }
        _ => Err(Error::Source(format!(
            "SEC column {name} has invalid value"
        ))),
    }
}

fn column_optional_items(recent: &Value, expected: usize, index: usize) -> Result<Option<String>> {
    let Some(values) = recent.get("items").and_then(Value::as_array) else {
        return Ok(None);
    };
    if values.len() != expected {
        return Err(Error::Source(
            "SEC column items has inconsistent length".into(),
        ));
    }
    let value = values
        .get(index)
        .ok_or_else(|| Error::Source("SEC column items row absent".into()))?;
    match value {
        Value::Null => Ok(None),
        Value::String(text) => {
            if text.len() > 256 || text.chars().any(char::is_control) {
                return Err(Error::Source("SEC column items has invalid value".into()));
            }
            let trimmed = text.trim();
            Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()))
        }
        Value::Array(arr) => {
            let mut joined = Vec::new();
            for item in arr.iter().take(64) {
                if let Some(s) = item.as_str() {
                    if s.len() > 32 || s.chars().any(char::is_control) {
                        return Err(Error::Source("SEC column items has invalid value".into()));
                    }
                    let trimmed = s.trim();
                    if !trimmed.is_empty() {
                        joined.push(trimmed);
                    }
                }
            }
            Ok((!joined.is_empty()).then(|| joined.join(",")))
        }
        _ => Err(Error::Source("SEC column items has invalid value".into())),
    }
}

pub(super) fn request(
    document: &Document,
    dataset: Dataset,
    issuer_id: &str,
    cik: &str,
) -> Result<Request> {
    validate_document(&document.accession, &document.primary)?;
    let cik_path = cik.trim_start_matches('0');
    if cik_path.is_empty() || cik.len() != 10 || !cik.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(Error::Invalid(
            "SEC archive requires a validated CIK".into(),
        ));
    }
    let accession = document.accession.replace('-', "");
    Ok(Request {
        dataset,
        subject: Some(issuer_id.into()),
        service: Service::Sec,
        endpoint: format!(
            "Archives/edgar/data/{cik_path}/{accession}/{}",
            document.primary
        ),
        query: Vec::new(),
    })
}

/// Binds a captured proxy source to a unique SEC filing index row.
pub fn proxy_filing_for_source<'a>(
    source: &str,
    cik: Option<&str>,
    filings: &'a [FilingEvidence],
) -> Option<&'a FilingEvidence> {
    let cik = cik?.trim_start_matches('0');
    if cik.is_empty() {
        return None;
    }
    let source = source.strip_prefix("synthetic:").unwrap_or(source);
    let archive = source.strip_prefix("sec/Archives/edgar/data/")?;
    let (source_cik, document_path) = archive.split_once('/')?;
    let (accession, document) = document_path.split_once('/')?;
    if source_cik != cik || document.contains('/') {
        return None;
    }
    let mut matches = filings.iter().filter(|filing| {
        filing.form == "DEF 14A"
            && filing.primary_document == document
            && filing
                .accession
                .bytes()
                .filter(|byte| *byte != b'-')
                .eq(accession.bytes())
    });
    let filing = matches.next()?;
    matches.next().is_none().then_some(filing)
}

fn column<'a>(value: &'a Value, name: &str) -> Result<&'a [Value]> {
    let column = value
        .get(name)
        .and_then(Value::as_array)
        .ok_or_else(|| Error::Source(format!("SEC column {name} missing")))?;
    if column.len() > MAX_RECENT_FILINGS {
        return Err(Error::Limit("SEC recent filing count".into()));
    }
    Ok(column)
}

fn text(value: &Value) -> Result<&str> {
    let text = value
        .as_str()
        .ok_or_else(|| Error::Source("SEC column value is not text".into()))?;
    if text.len() > 256 || text.chars().any(char::is_control) {
        return Err(Error::Source("SEC column text exceeds bounds".into()));
    }
    Ok(text)
}

fn validate_document(accession: &str, document: &str) -> Result<()> {
    if accession.len() != 20
        || accession.get(10..11) != Some("-")
        || accession.get(13..14) != Some("-")
        || !accession.bytes().enumerate().all(|(index, byte)| {
            if index == 10 || index == 13 {
                byte == b'-'
            } else {
                byte.is_ascii_digit()
            }
        })
    {
        return Err(Error::Source("invalid SEC accession number".into()));
    }
    let segment_valid = |segment: &str| {
        !segment.is_empty()
            && !matches!(segment, "." | "..")
            && segment
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
    };
    let mut segments = 0_usize;
    if document.len() > 128
        || !document.split('/').all(|segment| {
            segments = segments.saturating_add(1);
            segments <= 2 && segment_valid(segment)
        })
    {
        return Err(Error::Source(format!(
            "invalid SEC primary document name {:?}",
            document.chars().take(64).collect::<String>()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod ticker_map_tests {
    use crate::model::{Dataset, RawPayload};

    use super::{
        FilingEvidence, MAX_RECENT_FILINGS, TickerResolution, column, proxy_filing_for_source,
        resolve_ticker, ticker_map,
    };

    #[test]
    fn proxy_source_is_bound_to_its_exact_indexed_document() {
        let first = FilingEvidence {
            form: "DEF 14A".into(),
            accession: "0000000001-26-000010".into(),
            filing_date: "2026-02-01".into(),
            report_date: None,
            primary_document: "first.htm".into(),
            items: None,
            amended_annual: false,
            non_reliance: false,
        };
        let second = FilingEvidence {
            accession: "0000000001-26-000020".into(),
            primary_document: "second.htm".into(),
            ..first.clone()
        };
        let filings = [first.clone(), second];
        let source = "sec/Archives/edgar/data/1/000000000126000010/first.htm";
        let cik = Some("0000000001");
        assert_eq!(proxy_filing_for_source(source, cik, &filings), Some(&first));
        let fixture_source = format!("synthetic:{source}");
        assert_eq!(
            proxy_filing_for_source(&fixture_source, cik, &filings),
            Some(&first)
        );
        assert!(proxy_filing_for_source(source, Some("0000000002"), &filings).is_none());
        assert!(
            proxy_filing_for_source(
                "sec/Archives/edgar/data/1/000000000126000010/second.htm",
                cik,
                &filings
            )
            .is_none()
        );
        assert!(proxy_filing_for_source(source, cik, &[first.clone(), first]).is_none());
    }

    #[test]
    fn recent_filing_columns_accept_the_observed_bounded_size() {
        let accepted = serde_json::Value::Array(vec![serde_json::Value::Null; MAX_RECENT_FILINGS]);
        let rejected = serde_json::Value::Array(vec![
            serde_json::Value::Null;
            MAX_RECENT_FILINGS.saturating_add(1)
        ]);

        assert!(column(&serde_json::json!({"rows": accepted}), "rows").is_ok());
        assert!(matches!(
            column(&serde_json::json!({"rows": rejected}), "rows"),
            Err(crate::error::Error::Limit(_))
        ));
    }

    #[test]
    fn class_punctuation_maps_only_through_a_unique_sec_symbol() {
        let bytes = br#"{"0":{"cik_str":1067983,"ticker":"BRK-B","title":"Berkshire Hathaway Inc."},"1":{"cik_str":1234567,"ticker":"DUP","title":"One"},"2":{"cik_str":7654321,"ticker":"DUP","title":"Two"}}"#;
        let payload = RawPayload::new(
            "sec/files/company_tickers.json",
            Dataset::SecTickerMap,
            None,
            "2026-12-03T00:00:00Z",
            bytes.to_vec(),
        );
        assert!(payload.is_ok());
        let Some(payload) = payload.ok() else {
            return;
        };
        let map = ticker_map(&payload);
        assert!(map.is_ok());
        let Some(map) = map.ok() else {
            return;
        };
        assert!(matches!(
            resolve_ticker(&map, "BRK.B"),
            TickerResolution::Found { cik, source_symbol, source_index }
                if cik == "0001067983" && source_symbol == "BRK-B" && source_index == "0"
        ));
        assert!(matches!(
            resolve_ticker(&map, "DUP"),
            TickerResolution::Ambiguous
        ));
        assert!(matches!(
            resolve_ticker(&map, "NONE"),
            TickerResolution::Missing
        ));
    }
}

#[cfg(test)]
mod annual_selection_tests {
    use crate::model::FilingEvidence;

    use super::{Documents, select_annual};

    fn filing(form: &str, accession: &str, filed: &str, period: Option<&str>) -> FilingEvidence {
        FilingEvidence {
            form: form.into(),
            accession: accession.into(),
            filing_date: filed.into(),
            report_date: period.map(str::to_owned),
            primary_document: "annual.htm".into(),
            items: None,
            amended_annual: form.ends_with("/A"),
            non_reliance: false,
        }
    }

    fn documents(filings: Vec<FilingEvidence>) -> Documents {
        Documents {
            annual: None,
            annual_amendments: Vec::new(),
            annual_selection_issue: None,
            proxy: None,
            filings,
            history_files: Vec::new(),
            history_complete: false,
            unresolved_filing_rows: false,
            annual_missing_primary: false,
            oldest_recent_date: None,
        }
    }

    #[test]
    fn same_day_original_and_amendment_pair_selects_original_body() {
        let mut indexed = documents(vec![
            filing(
                "10-K",
                "0000002488-26-000018",
                "2026-02-04",
                Some("2025-12-27"),
            ),
            filing(
                "10-K/A",
                "0000002488-26-000021",
                "2026-02-04",
                Some("2025-12-27"),
            ),
        ]);
        select_annual(&mut indexed);
        assert_eq!(
            indexed.annual.as_ref().map(|doc| doc.accession.as_str()),
            Some("0000002488-26-000018")
        );
        assert_eq!(indexed.annual_amendments.len(), 1);
        assert_eq!(
            indexed.annual_amendments[0].accession,
            "0000002488-26-000021"
        );
        assert!(indexed.annual_selection_issue.is_none());
    }

    #[test]
    fn older_period_amendment_filed_later_does_not_displace_newer_original() {
        let mut indexed = documents(vec![
            filing("10-K", "issuer-1", "2026-02-01", Some("2025-12-31")),
            filing("10-K/A", "issuer-2", "2026-03-01", Some("2024-12-31")),
        ]);
        select_annual(&mut indexed);
        assert_eq!(
            indexed.annual.as_ref().map(|doc| doc.accession.as_str()),
            Some("issuer-1")
        );
        assert!(indexed.annual_amendments.is_empty());
        assert!(indexed.annual_selection_issue.is_none());
    }

    #[test]
    fn annual_row_without_primary_document_fails_closed_instead_of_selecting_a_prior_year() {
        let mut indexed = documents(vec![filing(
            "10-K",
            "issuer-1",
            "2025-02-01",
            Some("2024-12-31"),
        )]);
        indexed.annual_missing_primary = true;
        select_annual(&mut indexed);
        assert!(indexed.annual.is_none());
        assert!(indexed.annual_selection_issue.is_some());
    }

    #[test]
    fn transition_report_is_the_latest_annual_period() {
        let mut indexed = documents(vec![
            filing("10-K", "issuer-1", "2025-02-01", Some("2024-12-31")),
            filing("10-KT", "issuer-2", "2025-09-01", Some("2025-06-30")),
        ]);
        select_annual(&mut indexed);
        assert_eq!(
            indexed.annual.as_ref().map(|doc| doc.accession.as_str()),
            Some("issuer-2")
        );
        assert!(indexed.annual_selection_issue.is_none());
    }

    #[test]
    fn missing_or_ambiguous_latest_original_fails_closed() {
        let cases = [
            vec![
                filing("10-K", "old", "2025-02-01", Some("2024-12-31")),
                filing("10-K/A", "new-amendment", "2026-02-01", Some("2025-12-31")),
            ],
            vec![
                filing("10-K", "one", "2026-02-01", Some("2025-12-31")),
                filing("10-K", "two", "2026-02-02", Some("2025-12-31")),
            ],
        ];
        for rows in cases {
            let mut indexed = documents(rows);
            select_annual(&mut indexed);
            assert!(indexed.annual.is_none());
            assert!(indexed.annual_selection_issue.is_some());
        }
    }

    #[test]
    fn later_undated_annual_blocks_older_known_period() {
        let mut indexed = documents(vec![
            filing("10-K", "known", "2026-02-01", Some("2025-12-31")),
            filing("10-K/A", "unknown", "2026-03-01", None),
        ]);
        select_annual(&mut indexed);
        assert!(indexed.annual.is_none());
        assert!(indexed.annual_selection_issue.is_some());
    }

    #[test]
    fn undated_filing_after_report_period_blocks_later_filed_known_original() {
        let mut indexed = documents(vec![
            filing("10-K", "late-original", "2026-02-01", Some("2024-12-31")),
            filing("10-K", "undated", "2025-10-01", None),
        ]);
        select_annual(&mut indexed);
        assert!(indexed.annual.is_none());
        assert!(indexed.annual_selection_issue.is_some());
    }

    #[test]
    fn same_period_amendment_before_original_is_rejected() {
        let mut indexed = documents(vec![
            filing("10-K/A", "amendment", "2026-01-31", Some("2025-12-31")),
            filing("10-K", "original", "2026-02-01", Some("2025-12-31")),
        ]);
        select_annual(&mut indexed);
        assert!(indexed.annual.is_none());
        assert!(indexed.annual_selection_issue.is_some());
    }

    #[test]
    fn annual_report_date_after_filing_date_is_rejected() {
        let rows = serde_json::json!({
            "form": ["10-K"],
            "accessionNumber": ["0000000001-26-000001"],
            "filingDate": ["2026-02-01"],
            "reportDate": ["2026-12-31"],
            "primaryDocument": ["annual.htm"]
        });
        assert!(matches!(
            super::parse_filing_rows(&rows, "2026-12-03", None, None),
            Err(crate::error::Error::Source(_))
        ));
    }
}

#[cfg(test)]
mod current_report_tests {
    use crate::model::{Dataset, RawPayload};

    use super::index;

    fn submissions(form: &str, items: serde_json::Value) -> crate::error::Result<RawPayload> {
        let json = serde_json::json!({
            "cik": 1,
            "filings": {
                "recent": {
                    "form": [form],
                    "accessionNumber": ["0000000001-26-000001"],
                    "filingDate": ["2025-01-01"],
                    "primaryDocument": ["notice.htm"],
                    "reportDate": [""],
                    "items": [items]
                },
                "files": []
            }
        });
        RawPayload::new(
            "sec:submissions",
            Dataset::SecSubmissions,
            Some("cik:0000000001".into()),
            "2026-01-02T00:00:00Z",
            serde_json::to_vec(&json)?,
        )
    }

    #[test]
    fn missing_current_report_items_prevents_history_certification() -> crate::error::Result<()> {
        let payload = submissions("8-K", serde_json::Value::Null)?;
        let indexed = index(&payload, "0000000001", "2026-01-02", "2025-01-01")?;
        assert!(!indexed.history_complete);
        Ok(())
    }

    #[test]
    fn amended_current_report_item_402_is_retained() -> crate::error::Result<()> {
        let payload = submissions("8-K/A", serde_json::Value::String("4.02".into()))?;
        let indexed = index(&payload, "0000000001", "2026-01-02", "2025-01-01")?;
        assert!(indexed.filings.iter().any(|filing| filing.non_reliance));
        Ok(())
    }
}

#[cfg(test)]
mod document_name_tests {
    use super::validate_document;

    const ACCESSION: &str = "0000320193-26-000026";

    #[test]
    fn one_stylesheet_subdirectory_is_accepted_and_traversal_is_not() {
        assert!(validate_document(ACCESSION, "aapl-20260926.htm").is_ok());
        assert!(validate_document(ACCESSION, "xslF345X05/doc4.xml").is_ok());
        for bad in [
            "",
            "/doc.xml",
            "doc.xml/",
            "a//b.xml",
            "../doc.xml",
            "a/../b.xml",
            "a/b/c.xml",
            "a\\b.xml",
        ] {
            assert!(validate_document(ACCESSION, bad).is_err(), "{bad}");
        }
    }
}

#[cfg(test)]
mod history_coverage_tests {
    use super::{HistoryFile, history_coverage};
    use crate::error::Result;

    fn file(from: &str, to: &str) -> HistoryFile {
        HistoryFile {
            name: format!("{from}-{to}.json"),
            from: from.into(),
            to: to.into(),
        }
    }

    #[test]
    fn history_must_reach_the_day_before_recent_filings_without_gaps() -> Result<()> {
        let short = [
            file("2000-01-01", "2010-01-01"),
            file("2010-01-02", "2020-06-01"),
        ];
        assert!(!history_coverage("2000-01-01", Some("2021-01-01"), &short)?);
        let gapped = [
            file("2000-01-01", "2010-01-01"),
            file("2010-01-03", "2030-01-01"),
        ];
        assert!(!history_coverage(
            "2000-01-01",
            Some("2021-01-01"),
            &gapped
        )?);
        let contiguous = [
            file("2000-01-01", "2010-01-01"),
            file("2010-01-02", "2030-01-01"),
        ];
        assert!(history_coverage(
            "2000-01-01",
            Some("2021-01-01"),
            &contiguous
        )?);
        Ok(())
    }
}
