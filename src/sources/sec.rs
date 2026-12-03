//! SEC source collection only; filing sections and research are later slices.
//!
//! Submissions: <https://data.sec.gov/submissions/CIK##########.json>, documented
//! at <https://www.sec.gov/search-filings/edgar-application-programming-interfaces>.
//! Primary documents: <https://www.sec.gov/Archives/edgar/data/{cik}/{accession_without_dashes}/{primaryDocument}>,
//! documented at <https://www.sec.gov/search-filings/edgar-search-assistance/accessing-edgar-data>.

use serde_json::Value;

use crate::error::{Error, Result};
use crate::model::{Dataset, Gap, RawPayload, validate_date};

use super::parse::{self, add_gap};
use super::transport::{Request, Service};

const MAX_RECENT_FILINGS: usize = 5_000;
const MAX_HISTORY_FILES: usize = 1_000;

pub(super) struct Document {
    accession: String,
    primary: String,
    filing_date: String,
}

pub(super) struct Documents {
    pub annual: Option<Document>,
    pub proxy: Option<Document>,
}

pub(super) fn index(
    payload: &RawPayload,
    issuer_id: &str,
    cik: &str,
    as_of: &str,
    gaps: &mut Vec<Gap>,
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
    let forms = column(recent, "form")?;
    let accessions = column(recent, "accessionNumber")?;
    let dates = column(recent, "filingDate")?;
    let documents = column(recent, "primaryDocument")?;
    if forms.len() != accessions.len()
        || forms.len() != dates.len()
        || forms.len() != documents.len()
    {
        return Err(Error::Source(
            "SEC recent filing columns have inconsistent lengths".into(),
        ));
    }
    let mut selected = Documents {
        annual: None,
        proxy: None,
    };
    for (((form, accession), date), document) in
        forms.iter().zip(accessions).zip(dates).zip(documents)
    {
        let form = text(form)?;
        let filing_date = text(date)?;
        validate_date(filing_date)?;
        if filing_date > as_of {
            continue;
        }
        let slot = match form {
            "10-K" | "20-F" | "40-F" => &mut selected.annual,
            "DEF 14A" => &mut selected.proxy,
            _ => continue,
        };
        if slot
            .as_ref()
            .is_none_or(|previous| filing_date > previous.filing_date.as_str())
        {
            let accession = text(accession)?;
            let primary = text(document)?;
            validate_document(accession, primary)?;
            *slot = Some(Document {
                accession: accession.into(),
                primary: primary.into(),
                filing_date: filing_date.into(),
            });
        }
    }
    let files = filings
        .get("files")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::Source("SEC historical-files list absent".into()))?;
    if files.len() > MAX_HISTORY_FILES {
        return Err(Error::Limit("SEC historical file list".into()));
    }
    add_gap(
        gaps,
        Some(issuer_id),
        Dataset::SecSubmissions,
        "historical_submissions_not_collected",
        format!(
            "only current submissions JSON collected; {} older submission files are not fetched; five-year filing coverage unverified",
            files.len()
        ),
    )?;
    add_gap(
        gaps,
        Some(issuer_id),
        Dataset::SecSubmissions,
        "non_reliance_classification_not_implemented",
        "8-K item 4.02/non-reliance and amended-annual classification are not implemented; raw recent index retained",
    )?;
    Ok(selected)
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
    if document.is_empty()
        || document.len() > 128
        || matches!(document, "." | "..")
        || !document
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
    {
        return Err(Error::Source("invalid SEC primary document name".into()));
    }
    Ok(())
}
