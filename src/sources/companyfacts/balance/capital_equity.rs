//! Separately sourced preferred claims and noncontrolling equity at the balance date.
use std::collections::{BTreeMap, BTreeSet};

use rust_decimal::Decimal;

use crate::model::{SecFactState, SecFactValue};

use super::super::balance_html::{
    attribute, inline_amount, issuer_instant_contexts, monetary_units, valid_identifier,
};
use super::{Evidence, SourceValue, fill};

impl Evidence<'_> {
    pub(super) fn reconcile_capital_claims(&self, fields: &mut BTreeMap<String, SecFactValue>) {
        fill(fields, "preferredStock", self.preferred_claim());
        let minority = self.minority_claim();
        let temporary = self.get("RedeemableNoncontrollingInterestEquityCarryingAmount");
        if temporary
            .as_ref()
            .is_some_and(|value| value.amount > Decimal::ZERO)
        {
            if let Some(fact) = minority.and_then(SourceValue::into_fact) {
                fields.insert("minorityInterest".into(), fact);
            } else if let Some(fact) = fields.get_mut("minorityInterest") {
                fact.state = SecFactState::Conflict;
                fact.amount = None;
                fact.reason = Some("a redeemable noncontrolling claim exists and its relationship to the other equity claims is unresolved".into());
                if let Some(value) = temporary {
                    fact.locations.extend(value.locations);
                }
            }
        } else {
            fill(fields, "minorityInterest", minority);
        }
    }

    fn preferred_claim(&self) -> Option<SourceValue> {
        self.preferred_inline_total()
            .or_else(|| self.preferred_authorization_reconciliation())
            .or_else(|| self.preferred_shared_authorization())
            .or_else(|| self.preferred_primary_row())
    }

    fn preferred_inline_total(&self) -> Option<SourceValue> {
        let claims = self.inline_equity_values(
            &[
                "PreferredStockRedemptionValue",
                "PreferredStockLiquidationPreferenceValue",
            ],
            false,
        )?;
        let (amount, proof) = agreeing_amount(claims)?;
        // A zero par or carrying amount does not prove that no preferred is outstanding.
        if amount <= Decimal::ZERO {
            return None;
        }
        Some(proof.with_amount(amount, "explicit dated, consolidated preferred redemption or liquidation claim in the filed inline statements"))
    }

    fn preferred_authorization_reconciliation(&self) -> Option<SourceValue> {
        let authorized = self.inline_equity_values(&["PreferredStockSharesAuthorized"], true)?;
        let unissued = self.inline_equity_values(
            &["PreferredStockSharesUnissued", "PreferredSharesUnissued"],
            true,
        )?;
        let (authorized_count, authorized_proof) = agreeing_amount(authorized)?;
        let (unissued_count, unissued_proof) = agreeing_amount(unissued)?;
        if authorized_count != unissued_count
            || authorized_count < Decimal::ZERO
            || !authorized_count.fract().is_zero()
            || !unissued_count.fract().is_zero()
        {
            return None;
        }
        Some(authorized_proof.merge(unissued_proof).with_amount(Decimal::ZERO,
            "exact issuer-wide authorized preferred share count equals explicitly reported unissued preferred shares on the balance date"))
    }

    fn preferred_primary_row(&self) -> Option<SourceValue> {
        let row = self.statement?.rows.iter().find(|row| {
            row.amount == Decimal::ZERO
                && (row.label.starts_with("preferred stock")
                    || row.label.starts_with("preferred shares")
                    || row.label.starts_with("preference shares"))
                && [
                    "no shares issued and outstanding",
                    "no shares issued or outstanding",
                    "none issued and outstanding",
                    "none outstanding",
                    "no shares outstanding",
                    "0 shares issued and outstanding",
                    "zero shares issued and outstanding",
                    "none issued",
                    "issued, zero",
                    "issued and outstanding – none",
                    "issued and outstanding — none",
                    "authorized, unissued",
                    "authorized and unissued",
                ]
                .iter()
                .any(|label| row.label.contains(label))
        })?;
        let value = self.inline(row)?;
        Some(value.with_amount(Decimal::ZERO, "consolidated balance-sheet share disclosure explicitly establishes zero preferred shares outstanding"))
    }

    fn preferred_shared_authorization(&self) -> Option<SourceValue> {
        let document = self.document?;
        let currency = self.scope.currency?;
        let contexts = issuer_instant_contexts(document.html, &document.issuer_cik, self.scope.end);
        let shares = share_units(document.html);
        let claims = document
            .html
            .split("</td>")
            .filter_map(|cell| {
                let cell = cell.rsplit_once("<td")?.1;
                if !(cell.contains(">Preferred shares,") || cell.contains(">Preferred stock,")) {
                    return None;
                }
                let mut facts =
                    BTreeMap::<usize, (Option<SourceValue>, Option<SourceValue>)>::new();
                for (start, _) in cell.match_indices("<ix:nonFraction ") {
                    let Some((tag, mut body)) = cell
                        .get(start..)
                        .and_then(|tail| tail.strip_prefix("<ix:nonFraction "))
                        .and_then(|tail| tail.split_once('>'))
                    else {
                        continue;
                    };
                    let Some((taxonomy, concept)) =
                        attribute(tag, "name").and_then(|value| value.split_once(':'))
                    else {
                        continue;
                    };
                    let authorized =
                        taxonomy == "us-gaap" && concept == "PreferredStockSharesAuthorized";
                    if !(authorized
                        || matches!(
                            concept,
                            "PreferredStockSharesUnissued" | "PreferredSharesUnissued"
                        ))
                        || !attribute(tag, "contextRef")
                            .is_some_and(|context| contexts.contains(context))
                        || !attribute(tag, "unitRef").is_some_and(|unit| shares.contains(unit))
                    {
                        continue;
                    }
                    while let Some(child) = body.strip_prefix("<ix:nonFraction ") {
                        body = child.split_once('>')?.1;
                    }
                    let (raw, suffix) = body.split_once("</ix:nonFraction>")?;
                    if !suffix
                        .trim_start_matches("</ix:nonFraction>")
                        .starts_with(" shares authorized and unissued")
                    {
                        continue;
                    }
                    let amount = inline_amount(tag, raw)?;
                    let id = attribute(tag, "id").filter(|id| valid_identifier(id))?;
                    let source = SourceValue {
                        amount,
                        currency: currency.into(),
                        concepts: vec![concept.into()],
                        locations: vec![format!("sec-inline:{}#{id}", document.hash)],
                        transformations: Vec::new(),
                    };
                    let value_offset = cell.len().checked_sub(body.len())?;
                    let pair = facts.entry(value_offset).or_default();
                    let target = if authorized { &mut pair.0 } else { &mut pair.1 };
                    if target.replace(source).is_some() {
                        return None;
                    }
                }
                let mut values = facts.into_values().filter_map(|(authorized, unissued)| {
                    let (authorized, unissued) = (authorized?, unissued?);
                    (authorized.amount == unissued.amount
                        && authorized.amount >= Decimal::ZERO
                        && authorized.amount.fract().is_zero())
                    .then(|| authorized.merge(unissued))
                });
                let value = values.next()?;
                values.next().is_none().then_some(value)
            })
            .collect();
        let (_, proof) = agreeing_amount(claims)?;
        Some(proof.with_amount(Decimal::ZERO, "same dated preferred share count explicitly describes all authorized shares as unissued in the filed balance presentation"))
    }

    fn inline_equity_values(&self, concepts: &[&str], shares: bool) -> Option<Vec<SourceValue>> {
        let document = self.document?;
        let currency = self.scope.currency?;
        let contexts = issuer_instant_contexts(document.html, &document.issuer_cik, self.scope.end);
        let monetary = monetary_units(document.html);
        let share_units = if shares {
            share_units(document.html)
        } else {
            BTreeSet::new()
        };
        Some(
            document
                .html
                .split("<ix:nonFraction ")
                .skip(1)
                .filter_map(|chunk| {
                    let (tag, body) = chunk.split_once('>')?;
                    let (taxonomy, local) = attribute(tag, "name")?.split_once(':')?;
                    if !concepts.contains(&local)
                        || !contexts.contains(attribute(tag, "contextRef")?)
                    {
                        return None;
                    }
                    // Standard preferred values and authorized totals have established
                    // SEC semantics. The custom unissued concept is used only as a
                    // matching whole-issuer count against the standard authorized tag.
                    if taxonomy != "us-gaap"
                        && !matches!(
                            local,
                            "PreferredStockSharesUnissued" | "PreferredSharesUnissued"
                        )
                    {
                        return None;
                    }
                    let unit = attribute(tag, "unitRef")?;
                    if (shares && !share_units.contains(unit))
                        || (!shares && monetary.get(unit).map(String::as_str) != Some(currency))
                    {
                        return None;
                    }
                    if shares
                        && !attribute(tag, "decimals").is_some_and(|precision| {
                            precision == "INF"
                                || precision.parse::<i32>().is_ok_and(|digits| digits >= 0)
                        })
                    {
                        return None;
                    }
                    let id = attribute(tag, "id")?.trim();
                    if !valid_identifier(id) {
                        return None;
                    }
                    let (raw, _) = body.split_once("</ix:nonFraction>")?;
                    let amount = inline_amount(tag, raw)?;
                    Some(SourceValue {
                        amount,
                        currency: currency.into(),
                        concepts: vec![local.into()],
                        locations: vec![format!("sec-inline:{}#{id}", document.hash)],
                        transformations: Vec::new(),
                    })
                })
                .collect(),
        )
    }

    fn minority_claim(&self) -> Option<SourceValue> {
        let assets = self.get("Assets")?;
        let liabilities = self
            .get("Liabilities")
            .or_else(|| {
                self.get("LiabilitiesCurrent")?.sum(
                    self.get("LiabilitiesNoncurrent")?,
                    "explicit current and noncurrent liability totals",
                )
            })
            .or_else(|| self.primary_liability_sum())?;
        let total_equity =
            self.get("StockholdersEquityIncludingPortionAttributableToNoncontrollingInterest");
        let parent = self
            .get("StockholdersEquity")
            .or_else(|| self.explicit_parent_equity_components())?;
        let residual = assets
            .amount
            .checked_sub(liabilities.amount)?
            .checked_sub(parent.amount)?;
        if residual < Decimal::ZERO {
            return None;
        }
        let inputs = assets.merge(liabilities).merge(parent.clone());
        let ordinary = match total_equity {
            Some(equity) => {
                Some(equity.difference(parent, "consolidated equity less parent equity")?)
            }
            None => None,
        };
        let direct_ordinary = self
            .get("MinorityInterest")
            .or_else(|| self.get("NonredeemableNoncontrollingInterest"));
        if let (Some(derived), Some(direct)) = (&ordinary, &direct_ordinary)
            && derived.amount != direct.amount
        {
            return None;
        }
        let ordinary = ordinary.or(direct_ordinary);
        let temporary = self.get("RedeemableNoncontrollingInterestEquityCarryingAmount");
        if residual == Decimal::ZERO {
            if temporary
                .as_ref()
                .is_some_and(|value| value.amount != Decimal::ZERO)
                || ordinary
                    .as_ref()
                    .is_some_and(|value| value.amount != Decimal::ZERO)
            {
                return None;
            }
            return Some(inputs.with_amount(Decimal::ZERO, "consolidated assets equal evidenced liabilities plus parent equity; no residual noncontrolling or mezzanine equity at filing precision"));
        }
        match (ordinary, temporary) {
            (Some(ordinary), Some(temporary)) if ordinary.amount >= Decimal::ZERO && temporary.amount > Decimal::ZERO && ordinary.amount.checked_add(temporary.amount)? == residual => {
                Some(inputs.merge(ordinary).merge(temporary).with_amount(residual, "ordinary and separately reported redeemable noncontrolling claims reconcile to consolidated assets less liabilities and parent equity"))
            }
            (Some(ordinary), None) if ordinary.amount == residual => {
                Some(inputs.merge(ordinary).with_amount(residual, "noncontrolling equity reconciles to consolidated assets less liabilities and parent equity"))
            }
            (None, Some(temporary)) if temporary.amount == residual => {
                Some(inputs.merge(temporary).with_amount(residual, "separately reported redeemable noncontrolling equity fully reconciles the residual after liabilities and parent equity"))
            }
            _ => None,
        }
    }

    fn primary_liability_sum(&self) -> Option<SourceValue> {
        let table = self.statement?;
        let current_index = table
            .rows
            .iter()
            .position(|row| row.tag == "LiabilitiesCurrent")?;
        let subsequent = table.rows.get(current_index.checked_add(1)?..)?;
        let mut total = self.get("LiabilitiesCurrent")?;
        let mut used = BTreeSet::new();
        for row in subsequent {
            if parent_equity_component(&row.tag)
                || row.tag == "PreferredStockValue"
                || row.tag == "StockholdersEquity"
                || row.tag
                    == "StockholdersEquityIncludingPortionAttributableToNoncontrollingInterest"
                || row.tag == "RedeemableNoncontrollingInterestEquityCarryingAmount"
            {
                return (!used.is_empty()).then_some(total);
            }
            if row.tag == "CommitmentsAndContingencies" && row.amount == Decimal::ZERO {
                continue;
            }
            if !NONCURRENT_LIABILITY_COMPONENTS.contains(&row.tag.as_str())
                || row.amount < Decimal::ZERO
                || !used.insert(row.tag.as_str())
            {
                return None;
            }
            total = total.sum(
                self.inline(row)?,
                "sum of explicitly presented liability lines before the filed equity section",
            )?;
        }
        None
    }

    fn explicit_parent_equity_components(&self) -> Option<SourceValue> {
        let table = self.statement?;
        let total_index = table.rows.iter().position(|row| {
            row.tag == "StockholdersEquityIncludingPortionAttributableToNoncontrollingInterest"
        })?;
        let liability_index = table.rows.iter().position(|row| row.tag == "Liabilities")?;
        let parent = table
            .rows
            .get(liability_index.checked_add(1)?..total_index)?;
        let mut seen = BTreeSet::new();
        let mut components = parent.iter().filter(|row| {
            !matches!(
                row.tag.as_str(),
                "MinorityInterest"
                    | "NonredeemableNoncontrollingInterest"
                    | "RedeemableNoncontrollingInterestEquityCarryingAmount"
            ) && (row.tag != "CommitmentsAndContingencies" || !row.amount.is_zero())
        });
        let first = components.next()?;
        if !parent_equity_component(&first.tag) && first.tag != "PreferredStockValue" {
            return None;
        }
        seen.insert(first.tag.as_str());
        let mut total = self.inline(first)?;
        if matches!(
            first.tag.as_str(),
            "TreasuryStockCommonValue" | "TreasuryStockValue"
        ) && total.amount > Decimal::ZERO
        {
            total.amount = total.amount.checked_mul(Decimal::NEGATIVE_ONE)?;
        }
        for row in components {
            if (!parent_equity_component(&row.tag) && row.tag != "PreferredStockValue")
                || !seen.insert(row.tag.as_str())
            {
                return None;
            }
            let mut component = self.inline(row)?;
            if matches!(
                row.tag.as_str(),
                "TreasuryStockCommonValue" | "TreasuryStockValue"
            ) && component.amount > Decimal::ZERO
            {
                component.amount = component.amount.checked_mul(Decimal::NEGATIVE_ONE)?;
            }
            total = total.sum(component, "explicitly additive parent-equity components after total liabilities, excluding separately labeled noncontrolling equity")?;
        }
        (seen.contains("RetainedEarningsAccumulatedDeficit")
            && (seen.contains("CommonStockValue") || seen.contains("CommonStockValueOutstanding")))
        .then_some(total)
    }
}

fn agreeing_amount(values: Vec<SourceValue>) -> Option<(Decimal, SourceValue)> {
    let mut values = values.into_iter();
    let first = values.next()?;
    let amount = first.amount;
    let evidence = values.try_fold(first, |evidence, row| {
        (row.amount == amount).then(|| evidence.merge(row))
    })?;
    Some((amount, evidence))
}

fn share_units(html: &str) -> BTreeSet<&str> {
    html.split("<xbrli:unit ")
        .skip(1)
        .filter_map(|chunk| {
            let (tag, rest) = chunk.split_once('>')?;
            let (body, _) = rest.split_once("</xbrli:unit>")?;
            if body.contains("<xbrli:divide")
                || !body.contains("<xbrli:measure>xbrli:shares</xbrli:measure>")
            {
                return None;
            }
            attribute(tag, "id")
        })
        .collect()
}

fn parent_equity_component(tag: &str) -> bool {
    matches!(
        tag,
        "CommonStockValue"
            | "CommonStockValueOutstanding"
            | "AdditionalPaidInCapital"
            | "AdditionalPaidInCapitalCommonStock"
            | "RetainedEarningsAccumulatedDeficit"
            | "AccumulatedOtherComprehensiveIncomeLossNetOfTax"
            | "TreasuryStockCommonValue"
            | "TreasuryStockValue"
    )
}

const NONCURRENT_LIABILITY_COMPONENTS: &[&str] = &[
    "LongTermDebtNoncurrent",
    "LongTermDebtAndCapitalLeaseObligations",
    "OperatingLeaseLiabilityNoncurrent",
    "FinanceLeaseLiabilityNoncurrent",
    "AccruedIncomeTaxesNoncurrent",
    "DeferredRevenueNoncurrent",
    "OtherLiabilitiesNoncurrent",
    "DeferredIncomeTaxLiabilitiesNet",
    "ContractWithCustomerLiabilityNoncurrent",
    "DeferredTaxAndOtherLiabilitiesNoncurrent",
    "OtherLiabilitiesAndDeferredRevenueNoncurrent",
    "PensionAndOtherPostretirementDefinedBenefitPlansLiabilitiesNoncurrent",
    "OtherAccruedLiabilitiesNoncurrent",
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        model::{Dataset, FilingEvidence, RawPayload},
        sources::companyfacts::{
            FilingChoice,
            balance_html::{BalanceRow, BalanceStatement},
            documents::filing_documents,
            normalized::Scope,
        },
    };
    use serde_json::Map;

    const DATE: &str = "2026-09-30";
    const ACCESSION: &str = "0000000123-26-000001";
    const FILED: &str = "2026-11-05";

    fn row(tag: &str, amount: i64) -> BalanceRow {
        BalanceRow {
            tag: tag.into(),
            label: tag.into(),
            amount: amount.into(),
            location: format!("sec-inline:fixture#{tag}"),
        }
    }

    #[test]
    fn primary_liability_line_sum_reconciles_distinct_minority_claims() {
        let filing = FilingChoice {
            filing_date: FILED.into(),
            accession: ACCESSION.into(),
            form: "10-Q".into(),
        };
        let gaap = Map::new();
        let scope = Scope {
            gaap: &gaap,
            filing: &filing,
            end: DATE,
            currency: Some("USD"),
            as_of: "2026-12-07",
            documents: None,
        };
        let balance = BalanceStatement {
            currency: "USD".into(),
            rows: vec![
                row("Assets", 1_200),
                row("LiabilitiesCurrent", 410),
                row("OperatingLeaseLiabilityNoncurrent", 110),
                row("LongTermDebtNoncurrent", 300),
                row("OtherLiabilitiesNoncurrent", 70),
                row("RedeemableNoncontrollingInterestEquityCarryingAmount", 10),
                row("StockholdersEquity", 280),
                row("NonredeemableNoncontrollingInterest", 20),
                row(
                    "StockholdersEquityIncludingPortionAttributableToNoncontrollingInterest",
                    300,
                ),
                row("LiabilitiesAndStockholdersEquity", 1_200),
            ],
        };
        let evidence = Evidence {
            scope: &scope,
            statement: Some(&balance),
            document: None,
            notes: None,
        };
        assert_eq!(
            evidence.minority_claim().map(|fact| fact.amount),
            Some(Decimal::from(30))
        );
        let mut incomplete = balance.clone();
        incomplete
            .rows
            .retain(|row| row.tag != "OtherLiabilitiesNoncurrent");
        let evidence = Evidence {
            scope: &scope,
            statement: Some(&incomplete),
            document: None,
            notes: None,
        };
        assert!(evidence.minority_claim().is_none());
    }

    #[test]
    fn preferred_authorized_and_unissued_must_share_the_exact_whole_issuer_date()
    -> crate::error::Result<()> {
        let reporting = FilingEvidence {
            form: "10-Q".into(),
            accession: ACCESSION.into(),
            filing_date: FILED.into(),
            report_date: Some(DATE.into()),
            primary_document: "quarter.htm".into(),
            items: None,
            amended_annual: false,
            non_reliance: false,
        };
        let html = format!(
            r#"
            <xbrli:context id="current"><xbrli:entity><xbrli:identifier scheme="sec">123</xbrli:identifier></xbrli:entity><xbrli:period><xbrli:instant>{DATE}</xbrli:instant></xbrli:period></xbrli:context>
            <xbrli:context id="prior"><xbrli:entity><xbrli:identifier scheme="sec">123</xbrli:identifier></xbrli:entity><xbrli:period><xbrli:instant>2025-09-30</xbrli:instant></xbrli:period></xbrli:context>
            <xbrli:unit id="shares"><xbrli:measure>xbrli:shares</xbrli:measure></xbrli:unit>
            <ix:nonFraction contextRef="current" id="authorized" unitRef="shares" decimals="INF" name="us-gaap:PreferredStockSharesAuthorized" scale="6">5</ix:nonFraction>
            <ix:nonFraction contextRef="current" id="unissued" unitRef="shares" decimals="INF" name="registrant:PreferredStockSharesUnissued" scale="6">5</ix:nonFraction>
        "#
        );
        let cases = [
            (html.clone(), Some(Decimal::ZERO)),
            (html.replace("decimals=\"INF\"", "decimals=\"-6\""), None),
            (
                html.replace(
                    r#"contextRef="current" id="unissued""#,
                    r#"contextRef="prior" id="unissued""#,
                ),
                None,
            ),
            (
                html.replace(
                    ">5</ix:nonFraction>\n            <ix:nonFraction", "><ix:nonFraction",
                ).replace("<ix:nonFraction contextRef=\"current\" id=\"authorized\"", "<td><p>Preferred shares, <ix:nonFraction contextRef=\"current\" id=\"authorized\"")
                    .replace("</ix:nonFraction>\n        ", "</ix:nonFraction></ix:nonFraction> shares authorized and unissued</p></td>\n        ")
                    .replace("decimals=\"INF\"", "decimals=\"-6\""),
                Some(Decimal::ZERO),
            ),
            (
                html.replace(
                    r#"name="registrant:PreferredStockSharesUnissued" scale="6">5"#,
                    r#"name="registrant:PreferredStockSharesUnissued" scale="6">4"#,
                ),
                None,
            ),
        ];
        let gaap = Map::new();
        let filing = FilingChoice::from(&reporting);
        let scope = Scope {
            gaap: &gaap,
            filing: &filing,
            end: DATE,
            currency: Some("USD"),
            as_of: "2026-12-07",
            documents: None,
        };
        for (body, expected) in cases {
            let payload = [RawPayload::new(
                "sec/Archives/edgar/data/123/000000012326000001/quarter.htm",
                Dataset::QuarterlyReport,
                Some("cik:0000000123".into()),
                "2026-12-07T22:00:00Z",
                body.into_bytes(),
            )?];
            let documents = filing_documents(
                "0000000123",
                "cik:0000000123",
                std::slice::from_ref(&reporting),
                &payload,
                "2026-12-07",
            )?;
            let evidence = Evidence {
                scope: &scope,
                statement: None,
                document: documents.get(ACCESSION),
                notes: None,
            };
            assert_eq!(evidence.preferred_claim().map(|fact| fact.amount), expected);
        }
        Ok(())
    }
}
