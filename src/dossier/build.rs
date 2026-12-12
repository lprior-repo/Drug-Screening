//! Assembles parsed filings into a deterministic dossier.
use sha2::{Digest, Sha256};

use super::capital::capital_findings;
use super::ixbrl::parse_ixbrl;
use super::sections::{SectionForm, extract_sections};
use super::types::{DOSSIER_SCHEMA_VERSION, Dossier, DossierFiling, FilingMeta};
use crate::error::Result;

/// Parses one fetched filing document. Section and iXBRL failures are recorded
/// in `parse_notes` and never discard the half that did parse.
pub fn build_filing(meta: FilingMeta, bytes: &[u8], cik: &str) -> DossierFiling {
    let mut parse_notes = Vec::new();
    let form = if meta.form == "10-Q" {
        SectionForm::TenQ
    } else {
        SectionForm::TenK
    };
    let sections = extract_sections(bytes, form).unwrap_or_else(|error| {
        parse_notes.push(format!("sections: {error}"));
        Vec::new()
    });
    let (fact_count, context_count, capital) = match parse_ixbrl(bytes) {
        Ok(document) => {
            if document.facts.is_empty() {
                parse_notes.push(
                    "ixbrl: document carries no inline XBRL facts; capital items need another source"
                        .into(),
                );
            }
            if document.truncated {
                parse_notes.push("ixbrl: parsing stopped at a safety bound".into());
            }
            (
                document.facts.len(),
                document.contexts.len(),
                Some(capital_findings(&document, cik)),
            )
        }
        Err(error) => {
            parse_notes.push(format!("ixbrl: {error}"));
            (0, 0, None)
        }
    };
    DossierFiling {
        meta,
        source_sha256: hex(&Sha256::digest(bytes)),
        byte_len: bytes.len(),
        sections,
        fact_count,
        context_count,
        capital,
        parse_notes,
    }
}

/// Orders filings by `(form, filing_date, accession)` so output is stable.
pub fn assemble(
    ticker: &str,
    cik: &str,
    issuer_id: &str,
    mut filings: Vec<DossierFiling>,
) -> Dossier {
    filings.sort_by(|left, right| {
        (
            &left.meta.form,
            &left.meta.filing_date,
            &left.meta.accession,
        )
            .cmp(&(
                &right.meta.form,
                &right.meta.filing_date,
                &right.meta.accession,
            ))
    });
    Dossier {
        schema_version: DOSSIER_SCHEMA_VERSION,
        ticker: ticker.into(),
        cik: cik.into(),
        issuer_id: issuer_id.into(),
        filings,
    }
}

pub fn render_json(dossier: &Dossier) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec_pretty(dossier)?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn hex(digest: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(digest.len().saturating_mul(2));
    for byte in digest {
        out.push(char::from(
            DIGITS.get(usize::from(byte >> 4)).copied().unwrap_or(b'0'),
        ));
        out.push(char::from(
            DIGITS
                .get(usize::from(byte & 0x0f))
                .copied()
                .unwrap_or(b'0'),
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const CIK: &str = "0000001234";

    fn meta(form: &str, date: &str, accession: &str) -> FilingMeta {
        FilingMeta {
            form: form.into(),
            accession: accession.into(),
            filing_date: date.into(),
            report_date: None,
            primary_document: "doc.htm".into(),
            url: format!("https://www.sec.gov/Archives/edgar/data/1234/{accession}/doc.htm"),
        }
    }

    fn annual_document() -> Vec<u8> {
        let body =
            "Business overview text that is comfortably longer than the minimum section length.";
        format!(
            r#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:ix="http://www.xbrl.org/2013/inlineXBRL" xmlns:xbrli="http://www.xbrl.org/2003/instance"><body>
<ix:header><ix:resources>
<xbrli:context id="c1"><xbrli:entity><xbrli:identifier scheme="http://www.sec.gov/CIK">0000001234</xbrli:identifier></xbrli:entity><xbrli:period><xbrli:instant>2025-12-31</xbrli:instant></xbrli:period></xbrli:context>
<xbrli:unit id="usd"><xbrli:measure>iso4217:USD</xbrli:measure></xbrli:unit>
</ix:resources></ix:header>
<p>Item 1. Business</p><p>{body}</p>
<p>Item 1A. Risk Factors</p><p>Risk text that is also comfortably longer than the minimum section length.</p>
<p>Total assets <ix:nonFraction name="us-gaap:Assets" contextRef="c1" unitRef="usd" decimals="-6" scale="6">1,000</ix:nonFraction></p>
<p>Cash <ix:nonFraction name="us-gaap:CashAndCashEquivalentsAtCarryingValue" contextRef="c1" unitRef="usd" decimals="-6" scale="6">250</ix:nonFraction></p>
</body></html>"#
        )
        .into_bytes()
    }

    #[test]
    fn filing_combines_sections_facts_and_hash() {
        let bytes = annual_document();
        let filing = build_filing(
            meta("10-K", "2026-02-20", "0000001234-26-000002"),
            &bytes,
            CIK,
        );
        assert!(filing.parse_notes.is_empty(), "{:?}", filing.parse_notes);
        let items: Vec<&str> = filing.sections.iter().map(|s| s.item.as_str()).collect();
        assert_eq!(items, vec!["1", "1A"]);
        assert_eq!(filing.fact_count, 2);
        assert_eq!(filing.context_count, 1);
        assert_eq!(filing.byte_len, bytes.len());
        assert_eq!(filing.source_sha256, hex(&Sha256::digest(&bytes)));
        let capital = filing.capital.as_ref();
        assert_eq!(
            capital
                .and_then(|c| c.cash.as_ref())
                .map(|c| c.amount.to_string()),
            Some("250000000".to_owned())
        );
    }

    #[test]
    fn unparsable_document_is_recorded_not_fatal() {
        let filing = build_filing(
            meta("10-K", "2026-02-20", "0000001234-26-000002"),
            b"<html><p>unclosed",
            CIK,
        );
        assert!(filing.sections.is_empty());
        assert!(filing.capital.is_none());
        assert!(
            filing
                .parse_notes
                .iter()
                .any(|note| note.starts_with("ixbrl:")),
            "{:?}",
            filing.parse_notes
        );
    }

    #[test]
    fn assembly_orders_filings_and_rendering_is_deterministic() -> Result<()> {
        let bytes = annual_document();
        let later = build_filing(
            meta("10-Q", "2026-05-01", "0000001234-26-000009"),
            &bytes,
            CIK,
        );
        let earlier = build_filing(
            meta("10-K", "2026-02-20", "0000001234-26-000002"),
            &bytes,
            CIK,
        );
        let left = assemble(
            "T",
            CIK,
            "cik:0000001234",
            vec![later.clone(), earlier.clone()],
        );
        let right = assemble("T", CIK, "cik:0000001234", vec![earlier, later]);
        let forms: Vec<&str> = left.filings.iter().map(|f| f.meta.form.as_str()).collect();
        assert_eq!(forms, vec!["10-K", "10-Q"]);
        assert_eq!(render_json(&left)?, render_json(&right)?);
        Ok(())
    }

    #[test]
    fn well_formed_document_without_inline_xbrl_says_so() {
        let filing = build_filing(
            meta("10-K", "2026-02-20", "0000001234-26-000003"),
            b"<html><body><p>Item 1. Business<br>text</p></body></html>",
            CIK,
        );
        assert_eq!(filing.fact_count, 0);
        assert!(
            filing
                .parse_notes
                .iter()
                .any(|note| note.contains("no inline XBRL")),
            "{:?}",
            filing.parse_notes
        );
    }
}
