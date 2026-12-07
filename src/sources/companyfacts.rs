//! Deterministic, source-separated SEC Company Facts annual statement mapping.
//!
//! This mapper only accepts facts filed in an indexed annual filing for the
//! exact fiscal period. It does not use comparative facts from later filings,
//! infer zero, convert currency, or reconcile the result against feed data.
//! Revenue is limited to `Revenues`; contract revenue and net sales are not
//! interchangeable with total revenue. Net income is `NetIncomeLoss`. Only
//! when that is absent is it derived as `ProfitLoss` minus
//! `NetIncomeLossAttributableToNoncontrollingInterest`, both from the same
//! accession and period, with a named gap; `ProfitLoss` alone (which includes
//! noncontrolling interests) is never used as net income. Interest
//! expense uses the standalone `InterestExpense` concept (SEC definition:
//! “Amount of the cost of borrowed funds accounted for as interest expense”);
//! operating-only, non-operating-only, debt-only and combined interest/debt
//! tags are not treated as aliases. Preferred stock remains an explicit
//! unsupported mapping. Capital lease obligations use only agreeing direct
//! total concepts, never maturity buckets or component sums.
use std::collections::{BTreeMap, BTreeSet};

use rust_decimal::Decimal;
use serde_json::{Map, Value};

use crate::error::{Error, Result};
use crate::model::{
    Dataset, FilingEvidence, RawPayload, SecAnnualRecord, SecFactState, SecFactValue,
    SecSharePeriod, sha256, validate_date,
};

use super::parse;

const MAX_ANNUAL_FILINGS: usize = 2_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompanyFactsAnnualMappings {
    pub sec_annuals: Vec<SecAnnualRecord>,
    pub gaps: Vec<CompanyFactsMappingGap>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CompanyFactsMappingGap {
    pub period_end: String,
    pub field: String,
    pub code: String,
    pub reason: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PeriodKind {
    Duration,
    Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UnitKind {
    Currency,
    Shares,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Combine {
    AgreeingAliases,
    SumComponents,
    /// Use the first listed concept that has a value for the exact filing and
    /// period. Later concepts are narrower fallbacks, never summed or mixed.
    FirstPresent,
}

/// Cash-flow and balance fields added for the Filter 4 cash-yield checks.
/// They never participate in the fiscal-period anchor, so adding them cannot
/// change how the original fields map; each must still match that anchor.
const SUPPLEMENTAL_FIELDS: &[&str] = &[
    "operatingCashFlow",
    "totalAssets",
    "dividendPayments",
    "shareRepurchasePayments",
    "shareIssuanceProceeds",
];

#[derive(Clone, Copy)]
struct FieldSpec {
    name: &'static str,
    concepts: &'static [&'static str],
    unit: UnitKind,
    period: PeriodKind,
    combine: Combine,
    unsupported: Option<&'static str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FilingChoice {
    filing_date: String,
    form: String,
    accession: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FactValue {
    amount: Decimal,
    tag: String,
    unit: String,
    pointer: String,
    accession: String,
    filed: String,
    start: Option<String>,
    end: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FieldValue {
    amount: Decimal,
    unit: String,
    values: Vec<FactValue>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FiscalYear {
    value: Option<i32>,
    ambiguous: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum FieldFailure {
    Missing,
    Unsupported(&'static str),
    Ambiguous(&'static str, Vec<String>),
    Invalid(&'static str),
}

const FIELD_SPECS: &[FieldSpec] = &[
    FieldSpec {
        name: "revenue",
        concepts: &["Revenues"],
        unit: UnitKind::Currency,
        period: PeriodKind::Duration,
        combine: Combine::AgreeingAliases,
        unsupported: None,
    },
    FieldSpec {
        name: "operatingIncome",
        concepts: &["OperatingIncomeLoss"],
        unit: UnitKind::Currency,
        period: PeriodKind::Duration,
        combine: Combine::AgreeingAliases,
        unsupported: None,
    },
    FieldSpec {
        name: "netIncome",
        concepts: &["NetIncomeLoss"],
        unit: UnitKind::Currency,
        period: PeriodKind::Duration,
        combine: Combine::AgreeingAliases,
        unsupported: None,
    },
    FieldSpec {
        name: "weightedAverageShsOutDil",
        concepts: &["WeightedAverageNumberOfDilutedSharesOutstanding"],
        unit: UnitKind::Shares,
        period: PeriodKind::Duration,
        combine: Combine::AgreeingAliases,
        unsupported: None,
    },
    FieldSpec {
        name: "interestExpense",
        concepts: &["InterestExpense"],
        unit: UnitKind::Currency,
        period: PeriodKind::Duration,
        combine: Combine::AgreeingAliases,
        unsupported: None,
    },
    FieldSpec {
        name: "cashAndCashEquivalents",
        concepts: &["CashAndCashEquivalentsAtCarryingValue"],
        unit: UnitKind::Currency,
        period: PeriodKind::Instant,
        combine: Combine::AgreeingAliases,
        unsupported: None,
    },
    FieldSpec {
        name: "shortTermInvestments",
        concepts: &["ShortTermInvestments"],
        unit: UnitKind::Currency,
        period: PeriodKind::Instant,
        combine: Combine::AgreeingAliases,
        unsupported: None,
    },
    FieldSpec {
        name: "totalDebt",
        concepts: &[
            "LongTermDebtCurrent",
            "LongTermDebtNoncurrent",
            "ShortTermBorrowings",
        ],
        unit: UnitKind::Currency,
        period: PeriodKind::Instant,
        combine: Combine::SumComponents,
        unsupported: None,
    },
    FieldSpec {
        name: "capitalLeaseObligations",
        concepts: &["FinanceLeaseLiability", "CapitalLeaseObligations"],
        unit: UnitKind::Currency,
        period: PeriodKind::Instant,
        combine: Combine::AgreeingAliases,
        unsupported: None,
    },
    FieldSpec {
        name: "preferredStock",
        concepts: &[],
        unit: UnitKind::Currency,
        period: PeriodKind::Instant,
        combine: Combine::AgreeingAliases,
        unsupported: Some(
            "unsupported: PreferredStockValue is par or stated value, not the outstanding preferred equity claim",
        ),
    },
    FieldSpec {
        name: "minorityInterest",
        concepts: &["MinorityInterest"],
        unit: UnitKind::Currency,
        period: PeriodKind::Instant,
        combine: Combine::AgreeingAliases,
        unsupported: None,
    },
    FieldSpec {
        name: "totalStockholdersEquity",
        concepts: &["StockholdersEquity"],
        unit: UnitKind::Currency,
        period: PeriodKind::Instant,
        combine: Combine::AgreeingAliases,
        unsupported: None,
    },
    FieldSpec {
        name: "goodwill",
        concepts: &["Goodwill"],
        unit: UnitKind::Currency,
        period: PeriodKind::Instant,
        combine: Combine::AgreeingAliases,
        unsupported: None,
    },
    FieldSpec {
        name: "intangibleAssets",
        concepts: &["IntangibleAssetsNetExcludingGoodwill"],
        unit: UnitKind::Currency,
        period: PeriodKind::Instant,
        combine: Combine::AgreeingAliases,
        unsupported: None,
    },
    FieldSpec {
        name: "totalCurrentAssets",
        concepts: &["AssetsCurrent"],
        unit: UnitKind::Currency,
        period: PeriodKind::Instant,
        combine: Combine::AgreeingAliases,
        unsupported: None,
    },
    FieldSpec {
        name: "totalLiabilities",
        concepts: &["Liabilities"],
        unit: UnitKind::Currency,
        period: PeriodKind::Instant,
        combine: Combine::AgreeingAliases,
        unsupported: None,
    },
    FieldSpec {
        name: "depreciationAndAmortization",
        concepts: &["DepreciationDepletionAndAmortization"],
        unit: UnitKind::Currency,
        period: PeriodKind::Duration,
        combine: Combine::AgreeingAliases,
        unsupported: None,
    },
    FieldSpec {
        name: "capitalExpenditure",
        concepts: &["PaymentsToAcquirePropertyPlantAndEquipment"],
        unit: UnitKind::Currency,
        period: PeriodKind::Duration,
        combine: Combine::AgreeingAliases,
        unsupported: None,
    },
    FieldSpec {
        name: "acquisitionsNet",
        concepts: &["PaymentsToAcquireBusinessesNetOfCashAcquired"],
        unit: UnitKind::Currency,
        period: PeriodKind::Duration,
        combine: Combine::AgreeingAliases,
        unsupported: None,
    },
    FieldSpec {
        name: "stockBasedCompensation",
        concepts: &["ShareBasedCompensation"],
        unit: UnitKind::Currency,
        period: PeriodKind::Duration,
        combine: Combine::AgreeingAliases,
        unsupported: None,
    },
    FieldSpec {
        name: "operatingCashFlow",
        concepts: &[
            "NetCashProvidedByUsedInOperatingActivities",
            "NetCashProvidedByUsedInOperatingActivitiesContinuingOperations",
        ],
        unit: UnitKind::Currency,
        period: PeriodKind::Duration,
        combine: Combine::FirstPresent,
        unsupported: None,
    },
    FieldSpec {
        name: "totalAssets",
        concepts: &["Assets"],
        unit: UnitKind::Currency,
        period: PeriodKind::Instant,
        combine: Combine::AgreeingAliases,
        unsupported: None,
    },
    FieldSpec {
        name: "dividendPayments",
        concepts: &["PaymentsOfDividendsCommonStock", "PaymentsOfDividends"],
        unit: UnitKind::Currency,
        period: PeriodKind::Duration,
        combine: Combine::FirstPresent,
        unsupported: None,
    },
    FieldSpec {
        name: "shareRepurchasePayments",
        concepts: &["PaymentsForRepurchaseOfCommonStock"],
        unit: UnitKind::Currency,
        period: PeriodKind::Duration,
        combine: Combine::AgreeingAliases,
        unsupported: None,
    },
    FieldSpec {
        name: "shareIssuanceProceeds",
        concepts: &[
            "ProceedsFromIssuanceOfCommonStock",
            "ProceedsFromStockOptionsExercised",
        ],
        unit: UnitKind::Currency,
        period: PeriodKind::Duration,
        combine: Combine::FirstPresent,
        unsupported: None,
    },
];

pub fn map_companyfacts_annual(
    payload: &RawPayload,
    expected_cik: &str,
    filings: &[FilingEvidence],
    as_of: &str,
) -> Result<CompanyFactsAnnualMappings> {
    validate_date(as_of)?;
    if payload.reference.dataset != Dataset::SecCompanyFacts {
        return Err(Error::Invalid(
            "annual Company Facts mapper requires a sec_company_facts payload".into(),
        ));
    }
    if sha256(&payload.bytes) != payload.reference.hash {
        return Err(Error::Integrity(
            "Company Facts payload hash does not match its reference".into(),
        ));
    }
    let expected_cik = parse::cik(Some(&Value::String(expected_cik.to_owned())))
        .ok_or_else(|| Error::Invalid("expected SEC CIK is invalid".into()))?;
    let expected_subject = format!("cik:{expected_cik}");
    if payload.reference.subject.as_deref() != Some(expected_subject.as_str()) {
        return Err(Error::Source(
            "SEC Company Facts payload subject does not match issuer identity".into(),
        ));
    }
    let facts: Value = serde_json::from_slice(&payload.bytes)
        .map_err(|_| Error::Source("invalid SEC Company Facts JSON".into()))?;
    let actual_cik = parse::cik(facts.get("cik"));
    if actual_cik.as_deref() != Some(expected_cik.as_str()) {
        return Err(Error::Source(
            "SEC Company Facts CIK does not match issuer identity".into(),
        ));
    }
    let fact_root = facts
        .get("facts")
        .and_then(Value::as_object)
        .ok_or_else(|| Error::Source("SEC Company Facts facts object absent".into()))?;
    let gaap = fact_root.get("us-gaap").and_then(Value::as_object);
    let filings_by_period = eligible_annual_filings(filings, as_of)?;
    let latest_period_end = filings_by_period.keys().next_back().cloned();
    let mut result = CompanyFactsAnnualMappings {
        sec_annuals: Vec::new(),
        gaps: Vec::new(),
    };
    if filings_by_period.len() > crate::model::MAX_YEARS {
        return Err(Error::Limit("SEC annual period count".into()));
    }
    for (period_end, candidates) in filings_by_period {
        let chosen = choose_annual_filing(&candidates);
        if chosen.len() != 1 {
            let latest_filing_date = candidates
                .first()
                .map(|candidate| candidate.filing_date.as_str())
                .unwrap_or("unknown");
            let accessions = candidates
                .iter()
                .map(|candidate| format!("{} ({})", candidate.accession, candidate.form))
                .collect::<Vec<_>>()
                .join(",");
            for spec in FIELD_SPECS {
                result.gaps.push(CompanyFactsMappingGap {
                    period_end: period_end.clone(),
                    field: spec.name.into(),
                    code: "sec_companyfacts_annual_filing_ambiguous".into(),
                    reason: format!(
                        "{} annual accessions for report date {period_end} share latest filing date {latest_filing_date}; no source selected ({accessions})",
                        candidates.len()
                    ),
                });
            }
            continue;
        }
        let filing = chosen
            .first()
            .ok_or_else(|| Error::Integrity("selected annual filing disappeared".into()))?;
        let fiscal_year = gaap.map_or(
            FiscalYear {
                value: None,
                ambiguous: false,
            },
            |taxonomy| infer_fiscal_year(taxonomy, filing, &period_end, as_of),
        );
        if fiscal_year.value.is_none() {
            result.gaps.push(CompanyFactsMappingGap {
                period_end: period_end.clone(),
                field: "__period__".into(),
                code: if fiscal_year.ambiguous {
                    "sec_companyfacts_fiscal_year_ambiguous".into()
                } else {
                    "sec_companyfacts_fiscal_year_missing".into()
                },
                reason: if fiscal_year.ambiguous {
                    "the selected accession reports conflicting fiscal-year labels for this exact annual period".into()
                } else {
                    "the selected accession has no supported fiscal-year label for this exact annual period".into()
                },
            });
        }
        let mut fields = BTreeMap::new();
        let currency =
            gaap.and_then(|taxonomy| infer_currency(taxonomy, filing, &period_end, as_of));
        let duration_starts = gaap.map_or_else(BTreeSet::new, |taxonomy| {
            period_duration_starts(taxonomy, filing, &period_end, currency.as_deref(), as_of)
        });
        for spec in FIELD_SPECS {
            let failure = if fiscal_year.ambiguous {
                Some(FieldFailure::Ambiguous(
                    "selected annual accession has conflicting fiscal-year labels",
                    Vec::new(),
                ))
            } else if spec.unsupported.is_some() {
                Some(FieldFailure::Unsupported(
                    spec.unsupported.unwrap_or("unsupported taxonomy mapping"),
                ))
            } else if spec.unit == UnitKind::Currency && currency.is_none() {
                Some(FieldFailure::Invalid(
                    "reporting currency is absent or ambiguous for this exact filing and period",
                ))
            } else if spec.period == PeriodKind::Duration && duration_starts.len() > 1 {
                Some(FieldFailure::Ambiguous(
                    "annual duration tags do not share one economic period start",
                    Vec::new(),
                ))
            } else {
                None
            };
            let mapped = if let Some(failure) = failure {
                Err(failure)
            } else if let Some(taxonomy) = gaap {
                map_field(
                    taxonomy,
                    spec,
                    filing,
                    &period_end,
                    currency.as_deref(),
                    as_of,
                )
            } else {
                Err(FieldFailure::Missing)
            };
            let mut derived_net_income = false;
            let mapped = match (mapped, gaap) {
                (
                    Err(failure @ (FieldFailure::Missing | FieldFailure::Unsupported(_))),
                    Some(taxonomy),
                ) if spec.name == "netIncome"
                    && !fiscal_year.ambiguous
                    && duration_starts.len() <= 1 =>
                {
                    match net_income_from_profit_loss(
                        taxonomy,
                        filing,
                        &period_end,
                        currency.as_deref(),
                        as_of,
                        &duration_starts,
                    ) {
                        Some(value) => {
                            derived_net_income = true;
                            Ok(value)
                        }
                        None => Err(failure),
                    }
                }
                (other, _) => other,
            };
            if derived_net_income {
                result.gaps.push(CompanyFactsMappingGap {
                    period_end: period_end.clone(),
                    field: spec.name.into(),
                    code: "sec_companyfacts_net_income_derived".into(),
                    reason: "NetIncomeLoss is not reported; net income derived as ProfitLoss minus NetIncomeLossAttributableToNoncontrollingInterest from the same accession and period".into(),
                });
            }
            let mapped = match mapped {
                Ok(value)
                    if SUPPLEMENTAL_FIELDS.contains(&spec.name)
                        && spec.period == PeriodKind::Duration
                        && !supplemental_start_matches(&value, &duration_starts) =>
                {
                    Err(FieldFailure::Ambiguous(
                        "cash-flow fact does not share the annual period start of the anchor fields",
                        value
                            .values
                            .iter()
                            .map(|fact| fact.pointer.clone())
                            .collect(),
                    ))
                }
                other => other,
            };
            let observation = match mapped {
                Ok(value) => sec_value(spec, value),
                Err(failure) => {
                    let (code, reason) = if filing.form.ends_with("/A")
                        && failure == FieldFailure::Missing
                    {
                        (
                            "sec_companyfacts_amendment_scope_unavailable".into(),
                            "latest same-period annual amendment has no matching fact for this field; original filing values are not substituted".into(),
                        )
                    } else {
                        failure_description(spec, failure.clone())
                    };
                    result.gaps.push(CompanyFactsMappingGap {
                        period_end: period_end.clone(),
                        field: spec.name.into(),
                        code,
                        reason: reason.clone(),
                    });
                    sec_missing_value(spec, failure, reason)
                }
            };
            if spec.name == "capitalLeaseObligations"
                && observation.state == SecFactState::Value
                && observation
                    .amount
                    .is_some_and(|amount| amount > Decimal::ZERO)
            {
                result.gaps.push(CompanyFactsMappingGap {
                    period_end: period_end.clone(),
                    field: spec.name.into(),
                    code: "sec_companyfacts_lease_bridge_scope_unverified".into(),
                    reason: "positive finance lease liability is reported, but its overlap with total debt is not established; no financeLeasesOutsideDebt amount is inferred".into(),
                });
            }
            fields.insert(spec.name.to_owned(), observation);
        }
        let mut record = SecAnnualRecord {
            fiscal_year: fiscal_year.value,
            period_end: period_end.clone(),
            currency: currency.unwrap_or_else(|| "UNK".into()),
            accession: filing.accession.clone(),
            form: filing.form.clone(),
            filing_date: filing.filing_date.clone(),
            report_date: period_end,
            payload_hash: payload.reference.hash.clone(),
            source: payload.reference.source.clone(),
            retrieved_at: payload.reference.retrieved_at.clone(),
            fields,
            same_accession_share_periods: Vec::new(),
        };
        if latest_period_end.as_deref() == Some(record.period_end.as_str()) {
            record.same_accession_share_periods = same_accession_share_periods(
                gaap,
                filing,
                &record,
                &result.sec_annuals,
                filings,
                as_of,
            );
            if record.same_accession_share_periods.is_empty() {
                result.gaps.push(CompanyFactsMappingGap {
                    period_end: record.period_end.clone(),
                    field: "weightedAverageShsOutDil".into(),
                    code: "sec_companyfacts_same_accession_share_pair_unavailable".into(),
                    reason: "latest annual filing does not contain one unambiguous adjacent-year diluted-share pair in the same accession; no cross-filing share basis is inferred".into(),
                });
            }
        }
        result.sec_annuals.push(record);
    }
    result
        .sec_annuals
        .sort_by(|left, right| left.period_end.cmp(&right.period_end));
    result.gaps.sort();
    Ok(result)
}

fn same_accession_share_periods(
    gaap: Option<&Map<String, Value>>,
    filing: &FilingChoice,
    current: &SecAnnualRecord,
    prior_records: &[SecAnnualRecord],
    issuer_filings: &[FilingEvidence],
    as_of: &str,
) -> Vec<SecSharePeriod> {
    let Some(gaap) = gaap else {
        return Vec::new();
    };
    let Some(current_fiscal_year) = current.fiscal_year else {
        return Vec::new();
    };
    if current.accession != filing.accession
        || current.form != filing.form
        || current.filing_date != filing.filing_date
        || issuer_filings.iter().any(|item| {
            item.non_reliance
                && item.filing_date.as_str() >= filing.filing_date.as_str()
                && item.filing_date.as_str() <= as_of
        })
    {
        return Vec::new();
    }
    let prior_fiscal_year = match current_fiscal_year.checked_sub(1) {
        Some(year) => year,
        None => return Vec::new(),
    };
    let prior_candidates: Vec<_> = prior_records
        .iter()
        .filter(|record| record.fiscal_year == Some(prior_fiscal_year))
        .collect();
    let [prior] = prior_candidates.as_slice() else {
        return Vec::new();
    };
    let Some(current_fact) = current.fields.get("weightedAverageShsOutDil") else {
        return Vec::new();
    };
    if !valid_share_fact(current_fact) {
        return Vec::new();
    }
    let spec = match FIELD_SPECS
        .iter()
        .find(|spec| spec.name == "weightedAverageShsOutDil")
    {
        Some(spec) => spec,
        None => return Vec::new(),
    };
    let Ok(prior_values) = map_field(gaap, spec, filing, &prior.period_end, None, as_of) else {
        return Vec::new();
    };
    let prior_fact = sec_value(spec, prior_values);
    if !valid_share_fact(&prior_fact)
        || current_fact.start_date.is_none()
        || next_calendar_day(&prior.period_end).as_deref() != current_fact.start_date.as_deref()
        || !valid_duration(
            prior_fact.start_date.as_deref().unwrap_or_default(),
            &prior.period_end,
        )
        || !valid_duration(
            current_fact.start_date.as_deref().unwrap_or_default(),
            &current.period_end,
        )
    {
        return Vec::new();
    }
    let Some(days) = elapsed_days(&prior.period_end, &current.period_end) else {
        return Vec::new();
    };
    if !(350..=380).contains(&days) || prior_fiscal_year.checked_add(1) != Some(current_fiscal_year)
    {
        return Vec::new();
    }
    vec![
        SecSharePeriod {
            fiscal_year: prior_fiscal_year,
            period_end: prior.period_end.clone(),
            fact: prior_fact,
        },
        SecSharePeriod {
            fiscal_year: current_fiscal_year,
            period_end: current.period_end.clone(),
            fact: current_fact.clone(),
        },
    ]
}

fn valid_share_fact(fact: &SecFactValue) -> bool {
    fact.state == SecFactState::Value
        && fact.amount.is_some_and(|amount| amount > Decimal::ZERO)
        && fact.unit == "shares"
        && fact.start_date.is_some()
        && fact.concepts == ["WeightedAverageNumberOfDilutedSharesOutstanding"]
        && !fact.locations.is_empty()
}

fn elapsed_days(start: &str, end: &str) -> Option<i64> {
    let format = time::format_description::parse_borrowed::<2>("[year]-[month]-[day]").ok()?;
    let start = time::Date::parse(start, &format).ok()?;
    let end = time::Date::parse(end, &format).ok()?;
    Some(i64::from(
        end.to_julian_day().checked_sub(start.to_julian_day())?,
    ))
}

fn next_calendar_day(date: &str) -> Option<String> {
    let format = time::format_description::parse_borrowed::<2>("[year]-[month]-[day]").ok()?;
    time::Date::parse(date, &format)
        .ok()?
        .next_day()?
        .format(&format)
        .ok()
}

fn eligible_annual_filings(
    filings: &[FilingEvidence],
    as_of: &str,
) -> Result<BTreeMap<String, Vec<FilingChoice>>> {
    if filings.len() > MAX_ANNUAL_FILINGS {
        return Err(Error::Limit("SEC filing history count".into()));
    }
    let mut by_period = BTreeMap::<String, BTreeSet<(String, String, String)>>::new();
    for filing in filings {
        if !is_annual_form(&filing.form) {
            continue;
        }
        validate_date(&filing.filing_date)?;
        if filing.filing_date.as_str() > as_of {
            continue;
        }
        let Some(period_end) = &filing.report_date else {
            continue;
        };
        validate_date(period_end)?;
        if filing.filing_date.as_str() < period_end.as_str() {
            return Err(Error::Source(
                "annual SEC filing date precedes its report date".into(),
            ));
        }
        if period_end.as_str() > as_of {
            continue;
        }
        let _ = canonical_accession(&filing.accession)?;
        by_period.entry(period_end.clone()).or_default().insert((
            filing.filing_date.clone(),
            filing.form.clone(),
            filing.accession.clone(),
        ));
    }
    Ok(by_period
        .into_iter()
        .map(|(period_end, rows)| {
            let mut candidates: Vec<FilingChoice> = rows
                .into_iter()
                .map(|(filing_date, form, accession)| FilingChoice {
                    filing_date,
                    form,
                    accession,
                })
                .collect();
            candidates.sort_by(|left, right| {
                right
                    .filing_date
                    .cmp(&left.filing_date)
                    .then_with(|| left.accession.cmp(&right.accession))
                    .then_with(|| left.form.cmp(&right.form))
            });
            (period_end, candidates)
        })
        .collect())
}

fn infer_fiscal_year(
    gaap: &Map<String, Value>,
    filing: &FilingChoice,
    period_end: &str,
    as_of: &str,
) -> FiscalYear {
    let mut years = BTreeSet::new();
    for spec in FIELD_SPECS {
        let units: &[&str] = match spec.unit {
            UnitKind::Currency => &[],
            UnitKind::Shares => &["shares"],
        };
        for concept in spec.concepts {
            let Some(unit_map) = gaap
                .get(*concept)
                .and_then(|value| value.get("units"))
                .and_then(Value::as_object)
            else {
                continue;
            };
            for (unit, rows) in unit_map {
                if match spec.unit {
                    UnitKind::Currency => !valid_currency(unit),
                    UnitKind::Shares => !units.contains(&unit.as_str()),
                } {
                    continue;
                }
                let Some(rows) = rows.as_array() else {
                    continue;
                };
                for row in rows {
                    if !row_matches_filing(row, filing, period_end, as_of) {
                        continue;
                    }
                    let period_valid = match spec.period {
                        PeriodKind::Duration => row
                            .get("start")
                            .and_then(Value::as_str)
                            .is_some_and(|start| valid_duration(start, period_end)),
                        PeriodKind::Instant => row.get("start").is_none_or(Value::is_null),
                    };
                    if period_valid
                        && let Some(year) = row.get("fy").and_then(Value::as_i64)
                        && let Ok(year) = i32::try_from(year)
                    {
                        years.insert(year);
                    }
                }
            }
        }
    }
    match years.len() {
        0 => FiscalYear {
            value: None,
            ambiguous: false,
        },
        1 => FiscalYear {
            value: years.first().copied(),
            ambiguous: false,
        },
        _ => FiscalYear {
            value: None,
            ambiguous: true,
        },
    }
}

fn choose_annual_filing(candidates: &[FilingChoice]) -> Vec<FilingChoice> {
    let Some(latest_date) = candidates
        .first()
        .map(|candidate| candidate.filing_date.as_str())
    else {
        return Vec::new();
    };
    candidates
        .iter()
        .filter(|candidate| candidate.filing_date == latest_date)
        .cloned()
        .collect()
}

fn infer_currency(
    gaap: &Map<String, Value>,
    filing: &FilingChoice,
    period_end: &str,
    as_of: &str,
) -> Option<String> {
    let mut units = BTreeSet::new();
    for concept in gaap.values() {
        let Some(unit_map) = concept.get("units").and_then(Value::as_object) else {
            continue;
        };
        for (unit, rows) in unit_map {
            if !valid_currency(unit) {
                continue;
            }
            let Some(rows) = rows.as_array() else {
                continue;
            };
            if rows.iter().any(|row| {
                row_matches_filing(row, filing, period_end, as_of)
                    && row.get("fp").and_then(Value::as_str) == Some("FY")
            }) {
                units.insert(unit.clone());
            }
        }
    }
    if units.len() == 1 {
        units.into_iter().next()
    } else {
        None
    }
}

const PROFIT_LOSS_SPEC: FieldSpec = FieldSpec {
    name: "profitLoss",
    concepts: &["ProfitLoss"],
    unit: UnitKind::Currency,
    period: PeriodKind::Duration,
    combine: Combine::AgreeingAliases,
    unsupported: None,
};

const NONCONTROLLING_SPEC: FieldSpec = FieldSpec {
    name: "noncontrollingInterestIncome",
    concepts: &["NetIncomeLossAttributableToNoncontrollingInterest"],
    unit: UnitKind::Currency,
    period: PeriodKind::Duration,
    combine: Combine::AgreeingAliases,
    unsupported: None,
};

/// Net income attributable to the parent when `NetIncomeLoss` is absent:
/// `ProfitLoss` − `NetIncomeLossAttributableToNoncontrollingInterest`. Both
/// must be present for the exact accession and period and share the anchor
/// period start; otherwise nothing is derived.
fn net_income_from_profit_loss(
    gaap: &Map<String, Value>,
    filing: &FilingChoice,
    period_end: &str,
    currency: Option<&str>,
    as_of: &str,
    anchor_starts: &BTreeSet<String>,
) -> Option<FieldValue> {
    let profit = map_field(gaap, &PROFIT_LOSS_SPEC, filing, period_end, currency, as_of).ok()?;
    let minority = map_field(
        gaap,
        &NONCONTROLLING_SPEC,
        filing,
        period_end,
        currency,
        as_of,
    )
    .ok()?;
    if profit.unit != minority.unit
        || !supplemental_start_matches(&profit, anchor_starts)
        || !supplemental_start_matches(&minority, anchor_starts)
    {
        return None;
    }
    let starts: BTreeSet<&str> = profit
        .values
        .iter()
        .chain(minority.values.iter())
        .filter_map(|fact| fact.start.as_deref())
        .collect();
    if starts.len() > 1 {
        return None;
    }
    let amount = profit.amount.checked_sub(minority.amount)?;
    let mut values = profit.values;
    values.extend(minority.values);
    Some(FieldValue {
        amount,
        unit: profit.unit,
        values,
    })
}

/// A supplemental duration field must use the single anchor start when one is
/// known. With no anchor start there is nothing to contradict.
fn supplemental_start_matches(value: &FieldValue, anchor_starts: &BTreeSet<String>) -> bool {
    match anchor_starts.iter().next() {
        None => true,
        Some(anchor) if anchor_starts.len() == 1 => value
            .values
            .iter()
            .all(|fact| fact.start.as_deref().is_none_or(|start| start == anchor)),
        Some(_) => false,
    }
}

fn period_duration_starts(
    gaap: &Map<String, Value>,
    filing: &FilingChoice,
    period_end: &str,
    currency: Option<&str>,
    as_of: &str,
) -> BTreeSet<String> {
    let mut starts = BTreeSet::new();
    let Some(currency) = currency else {
        return starts;
    };
    for spec in FIELD_SPECS
        .iter()
        .filter(|spec| spec.period == PeriodKind::Duration)
        .filter(|spec| !SUPPLEMENTAL_FIELDS.contains(&spec.name))
    {
        let units: &[&str] = if spec.unit == UnitKind::Shares {
            &["shares"]
        } else {
            &[currency]
        };
        for concept in spec.concepts {
            let Some(unit_map) = gaap
                .get(*concept)
                .and_then(|value| value.get("units"))
                .and_then(Value::as_object)
            else {
                continue;
            };
            for unit in units {
                let Some(rows) = unit_map.get(*unit).and_then(Value::as_array) else {
                    continue;
                };
                for row in rows {
                    if !row_matches_filing(row, filing, period_end, as_of)
                        || row.get("fp").and_then(Value::as_str) != Some("FY")
                    {
                        continue;
                    }
                    if let Some(start) = row.get("start").and_then(Value::as_str)
                        && valid_duration(start, period_end)
                    {
                        starts.insert(start.to_owned());
                    }
                }
            }
        }
    }
    starts
}

fn map_field(
    gaap: &Map<String, Value>,
    spec: &FieldSpec,
    filing: &FilingChoice,
    period_end: &str,
    currency: Option<&str>,
    as_of: &str,
) -> std::result::Result<FieldValue, FieldFailure> {
    let unit = match spec.unit {
        UnitKind::Currency => currency.ok_or(FieldFailure::Invalid(
            "reporting currency is absent or ambiguous",
        ))?,
        UnitKind::Shares => "shares",
    };
    let mut fact_values = Vec::new();
    let mut has_absent_tag = false;
    for concept in spec.concepts {
        match concept_value(gaap, concept, unit, spec.period, filing, period_end, as_of)? {
            Some(mut values) => {
                let found = !values.is_empty();
                fact_values.append(&mut values);
                if spec.combine == Combine::FirstPresent && found {
                    break;
                }
            }
            None => has_absent_tag = true,
        }
    }
    if spec.combine == Combine::SumComponents && has_absent_tag {
        return Err(FieldFailure::Missing);
    }
    if fact_values.is_empty() {
        if unsupported_alternative_present(gaap, spec.name, filing, period_end, as_of) {
            return Err(FieldFailure::Unsupported(unsupported_alternative_reason(
                spec.name,
            )));
        }
        return Err(FieldFailure::Missing);
    }
    if matches!(
        spec.combine,
        Combine::AgreeingAliases | Combine::FirstPresent
    ) {
        let first = fact_values.first().ok_or(FieldFailure::Missing)?.amount;
        if fact_values.iter().any(|fact| fact.amount != first) {
            return Err(FieldFailure::Ambiguous(
                "standardized concepts disagree for this accession and period",
                fact_values
                    .iter()
                    .map(|fact| fact.pointer.clone())
                    .collect(),
            ));
        }
        let starts: BTreeSet<&str> = fact_values
            .iter()
            .filter_map(|fact| fact.start.as_deref())
            .collect();
        if starts.len() > 1 {
            return Err(FieldFailure::Ambiguous(
                "standardized concepts use different annual period starts",
                fact_values
                    .iter()
                    .map(|fact| fact.pointer.clone())
                    .collect(),
            ));
        }
        let amount = if matches!(spec.name, "capitalExpenditure" | "acquisitionsNet") {
            first
                .checked_mul(Decimal::NEGATIVE_ONE)
                .ok_or(FieldFailure::Invalid(
                    "cash outflow sign conversion exceeds exact decimal range",
                ))?
        } else {
            first
        };
        return Ok(FieldValue {
            amount,
            unit: unit.into(),
            values: fact_values,
        });
    }
    let starts: BTreeSet<&str> = fact_values
        .iter()
        .filter_map(|fact| fact.start.as_deref())
        .collect();
    if starts.len() > 1 {
        return Err(FieldFailure::Ambiguous(
            "components do not share one annual period start",
            fact_values
                .iter()
                .map(|fact| fact.pointer.clone())
                .collect(),
        ));
    }
    let mut sum = Decimal::ZERO;
    let mut summed_tags = BTreeSet::new();
    for fact in &fact_values {
        if !summed_tags.insert(fact.tag.as_str()) {
            continue;
        }
        sum = sum.checked_add(fact.amount).ok_or(FieldFailure::Invalid(
            "component sum exceeds exact decimal range",
        ))?;
    }
    Ok(FieldValue {
        amount: sum,
        unit: unit.into(),
        values: fact_values,
    })
}

fn concept_value(
    gaap: &Map<String, Value>,
    concept: &str,
    unit: &str,
    period_kind: PeriodKind,
    filing: &FilingChoice,
    period_end: &str,
    as_of: &str,
) -> std::result::Result<Option<Vec<FactValue>>, FieldFailure> {
    let Some(unit_map) = gaap
        .get(concept)
        .and_then(|value| value.get("units"))
        .and_then(Value::as_object)
    else {
        return Ok(None);
    };
    let Some(rows) = unit_map.get(unit).and_then(Value::as_array) else {
        if unit_map.values().any(|rows| {
            rows.as_array().is_some_and(|rows| {
                rows.iter()
                    .any(|row| row_matches_filing(row, filing, period_end, as_of))
            })
        }) {
            return Err(FieldFailure::Invalid(
                "fact is present in a unit that does not match the period currency or shares",
            ));
        }
        return Ok(None);
    };
    let mut candidates = Vec::new();
    let mut invalid_value = false;
    let mut invalid_period = false;
    for (index, row) in rows.iter().enumerate() {
        if !row_matches_filing(row, filing, period_end, as_of)
            || row.get("fp").and_then(Value::as_str) != Some("FY")
        {
            continue;
        }
        let start = match period_kind {
            PeriodKind::Duration => match row.get("start").and_then(Value::as_str) {
                Some(start) if valid_duration(start, period_end) => Some(start.to_owned()),
                _ => {
                    invalid_period = true;
                    continue;
                }
            },
            PeriodKind::Instant => {
                if row.get("start").is_some_and(|start| !start.is_null()) {
                    invalid_period = true;
                    continue;
                }
                None
            }
        };
        let Some(raw_value) = row.get("val") else {
            invalid_value = true;
            continue;
        };
        let Some(amount) = decimal_value(raw_value) else {
            invalid_value = true;
            continue;
        };
        let accession = row
            .get("accn")
            .and_then(Value::as_str)
            .ok_or(FieldFailure::Invalid("matching fact has no accession"))?;
        let pointer = format!(
            "/facts/us-gaap/{}/units/{}/{}",
            escape_json_pointer(concept),
            escape_json_pointer(unit),
            index
        );
        candidates.push(FactValue {
            amount,
            tag: concept.into(),
            unit: unit.into(),
            pointer,
            accession: accession.into(),
            filed: filing.filing_date.clone(),
            start,
            end: period_end.into(),
        });
    }
    if candidates.is_empty() {
        if invalid_value {
            return Err(FieldFailure::Invalid(
                "matching fact value cannot be represented exactly as Decimal",
            ));
        }
        if invalid_period {
            return Err(FieldFailure::Invalid(
                "matching fact does not contain the required annual period type",
            ));
        }
        return Ok(None);
    }
    let first = candidates.first().ok_or(FieldFailure::Missing)?.amount;
    if candidates.iter().any(|candidate| candidate.amount != first) {
        return Err(FieldFailure::Ambiguous(
            "same accession has conflicting values for this concept and period",
            candidates
                .iter()
                .map(|candidate| candidate.pointer.clone())
                .collect(),
        ));
    }
    candidates.sort_by(|left, right| left.pointer.cmp(&right.pointer));
    candidates.dedup_by(|left, right| left.pointer == right.pointer);
    Ok(Some(candidates))
}

fn row_matches_filing(row: &Value, filing: &FilingChoice, period_end: &str, as_of: &str) -> bool {
    let Some(accession) = row.get("accn").and_then(Value::as_str) else {
        return false;
    };
    let Some(filed) = row.get("filed").and_then(Value::as_str) else {
        return false;
    };
    row.get("end").and_then(Value::as_str) == Some(period_end)
        && row.get("form").and_then(Value::as_str) == Some(filing.form.as_str())
        && row.get("fp").and_then(Value::as_str) == Some("FY")
        && filed == filing.filing_date
        && filed <= as_of
        && canonical_accession(accession).ok().as_deref()
            == canonical_accession(&filing.accession).ok().as_deref()
}

fn valid_duration(start: &str, end: &str) -> bool {
    let Ok(start_date) = parse_date(start) else {
        return false;
    };
    let Ok(end_date) = parse_date(end) else {
        return false;
    };
    let Some(days) = end_date
        .to_julian_day()
        .checked_sub(start_date.to_julian_day())
    else {
        return false;
    };
    (350..=380).contains(&days)
}

fn parse_date(value: &str) -> Result<time::Date> {
    let format = time::format_description::parse_borrowed::<2>("[year]-[month]-[day]")
        .map_err(|error| Error::Invalid(error.to_string()))?;
    time::Date::parse(value, &format)
        .map_err(|_| Error::Invalid(format!("invalid SEC fact date: {value}")))
}

fn canonical_accession(value: &str) -> Result<String> {
    let bytes = value.as_bytes();
    if bytes.len() == 18 && bytes.iter().all(u8::is_ascii_digit) {
        return Ok(value.to_owned());
    }
    if bytes.len() == 20
        && bytes.get(10) == Some(&b'-')
        && bytes.get(13) == Some(&b'-')
        && bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| index == 10 || index == 13 || byte.is_ascii_digit())
    {
        return Ok(value
            .chars()
            .filter(|character| *character != '-')
            .collect());
    }
    Err(Error::Invalid("invalid SEC accession number".into()))
}

fn is_annual_form(form: &str) -> bool {
    matches!(
        form,
        "10-K" | "10-K/A" | "20-F" | "20-F/A" | "40-F" | "40-F/A"
    )
}

fn valid_currency(unit: &str) -> bool {
    unit.len() == 3 && unit.bytes().all(|byte| byte.is_ascii_uppercase())
}

fn decimal_value(value: &Value) -> Option<Decimal> {
    match value {
        Value::Number(number) => Decimal::from_str_exact(&number.to_string()).ok(),
        Value::String(text) if text.len() <= 128 => Decimal::from_str_exact(text).ok(),
        _ => None,
    }
}

fn escape_json_pointer(value: &str) -> String {
    value.replace('~', "~0").replace('/', "~1")
}

fn unsupported_alternative_present(
    gaap: &Map<String, Value>,
    field: &str,
    filing: &FilingChoice,
    period_end: &str,
    as_of: &str,
) -> bool {
    let alternatives: &[&str] = match field {
        "revenue" => &[
            "RevenueFromContractWithCustomerExcludingAssessedTax",
            "RevenueFromContractWithCustomerIncludingAssessedTax",
            "SalesRevenueNet",
        ],
        "netIncome" => &["ProfitLoss"],
        "interestExpense" => &[
            "InterestAndDebtExpense",
            "InterestExpenseDebt",
            "InterestExpenseNonOperating",
            "InterestExpenseOperating",
        ],
        "totalStockholdersEquity" => {
            &["StockholdersEquityIncludingPortionAttributableToNoncontrollingInterest"]
        }
        "capitalLeaseObligations" => &[
            "FinanceLeaseLiabilityCurrent",
            "FinanceLeaseLiabilityNoncurrent",
            "FinanceLeaseLiabilityPaymentsDue",
        ],
        "intangibleAssets" => &["IntangibleAssetsNetIncludingGoodwill"],
        _ => &[],
    };
    alternatives.iter().any(|concept| {
        gaap.get(*concept)
            .and_then(|value| value.get("units"))
            .and_then(Value::as_object)
            .is_some_and(|units| {
                units.values().any(|rows| {
                    rows.as_array().is_some_and(|rows| {
                        rows.iter()
                            .any(|row| row_matches_filing(row, filing, period_end, as_of))
                    })
                })
            })
    })
}

fn unsupported_alternative_reason(field: &str) -> &'static str {
    match field {
        "revenue" => {
            "unsupported: contract revenue and net sales are not equivalent to total Revenues"
        }
        "netIncome" => {
            "unsupported: ProfitLoss includes noncontrolling interests and is not a substitute for NetIncomeLoss"
        }
        "interestExpense" => {
            "unsupported: only standalone InterestExpense maps to total interest expense; InterestExpenseOperating, InterestExpenseNonOperating, InterestExpenseDebt, and InterestAndDebtExpense have narrower or different scopes and are not substitutes"
        }
        "totalStockholdersEquity" => {
            "unsupported: equity including noncontrolling interests is not a substitute for StockholdersEquity"
        }
        "capitalLeaseObligations" => {
            "unsupported: current/noncurrent lease components or undiscounted payments due do not substitute for the reported total FinanceLeaseLiability"
        }
        "intangibleAssets" => {
            "unsupported: intangible assets including goodwill cannot substitute for intangibleAssets excluding goodwill"
        }
        _ => "unsupported taxonomy concept",
    }
}

fn sec_value(spec: &FieldSpec, value: FieldValue) -> SecFactValue {
    let mut concepts: Vec<String> = value.values.iter().map(|fact| fact.tag.clone()).collect();
    concepts.sort();
    concepts.dedup();
    let mut locations: Vec<String> = value
        .values
        .iter()
        .map(|fact| fact.pointer.clone())
        .collect();
    locations.sort();
    locations.dedup();
    let start_date = value.values.first().and_then(|fact| fact.start.clone());
    let mut transformations: Vec<String> = value
        .values
        .iter()
        .map(|fact| {
            format!(
                "source row accession={} filed={} form-specific end={} tag={} unit={} location={}",
                fact.accession, fact.filed, fact.end, fact.tag, fact.unit, fact.pointer
            )
        })
        .collect();
    if spec.combine == Combine::SumComponents {
        transformations.push(
            "sum listed concepts once each; same accession, currency, report date, and period"
                .into(),
        );
    }
    if spec.name == "netIncome" && concepts.iter().any(|concept| concept == "ProfitLoss") {
        transformations.push(
            "NetIncomeLoss not reported: derived as ProfitLoss minus NetIncomeLossAttributableToNoncontrollingInterest"
                .into(),
        );
    }
    if spec.combine == Combine::FirstPresent {
        transformations.push(
            "first listed concept with a value for this accession and period; later concepts are fallbacks only"
                .into(),
        );
    }
    if concepts.len() > 1 && spec.combine == Combine::AgreeingAliases {
        transformations.push(
            "equivalent concepts agreed exactly; retained all concept and row locations".into(),
        );
    }
    match spec.name {
        "capitalExpenditure" => transformations.push(
            "negated positive PP&E payment to store cash outflow as a negative amount".into(),
        ),
        "acquisitionsNet" => transformations
            .push("negated acquisition payment to store cash outflow as a negative amount".into()),
        _ => {}
    }
    SecFactValue {
        state: SecFactState::Value,
        amount: Some(value.amount),
        unit: value.unit,
        concepts,
        locations,
        start_date,
        reason: None,
        transformations,
    }
}

fn sec_missing_value(spec: &FieldSpec, failure: FieldFailure, reason: String) -> SecFactValue {
    let locations = match &failure {
        FieldFailure::Ambiguous(_, locations) => locations.clone(),
        _ => Vec::new(),
    };
    let state = if matches!(failure, FieldFailure::Ambiguous(..)) {
        SecFactState::Conflict
    } else {
        SecFactState::Missing
    };
    SecFactValue {
        state,
        amount: None,
        unit: match spec.unit {
            UnitKind::Currency => "UNKNOWN".into(),
            UnitKind::Shares => "shares".into(),
        },
        concepts: spec
            .concepts
            .iter()
            .map(|concept| (*concept).into())
            .collect(),
        locations,
        start_date: None,
        reason: Some(reason.clone()),
        transformations: vec![format!("mapping withheld: {reason}")],
    }
}

fn failure_description(_spec: &FieldSpec, failure: FieldFailure) -> (String, String) {
    match failure {
        FieldFailure::Missing => (
            "sec_companyfacts_fact_absent".into(),
            "no matching fact in the selected annual accession with the required period and unit"
                .into(),
        ),
        FieldFailure::Unsupported(reason) => {
            ("sec_companyfacts_mapping_unsupported".into(), reason.into())
        }
        FieldFailure::Ambiguous(reason, _) => {
            ("sec_companyfacts_fact_ambiguous".into(), reason.into())
        }
        FieldFailure::Invalid(reason) => ("sec_companyfacts_fact_invalid".into(), reason.into()),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use rust_decimal::Decimal;
    use serde_json::{Map, Value, json};

    use crate::model::{Dataset, FilingEvidence, PayloadRef, RawPayload, SecFactState, sha256};

    use super::{
        CompanyFactsAnnualMappings, FIELD_SPECS, canonical_accession, map_companyfacts_annual,
    };

    const CIK: &str = "0000000001";
    const PERIOD: &str = "2025-01-31";
    const START: &str = "2024-02-02";
    const FILED: &str = "2025-03-01";
    const ACCESSION: &str = "0000000001-25-000001";

    fn filing(form: &str, accession: &str, filed: &str, end: &str) -> FilingEvidence {
        FilingEvidence {
            form: form.into(),
            accession: accession.into(),
            filing_date: filed.into(),
            report_date: Some(end.into()),
            primary_document: "annual.htm".into(),
            items: None,
            amended_annual: form.ends_with("/A"),
            non_reliance: false,
        }
    }

    fn fact(
        value: Value,
        accession: &str,
        form: &str,
        filed: &str,
        end: &str,
        fy: i64,
        start: Option<&str>,
    ) -> Value {
        let mut row = Map::from_iter([
            ("accn".into(), Value::String(accession.into())),
            ("end".into(), Value::String(end.into())),
            ("filed".into(), Value::String(filed.into())),
            ("form".into(), Value::String(form.into())),
            ("fp".into(), Value::String("FY".into())),
            ("fy".into(), Value::Number(fy.into())),
            ("val".into(), value),
        ]);
        if let Some(start) = start {
            row.insert("start".into(), Value::String(start.into()));
        }
        Value::Object(row)
    }

    fn payload(rows: Vec<(&str, &str, Vec<Value>)>, raw_cik: Value) -> RawPayload {
        let mut concepts = Map::new();
        for (tag, unit, values) in rows {
            let mut units = Map::new();
            units.insert(unit.into(), Value::Array(values));
            let mut concept = Map::new();
            concept.insert("units".into(), Value::Object(units));
            concepts.insert(tag.into(), Value::Object(concept));
        }
        let bytes = serde_json::to_vec(&json!({
            "cik": raw_cik,
            "facts": {"us-gaap": Value::Object(concepts)}
        }))
        .unwrap_or_default();
        let length = u64::try_from(bytes.len()).unwrap_or_default();
        RawPayload {
            reference: PayloadRef {
                hash: sha256(&bytes),
                source: "sec".into(),
                dataset: Dataset::SecCompanyFacts,
                subject: Some(format!("cik:{CIK}")),
                retrieved_at: "2025-03-02T00:00:00Z".into(),
                bytes: length,
            },
            bytes,
        }
    }

    fn map(
        payload: &RawPayload,
        filings: &[FilingEvidence],
        as_of: &str,
    ) -> Option<CompanyFactsAnnualMappings> {
        match map_companyfacts_annual(payload, CIK, filings, as_of) {
            Ok(mapping) => Some(mapping),
            Err(error) => {
                assert!(false, "mapper error: {error}");
                None
            }
        }
    }

    fn value<'a>(
        mappings: &'a CompanyFactsAnnualMappings,
        period_end: &str,
        field: &str,
    ) -> Option<&'a crate::model::SecFactValue> {
        mappings
            .sec_annuals
            .iter()
            .find(|record| record.period_end == period_end)?
            .fields
            .get(field)
    }

    #[test]
    fn matrix_covers_all_statement_fields_with_explicit_unsupported_rows() {
        let names: BTreeSet<&str> = FIELD_SPECS.iter().map(|spec| spec.name).collect();
        // Twenty original statement fields plus the five Filter 4 cash fields.
        assert_eq!(FIELD_SPECS.len(), 25);
        assert_eq!(names.len(), 25);
        assert!(
            super::SUPPLEMENTAL_FIELDS
                .iter()
                .all(|name| names.contains(name))
        );
        assert!(
            FIELD_SPECS
                .iter()
                .all(|spec| { !spec.concepts.is_empty() || spec.unsupported.is_some() })
        );
    }

    #[test]
    fn operating_cash_flow_prefers_the_total_and_falls_back_to_continuing() {
        let duration = |amount| fact(amount, ACCESSION, "10-K", FILED, PERIOD, 2024, Some(START));
        let filings = [filing("10-K", ACCESSION, FILED, PERIOD)];
        let both = payload(
            vec![
                ("Revenues", "USD", vec![duration(json!(100))]),
                (
                    "NetCashProvidedByUsedInOperatingActivities",
                    "USD",
                    vec![duration(json!(40))],
                ),
                (
                    "NetCashProvidedByUsedInOperatingActivitiesContinuingOperations",
                    "USD",
                    vec![duration(json!(38))],
                ),
            ],
            json!(1),
        );
        let Some(mapped) = map(&both, &filings, "2025-03-02") else {
            return;
        };
        let ocf = value(&mapped, PERIOD, "operatingCashFlow").unwrap();
        assert_eq!(ocf.state, SecFactState::Value);
        assert_eq!(ocf.amount, Some(Decimal::from(40)));

        let fallback = payload(
            vec![
                ("Revenues", "USD", vec![duration(json!(100))]),
                (
                    "NetCashProvidedByUsedInOperatingActivitiesContinuingOperations",
                    "USD",
                    vec![duration(json!(38))],
                ),
            ],
            json!(1),
        );
        let Some(mapped) = map(&fallback, &filings, "2025-03-02") else {
            return;
        };
        let ocf = value(&mapped, PERIOD, "operatingCashFlow").unwrap();
        assert_eq!(ocf.amount, Some(Decimal::from(38)));
    }

    #[test]
    fn cash_field_with_a_different_period_start_is_ambiguous_not_mapped() {
        let duration = |amount| fact(amount, ACCESSION, "10-K", FILED, PERIOD, 2024, Some(START));
        let filings = [filing("10-K", ACCESSION, FILED, PERIOD)];
        let shifted = payload(
            vec![
                ("Revenues", "USD", vec![duration(json!(100))]),
                (
                    "PaymentsOfDividendsCommonStock",
                    "USD",
                    vec![fact(
                        json!(9),
                        ACCESSION,
                        "10-K",
                        FILED,
                        PERIOD,
                        2024,
                        Some("2024-03-15"),
                    )],
                ),
            ],
            json!(1),
        );
        let Some(mapped) = map(&shifted, &filings, "2025-03-02") else {
            return;
        };
        let dividends = value(&mapped, PERIOD, "dividendPayments").unwrap();
        assert_ne!(dividends.state, SecFactState::Value);
        // The anchor fields are unaffected by the supplemental field.
        let revenue = value(&mapped, PERIOD, "revenue").unwrap();
        assert_eq!(revenue.amount, Some(Decimal::from(100)));
    }

    #[test]
    fn finance_lease_liability_maps_only_the_direct_total_balance() {
        // Archived original-report controls: WMT FY2026-01-31 (accession
        // 0000104169-26-000055, payload 05aff527f9a1343daa31292b3747885b9dc4dade59223c65e2e142698f9fe93b),
        // AAPL FY2026-09-26 (0000320193-26-000026), and O FY2025-12-31
        // (0000726728-26-000011). FinanceLeaseLiability is defined as the
        // present value of the lessee's discounted obligation. The deprecated
        // CapitalLeaseObligations is the lease principal outstanding net of
        // payments. Both are instant balances, unlike undiscounted payments
        // due. Three FY2019 original filings have unequal native/legacy totals;
        // those must remain conflicts, not be resolved by precedence.
        let instant = |amount| fact(amount, ACCESSION, "10-K", FILED, PERIOD, 2024, None);
        let duration = |amount| fact(amount, ACCESSION, "10-K", FILED, PERIOD, 2024, Some(START));
        let filings = [filing("10-K", ACCESSION, FILED, PERIOD)];
        let native = payload(
            vec![
                ("Revenues", "USD", vec![duration(json!(100))]),
                ("FinanceLeaseLiability", "USD", vec![instant(json!(12.50))]),
            ],
            json!(1),
        );
        let Some(mapped) = map(&native, &filings, "2025-03-02") else {
            return;
        };
        let lease = value(&mapped, PERIOD, "capitalLeaseObligations").unwrap();
        assert_eq!(lease.state, SecFactState::Value);
        assert_eq!(lease.amount, Some(Decimal::new(125, 1)));
        assert_eq!(lease.unit, "USD");
        assert_eq!(lease.concepts, vec!["FinanceLeaseLiability"]);
        assert_eq!(lease.locations.len(), 1);
        assert!(mapped.gaps.iter().any(|gap| {
            gap.period_end == PERIOD
                && gap.field == "capitalLeaseObligations"
                && gap.code == "sec_companyfacts_lease_bridge_scope_unverified"
        }));

        // Real explicit-zero control: Ameriprise Financial FY2025 filing
        // accession 0000820027-26-000016 (Company Facts SHA
        // 7729bfe55baf46db0c1b48a4420ad29527210441ba214b99ee45d7dd9bb74060)
        // reports an unsegmented USD FinanceLeaseLiability fixed zero at the
        // balance-sheet date. This assertion exercises a present zero fact;
        // an absent tag must remain Missing.
        let observed_zero = payload(
            vec![
                ("Revenues", "USD", vec![duration(json!(100))]),
                ("FinanceLeaseLiability", "USD", vec![instant(json!(0))]),
            ],
            json!(1),
        );
        let Some(mapped) = map(&observed_zero, &filings, "2025-03-02") else {
            return;
        };
        let lease = value(&mapped, PERIOD, "capitalLeaseObligations").unwrap();
        assert_eq!(lease.state, SecFactState::Value);
        assert_eq!(lease.amount, Some(Decimal::ZERO));
        assert!(!mapped.gaps.iter().any(|gap| {
            gap.field == "capitalLeaseObligations"
                && gap.code == "sec_companyfacts_lease_bridge_scope_unverified"
        }));

        let legacy_total = payload(
            vec![
                ("Revenues", "USD", vec![duration(json!(100))]),
                ("CapitalLeaseObligations", "USD", vec![instant(json!(9))]),
            ],
            json!(1),
        );
        let Some(mapped) = map(&legacy_total, &filings, "2025-03-02") else {
            return;
        };
        let lease = value(&mapped, PERIOD, "capitalLeaseObligations").unwrap();
        assert_eq!(lease.state, SecFactState::Value);
        assert_eq!(lease.amount, Some(Decimal::from(9)));
        assert_eq!(lease.concepts, vec!["CapitalLeaseObligations"]);

        let agreeing_aliases = payload(
            vec![
                ("Revenues", "USD", vec![duration(json!(100))]),
                ("FinanceLeaseLiability", "USD", vec![instant(json!(12))]),
                ("CapitalLeaseObligations", "USD", vec![instant(json!(12))]),
            ],
            json!(1),
        );
        let Some(mapped) = map(&agreeing_aliases, &filings, "2025-03-02") else {
            return;
        };
        let lease = value(&mapped, PERIOD, "capitalLeaseObligations").unwrap();
        assert_eq!(lease.state, SecFactState::Value);
        assert_eq!(lease.amount, Some(Decimal::from(12)));
        assert_eq!(lease.concepts.len(), 2);
        assert_eq!(lease.locations.len(), 2);

        let conflicting_total = payload(
            vec![
                ("Revenues", "USD", vec![duration(json!(100))]),
                ("FinanceLeaseLiability", "USD", vec![instant(json!(12))]),
                ("CapitalLeaseObligations", "USD", vec![instant(json!(13))]),
            ],
            json!(1),
        );
        let Some(mapped) = map(&conflicting_total, &filings, "2025-03-02") else {
            return;
        };
        let lease = value(&mapped, PERIOD, "capitalLeaseObligations").unwrap();
        assert_eq!(lease.state, SecFactState::Conflict);
        assert_eq!(lease.amount, None);
        assert_eq!(lease.locations.len(), 2);

        let components_only = payload(
            vec![
                ("Revenues", "USD", vec![duration(json!(100))]),
                (
                    "FinanceLeaseLiabilityCurrent",
                    "USD",
                    vec![instant(json!(4))],
                ),
                (
                    "FinanceLeaseLiabilityNoncurrent",
                    "USD",
                    vec![instant(json!(8))],
                ),
                (
                    "FinanceLeaseLiabilityPaymentsDue",
                    "USD",
                    vec![instant(json!(16))],
                ),
            ],
            json!(1),
        );
        let Some(mapped) = map(&components_only, &filings, "2025-03-02") else {
            return;
        };
        let lease = value(&mapped, PERIOD, "capitalLeaseObligations").unwrap();
        assert_eq!(lease.state, SecFactState::Missing);
        assert_eq!(lease.amount, None);
        assert!(mapped.gaps.iter().any(|gap| {
            gap.field == "capitalLeaseObligations"
                && gap.code == "sec_companyfacts_mapping_unsupported"
                && gap.reason.contains("undiscounted payments due")
        }));
    }

    #[test]
    fn own_accession_anchors_period_and_fiscal_year_for_noncalendar_year_end() {
        let duration = |amount| {
            fact(
                json!(amount),
                ACCESSION,
                "10-K",
                FILED,
                PERIOD,
                2024,
                Some(START),
            )
        };
        let instant = |amount| fact(json!(amount), ACCESSION, "10-K", FILED, PERIOD, 2024, None);
        let payload_data = payload(
            vec![
                ("Revenues", "USD", vec![duration(100)]),
                ("OperatingIncomeLoss", "USD", vec![duration(20)]),
                ("NetIncomeLoss", "USD", vec![duration(-4)]),
                (
                    "WeightedAverageNumberOfDilutedSharesOutstanding",
                    "shares",
                    vec![duration(10_000_000_000i64)],
                ),
                ("InterestExpenseNonOperating", "USD", vec![duration(3)]),
                (
                    "CashAndCashEquivalentsAtCarryingValue",
                    "USD",
                    vec![instant(100)],
                ),
                ("ShortTermInvestments", "USD", vec![instant(12)]),
                ("LongTermDebtCurrent", "USD", vec![instant(2)]),
                ("LongTermDebtNoncurrent", "USD", vec![instant(3)]),
                ("ShortTermBorrowings", "USD", vec![instant(4)]),
                ("AssetsCurrent", "USD", vec![instant(100)]),
                ("Liabilities", "USD", vec![instant(30)]),
                ("StockholdersEquity", "USD", vec![instant(10)]),
                (
                    "PaymentsToAcquirePropertyPlantAndEquipment",
                    "USD",
                    vec![duration(7)],
                ),
                (
                    "PaymentsToAcquireBusinessesNetOfCashAcquired",
                    "USD",
                    vec![duration(2)],
                ),
            ],
            json!(CIK),
        );
        let filings = [filing("10-K", ACCESSION, FILED, PERIOD)];
        let Some(mapped) = map(&payload_data, &filings, "2025-03-02") else {
            return;
        };
        assert_eq!(mapped.sec_annuals.len(), 1);
        let annual = &mapped.sec_annuals[0];
        assert_eq!(annual.fiscal_year, Some(2024));
        assert_eq!(annual.period_end, PERIOD);
        assert_eq!(annual.accession, ACCESSION);
        assert_eq!(annual.currency, "USD");
        assert_eq!(
            value(&mapped, PERIOD, "netIncome").and_then(|v| v.amount),
            Some(Decimal::from(-4))
        );
        assert_eq!(
            value(&mapped, PERIOD, "totalDebt").and_then(|v| v.amount),
            Some(Decimal::from(9))
        );
        let debt = value(&mapped, PERIOD, "totalDebt").unwrap();
        assert!(
            debt.transformations
                .iter()
                .any(|note| note.contains("sum listed concepts once each"))
        );
        assert!(
            !debt
                .transformations
                .iter()
                .any(|note| note.contains("equivalent concepts agreed"))
        );
        assert_eq!(
            value(&mapped, PERIOD, "capitalExpenditure").and_then(|v| v.amount),
            Some(Decimal::from(-7))
        );
        assert_eq!(
            value(&mapped, PERIOD, "acquisitionsNet").and_then(|v| v.amount),
            Some(Decimal::from(-2))
        );
        assert_eq!(
            value(&mapped, PERIOD, "totalCurrentAssets").and_then(|v| v.amount),
            Some(Decimal::from(100))
        );
        assert_eq!(
            value(&mapped, PERIOD, "totalLiabilities").and_then(|v| v.amount),
            Some(Decimal::from(30))
        );
        assert_eq!(
            value(&mapped, PERIOD, "totalStockholdersEquity").and_then(|v| v.amount),
            Some(Decimal::from(10))
        );
        let debt = value(&mapped, PERIOD, "totalDebt");
        assert!(debt.is_some_and(|fact| fact.locations.len() == 3));
        let capex = value(&mapped, PERIOD, "capitalExpenditure");
        assert!(capex.is_some_and(|fact| {
            fact.transformations
                .iter()
                .any(|text| text.contains("negated positive PP&E payment"))
        }));
    }

    #[test]
    fn share_comparison_uses_adjacent_values_from_one_latest_accession() {
        let older_accession = "0000000001-25-000001";
        let latest_accession = "0000000001-26-000001";
        let older_end = "2024-12-31";
        let latest_end = "2025-12-31";
        let shares = payload(
            vec![(
                "WeightedAverageNumberOfDilutedSharesOutstanding",
                "shares",
                vec![
                    fact(
                        json!(1_000),
                        older_accession,
                        "10-K",
                        "2025-02-15",
                        older_end,
                        2025,
                        Some("2024-01-01"),
                    ),
                    fact(
                        json!(500),
                        latest_accession,
                        "10-K",
                        "2026-02-15",
                        older_end,
                        2026,
                        Some("2024-01-01"),
                    ),
                    fact(
                        json!(600),
                        latest_accession,
                        "10-K",
                        "2026-02-15",
                        latest_end,
                        2026,
                        Some("2025-01-01"),
                    ),
                ],
            )],
            json!(1),
        );
        let filings = [
            filing("10-K", older_accession, "2025-02-15", older_end),
            filing("10-K", latest_accession, "2026-02-15", latest_end),
        ];
        let mapped = map(&shares, &filings, "2026-12-02");
        let Some(mapped) = mapped else {
            return;
        };
        let Some(latest) = mapped.sec_annuals.last() else {
            assert!(false, "latest annual record missing");
            return;
        };
        assert_eq!(latest.accession, latest_accession);
        assert_eq!(latest.same_accession_share_periods.len(), 2);
        let prior = latest.same_accession_share_periods.first();
        assert_eq!(
            prior.map(|period| period.period_end.as_str()),
            Some(older_end)
        );
        assert_eq!(
            prior.and_then(|period| period.fact.amount),
            Some(Decimal::from(500))
        );
        assert_eq!(
            latest
                .same_accession_share_periods
                .get(1)
                .and_then(|period| period.fact.amount),
            Some(Decimal::from(600))
        );
        assert_eq!(
            prior
                .and_then(|period| period.fact.locations.first())
                .map(String::as_str),
            Some("/facts/us-gaap/WeightedAverageNumberOfDilutedSharesOutstanding/units/shares/1")
        );
    }

    #[test]
    fn missing_latest_accession_comparative_does_not_borrow_original_filing_value() {
        let older_accession = "0000000001-25-000001";
        let latest_accession = "0000000001-26-000001";
        let older_end = "2024-12-31";
        let latest_end = "2025-12-31";
        let shares = payload(
            vec![(
                "WeightedAverageNumberOfDilutedSharesOutstanding",
                "shares",
                vec![
                    fact(
                        json!(1_000),
                        older_accession,
                        "10-K",
                        "2025-02-15",
                        older_end,
                        2025,
                        Some("2024-01-01"),
                    ),
                    fact(
                        json!(600),
                        latest_accession,
                        "10-K",
                        "2026-02-15",
                        latest_end,
                        2026,
                        Some("2025-01-01"),
                    ),
                ],
            )],
            json!(1),
        );
        let filings = [
            filing("10-K", older_accession, "2025-02-15", older_end),
            filing("10-K", latest_accession, "2026-02-15", latest_end),
        ];
        let mapped = map(&shares, &filings, "2026-12-02");
        let Some(mapped) = mapped else {
            return;
        };
        let Some(latest) = mapped.sec_annuals.last() else {
            assert!(false, "latest annual record missing");
            return;
        };
        assert!(latest.same_accession_share_periods.is_empty());
        assert!(mapped.gaps.iter().any(|gap| {
            gap.code == "sec_companyfacts_same_accession_share_pair_unavailable"
                && gap.period_end == latest_end
        }));
    }

    #[test]
    fn share_comparison_rejects_overlapping_annual_periods() {
        let older_accession = "0000000001-25-000001";
        let latest_accession = "0000000001-26-000001";
        let older_end = "2024-12-31";
        let latest_end = "2025-12-31";
        let shares = payload(
            vec![(
                "WeightedAverageNumberOfDilutedSharesOutstanding",
                "shares",
                vec![
                    fact(
                        json!(1_000),
                        older_accession,
                        "10-K",
                        "2025-02-15",
                        older_end,
                        2025,
                        Some("2024-01-01"),
                    ),
                    fact(
                        json!(500),
                        latest_accession,
                        "10-K",
                        "2026-02-15",
                        older_end,
                        2026,
                        Some("2024-01-01"),
                    ),
                    fact(
                        json!(600),
                        latest_accession,
                        "10-K",
                        "2026-02-15",
                        latest_end,
                        2026,
                        Some("2024-12-20"),
                    ),
                ],
            )],
            json!(1),
        );
        let filings = [
            filing("10-K", older_accession, "2025-02-15", older_end),
            filing("10-K", latest_accession, "2026-02-15", latest_end),
        ];
        let mapped = map(&shares, &filings, "2026-12-02");
        let Some(mapped) = mapped else {
            return;
        };
        assert!(
            mapped
                .sec_annuals
                .last()
                .is_some_and(|record| record.same_accession_share_periods.is_empty())
        );
    }

    #[test]
    fn duplicate_component_rows_sum_once_and_conflicting_rows_are_withheld() {
        let instant = |amount| fact(json!(amount), ACCESSION, "10-K", FILED, PERIOD, 2024, None);
        let payload_data = payload(
            vec![
                ("LongTermDebtCurrent", "USD", vec![instant(2), instant(2)]),
                ("LongTermDebtNoncurrent", "USD", vec![instant(3)]),
                ("ShortTermBorrowings", "USD", vec![instant(4)]),
            ],
            json!(1),
        );
        let filings = [filing("10-K", ACCESSION, FILED, PERIOD)];
        let Some(mapped) = map(&payload_data, &filings, "2025-03-02") else {
            return;
        };
        assert_eq!(
            value(&mapped, PERIOD, "totalDebt").and_then(|v| v.amount),
            Some(Decimal::from(9))
        );

        let conflict_payload = payload(
            vec![
                ("LongTermDebtCurrent", "USD", vec![instant(2), instant(7)]),
                ("LongTermDebtNoncurrent", "USD", vec![instant(3)]),
                ("ShortTermBorrowings", "USD", vec![instant(4)]),
            ],
            json!(1),
        );
        let Some(conflicted) = map(&conflict_payload, &filings, "2025-03-02") else {
            return;
        };
        assert_eq!(
            value(&conflicted, PERIOD, "totalDebt").map(|v| &v.state),
            Some(&SecFactState::Conflict)
        );
        assert!(value(&conflicted, PERIOD, "totalDebt").is_some_and(|v| v.amount.is_none()));
        let conflict = value(&conflicted, PERIOD, "totalDebt").unwrap();
        assert_eq!(conflict.locations.len(), 2);
        assert!(conflict.locations.iter().all(|location| {
            location.starts_with("/facts/us-gaap/LongTermDebtCurrent/units/USD/")
        }));
    }

    #[test]
    fn comparative_share_restatement_is_not_joined_to_original_period() {
        let old_end = "2019-09-28";
        let old_accession = "0000000001-19-000119";
        let new_end = "2020-09-26";
        let new_accession = "0000000001-20-000096";
        let rows = vec![
            fact(
                json!(4_648_913_000i64),
                old_accession,
                "10-K",
                "2019-10-31",
                old_end,
                2019,
                Some("2018-09-30"),
            ),
            fact(
                json!(18_595_651_000i64),
                new_accession,
                "10-K",
                "2020-10-30",
                old_end,
                2019,
                Some("2018-09-30"),
            ),
            fact(
                json!(18_595_651_000i64),
                new_accession,
                "10-K",
                "2020-10-30",
                new_end,
                2020,
                Some("2019-09-29"),
            ),
        ];
        let payload = payload(
            vec![(
                "WeightedAverageNumberOfDilutedSharesOutstanding",
                "shares",
                rows,
            )],
            json!(1),
        );
        let filings = [
            filing("10-K", old_accession, "2019-10-31", old_end),
            filing("10-K", new_accession, "2020-10-30", new_end),
        ];
        let Some(mapped) = map(&payload, &filings, "2020-11-01") else {
            return;
        };
        assert_eq!(
            value(&mapped, old_end, "weightedAverageShsOutDil").and_then(|v| v.amount),
            Some(Decimal::from(4_648_913_000i64))
        );
        assert_eq!(
            value(&mapped, new_end, "weightedAverageShsOutDil").and_then(|v| v.amount),
            Some(Decimal::from(18_595_651_000i64))
        );
        assert_eq!(
            mapped
                .sec_annuals
                .iter()
                .find(|record| record.period_end == old_end)
                .map(|record| record.accession.as_str()),
            Some(old_accession)
        );
    }

    #[test]
    fn revenue_and_earnings_non_equivalent_tags_are_not_aliases() {
        let duration = |amount| {
            fact(
                json!(amount),
                ACCESSION,
                "10-K",
                FILED,
                PERIOD,
                2024,
                Some(START),
            )
        };
        let payload = payload(
            vec![
                (
                    "RevenueFromContractWithCustomerExcludingAssessedTax",
                    "USD",
                    vec![duration(10)],
                ),
                ("SalesRevenueNet", "USD", vec![duration(10)]),
                ("ProfitLoss", "USD", vec![duration(4)]),
            ],
            json!(1),
        );
        let filings = [filing("10-K", ACCESSION, FILED, PERIOD)];
        let Some(mapped) = map(&payload, &filings, "2025-03-02") else {
            return;
        };
        assert_eq!(
            value(&mapped, PERIOD, "revenue").map(|v| &v.state),
            Some(&SecFactState::Missing)
        );
        assert_eq!(
            value(&mapped, PERIOD, "netIncome").map(|v| &v.state),
            Some(&SecFactState::Missing)
        );
        assert!(mapped.gaps.iter().any(
            |gap| gap.field == "revenue" && gap.code == "sec_companyfacts_mapping_unsupported"
        ));
        assert!(
            mapped.gaps.iter().any(|gap| gap.field == "netIncome"
                && gap.code == "sec_companyfacts_mapping_unsupported")
        );
    }

    #[test]
    fn net_income_is_derived_only_from_profit_less_noncontrolling_interest() {
        // Caterpillar FY2025 (accession 0000018230-26-000008) reports no
        // NetIncomeLoss: ProfitLoss 8,882 − noncontrolling −2 = 8,884, equal to
        // its NetIncomeLossAvailableToCommonStockholdersBasic.
        let duration = |amount| {
            fact(
                json!(amount),
                ACCESSION,
                "10-K",
                FILED,
                PERIOD,
                2024,
                Some(START),
            )
        };
        let filings = [filing("10-K", ACCESSION, FILED, PERIOD)];
        let payload = payload(
            vec![
                ("Revenues", "USD", vec![duration(60_000)]),
                ("ProfitLoss", "USD", vec![duration(8_882)]),
                (
                    "NetIncomeLossAttributableToNoncontrollingInterest",
                    "USD",
                    vec![duration(-2)],
                ),
            ],
            json!(1),
        );
        let Some(mapped) = map(&payload, &filings, "2025-03-02") else {
            return;
        };
        let net = value(&mapped, PERIOD, "netIncome").unwrap();
        assert_eq!(net.state, SecFactState::Value);
        assert_eq!(net.amount, Some(Decimal::from(8_884)));
        assert!(net.concepts.contains(&"ProfitLoss".to_owned()));
        assert!(mapped.gaps.iter().any(
            |gap| gap.field == "netIncome" && gap.code == "sec_companyfacts_net_income_derived"
        ));
    }

    #[test]
    fn standalone_interest_expense_maps_without_borrowing_subtotal_fallbacks() {
        // Frozen original-accession controls report the native tag for BRK.B
        // (0001193125-26-083899), JPM FY2023 (0000019617-24-000225), and
        // Realty Income FY2023 (0000726728-24-000047). Payload hashes:
        // ecdd61c2ed055d8c38a9ba64cd3135a27f94580d3a35eba1aad6bd8352f7896c,
        // 6f5c79b318dabbe3211b94679e995b6398dbf712eca54943bc629d8c5cedcab7,
        // 7fc49d6a70776de918b12b7ddcf465c865bc4e82e1930e517d9b850e35b745f2.
        // SEC's archived definition is “Amount of the cost of borrowed funds
        // accounted for as interest expense.” FY2025 JPM (0001628280-26-008131)
        // and Realty Income (0000726728-26-000011) instead show the narrower
        // Operating tag; those periods remain unavailable without the total tag.
        let duration =
            |amount: Value| fact(amount, ACCESSION, "10-K", FILED, PERIOD, 2024, Some(START));
        let filings = [filing("10-K", ACCESSION, FILED, PERIOD)];
        let native = payload(
            vec![("InterestExpense", "USD", vec![duration(json!("12.50"))])],
            json!(1),
        );
        let Some(mapped) = map(&native, &filings, "2025-03-02") else {
            return;
        };
        let interest = value(&mapped, PERIOD, "interestExpense").unwrap();
        assert_eq!(interest.amount, Some(Decimal::new(125, 1)));
        assert_eq!(
            interest.concepts.first().map(String::as_str),
            Some("InterestExpense")
        );
        assert_eq!(interest.locations.len(), 1);

        let native_with_subtotal = payload(
            vec![
                ("InterestExpense", "USD", vec![duration(json!(12))]),
                ("InterestExpenseDebt", "USD", vec![duration(json!(9))]),
            ],
            json!(1),
        );
        let Some(mapped) = map(&native_with_subtotal, &filings, "2025-03-02") else {
            return;
        };
        let interest = value(&mapped, PERIOD, "interestExpense").unwrap();
        assert_eq!(interest.amount, Some(Decimal::from(12)));
        assert_eq!(
            interest.concepts.first().map(String::as_str),
            Some("InterestExpense")
        );

        for unsupported_tag in [
            "InterestExpenseDebt",
            "InterestExpenseOperating",
            "InterestExpenseNonOperating",
            "InterestAndDebtExpense",
        ] {
            let unsupported = payload(
                vec![(unsupported_tag, "USD", vec![duration(json!(9))])],
                json!(1),
            );
            let Some(mapped) = map(&unsupported, &filings, "2025-03-02") else {
                return;
            };
            assert_eq!(
                value(&mapped, PERIOD, "interestExpense").map(|fact| &fact.state),
                Some(&SecFactState::Missing),
                "{unsupported_tag} must not substitute for standalone InterestExpense"
            );
            assert!(mapped.gaps.iter().any(|gap| {
                gap.field == "interestExpense"
                    && gap.code == "sec_companyfacts_mapping_unsupported"
                    && gap.reason.contains("not substitutes")
            }));
        }
    }

    #[test]
    fn latest_amendment_without_a_field_fact_does_not_fall_back_to_original() {
        let original = "0000000001-25-000001";
        let amendment = "0000000001-25-000002";
        let revenue = fact(
            json!(100),
            original,
            "10-K",
            FILED,
            PERIOD,
            2024,
            Some(START),
        );
        let operating = fact(
            json!(20),
            amendment,
            "10-K/A",
            "2025-03-15",
            PERIOD,
            2024,
            Some(START),
        );
        let payload = payload(
            vec![
                ("Revenues", "USD", vec![revenue]),
                ("OperatingIncomeLoss", "USD", vec![operating]),
            ],
            json!(1),
        );
        let filings = [
            filing("10-K", original, FILED, PERIOD),
            filing("10-K/A", amendment, "2025-03-15", PERIOD),
        ];
        let Some(mapped) = map(&payload, &filings, "2025-03-20") else {
            return;
        };
        assert_eq!(mapped.sec_annuals[0].accession, amendment);
        assert_eq!(
            value(&mapped, PERIOD, "revenue").map(|v| &v.state),
            Some(&SecFactState::Missing)
        );
        assert!(mapped.gaps.iter().any(|gap| gap.field == "revenue"
            && gap.code == "sec_companyfacts_amendment_scope_unavailable"));
        assert_eq!(
            value(&mapped, PERIOD, "operatingIncome").and_then(|v| v.amount),
            Some(Decimal::from(20))
        );
    }

    #[test]
    fn latest_same_day_accession_conflict_is_not_arbitrarily_selected() {
        let second = "0000000001-25-000002";
        let payload = payload(Vec::new(), json!(1));
        let filings = [
            filing("10-K", ACCESSION, FILED, PERIOD),
            filing("10-K", second, FILED, PERIOD),
        ];
        let Some(mapped) = map(&payload, &filings, "2025-03-02") else {
            return;
        };
        assert!(mapped.sec_annuals.is_empty());
        assert_eq!(mapped.gaps.len(), FIELD_SPECS.len());
        assert!(
            mapped
                .gaps
                .iter()
                .all(|gap| gap.code == "sec_companyfacts_annual_filing_ambiguous")
        );
    }

    #[test]
    fn identity_and_accession_shapes_are_strict() {
        let payload = payload(Vec::new(), json!(1));
        let wrong_cik = map_companyfacts_annual(&payload, "0000000002", &[], "2025-03-02");
        assert!(wrong_cik.is_err());
        assert!(canonical_accession(ACCESSION).is_ok());
        assert!(canonical_accession("000000000125000001").is_ok());
        assert!(canonical_accession("0000000001--25-000001").is_err());
        assert!(canonical_accession("0000000001-25-00001x").is_err());
    }

    #[test]
    fn duplicate_row_order_does_not_change_value_or_conflict_state() {
        let mut first = fact(
            json!(10),
            ACCESSION,
            "10-K",
            FILED,
            PERIOD,
            2024,
            Some(START),
        );
        let mut duplicate = fact(
            json!(10),
            ACCESSION,
            "10-K",
            FILED,
            PERIOD,
            2024,
            Some(START),
        );
        if let (Some(a), Some(b)) = (first.as_object_mut(), duplicate.as_object_mut()) {
            a.insert("extra".into(), json!("first"));
            b.insert("extra".into(), json!("second"));
        }
        let payload_a = payload(
            vec![("Revenues", "USD", vec![first.clone(), duplicate.clone()])],
            json!(1),
        );
        let payload_b = payload(vec![("Revenues", "USD", vec![duplicate, first])], json!(1));
        let filings = [filing("10-K", ACCESSION, FILED, PERIOD)];
        let Some(a) = map(&payload_a, &filings, "2025-03-02") else {
            return;
        };
        let Some(b) = map(&payload_b, &filings, "2025-03-02") else {
            return;
        };
        assert_eq!(
            value(&a, PERIOD, "revenue").and_then(|v| v.amount),
            Some(Decimal::from(10))
        );
        assert_eq!(
            value(&b, PERIOD, "revenue").and_then(|v| v.amount),
            Some(Decimal::from(10))
        );

        let conflict = payload(
            vec![(
                "Revenues",
                "USD",
                vec![
                    fact(
                        json!(10),
                        ACCESSION,
                        "10-K",
                        FILED,
                        PERIOD,
                        2024,
                        Some(START),
                    ),
                    fact(
                        json!(11),
                        ACCESSION,
                        "10-K",
                        FILED,
                        PERIOD,
                        2024,
                        Some(START),
                    ),
                ],
            )],
            json!(1),
        );
        let Some(conflicted) = map(&conflict, &filings, "2025-03-02") else {
            return;
        };
        assert_eq!(
            value(&conflicted, PERIOD, "revenue").map(|v| &v.state),
            Some(&SecFactState::Conflict)
        );
    }

    #[test]
    fn all_source_rows_keep_period_and_exact_decimal_without_accounting_bridges() {
        let duration = |amount: serde_json::Value| {
            fact(amount, ACCESSION, "10-K", FILED, PERIOD, 2024, Some(START))
        };
        let instant = |amount| fact(json!(amount), ACCESSION, "10-K", FILED, PERIOD, 2024, None);
        let payload = payload(
            vec![
                ("Revenues", "USD", vec![duration(json!("123.4500"))]),
                ("OperatingIncomeLoss", "USD", vec![duration(json!(-2))]),
                (
                    "NetIncomeLoss",
                    "USD",
                    vec![duration(json!("999999999999999999999999999999999999"))],
                ),
                ("AssetsCurrent", "USD", vec![instant(100)]),
                ("Liabilities", "USD", vec![instant(20)]),
                ("StockholdersEquity", "USD", vec![instant(30)]),
            ],
            json!("0000000001"),
        );
        let filings = [filing("10-K", ACCESSION, FILED, PERIOD)];
        let Some(mapped) = map(&payload, &filings, "2025-03-02") else {
            return;
        };
        assert_eq!(
            value(&mapped, PERIOD, "revenue").and_then(|v| v.amount),
            Some(Decimal::new(1234500, 4))
        );
        assert_eq!(
            value(&mapped, PERIOD, "operatingIncome").and_then(|v| v.amount),
            Some(Decimal::from(-2))
        );
        assert_eq!(
            value(&mapped, PERIOD, "netIncome").map(|v| &v.state),
            Some(&SecFactState::Missing)
        );
        assert_eq!(
            value(&mapped, PERIOD, "totalCurrentAssets").and_then(|v| v.amount),
            Some(Decimal::from(100))
        );
        assert_eq!(
            value(&mapped, PERIOD, "totalLiabilities").and_then(|v| v.amount),
            Some(Decimal::from(20))
        );
        assert_eq!(
            value(&mapped, PERIOD, "totalStockholdersEquity").and_then(|v| v.amount),
            Some(Decimal::from(30))
        );
    }
}
