//! Picks the filings a dossier is built from out of an SEC submissions document.
//!
//! Rule: the latest 10-K filed on or before `as_of`, plus the latest 10-Q filed
//! on or before `as_of` and strictly after that 10-K. Only the submissions
//! `recent` window is consulted; an issuer whose latest 10-K is older than that
//! window yields no annual filing rather than a guess.
use serde_json::Value;

use super::types::FilingMeta;
use crate::error::{Error, Result};

const MAX_ROWS: usize = 20_000;

/// Selects the annual and quarterly filings for `cik` (10 digits, zero padded).
pub fn select_filings(submissions: &[u8], cik: &str, as_of: &str) -> Result<Vec<FilingMeta>> {
    let value: Value = serde_json::from_slice(submissions)?;
    let reported = value
        .get("cik")
        .and_then(|cik| match cik {
            Value::String(text) => Some(text.trim_start_matches('0').to_owned()),
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        })
        .ok_or_else(|| Error::Source("SEC submissions CIK absent".into()))?;
    let expected = cik.trim_start_matches('0');
    if reported != expected || expected.is_empty() {
        return Err(Error::Source(
            "SEC submissions CIK does not match the requested issuer".into(),
        ));
    }
    let recent = value
        .get("filings")
        .and_then(|filings| filings.get("recent"))
        .ok_or_else(|| Error::Source("SEC recent filings absent".into()))?;
    let column = |name: &str| -> Result<Vec<&str>> {
        let cells = recent
            .get(name)
            .and_then(Value::as_array)
            .ok_or_else(|| Error::Source(format!("SEC recent filings column {name} absent")))?;
        Ok(cells
            .iter()
            .map(|cell| cell.as_str().unwrap_or(""))
            .collect())
    };
    let forms = column("form")?;
    let accessions = column("accessionNumber")?;
    let filed = column("filingDate")?;
    let primary = column("primaryDocument")?;
    let reports = column("reportDate")?;
    if forms.len() > MAX_ROWS
        || [accessions.len(), filed.len(), primary.len(), reports.len()]
            .iter()
            .any(|len| *len != forms.len())
    {
        return Err(Error::Source(
            "SEC recent filings columns are inconsistent or oversized".into(),
        ));
    }
    let mut annual: Option<FilingMeta> = None;
    let mut quarterly: Option<FilingMeta> = None;
    for index in 0..forms.len() {
        let (Some(form), Some(accession), Some(date), Some(document), Some(report)) = (
            forms.get(index),
            accessions.get(index),
            filed.get(index),
            primary.get(index),
            reports.get(index),
        ) else {
            continue;
        };
        if *date > as_of || !valid_date(date) || !valid_accession(accession) {
            continue;
        }
        let slot = match *form {
            "10-K" => &mut annual,
            "10-Q" => &mut quarterly,
            _ => continue,
        };
        if slot
            .as_ref()
            .is_some_and(|best| best.filing_date.as_str() >= *date)
        {
            continue;
        }
        if !valid_document_name(document) {
            continue;
        }
        *slot = Some(FilingMeta {
            form: (*form).to_owned(),
            accession: (*accession).to_owned(),
            filing_date: (*date).to_owned(),
            report_date: valid_date(report).then(|| (*report).to_owned()),
            primary_document: (*document).to_owned(),
            url: archive_url(expected, accession, document),
        });
    }
    let mut selected = Vec::new();
    let annual_date = annual.as_ref().map(|filing| filing.filing_date.clone());
    if let Some(filing) = annual {
        selected.push(filing);
    }
    if let Some(filing) = quarterly
        && annual_date
            .as_deref()
            .is_none_or(|date| filing.filing_date.as_str() > date)
    {
        selected.push(filing);
    }
    Ok(selected)
}

fn archive_url(cik_digits: &str, accession: &str, document: &str) -> String {
    format!(
        "https://www.sec.gov/Archives/edgar/data/{cik_digits}/{}/{document}",
        accession.replace('-', "")
    )
}

fn valid_date(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 10
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            4 | 7 => *byte == b'-',
            _ => byte.is_ascii_digit(),
        })
}

fn valid_accession(text: &str) -> bool {
    let parts: Vec<&str> = text.split('-').collect();
    matches!(parts.as_slice(), [a, b, c]
        if a.len() == 10 && b.len() == 2 && c.len() == 6
            && [a, b, c].iter().all(|part| part.bytes().all(|byte| byte.is_ascii_digit())))
}

fn valid_document_name(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 200
        && !text.starts_with('.')
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn submissions(rows: &[(&str, &str, &str, &str)]) -> Vec<u8> {
        let col = |pick: fn(&(&str, &str, &str, &str)) -> String| {
            rows.iter().map(pick).collect::<Vec<_>>()
        };
        serde_json::json!({
            "cik": "0000001234",
            "filings": { "recent": {
                "form": col(|r| r.0.into()),
                "accessionNumber": col(|r| r.1.into()),
                "filingDate": col(|r| r.2.into()),
                "reportDate": col(|r| r.2.into()),
                "primaryDocument": col(|r| r.3.into()),
            }}
        })
        .to_string()
        .into_bytes()
    }

    #[test]
    fn picks_latest_annual_and_only_a_newer_quarter() -> Result<()> {
        let data = submissions(&[
            ("10-Q", "0000001234-26-000009", "2026-05-01", "q1.htm"),
            ("10-K", "0000001234-26-000002", "2026-02-20", "k26.htm"),
            ("10-Q", "0000001234-25-000050", "2025-11-01", "q3old.htm"),
            ("10-K", "0000001234-25-000001", "2025-02-20", "k25.htm"),
        ]);
        let chosen = select_filings(&data, "0000001234", "2026-12-10")?;
        let docs: Vec<&str> = chosen.iter().map(|f| f.primary_document.as_str()).collect();
        assert_eq!(docs, vec!["k26.htm", "q1.htm"]);
        let older = select_filings(&data, "0000001234", "2026-03-01")?;
        let docs: Vec<&str> = older.iter().map(|f| f.primary_document.as_str()).collect();
        assert_eq!(
            docs,
            vec!["k26.htm"],
            "the later 10-Q is after as_of; the 2025 one predates the 10-K"
        );
        Ok(())
    }

    #[test]
    fn builds_archive_url_and_rejects_unsafe_names_and_wrong_cik() -> Result<()> {
        let data = submissions(&[
            ("10-K", "0000001234-26-000002", "2026-02-20", "../evil.htm"),
            ("10-K", "0000001234-26-000003", "2026-02-19", "good.htm"),
        ]);
        let chosen = select_filings(&data, "0000001234", "2026-12-10")?;
        let urls: Vec<&str> = chosen.iter().map(|f| f.url.as_str()).collect();
        assert_eq!(
            urls,
            vec!["https://www.sec.gov/Archives/edgar/data/1234/000000123426000003/good.htm"]
        );
        assert!(select_filings(&data, "0000009999", "2026-12-10").is_err());
        Ok(())
    }
}
