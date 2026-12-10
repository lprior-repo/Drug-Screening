//! Recover balance claims from corroborated consolidated facts and identities.
mod capital_equity;
use std::collections::BTreeMap;

use rust_decimal::Decimal;

use crate::model::{SecFactState, SecFactValue};

use super::{
    PeriodKind, balance_html::BalanceStatement, balance_notes::DatedNoteRows, capital_financing,
    concept_value, documents::FilingDocument, normalized::Scope,
};

pub(super) fn augment(
    fields: &mut BTreeMap<String, SecFactValue>,
    scope: &Scope<'_>,
    statement: Option<&BalanceStatement>,
    asset_statement: Option<&BalanceStatement>,
    document: Option<&FilingDocument<'_>>,
) {
    let evidence = Evidence {
        scope,
        statement,
        document,
        notes: document
            .zip(scope.currency)
            .and_then(|(document, currency)| DatedNoteRows::extract(document, scope.end, currency)),
    };
    let assets = Evidence {
        statement: asset_statement,
        scope,
        document,
        notes: None,
    };
    fill(fields, "cashAndCashEquivalents", assets.cash());
    let restricted_marketables = assets.statement.and_then(|table| {
        table.rows.iter().find(|row| {
            row.amount > Decimal::ZERO
                && CURRENT_INVESTMENT_TAGS.contains(&row.tag.as_str())
                && restricted_investment_label(&row.label)
        })
    });
    if let Some(row) = restricted_marketables {
        if let Some(fact) = fields.get_mut("shortTermInvestments") {
            fact.state = SecFactState::Conflict;
            fact.amount = None;
            fact.reason = Some("the filed current securities line is restricted or held in trust; available excess cash is unresolved".into());
            fact.locations.push(row.location.clone());
        }
    } else {
        fill(fields, "shortTermInvestments", assets.investments());
    }
    fill(fields, "totalDebt", evidence.debt());
    let leases = amount(fields, "totalDebt").and_then(|debt| evidence.incremental_leases(debt));
    let lease_key = "financeLeasesOutsideDebt";
    if (evidence.separately_reported_finance_lease()
        || leases
            .as_ref()
            .is_some_and(|lease| lease.amount > Decimal::ZERO))
        && amount(fields, lease_key).is_some_and(|fact| fact.amount == Some(Decimal::ZERO))
    {
        if let Some(fact) = leases
            .filter(|lease| lease.amount > Decimal::ZERO)
            .and_then(SourceValue::into_fact)
        {
            fields.insert(lease_key.into(), fact);
        } else if let Some(fact) = fields.get_mut(lease_key) {
            fact.state = SecFactState::Conflict;
            fact.amount = None;
            fact.reason = Some("the primary statement has a separate positive finance-lease line; full overlap with the tagged debt is unresolved".into());
            if let Some(table) = evidence.statement {
                for tag in [
                    "FinanceLeaseLiabilityNoncurrent",
                    "FinanceLeaseLiabilityCurrent",
                ] {
                    if let Some(row) = table.get(tag) {
                        fact.locations.push(row.location.clone());
                    }
                }
            }
        }
    } else {
        fill(fields, lease_key, leases);
    }
    evidence.reconcile_capital_claims(fields);
}

fn amount<'a>(fields: &'a BTreeMap<String, SecFactValue>, name: &str) -> Option<&'a SecFactValue> {
    fields
        .get(name)
        .filter(|fact| fact.state == SecFactState::Value && fact.amount.is_some())
}

fn fill(fields: &mut BTreeMap<String, SecFactValue>, key: &str, value: Option<SourceValue>) {
    if fields
        .get(key)
        .is_some_and(|fact| fact.state != SecFactState::Missing)
    {
        return;
    }
    if let Some(fact) = value.and_then(SourceValue::into_fact) {
        fields.insert(key.into(), fact);
    }
}

#[derive(Clone)]
struct SourceValue {
    amount: Decimal,
    currency: String,
    concepts: Vec<String>,
    locations: Vec<String>,
    transformations: Vec<String>,
}

impl SourceValue {
    fn from_fact(fact: &SecFactValue) -> Option<Self> {
        Some(Self {
            amount: fact.amount?,
            currency: fact.unit.clone(),
            concepts: fact.concepts.clone(),
            locations: fact.locations.clone(),
            transformations: Vec::new(),
        })
    }

    fn into_fact(mut self) -> Option<SecFactValue> {
        if self.amount < Decimal::ZERO || self.locations.is_empty() {
            return None;
        }
        self.concepts.sort();
        self.concepts.dedup();
        self.locations.sort();
        self.locations.dedup();
        Some(SecFactValue {
            state: SecFactState::Value,
            amount: Some(self.amount),
            unit: self.currency,
            concepts: self.concepts,
            locations: self.locations,
            transformations: self.transformations,
            start_date: None,
            reason: None,
        })
    }

    fn with_amount(mut self, amount: Decimal, explanation: &str) -> Self {
        self.amount = amount;
        self.transformations.push(explanation.into());
        self
    }

    fn merge(mut self, other: Self) -> Self {
        self.concepts.extend(other.concepts);
        self.locations.extend(other.locations);
        self.transformations.extend(other.transformations);
        self
    }

    fn sum(self, other: Self, explanation: &str) -> Option<Self> {
        let amount = self.amount.checked_add(other.amount)?;
        Some(self.merge(other).with_amount(amount, explanation))
    }

    fn difference(self, other: Self, explanation: &str) -> Option<Self> {
        let amount = self.amount.checked_sub(other.amount)?;
        Some(self.merge(other).with_amount(amount, explanation))
    }
}

struct Evidence<'a> {
    scope: &'a Scope<'a>,
    statement: Option<&'a BalanceStatement>,
    document: Option<&'a FilingDocument<'a>>,
    notes: Option<DatedNoteRows>,
}

impl Evidence<'_> {
    fn get(&self, tag: &str) -> Option<SourceValue> {
        let currency = self.scope.currency?;
        let archived = concept_value(
            self.scope.gaap,
            tag,
            currency,
            PeriodKind::Instant,
            self.scope.filing,
            self.scope.end,
            self.scope.as_of,
        )
        .ok()?;
        let inline = self.statement.and_then(|statement| statement.get(tag));
        let mut mapped = match (archived, inline) {
            (Some(facts), row) => {
                let first = facts.first()?;
                if row.is_some_and(|row| row.amount != first.amount) {
                    return None;
                }
                SourceValue {
                    amount: first.amount,
                    currency: currency.into(),
                    concepts: vec![tag.into()],
                    locations: facts.into_iter().map(|fact| fact.pointer).collect(),
                    transformations: Vec::new(),
                }
            }
            (None, Some(row)) => self.inline(row)?,
            (None, None) => return None,
        };
        if let Some(row) = inline {
            mapped.locations.push(row.location.clone());
        }
        Some(mapped)
    }

    fn inline(&self, row: &super::balance_html::BalanceRow) -> Option<SourceValue> {
        let currency = self.scope.currency?;
        Some(SourceValue {
            amount: row.amount,
            currency: currency.into(),
            concepts: vec![row.tag.clone()],
            locations: vec![row.location.clone()],
            transformations: vec![format!(
                "exact issuer, accession, currency and period; consolidated balance row: {}",
                row.label
            )],
        })
    }

    fn by_label(&self, labels: &[&str]) -> Option<SourceValue> {
        let statement = self.statement?;
        let mut matches = statement
            .rows
            .iter()
            .filter(|row| labels.contains(&row.label.as_str()));
        let only = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        self.inline(only)
    }

    fn cash(&self) -> Option<SourceValue> {
        self.get("CashAndCashEquivalentsAtCarryingValue")
            .or_else(|| self.by_label(&["cash and cash equivalents"]))
            .or_else(|| self.get("CashCashEquivalentsRestrictedCashAndRestrictedCashEquivalents")?.difference(
                self.get("RestrictedCashAndCashEquivalents")?,
                "total cash and restricted cash less separately reported restricted cash and cash equivalents",
            ))
    }

    fn investments(&self) -> Option<SourceValue> {
        self.get("ShortTermInvestments")
            .or_else(|| self.current_asset_investments())
            .or_else(|| {
                let row = self.statement?.get("MarketableSecuritiesCurrent")?;
                if !restricted_investment_label(&row.label) { return self.get("MarketableSecuritiesCurrent"); }
                None
            })
            .or_else(|| self.get("CashCashEquivalentsAndShortTermInvestments")?.difference(self.cash()?, "filed total cash and short-term investments less separately supported unrestricted cash"))
            .or_else(|| self.prove_absent_investments())
    }

    fn current_asset_investments(&self) -> Option<SourceValue> {
        let table = self.statement?;
        let subtotal = table
            .rows
            .iter()
            .position(|row| row.tag == "AssetsCurrent")?;
        let mut matches = table.rows.get(..subtotal)?.iter().filter(|row| {
            let label = row
                .label
                .split_once(" (note")
                .map_or(row.label.as_str(), |(text, _)| text);
            if row.tag.contains("Noncurrent") || restricted_investment_label(&row.label) {
                return false;
            }
            matches!(
                label,
                "short-term investments"
                    | "short term investments"
                    | "current investments"
                    | "marketable securities"
                    | "marketable debt securities"
                    | "short-term marketable securities"
                    | "short-term marketable debt securities"
            ) || (matches!(label, "investments" | "current securities")
                && CURRENT_INVESTMENT_TAGS.contains(&row.tag.as_str()))
                || (row.tag == "Investments"
                    && label == "investments"
                    && self.reported_investments_outside_cash(row.amount).is_some())
        });
        let only = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        let value = self.inline(only)?;
        if only.tag == "Investments" {
            let mut explained = value.with_amount(only.amount,
                "the filed cash-equivalents note separately identifies the current Investments balance as short-term");
            explained.locations.push(format!(
                "sec-inline:{}#text-byte-{}",
                self.document?.hash,
                self.reported_investments_outside_cash(only.amount)?
            ));
            Some(explained)
        } else {
            Some(value)
        }
    }

    fn reported_investments_outside_cash(&self, amount: Decimal) -> Option<usize> {
        let document = self.document?;
        let date = super::parse_date(self.scope.end).ok()?;
        let date = format!("{} {}, {}", date.month(), date.day(), date.year()).to_ascii_lowercase();
        let marker = format!(" million of short-term investments as of {date}");
        document
            .html
            .match_indices("short-term investments")
            .take(64)
            .find_map(|(index, _)| {
                let left = index.saturating_sub(8_000);
                let right = index.saturating_add(2_000).min(document.html.len());
                let start = (left..=left.saturating_add(3))
                    .find(|position| document.html.is_char_boundary(*position))?;
                let end = (right.saturating_sub(3)..=right)
                    .rev()
                    .find(|position| document.html.is_char_boundary(*position))?;
                let text = super::balance_html::rendered_text(document.html.get(start..end)?);
                let (prefix, _) = text.split_once(&marker)?;
                let (_, amounts) = prefix.rsplit_once("cash equivalents consist of ")?;
                let (_, values) = amounts
                    .split_once(" and excludes $")
                    .filter(|_| amounts.len() <= 320)?;
                let (value, _) = values.split_once(" million and $")?;
                let reported = Decimal::from_str_exact(&value.trim().replace(',', "")).ok()?;
                let scaled = amount.checked_div(Decimal::from(1_000_000))?;
                (scaled.round_dp(reported.scale()) == reported).then_some(index)
            })
    }

    fn prove_absent_investments(&self) -> Option<SourceValue> {
        let table = self.statement?;
        let subtotal = table
            .rows
            .iter()
            .position(|row| row.tag == "AssetsCurrent")?;
        let constituents = table.rows.get(..subtotal)?;
        let total = self.get("AssetsCurrent")?;
        let recognized = constituents
            .iter()
            .filter(|row| row.amount != Decimal::ZERO);
        let mut evidence = total.clone();
        let mut sum = Decimal::ZERO;
        let mut tags = std::collections::BTreeSet::new();
        for row in recognized {
            if !NON_INVESTMENT_CURRENT_ASSETS.contains(&row.tag.as_str()) || !tags.insert(&row.tag)
            {
                return None;
            }
            sum = sum.checked_add(row.amount)?;
            evidence = evidence.merge(self.inline(row)?);
        }
        (sum == total.amount).then(|| evidence.with_amount(Decimal::ZERO,
            "consolidated current-asset subtotal reconciles exactly to identified non-investment lines at filing precision"))
    }

    fn debt(&self) -> Option<SourceValue> {
        self.get("DebtAndCapitalLeaseObligations")
            .or_else(|| self.inline_combined_finance_debt())
            .or_else(|| self.get("DebtLongtermAndShorttermCombinedAmount"))
            .or_else(|| self.filed_total_debt())
            .or_else(|| self.debt_from_reported_maturities())
            .or_else(|| self.debt_with_leases_and_no_short_term_draws())
            .or_else(|| {
                let aggregate = self.get("DebtCurrent").or_else(|| self.by_label(&["short-term debt and current maturities of long-term debt", "short-term borrowings and current portion of long-term debt", "current debt"]))?;
                let noncurrent = self.get("LongTermDebtAndCapitalLeaseObligations")
                    .or_else(|| self.get("LongTermDebtNoncurrent"))?;
                aggregate.sum(noncurrent, "explicit aggregate current debt plus separately reported noncurrent debt; current maturities counted once")
            })
            .or_else(|| self.balance_line_debt())
    }

    fn debt_with_leases_and_no_short_term_draws(&self) -> Option<SourceValue> {
        if ["ShortTermBorrowings", "CommercialPaper", "DebtCurrent"]
            .iter()
            .any(|tag| {
                self.get(tag)
                    .is_some_and(|value| value.amount > Decimal::ZERO)
            })
        {
            return None;
        }
        let document = self.document?;
        let offset = capital_financing::no_short_term_program_draws(document, self.scope.end)?;
        let mut debt = self.get("LongTermDebtAndCapitalLeaseObligationsCurrent")?.sum(
            self.get("LongTermDebtAndCapitalLeaseObligations")?,
            "filed current and noncurrent debt include finance leases and the dated financing section expressly leaves no short-term program draw to add",
        )?;
        debt.locations
            .push(format!("sec-inline:{}#text-byte-{offset}", document.hash));
        Some(debt)
    }

    fn debt_from_reported_maturities(&self) -> Option<SourceValue> {
        let short = self.get("ShortTermBorrowings")?;
        let noncurrent = self.get("LongTermDebtNoncurrent")?;
        let current = self.get("LongTermDebtCurrent").or_else(|| {
            self.inline(self.notes.as_ref()?.unique(
                &["LongTermDebtCurrent"],
                &[
                    "current maturities of long-term debt",
                    "less: current maturities - term loan",
                ],
            )?)
        });
        let Some(current) = current else {
            if short.amount != Decimal::ZERO
                || [
                    "DebtCurrent",
                    "LongTermDebtCurrent",
                    "NotesPayableAndCurrentMaturitiesOfLongTermDebt",
                    "LongTermDebtAndCapitalLeaseObligationsCurrent",
                ]
                .iter()
                .any(|tag| {
                    self.statement
                        .and_then(|table| table.get(tag))
                        .is_some_and(|row| row.amount > Decimal::ZERO)
                })
            {
                return None;
            }
            let document = self.document?;
            let offset = capital_financing::no_short_term_debt(document, self.scope.end)?;
            let mut proof = noncurrent.sum(short,
                "the consolidated filing expressly excludes all short-term debt balances at the balance date; the primary balance corroborates the zero and the total noncurrent debt")?;
            proof
                .locations
                .push(format!("sec-inline:{}#text-byte-{offset}", document.hash));
            return Some(proof);
        };
        current
            .sum(noncurrent, "filed current and noncurrent long-term debt")?
            .sum(
                short,
                "same-period separately reported short-term borrowing",
            )
    }

    fn filed_total_debt(&self) -> Option<SourceValue> {
        let notes = self.notes.as_ref()?;
        let components = self.dated_debt_components();
        if let Some(row) = notes.unique(
            &[
                "DebtLongTermAndShortTermCombinedAmountNet",
                "DebtLongtermAndShorttermCombinedAmount",
            ],
            &["total debt", "total consolidated debt", "total borrowings"],
        ) {
            let total = self.inline(row)?;
            return match components {
                Some(known) if known.amount == total.amount => Some(total.merge(known)),
                Some(_) => None,
                None => Some(total),
            };
        }
        let row = notes.unique(
            &["LongTermDebt"],
            &["total debt", "total consolidated debt"],
        )?;
        let matched = components?;
        (matched.amount == row.amount).then(|| {
            self.inline(row).map(|note| note.merge(matched).with_amount(
                row.amount, "the unqualified total-debt line in the dated debt note reconciles to the reported debt components",
            ))
        }).flatten()
    }

    fn dated_debt_components(&self) -> Option<SourceValue> {
        let noncurrent = self.get("LongTermDebtNoncurrent")?;
        let aggregate = match (
            self.get("DebtCurrent"),
            self.get("NotesPayableAndCurrentMaturitiesOfLongTermDebt")
                .or_else(|| {
                    self.by_label(&["notes payable and current maturities of long-term debt"])
                }),
        ) {
            (Some(standard), Some(notes)) if standard.amount == notes.amount => {
                Some(standard.merge(notes))
            }
            (Some(_), Some(_)) => return None,
            (standard, notes) => standard.or(notes),
        };
        if let Some(current) = aggregate {
            return current.sum(
                noncurrent,
                "same-date aggregate current and noncurrent debt components",
            );
        }
        let long = self.get("LongTermDebtCurrent")?.sum(
            noncurrent,
            "same-date current and noncurrent long-term debt",
        )?;
        match self.get("ShortTermBorrowings") {
            Some(short) => long.sum(
                short,
                "add separately reported short-term borrowing to the long-term debt components",
            ),
            None => Some(long),
        }
    }

    fn inline_combined_finance_debt(&self) -> Option<SourceValue> {
        let current = self.by_label(&[
            "current portion of debt and finance leases",
            "debt and finance leases, current",
            "current debt and finance lease obligations",
        ])?;
        let noncurrent = self.by_label(&[
            "debt and finance leases, net of current portion",
            "debt and finance leases, noncurrent",
            "noncurrent debt and finance lease obligations",
        ])?;
        current.sum(noncurrent, "the primary balance groups debt and finance leases into two separately classified current and noncurrent amounts")
    }

    fn balance_line_debt(&self) -> Option<SourceValue> {
        let terms = self.liability_group("Assets", "LiabilitiesCurrent")?;
        let final_terms = self.liability_group("LiabilitiesCurrent", "Liabilities")?;
        let total = terms.0.sum(final_terms.0, "additive current and noncurrent consolidated debt lines; both liability sections reconcile exactly")?;
        Some(total)
    }

    fn liability_group(&self, start: &str, end: &str) -> Option<(SourceValue, SourceValue)> {
        let table = self.statement?;
        let end = if end == "Liabilities" && table.get("LiabilitiesNoncurrent").is_some() {
            "LiabilitiesNoncurrent"
        } else {
            end
        };
        let start_index = table.rows.iter().position(|row| row.tag == start)?;
        let end_index = table.rows.iter().position(|row| row.tag == end)?;
        let rows = table.rows.get(start_index.checked_add(1)?..end_index)?;
        let subtotal = self.get(end)?;
        let expected = if end == "Liabilities" {
            subtotal.amount.checked_sub(self.get(start)?.amount)?
        } else {
            subtotal.amount
        };
        let mut evidence = subtotal;
        let mut total = Decimal::ZERO;
        let mut debt = Decimal::ZERO;
        let mut leases = Decimal::ZERO;
        let mut seen = std::collections::BTreeSet::new();
        for row in rows.iter().filter(|row| row.amount != Decimal::ZERO) {
            if row.amount < Decimal::ZERO || !seen.insert(&row.tag) {
                return None;
            }
            let tag = row.tag.as_str();
            if PRIMARY_DEBT_LINES.contains(&tag) {
                debt = debt.checked_add(row.amount)?;
            } else if PRIMARY_LEASE_LINES.contains(&tag) {
                leases = leases.checked_add(row.amount)?;
            } else if !SPECIFIC_NONFINANCING_LIABILITY_LINES.contains(&tag) {
                return None;
            }
            total = total.checked_add(row.amount)?;
            evidence = evidence.merge(self.inline(row)?);
        }
        (total == expected).then(|| (
            evidence.clone().with_amount(debt, "debt subtotal from non-overlapping classified liability rows"),
            evidence.with_amount(leases, "incremental finance-lease subtotal from non-overlapping classified liability rows"),
        ))
    }

    fn separately_reported_finance_lease(&self) -> bool {
        self.statement.is_some_and(|table| {
            [
                "FinanceLeaseLiabilityCurrent",
                "FinanceLeaseLiabilityNoncurrent",
            ]
            .iter()
            .any(|tag| table.get(tag).is_some_and(|row| row.amount > Decimal::ZERO))
        })
    }

    fn no_finance_leases(&self) -> Option<SourceValue> {
        if [
            "FinanceLeaseLiability",
            "FinanceLeaseLiabilityCurrent",
            "FinanceLeaseLiabilityNoncurrent",
            "CapitalLeaseObligations",
        ]
        .iter()
        .any(|tag| {
            self.get(tag)
                .is_some_and(|fact| fact.amount > Decimal::ZERO)
        }) {
            return None;
        }
        let document = self.document?;
        let (offset, sentence) = super::balance_html::no_finance_leases(document, self.scope.end)?;
        Some(SourceValue {
            amount: Decimal::ZERO,
            currency: self.scope.currency?.into(),
            concepts: vec!["explicitNoFinanceLeasesDisclosure".into()],
            locations: vec![format!("sec-inline:{}#text-byte-{offset}", document.hash)],
            transformations: vec![format!("same-period filing expressly states: {sentence}")],
        })
    }

    fn incremental_leases(&self, existing: &SecFactValue) -> Option<SourceValue> {
        let debt = existing.amount?;
        if let Some(leases) = self
            .separate_lease_rows(debt)
            .or_else(|| self.axis_positioned_finance_leases(existing))
            .or_else(|| self.filed_separate_finance_leases(existing))
            .or_else(|| self.classified_finance_leases(existing))
            .or_else(|| self.no_finance_leases())
            .or_else(|| self.reconciled_operating_leases())
        {
            return Some(leases);
        }

        let source_has = |name: &str| existing.concepts.iter().any(|tag| tag == name);
        let display_inclusive = self
            .inline_combined_finance_debt()
            .is_some_and(|fact| fact.amount == debt);
        if source_has("DebtAndCapitalLeaseObligations")
            || display_inclusive
            || (source_has("DebtCurrent") && source_has("LongTermDebtAndCapitalLeaseObligations"))
            || (source_has("LongTermDebtAndCapitalLeaseObligationsCurrent")
                && source_has("LongTermDebtAndCapitalLeaseObligations"))
        {
            return Some(SourceValue::from_fact(existing)?.with_amount(
                Decimal::ZERO,
                "selected current and noncurrent debt explicitly include finance leases",
            ));
        }
        let separate_current = self
            .statement
            .and_then(|table| table.get("FinanceLeaseLiabilityCurrent"))
            .is_some_and(|row| row.amount > Decimal::ZERO);
        if !separate_current && source_has("DebtCurrent") && source_has("LongTermDebtNoncurrent") {
            let noncurrent = self.get("FinanceLeaseLiabilityNoncurrent").or_else(|| {
                self.get("FinanceLeaseLiability")?.difference(
                    self.get("FinanceLeaseLiabilityCurrent")?,
                    "total finance leases less their explicitly reported current portion",
                )
            });
            if let Some(noncurrent) = noncurrent {
                let amt = noncurrent.amount;
                return Some(noncurrent.merge(SourceValue::from_fact(existing)?).with_amount(amt,
                    "aggregate current debt includes current finance leases, while the noncurrent debt tag excludes noncurrent finance leases"));
            }
        }
        let reported = self
            .get("FinanceLeaseLiability")
            .or_else(|| self.get("CapitalLeaseObligations"));
        if let Some(leases) = reported
            .as_ref()
            .filter(|lease| lease.amount == Decimal::ZERO)
        {
            return Some(leases.clone());
        }
        let combined_total = self
            .get("LongTermDebtAndCapitalLeaseObligationsIncludingCurrentMaturities")
            .or_else(|| {
                self.get("LongTermDebtAndCapitalLeaseObligationsCurrent")?
                    .sum(
                        self.get("LongTermDebtAndCapitalLeaseObligations")?,
                        "reported current and noncurrent debt with capital leases",
                    )
            });
        combined_total.and_then(|combined| {
            let short = self.get("ShortTermBorrowings").or_else(|| self.get("DebtCurrent")?.difference(self.get("LongTermDebtCurrent")?, "aggregate current debt less identified current long-term debt maturities"))?;
            if short.amount < Decimal::ZERO { return None; }
            let inclusive = combined.sum(short, "combined debt with capital leases plus separately scoped short-term borrowings")?;
            let outside = inclusive.amount.checked_sub(debt)?;
            if outside == Decimal::ZERO || reported.as_ref().is_some_and(|lease| lease.amount == outside) {
                return Some(inclusive.with_amount(outside, "lease-inclusive debt less selected total debt; the residual reconciles to reported finance leases or zero"));
            }
            None
        })
    }

    fn reconciled_operating_leases(&self) -> Option<SourceValue> {
        if self
            .get("FinanceLeaseLiability")
            .is_some_and(|lease| lease.amount > Decimal::ZERO)
        {
            return None;
        }
        let total = capital_financing::reported_lease_total(
            self.document?,
            self.scope.end,
            self.scope.currency?,
        )?;
        let operating = self.get("OperatingLeaseLiabilityCurrent")?.sum(
            self.get("OperatingLeaseLiabilityNoncurrent")?,
            "filed current and noncurrent operating lease liabilities",
        )?;
        if operating.amount != total.amount {
            return None;
        }
        Some(operating.merge(self.inline(&total)?).with_amount(
            Decimal::ZERO,
            "the dated note expressly reconciles all reported lease liabilities to the two balance lines, whose operating-lease amounts exhaust that total",
        ))
    }

    fn axis_positioned_finance_leases(&self, existing: &SecFactValue) -> Option<SourceValue> {
        if existing
            .concepts
            .iter()
            .any(|tag| tag.contains("CapitalLease") || tag.contains("FinanceLease"))
        {
            return None;
        }
        let (current, noncurrent, total) = capital_financing::placed_finance_leases(
            self.document?,
            self.scope.end,
            self.scope.currency?,
        )?;
        let evidence = |placement: &capital_financing::LeasePlacement| {
            let row = self.get(&placement.tag)?;
            if row.amount < placement.claim.amount {
                return None;
            }
            Some(self.inline(&placement.claim)?.merge(row).with_amount(
                placement.claim.amount,
                "the exact presentation-location axis places this finance lease in a separate non-debt balance line",
            ))
        };
        let leases = evidence(&current)?.sum(
            evidence(&noncurrent)?,
            "total finance leases reconcile to two exact non-debt balance lines",
        )?;
        Some(
            leases
                .merge(self.inline(&total)?)
                .merge(SourceValue::from_fact(existing)?),
        )
    }

    fn filed_separate_finance_leases(&self, debt: &SecFactValue) -> Option<SourceValue> {
        if debt
            .concepts
            .iter()
            .any(|tag| tag.contains("CapitalLease") || tag.contains("FinanceLease"))
        {
            return None;
        }
        let notes = self.notes.as_ref()?;
        let proof = |concepts: &[&str], labels: &[&str]| {
            let amount = self.inline(notes.unique(concepts, labels)?)?;
            let balance = self.by_label(labels)?;
            (amount.amount >= Decimal::ZERO && amount.amount <= balance.amount)
                .then(|| amount.merge(balance))
        };
        let current = proof(
            &["FinanceLeaseLiabilityCurrent", "FinanceLeaseLiability"],
            &["other current liabilities", "other accrued liabilities"],
        )?;
        let noncurrent = proof(
            &["FinanceLeaseLiabilityNoncurrent", "FinanceLeaseLiability"],
            &[
                "other long-term liabilities",
                "other noncurrent liabilities",
                "other non-current liabilities",
            ],
        )?;
        let total = self.inline(notes.unique(
            &["FinanceLeaseLiability"],
            &[
                "total finance lease liabilities",
                "total finance lease obligations",
            ],
        )?)?;
        let leases = current.sum(noncurrent, "finance-lease note locates the two separately reported portions in current and noncurrent other liabilities")?;
        let amount = leases.amount;
        (amount == total.amount).then(|| {
            leases.merge(total).with_amount(
                amount,
                "the dated finance-lease total reconciles to the two non-debt balance placements",
            )
        })
    }

    fn classified_finance_leases(&self, debt: &SecFactValue) -> Option<SourceValue> {
        if debt
            .concepts
            .iter()
            .any(|tag| tag.contains("CapitalLease") || tag.contains("FinanceLease"))
        {
            return None;
        }
        let (current, noncurrent, total) = capital_financing::classified_finance_leases(
            self.document?,
            self.scope.end,
            self.scope.currency?,
        )?;
        let reconcile = |placement: &super::balance_html::BalanceRow| {
            let balance = self.by_label(&[&placement.label])?;
            (placement.amount <= balance.amount)
                .then(|| self.inline(placement).map(|claim| claim.merge(balance)))
                .flatten()
        };
        let claims = reconcile(&current)?.sum(reconcile(&noncurrent)?,
            "filed balance-sheet classification reconciles both finance-lease claims to separate non-debt lines")?;
        Some(
            claims
                .merge(self.inline(&total)?)
                .merge(SourceValue::from_fact(debt)?),
        )
    }

    fn separate_lease_rows(&self, debt: Decimal) -> Option<SourceValue> {
        let (current_debt, current_lease) = self.liability_group("Assets", "LiabilitiesCurrent")?;
        let (noncurrent_debt, noncurrent_lease) =
            self.liability_group("LiabilitiesCurrent", "Liabilities")?;
        if current_debt.amount.checked_add(noncurrent_debt.amount)? != debt {
            return None;
        }
        current_lease.sum(noncurrent_lease, "lease liabilities in the exact additive current and noncurrent primary balance rows outside the selected debt")
    }
}

fn restricted_investment_label(label: &str) -> bool {
    [
        "restricted",
        "held in trust",
        "collateral",
        "escrow",
        "pledged",
    ]
    .iter()
    .any(|term| label.contains(term))
}

const NON_INVESTMENT_CURRENT_ASSETS: &[&str] = &[
    "CashAndCashEquivalentsAtCarryingValue",
    "CashCashEquivalentsRestrictedCashAndRestrictedCashEquivalents",
    "AccountsReceivableNetCurrent",
    "ReceivablesNetCurrent",
    "AccountsNotesAndOtherReceivablesNetCurrent",
    "AccountsNotesAndLoansReceivableNetCurrent",
    "InventoryNet",
    "PrepaidExpenseCurrent",
    "IncomeTaxesReceivable",
    "IncomeTaxesReceivableCurrent",
    "IncomeTaxReceivable",
    "PrepaidTaxes",
    "ContractWithCustomerAssetCurrent",
    "ContractWithCustomerAssetNetCurrent",
    "RestrictedCashCurrent",
    "RestrictedCashAndCashEquivalentsAtCarryingValue",
    "RestrictedCashAndCashEquivalentsCurrent",
    "SettlementAssetsCurrent",
];

const CURRENT_INVESTMENT_TAGS: &[&str] = &[
    "ShortTermInvestments",
    "MarketableSecuritiesCurrent",
    "AvailableForSaleSecuritiesDebtSecuritiesCurrent",
    "DebtSecuritiesAvailableForSaleExcludingAccruedInterestCurrent",
];

const PRIMARY_DEBT_LINES: &[&str] = &[
    "DebtCurrent",
    "ShortTermBorrowings",
    "LongTermDebtCurrent",
    "LongTermDebtNoncurrent",
    "LongTermDebtAndCapitalLeaseObligationsCurrent",
    "LongTermDebtAndCapitalLeaseObligations",
    "CommercialPaper",
    "LoansPayableCurrent",
    "LoansPayableNoncurrent",
];

const PRIMARY_LEASE_LINES: &[&str] = &[
    "FinanceLeaseLiabilityCurrent",
    "FinanceLeaseLiabilityNoncurrent",
    "FinanceLeaseLiability",
];

const SPECIFIC_NONFINANCING_LIABILITY_LINES: &[&str] = &[
    "AccountsPayableCurrent",
    "AccountsPayableAndAccruedLiabilitiesCurrent",
    "AccruedLiabilitiesCurrent",
    "EmployeeRelatedLiabilitiesCurrent",
    "IncomeTaxesPayable",
    "IncomeTaxesPayableCurrent",
    "AccruedIncomeTaxesCurrent",
    "ContractWithCustomerLiabilityCurrent",
    "ContractWithCustomerLiabilityNoncurrent",
    "DeferredRevenueCurrent",
    "DeferredRevenueNoncurrent",
    "OperatingLeaseLiabilityCurrent",
    "OperatingLeaseLiabilityNoncurrent",
    "DeferredIncomeTaxLiabilitiesNet",
    "PensionAndOtherPostretirementDefinedBenefitPlansLiabilitiesNoncurrent",
    "DefinedBenefitPlanNoncurrentLiabilities",
    "EnvironmentalRemediationLiabilityNoncurrent",
    "AssetRetirementObligationNoncurrent",
    "DividendsPayableCurrent",
];
