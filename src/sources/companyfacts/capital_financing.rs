//! Scope proofs for finance leases from the exact filed balance and notes.
mod classified_leases;

pub(super) use classified_leases::classified_finance_leases;

use std::collections::BTreeMap;

use rust_decimal::Decimal;

use super::{
    balance_html::{
        BalanceRow, attribute, inline_amount, issuer_instant_contexts, monetary_units,
        rendered_text, table_rows, valid_identifier,
    },
    documents::FilingDocument,
};

const LOCATION_AXIS: &str = "us-gaap:StatementOfFinancialPositionLocationBalanceAxis";

pub(super) struct LeasePlacement {
    pub(super) tag: String,
    pub(super) claim: BalanceRow,
}

/// A presentation-location dimension states where a claim is carried. Reject
/// business segments, subsidiaries, and every other dimension or axis.
fn location_contexts<'a>(
    document: &'a FilingDocument<'_>,
    end: &str,
) -> BTreeMap<&'a str, &'a str> {
    document
        .html
        .split("<xbrli:context ")
        .skip(1)
        .filter_map(|chunk| {
            let (tag, body) = chunk.split_once('>')?;
            let context = body.split_once("</xbrli:context>")?.0;
            let identifier = context
                .split_once("<xbrli:identifier")?
                .1
                .split_once('>')?
                .1
                .split_once("</xbrli:identifier>")?
                .0;
            let instant = context
                .split_once("<xbrli:instant>")?
                .1
                .split_once("</xbrli:instant>")?
                .0;
            if identifier.trim().trim_start_matches('0')
                != document.issuer_cik.trim_start_matches('0')
                || instant.trim() != end
                || context.contains("<xbrli:scenario")
                || context.contains("<xbrldi:explicitMember")
                || context.matches("<xbrldi:typedMember").count() != 1
            {
                return None;
            }
            let (axis, body) = context
                .split_once("<xbrldi:typedMember ")?
                .1
                .split_once('>')?;
            if attribute(axis, "dimension")? != LOCATION_AXIS {
                return None;
            }
            let domain = body
                .split_once("</xbrldi:typedMember>")?
                .0
                .trim()
                .strip_prefix("<us-gaap:QName.domain>")?
                .strip_suffix("</us-gaap:QName.domain>")?
                .trim()
                .strip_prefix("us-gaap:")?;
            let context_id = attribute(tag, "id")?;
            (valid_identifier(context_id) && valid_identifier(domain))
                .then_some((context_id, domain))
        })
        .collect()
}

fn is_finance_lease(tag: &str) -> bool {
    matches!(
        tag,
        "FinanceLeaseLiability"
            | "FinanceLeaseLiabilityCurrent"
            | "FinanceLeaseLiabilityNoncurrent"
            | "CapitalLeaseObligations"
    )
}

pub(super) fn placed_finance_leases(
    document: &FilingDocument<'_>,
    end: &str,
    currency: &str,
) -> Option<(LeasePlacement, LeasePlacement, BalanceRow)> {
    let contexts = location_contexts(document, end);
    if contexts.is_empty() {
        return None;
    }
    let units = monetary_units(document.html);
    let consolidated = issuer_instant_contexts(document.html, &document.issuer_cik, end);
    let mut placed = BTreeMap::<&str, BalanceRow>::new();
    let mut total: Option<BalanceRow> = None;
    for (tag, body) in document
        .html
        .split("<ix:nonFraction ")
        .skip(1)
        .filter_map(|chunk| chunk.split_once('>'))
    {
        let Some(concept) = attribute(tag, "name")
            .and_then(|name| name.strip_prefix("us-gaap:"))
            .filter(|name| is_finance_lease(name))
        else {
            continue;
        };
        let Some(context) = attribute(tag, "contextRef") else {
            continue;
        };
        let placement = contexts.get(context).copied();
        if placement.is_none()
            && (!consolidated.contains(context) || concept != "FinanceLeaseLiability")
        {
            continue;
        }
        if attribute(tag, "unitRef")
            .and_then(|unit| units.get(unit))
            .map(String::as_str)
            != Some(currency)
        {
            continue;
        }
        let (raw, _) = body.split_once("</ix:nonFraction>")?;
        let amount = inline_amount(tag, raw).filter(|amount| *amount >= Decimal::ZERO)?;
        let id = attribute(tag, "id").filter(|id| valid_identifier(id))?;
        let row = BalanceRow {
            tag: concept.into(),
            label: placement
                .map_or("total finance lease liabilities", |tag| tag)
                .into(),
            amount,
            location: format!("sec-inline:{}#{id}", document.hash),
        };
        if let Some(position) = placement {
            let current = matches!(
                position,
                "OtherLiabilitiesCurrent" | "AccruedLiabilitiesCurrent"
            );
            if (current && concept == "FinanceLeaseLiabilityNoncurrent")
                || (!current && concept == "FinanceLeaseLiabilityCurrent")
            {
                return None;
            }
            if placed
                .get(position)
                .is_some_and(|prior| prior.amount != amount)
            {
                return None;
            }
            placed.insert(position, row);
        } else {
            if total.as_ref().is_some_and(|prior| prior.amount != amount) {
                return None;
            }
            total = Some(row);
        }
    }
    let current = placed
        .remove("OtherLiabilitiesCurrent")
        .map(|claim| LeasePlacement {
            tag: "OtherLiabilitiesCurrent".into(),
            claim,
        })
        .or_else(|| {
            placed
                .remove("AccruedLiabilitiesCurrent")
                .map(|claim| LeasePlacement {
                    tag: "AccruedLiabilitiesCurrent".into(),
                    claim,
                })
        })?;
    let noncurrent = LeasePlacement {
        tag: "OtherLiabilitiesNoncurrent".into(),
        claim: placed.remove("OtherLiabilitiesNoncurrent")?,
    };
    let total = total?;
    (placed.is_empty()
        && current.claim.amount.checked_add(noncurrent.claim.amount)? == total.amount)
        .then_some((current, noncurrent, total))
}

/// Proves an operating-only reported lease bridge only when the unqualified
/// note total expressly reconciles the combined dated lease balance lines.
pub(super) fn reported_lease_total(
    document: &FilingDocument<'_>,
    end: &str,
    currency: &str,
) -> Option<BalanceRow> {
    // A positive or unresolved finance-lease measurement contradicts this
    // route. Do not treat an incomplete or mistagged line as a zero.
    if document
        .html
        .contains(r#"name="us-gaap:FinanceLeaseLiability"#)
        || document
            .html
            .contains(r#"name="us-gaap:CapitalLeaseObligations"#)
    {
        return None;
    }
    let date = super::parse_date(end).ok()?;
    let exact_bridge = format!(
        "reconciliation to the combined current lease liabilities and long-term lease liabilities in the consolidated balance sheets as of {} {}, {}",
        date.month(), date.day(), date.year(),
    ).to_ascii_lowercase();
    let contexts = issuer_instant_contexts(document.html, &document.issuer_cik, end);
    let units = monetary_units(document.html);
    let mut matches = document
        .html
        .match_indices("<table")
        .filter_map(|(offset, _)| {
            let table = document.html.get(offset..)?.split_once("</table>")?.0;
            if !table.contains(r#"us-gaap:OperatingLeaseLiability""#)
                || !table.contains("Total lease liabilities")
            {
                return None;
            }
            let mut start = offset.saturating_sub(8_000);
            while !document.html.is_char_boundary(start) {
                start = start.checked_add(1)?;
            }
            let intro = rendered_text(document.html.get(start..offset)?);
            let (_, after) = intro.rsplit_once(&exact_bridge)?;
            if !after.is_empty() && after.trim() != ":" {
                return None;
            }
            let (table_currency, rows) = table_rows(table, &contexts, &units, &document.hash)?;
            if table_currency != currency {
                return None;
            }
            rows.into_iter().find(|row| {
                row.tag == "OperatingLeaseLiability"
                    && row.label == "total lease liabilities"
                    && row.amount >= Decimal::ZERO
            })
        });
    let first = matches.next()?;
    matches
        .all(|row| row.amount == first.amount)
        .then_some(first)
}

pub(super) fn no_short_term_debt(document: &FilingDocument<'_>, end: &str) -> Option<usize> {
    let date = super::parse_date(end).ok()?;
    let anchor = "short-term debt balances as of";
    let exact = format!(
        "there were no {anchor} {} {}, {}",
        date.month(),
        date.day(),
        date.year(),
    )
    .to_ascii_lowercase();
    let lower = document.html.to_ascii_lowercase();
    lower.match_indices(anchor).find_map(|(offset, _)| {
        let mut start = offset.saturating_sub(1_200);
        let mut stop = lower.len().min(offset.saturating_add(1_200));
        while !lower.is_char_boundary(start) {
            start = start.checked_add(1)?;
        }
        while !lower.is_char_boundary(stop) {
            stop = stop.checked_sub(1)?;
        }
        let local = rendered_text(lower.get(start..stop)?);
        let (_, suffix) = local.split_once(&exact)?;
        suffix.trim_start().starts_with('.').then_some(offset)
    })
}

/// An explicit statement for every short-term program in a filed financing
/// section corroborates the two consolidated debt-and-finance-lease lines.
pub(super) fn no_short_term_program_draws(
    document: &FilingDocument<'_>,
    end: &str,
) -> Option<usize> {
    let date = super::parse_date(end).ok()?;
    let date = format!("{} {}, {}", date.month(), date.day(), date.year()).to_ascii_lowercase();
    let html = document.html.to_ascii_lowercase();
    let candidates = [
        "commercial paper and back-up credit facilities",
        "commercial paper program or the long-term credit agreements",
    ];
    candidates.iter().find_map(|anchor| {
        html.match_indices(anchor).find_map(|(offset, _)| {
            let start = (offset.saturating_sub(8_000)..=offset)
                .find(|start| html.is_char_boundary(*start))?;
            let limit = html.len().min(offset.saturating_add(8_000));
            let stop = (offset..=limit)
                .rev()
                .find(|end| html.is_char_boundary(*end))?;
            let text = rendered_text(html.get(start..stop)?).replace('’', "'");
            (disclosed_revolver_absence(&text, &date)
                || disclosed_short_borrowing_section(&text, &date))
            .then_some(offset)
        })
    })
}

fn disclosed_short_borrowing_section(text: &str, date: &str) -> bool {
    let Some((_, body)) =
        text.split_once("short-term borrowings commercial paper and back-up credit facilities")
    else {
        return false;
    };
    let Some((body, _)) = body.split_once("debt covenants") else {
        return false;
    };
    body.contains(&format!("the company did not have any commercial paper outstanding as of {date}."))
        && body.contains(&format!("as of {date}, there were no borrowings outstanding under any of the company's back-up credit facilities."))
        && body.contains("federal home loan bank of boston")
        && body.contains(&format!("as of {date}, there were no outstanding advances from the fhlbb."))
}

fn disclosed_revolver_absence(text: &str, date: &str) -> bool {
    let Some((_, body)) = text.split_once("debt revolving credit facilities") else {
        return false;
    };
    let start = format!("as of {date},");
    let Some((_, statement)) = body.split_once(&start) else {
        return false;
    };
    let Some((comparison_and_proof, next)) = statement.split_once('.') else {
        return false;
    };
    comparison_and_proof.ends_with("there were no outstanding borrowings under the company's commercial paper program or the long-term credit agreements")
        && next.contains("there were no outstanding borrowings under the agreement upon maturity, and the facility expired without being renewed or replaced.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Dataset, FilingEvidence, RawPayload};
    use crate::sources::companyfacts::documents::filing_documents;

    const END: &str = "2026-08-31";
    const CONTEXT: &str = r#"<xbrli:context id="balance"><xbrli:entity><xbrli:identifier scheme="sec">123</xbrli:identifier></xbrli:entity><xbrli:period><xbrli:instant>2026-08-31</xbrli:instant></xbrli:period></xbrli:context>
        <xbrli:unit id="usd"><xbrli:measure>iso4217:USD</xbrli:measure></xbrli:unit>"#;

    fn with_document<T>(
        html: String,
        read: impl FnOnce(&FilingDocument<'_>) -> T,
    ) -> crate::error::Result<Option<T>> {
        let filing = FilingEvidence {
            form: "10-K".into(),
            accession: "0000000123-26-000001".into(),
            filing_date: "2026-10-19".into(),
            report_date: Some(END.into()),
            primary_document: "annual.htm".into(),
            items: None,
            amended_annual: false,
            non_reliance: false,
        };
        let receipts = [RawPayload::new(
            "sec/Archives/edgar/data/123/000000012326000001/annual.htm",
            Dataset::AnnualReport,
            Some("cik:0000000123".into()),
            "2026-12-07T22:00:00Z",
            html.into_bytes(),
        )?];
        let documents = filing_documents(
            "0000000123",
            "cik:0000000123",
            std::slice::from_ref(&filing),
            &receipts,
            "2026-12-07",
        )?;
        Ok(documents.get(&filing.accession).map(read))
    }

    #[test]
    fn only_date_scoped_complete_lease_bridge_supports_an_operating_total()
    -> crate::error::Result<()> {
        let table = r#"
            <div>Reconciliation to the combined Current lease liabilities and Long-term lease liabilities in the Consolidated Balance Sheets as of August 31, 2026:</div>
            <table><tr><td>Total lease liabilities</td><td><ix:nonFraction name="us-gaap:OperatingLeaseLiability" id="value" contextRef="balance" unitRef="usd" format="ixt:num-dot-decimal" scale="3">172,392</ix:nonFraction></td></tr></table>"#;
        let result = |table: &str| {
            with_document(format!("{CONTEXT}{table}"), |document| {
                reported_lease_total(document, END, "USD").map(|row| row.amount)
            })
        };
        assert_eq!(result(table)?, Some(Some(Decimal::from(172_392_000))));
        let restricted = table.replace(
            "Total lease liabilities",
            "Total operating lease liabilities",
        );
        let wrong_date = table.replace("August 31, 2026", "August 31, 2025");
        let finance = format!(
            r#"{table}<ix:nonFraction name="us-gaap:FinanceLeaseLiabilityCurrent" id="financing" contextRef="balance" unitRef="usd">1</ix:nonFraction>"#
        );
        for invalid in [&restricted, &wrong_date, &finance] {
            assert_eq!(result(invalid)?, Some(None));
        }
        Ok(())
    }

    #[test]
    fn only_consolidated_exact_balance_placements_reconcile_to_finance_total()
    -> crate::error::Result<()> {
        let location = |id: &str, member: &str| {
            format!(
                r#"<xbrli:context id="{id}"><xbrli:entity><xbrli:identifier scheme="sec">123</xbrli:identifier><xbrli:segment><xbrldi:typedMember dimension="{LOCATION_AXIS}"><us-gaap:QName.domain>us-gaap:{member}</us-gaap:QName.domain></xbrldi:typedMember></xbrli:segment></xbrli:entity><xbrli:period><xbrli:instant>{END}</xbrli:instant></xbrli:period></xbrli:context>"#
            )
        };
        let short_context = location("loc-c", "OtherLiabilitiesCurrent");
        let long_context = location("loc-l", "OtherLiabilitiesNoncurrent");
        let values = r#"
            <ix:nonFraction name="us-gaap:FinanceLeaseLiabilityCurrent" id="current" contextRef="loc-c" unitRef="usd" scale="6">5005</ix:nonFraction>
            <ix:nonFraction name="us-gaap:FinanceLeaseLiabilityNoncurrent" id="noncurrent" contextRef="loc-l" unitRef="usd" scale="6">65968</ix:nonFraction>
            <ix:nonFraction name="us-gaap:FinanceLeaseLiability" id="total" contextRef="balance" unitRef="usd" scale="6">70973</ix:nonFraction>"#;
        let html = format!("{CONTEXT}{short_context}{long_context}{values}");
        let result = |html| {
            with_document(html, |document| {
                placed_finance_leases(document, END, "USD").map(|(current, noncurrent, total)| {
                    (current.claim.amount, noncurrent.claim.amount, total.amount)
                })
            })
        };
        assert_eq!(
            result(html.clone())?,
            Some(Some((
                Decimal::from(5_005_000_000_u64),
                Decimal::from(65_968_000_000_u64),
                Decimal::from(70_973_000_000_u64),
            )))
        );
        for invalid in [
            html.replace(LOCATION_AXIS, "us-gaap:BusinessSegmentsAxis"),
            html.replace("OtherLiabilitiesNoncurrent", "LongTermDebtNoncurrent"),
            html.replace(">70973<", ">70974<"),
            html.replace(">123<", ">321<"),
        ] {
            assert_eq!(result(invalid)?, Some(None));
        }
        Ok(())
    }

    #[test]
    fn absence_of_current_debt_requires_unqualified_exact_date() -> crate::error::Result<()> {
        let check = |sentence: &str| {
            with_document(format!("{CONTEXT}<p>{sentence}</p>"), |document| {
                no_short_term_debt(document, END).is_some()
            })
        };
        assert_eq!(
            check(
                "There were <span>no</span> short-term debt balances as of <span>August 31, 2026</span>."
            )?,
            Some(true)
        );
        assert_eq!(
            check("There were no short-term debt balances as of August 31, 2026.")?,
            Some(true)
        );
        for restricted in [
            "There were no short-term debt balances as of August 31, 2025.",
            "There were no short-term debt balances as of August 31, 2026, under one facility.",
        ] {
            assert_eq!(check(restricted)?, Some(false));
        }
        Ok(())
    }

    #[test]
    fn classified_leases_require_two_exact_non_debt_lines_and_reconciled_total()
    -> crate::error::Result<()> {
        let table = r#"<table>
            <tr><td></td><td>Balance Sheet Classification</td></tr>
            <tr><td>Lease liabilities (current)</td><td>Other current liabilities</td><td><ix:nonFraction name="us-gaap:FinanceLeaseLiabilityCurrent" id="current" contextRef="balance" unitRef="usd" scale="6">1.4</ix:nonFraction></td></tr>
            <tr><td>Lease liabilities (noncurrent)</td><td>Other long-term liabilities</td><td><ix:nonFraction name="us-gaap:FinanceLeaseLiabilityNoncurrent" id="noncurrent" contextRef="balance" unitRef="usd" scale="6">7.5</ix:nonFraction></td></tr>
            </table><ix:nonFraction name="us-gaap:FinanceLeaseLiability" id="total" contextRef="balance" unitRef="usd" scale="6">8.9</ix:nonFraction>"#;
        let result = |table: &str| {
            with_document(format!("{CONTEXT}{table}"), |document| {
                classified_finance_leases(document, END, "USD")
                    .map(|(now, later, total)| (now.amount, later.amount, total.amount))
            })
        };
        assert_eq!(
            result(table)?,
            Some(Some((
                Decimal::from(1_400_000),
                Decimal::from(7_500_000),
                Decimal::from(8_900_000),
            )))
        );
        for invalid in [
            table.replace("Other long-term liabilities", "Long-term debt"),
            table.replace("Balance Sheet Classification", "Other context"),
            table.replace(">8.9<", ">9.1<"),
            table.replace(r#"contextRef="balance""#, r#"contextRef="different""#),
        ] {
            assert_eq!(result(&invalid)?, Some(None));
        }
        Ok(())
    }

    #[test]
    fn zero_program_draws_require_same_date_and_all_disclosed_facilities()
    -> crate::error::Result<()> {
        let borrowing = "Short-term Borrowings Commercial Paper and Back-up Credit Facilities \
            The Company did not have any commercial paper outstanding as of August 31, 2026. \
            As of August 31, 2026, there were no borrowings outstanding under any of the Company's back-up credit facilities. \
            Federal Home Loan Bank of Boston. As of August 31, 2026, there were no outstanding advances from the FHLBB. Debt Covenants";
        let revolver = "Note 8: Debt Revolving Credit Facilities. \
            As of August 31, 2026, August 31, 2025 and January 31, 2026, there were no outstanding borrowings under the Company's commercial paper program or the Long-Term Credit Agreements. \
            There were no outstanding borrowings under the agreement upon maturity, and the facility expired without being renewed or replaced.";
        let checks = |text: &str| {
            with_document(format!("{CONTEXT}<p>{text}</p>"), |document| {
                no_short_term_program_draws(document, END).is_some()
            })
        };
        for body in [borrowing, revolver] {
            assert_eq!(checks(body)?, Some(true));
            assert_eq!(
                checks(&body.replace("August 31, 2026", "August 30, 2026"))?,
                Some(false)
            );
            assert_eq!(
                checks(&body.replace("there were no", "there were"))?,
                Some(false)
            );
        }
        Ok(())
    }
}
