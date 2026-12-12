//! Capital-bridge findings for one filing, read from its iXBRL facts.
//!
//! Rules (deterministic, pure, no errors):
//! 1. Filer contexts: the entity scheme contains `sec.gov/CIK` and the entity id equals the
//!    CIK after stripping leading zeros from both sides. An empty CIK matches no context.
//!    Only filer contexts supply amounts; presence flags scan every fact.
//! 2. Undimensioned: no explicit dimension and no typed dimension. Instant periods only.
//! 3. `balance_date`: the latest instant date (ISO string order) among undimensioned filer
//!    contexts that carry a numeric fact (`NonFraction`, not nil, with a value) for
//!    `us-gaap:Assets` or `us-gaap:LiabilitiesAndStockholdersEquity`. `None` when there is
//!    no such context, in which case every amount field is `None`.
//! 4. Amount candidate: a `NonFraction`, non-nil fact with a value whose unit resolves via
//!    the document units to exactly `iso4217:USD`, in an undimensioned filer instant context
//!    dated `balance_date`. For each field the concepts are tried in priority order:
//!    - candidates that all agree (equal, or within half a unit of the coarser declared `decimals`, as
//!      when one figure is shown in thousands and in millions) yield the most precise one;
//!    - candidates that disagree make the concept ambiguous and the field `None`, without
//!      falling through to lower-priority concepts;
//!    - a concept with no candidates falls through to the next concept.
//!      A reported zero is a real `Some(0)`.
//! 5. Field priority lists (`us-gaap:` concepts), see the constants below. `cash` deliberately
//!    excludes the restricted-cash aggregate.
//! 6. `finance_lease_tags_present` / `operating_lease_tags_present`: any fact, in any context
//!    (dimensioned or not, any prefix), whose local name (text after the last `:`) starts with
//!    `FinanceLease` / `OperatingLease`. Nil facts and facts without a value count here too.

use rust_decimal::Decimal;

use super::types::{
    CapitalFindings, DimensionedAmount, FactKind, IxbrlDocument, IxbrlFact, SourcedAmount,
    XbrlContext, XbrlPeriod,
};

const FILER_SCHEME: &str = "sec.gov/CIK";
const USD: &str = "iso4217:USD";
const BALANCE_ANCHORS: &[&str] = &["us-gaap:Assets", "us-gaap:LiabilitiesAndStockholdersEquity"];
const CASH: &[&str] = &["us-gaap:CashAndCashEquivalentsAtCarryingValue"];
const CASH_WITH_RESTRICTED: &[&str] =
    &["us-gaap:CashCashEquivalentsRestrictedCashAndRestrictedCashEquivalents"];
const CASH_WITH_RESTRICTED_INCL_DISPOSAL: &[&str] = &[
    "us-gaap:CashCashEquivalentsRestrictedCashAndRestrictedCashEquivalentsIncludingDisposalGroupAndDiscontinuedOperations",
];
const INVESTMENT_LINES: &[&str] = &[
    "Investments",
    "LongTermInvestments",
    "MarketableSecuritiesNoncurrent",
    "AvailableForSaleSecuritiesDebtSecuritiesNoncurrent",
];
const RESTRICTED_CASH: &[&str] = &[
    "us-gaap:RestrictedCashAndCashEquivalentsAtCarryingValue",
    "us-gaap:RestrictedCash",
];
const RESTRICTED_CASH_CURRENT: &[&str] = &["us-gaap:RestrictedCashCurrent"];
const RESTRICTED_CASH_NONCURRENT: &[&str] = &["us-gaap:RestrictedCashNoncurrent"];
const SHORT_TERM_INVESTMENTS: &[&str] = &[
    "us-gaap:ShortTermInvestments",
    "us-gaap:MarketableSecuritiesCurrent",
    "us-gaap:AvailableForSaleSecuritiesDebtSecuritiesCurrent",
];
const DEBT_CURRENT: &[&str] = &["us-gaap:DebtCurrent", "us-gaap:LongTermDebtCurrent"];
const DEBT_NONCURRENT: &[&str] = &["us-gaap:LongTermDebtNoncurrent"];
const FINANCE_LEASE_CURRENT: &[&str] = &["us-gaap:FinanceLeaseLiabilityCurrent"];
const FINANCE_LEASE_NONCURRENT: &[&str] = &["us-gaap:FinanceLeaseLiabilityNoncurrent"];
const FINANCE_LEASE_TOTAL: &[&str] = &["us-gaap:FinanceLeaseLiability"];
const PREFERRED_STOCK: &[&str] = &[
    "us-gaap:PreferredStockValue",
    "us-gaap:PreferredStockValueOutstanding",
];
const NONCONTROLLING_INTEREST: &[&str] = &["us-gaap:MinorityInterest"];
const DEBT_TOTAL: &[&str] = &["us-gaap:LongTermDebt"];
const TEMPORARY_EQUITY: &[&str] = &[
    "us-gaap:TemporaryEquityCarryingAmountAttributableToParent",
    "us-gaap:TemporaryEquityCarryingAmount",
];
const MAX_DIMENSIONED: usize = 20;

/// Derives capital-bridge findings for the filer identified by `cik`. Pure and infallible.
#[must_use]
pub fn capital_findings(doc: &IxbrlDocument, cik: &str) -> CapitalFindings {
    let key = strip_leading_zeros(cik);
    let balance_date = balance_date(doc, key);
    let date = balance_date.as_deref();
    CapitalFindings {
        cash: resolve(doc, key, date, CASH),
        cash_with_restricted: resolve(doc, key, date, CASH_WITH_RESTRICTED),
        cash_with_restricted_incl_disposal: resolve(
            doc,
            key,
            date,
            CASH_WITH_RESTRICTED_INCL_DISPOSAL,
        ),
        other_cash_and_investment_facts: other_cash_facts(doc, key, date),
        restricted_cash: resolve(doc, key, date, RESTRICTED_CASH),
        restricted_cash_current: resolve(doc, key, date, RESTRICTED_CASH_CURRENT),
        restricted_cash_noncurrent: resolve(doc, key, date, RESTRICTED_CASH_NONCURRENT),
        short_term_investments: resolve(doc, key, date, SHORT_TERM_INVESTMENTS),
        debt_current: resolve(doc, key, date, DEBT_CURRENT),
        debt_noncurrent: resolve(doc, key, date, DEBT_NONCURRENT),
        finance_lease_current: resolve(doc, key, date, FINANCE_LEASE_CURRENT),
        finance_lease_noncurrent: resolve(doc, key, date, FINANCE_LEASE_NONCURRENT),
        finance_lease_total: resolve(doc, key, date, FINANCE_LEASE_TOTAL),
        preferred_stock: resolve(doc, key, date, PREFERRED_STOCK),
        noncontrolling_interest: resolve(doc, key, date, NONCONTROLLING_INTEREST),
        debt_total: resolve(doc, key, date, DEBT_TOTAL),
        temporary_equity: resolve(doc, key, date, TEMPORARY_EQUITY),
        finance_lease_dimensioned: dimensioned_finance_leases(doc, key, date),
        finance_lease_tags_present: has_local_prefix(doc, "FinanceLease"),
        operating_lease_tags_present: has_local_prefix(doc, "OperatingLease"),
        balance_date,
    }
}

/// Undimensioned `Cash*` and non-current investment USD facts at the balance date that no
/// dedicated field already carries, deduplicated by concept, context and amount.
fn other_cash_facts(doc: &IxbrlDocument, key: &str, date: Option<&str>) -> Vec<SourcedAmount> {
    let Some(date) = date else {
        return Vec::new();
    };
    let handled: Vec<&str> = [
        CASH,
        CASH_WITH_RESTRICTED,
        CASH_WITH_RESTRICTED_INCL_DISPOSAL,
    ]
    .into_iter()
    .flatten()
    .copied()
    .collect();
    let mut found: Vec<SourcedAmount> = Vec::new();
    for fact in &doc.facts {
        let local = local_name(&fact.concept);
        if !(local.starts_with("Cash") || INVESTMENT_LINES.contains(&local))
            || handled.contains(&fact.concept.as_str())
        {
            continue;
        }
        let Some(amount) = candidate_amount(doc, key, date, fact) else {
            continue;
        };
        let item = SourcedAmount {
            amount,
            unit: USD.to_owned(),
            concept: fact.concept.clone(),
            period_end: date.to_owned(),
            context_id: fact.context_ref.clone(),
        };
        if !found.contains(&item) {
            found.push(item);
        }
        if found.len() >= MAX_DIMENSIONED {
            break;
        }
    }
    found
}

/// `FinanceLease*` USD facts in dimensioned filer instant contexts at the balance date.
fn dimensioned_finance_leases(
    doc: &IxbrlDocument,
    key: &str,
    date: Option<&str>,
) -> Vec<DimensionedAmount> {
    let Some(date) = date else {
        return Vec::new();
    };
    doc.facts
        .iter()
        .filter(|fact| local_name(&fact.concept).starts_with("FinanceLease"))
        .filter_map(|fact| {
            if fact.kind != FactKind::NonFraction || fact.nil {
                return None;
            }
            let amount = fact.amount?;
            if doc.units.get(fact.unit_ref.as_deref()?)? != USD {
                return None;
            }
            let context = doc.contexts.get(fact.context_ref.as_str())?;
            let dimensioned = !context.dimensions.is_empty() || context.has_typed_dimension;
            let at_date = matches!(&context.period, XbrlPeriod::Instant { date: d } if d == date);
            (is_filer(context, key) && dimensioned && at_date).then(|| DimensionedAmount {
                amount,
                concept: fact.concept.clone(),
                context_id: fact.context_ref.clone(),
                dimensions: context.dimensions.clone(),
            })
        })
        .take(MAX_DIMENSIONED)
        .collect()
}

enum Lookup {
    Absent,
    Ambiguous,
    Found(SourcedAmount),
}

fn resolve(
    doc: &IxbrlDocument,
    key: &str,
    date: Option<&str>,
    concepts: &[&str],
) -> Option<SourcedAmount> {
    let date = date?;
    for concept in concepts {
        match lookup(doc, key, date, concept) {
            Lookup::Absent => {}
            Lookup::Ambiguous => return None,
            Lookup::Found(found) => return Some(found),
        }
    }
    None
}

fn lookup(doc: &IxbrlDocument, key: &str, date: &str, concept: &str) -> Lookup {
    let mut best: Option<(Decimal, Option<i32>, &IxbrlFact)> = None;
    for fact in doc.facts.iter().filter(|f| f.concept == concept) {
        let Some(amount) = candidate_amount(doc, key, date, fact) else {
            continue;
        };
        let precision = decimals_of(fact);
        match best {
            None => best = Some((amount, precision, fact)),
            Some((seen, seen_precision, _)) => {
                if !agree(seen, seen_precision, amount, precision) {
                    return Lookup::Ambiguous;
                }
                if more_precise(precision, seen_precision) {
                    best = Some((amount, precision, fact));
                }
            }
        }
    }
    match best {
        None => Lookup::Absent,
        Some((amount, _, fact)) => Lookup::Found(SourcedAmount {
            amount,
            unit: USD.to_owned(),
            concept: concept.to_owned(),
            period_end: date.to_owned(),
            context_id: fact.context_ref.clone(),
        }),
    }
}

/// Declared rounding of a fact: `None` means exact (`INF` or absent).
fn decimals_of(fact: &IxbrlFact) -> Option<i32> {
    fact.decimals.as_deref()?.trim().parse().ok()
}

fn more_precise(candidate: Option<i32>, current: Option<i32>) -> bool {
    match (candidate, current) {
        (None, Some(_)) => true,
        (Some(left), Some(right)) => left > right,
        _ => false,
    }
}

/// Two reported values of one fact agree when equal, or when they differ by no more than half
/// a unit of the coarser declared rounding (the same figure shown in thousands and millions).
fn agree(
    left: Decimal,
    left_precision: Option<i32>,
    right: Decimal,
    right_precision: Option<i32>,
) -> bool {
    if left == right {
        return true;
    }
    let coarser = match (left_precision, right_precision) {
        (Some(a), Some(b)) => a.min(b),
        (Some(a), None) | (None, Some(a)) => a,
        (None, None) => return false,
    };
    let (Some(tolerance), Some(gap)) = (half_unit(coarser), left.checked_sub(right)) else {
        return false;
    };
    gap.abs() <= tolerance
}

/// Half of `10^(-decimals)`; `None` for roundings outside a sane range.
fn half_unit(decimals: i32) -> Option<Decimal> {
    if !(-18..=18).contains(&decimals) {
        return None;
    }
    if decimals >= 0 {
        return Some(Decimal::new(
            5,
            u32::try_from(decimals.checked_add(1)?).ok()?,
        ));
    }
    let mut value = Decimal::from(5);
    for _ in 0..decimals.checked_neg()?.checked_sub(1)? {
        value = value.checked_mul(Decimal::TEN)?;
    }
    Some(value)
}

fn candidate_amount(
    doc: &IxbrlDocument,
    key: &str,
    date: &str,
    fact: &IxbrlFact,
) -> Option<Decimal> {
    if fact.kind != FactKind::NonFraction || fact.nil {
        return None;
    }
    let amount = fact.amount?;
    let unit = doc.units.get(fact.unit_ref.as_deref()?)?;
    if unit != USD {
        return None;
    }
    let context = doc.contexts.get(fact.context_ref.as_str())?;
    (is_filer(context, key) && undimensioned_instant(context) == Some(date)).then_some(amount)
}

fn balance_date(doc: &IxbrlDocument, key: &str) -> Option<String> {
    doc.facts
        .iter()
        .filter(|f| {
            f.kind == FactKind::NonFraction
                && !f.nil
                && f.amount.is_some()
                && BALANCE_ANCHORS.contains(&f.concept.as_str())
        })
        .filter_map(|f| doc.contexts.get(f.context_ref.as_str()))
        .filter(|context| is_filer(context, key))
        .filter_map(undimensioned_instant)
        .max()
        .map(str::to_owned)
}

fn is_filer(context: &XbrlContext, key: &str) -> bool {
    !key.is_empty()
        && context.entity_scheme.contains(FILER_SCHEME)
        && strip_leading_zeros(&context.entity_id) == key
}

fn undimensioned_instant(context: &XbrlContext) -> Option<&str> {
    if !context.dimensions.is_empty() || context.has_typed_dimension {
        return None;
    }
    match &context.period {
        XbrlPeriod::Instant { date } => Some(date.as_str()),
        XbrlPeriod::Duration { .. } | XbrlPeriod::Forever => None,
    }
}

fn has_local_prefix(doc: &IxbrlDocument, prefix: &str) -> bool {
    doc.facts
        .iter()
        .any(|f| local_name(&f.concept).starts_with(prefix))
}

fn local_name(concept: &str) -> &str {
    concept.rsplit_once(':').map_or(concept, |(_, local)| local)
}

fn strip_leading_zeros(id: &str) -> &str {
    id.trim_start_matches('0')
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use rust_decimal::Decimal;

    use super::capital_findings;
    use crate::dossier::types::{
        CapitalFindings, FactKind, IxbrlDocument, IxbrlFact, XbrlContext, XbrlDimension, XbrlPeriod,
    };

    const FILER: &str = "0001234567";
    const USD_UNIT: &str = "usd";
    const EUR_UNIT: &str = "eur";

    fn context(id: &str, scheme: &str, entity_id: &str, date: &str) -> XbrlContext {
        XbrlContext {
            id: id.to_owned(),
            entity_scheme: scheme.to_owned(),
            entity_id: entity_id.to_owned(),
            period: XbrlPeriod::Instant {
                date: date.to_owned(),
            },
            dimensions: Vec::new(),
            has_typed_dimension: false,
        }
    }

    fn filer(id: &str, date: &str) -> XbrlContext {
        context(id, "http://www.sec.gov/CIK", FILER, date)
    }

    fn segment(mut ctx: XbrlContext) -> XbrlContext {
        ctx.dimensions.push(XbrlDimension {
            axis: "us-gaap:StatementBusinessSegmentsAxis".to_owned(),
            member: "acme:SegmentA".to_owned(),
        });
        ctx
    }

    fn valued(concept: &str, context_ref: &str, unit: &str, amount: i64) -> IxbrlFact {
        IxbrlFact {
            concept: concept.to_owned(),
            context_ref: context_ref.to_owned(),
            unit_ref: Some(unit.to_owned()),
            decimals: Some("-3".to_owned()),
            kind: FactKind::NonFraction,
            text: amount.to_string(),
            amount: Some(Decimal::from(amount)),
            nil: false,
        }
    }

    fn usd(concept: &str, context_ref: &str, amount: i64) -> IxbrlFact {
        valued(concept, context_ref, USD_UNIT, amount)
    }

    fn assets(context_ref: &str, amount: i64) -> IxbrlFact {
        usd("us-gaap:Assets", context_ref, amount)
    }

    fn document(contexts: Vec<XbrlContext>, facts: Vec<IxbrlFact>) -> IxbrlDocument {
        IxbrlDocument {
            contexts: contexts.into_iter().map(|c| (c.id.clone(), c)).collect(),
            units: BTreeMap::from([
                (USD_UNIT.to_owned(), "iso4217:USD".to_owned()),
                (EUR_UNIT.to_owned(), "iso4217:EUR".to_owned()),
            ]),
            facts,
            truncated: false,
        }
    }

    /// `(amount, concept, context_id)` of a sourced field, for compact assertions.
    fn sourced(
        field: &Option<crate::dossier::types::SourcedAmount>,
    ) -> Option<(Decimal, &str, &str)> {
        field
            .as_ref()
            .map(|a| (a.amount, a.concept.as_str(), a.context_id.as_str()))
    }

    #[test]
    fn balance_date_is_latest_undimensioned_filer_instant_carrying_assets() {
        let doc = document(
            vec![
                filer("fy24", "2024-12-31"),
                segment(filer("seg25", "2025-12-31")),
                filer("cash25", "2025-06-30"),
            ],
            vec![
                assets("fy24", 100),
                assets("seg25", 5_000),
                usd("us-gaap:CashAndCashEquivalentsAtCarryingValue", "fy24", 40),
                usd(
                    "us-gaap:CashAndCashEquivalentsAtCarryingValue",
                    "cash25",
                    999,
                ),
            ],
        );
        let findings = capital_findings(&doc, FILER);
        assert_eq!(findings.balance_date.as_deref(), Some("2024-12-31"));
        assert_eq!(
            sourced(&findings.cash),
            Some((
                Decimal::from(40),
                "us-gaap:CashAndCashEquivalentsAtCarryingValue",
                "fy24"
            ))
        );
    }

    #[test]
    fn amounts_at_an_older_date_are_ignored() {
        let doc = document(
            vec![filer("fy24", "2024-12-31"), filer("fy23", "2023-12-31")],
            vec![
                assets("fy24", 100),
                usd("us-gaap:CashAndCashEquivalentsAtCarryingValue", "fy23", 7),
                usd("us-gaap:DebtCurrent", "fy23", 9),
            ],
        );
        let findings = capital_findings(&doc, FILER);
        assert_eq!(findings.balance_date.as_deref(), Some("2024-12-31"));
        assert!(findings.cash.is_none());
        assert!(findings.debt_current.is_none());
    }

    #[test]
    fn dimensioned_finance_lease_sets_presence_but_not_total() {
        let doc = document(
            vec![
                filer("fy24", "2024-12-31"),
                segment(filer("seg24", "2024-12-31")),
            ],
            vec![
                assets("fy24", 100),
                usd("us-gaap:FinanceLeaseLiability", "seg24", 500),
                usd("us-gaap:OperatingLeaseLiability", "seg24", 300),
            ],
        );
        let findings = capital_findings(&doc, FILER);
        assert!(findings.finance_lease_total.is_none());
        assert!(findings.finance_lease_tags_present);
        assert!(findings.operating_lease_tags_present);
    }

    #[test]
    fn conflicting_duplicates_are_ambiguous_and_do_not_fall_through() {
        let doc = document(
            vec![filer("fy24", "2024-12-31")],
            vec![
                assets("fy24", 100),
                usd("us-gaap:DebtCurrent", "fy24", 10_000_000),
                usd("us-gaap:DebtCurrent", "fy24", 20_000_000),
                usd("us-gaap:LongTermDebtCurrent", "fy24", 30_000_000),
            ],
        );
        assert!(capital_findings(&doc, FILER).debt_current.is_none());
    }

    fn with_decimals(mut fact: IxbrlFact, decimals: &str) -> IxbrlFact {
        fact.decimals = Some(decimals.to_owned());
        fact
    }

    #[test]
    fn same_figure_in_thousands_and_millions_agrees_and_keeps_the_precise_value() {
        let doc = document(
            vec![filer("fy24", "2024-12-31")],
            vec![
                assets("fy24", 100),
                with_decimals(
                    usd(
                        "us-gaap:CashAndCashEquivalentsAtCarryingValue",
                        "fy24",
                        13_300_000,
                    ),
                    "-5",
                ),
                with_decimals(
                    usd(
                        "us-gaap:CashAndCashEquivalentsAtCarryingValue",
                        "fy24",
                        13_287_000,
                    ),
                    "-3",
                ),
            ],
        );
        let findings = capital_findings(&doc, FILER);
        assert_eq!(
            findings.cash.map(|cash| cash.amount),
            Some(Decimal::from(13_287_000))
        );
    }

    #[test]
    fn values_further_apart_than_the_coarser_rounding_stay_ambiguous() {
        let doc = document(
            vec![filer("fy24", "2024-12-31")],
            vec![
                assets("fy24", 100),
                with_decimals(
                    usd(
                        "us-gaap:CashAndCashEquivalentsAtCarryingValue",
                        "fy24",
                        13_300_000,
                    ),
                    "-5",
                ),
                with_decimals(
                    usd(
                        "us-gaap:CashAndCashEquivalentsAtCarryingValue",
                        "fy24",
                        13_400_000,
                    ),
                    "-3",
                ),
            ],
        );
        assert!(capital_findings(&doc, FILER).cash.is_none());
    }

    #[test]
    fn restricted_inclusive_cash_total_and_restricted_cash_are_read_separately() {
        let doc = document(
            vec![filer("fy24", "2024-12-31")],
            vec![
                assets("fy24", 100),
                usd(
                    "us-gaap:CashCashEquivalentsRestrictedCashAndRestrictedCashEquivalents",
                    "fy24",
                    1_000_000,
                ),
                usd("us-gaap:RestrictedCashCurrent", "fy24", 200_000),
            ],
        );
        let findings = capital_findings(&doc, FILER);
        assert!(findings.cash.is_none());
        assert_eq!(
            findings.cash_with_restricted.map(|cash| cash.amount),
            Some(Decimal::from(1_000_000))
        );
        assert_eq!(
            findings.restricted_cash_current.map(|cash| cash.amount),
            Some(Decimal::from(200_000))
        );
        assert!(findings.restricted_cash_noncurrent.is_none());
    }

    #[test]
    fn dimensioned_finance_leases_and_debt_total_and_mezzanine_equity_are_collected() {
        let doc = document(
            vec![
                filer("fy24", "2024-12-31"),
                segment(filer("jv", "2024-12-31")),
                segment(filer("old", "2023-12-31")),
            ],
            vec![
                assets("fy24", 100),
                usd("us-gaap:LongTermDebt", "fy24", 2_000_000),
                usd(
                    "us-gaap:TemporaryEquityCarryingAmountAttributableToParent",
                    "fy24",
                    98_000,
                ),
                usd("us-gaap:FinanceLeaseLiability", "jv", 7_000),
                usd("us-gaap:FinanceLeaseLiability", "old", 9_000),
                usd("us-gaap:FinanceLeaseLiability", "fy24", 1_000),
            ],
        );
        let findings = capital_findings(&doc, FILER);
        assert_eq!(
            findings.debt_total.map(|d| d.amount),
            Some(Decimal::from(2_000_000))
        );
        assert_eq!(
            findings.temporary_equity.map(|d| d.amount),
            Some(Decimal::from(98_000))
        );
        assert_eq!(findings.finance_lease_dimensioned.len(), 1);
        assert_eq!(
            findings.finance_lease_dimensioned.first().map(|d| d.amount),
            Some(Decimal::from(7_000))
        );
        assert_eq!(
            findings
                .finance_lease_dimensioned
                .first()
                .map(|d| d.context_id.as_str()),
            Some("jv")
        );
    }

    #[test]
    fn disposal_group_cash_total_is_kept_apart_and_bare_cash_is_listed_for_review() {
        let doc = document(
            vec![
                filer("fy24", "2024-12-31"),
                segment(filer("seg", "2024-12-31")),
            ],
            vec![
                assets("fy24", 100),
                usd(
                    "us-gaap:CashCashEquivalentsRestrictedCashAndRestrictedCashEquivalentsIncludingDisposalGroupAndDiscontinuedOperations",
                    "fy24",
                    500,
                ),
                usd("us-gaap:Cash", "fy24", 629_000),
                usd("us-gaap:Cash", "seg", 1_000),
                usd("us-gaap:Investments", "fy24", 167_000),
            ],
        );
        let findings = capital_findings(&doc, FILER);
        assert!(findings.cash_with_restricted.is_none());
        assert!(findings.cash_with_restricted_incl_disposal.is_some());
        let others: Vec<(&str, Decimal)> = findings
            .other_cash_and_investment_facts
            .iter()
            .map(|fact| (fact.concept.as_str(), fact.amount))
            .collect();
        assert_eq!(
            others,
            vec![
                ("us-gaap:Cash", Decimal::from(629_000)),
                ("us-gaap:Investments", Decimal::from(167_000)),
            ]
        );
    }

    #[test]
    fn identical_duplicates_are_accepted_using_first_in_document_order() {
        let doc = document(
            vec![filer("fy24a", "2024-12-31"), filer("fy24b", "2024-12-31")],
            vec![
                assets("fy24a", 100),
                usd("us-gaap:DebtCurrent", "fy24b", 10),
                usd("us-gaap:DebtCurrent", "fy24a", 10),
            ],
        );
        let findings = capital_findings(&doc, FILER);
        assert_eq!(
            sourced(&findings.debt_current),
            Some((Decimal::from(10), "us-gaap:DebtCurrent", "fy24b"))
        );
    }

    #[test]
    fn non_usd_units_are_ignored() {
        let doc = document(
            vec![filer("fy24", "2024-12-31")],
            vec![
                assets("fy24", 100),
                valued(
                    "us-gaap:CashAndCashEquivalentsAtCarryingValue",
                    "fy24",
                    EUR_UNIT,
                    5,
                ),
                valued(
                    "us-gaap:CashAndCashEquivalentsAtCarryingValue",
                    "fy24",
                    USD_UNIT,
                    7,
                ),
                valued(
                    "us-gaap:CashAndCashEquivalentsAtCarryingValue",
                    "fy24",
                    EUR_UNIT,
                    11,
                ),
            ],
        );
        let findings = capital_findings(&doc, FILER);
        assert_eq!(
            sourced(&findings.cash),
            Some((
                Decimal::from(7),
                "us-gaap:CashAndCashEquivalentsAtCarryingValue",
                "fy24"
            ))
        );
        assert!(findings.balance_date.is_some());
    }

    #[test]
    fn other_filers_and_non_sec_schemes_are_ignored() {
        let doc = document(
            vec![
                filer("fy24", "2024-12-31"),
                context(
                    "other",
                    "http://www.sec.gov/CIK",
                    "0000999999",
                    "2024-12-31",
                ),
                context("foreign", "http://example.com/other", FILER, "2024-12-31"),
            ],
            vec![
                assets("fy24", 100),
                usd("us-gaap:CashAndCashEquivalentsAtCarryingValue", "other", 5),
                usd(
                    "us-gaap:CashAndCashEquivalentsAtCarryingValue",
                    "foreign",
                    6,
                ),
            ],
        );
        let findings = capital_findings(&doc, FILER);
        assert_eq!(findings.balance_date.as_deref(), Some("2024-12-31"));
        assert!(findings.cash.is_none());
    }

    #[test]
    fn cik_matches_regardless_of_leading_zeros_on_either_side() {
        let padded = document(vec![filer("fy24", "2024-12-31")], vec![assets("fy24", 100)]);
        let unpadded = document(
            vec![context(
                "fy24",
                "http://www.sec.gov/CIK",
                "1234567",
                "2024-12-31",
            )],
            vec![assets("fy24", 100)],
        );
        assert_eq!(
            capital_findings(&padded, "1234567").balance_date.as_deref(),
            Some("2024-12-31")
        );
        assert_eq!(
            capital_findings(&unpadded, "0001234567")
                .balance_date
                .as_deref(),
            Some("2024-12-31")
        );
    }

    #[test]
    fn empty_cik_matches_no_filer() {
        let doc = document(
            vec![context("blank", "http://www.sec.gov/CIK", "", "2024-12-31")],
            vec![assets("blank", 100)],
        );
        assert_eq!(capital_findings(&doc, "0000"), CapitalFindings::default());
    }

    #[test]
    fn zero_preferred_stock_is_a_real_zero() {
        let doc = document(
            vec![filer("fy24", "2024-12-31")],
            vec![
                assets("fy24", 100),
                usd("us-gaap:PreferredStockValue", "fy24", 0),
                usd("us-gaap:PreferredStockValueOutstanding", "fy24", 9),
            ],
        );
        assert_eq!(
            sourced(&capital_findings(&doc, FILER).preferred_stock),
            Some((Decimal::ZERO, "us-gaap:PreferredStockValue", "fy24"))
        );
    }

    #[test]
    fn nil_facts_are_never_candidates_but_still_mark_presence() {
        let nil_cash = IxbrlFact {
            nil: true,
            amount: Some(Decimal::from(999)),
            ..usd("us-gaap:CashAndCashEquivalentsAtCarryingValue", "fy24", 999)
        };
        let nil_lease = IxbrlFact {
            nil: true,
            amount: None,
            ..usd("us-gaap:FinanceLeaseLiability", "fy24", 0)
        };
        let doc = document(
            vec![filer("fy24", "2024-12-31")],
            vec![
                assets("fy24", 100),
                nil_cash,
                usd("us-gaap:CashAndCashEquivalentsAtCarryingValue", "fy24", 4),
                nil_lease,
            ],
        );
        let findings = capital_findings(&doc, FILER);
        assert_eq!(
            sourced(&findings.cash),
            Some((
                Decimal::from(4),
                "us-gaap:CashAndCashEquivalentsAtCarryingValue",
                "fy24"
            ))
        );
        assert!(findings.finance_lease_total.is_none());
        assert!(findings.finance_lease_tags_present);
    }

    #[test]
    fn priority_falls_through_when_the_first_concept_is_absent() {
        let doc = document(
            vec![filer("fy24", "2024-12-31")],
            vec![
                assets("fy24", 100),
                usd("us-gaap:LongTermDebtCurrent", "fy24", 40),
            ],
        );
        assert_eq!(
            sourced(&capital_findings(&doc, FILER).debt_current),
            Some((Decimal::from(40), "us-gaap:LongTermDebtCurrent", "fy24"))
        );
    }

    #[test]
    fn typed_dimension_context_cannot_supply_the_balance_date() {
        let mut typed = filer("typed", "2025-12-31");
        typed.has_typed_dimension = true;
        let doc = document(
            vec![filer("fy24", "2024-12-31"), typed],
            vec![
                assets("fy24", 100),
                assets("typed", 100),
                usd("us-gaap:CashAndCashEquivalentsAtCarryingValue", "fy24", 4),
            ],
        );
        let findings = capital_findings(&doc, FILER);
        assert_eq!(findings.balance_date.as_deref(), Some("2024-12-31"));
        assert_eq!(
            sourced(&findings.cash),
            Some((
                Decimal::from(4),
                "us-gaap:CashAndCashEquivalentsAtCarryingValue",
                "fy24"
            ))
        );
    }

    #[test]
    fn bare_cash_component_is_never_reported_as_cash_and_equivalents() {
        let doc = document(
            vec![filer("fy24", "2024-12-31")],
            vec![assets("fy24", 100), usd("us-gaap:Cash", "fy24", 629)],
        );
        assert!(capital_findings(&doc, FILER).cash.is_none());
    }

    #[test]
    fn no_balance_anchor_nullifies_every_amount() {
        let doc = document(
            vec![filer("fy24", "2024-12-31")],
            vec![
                usd("us-gaap:CashAndCashEquivalentsAtCarryingValue", "fy24", 4),
                usd("us-gaap:DebtCurrent", "fy24", 5),
            ],
        );
        let findings = capital_findings(&doc, FILER);
        assert_eq!(findings.balance_date, None);
        assert!(findings.cash.is_none());
        assert!(findings.debt_current.is_none());
    }

    #[test]
    fn document_without_lease_tags_reports_both_flags_false() {
        let doc = document(
            vec![filer("fy24", "2024-12-31")],
            vec![
                assets("fy24", 100),
                usd("us-gaap:CashAndCashEquivalentsAtCarryingValue", "fy24", 4),
            ],
        );
        let findings = capital_findings(&doc, FILER);
        assert!(!findings.finance_lease_tags_present);
        assert!(!findings.operating_lease_tags_present);
    }
}
