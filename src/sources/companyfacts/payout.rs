//! Common-equity cash flows in one exact annual filing. Taxonomy parent and
//! child concepts can overlap; they are never blindly added to each other.

use rust_decimal::Decimal;

use super::super::FactValue;

use super::{
    Amount, FieldFailure, FieldSpec, FieldValue, PeriodKind, Scope, Statement, annotate,
    annotate_owned, combine, conflict, evidence, same_start,
};

const COMMON_DIVIDEND_LABELS: &[&str] = &[
    "cash dividends paid to common ",
    "cash dividends paid on common ",
    "dividends paid to common ",
    "dividends paid on common ",
    "common stock dividends paid ",
    "cash dividends paid to common stockholders ",
    "common dividends ",
];
const COMMON_REPURCHASE_LABELS: &[&str] = &[
    "repurchases of common stock ",
    "repurchase of common stock ",
    "common stock repurchases ",
    "repurchases of our common stock ",
    "repurchase of our common stock ",
    "purchases of common stock ",
    "purchases of treasury stock ",
];
const COMMON_ISSUANCE_LABELS: &[&str] = &[
    "proceeds from issuance of common stock ",
    "proceeds from the issuance of common stock ",
    "proceeds from sale of common stock ",
    "proceeds from the sale of common stock ",
    "proceeds from sale of treasury stock ",
    "proceeds from sale of treasury shares ",
    "proceeds from exercises of stock options ",
    "proceeds from exercise of stock options ",
    "proceeds from employee stock plans ",
    "proceeds from employee stock purchase plans ",
];

pub(super) fn dividends(scope: &Scope<'_>, spec: &FieldSpec) -> Amount {
    match source(scope, &["PaymentsOfDividendsCommonStock"]) {
        Err(FieldFailure::Missing) => {}
        known => return nonnegative(known),
    }
    let ordinary = source(scope, &["PaymentsOfOrdinaryDividends"]);
    match ordinary {
        Ok(ordinary) => match primary_common(scope, ordinary, COMMON_DIVIDEND_LABELS) {
            Err(FieldFailure::Missing) => {}
            proven => return nonnegative(proven),
        },
        Err(FieldFailure::Missing) => {}
        Err(failure) => return Err(failure),
    }
    match never_paid_dividends(scope) {
        Err(FieldFailure::Missing) => {}
        known => return known,
    }
    // Preserve the existing standardized dividends fallback while ensuring
    // newly supported broad ordinary-dividend tags prove common scope.
    nonnegative(scope.exact(spec))
}

fn never_paid_dividends(scope: &Scope<'_>) -> Amount {
    let document = scope
        .documents
        .and_then(|documents| documents.get(&scope.filing.accession))
        .ok_or(FieldFailure::Missing)?;
    let disclosure = document.no_common_dividends.ok_or(FieldFailure::Missing)?;
    let cash = scope.consolidated_cash()?;
    let start = cash
        .values
        .first()
        .and_then(|row| row.start.clone())
        .ok_or(FieldFailure::Missing)?;
    let currency = scope.currency.ok_or(FieldFailure::Missing)?;
    let location = format!("/annual-filing/{}/no-common-cash-dividends", document.hash);
    let proof = format!(
        "archived annual filing explicitly establishes no parent common dividends across the selected period: {disclosure}"
    );
    Ok(FieldValue {
        amount: Decimal::ZERO,
        unit: currency.to_owned(),
        values: vec![FactValue {
            amount: Decimal::ZERO,
            tag: "FilingStatementNoCommonCashDividends".into(),
            unit: currency.to_owned(),
            pointer: location,
            accession: scope.filing.accession.clone(),
            filed: scope.filing.filing_date.clone(),
            start: Some(start),
            end: scope.end.into(),
        }],
        transformations: vec![proof],
    })
}

pub(super) fn buybacks(scope: &Scope<'_>) -> Amount {
    let common = source(scope, &["PaymentsForRepurchaseOfCommonStock"]);
    let broad = source(scope, &["PaymentsForRepurchaseOfEquity"]);
    let amount = match (common, broad) {
        (Err(FieldFailure::Missing), Ok(broad)) => {
            primary_common(scope, broad, COMMON_REPURCHASE_LABELS)
        }
        (Ok(common), Ok(broad)) if common.amount > broad.amount => Err(conflict(
            "common-share repurchases exceed total equity repurchases",
            &[common, broad],
        )),
        (known, _) => known,
    };
    nonnegative(amount)
}

pub(super) fn issuance(scope: &Scope<'_>) -> Amount {
    let common = source(scope, &["ProceedsFromIssuanceOfCommonStock"]);
    let plan_total = source(
        scope,
        &[
            "ProceedsFromIssuanceOfSharesUnderIncentiveAndShareBasedCompensationPlansIncludingStockOptions",
        ],
    );
    let options = source(scope, &["ProceedsFromStockOptionsExercised"]);
    let other_plan = source(
        scope,
        &["ProceedsFromIssuanceOfSharesUnderIncentiveAndShareBasedCompensationPlans"],
    );
    let employee_stock = source(scope, &["ProceedsFromStockPlans"]);
    let known = match &common {
        Ok(reported) => {
            let additional = plan_proceeds(scope, plan_total, options, other_plan, employee_stock)
                .and_then(|plan| merge_issuance(scope, common.clone(), as_amount(plan)))
                .and_then(|issued| {
                    merge_issuance(
                        scope,
                        as_amount(issued),
                        source(scope, &["ProceedsFromSaleOfTreasuryStock"]),
                    )
                });
            match additional {
                Ok(verified) => verified,
                Err(FieldFailure::Ambiguous(_, _)) => Some(annotate(
                    reported.clone(),
                    "the explicit annual common issuance amount is retained; additional equity tags are not summed without proof of disjoint financing lines",
                )),
                Err(error) => return Err(error),
            }
        }
        Err(FieldFailure::Missing) => {
            let plan = plan_proceeds(scope, plan_total, options, other_plan, employee_stock)?;
            merge_issuance(
                scope,
                as_amount(plan),
                source(scope, &["ProceedsFromSaleOfTreasuryStock"]),
            )?
        }
        Err(error) => return Err(error.clone()),
    };
    if let Some(known) = known {
        return nonnegative(Ok(known));
    }
    let broad = source(scope, &["ProceedsFromIssuanceOrSaleOfEquity"])?;
    nonnegative(primary_common(scope, broad, COMMON_ISSUANCE_LABELS))
}

fn plan_proceeds(
    scope: &Scope<'_>,
    total: Amount,
    options: Amount,
    other: Amount,
    stock_plans: Amount,
) -> Result<Option<FieldValue>, FieldFailure> {
    let total = optional(total)?;
    let options = optional(options)?;
    let other = optional(other)?;
    if let Some(total) = total {
        if options
            .iter()
            .chain(other.iter())
            .any(|part| part.amount > total.amount)
        {
            return Err(conflict(
                "reported equity plan aggregate is less than a component",
                &[total],
            ));
        }
        return Ok(Some(annotate(
            total,
            "inclusive share-based plan proceeds; option and ex-option components not counted twice",
        )));
    }
    // FASB's excluding-option-exercises tag and the exercise-proceeds tag are
    // economically disjoint by definition and must share the same period.
    let components = match (options, other) {
        (Some(options), Some(other)) => Some(combine(
            Ok(options),
            Ok(other),
            false,
            "sum of disclosed share-based plan proceeds excluding options and separately reported options proceeds",
        )?),
        (options, other) => options.or(other),
    };
    // The legacy stock-plan tag could be a duplicate or a distinct cash
    // inflow. Demand exact primary statement separation before adding it.
    merge_issuance(scope, as_amount(components), stock_plans)
}

fn merge_issuance(
    scope: &Scope<'_>,
    left: Amount,
    right: Amount,
) -> Result<Option<FieldValue>, FieldFailure> {
    let left = optional(left)?;
    let right = optional(right)?;
    let (Some(left), Some(right)) = (&left, &right) else {
        return Ok(left.or(right));
    };
    if left.amount == right.amount && same_start(left, right) {
        return Ok(Some(evidence(
            left.clone(),
            right.clone(),
            "same-period equity proceeds tags agree exactly; amount counted once",
        )));
    }
    let left_rows = scope.cash_statement_rows(left, COMMON_ISSUANCE_LABELS, Statement::Financing);
    let right_rows = scope.cash_statement_rows(right, COMMON_ISSUANCE_LABELS, Statement::Financing);
    if let Some(((left_hash, left_offsets), (right_hash, right_offsets))) =
        left_rows.zip(right_rows)
        && left_hash == right_hash
        && left_offsets.is_disjoint(&right_offsets)
    {
        return combine(Ok(left.clone()), Ok(right.clone()), false,
            "separate nonoverlapping common-equity proceeds on the same primary financing statement").map(Some);
    }
    Err(conflict(
        "common-stock issuance and employee/treasury proceeds may overlap; filed cash-flow rows do not resolve the scope",
        &[left.clone(), right.clone()],
    ))
}

fn source(scope: &Scope<'_>, concepts: &[&str]) -> Amount {
    nonnegative(scope.currency_tags(concepts, PeriodKind::Duration))
}

fn primary_common(scope: &Scope<'_>, value: FieldValue, labels: &[&str]) -> Amount {
    if value.amount.is_zero() {
        return Ok(annotate(
            value,
            "explicit zero on a broader cash-flow tag also establishes zero common-equity cash flow",
        ));
    }
    let (hash, fact) = scope
        .cash_statement_row(&value, labels, Statement::Financing)
        .ok_or(FieldFailure::Missing)?;
    Ok(annotate_owned(
        value,
        format!(
            "common-equity scope verified in archived financing cash-flow statement payload {}; inline fact {}",
            hash, fact.element_id
        ),
    ))
}

fn optional(amount: Amount) -> Result<Option<FieldValue>, FieldFailure> {
    match amount {
        Ok(value) => Ok(Some(value)),
        Err(FieldFailure::Missing) => Ok(None),
        Err(failure) => Err(failure),
    }
}

fn as_amount(amount: Option<FieldValue>) -> Amount {
    amount.ok_or(FieldFailure::Missing)
}

fn nonnegative(amount: Amount) -> Amount {
    let value = amount?;
    if value.amount < Decimal::ZERO {
        Err(FieldFailure::Invalid(
            "common-equity cash outlay or proceeds unexpectedly have a negative reported amount",
        ))
    } else {
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Map, Value, json};

    use super::super::super::FilingChoice;
    use super::*;

    fn filing() -> FilingChoice {
        FilingChoice {
            accession: "0000000001-26-000010".into(),
            filing_date: "2026-02-20".into(),
            form: "10-K".into(),
        }
    }

    fn fact(amount: i32) -> Value {
        json!({"units": {"USD": [{
            "accn": "0000000001-26-000010", "filed": "2026-02-20", "form": "10-K", "fp": "FY",
            "start": "2025-01-01", "end": "2025-12-31", "val": amount
        }]}})
    }

    fn scope<'a>(filing: &'a FilingChoice, taxonomy: &'a Map<String, Value>) -> Scope<'a> {
        Scope {
            gaap: taxonomy,
            filing,
            end: "2025-12-31",
            currency: Some("USD"),
            as_of: "2026-02-24",
            documents: None,
        }
    }

    #[test]
    fn employee_proceeds_do_not_double_count_the_inclusive_total() {
        let plan = "ProceedsFromIssuanceOfSharesUnderIncentiveAndShareBasedCompensationPlans";
        let plan_total = "ProceedsFromIssuanceOfSharesUnderIncentiveAndShareBasedCompensationPlansIncludingStockOptions";
        let mut taxonomy = Map::from_iter([
            (plan.into(), fact(10)),
            ("ProceedsFromStockOptionsExercised".into(), fact(5)),
        ]);
        let filing = filing();
        assert_eq!(
            issuance(&scope(&filing, &taxonomy)).map(|amount| amount.amount),
            Ok(Decimal::from(15))
        );
        taxonomy.insert(plan_total.into(), fact(15));
        assert_eq!(
            issuance(&scope(&filing, &taxonomy)).map(|amount| amount.amount),
            Ok(Decimal::from(15))
        );
        taxonomy.insert(plan_total.into(), fact(3));
        assert!(matches!(
            issuance(&scope(&filing, &taxonomy)),
            Err(FieldFailure::Ambiguous(_, _))
        ));
    }

    #[test]
    fn broad_positive_repurchase_needs_scope_but_a_reported_zero_is_evidence() {
        let mut taxonomy = Map::from_iter([("PaymentsForRepurchaseOfEquity".into(), fact(10))]);
        let filing = filing();
        assert_eq!(
            buybacks(&scope(&filing, &taxonomy)),
            Err(FieldFailure::Missing)
        );
        taxonomy.insert("PaymentsForRepurchaseOfEquity".into(), fact(0));
        assert_eq!(
            buybacks(&scope(&filing, &taxonomy)).map(|amount| amount.amount),
            Ok(Decimal::ZERO)
        );
        taxonomy.clear();
        assert_eq!(
            buybacks(&scope(&filing, &taxonomy)),
            Err(FieldFailure::Missing)
        );
    }
}
