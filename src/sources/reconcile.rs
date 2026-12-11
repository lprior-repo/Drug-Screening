//! Offline SEC companyfacts reconciliation for companies entering deep review.

use rust_decimal::Decimal;
use serde_json::Value;

use crate::error::{Error, Result};
use crate::model::{AnnualRecord, Issuer, validate_date};

use super::parse;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReconciliationReport {
    pub fiscal_year: Option<i32>,
    pub period_end: Option<String>,
    pub findings: Vec<ReconciliationFinding>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReconciliationFinding {
    pub field: String,
    pub status: ReconciliationStatus,
}
type FieldSpecTuple<'a> = (&'a str, &'a [(&'a str, &'a str)], &'a str, bool, bool);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReconciliationStatus {
    Checked {
        feed: Decimal,
        filing: Decimal,
    },
    Mismatch {
        feed: Decimal,
        filing: Decimal,
        difference: Decimal,
        allowed_difference: Decimal,
    },
    Missing {
        reason: String,
    },
}

/// Reconcile latest fiscal-year feed figures with cached SEC companyfacts.
/// `payload` is the exact content-addressed companyfacts JSON stored at refresh;
/// this function performs no network access.
pub fn reconcile_companyfacts(
    issuer: &Issuer,
    payload: &[u8],
    as_of: &str,
    tolerance: Decimal,
) -> Result<ReconciliationReport> {
    reconcile_companyfacts_for_accession_inner(issuer, payload, as_of, tolerance, None, None, true)
}

/// Reconcile with the pre-0.2.3 selection semantics for archived run replay.
pub fn reconcile_companyfacts_legacy(
    issuer: &Issuer,
    payload: &[u8],
    as_of: &str,
    tolerance: Decimal,
) -> Result<ReconciliationReport> {
    reconcile_companyfacts_for_accession_inner(issuer, payload, as_of, tolerance, None, None, false)
}

/// Reconcile only CompanyFacts rows attributed to the indexed filing accession.
pub fn reconcile_companyfacts_for_accession(
    issuer: &Issuer,
    payload: &[u8],
    as_of: &str,
    tolerance: Decimal,
    accession: &str,
) -> Result<ReconciliationReport> {
    if accession.trim().is_empty() {
        return Err(Error::Invalid("filing accession must not be empty".into()));
    }
    reconcile_companyfacts_for_accession_inner(
        issuer,
        payload,
        as_of,
        tolerance,
        Some(accession),
        None,
        true,
    )
}

/// Reconcile an indexed filing accession against its explicitly attested fiscal period.
pub(crate) fn reconcile_companyfacts_for_accession_period(
    issuer: &Issuer,
    payload: &[u8],
    as_of: &str,
    tolerance: Decimal,
    accession: &str,
    period_end: &str,
) -> Result<ReconciliationReport> {
    if accession.trim().is_empty() {
        return Err(Error::Invalid("filing accession must not be empty".into()));
    }
    validate_date(period_end)?;
    reconcile_companyfacts_for_accession_inner(
        issuer,
        payload,
        as_of,
        tolerance,
        Some(accession),
        Some(period_end),
        true,
    )
}

fn reconcile_companyfacts_for_accession_inner(
    issuer: &Issuer,
    payload: &[u8],
    as_of: &str,
    tolerance: Decimal,
    accession: Option<&str>,
    period_end: Option<&str>,
    strict_latest_conflicts: bool,
) -> Result<ReconciliationReport> {
    validate_date(as_of)?;
    if tolerance < Decimal::ZERO || tolerance > Decimal::ONE {
        return Err(Error::Invalid(
            "reconciliation tolerance must be between zero and one".into(),
        ));
    }
    let root: Value = serde_json::from_slice(payload)
        .map_err(|_| Error::Source("invalid SEC companyfacts JSON".into()))?;
    let cik = issuer.cik.as_deref();
    if cik.is_none_or(|expected| parse::cik(root.get("cik")).as_deref() != Some(expected)) {
        return Ok(ReconciliationReport {
            fiscal_year: None,
            period_end: None,
            findings: missing_all(
                "SEC companyfacts CIK is absent or conflicts with the issuer CIK",
            ),
        });
    }
    let facts = root
        .get("facts")
        .and_then(Value::as_object)
        .ok_or_else(|| Error::Source("SEC companyfacts facts object absent".into()))?;
    let us_gaap = facts.get("us-gaap").and_then(Value::as_object);
    let ifrs_full = facts.get("ifrs-full").and_then(Value::as_object);
    let latest = issuer
        .annuals
        .iter()
        .filter(|annual| {
            annual.period_end.as_str() <= as_of
                && period_end.is_none_or(|period| annual.period_end == period)
        })
        .max_by(|left, right| {
            (&left.period_end, left.fiscal_year).cmp(&(&right.period_end, right.fiscal_year))
        });
    let Some(annual) = latest else {
        return Ok(ReconciliationReport {
            fiscal_year: None,
            period_end: None,
            findings: missing_all(if period_end.is_some() {
                "issuer has no annual record for the attested period"
            } else {
                "issuer has no annual record at or before as_of"
            }),
        });
    };
    let (taxonomy, use_ifrs) = match (us_gaap, ifrs_full) {
        (Some(map), _) => (map, false),
        (None, Some(map)) => (map, true),
        (None, None) => {
            return Ok(ReconciliationReport {
                fiscal_year: Some(annual.fiscal_year),
                period_end: Some(annual.period_end.clone()),
                findings: missing_all("SEC companyfacts has no us-gaap or ifrs-full namespace"),
            });
        }
    };
    let domestic_annual = issuer.filings.iter().any(|filing| {
        filing.report_date.as_deref() == Some(annual.period_end.as_str())
            && matches!(
                filing.form.as_str(),
                "10-K" | "10-K/A" | "10-KT" | "10-KT/A"
            )
            && filing.filing_date.as_str() <= as_of
    });
    let currency_supported = annual.currency == "USD" || !domestic_annual;
    let specs: [FieldSpecTuple<'_>; 6] = if use_ifrs {
        [
            (
                "revenue",
                &[("Revenue", ""), ("RevenueFromContractsWithCustomers", "")][..],
                annual.currency.as_str(),
                true,
                false,
            ),
            (
                "operatingIncome",
                &[("ProfitLossFromOperatingActivities", "")][..],
                annual.currency.as_str(),
                true,
                false,
            ),
            (
                "netIncome",
                &[
                    ("ProfitLoss", ""),
                    ("ProfitLossAttributableToOwnersOfParent", ""),
                ][..],
                annual.currency.as_str(),
                true,
                false,
            ),
            (
                "weightedAverageShsOutDil",
                &[
                    ("AdjustedWeightedAverageShares", ""),
                    ("WeightedAverageShares", ""),
                ][..],
                "shares",
                true,
                false,
            ),
            ("totalDebt", &[][..], annual.currency.as_str(), false, true),
            (
                "cashAndCashEquivalents",
                &[("CashAndCashEquivalents", "")][..],
                annual.currency.as_str(),
                false,
                false,
            ),
        ]
    } else {
        [
            (
                "revenue",
                &[
                    ("RevenueFromContractWithCustomerExcludingAssessedTax", ""),
                    ("RevenueFromContractWithCustomerIncludingAssessedTax", ""),
                    ("Revenues", ""),
                    ("SalesRevenueNet", ""),
                    ("RegulatedAndUnregulatedOperatingRevenue", ""),
                    ("RealEstateRevenueNet", ""),
                ][..],
                annual.currency.as_str(),
                true,
                false,
            ),
            (
                "operatingIncome",
                &[("OperatingIncomeLoss", "")][..],
                annual.currency.as_str(),
                true,
                false,
            ),
            (
                "netIncome",
                &[("NetIncomeLoss", ""), ("ProfitLoss", "")][..],
                annual.currency.as_str(),
                true,
                false,
            ),
            (
                "weightedAverageShsOutDil",
                &[
                    ("WeightedAverageNumberOfDilutedSharesOutstanding", ""),
                    ("WeightedAverageNumberOfShareOutstandingBasicAndDiluted", ""),
                ][..],
                "shares",
                true,
                false,
            ),
            ("totalDebt", &[][..], annual.currency.as_str(), false, true),
            (
                "cashAndCashEquivalents",
                &[
                    ("CashAndCashEquivalentsAtCarryingValue", ""),
                    (
                        "CashCashEquivalentsRestrictedCashAndRestrictedCashEquivalents",
                        "",
                    ),
                    ("Cash", ""),
                ][..],
                annual.currency.as_str(),
                false,
                false,
            ),
        ]
    };
    let mut findings = Vec::new();
    for (field, concepts, unit, duration, is_debt) in specs {
        let feed = feed_value(annual, field);
        let query = FactQuery {
            unit,
            annual,
            as_of,
            duration,
            accession,
            strict_latest_conflicts,
        };
        let (filing, filing_reason) = if is_debt {
            select_total_debt(taxonomy, use_ifrs, query)
        } else {
            select_concepts(taxonomy, concepts, query)
        };
        let filing = if unit != "shares" && !currency_supported {
            None
        } else {
            filing
        };
        let filing_reason = if unit != "shares" && !currency_supported {
            Some(
                "domestic issuer feed currency is not USD; no currency conversion is applied"
                    .into(),
            )
        } else {
            filing_reason
        };
        findings.push(compare(field, feed, filing, filing_reason, tolerance)?);
    }
    Ok(ReconciliationReport {
        fiscal_year: Some(annual.fiscal_year),
        period_end: Some(annual.period_end.clone()),
        findings,
    })
}

fn missing_all(reason: &str) -> Vec<ReconciliationFinding> {
    [
        "revenue",
        "operatingIncome",
        "netIncome",
        "weightedAverageShsOutDil",
        "totalDebt",
        "cashAndCashEquivalents",
    ]
    .iter()
    .map(|field| ReconciliationFinding {
        field: (*field).into(),
        status: ReconciliationStatus::Missing {
            reason: reason.into(),
        },
    })
    .collect()
}

fn feed_value(annual: &AnnualRecord, field: &str) -> Option<Decimal> {
    let keys: &[&str] = &[field];
    let mut total = Decimal::ZERO;
    for key in keys {
        let amount = annual.fields.get(*key)?.amount()?;
        total = total.checked_add(amount)?;
    }
    Some(total)
}

#[derive(Clone, Copy)]
struct FactQuery<'a> {
    unit: &'a str,
    annual: &'a AnnualRecord,
    as_of: &'a str,
    duration: bool,
    accession: Option<&'a str>,
    strict_latest_conflicts: bool,
}

fn sum_concepts(
    taxonomy: &serde_json::Map<String, Value>,
    concepts: &[(&str, &str)],
    query: FactQuery<'_>,
) -> (Option<Decimal>, Option<String>) {
    let mut sum = Decimal::ZERO;
    let mut found = false;
    for (concept, _) in concepts {
        let (amount, conflicted) = fact_value(taxonomy, concept, query);
        if conflicted {
            return (
                None,
                Some("SEC companyfacts concept has conflicting values for this period".into()),
            );
        }
        if let Some(amount) = amount {
            let Some(next) = sum.checked_add(amount) else {
                return (None, Some("SEC companyfacts sum overflowed".into()));
            };
            sum = next;
            found = true;
        }
    }
    (found.then_some(sum), None)
}

fn select_total_debt(
    taxonomy: &serde_json::Map<String, Value>,
    use_ifrs: bool,
    query: FactQuery<'_>,
) -> (Option<Decimal>, Option<String>) {
    if use_ifrs {
        let (sum, err) = sum_concepts(
            taxonomy,
            &[
                ("NoncurrentPortionOfNoncurrentBorrowings", ""),
                ("CurrentPortionOfNoncurrentBorrowings", ""),
                ("ShorttermBorrowings", ""),
            ],
            query,
        );
        if sum.is_some() || err.is_some() {
            return (sum, err);
        }
        return select_concepts(taxonomy, &[("Borrowings", "")], query);
    }

    let mut sum = Decimal::ZERO;
    let mut found = false;
    let (lt_noncurrent, lt_conflicted) = fact_value(taxonomy, "LongTermDebtNoncurrent", query);
    if lt_conflicted {
        return (
            None,
            Some("SEC companyfacts concept has conflicting values for this period".into()),
        );
    }
    if let Some(amount) = lt_noncurrent {
        sum = amount;
        found = true;
    }

    let (lt_current, ltc_conflicted) = fact_value(taxonomy, "LongTermDebtCurrent", query);
    if ltc_conflicted {
        return (
            None,
            Some("SEC companyfacts concept has conflicting values for this period".into()),
        );
    }
    let mut used_debt_current = false;
    if let Some(amount) = lt_current {
        let Some(next) = sum.checked_add(amount) else {
            return (None, Some("SEC companyfacts sum overflowed".into()));
        };
        sum = next;
        found = true;
    } else {
        let (debt_current, dc_conflicted) = fact_value(taxonomy, "DebtCurrent", query);
        if dc_conflicted {
            return (
                None,
                Some("SEC companyfacts concept has conflicting values for this period".into()),
            );
        }
        if let Some(amount) = debt_current {
            let Some(next) = sum.checked_add(amount) else {
                return (None, Some("SEC companyfacts sum overflowed".into()));
            };
            sum = next;
            found = true;
            used_debt_current = true;
        }
    }

    if !used_debt_current {
        let (st_debt, st_err) = select_concepts(
            taxonomy,
            &[("ShortTermBorrowings", ""), ("CommercialPaper", "")],
            query,
        );
        if st_err.is_some() {
            return (None, st_err);
        }
        if let Some(amount) = st_debt {
            let Some(next) = sum.checked_add(amount) else {
                return (None, Some("SEC companyfacts sum overflowed".into()));
            };
            sum = next;
            found = true;
        }
    }

    if found {
        return (Some(sum), None);
    }
    select_concepts(
        taxonomy,
        &[
            ("LongTermDebt", ""),
            ("LongTermDebtAndCapitalLeaseObligations", ""),
        ],
        query,
    )
}

fn select_concepts(
    taxonomy: &serde_json::Map<String, Value>,
    concepts: &[(&str, &str)],
    query: FactQuery<'_>,
) -> (Option<Decimal>, Option<String>) {
    for (concept, _) in concepts {
        let (value, conflicted) = fact_value(taxonomy, concept, query);
        if conflicted {
            return (
                None,
                Some("SEC companyfacts concept has conflicting values for this period".into()),
            );
        }
        if let Some(value) = value {
            return (Some(value), None);
        }
    }
    (None, None)
}

fn fact_value(
    taxonomy: &serde_json::Map<String, Value>,
    concept: &str,
    query: FactQuery<'_>,
) -> (Option<Decimal>, bool) {
    let Some(fact) = taxonomy.get(concept) else {
        return (None, false);
    };
    let Some(units) = fact.get("units").and_then(Value::as_object) else {
        return (None, false);
    };
    let Some(rows) = units.get(query.unit).and_then(Value::as_array) else {
        return (None, false);
    };
    let mut selected: Option<(String, Decimal)> = None;
    let mut selected_conflicted = false;
    for row in rows {
        if query
            .accession
            .is_some_and(|expected| row.get("accn").and_then(Value::as_str) != Some(expected))
        {
            continue;
        }
        let Some(filed) = row.get("filed").and_then(Value::as_str) else {
            continue;
        };
        let Some(end) = row.get("end").and_then(Value::as_str) else {
            continue;
        };
        if validate_date(filed).is_err() || validate_date(end).is_err() {
            continue;
        }
        if filed > query.as_of || end != query.annual.period_end {
            continue;
        }
        let form = row.get("form").and_then(Value::as_str).unwrap_or("");
        if !matches!(
            form,
            "10-K" | "10-K/A" | "10-KT" | "10-KT/A" | "20-F" | "20-F/A" | "40-F" | "40-F/A"
        ) {
            continue;
        }
        if row.get("fp").and_then(Value::as_str) != Some("FY") {
            continue;
        }
        let valid_period = if query.duration {
            let Some(start) = row.get("start").and_then(Value::as_str) else {
                continue;
            };
            if period_days(start, end).is_none_or(|days| !(350..=380).contains(&days)) {
                continue;
            }
            true
        } else {
            row.get("start").is_none_or(Value::is_null)
        };
        if !valid_period {
            continue;
        }
        let value = if query.strict_latest_conflicts {
            let Some(value) = row.get("val").and_then(decimal_value) else {
                continue;
            };
            value
        } else {
            let Some(raw_value) = row.get("val") else {
                continue;
            };
            let Some(value) = decimal_value(raw_value) else {
                continue;
            };
            value
        };
        match selected.as_ref() {
            None => selected = Some((filed.into(), value)),
            Some((previous_filed, _)) if filed > previous_filed.as_str() => {
                selected = Some((filed.into(), value));
                selected_conflicted = false;
            }
            Some((previous_filed, previous_value))
                if filed == previous_filed.as_str()
                    && query.strict_latest_conflicts
                    && value != *previous_value =>
            {
                selected_conflicted = true;
            }
            _ => {}
        }
    }
    if selected_conflicted {
        (None, true)
    } else {
        (selected.map(|(_, value)| value), false)
    }
}

fn period_days(start: &str, end: &str) -> Option<i32> {
    let format = time::format_description::parse_borrowed::<2>("[year]-[month]-[day]").ok()?;
    let start = time::Date::parse(start, &format).ok()?;
    let end = time::Date::parse(end, &format).ok()?;
    end.to_julian_day().checked_sub(start.to_julian_day())
}

fn decimal_value(value: &Value) -> Option<Decimal> {
    match value {
        Value::Number(number) => Decimal::from_str_exact(&number.to_string()).ok(),
        Value::String(text) => Decimal::from_str_exact(text).ok(),
        _ => None,
    }
}

fn compare(
    field: &str,
    feed: Option<Decimal>,
    filing: Option<Decimal>,
    filing_reason: Option<String>,
    tolerance: Decimal,
) -> Result<ReconciliationFinding> {
    let status = match (feed, filing) {
        (Some(feed), Some(filing)) => {
            let difference = feed
                .checked_sub(filing)
                .and_then(abs_decimal)
                .ok_or_else(|| {
                    Error::Invalid(format!("reconciliation arithmetic overflow for {field}"))
                })?;
            let scale = abs_decimal(feed)
                .and_then(|left| abs_decimal(filing).map(|right| left.max(right)))
                .ok_or_else(|| {
                    Error::Invalid(format!("reconciliation scale overflow for {field}"))
                })?;
            let allowed_difference = scale.checked_mul(tolerance).ok_or_else(|| {
                Error::Invalid(format!("reconciliation tolerance overflow for {field}"))
            })?;
            if difference <= allowed_difference {
                ReconciliationStatus::Checked { feed, filing }
            } else {
                ReconciliationStatus::Mismatch {
                    feed,
                    filing,
                    difference,
                    allowed_difference,
                }
            }
        }
        (None, _) => ReconciliationStatus::Missing {
            reason: format!("feed field {field} is absent or not numeric in latest annual record"),
        },
        (_, None) => ReconciliationStatus::Missing {
            reason: filing_reason.unwrap_or_else(|| format!(
                "no matching SEC companyfacts value for {field} at the latest fiscal period with the required unit and period type"
            )),
        },
    };
    Ok(ReconciliationFinding {
        field: field.into(),
        status,
    })
}

fn abs_decimal(value: Decimal) -> Option<Decimal> {
    Some(value.abs())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use rust_decimal::Decimal;

    use super::{
        ReconciliationStatus, reconcile_companyfacts_for_accession_period,
        reconcile_companyfacts_legacy,
    };
    use crate::model::{AnnualRecord, Issuer, Observation, Provenance};

    fn annual(fiscal_year: i32, period_end: &str, amount: i64) -> AnnualRecord {
        AnnualRecord {
            fiscal_year,
            period_end: period_end.into(),
            currency: "USD".into(),
            fields: BTreeMap::from([(
                "revenue".into(),
                Observation::Value {
                    amount: Decimal::from(amount),
                    provenance: Provenance {
                        payload_hash: "a".repeat(64),
                        source: "feed".into(),
                        location: "annual/revenue".into(),
                        fiscal_period: Some(period_end.into()),
                        unit: "USD".into(),
                        retrieved_at: "2026-12-03T00:00:00Z".into(),
                        transformations: Vec::new(),
                    },
                },
            )]),
        }
    }

    #[test]
    fn attested_older_accession_is_reconciled_to_its_period() {
        let issuer = Issuer {
            id: "issuer-2".into(),
            cik: Some("0000000002".into()),
            cik_provenance: None,
            name: "Reference Test".into(),
            sector: None,
            industry: None,
            annuals: vec![
                annual(2025, "2025-12-31", 150),
                annual(2026, "2026-12-31", 250),
            ],
            sec_annuals: Vec::new(),
            filings: Vec::new(),
            filing_history_complete: None,
        };
        let facts = br#"{"cik":2,"facts":{"us-gaap":{"RevenueFromContractWithCustomerExcludingAssessedTax":{"units":{"USD":[{"end":"2025-12-31","val":150,"accn":"older-accession","fy":2025,"fp":"FY","form":"10-K","filed":"2026-02-15","start":"2025-01-01"},{"end":"2026-12-31","val":250,"accn":"latest-accession","fy":2026,"fp":"FY","form":"10-K","filed":"2027-02-15","start":"2026-01-01"}]}}}}}"#;
        let report = reconcile_companyfacts_for_accession_period(
            &issuer,
            facts,
            "2027-03-01",
            Decimal::new(1, 2),
            "older-accession",
            "2025-12-31",
        );
        assert!(report.is_ok());
        if let Ok(report) = report {
            assert_eq!(report.period_end.as_deref(), Some("2025-12-31"));
            assert!(report.findings.iter().any(|finding| {
                finding.field == "revenue"
                    && finding.status
                        == ReconciliationStatus::Checked {
                            feed: Decimal::from(150),
                            filing: Decimal::from(150),
                        }
            }));
        }
    }

    #[test]
    fn legacy_replay_keeps_first_same_date_companyfacts_value() {
        let issuer = Issuer {
            id: "issuer-2".into(),
            cik: Some("0000000002".into()),
            cik_provenance: None,
            name: "Reference Test".into(),
            sector: None,
            industry: None,
            annuals: vec![annual(2025, "2025-12-31", 150)],
            sec_annuals: Vec::new(),
            filings: Vec::new(),
            filing_history_complete: None,
        };
        let facts = br#"{"cik":2,"facts":{"us-gaap":{"RevenueFromContractWithCustomerExcludingAssessedTax":{"units":{"USD":[{"end":"2025-12-31","start":"2025-01-01","val":150,"fy":2025,"fp":"FY","form":"10-K","filed":"2026-02-15"},{"end":"2025-12-31","start":"2025-01-01","val":149,"fy":2025,"fp":"FY","form":"10-K","filed":"2026-02-15"}]}}}}}"#;
        let report =
            reconcile_companyfacts_legacy(&issuer, facts, "2026-12-02", Decimal::new(1, 2));
        assert!(report.is_ok());
        if let Ok(report) = report {
            assert!(report.findings.iter().any(|finding| {
                finding.field == "revenue"
                    && finding.status
                        == ReconciliationStatus::Checked {
                            feed: Decimal::from(150),
                            filing: Decimal::from(150),
                        }
            }));
        }
    }

    #[test]
    fn sum_concepts_sums_present_debt_and_preserves_conflicts_and_legacy_skips_missing_val() {
        let mut annual_row = annual(2025, "2025-12-31", 150);
        annual_row.fields.insert(
            "totalDebt".into(),
            Observation::Value {
                amount: Decimal::from(200),
                provenance: Provenance {
                    payload_hash: "0".repeat(64),
                    source: "feed".into(),
                    location: "annual/totalDebt".into(),
                    fiscal_period: Some("2025-12-31".into()),
                    unit: "USD".into(),
                    retrieved_at: "2026-12-03T00:00:00Z".into(),
                    transformations: Vec::new(),
                },
            },
        );
        let issuer = Issuer {
            id: "issuer-3".into(),
            cik: Some("0000000003".into()),
            cik_provenance: None,
            name: "Debt Test".into(),
            sector: None,
            industry: None,
            annuals: vec![annual_row],
            sec_annuals: Vec::new(),
            filings: Vec::new(),
            filing_history_complete: None,
        };
        // Only LongTermDebtNoncurrent present (other 2 debt concepts absent) -> must sum to 200.
        let partial_debt = br#"{"cik":3,"facts":{"us-gaap":{"LongTermDebtNoncurrent":{"units":{"USD":[{"end":"2025-12-31","val":200,"fy":2025,"fp":"FY","form":"10-K","filed":"2026-02-15"}]}}}}}"#;
        let report =
            super::reconcile_companyfacts(&issuer, partial_debt, "2026-12-04", Decimal::new(1, 2));
        assert!(report.is_ok());
        if let Ok(report) = report {
            assert!(report.findings.iter().any(|f| {
                f.field == "totalDebt"
                    && f.status
                        == ReconciliationStatus::Checked {
                            feed: Decimal::from(200),
                            filing: Decimal::from(200),
                        }
            }));
        }
        // Conflicting debt values on same filing date -> must preserve conflict reason.
        let conflict_debt = br#"{"cik":3,"facts":{"us-gaap":{"LongTermDebtCurrent":{"units":{"USD":[{"end":"2025-12-31","val":50,"fy":2025,"fp":"FY","form":"10-K","filed":"2026-02-15"},{"end":"2025-12-31","val":75,"fy":2025,"fp":"FY","form":"10-K","filed":"2026-02-15"}]}}}}}"#;
        let conflict_report =
            super::reconcile_companyfacts(&issuer, conflict_debt, "2026-12-04", Decimal::new(1, 2));
        assert!(conflict_report.is_ok());
        if let Ok(report) = conflict_report {
            assert!(report.findings.iter().any(|f| {
                f.field == "totalDebt"
                    && matches!(
                        &f.status,
                        ReconciliationStatus::Missing { reason } if reason.contains("conflicting")
                    )
            }));
        }
        // Legacy reconcile must skip a row lacking "val" and still find the valid row.
        let legacy_missing_val = br#"{"cik":3,"facts":{"us-gaap":{"RevenueFromContractWithCustomerExcludingAssessedTax":{"units":{"USD":[{"end":"2025-12-31","start":"2025-01-01","fy":2025,"fp":"FY","form":"10-K","filed":"2026-02-15"},{"end":"2025-12-31","start":"2025-01-01","val":150,"fy":2025,"fp":"FY","form":"10-K","filed":"2026-02-15"}]}}}}}"#;
        let legacy_report = reconcile_companyfacts_legacy(
            &issuer,
            legacy_missing_val,
            "2026-12-04",
            Decimal::new(1, 2),
        );
        assert!(legacy_report.is_ok());
        if let Ok(report) = legacy_report {
            assert!(report.findings.iter().any(|f| {
                f.field == "revenue"
                    && f.status
                        == ReconciliationStatus::Checked {
                            feed: Decimal::from(150),
                            filing: Decimal::from(150),
                        }
            }));
        }
    }
}
