//! Dated consolidated financing facts with filing labels and inline locations.
use super::{
    balance_html::{BalanceRow, issuer_instant_contexts, monetary_units, table_rows},
    documents::FilingDocument,
};

const NOTE_CONCEPTS: &[&str] = &[
    "DebtLongTermAndShortTermCombinedAmountNet",
    "DebtLongtermAndShorttermCombinedAmount",
    "DebtAndCapitalLeaseObligations",
    "LongTermDebt",
    "ShortTermBorrowings",
    "FinanceLeaseLiability",
];

pub(super) struct DatedNoteRows(Vec<BalanceRow>);

impl DatedNoteRows {
    pub(super) fn extract(
        document: &FilingDocument<'_>,
        end: &str,
        currency: &str,
    ) -> Option<Self> {
        let contexts = issuer_instant_contexts(document.html, &document.issuer_cik, end);
        if contexts.is_empty() {
            return None;
        }
        let units = monetary_units(document.html);
        let rows = document
            .html
            .split("</tr>")
            .filter_map(|chunk| {
                let (_, row) = chunk.rsplit_once("<tr")?;
                if !row.contains("<ix:nonFraction")
                    || !NOTE_CONCEPTS.iter().any(|concept| row.contains(concept))
                {
                    return None;
                }
                let (row_currency, rows) = table_rows(row, &contexts, &units, &document.hash)?;
                (row_currency == currency).then_some(rows)
            })
            .flatten()
            .collect();
        Some(Self(rows))
    }

    /// The current period can repeat in several tables. Competing values
    /// for the same labeled and scoped fact prevent using any of them.
    pub(super) fn unique(&self, concepts: &[&str], labels: &[&str]) -> Option<&BalanceRow> {
        let mut candidates = self.0.iter().filter(|row| {
            concepts.contains(&row.tag.as_str()) && labels.contains(&note_label(&row.label))
        });
        let first = candidates.next()?;
        candidates
            .all(|row| row.amount == first.amount)
            .then_some(first)
    }
}

fn note_label(label: &str) -> &str {
    let label = label.split_once('(').map_or(label, |(label, _)| label);
    label.trim_end_matches(|c: char| c.is_ascii_digit() || c == ':' || c.is_whitespace())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Dataset, FilingEvidence, RawPayload};
    use crate::sources::companyfacts::documents::filing_documents;
    use rust_decimal::Decimal;

    #[test]
    fn debt_notes_require_a_consolidated_current_context_and_agreeing_amounts()
    -> crate::error::Result<()> {
        let html = r#"
        <xbrli:context id="now"><xbrli:identifier scheme="sec">123</xbrli:identifier><xbrli:instant>2026-09-30</xbrli:instant></xbrli:context>
        <xbrli:context id="prior"><xbrli:identifier scheme="sec">123</xbrli:identifier><xbrli:instant>2025-09-30</xbrli:instant></xbrli:context>
        <xbrli:context id="segment"><xbrli:identifier scheme="sec">123</xbrli:identifier><xbrli:segment>Segment</xbrli:segment><xbrli:instant>2026-09-30</xbrli:instant></xbrli:context>
        <xbrli:unit id="usd"><xbrli:measure>iso4217:USD</xbrli:measure></xbrli:unit>
        <tr><td>Total debt (1)</td><td><ix:nonFraction name="us-gaap:LongTermDebt" id="value" contextRef="now" unitRef="usd" scale="6">5460</ix:nonFraction></td></tr>
        <tr><td>Total debt</td><td><ix:nonFraction name="us-gaap:LongTermDebt" id="old" contextRef="prior" unitRef="usd" scale="6">5000</ix:nonFraction></td></tr>
        <tr><td>Total debt</td><td><ix:nonFraction name="us-gaap:LongTermDebt" id="sub" contextRef="segment" unitRef="usd" scale="6">4900</ix:nonFraction></td></tr>
        "#;
        let duplicate = html.replace("5460</ix:nonFraction>", "5500</ix:nonFraction>");
        let filing = FilingEvidence {
            form: "10-Q".into(),
            accession: "0000000123-26-000001".into(),
            filing_date: "2026-11-05".into(),
            report_date: Some("2026-09-30".into()),
            primary_document: "quarter.htm".into(),
            items: None,
            amended_annual: false,
            non_reliance: false,
        };
        for (document, expected) in [
            (html.to_owned(), Some(Decimal::from(5_460_000_000_u64))),
            (format!("{html}{duplicate}"), None),
        ] {
            let receipts = [RawPayload::new(
                "sec/Archives/edgar/data/123/000000012326000001/quarter.htm",
                Dataset::QuarterlyReport,
                Some("cik:0000000123".into()),
                "2026-12-07T22:00:00Z",
                document.into_bytes(),
            )?];
            let documents = filing_documents(
                "0000000123",
                "cik:0000000123",
                std::slice::from_ref(&filing),
                &receipts,
                "2026-12-07",
            )?;
            let notes = documents
                .get(&filing.accession)
                .and_then(|document| DatedNoteRows::extract(document, "2026-09-30", "USD"));
            assert_eq!(
                notes
                    .as_ref()
                    .and_then(|notes| notes.unique(&["LongTermDebt"], &["total debt"]))
                    .map(|row| row.amount),
                expected
            );
        }
        Ok(())
    }
}
