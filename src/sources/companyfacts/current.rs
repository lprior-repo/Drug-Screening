//! Date-coherent SEC balances, with issuer cover shares on their own date.
use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::model::{FilingEvidence, SecCurrentBalance, SecFactState, SecFactValue};

use super::{
    FilingChoice, balance, balance_html, cover_shares, documents::FilingDocument, field_spec,
    normalized::Scope, sec_missing_value, sec_value,
};

const BALANCE_FIELDS: &[&str] = &[
    "cashAndCashEquivalents",
    "shortTermInvestments",
    "totalDebt",
    "financeLeasesOutsideDebt",
    "preferredStock",
    "minorityInterest",
];

pub(super) fn current_balance(
    gaap: &Map<String, Value>,
    dei: Option<&Map<String, Value>>,
    filings: &[FilingEvidence],
    documents: &BTreeMap<String, FilingDocument<'_>>,
    expected_cik: &str,
    as_of: &str,
) -> Option<SecCurrentBalance> {
    let mut candidates = filings
        .iter()
        .filter_map(|filing| {
            let end = filing.report_date.as_deref()?;
            (super::is_annual_form(&filing.form)
                || matches!(filing.form.as_str(), "10-Q" | "10-Q/A"))
            .then_some(())?;
            if super::parse_date(end).is_err()
                || super::parse_date(&filing.filing_date).is_err()
                || filing.filing_date.as_str() < end
                || filing.filing_date.as_str() > as_of
            {
                return None;
            }
            if filing.form.ends_with("/A")
                && let Some(doc) = documents.get(&filing.accession)
                && doc.leaves_financial_statements_unchanged()
                && balance_html::BalanceStatement::extract(doc, expected_cik, end).is_none()
            {
                return None;
            }
            Some((end, &filing.filing_date, filing))
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|left, right| (right.0, right.1).cmp(&(left.0, left.1)));
    let (period_end, filing_date, selected) = *candidates.first()?;
    if candidates.get(1).is_some_and(|other| {
        other.0 == period_end && other.1 == filing_date && other.2.accession != selected.accession
    }) || filings.iter().any(|filing| {
        filing.non_reliance
            && filing.filing_date.as_str() >= filing_date.as_str()
            && filing.filing_date.as_str() <= as_of
            && !super::documents::resolved_notice(documents, filings, filing, period_end)
    }) {
        return None;
    }
    let filing = FilingChoice::from(selected);
    let document = documents.get(&filing.accession);
    let inline = document.and_then(|document| {
        balance_html::BalanceStatement::extract(document, expected_cik, period_end)
    });
    let independently_scoped_assets = inline
        .is_none()
        .then(|| {
            document.and_then(|document| {
                balance_html::BalanceStatement::extract_current_assets(
                    document,
                    expected_cik,
                    period_end,
                )
            })
        })
        .flatten();
    let asset_statement = inline.as_ref().or(independently_scoped_assets.as_ref());
    let reported = super::infer_currency_status(gaap, &filing, period_end, as_of);
    let currency = match (reported, asset_statement) {
        (super::CurrencyInference::Ambiguous, _) => return None,
        (super::CurrencyInference::Single(reported), Some(statement))
            if reported != statement.currency =>
        {
            return None;
        }
        (super::CurrencyInference::Single(reported), _) => reported,
        (super::CurrencyInference::Absent, Some(statement)) => statement.currency.clone(),
        (super::CurrencyInference::Absent, None) => return None,
    };
    let scope = Scope::new(gaap, &filing, period_end, Some(&currency), as_of, None);
    let mut fields: BTreeMap<String, SecFactValue> = BALANCE_FIELDS
        .iter()
        .filter_map(|name| {
            let spec = field_spec(name)?;
            let value = match scope.map(spec) {
                Ok(value) => sec_value(spec, value),
                Err(failure) => {
                    let (_, reason) = super::failure_description(spec, failure.clone());
                    sec_missing_value(spec, failure, reason)
                }
            };
            Some(((*name).into(), value))
        })
        .collect();
    balance::augment(
        &mut fields,
        &scope,
        inline.as_ref(),
        asset_statement,
        document,
    );
    let cover = document.map_or_else(cover_shares::CoverEvidence::default, |document| {
        cover_shares::extract(document, expected_cik, period_end)
    });
    let (shares_as_of, share_fact) = share_cover(gaap, dei, &filing, period_end, as_of);
    let (shares_as_of, share_fact) = if share_fact.state == SecFactState::Missing {
        document
            .and_then(|document| {
                balance_html::inline_cover_shares(document, expected_cik, period_end)
            })
            .or_else(|| cover.sole_outstanding_common())
            .or_else(|| parity_common_shares(&cover))
            .map_or((shares_as_of, share_fact), |(date, fact)| {
                (Some(date), fact)
            })
    } else {
        (shares_as_of, share_fact)
    };
    fields.insert("commonStockSharesOutstanding".into(), share_fact);
    Some(SecCurrentBalance {
        period_end: period_end.into(),
        currency,
        filing_date: filing.filing_date,
        accession: filing.accession,
        form: filing.form,
        fields,
        shares_as_of,
        cover_classes: cover.classes,
        cover_classes_complete: cover.complete,
        same_economic_claim: cover.parity,
    })
}

fn parity_common_shares(cover: &cover_shares::CoverEvidence) -> Option<(String, SecFactValue)> {
    if !cover.complete {
        return None;
    }
    let parity = cover.parity.as_ref()?;
    let positive_common: Vec<_> = cover
        .classes
        .iter()
        .filter(|class| class.is_common && class.shares > rust_decimal::Decimal::ZERO)
        .collect();
    if positive_common.len() < 2 {
        return None;
    }
    let date = positive_common.first()?.shares_as_of.as_str();
    if positive_common.iter().any(|class| {
        class.shares_as_of != date
            || !class.shares.fract().is_zero()
            || !parity.members.contains(&class.member)
    }) {
        return None;
    }
    let total = positive_common
        .iter()
        .try_fold(rust_decimal::Decimal::ZERO, |sum, class| {
            sum.checked_add(class.shares)
        })?;
    if total <= rust_decimal::Decimal::ZERO {
        return None;
    }
    let mut locations: Vec<String> = cover
        .classes
        .iter()
        .filter(|class| class.is_common)
        .flat_map(|class| class.locations.iter().cloned())
        .collect();
    locations.push(parity.location.clone());
    Some((
        date.into(),
        SecFactValue {
            state: SecFactState::Value,
            amount: Some(total),
            unit: "shares".into(),
            concepts: vec!["EntityCommonStockSharesOutstanding".into()],
            locations,
            start_date: None,
            reason: None,
            transformations: vec![format!(
                "exact SEC cover verified economic parity across common share classes ({}); summed identical-claim common shares",
                parity.location
            )],
        },
    ))
}

fn share_cover(
    gaap: &Map<String, Value>,
    dei: Option<&Map<String, Value>>,
    filing: &FilingChoice,
    period_end: &str,
    as_of: &str,
) -> (Option<String>, SecFactValue) {
    let cover = statement_shares(
        dei,
        ("dei", "EntityCommonStockSharesOutstanding"),
        filing,
        period_end,
        as_of,
    );
    if cover.1.state != SecFactState::Missing {
        return cover;
    }
    // SEC Company Facts contains entity-level tags. A period-end actual count
    // supplies a dated basis when the cover is absent; it is never an annual
    // weighted-average denominator or an estimate of current dilution.
    let total = statement_shares(
        Some(gaap),
        ("us-gaap", "CommonStockSharesOutstanding"),
        filing,
        period_end,
        as_of,
    );
    if total.1.state == SecFactState::Missing {
        cover
    } else {
        total
    }
}

fn statement_shares(
    facts: Option<&Map<String, Value>>,
    (taxonomy, concept): (&str, &str),
    filing: &FilingChoice,
    period_end: &str,
    as_of: &str,
) -> (Option<String>, SecFactValue) {
    let mut candidates = facts
        .and_then(|facts| facts.get(concept))
        .and_then(|value| value.pointer("/units/shares"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(index, row)| {
            let date = row.get("end").and_then(Value::as_str)?;
            if date < period_end
                || (taxonomy == "us-gaap" && date != period_end)
                || date > filing.filing_date.as_str()
                || super::parse_date(date).is_err()
                || row.get("start").is_some_and(|value| !value.is_null())
                || !super::row_matches_filing(row, filing, date, as_of)
            {
                return None;
            }
            Some((date, index, row.get("val").and_then(super::decimal_value)))
        })
        .collect::<Vec<_>>();
    candidates.sort_unstable_by(|left, right| right.0.cmp(left.0));
    let mut fact = SecFactValue {
        state: SecFactState::Missing,
        amount: None,
        unit: "shares".into(),
        concepts: Vec::new(),
        locations: Vec::new(),
        start_date: None,
        reason: Some("exact-accession issuer cover count unavailable".into()),
        transformations: Vec::new(),
    };
    let Some((date, _, amount)) = candidates.first().copied() else {
        return (None, fact);
    };
    fact.concepts.push(concept.into());
    fact.locations = candidates
        .iter()
        .take_while(|candidate| candidate.0 == date)
        .map(|(_, index, _)| format!("/facts/{taxonomy}/{concept}/units/shares/{index}"))
        .collect();
    if amount.is_none_or(|value| value <= rust_decimal::Decimal::ZERO || !value.fract().is_zero())
        || candidates
            .iter()
            .take_while(|candidate| candidate.0 == date)
            .any(|candidate| candidate.2 != amount)
    {
        fact.state = SecFactState::Conflict;
        fact.reason = Some(
            "exact-accession shares disagree or do not represent positive whole shares".into(),
        );
        return (None, fact);
    }
    fact.state = SecFactState::Value;
    fact.amount = amount;
    fact.reason = None;
    fact.transformations.push(format!(
        "issuer {taxonomy} actual common shares at {date} in accession {} filed {}",
        filing.accession, filing.filing_date
    ));
    (Some(date.into()), fact)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn actual_quarter_end_shares_supply_a_fallback_but_conflicts_hold() {
        let filing = FilingChoice::new(
            "2026-11-01".into(),
            "10-Q".into(),
            "0000000001-26-000001".into(),
        );
        let row = |date, value| {
            json!({"end":date, "val":value, "accn":filing.accession,
                "filed":filing.filing_date, "form":filing.form, "fp":"Q3"})
        };
        let gaap = Map::from_iter([(
            "CommonStockSharesOutstanding".into(),
            json!({"units":{"shares":[row("2026-09-30", 125), row("2026-10-07", 200)]}}),
        )]);
        let date = "2026-09-30";
        let as_of = "2026-12-07";
        let (basis, shares) = share_cover(&gaap, None, &filing, date, as_of);
        assert_eq!(basis.as_deref(), Some(date));
        assert_eq!(shares.amount, Some(rust_decimal::Decimal::from(125)));
        assert_eq!(shares.concepts, ["CommonStockSharesOutstanding"]);

        let dei = Map::from_iter([(
            "EntityCommonStockSharesOutstanding".into(),
            json!({"units":{"shares":[row("2026-10-07", 125), row("2026-10-07", 200)]}}),
        )]);
        let (basis, shares) = share_cover(&gaap, Some(&dei), &filing, date, as_of);
        assert!(basis.is_none());
        assert_eq!(shares.state, SecFactState::Conflict);
    }
}
