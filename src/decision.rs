//! Pure deterministic application of numeric and verified research results.
use std::collections::{BTreeMap, BTreeSet};

use rust_decimal::{Decimal, RoundingStrategy};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    error::{Error, Result},
    model::{Snapshot, SnapshotMode},
    numeric::{CertaintyTier, Metrics, NumericValue, value_lens_for_tier},
    policy::Policy,
    research::{Answer, Verdict},
};

pub const MAX_REPORT_LINES: usize = 60;
pub const MAX_EXPLAIN_LINES: usize = 80;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    DataIncomplete,
    NeedsResearch,
    Rejected,
    Watchlist,
    DeepReview,
    ReadyForDecision,
    Excluded,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct VerifiedFilter {
    pub filter: u8,
    pub verdict: Verdict,
    pub verified_fail: bool,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ResearchRecord {
    pub filing_hash: String,
    pub light_complete: bool,
    pub light_fresh: bool,
    pub light_pass: bool,
    pub certainty_tier: Option<String>,
    pub filters: Vec<VerifiedFilter>,
    pub answers: Vec<Answer>,
    pub deep_complete: bool,
    pub deep_fresh: bool,
    pub owner_filters: Vec<VerifiedFilter>,
    pub run_level_complete: bool,
    pub run_note_present: bool,
    pub answer_fingerprint: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Reconciliation {
    pub passed: bool,
    pub reasons: Vec<String>,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct DecisionInput {
    pub metrics: Metrics,
    pub research: Option<ResearchRecord>,
    pub reconciliation: Option<Reconciliation>,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct PriceChoice {
    pub lens: String,
    pub value: Decimal,
    pub trigger: Decimal,
    pub research_price: Decimal,
    pub shocked_value_per_share: NumericValue,
    pub remaining_cushion: NumericValue,
    pub eligible: bool,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct CompanyResult {
    pub ticker: String,
    pub issuer_id: String,
    pub status: Status,
    pub reasons: Vec<String>,
    pub price: NumericValue,
    pub trigger: NumericValue,
    pub research_price: NumericValue,
    pub provisional_trigger: bool,
    pub distance_to_trigger: NumericValue,
    pub chosen_lens: Option<String>,
    pub choices: Vec<PriceChoice>,
    pub requires_reconciliation: bool,
    pub metrics: Metrics,
    pub evidence: Option<ResearchRecord>,
    pub reconciliation: Option<Reconciliation>,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Coverage {
    pub universe: usize,
    pub complete_data: usize,
    pub light_card: usize,
    pub complete_deep: usize,
    pub queue: usize,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct AuditItem {
    pub ticker: String,
    pub original_failures: Vec<u8>,
    pub disagreement: bool,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct NearMiss {
    pub ticker: String,
    pub reasons: Vec<String>,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct RunResult {
    pub snapshot_id: String,
    pub as_of: String,
    pub policy_hash: String,
    pub mode: SnapshotMode,
    pub run_note: Option<String>,
    pub investment_grade_yield: NumericValue,
    pub median_earnings_yield: NumericValue,
    pub members_at_or_below_trigger: usize,
    pub companies: Vec<CompanyResult>,
    pub coverage: Coverage,
    pub audit: Vec<AuditItem>,
    pub near_misses: Vec<NearMiss>,
    pub status_counts: BTreeMap<String, usize>,
}

pub fn build_run(
    snapshot_id: &str,
    snapshot: &Snapshot,
    policy: &Policy,
    metrics: &[Metrics],
    research: &BTreeMap<String, ResearchRecord>,
    reconciliations: &BTreeMap<String, Reconciliation>,
    run_note: Option<String>,
) -> Result<RunResult> {
    build_run_with_semantics(
        snapshot_id,
        snapshot,
        policy,
        metrics,
        research,
        reconciliations,
        RunSemantics {
            run_note,
            legacy: false,
            price_currency_guard: true,
            current_output_rules: true,
        },
    )
}

pub fn build_run_legacy(
    snapshot_id: &str,
    snapshot: &Snapshot,
    policy: &Policy,
    metrics: &[Metrics],
    research: &BTreeMap<String, ResearchRecord>,
    reconciliations: &BTreeMap<String, Reconciliation>,
    run_note: Option<String>,
) -> Result<RunResult> {
    build_run_with_semantics(
        snapshot_id,
        snapshot,
        policy,
        metrics,
        research,
        reconciliations,
        RunSemantics {
            run_note,
            legacy: true,
            price_currency_guard: false,
            current_output_rules: false,
        },
    )
}

pub fn build_run_previous(
    snapshot_id: &str,
    snapshot: &Snapshot,
    policy: &Policy,
    metrics: &[Metrics],
    research: &BTreeMap<String, ResearchRecord>,
    reconciliations: &BTreeMap<String, Reconciliation>,
    run_note: Option<String>,
) -> Result<RunResult> {
    build_run_with_semantics(
        snapshot_id,
        snapshot,
        policy,
        metrics,
        research,
        reconciliations,
        RunSemantics {
            run_note,
            legacy: false,
            price_currency_guard: false,
            current_output_rules: false,
        },
    )
}

/// Replays the 0.2.2 decision behavior with its price-currency guard, before
/// the 0.2.3 output-rule corrections to blockers, coverage, near misses, and
/// median earnings yield. Audit selection is unaffected by those corrections.
pub fn build_run_0_2_2(
    snapshot_id: &str,
    snapshot: &Snapshot,
    policy: &Policy,
    metrics: &[Metrics],
    research: &BTreeMap<String, ResearchRecord>,
    reconciliations: &BTreeMap<String, Reconciliation>,
    run_note: Option<String>,
) -> Result<RunResult> {
    build_run_with_semantics(
        snapshot_id,
        snapshot,
        policy,
        metrics,
        research,
        reconciliations,
        RunSemantics {
            run_note,
            legacy: false,
            price_currency_guard: true,
            current_output_rules: false,
        },
    )
}

struct RunSemantics {
    run_note: Option<String>,
    legacy: bool,
    price_currency_guard: bool,
    current_output_rules: bool,
}

struct PriceContext {
    amount: Option<Decimal>,
    missing_reason: String,
}

struct DecisionRules {
    legacy: bool,
    current_output: bool,
}

fn build_run_with_semantics(
    snapshot_id: &str,
    snapshot: &Snapshot,
    policy: &Policy,
    metrics: &[Metrics],
    research: &BTreeMap<String, ResearchRecord>,
    reconciliations: &BTreeMap<String, Reconciliation>,
    RunSemantics {
        run_note,
        legacy,
        price_currency_guard,
        current_output_rules,
    }: RunSemantics,
) -> Result<RunResult> {
    if metrics.len() > crate::model::MAX_SECURITIES || snapshot.securities.len() != metrics.len() {
        return Err(Error::Limit(
            "decision input count or metrics coverage".into(),
        ));
    }
    if policy.research.audit_sample_size > 100 {
        return Err(Error::Limit("audit sample size exceeds 100".into()));
    }
    let metric_map: BTreeMap<&str, &Metrics> =
        metrics.iter().map(|m| (m.ticker.as_str(), m)).collect();
    let mut companies = Vec::new();
    companies
        .try_reserve(metrics.len())
        .map_err(|_| Error::Limit("decision result allocation".into()))?;
    for security in &snapshot.securities {
        let m = metric_map
            .get(security.ticker.as_str())
            .ok_or_else(|| Error::Integrity(format!("missing metrics for {}", security.ticker)))?;
        let evidence = research.get(&security.ticker);
        let reconciliation = reconciliations.get(&security.ticker);
        let issuer = snapshot
            .issuers
            .iter()
            .find(|issuer| issuer.id == security.issuer_id)
            .ok_or_else(|| Error::Integrity(format!("issuer absent for {}", security.ticker)))?;
        let sec_basis =
            snapshot.financial_basis == Some(crate::model::FinancialBasis::SecCompanyFacts);
        let supported_currency = if sec_basis {
            issuer
                .sec_annuals
                .iter()
                .max_by(|left, right| left.period_end.cmp(&right.period_end))
                .is_some_and(|annual| annual.fiscal_year.is_some() && annual.currency == "USD")
        } else {
            issuer.has_supported_usd_annual_currency()
        };
        let price = if !price_currency_guard {
            security.price.amount()
        } else if supported_currency
            && (!sec_basis
                || security
                    .split_history_coverage
                    .as_ref()
                    .is_some_and(|coverage| coverage.complete))
        {
            security.usd_price_per_share()
        } else {
            None
        };
        let price_missing_reason = if price.is_some() {
            String::new()
        } else if sec_basis {
            sec_basis_price_gap(security, supported_currency)
        } else {
            issuer
                .price_comparison_gap(security)
                .unwrap_or("current price unavailable")
                .into()
        };
        companies.push(decide(
            m,
            PriceContext {
                amount: price,
                missing_reason: price_missing_reason,
            },
            evidence,
            reconciliation,
            policy,
            run_note.as_deref(),
            DecisionRules {
                legacy,
                current_output: current_output_rules,
            },
        )?);
    }
    companies.sort_by(|a, b| a.ticker.cmp(&b.ticker).then(a.issuer_id.cmp(&b.issuer_id)));
    let coverage = coverage(&companies, current_output_rules);
    let audit = seeded_audit(
        snapshot_id,
        &companies,
        policy.research.audit_sample_size,
        legacy,
    );
    let near_misses = near_misses(&companies, policy, current_output_rules, legacy);
    let mut status_counts = BTreeMap::new();
    for c in &companies {
        let key = status_name(&c.status).to_string();
        let count = status_counts.entry(key).or_insert(0usize);
        *count = count.saturating_add(1);
    }
    let investment_grade_yield = latest_ig_yield(snapshot);
    let median_earnings_yield =
        median_earnings_yield(metrics, &investment_grade_yield, current_output_rules);
    let members_at_or_below_trigger = companies
        .iter()
        .filter(|company| company.choices.iter().any(|choice| choice.eligible))
        .count();
    Ok(RunResult {
        snapshot_id: snapshot_id.into(),
        as_of: snapshot.as_of.clone(),
        policy_hash: snapshot.policy_hash.clone(),
        mode: snapshot.mode.clone(),
        run_note,
        investment_grade_yield,
        median_earnings_yield,
        members_at_or_below_trigger,
        companies,
        coverage,
        audit,
        near_misses,
        status_counts,
    })
}

fn sec_basis_price_gap(security: &crate::model::Security, supported_currency: bool) -> String {
    if security.price.amount().is_some() {
        if !security
            .split_history_coverage
            .as_ref()
            .is_some_and(|coverage| coverage.complete)
        {
            return "share basis unavailable because split-history coverage is unknown or incomplete".into();
        }
        if !supported_currency {
            return "price comparison unavailable because the latest mapped SEC valuation currency is unavailable or not USD"
                .into();
        }
        if security.price_unit() != Some("USD_per_share") {
            return "quote currency is unknown or mismatched; USD per share is required for valuation"
                .into();
        }
        if security
            .price
            .amount()
            .is_some_and(|amount| amount <= Decimal::ZERO)
        {
            return "nonpositive current price cannot be used for valuation".into();
        }
    }
    match &security.price {
        crate::model::Observation::Missing { reason }
        | crate::model::Observation::NotApplicable { reason } => reason.clone(),
        crate::model::Observation::Value { .. } => "current price unavailable".into(),
    }
}

fn decide(
    m: &Metrics,
    PriceContext {
        amount: price,
        missing_reason: price_missing_reason,
    }: PriceContext,
    e: Option<&ResearchRecord>,
    r: Option<&Reconciliation>,
    p: &Policy,
    note: Option<&str>,
    DecisionRules {
        legacy,
        current_output,
    }: DecisionRules,
) -> Result<CompanyResult> {
    let mut reasons = Vec::new();
    if !m.complete {
        reasons.extend(m.gaps.iter().cloned());
    }
    if price.is_none() && !reasons.contains(&price_missing_reason) {
        reasons.push(price_missing_reason.clone());
    }
    if r.is_some_and(|x| !x.passed) {
        reasons.extend(r.map(|x| x.reasons.clone()).unwrap_or_default());
    }
    let tier_name = e
        .filter(|record| record.light_complete && record.light_fresh && record.light_pass)
        .and_then(|record| record.certainty_tier.as_deref());
    let tier = match tier_name {
        Some("A") => Some(CertaintyTier::A),
        Some("B") => Some(CertaintyTier::B),
        Some("C") => Some(CertaintyTier::C),
        _ => None,
    };
    let mut choices = Vec::new();
    if m.simple_sector_value {
        add_choice(&mut choices, "sector", &m.sector_value, price, tier, p)?;
    } else {
        add_choice(
            &mut choices,
            "no_growth",
            &m.no_growth.value_per_share,
            price,
            tier,
            p,
        )?;
        add_choice(
            &mut choices,
            "growth",
            &m.growth.value_per_share,
            price,
            tier,
            p,
        )?;
    }
    for c in &mut choices {
        c.eligible = price.is_some_and(|v| v <= c.trigger);
    }
    let filter6_failed = e.is_some_and(|record| {
        record.deep_fresh
            && record
                .filters
                .iter()
                .any(|f| f.filter == 6 && f.verdict == Verdict::Fail)
    });
    let qualifying = choices
        .iter()
        .find(|c| c.eligible && (c.lens != "growth" || filter_pass(e, 6, p)));
    let price_eligible = choices
        .iter()
        .find(|choice| choice.eligible && (choice.lens != "growth" || !filter6_failed));
    let in_band = choices
        .iter()
        .filter(|c| {
            (c.lens != "growth" || !filter6_failed) && price.is_some_and(|v| v <= c.research_price)
        })
        .min_by(|a, b| distance(price, a.trigger).cmp(&distance(price, b.trigger)));
    let selected = qualifying
        .or(price_eligible)
        .or(in_band)
        .or_else(|| {
            choices
                .iter()
                .filter(|c| c.lens != "growth" || !filter6_failed)
                .min_by(|a, b| distance(price, a.trigger).cmp(&distance(price, b.trigger)))
        })
        .or_else(|| {
            choices
                .iter()
                .min_by(|a, b| distance(price, a.trigger).cmp(&distance(price, b.trigger)))
        });
    let requires_reconciliation = selected
        .is_some_and(|c| price.is_some_and(|v| v <= c.research_price))
        && e.is_some_and(|x| x.light_complete && x.light_fresh && x.light_pass);
    let recon_pending = requires_reconciliation && r.is_none();
    if recon_pending {
        reasons.push("stage 4 reconciliation is pending".into());
    }
    let (trigger, research_price, chosen_lens) = selected
        .map(|c| {
            (
                NumericValue::Amount(c.trigger),
                NumericValue::Amount(c.research_price),
                Some(c.lens.clone()),
            )
        })
        .unwrap_or((
            NumericValue::Missing("no positive value lens".into()),
            NumericValue::Missing("no research price".into()),
            None,
        ));
    let distance_to_trigger = signed_distance(price, numeric_amount(&trigger));
    let provisional_trigger = tier.is_none();
    let mut rejected = Vec::new();
    if let Some(rec) = e {
        for f in &rec.filters {
            let fresh = filter_is_fresh(rec, f.filter, legacy);
            if fresh && f.verified_fail && (1..=3).contains(&f.filter) {
                rejected.push(f.filter);
            }
        }
    }
    rejected.sort();
    rejected.dedup();
    let missing_cycle_note = note.is_none_or(|value| value.trim().is_empty())
        || e.is_some_and(|record| !record.run_note_present);
    let incomplete_run_level = !legacy && e.is_some_and(|record| !record.run_level_complete);
    let owner_decision_incomplete = e.is_some_and(|record| {
        record
            .owner_filters
            .iter()
            .any(|filter| filter.verdict != Verdict::Pass)
    });
    if current_output {
        if !rejected.is_empty() {
            reasons.push(hard_stop_reason(&rejected));
        }
        if missing_cycle_note {
            reasons.push("run-level cycle note or owner decision missing".into());
        }
        if incomplete_run_level {
            reasons.push("run-level framework answers incomplete".into());
        }
        if owner_decision_incomplete {
            reasons.push("owner decision is incomplete or unfavorable".into());
        }
    }
    let excluded = p
        .circle_of_competence
        .iter()
        .find(|x| x.issuer_id == m.issuer_id);
    let status = if excluded.is_some() {
        reasons.push(format!(
            "circle-of-competence exclusion: {}",
            excluded.map_or("", |x| x.reason.as_str())
        ));
        Status::Excluded
    } else if !m.complete || price.is_none() {
        Status::DataIncomplete
    } else if !rejected.is_empty() {
        reasons.push(hard_stop_reason(&rejected));
        Status::Rejected
    } else if r.is_some_and(|x| !x.passed) || recon_pending {
        Status::DataIncomplete
    } else if e.is_none_or(|x| !x.light_complete || !x.light_fresh || !x.light_pass) {
        reasons.push("current-filing light card missing, stale, or incomplete".into());
        Status::NeedsResearch
    } else if !selected.is_some_and(|c| price.is_some_and(|v| v <= c.research_price)) {
        reasons.push(if current_output {
            format!(
                "price is outside the {} research band",
                percentage_label(p.margin.research_band)
            )
        } else {
            "price is outside the 125% research band".into()
        });
        Status::Watchlist
    } else if e.is_none_or(|x| !x.deep_complete || !x.deep_fresh) {
        reasons.push("deep questionnaire missing or stale".into());
        Status::DeepReview
    } else if ![1, 2, 3, 5].iter().all(|f| filter_pass(e, *f, p))
        || (selected.is_some_and(|c| c.lens == "growth") && !filter_pass(e, 6, p))
        || owner_decision_incomplete
    {
        reasons.push("required filters or owner decisions have not all passed".into());
        Status::DeepReview
    } else if missing_cycle_note {
        reasons.push("run-level cycle note or owner decision missing".into());
        Status::DeepReview
    } else if incomplete_run_level {
        reasons.push("run-level framework answers incomplete".into());
        Status::DeepReview
    } else if !selected.is_some_and(|c| c.eligible) {
        reasons.push("price is above every active trigger".into());
        Status::Watchlist
    } else {
        Status::ReadyForDecision
    };
    if e.is_none_or(|record| !record.light_complete || !record.light_fresh || !record.light_pass) {
        reasons.push("light card is missing, stale, or not passing".into());
    }
    let in_research_band = selected
        .is_some_and(|choice| price.is_some_and(|current| current <= choice.research_price));
    if in_research_band && e.is_none_or(|record| !record.deep_complete || !record.deep_fresh) {
        reasons.push("deep questionnaire is missing or stale".into());
    }
    if in_research_band && e.is_some_and(|record| record.deep_complete && record.deep_fresh) {
        for filter in [1_u8, 2, 3, 5] {
            if !filter_pass(e, filter, p) {
                reasons.push(format!("filter {filter} has no current passing verdict"));
            }
        }
        if selected.is_some_and(|choice| choice.lens == "growth") && !filter_pass(e, 6, p) {
            reasons.push("growth lens requires a current passing filter 6".into());
        }
        if owner_decision_incomplete {
            reasons.push("owner decision is incomplete or unfavorable".into());
        }
    }
    reasons.sort();
    reasons.dedup();
    if reasons.is_empty() {
        reasons.push(
            match &status {
                Status::ReadyForDecision => "clears automated rules; owner decision remains",
                Status::Watchlist => "no confirmed failure; awaiting trigger",
                _ => "status requires attention",
            }
            .into(),
        );
    }
    Ok(CompanyResult {
        ticker: m.ticker.clone(),
        issuer_id: m.issuer_id.clone(),
        status,
        reasons,
        price: price.map_or(
            NumericValue::Missing(price_missing_reason),
            NumericValue::Amount,
        ),
        trigger,
        research_price,
        provisional_trigger,
        distance_to_trigger,
        chosen_lens,
        choices,
        requires_reconciliation,
        metrics: m.clone(),
        evidence: e.cloned(),
        reconciliation: r.cloned(),
    })
}

fn add_choice(
    out: &mut Vec<PriceChoice>,
    name: &str,
    value: &NumericValue,
    price: Option<Decimal>,
    tier: Option<CertaintyTier>,
    p: &Policy,
) -> Result<()> {
    if let NumericValue::Amount(v) = value
        && *v > Decimal::ZERO
    {
        let lens = value_lens_for_tier(*v, price, tier, p)?;
        let (Some(trigger), Some(research_price)) = (
            numeric_amount(&lens.trigger_price),
            numeric_amount(&lens.research_price),
        ) else {
            return Err(Error::Integrity(
                "positive value produced no trigger".into(),
            ));
        };
        out.push(PriceChoice {
            lens: name.into(),
            value: *v,
            trigger,
            research_price,
            shocked_value_per_share: lens.shocked_value_per_share,
            remaining_cushion: lens.remaining_cushion,
            eligible: false,
        });
    }
    Ok(())
}

fn hard_stop_reason(filters: &[u8]) -> String {
    format!(
        "verified hard-stop failure: filters {}",
        filters
            .iter()
            .map(u8::to_string)
            .collect::<Vec<_>>()
            .join(",")
    )
}

fn percentage_label(fraction: Decimal) -> String {
    fraction.checked_mul(Decimal::ONE_HUNDRED).map_or_else(
        || "invalid policy percentage".into(),
        |value| format!("{}%", display_decimal(value)),
    )
}
fn distance(price: Option<Decimal>, trigger: Decimal) -> Decimal {
    price
        .filter(|_| trigger > Decimal::ZERO)
        .and_then(|v| v.checked_sub(trigger))
        .and_then(|difference| difference.checked_div(trigger))
        .unwrap_or(Decimal::MAX)
        .abs()
}
fn signed_distance(price: Option<Decimal>, trigger: Option<Decimal>) -> NumericValue {
    match (price, trigger.filter(|value| *value > Decimal::ZERO)) {
        (Some(current), Some(target)) => current
            .checked_sub(target)
            .and_then(|difference| difference.checked_div(target))
            .map_or_else(
                || NumericValue::Missing("distance calculation overflow".into()),
                NumericValue::Amount,
            ),
        _ => NumericValue::Missing("distance to trigger unavailable".into()),
    }
}
fn distance_sort(value: &NumericValue) -> Decimal {
    numeric_amount(value)
        .map(|amount| amount.abs())
        .unwrap_or(Decimal::MAX)
}
fn distance_display(value: &NumericValue) -> String {
    match numeric_amount(value).and_then(|ratio| ratio.checked_mul(Decimal::from(100))) {
        Some(percent) => format!("{}%", display_decimal(percent)),
        None => display(value),
    }
}
fn display_decimal(value: Decimal) -> Decimal {
    value.round_dp_with_strategy(2, RoundingStrategy::MidpointNearestEven)
}
fn filter_pass(e: Option<&ResearchRecord>, filter: u8, _p: &Policy) -> bool {
    e.is_some_and(|r| {
        let fresh = if filter <= 2 {
            r.light_fresh
        } else {
            r.deep_fresh
        };
        fresh
            && r.filters
                .iter()
                .any(|f| f.filter == filter && f.verdict == Verdict::Pass && !f.verified_fail)
    })
}
fn coverage(c: &[CompanyResult], current_output: bool) -> Coverage {
    Coverage {
        universe: c.len(),
        complete_data: c
            .iter()
            .filter(|x| {
                x.metrics.complete
                    && !matches!(&x.status, Status::DataIncomplete)
                    && x.reconciliation.as_ref().is_none_or(|r| r.passed)
            })
            .count(),
        light_card: c
            .iter()
            .filter(|x| {
                x.evidence
                    .as_ref()
                    .is_some_and(|r| r.light_complete && r.light_fresh)
            })
            .count(),
        complete_deep: c
            .iter()
            .filter(|x| {
                x.evidence.as_ref().is_some_and(|record| {
                    deep_coverage_complete(
                        record,
                        x.chosen_lens.as_deref() == Some("growth"),
                        current_output,
                    )
                })
            })
            .count(),
        queue: c
            .iter()
            .filter(|x| {
                matches!(&x.status, Status::NeedsResearch | Status::DeepReview)
                    || (x.status == Status::DataIncomplete
                        && x.evidence.as_ref().is_none_or(|record| {
                            !record.light_complete || !record.light_fresh || !record.light_pass
                        }))
            })
            .count(),
    }
}

fn deep_coverage_complete(
    record: &ResearchRecord,
    growth_selected: bool,
    current_output: bool,
) -> bool {
    record.deep_complete
        && record.deep_fresh
        && (!current_output
            || !growth_selected
            || record.filters.iter().any(|filter| filter.filter == 6))
}

fn latest_ig_yield(snapshot: &Snapshot) -> NumericValue {
    snapshot
        .macro_series
        .iter()
        .find(|series| series.series_id == "BAMLC0A0CMEY")
        .and_then(|series| series.observations.last())
        .and_then(|row| row.value.amount())
        .and_then(|percent| percent.checked_div(Decimal::from(100)))
        .map_or_else(
            || NumericValue::Missing("investment-grade yield unavailable".into()),
            NumericValue::Amount,
        )
}

fn median_earnings_yield(
    metrics: &[Metrics],
    ig_yield: &NumericValue,
    current_output: bool,
) -> NumericValue {
    if current_output {
        let yields = metrics
            .iter()
            .filter_map(|row| row.anchors.earnings_yield.as_ref().and_then(numeric_amount));
        return median_decimal_amounts(yields);
    }
    let Some(ig) = numeric_amount(ig_yield) else {
        return NumericValue::Missing("investment-grade yield unavailable".into());
    };
    let yields: Vec<Decimal> = metrics
        .iter()
        .filter_map(|row| numeric_amount(&row.anchors.earnings_yield_spread))
        .filter_map(|spread| spread.checked_add(ig))
        .collect();
    median_decimal_amounts(yields.into_iter())
}

fn median_decimal_amounts(values: impl Iterator<Item = Decimal>) -> NumericValue {
    let mut yields: Vec<Decimal> = values.collect();
    if yields.is_empty() {
        return NumericValue::Missing("no eligible earnings-yield anchors".into());
    }
    yields.sort();
    let middle = yields.len() / 2;
    let median = if yields.len().is_multiple_of(2) {
        yields
            .get(middle.saturating_sub(1))
            .copied()
            .zip(yields.get(middle).copied())
            .and_then(|(left, right)| left.checked_add(right))
            .and_then(|sum| sum.checked_div(Decimal::from(2)))
    } else {
        yields.get(middle).copied()
    };
    median.map_or_else(
        || NumericValue::Missing("median earnings yield overflow".into()),
        NumericValue::Amount,
    )
}
fn seeded_audit(seed: &str, c: &[CompanyResult], size: usize, legacy: bool) -> Vec<AuditItem> {
    let rejected: Vec<_> = c.iter().filter(|x| x.status == Status::Rejected).collect();
    let candidates: Vec<_> = rejected
        .iter()
        .map(|company| (company.ticker.as_str(), company.issuer_id.as_str()))
        .collect();
    let selected = seeded_unique_tickers(seed, &candidates, size);
    selected
        .iter()
        .filter_map(|ticker| rejected.iter().find(|company| company.ticker == *ticker))
        .map(|x| {
            let original_failures = x
                .evidence
                .as_ref()
                .map(|r| {
                    r.filters
                        .iter()
                        .filter(|f| {
                            let fresh = filter_is_fresh(r, f.filter, legacy);
                            fresh && f.verified_fail && (1..=3).contains(&f.filter)
                        })
                        .map(|f| f.filter)
                        .collect()
                })
                .unwrap_or_default();
            AuditItem {
                ticker: x.ticker.clone(),
                original_failures,
                disagreement: false,
            }
        })
        .collect()
}

fn filter_is_fresh(record: &ResearchRecord, filter: u8, legacy: bool) -> bool {
    if filter <= 2 {
        record.light_fresh
    } else if filter == 3 && !legacy {
        record.light_fresh || record.deep_fresh
    } else {
        record.deep_fresh
    }
}

fn seeded_unique_tickers(seed: &str, candidates: &[(&str, &str)], size: usize) -> Vec<String> {
    if size == 0 {
        return Vec::new();
    }
    let mut ordered: Vec<_> = candidates
        .iter()
        .map(|(ticker, issuer)| {
            let mut hash = Sha256::new();
            hash.update(seed.as_bytes());
            hash.update(ticker.as_bytes());
            ((*ticker, *issuer), hash.finalize().to_vec())
        })
        .collect();
    ordered.sort_by(|left, right| left.1.cmp(&right.1).then(left.0.0.cmp(right.0.0)));
    let mut issuers = BTreeSet::new();
    let mut selected = Vec::new();
    for ((ticker, issuer), _) in ordered {
        if issuers.insert(issuer) {
            selected.push(ticker.to_owned());
            if selected.len() >= size {
                break;
            }
        }
    }
    selected
}

#[cfg(test)]
mod audit_tests {
    use super::seeded_unique_tickers;

    #[test]
    fn audit_sample_selects_one_seeded_representative_per_issuer() {
        let candidates = [
            ("AAA", "issuer:1"),
            ("AAA.B", "issuer:1"),
            ("BBB", "issuer:2"),
        ];
        let mut reversed = candidates;
        reversed.reverse();
        let selected = seeded_unique_tickers("snapshot", &candidates, 10);
        assert_eq!(selected, seeded_unique_tickers("snapshot", &reversed, 10));
        assert_eq!(selected.len(), 2);
        assert!(selected.iter().any(|ticker| ticker == "BBB"));
        assert_eq!(
            selected
                .iter()
                .filter(|ticker| ticker.as_str() == "AAA" || ticker.as_str() == "AAA.B")
                .count(),
            1
        );
    }
}

#[cfg(test)]
mod near_miss_tests {
    use super::{near_above_failed, near_below_failed, percentage_label};
    use crate::numeric::NumericValue;
    use rust_decimal::Decimal;

    #[test]
    fn current_near_anchor_interval_is_strict_and_policy_based() {
        let target = Decimal::from(100);
        let fraction = Decimal::new(1, 1);
        assert!(near_above_failed(
            &NumericValue::Amount(Decimal::from(109)),
            target,
            fraction,
            true
        ));
        assert!(!near_above_failed(
            &NumericValue::Amount(Decimal::from(110)),
            target,
            fraction,
            true
        ));
        assert!(near_above_failed(
            &NumericValue::Amount(Decimal::from(110)),
            target,
            fraction,
            false
        ));
        assert!(!near_below_failed(
            &NumericValue::Amount(Decimal::from(90)),
            target,
            fraction,
            true
        ));
        assert_eq!(percentage_label(Decimal::new(15, 1)), "150.0%");
    }
}

#[cfg(test)]
mod market_median_tests {
    use super::median_decimal_amounts;
    use crate::numeric::NumericValue;
    use rust_decimal::Decimal;

    #[test]
    fn current_market_earnings_median_keeps_negative_and_zero_members() {
        let values = [Decimal::new(-10, 2), Decimal::ZERO, Decimal::new(5, 2)];
        assert_eq!(
            median_decimal_amounts(values.into_iter()),
            NumericValue::Amount(Decimal::ZERO)
        );
    }

    #[test]
    fn even_market_earnings_median_uses_the_middle_pair() {
        let values = [Decimal::new(-10, 2), Decimal::new(5, 2)];
        assert_eq!(
            median_decimal_amounts(values.into_iter()),
            NumericValue::Amount(Decimal::new(-25, 3))
        );
    }
}

#[cfg(test)]
mod deep_coverage_tests {
    use super::{ResearchRecord, deep_coverage_complete};
    use crate::decision::VerifiedFilter;
    use crate::research::Verdict;

    fn record(filters: Vec<VerifiedFilter>) -> ResearchRecord {
        ResearchRecord {
            filing_hash: "f".repeat(64),
            light_complete: true,
            light_fresh: true,
            light_pass: true,
            certainty_tier: Some("A".into()),
            filters,
            answers: Vec::new(),
            deep_complete: true,
            deep_fresh: true,
            owner_filters: Vec::new(),
            run_level_complete: true,
            run_note_present: true,
            answer_fingerprint: "a".repeat(64),
        }
    }

    #[test]
    fn growth_coverage_requires_a_filter_six_submission_but_not_a_pass() {
        let without_growth = record(Vec::new());
        assert!(!deep_coverage_complete(&without_growth, true, true));
        assert!(deep_coverage_complete(&without_growth, true, false));

        let submitted_unknown = record(vec![VerifiedFilter {
            filter: 6,
            verdict: Verdict::Unknown,
            verified_fail: false,
        }]);
        assert!(deep_coverage_complete(&submitted_unknown, true, true));
    }
}

fn near_misses(
    c: &[CompanyResult],
    p: &Policy,
    current_output: bool,
    legacy: bool,
) -> Vec<NearMiss> {
    let mut out = Vec::new();
    for x in c {
        let mut why = Vec::new();
        if x.status == Status::Watchlist && price_inside_research(x) {
            why.push("watchlist inside research band".into());
        }
        if x.status == Status::Rejected && hard_fail_count(x, legacy) == 1 {
            why.push("rejected on exactly one filter".into());
        }
        if anchor_near_miss(&x.metrics.anchors, p, current_output) {
            why.push(if current_output {
                format!(
                    "anchor within {} of its threshold",
                    percentage_label(p.research.near_anchor_fraction)
                )
            } else {
                "anchor within 10% of its threshold".into()
            });
        }
        if !why.is_empty() {
            out.push(NearMiss {
                ticker: x.ticker.clone(),
                reasons: why,
            });
        }
    }
    out
}
fn hard_fail_count(c: &CompanyResult, legacy: bool) -> usize {
    c.evidence.as_ref().map_or(0, |r| {
        r.filters
            .iter()
            .filter(|f| {
                let fresh = filter_is_fresh(r, f.filter, legacy);
                fresh && f.verified_fail && (1..=3).contains(&f.filter)
            })
            .map(|f| f.filter)
            .collect::<std::collections::BTreeSet<_>>()
            .len()
    })
}
fn anchor_near_miss(a: &crate::numeric::Anchors, p: &Policy, current_output: bool) -> bool {
    near_above_failed(
        &a.cycle_average_pe,
        p.valuation.pe_anchor,
        p.research.near_anchor_fraction,
        current_output,
    ) || near_above_failed(
        &a.pe_times_book,
        p.valuation.pe_book_anchor,
        p.research.near_anchor_fraction,
        current_output,
    ) || near_below_failed(
        &a.earnings_yield_spread,
        p.valuation.required_ig_spread,
        p.research.near_anchor_fraction,
        current_output,
    )
}
fn near_above_failed(
    v: &NumericValue,
    target: Decimal,
    fraction: Decimal,
    current_output: bool,
) -> bool {
    let boundary = target
        .checked_mul(Decimal::ONE.checked_add(fraction).unwrap_or(Decimal::MAX))
        .unwrap_or(Decimal::MAX);
    matches!(v, NumericValue::Amount(n) if *n > target && if current_output { *n < boundary } else { *n <= boundary })
}
fn near_below_failed(
    v: &NumericValue,
    target: Decimal,
    fraction: Decimal,
    current_output: bool,
) -> bool {
    let boundary = target
        .checked_mul(Decimal::ONE.checked_sub(fraction).unwrap_or(Decimal::ZERO))
        .unwrap_or(Decimal::ZERO);
    matches!(v, NumericValue::Amount(n) if *n < target && if current_output { *n > boundary } else { *n >= boundary })
}
fn numeric_amount(v: &NumericValue) -> Option<Decimal> {
    match v {
        NumericValue::Amount(n) => Some(*n),
        _ => None,
    }
}
fn price_inside_research(x: &CompanyResult) -> bool {
    match (numeric_amount(&x.price), numeric_amount(&x.research_price)) {
        (Some(p), Some(r)) => p <= r,
        _ => false,
    }
}

pub fn coverage_queue(run: &RunResult) -> Vec<&CompanyResult> {
    let mut queue: Vec<_> = run
        .companies
        .iter()
        .filter(|x| {
            matches!(&x.status, Status::NeedsResearch | Status::DeepReview)
                || (x.status == Status::DataIncomplete
                    && x.evidence.as_ref().is_none_or(|record| {
                        !record.light_complete || !record.light_fresh || !record.light_pass
                    }))
        })
        .collect();
    queue.sort_by(|a, b| {
        distance_sort(&a.distance_to_trigger)
            .cmp(&distance_sort(&b.distance_to_trigger))
            .then(a.ticker.cmp(&b.ticker))
    });
    queue
}

pub fn near_miss_report(run: &RunResult) -> String {
    let mut lines = Vec::new();
    for miss in run.near_misses.iter().take(MAX_REPORT_LINES) {
        lines.push(format!("{} | {}", miss.ticker, miss.reasons.join("; ")));
    }
    if run.near_misses.len() > MAX_REPORT_LINES
        && let Some(last) = lines.last_mut()
    {
        *last = format!(
            "{} additional near misses omitted",
            run.near_misses.len().saturating_sub(MAX_REPORT_LINES - 1)
        );
    }
    lines.join("\n")
}

pub fn audit_report(run: &RunResult) -> String {
    let mut lines = Vec::new();
    for item in run.audit.iter().take(MAX_REPORT_LINES) {
        let failures = item
            .original_failures
            .iter()
            .map(u8::to_string)
            .collect::<Vec<_>>()
            .join(",");
        lines.push(format!(
            "{} | filters {} | disagreement {}",
            item.ticker, failures, item.disagreement
        ));
    }
    if run.audit.len() > MAX_REPORT_LINES
        && let Some(last) = lines.last_mut()
    {
        *last = format!(
            "{} additional audit items omitted",
            run.audit.len().saturating_sub(MAX_REPORT_LINES - 1)
        );
    }
    lines.join("\n")
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct StatusChange {
    pub ticker: String,
    pub from: Status,
    pub to: Status,
    pub causes: Vec<String>,
}
pub fn diff(old: &RunResult, new: &RunResult) -> Vec<StatusChange> {
    let old_map: BTreeMap<&str, &CompanyResult> = old
        .companies
        .iter()
        .map(|x| (x.ticker.as_str(), x))
        .collect();
    let mut out = Vec::new();
    for n in &new.companies {
        if let Some(o) = old_map.get(n.ticker.as_str())
            && o.status != n.status
        {
            let mut causes = Vec::new();
            if old.policy_hash != new.policy_hash {
                causes.push("policy edit".into());
            }
            if o.price != n.price {
                causes.push("price".into());
            }
            if o.metrics != n.metrics || o.reconciliation != n.reconciliation {
                causes.push("data refresh or reconciliation".into());
            }
            if o.evidence.as_ref().map(|r| &r.filing_hash)
                != n.evidence.as_ref().map(|r| &r.filing_hash)
            {
                causes.push("new filing".into());
            }
            if o.evidence.as_ref().map(|r| &r.answer_fingerprint)
                != n.evidence.as_ref().map(|r| &r.answer_fingerprint)
            {
                causes.push("new answers".into());
            }
            if causes.is_empty() {
                causes.push("other decision input".into());
            }
            out.push(StatusChange {
                ticker: n.ticker.clone(),
                from: o.status.clone(),
                to: n.status.clone(),
                causes,
            });
        }
    }
    out
}

pub fn record_audit_disagreement(
    run: &mut RunResult,
    ticker: &str,
    independent: &[VerifiedFilter],
) -> Result<()> {
    let item = run
        .audit
        .iter_mut()
        .find(|x| x.ticker == ticker)
        .ok_or_else(|| Error::NotFound(format!("audit item {ticker}")))?;
    item.disagreement = item.original_failures.iter().any(|f| {
        !independent
            .iter()
            .any(|v| v.filter == *f && v.verdict == Verdict::Fail && v.verified_fail)
    });
    Ok(())
}
pub fn export_json(run: &RunResult) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec_pretty(run)?)
}
pub fn export_csv(run: &RunResult) -> Result<Vec<u8>> {
    let mut w = csv::Writer::from_writer(Vec::new());
    w.write_record([
        "ticker",
        "issuer_id",
        "status",
        "price",
        "trigger",
        "research_price",
        "provisional_trigger",
        "distance_to_trigger",
        "lens",
        "reasons",
        "company_json",
        "snapshot",
        "policy_hash",
        "investment_grade_yield",
        "median_earnings_yield",
        "members_at_or_below_trigger",
    ])?;
    for c in &run.companies {
        let reasons = c.reasons.join("; ");
        let company_json = serde_json::to_string(c)?;
        let members_at_or_below_trigger = run.members_at_or_below_trigger.to_string();
        w.write_record([
            c.ticker.as_str(),
            c.issuer_id.as_str(),
            status_name(&c.status),
            display(&c.price).as_str(),
            display(&c.trigger).as_str(),
            display(&c.research_price).as_str(),
            c.provisional_trigger.to_string().as_str(),
            distance_display(&c.distance_to_trigger).as_str(),
            c.chosen_lens.as_deref().unwrap_or(""),
            reasons.as_str(),
            company_json.as_str(),
            run.snapshot_id.as_str(),
            run.policy_hash.as_str(),
            display(&run.investment_grade_yield).as_str(),
            display(&run.median_earnings_yield).as_str(),
            members_at_or_below_trigger.as_str(),
        ])?;
    }
    w.flush()?;
    w.into_inner().map_err(|e| Error::Io(e.into_error()))
}
fn display(v: &NumericValue) -> String {
    match v {
        NumericValue::Amount(x) => display_decimal(*x).to_string(),
        NumericValue::Missing(x) => format!("missing: {x}"),
        NumericValue::NotApplicable(x) => format!("n/a: {x}"),
    }
}
fn status_name(s: &Status) -> &'static str {
    match s {
        Status::DataIncomplete => "data_incomplete",
        Status::NeedsResearch => "needs_research",
        Status::Rejected => "rejected",
        Status::Watchlist => "watchlist",
        Status::DeepReview => "deep_review",
        Status::ReadyForDecision => "ready_for_decision",
        Status::Excluded => "excluded",
    }
}

/// The revised price screen is an additional condition for owner readiness.
/// Legacy price/split, research and reconciliation requirements still apply.
pub fn require_revised_filter4(
    run: &mut RunResult,
    price_screen: &crate::filter4::F4Run,
    policy: &Policy,
) -> Result<()> {
    use crate::filter4::{F4_SCHEMA_VERSION, F4Status};

    if price_screen.schema_version != F4_SCHEMA_VERSION
        || price_screen.snapshot_id != run.snapshot_id
        || price_screen.policy_hash != run.policy_hash
        || price_screen.as_of != run.as_of
    {
        return Err(Error::Integrity(
            "Filter 4 belongs to a different frozen run".into(),
        ));
    }
    let prices = price_screen
        .securities
        .iter()
        .map(|item| ((item.ticker.as_str(), item.issuer_id.as_str()), item))
        .collect::<BTreeMap<_, _>>();
    let mut blocked: BTreeSet<(&str, &str)> = BTreeSet::new();
    for review in price_screen
        .review_items
        .iter()
        .filter(|item| item.blocking)
    {
        if let Some(issuer_id) = review.evidence.get("issuer_id") {
            blocked.insert((review.ticker.as_str(), issuer_id.as_str()));
        } else {
            for sec in price_screen
                .securities
                .iter()
                .filter(|sec| sec.ticker == review.ticker)
            {
                blocked.insert((sec.ticker.as_str(), sec.issuer_id.as_str()));
            }
        }
    }
    for company in &mut run.companies {
        let item = prices
            .get(&(company.ticker.as_str(), company.issuer_id.as_str()))
            .ok_or_else(|| Error::Integrity("security missing from revised Filter 4".into()))?;
        let revised_trigger = item
            .valuation
            .trigger_price
            .filter(|trigger| *trigger > Decimal::ZERO);
        let is_blocked = blocked.contains(&(company.ticker.as_str(), company.issuer_id.as_str()));
        let approved = item.status == F4Status::Pass
            && !is_blocked
            && item.price.is_some()
            && item.price == company.price.amount()
            && item
                .price
                .zip(revised_trigger)
                .is_some_and(|(price, trigger)| price <= trigger);
        if let Some(revised_trigger) = revised_trigger {
            let research_limit = revised_trigger
                .checked_mul(policy.margin.research_band)
                .ok_or_else(|| Error::Invalid("revised research-price range overflow".into()))?;
            if let NumericValue::Amount(legacy_trigger) = &mut company.trigger {
                *legacy_trigger = (*legacy_trigger).min(revised_trigger);
            }
            if let NumericValue::Amount(legacy_limit) = &mut company.research_price {
                *legacy_limit = (*legacy_limit).min(research_limit);
            }
            company.distance_to_trigger =
                signed_distance(company.price.amount(), company.trigger.amount());
            for choice in &mut company.choices {
                choice.trigger = choice.trigger.min(revised_trigger);
                choice.research_price = choice.research_price.min(research_limit);
            }
        }
        for choice in &mut company.choices {
            choice.eligible = choice.eligible && approved;
        }
        if approved {
            continue;
        }
        if !matches!(company.status, Status::Excluded | Status::Rejected) {
            company.reasons.push(format!(
                "Revised Filter 4 is not cleared for purchase ({})",
                item.status.label()
            ));
        }
        company.provisional_trigger = company.trigger.amount().is_some();
        if company.status == Status::ReadyForDecision {
            let price_only_watchlist = !is_blocked
                && item.price.is_some()
                && item.price == company.price.amount()
                && (item.status == F4Status::WatchPrice
                    || (item.status == F4Status::Pass
                        && item
                            .price
                            .zip(revised_trigger)
                            .is_some_and(|(price, trigger)| price > trigger)));
            company.status = if price_only_watchlist {
                Status::Watchlist
            } else {
                Status::DeepReview
            };
        }
    }
    run.status_counts.clear();
    for company in &run.companies {
        let count = run
            .status_counts
            .entry(status_name(&company.status).into())
            .or_insert(0);
        *count = count.saturating_add(1);
    }
    run.members_at_or_below_trigger = run
        .companies
        .iter()
        .filter(|company| company.choices.iter().any(|choice| choice.eligible))
        .count();
    run.coverage = coverage(&run.companies, true);
    run.near_misses = near_misses(&run.companies, policy, true, false);
    Ok(())
}

fn trigger_label(company: &CompanyResult) -> &'static str {
    match (company.trigger.amount(), company.provisional_trigger) {
        (Some(_), false) => " (confirmed)",
        (Some(_), true) => " (provisional)",
        (None, _) => "",
    }
}

pub fn summary(run: &RunResult) -> Result<String> {
    let mut lines = Vec::new();
    lines.push(format!(
        "Run {} | {} | {}",
        run.snapshot_id,
        run.as_of,
        if run.mode == SnapshotMode::Fixture {
            "SYNTHETIC"
        } else {
            "LIVE"
        }
    ));
    let ready = run
        .companies
        .iter()
        .filter(|x| x.status == Status::ReadyForDecision)
        .map(|x| x.ticker.as_str())
        .collect::<Vec<_>>();
    lines.push(format!(
        "Ready for decision: {}",
        if ready.is_empty() {
            "none".into()
        } else {
            ready.join(", ")
        }
    ));
    let mut ranked: Vec<_> = run
        .companies
        .iter()
        .filter(|company| company.distance_to_trigger.amount().is_some())
        .collect();
    ranked.sort_by(|a, b| {
        distance_sort(&a.distance_to_trigger)
            .cmp(&distance_sort(&b.distance_to_trigger))
            .then(a.ticker.cmp(&b.ticker))
    });
    if ranked.is_empty() {
        lines.push("No comparable entry thresholds.".into());
    } else {
        lines.push("Nearest trigger:".into());
    }
    for x in ranked.iter().take(20) {
        let lens_label = x.chosen_lens.as_deref().unwrap_or("none");
        let sector_label = if x.metrics.simple_sector_value {
            " (simple sector value)"
        } else {
            ""
        };
        lines.push(format!(
            "  {} | {} | price {} trigger {}{} | lens {}{} | distance {}",
            x.ticker,
            status_name(&x.status),
            display(&x.price),
            display(&x.trigger),
            trigger_label(x),
            lens_label,
            sector_label,
            distance_display(&x.distance_to_trigger)
        ));
    }
    lines.push(format!("Status counts: {:?}", run.status_counts));
    lines.push("Changes since prior run: see screener diff".into());
    lines.push(format!(
        "Audit disagreements: {}",
        run.audit.iter().filter(|x| x.disagreement).count()
    ));
    lines.push(format!(
        "IG yield {} | median earnings yield {} | at/below trigger {}",
        display(&run.investment_grade_yield),
        display(&run.median_earnings_yield),
        run.members_at_or_below_trigger
    ));
    lines.push(format!(
        "Coverage: universe {} | data {} | light {} | deep {} | queue {}",
        run.coverage.universe,
        run.coverage.complete_data,
        run.coverage.light_card,
        run.coverage.complete_deep,
        run.coverage.queue
    ));
    if let Some(note) = &run.run_note {
        lines.push(format!("Cycle note: {}", safe_text(note, 240)));
    }
    lines.truncate(MAX_REPORT_LINES);
    Ok(lines.join("\n"))
}
pub fn explain(run: &RunResult, ticker: &str) -> Result<String> {
    let x = run
        .companies
        .iter()
        .find(|x| x.ticker == ticker)
        .ok_or_else(|| Error::NotFound(format!("security {ticker}")))?;
    let mut out = vec![
        format!("{} | {}", x.ticker, status_name(&x.status)),
        format!(
            "Price {} | trigger {}{} | distance {} | research band {} | lens {}",
            display(&x.price),
            display(&x.trigger),
            trigger_label(x),
            distance_display(&x.distance_to_trigger),
            display(&x.research_price),
            x.chosen_lens.as_deref().unwrap_or("none")
        ),
        format!(
            "Issuer {} | snapshot {} | policy {}",
            x.issuer_id, run.snapshot_id, run.policy_hash
        ),
        format!(
            "No-growth value {} | shocked {} | cushion {}",
            display(&x.metrics.no_growth.value_per_share),
            display(&x.metrics.no_growth.shocked_value_per_share),
            display(&x.metrics.no_growth.remaining_cushion)
        ),
        format!(
            "Growth value {} | shocked {} | cushion {}",
            display(&x.metrics.growth.value_per_share),
            display(&x.metrics.growth.shocked_value_per_share),
            display(&x.metrics.growth.remaining_cushion)
        ),
        format!(
            "Sector value {} | simple sector value {}",
            display(&x.metrics.sector_value),
            x.metrics.simple_sector_value
        ),
        format!(
            "Anchors: {}",
            safe_text(&serde_json::to_string(&x.metrics.anchors)?, 800)
        ),
        "Blocking reasons:".into(),
    ];
    for choice in &x.choices {
        out.push(format!(
            "Lens {}: value {} | trigger {} | research {} | shocked {} | cushion {}",
            choice.lens,
            choice.value,
            choice.trigger,
            choice.research_price,
            display(&choice.shocked_value_per_share),
            display(&choice.remaining_cushion)
        ));
    }
    out.extend(x.reasons.iter().map(|s| format!("  {}", safe_text(s, 500))));
    out.push(format!("Flags: {}", x.metrics.flags.join("; ")));
    if let Some(evidence) = &x.evidence {
        for filter in &evidence.filters {
            out.push(format!("Filter {}: {:?}", filter.filter, filter.verdict));
        }
        for answer in &evidence.answers {
            out.push(format!(
                "Answer {}: {}",
                answer.question_id,
                safe_text(&answer.answer, 240)
            ));
        }
    }
    out.push(format!(
        "Reconciliation: {}",
        x.reconciliation
            .as_ref()
            .map_or("not applicable", |r| if r.passed {
                "passed"
            } else {
                "failed"
            })
    ));
    out.truncate(MAX_EXPLAIN_LINES);
    Ok(out.join("\n"))
}

fn safe_text(value: &str, max_chars: usize) -> String {
    value
        .chars()
        .filter(|character| !character.is_control())
        .take(max_chars)
        .collect()
}

pub fn explain_json(run: &RunResult, ticker: &str) -> Result<Vec<u8>> {
    let company = run
        .companies
        .iter()
        .find(|row| row.ticker == ticker)
        .ok_or_else(|| Error::NotFound(format!("security {ticker}")))?;
    Ok(serde_json::to_vec_pretty(&serde_json::json!({
        "snapshot_id": run.snapshot_id,
        "as_of": run.as_of,
        "policy_hash": run.policy_hash,
        "company": company,
        "run_note": run.run_note,
        "investment_grade_yield": run.investment_grade_yield,
        "median_earnings_yield": run.median_earnings_yield,
        "members_at_or_below_trigger": run.members_at_or_below_trigger
    }))?)
}
