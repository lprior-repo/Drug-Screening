//! Balance classifications that an issuer files in a separate note column.
use std::collections::{BTreeMap, BTreeSet};

use rust_decimal::Decimal;

use super::{
    BalanceRow, FilingDocument, attribute, inline_amount, issuer_instant_contexts, monetary_units,
    rendered_text, table_rows, valid_identifier,
};

const CURRENT: &str = "FinanceLeaseLiabilityCurrent";
const NONCURRENT: &str = "FinanceLeaseLiabilityNoncurrent";
const TOTAL: &str = "FinanceLeaseLiability";

pub(in crate::sources::companyfacts) fn classified_finance_leases(
    document: &FilingDocument<'_>,
    end: &str,
    currency: &str,
) -> Option<(BalanceRow, BalanceRow, BalanceRow)> {
    let contexts = issuer_instant_contexts(document.html, &document.issuer_cik, end);
    let units = monetary_units(document.html);
    let mut candidates = document.html.split("<table").skip(1).filter_map(|table| {
        let (table, _) = table.split_once("</table>")?;
        if !table.contains(CURRENT) || !table.contains(NONCURRENT) {
            return None;
        }
        let headers = table
            .split("</tr>")
            .take(4)
            .map(rendered_text)
            .collect::<Vec<_>>();
        if !headers.iter().any(|row| {
            row.contains("financial statement line item")
                || row.contains("balance sheet classification")
        }) {
            return None;
        }
        let current =
            unique_classification(table, &contexts, &units, currency, &document.hash, true)?;
        let noncurrent =
            unique_classification(table, &contexts, &units, currency, &document.hash, false)?;
        Some((current, noncurrent))
    });
    let (current, noncurrent) = candidates.next()?;
    if candidates.any(|(short, long)| {
        short.label != current.label
            || short.amount != current.amount
            || long.label != noncurrent.label
            || long.amount != noncurrent.amount
    }) {
        return None;
    }
    let total = finance_total(document, &contexts, &units, currency)?;
    let sum = current.amount.checked_add(noncurrent.amount)?;
    (sum == total.amount).then_some((current, noncurrent, total))
}

fn unique_classification(
    table: &str,
    contexts: &BTreeSet<String>,
    units: &BTreeMap<String, String>,
    currency: &str,
    hash: &str,
    current: bool,
) -> Option<BalanceRow> {
    let concept = if current { CURRENT } else { NONCURRENT };
    let mut candidates = table.split("</tr>").filter_map(|row| {
        if !row.contains(concept) {
            return None;
        }
        let mut labels = row
            .split("<td")
            .skip(1)
            .filter(|cell| !cell.contains("<ix:nonFraction "))
            .filter_map(|cell| Some(rendered_text(cell.split_once('>')?.1)))
            .filter(|label| label.chars().any(char::is_alphabetic));
        let label = labels.next()?;
        let valid_label = label == "finance lease liabilities"
            || if current {
                label == "lease liabilities (current)"
            } else {
                label == "lease liabilities (noncurrent)"
            };
        let placement = labels.next()?;
        if !valid_label || labels.next().is_some() || !valid_placement(&placement, current) {
            return None;
        }
        let (row_currency, mut rows) = table_rows(row, contexts, units, hash)?;
        let mut claim = rows.pop()?;
        if row_currency != currency
            || !rows.is_empty()
            || claim.tag != concept
            || claim.amount < Decimal::ZERO
        {
            return None;
        }
        claim.label = placement;
        Some(claim)
    });
    let first = candidates.next()?;
    candidates
        .all(|row| row.amount == first.amount && row.label == first.label)
        .then_some(first)
}

fn valid_placement(label: &str, current: bool) -> bool {
    if current {
        matches!(
            label,
            "accrued expenses" | "other accrued liabilities" | "other current liabilities"
        )
    } else {
        matches!(
            label,
            "other liabilities"
                | "other long-term liabilities"
                | "other noncurrent liabilities"
                | "other non-current liabilities"
        )
    }
}

fn finance_total(
    document: &FilingDocument<'_>,
    contexts: &BTreeSet<String>,
    units: &BTreeMap<String, String>,
    currency: &str,
) -> Option<BalanceRow> {
    let mut totals = document
        .html
        .split("<ix:nonFraction ")
        .skip(1)
        .filter_map(|element| {
            let (tag, body) = element.split_once('>')?;
            if attribute(tag, "name") != Some("us-gaap:FinanceLeaseLiability")
                || !contexts.contains(attribute(tag, "contextRef")?)
                || units.get(attribute(tag, "unitRef")?)?.as_str() != currency
            {
                return None;
            }
            Some((tag, body))
        });
    let parse = |(tag, body): (&str, &str)| {
        let (raw, _) = body.split_once("</ix:nonFraction>")?;
        let amount = inline_amount(tag, raw)?;
        let id = attribute(tag, "id").filter(|id| valid_identifier(id))?;
        (amount >= Decimal::ZERO).then(|| BalanceRow {
            tag: TOTAL.into(),
            label: "consolidated total finance lease liabilities".into(),
            amount,
            location: format!("sec-inline:{}#{id}", document.hash),
        })
    };
    let first = parse(totals.next()?)?;
    totals
        .all(|raw| parse(raw).is_some_and(|total| total.amount == first.amount))
        .then_some(first)
}
