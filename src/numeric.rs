//! Deterministic, decimal-only valuation calculations over a published snapshot.
//!
//! This module has no I/O or clock access. Source field names intentionally match
//! the provider-normalized annual records in `sources::fmp`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use time::format_description::BorrowedFormatItem;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::{
    error::{Error, Result},
    model::{FilingEvidence, Issuer, Observation, Security, Snapshot},
    policy::Policy,
};

mod sector;

const MAX_YEARS: usize = 40;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "state", content = "value", rename_all = "snake_case")]
pub enum NumericValue {
    Amount(Decimal),
    Missing(String),
    NotApplicable(String),
}

impl NumericValue {
    pub fn amount(&self) -> Option<Decimal> {
        match self {
            Self::Amount(value) => Some(*value),
            Self::Missing(_) | Self::NotApplicable(_) => None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ValueLens {
    pub value_per_share: NumericValue,
    pub trigger_price: NumericValue,
    pub research_price: NumericValue,
    pub shocked_value_per_share: NumericValue,
    pub remaining_cushion: NumericValue,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CertaintyTier {
    A,
    B,
    C,
    Unassigned,
}

/// Recompute the policy trigger for a research-card certainty tier. `None` and
/// `Unassigned` use the labeled provisional cap.
pub fn value_lens_for_tier(
    value: Decimal,
    price: Option<Decimal>,
    tier: Option<CertaintyTier>,
    policy: &Policy,
) -> Result<ValueLens> {
    let cap = match tier {
        Some(CertaintyTier::A) => policy.margin.tier_a,
        Some(CertaintyTier::B) => policy.margin.tier_b,
        Some(CertaintyTier::C) => policy.margin.tier_c,
        Some(CertaintyTier::Unassigned) | None => policy.margin.provisional_cap,
    };
    lens_from_value(
        value,
        price,
        cap,
        policy.margin.value_shock,
        policy.margin.research_band,
    )
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Anchors {
    pub cycle_average_pe: NumericValue,
    pub pe_times_book: NumericValue,
    pub earnings_yield_spread: NumericValue,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub earnings_yield: Option<NumericValue>,
    pub return_on_tangible_equity: NumericValue,
    pub price_to_tangible_book: NumericValue,
    pub net_current_asset_value_per_share: NumericValue,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct RevenuePoint {
    pub fiscal_year: i32,
    pub nominal: NumericValue,
    pub real: NumericValue,
}

/// Compact derivation reference. Each source path resolves to the snapshot's
/// original Observation (including its payload hash, unit, retrieval time and
/// transformations); it is not a copied provider value.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct MetricDerivation {
    pub output: String,
    pub formula: String,
    pub annual_fields: Vec<String>,
    pub fiscal_periods: Vec<String>,
    pub unit: String,
    pub source_paths: Vec<String>,
}

impl Anchors {
    pub fn iter(&self) -> impl Iterator<Item = (&'static str, &NumericValue)> {
        [
            ("cycle_average_pe", &self.cycle_average_pe),
            ("pe_times_book", &self.pe_times_book),
            ("earnings_yield_spread", &self.earnings_yield_spread),
            ("return_on_tangible_equity", &self.return_on_tangible_equity),
            ("price_to_tangible_book", &self.price_to_tangible_book),
            (
                "net_current_asset_value_per_share",
                &self.net_current_asset_value_per_share,
            ),
        ]
        .into_iter()
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Metrics {
    pub ticker: String,
    pub issuer_id: String,
    pub complete: bool,
    pub gaps: Vec<String>,
    pub no_growth: ValueLens,
    pub growth: ValueLens,
    pub sector_value: NumericValue,
    pub sector_lens: ValueLens,
    pub simple_sector_value: bool,
    pub anchors: Anchors,
    pub flags: Vec<String>,
    pub normalized_operating_income: NumericValue,
    pub interest_coverage_normalized: NumericValue,
    pub interest_coverage_stressed: NumericValue,
    pub net_debt_to_operating_income_before_depreciation: NumericValue,
    pub worst_year: Option<i32>,
    pub worst_margin_year: Option<i32>,
    pub worst_revenue_decline_year: Option<i32>,
    pub revenue_history: Vec<RevenuePoint>,
    pub real_growth_five_year: NumericValue,
    pub real_growth_ten_year: NumericValue,
    pub credited_growth_rate: NumericValue,
    pub reinvestment_rate: NumericValue,
    /// Latest adjacent-year diluted share-count change reported in one SEC
    /// filing accession. This is informational and never substitutes for the
    /// policy's five-year split-adjusted dilution test.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub same_accession_one_year_share_change: Option<Decimal>,
    pub derivations: Vec<MetricDerivation>,
}

/// Calculate issuer-level measures once per listed security. Output order follows
/// the already-canonical security order in the snapshot.
pub fn screen(snapshot: &Snapshot, policy: &Policy) -> Result<Vec<Metrics>> {
    screen_with_policy_hash(snapshot, policy, &snapshot.policy_hash)
}

/// Screen with the effective frozen policy hash used by the run.
pub fn screen_with_policy_hash(
    snapshot: &Snapshot,
    policy: &Policy,
    effective_policy_hash: &str,
) -> Result<Vec<Metrics>> {
    screen_with_semantics(
        snapshot,
        policy,
        NumericSemantics::Current,
        effective_policy_hash,
    )
}

/// Recomputes archived 0.2.0/0.2.1 runs with their published numeric behavior.
pub fn screen_legacy(snapshot: &Snapshot, policy: &Policy) -> Result<Vec<Metrics>> {
    screen_with_semantics(
        snapshot,
        policy,
        NumericSemantics::Legacy,
        &snapshot.policy_hash,
    )
}

/// Replays archived 0.2.2 runs with the exact numeric behavior shipped there.
pub fn screen_0_2_2(snapshot: &Snapshot, policy: &Policy) -> Result<Vec<Metrics>> {
    screen_with_semantics(
        snapshot,
        policy,
        NumericSemantics::Version022,
        &snapshot.policy_hash,
    )
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum NumericSemantics {
    Legacy,
    Version022,
    Current,
}

impl NumericSemantics {
    fn is_current(self) -> bool {
        self == Self::Current
    }

    fn is_legacy(self) -> bool {
        self == Self::Legacy
    }

    fn is_historic(self) -> bool {
        !self.is_current()
    }
}

pub(super) struct ScreenIndex<'a> {
    issuers_by_id: BTreeMap<&'a str, (usize, &'a Issuer)>,
    securities_by_issuer: BTreeMap<&'a str, Vec<&'a Security>>,
    share_basis_gap_subjects: BTreeSet<&'a str>,
    cpi_trailing_12m: BTreeMap<(i32, u8), Decimal>,
    latest_cpi_mean: Option<Decimal>,
    latest_ig_yield: Option<Decimal>,
}

impl<'a> ScreenIndex<'a> {
    fn build(snapshot: &'a Snapshot, policy: &Policy) -> Result<Self> {
        let issuers_by_id = snapshot
            .issuers
            .iter()
            .enumerate()
            .map(|(idx, issuer)| (issuer.id.as_str(), (idx, issuer)))
            .collect();
        let mut securities_by_issuer: BTreeMap<&'a str, Vec<&'a Security>> = BTreeMap::new();
        for security in &snapshot.securities {
            securities_by_issuer
                .entry(security.issuer_id.as_str())
                .or_default()
                .push(security);
        }
        let share_basis_gap_subjects = snapshot
            .gaps
            .iter()
            .filter(|gap| gap.code == "share_basis_unverified")
            .filter_map(|gap| gap.subject.as_deref())
            .collect();
        let (cpi_trailing_12m, latest_cpi_mean) =
            build_cpi_trailing_12m(snapshot, &policy.data.cpi_series, &snapshot.as_of)?;
        let latest_ig_yield = latest_yield(snapshot);
        Ok(Self {
            issuers_by_id,
            securities_by_issuer,
            share_basis_gap_subjects,
            cpi_trailing_12m,
            latest_cpi_mean,
            latest_ig_yield,
        })
    }

    pub(super) fn securities_for(&self, issuer_id: &str) -> &[&'a Security] {
        self.securities_by_issuer
            .get(issuer_id)
            .map_or(&[], Vec::as_slice)
    }

    pub(super) fn equivalent_class_basis(&self, issuer_id: &str) -> bool {
        equivalent_class_basis_for_members(self.securities_for(issuer_id).iter().copied())
    }

    pub(super) fn cpi_mean(&self, year: i32, month: u8) -> Option<Decimal> {
        self.cpi_trailing_12m.get(&(year, month)).copied()
    }

    pub(super) fn latest_cpi_mean(&self) -> Option<Decimal> {
        self.latest_cpi_mean
    }

    fn issuer_index(&self, issuer_id: &str) -> Option<usize> {
        self.issuers_by_id.get(issuer_id).map(|(idx, _)| *idx)
    }

    fn has_share_basis_gap(&self, issuer_id: &str) -> bool {
        self.share_basis_gap_subjects.contains(issuer_id)
    }
}

struct ScreenContext<'a> {
    snapshot: &'a Snapshot,
    policy: &'a Policy,
    semantics: NumericSemantics,
    index: &'a ScreenIndex<'a>,
}
type CpiTrailing12m = (BTreeMap<(i32, u8), Decimal>, Option<Decimal>);

fn build_cpi_trailing_12m(
    snapshot: &Snapshot,
    series_id: &str,
    as_of: &str,
) -> Result<CpiTrailing12m> {
    let mut table = BTreeMap::new();
    let Some(series) = snapshot
        .macro_series
        .iter()
        .find(|item| item.series_id == series_id)
    else {
        return Ok((table, None));
    };
    if series.observations.len() > 25_000 {
        return Err(Error::Limit("CPI observation bound".into()));
    }
    for (end, observation) in series.observations.iter().enumerate() {
        let Some(ym) = year_month(&observation.date) else {
            continue;
        };
        let Some(start) = end.checked_sub(11) else {
            table.remove(&ym);
            continue;
        };
        let Some(window) = series.observations.get(start..=end) else {
            table.remove(&ym);
            continue;
        };
        if window.len() != 12 || window.iter().any(|item| item.value.amount().is_none()) {
            table.remove(&ym);
            continue;
        }
        let mut consecutive = true;
        let mut previous_month: Option<i32> = None;
        for item in window {
            let Some((obs_year, obs_month)) = year_month(&item.date) else {
                consecutive = false;
                break;
            };
            let Some(ordinal) = obs_year
                .checked_mul(12)
                .and_then(|base| base.checked_add(i32::from(obs_month)))
            else {
                return Err(Error::Invalid("CPI month ordinal overflow".into()));
            };
            if previous_month.is_some_and(|previous| ordinal != previous.saturating_add(1)) {
                consecutive = false;
                break;
            }
            previous_month = Some(ordinal);
        }
        if !consecutive {
            table.remove(&ym);
            continue;
        }
        let total = window
            .iter()
            .filter_map(|item| item.value.amount())
            .try_fold(Decimal::ZERO, |acc, value| acc.checked_add(value))
            .ok_or_else(|| Error::Invalid("CPI average overflow".into()))?;
        let mean = total
            .checked_div(Decimal::from(12))
            .ok_or_else(|| Error::Invalid("CPI average overflow".into()))?;
        table.insert(ym, mean);
    }
    let latest = series
        .observations
        .iter()
        .rev()
        .find(|item| item.date.as_str() <= as_of && item.value.amount().is_some())
        .and_then(|last| year_month(&last.date))
        .and_then(|ym| table.get(&ym).copied());
    Ok((table, latest))
}

fn iso_date_format() -> Option<&'static [BorrowedFormatItem<'static>]> {
    static FORMAT: OnceLock<Option<Vec<BorrowedFormatItem<'static>>>> = OnceLock::new();
    FORMAT
        .get_or_init(|| time::format_description::parse_borrowed::<2>("[year]-[month]-[day]").ok())
        .as_deref()
}

fn screen_with_semantics(
    snapshot: &Snapshot,
    policy: &Policy,
    semantics: NumericSemantics,
    effective_policy_hash: &str,
) -> Result<Vec<Metrics>> {
    policy.validate()?;
    if snapshot.issuers.len() > crate::model::MAX_ISSUERS
        || snapshot.securities.len() > crate::model::MAX_SECURITIES
    {
        return Err(Error::Limit("numeric screener input count".into()));
    }
    let index = ScreenIndex::build(snapshot, policy)?;
    let ctx = ScreenContext {
        snapshot,
        policy,
        semantics,
        index: &index,
    };
    let mut result = Vec::new();
    result
        .try_reserve(snapshot.securities.len())
        .map_err(|_| Error::Limit("numeric result allocation".into()))?;
    for security in &snapshot.securities {
        let Some(&(_, issuer)) = index.issuers_by_id.get(security.issuer_id.as_str()) else {
            return Err(Error::Integrity(format!(
                "security {} has no issuer",
                security.ticker
            )));
        };
        let row = match if snapshot.financial_basis
            == Some(crate::model::FinancialBasis::SecCompanyFacts)
        {
            if let Some(reason) = unmapped_latest_sec_period(issuer, &snapshot.as_of) {
                Err(Error::Source(reason))
            } else {
                let mut basis_issuer = issuer.clone();
                basis_issuer.annuals = issuer
                    .sec_annuals
                    .iter()
                    .filter_map(crate::model::SecAnnualRecord::as_annual_record)
                    .collect();
                screen_one(&basis_issuer, security, &ctx, effective_policy_hash)
            }
        } else {
            screen_one(issuer, security, &ctx, effective_policy_hash)
        } {
            Ok(row) => row,
            Err(error) => failed_metrics(security, &error.to_string()),
        };
        result.push(row);
    }
    Ok(result)
}

fn failed_metrics(security: &Security, reason: &str) -> Metrics {
    let missing = NumericValue::Missing(reason.to_owned());
    let missing_anchors = Anchors {
        cycle_average_pe: missing.clone(),
        pe_times_book: missing.clone(),
        earnings_yield_spread: missing.clone(),
        earnings_yield: None,
        return_on_tangible_equity: missing.clone(),
        price_to_tangible_book: missing.clone(),
        net_current_asset_value_per_share: missing.clone(),
    };
    Metrics {
        ticker: security.ticker.clone(),
        issuer_id: security.issuer_id.clone(),
        complete: false,
        gaps: vec![format!("numeric calculation failed: {reason}")],
        no_growth: missing_lens(reason),
        growth: missing_lens(reason),
        sector_value: missing,
        sector_lens: missing_lens(reason),
        simple_sector_value: false,
        anchors: missing_anchors,
        flags: Vec::new(),
        normalized_operating_income: NumericValue::Missing(reason.to_owned()),
        interest_coverage_normalized: NumericValue::Missing(reason.to_owned()),
        interest_coverage_stressed: NumericValue::Missing(reason.to_owned()),
        net_debt_to_operating_income_before_depreciation: NumericValue::Missing(reason.to_owned()),
        worst_year: None,
        worst_margin_year: None,
        worst_revenue_decline_year: None,
        revenue_history: Vec::new(),
        real_growth_five_year: NumericValue::Missing(reason.to_owned()),
        real_growth_ten_year: NumericValue::Missing(reason.to_owned()),
        credited_growth_rate: NumericValue::Missing(reason.to_owned()),
        reinvestment_rate: NumericValue::Missing(reason.to_owned()),
        same_accession_one_year_share_change: None,
        derivations: Vec::new(),
    }
}

fn numeric_state(value: &NumericValue) -> &str {
    match value {
        NumericValue::Amount(_) => "available",
        NumericValue::Missing(reason) | NumericValue::NotApplicable(reason) => reason,
    }
}

fn unmapped_latest_sec_period(issuer: &Issuer, as_of: &str) -> Option<String> {
    let annual_filings: Vec<&FilingEvidence> = issuer
        .filings
        .iter()
        .filter(|filing| {
            matches!(
                filing.form.as_str(),
                "10-K" | "10-K/A" | "20-F" | "20-F/A" | "40-F" | "40-F/A"
            ) && filing.filing_date.as_str() <= as_of
                && filing
                    .report_date
                    .as_deref()
                    .is_some_and(|period_end| period_end <= as_of)
        })
        .collect();
    let latest_filing_period = annual_filings
        .iter()
        .filter_map(|filing| filing.report_date.as_deref())
        .max();
    let latest_record = issuer
        .sec_annuals
        .iter()
        .filter(|record| record.period_end.as_str() <= as_of)
        .max_by(|left, right| left.period_end.cmp(&right.period_end));
    let latest_period = latest_filing_period
        .into_iter()
        .chain(latest_record.map(|record| record.period_end.as_str()))
        .max()?;
    let matching_records: Vec<_> = issuer
        .sec_annuals
        .iter()
        .filter(|record| record.period_end == latest_period)
        .collect();
    let Some(record) = matching_records
        .first()
        .copied()
        .filter(|_| matching_records.len() == 1)
    else {
        return Some(format!(
            "latest SEC annual period {latest_period} has no unique mapped record; no earlier period is substituted"
        ));
    };
    if record.fiscal_year.is_none() {
        return Some(format!(
            "latest SEC annual period {latest_period} lacks a unique fiscal-year label; no earlier period is substituted"
        ));
    }
    if !annual_filings.is_empty() && latest_filing_period != Some(latest_period) {
        return Some(format!(
            "latest SEC annual period {latest_period} lacks matching eligible filing evidence; no earlier period is substituted"
        ));
    }
    if latest_filing_period == Some(latest_period) {
        let latest_filing_date = annual_filings
            .iter()
            .filter(|filing| filing.report_date.as_deref() == Some(latest_period))
            .map(|filing| filing.filing_date.as_str())
            .max();
        let Some(latest_filing_date) = latest_filing_date else {
            return Some(format!(
                "latest SEC annual period {latest_period} has no eligible annual filing evidence; no earlier period is substituted"
            ));
        };
        let latest_filings: Vec<_> = annual_filings
            .iter()
            .filter(|filing| {
                filing.report_date.as_deref() == Some(latest_period)
                    && filing.filing_date == latest_filing_date
            })
            .collect();
        if latest_filings.len() != 1 {
            return Some(format!(
                "latest SEC annual period {latest_period} has ambiguous filing accessions; no earlier period is substituted"
            ));
        }
        let Some(filing) = latest_filings.first() else {
            return Some(format!(
                "latest SEC annual period {latest_period} has no eligible annual filing evidence; no earlier period is substituted"
            ));
        };
        if record.accession != filing.accession
            || record.form != filing.form
            || record.filing_date != filing.filing_date
        {
            return Some(format!(
                "latest SEC annual period {latest_period} is not mapped from its latest eligible filing; no earlier period is substituted"
            ));
        }
    }
    None
}

fn annual_window_comparable(issuer: &Issuer, window: usize) -> bool {
    if issuer.annuals.len() > MAX_YEARS {
        return false;
    }
    if window == 0 || issuer.annuals.len() < window {
        return false;
    }
    let Some(start) = issuer.annuals.len().checked_sub(window) else {
        return false;
    };
    let Some(first) = issuer.annuals.get(start) else {
        return false;
    };
    let records = issuer.annuals.iter().skip(start).take(window);
    if records
        .clone()
        .any(|annual| annual.currency != first.currency)
    {
        return false;
    }
    let Some(format) = iso_date_format() else {
        return false;
    };
    for pair in records.collect::<Vec<_>>().windows(2) {
        let Some(earlier) = pair.first() else {
            return false;
        };
        let Some(later) = pair.get(1) else {
            return false;
        };
        if earlier.fiscal_year.checked_add(1) != Some(later.fiscal_year) {
            return false;
        }
        let (Ok(start), Ok(end)) = (
            time::Date::parse(&earlier.period_end, format),
            time::Date::parse(&later.period_end, format),
        ) else {
            return false;
        };
        let Some(elapsed) = end.to_julian_day().checked_sub(start.to_julian_day()) else {
            return false;
        };
        if !(350..=380).contains(&elapsed) {
            return false;
        }
    }
    true
}

fn annual_window_usd(issuer: &Issuer, window: usize) -> bool {
    window > 0
        && issuer.annuals.len() >= window
        && issuer
            .annuals
            .iter()
            .rev()
            .take(window)
            .all(|annual| annual.currency == "USD")
}

fn split_history_usable(snapshot: &Snapshot, security: &Security) -> bool {
    snapshot.financial_basis != Some(crate::model::FinancialBasis::SecCompanyFacts)
        || security
            .split_history_coverage
            .as_ref()
            .is_some_and(|coverage| coverage.complete)
}

fn screen_one(
    issuer: &Issuer,
    security: &Security,
    ctx: &ScreenContext<'_>,
    effective_policy_hash: &str,
) -> Result<Metrics> {
    let snapshot = ctx.snapshot;
    let policy = ctx.policy;
    let semantics = ctx.semantics;
    let index = ctx.index;
    let legacy = semantics == NumericSemantics::Legacy;
    let require_complete_split_history =
        snapshot.financial_basis == Some(crate::model::FinancialBasis::SecCompanyFacts);
    let within_accession_share_comparison = require_complete_split_history;
    let years = issuer.annuals.len();
    let normalization_years = policy.data.target_annual_years.min(years);
    let mut gaps = Vec::new();
    let class_count = index.securities_for(&issuer.id).len();
    if class_count > 1 && !index.equivalent_class_basis(&issuer.id) {
        gaps.push("multiple listed share classes lack a verified economic claim allocation".into());
    }
    let sector_classified = policy
        .sector_group(&issuer.id, issuer.industry.as_deref())
        .is_some_and(|group| group != "standard");
    let valuation_currency_supported = if semantics.is_historic() {
        issuer.has_supported_usd_annual_currency()
    } else {
        annual_window_usd(issuer, normalization_years)
    };
    let unsupported_currency = !valuation_currency_supported;
    let valuation_price = if legacy {
        security.price.amount()
    } else if valuation_currency_supported && split_history_usable(snapshot, security) {
        security.usd_price_per_share()
    } else {
        None
    };
    if unsupported_currency {
        gaps.push("reporting currency is not USD; no annual FX normalization is available".into());
    }
    if years < policy.data.minimum_annual_years && !sector_classified {
        gaps.push("insufficient history".into());
    }
    if years > MAX_YEARS {
        return Err(Error::Limit("annual records exceed numeric bound".into()));
    }
    let latest = issuer.annuals.last();
    if security.share_basis_override.is_none()
        && latest.is_some_and(|year| {
            security.splits.iter().any(|split| {
                split.date > year.period_end
                    && security
                        .price_date
                        .as_deref()
                        .is_some_and(|price_date| split.date.as_str() <= price_date)
            })
        })
    {
        gaps.push("post-fiscal split requires a verified share-count basis override".into());
    }
    let periods_comparable = if semantics.is_historic() {
        annual_window_comparable(issuer, years)
    } else {
        annual_window_comparable(issuer, normalization_years)
    };
    let comparable = periods_comparable && !unsupported_currency;
    if !comparable {
        gaps.push("annual periods are nonconsecutive, irregular, or mixed currency; no FX normalization is available".into());
    }
    let mut margins = Vec::new();
    margins
        .try_reserve(years)
        .map_err(|_| Error::Limit("margin allocation".into()))?;
    let mut loss_years = 0_usize;
    let mut low_return_years = 0_usize;
    let mut high_capex_years = 0_usize;
    let mut missing_loss_evidence = false;
    let mut missing_roic_evidence = false;
    let mut missing_capex_evidence = false;
    let mut worst_margin_year: Option<(i32, Decimal)> = None;
    let mut missing_core = !comparable;
    for annual in issuer.annuals.iter().rev().take(normalization_years).rev() {
        let revenue = field(annual, "revenue");
        let operating = field(annual, "operatingIncome");
        let income = field(annual, "netIncome");
        match (revenue, operating) {
            (Some(r), Some(op)) if r > Decimal::ZERO => {
                let margin = div(op, r, "operating margin")?;
                margins.push(margin);
                if worst_margin_year.is_none_or(|(_, old_margin)| margin < old_margin) {
                    worst_margin_year = Some((annual.fiscal_year, margin));
                }
            }
            _ => {
                missing_core = true;
            }
        }
        if income.is_some_and(|value| value < Decimal::ZERO) {
            loss_years = loss_years.saturating_add(1);
        }
        if income.is_none() {
            missing_loss_evidence = true;
        }
        if let (Some(op), Some(equity), Some(debt), Some(cash), Some(short_term)) = (
            operating,
            field(annual, "totalStockholdersEquity"),
            field(annual, "totalDebt"),
            field(annual, "cashAndCashEquivalents"),
            field(annual, "shortTermInvestments"),
        ) {
            let invested_capital = sub(
                add(equity, debt, "invested capital")?,
                add(cash, short_term, "surplus cash")?,
                "invested capital",
            )?;
            if invested_capital > Decimal::ZERO {
                let after_tax = mul(
                    op,
                    Decimal::ONE
                        .checked_sub(policy.normalization.tax_rate)
                        .ok_or_else(|| Error::Invalid("tax rate arithmetic".into()))?,
                    "ROIC numerator",
                )?;
                if div(after_tax, invested_capital, "return on invested capital")?
                    < policy.valuation.operating_discount_rate
                {
                    low_return_years = low_return_years.saturating_add(1);
                }
            } else if !legacy {
                missing_roic_evidence = true;
            }
        } else {
            missing_roic_evidence = true;
        }
        if let (Some(capex), Some(depreciation)) = (
            field(annual, "capitalExpenditure"),
            field(annual, "depreciationAndAmortization"),
        ) {
            let spend = decimal_abs(capex)?;
            if (depreciation > Decimal::ZERO
                || (semantics.is_current() && depreciation == Decimal::ZERO))
                && spend
                    > mul(
                        depreciation,
                        policy.quality.capex_depreciation_multiple,
                        "capex threshold",
                    )?
            {
                high_capex_years = high_capex_years.saturating_add(1);
            } else if depreciation < Decimal::ZERO && semantics.is_current() {
                missing_capex_evidence = true;
            }
        } else if semantics.is_current() {
            missing_capex_evidence = true;
        }
    }
    let normalized = match (
        margins.len() >= policy.data.minimum_annual_years,
        latest.and_then(|year| field(year, "revenue")),
    ) {
        (true, Some(latest_revenue)) if !missing_core => {
            let sum = margins
                .iter()
                .try_fold(Decimal::ZERO, |acc, value| acc.checked_add(*value))
                .ok_or_else(|| Error::Invalid("decimal overflow averaging margins".into()))?;
            let average = div(sum, Decimal::from(margins.len()), "average margin")?;
            NumericValue::Amount(mul(average, latest_revenue, "normalized operating income")?)
        }
        _ => NumericValue::Missing("insufficient comparable operating history".into()),
    };
    let no_growth = value_lens(
        &normalized,
        latest,
        security,
        valuation_price,
        &snapshot.as_of,
        policy,
        require_complete_split_history,
    )?;
    let revenue_history = revenue_history(issuer, index)?;
    let real_growth_five_year = revenue_growth(&revenue_history, 5, policy, semantics)?;
    let real_growth_ten_year = revenue_growth(&revenue_history, 10, policy, semantics)?;
    let credited_growth_rate = match (
        real_growth_five_year.amount(),
        real_growth_ten_year.amount(),
    ) {
        (Some(five), Some(ten)) => NumericValue::Amount(
            five.min(ten)
                .max(Decimal::ZERO)
                .min(policy.valuation.growth_cap),
        ),
        _ => NumericValue::Missing("real revenue CAGRs unavailable".into()),
    };
    let reinvestment_rate = median_reinvestment(issuer, policy, semantics)?;
    let growth = growth_lens(
        issuer,
        latest,
        &normalized,
        security,
        &revenue_history,
        &reinvestment_rate,
        ctx,
    )?;
    let (sector_value, simple_sector_value) =
        if !legacy && unsupported_currency && sector_classified {
            (
                NumericValue::Missing(
                    "annual reporting currency is not USD; no FX-normalized sector value".into(),
                ),
                true,
            )
        } else {
            sector::calculate_with_index(
                issuer,
                latest,
                security,
                snapshot,
                policy,
                index,
                !semantics.is_historic(),
            )?
        };
    let sector_lens = match sector_value.amount() {
        Some(value) => lens_from_value(
            value,
            valuation_price,
            policy.margin.provisional_cap,
            policy.margin.value_shock,
            policy.margin.research_band,
        )?,
        None => missing_lens(numeric_state(&sector_value)),
    };
    if missing_core && !simple_sector_value {
        gaps.push("missing revenue or operating income".into());
    }
    let anchors = anchors(issuer, latest, security, valuation_price, ctx)?;
    let mut flags = Vec::new();
    if low_return_years >= policy.quality.low_return_years {
        flags.push("return on capital below discount rate in threshold number of years".into());
    }
    if issuer
        .annuals
        .iter()
        .rev()
        .take(normalization_years)
        .any(|annual| {
            field(annual, "cashAndCashEquivalents").is_some()
                || field(annual, "shortTermInvestments").is_some()
        })
    {
        flags.push("ROIC treats reported cash and short-term investments as surplus cash in invested capital".into());
    }
    if loss_years >= policy.quality.loss_years {
        flags.push("multiple loss years".into());
    }
    if high_capex_years >= policy.quality.high_capex_years {
        flags.push("capital spending materially exceeds depreciation".into());
    }
    if semantics.is_current() && missing_loss_evidence {
        flags.push("loss history incomplete; missing annual net income".into());
    }
    if semantics.is_current() && missing_roic_evidence {
        flags.push(
            "return on capital history incomplete; required annual inputs unavailable".into(),
        );
    }
    if semantics.is_current() && missing_capex_evidence {
        flags.push("capital spending history incomplete; capex or depreciation unavailable".into());
    }
    let mut goodwill_flagged = false;
    let goodwill_window = if semantics.is_historic() {
        issuer.annuals.len()
    } else {
        normalization_years
    };
    for annual in issuer.annuals.iter().rev().take(goodwill_window) {
        if let (Some(charge), Some(equity)) = (
            field(annual, "goodwillImpairment"),
            field(annual, "totalStockholdersEquity"),
        ) {
            let magnitude = decimal_abs(charge)?;
            if magnitude > Decimal::ZERO
                && (equity <= Decimal::ZERO
                    || magnitude
                        > mul(
                            equity,
                            policy.quality.goodwill_equity_fraction,
                            "goodwill impairment threshold",
                        )?)
            {
                goodwill_flagged = true;
            }
        }
    }
    if goodwill_flagged {
        flags.push("goodwill impairment exceeds policy fraction of equity".into());
    } else if (semantics.is_current()
        && issuer
            .annuals
            .iter()
            .rev()
            .take(goodwill_window)
            .any(|annual| field(annual, "goodwillImpairment").is_none()))
        || (semantics.is_historic()
            && issuer
                .annuals
                .iter()
                .all(|annual| field(annual, "goodwillImpairment").is_none()))
    {
        flags.push(
            if semantics.is_historic() {
                "goodwill impairment history unavailable"
            } else {
                "goodwill impairment history incomplete"
            }
            .into(),
        );
    }
    let worst_revenue_decline = worst_real_revenue_decline(issuer, &revenue_history, semantics)?;
    if let Some((year, decline)) = worst_revenue_decline {
        if decline > policy.quality.revenue_decline {
            flags.push(format!(
                "real revenue declined over policy threshold in {year}"
            ));
        }
    } else {
        flags.push("real revenue decline history unavailable".into());
    }
    let restatement = if semantics.is_historic() {
        has_recent_restatement_legacy(issuer, &snapshot.as_of, policy.quality.restatement_years)
    } else {
        has_recent_restatement(issuer, &snapshot.as_of, policy.quality.restatement_years)
    };
    if restatement {
        flags.push("amended annual filing or non-reliance notice within policy window".into());
    }
    let dilution_years = if semantics.is_historic() {
        5
    } else {
        policy.quality.dilution_years
    };
    match split_adjusted_dilution(
        issuer,
        security,
        &snapshot.as_of,
        dilution_years,
        semantics.is_historic(),
        require_complete_split_history,
    )? {
        Some(rate) if rate > policy.quality.dilution_rate => {
            flags.push(if semantics.is_historic() {
                "diluted share count increased above policy rate over five years".into()
            } else {
                format!(
                    "diluted share count increased above policy rate over {} years",
                    policy.quality.dilution_years
                )
            })
        }
        None => flags.push(if semantics.is_historic() {
            "five-year split-adjusted diluted share growth unavailable".into()
        } else {
            format!(
                "{}-year split-adjusted diluted share growth unavailable",
                policy.quality.dilution_years
            )
        }),
        _ => {}
    }
    let same_accession_one_year_share_change = if within_accession_share_comparison {
        sec_same_accession_one_year_share_change(issuer, snapshot)?
    } else {
        None
    };
    if let NumericValue::Amount(value) = anchors.cycle_average_pe
        && value > policy.valuation.pe_anchor
    {
        flags.push("cycle-average P/E above policy anchor".into());
    }
    if let NumericValue::Amount(value) = anchors.pe_times_book
        && value > policy.valuation.pe_book_anchor
    {
        flags.push("P/E times P/B above policy anchor".into());
    }
    if let NumericValue::Amount(value) = anchors.earnings_yield_spread
        && value < policy.valuation.required_ig_spread
    {
        flags.push("earnings yield spread below policy anchor".into());
    }
    let interest_coverage_normalized = coverage(&normalized, latest, None)?;
    let interest_coverage_stressed = coverage(
        &normalized,
        latest,
        Some(policy.quality.stressed_income_fraction),
    )?;
    if let NumericValue::Amount(value) = interest_coverage_stressed
        && value < policy.quality.stressed_interest_coverage
    {
        flags.push("stressed interest coverage below policy threshold".into());
    }
    let net_debt = net_debt_to_ebitda(latest, &normalized)?;
    if legacy {
        if security
            .price
            .amount()
            .is_none_or(|price| price <= Decimal::ZERO)
        {
            gaps.push("positive current price unavailable".into());
        }
    } else if snapshot.financial_basis == Some(crate::model::FinancialBasis::SecCompanyFacts)
        && security.price.amount().is_some()
        && !split_history_usable(snapshot, security)
    {
        gaps.push(
            "share basis unavailable because split-history coverage is unknown or incomplete"
                .into(),
        );
    } else if let Some(reason) = issuer.price_comparison_gap(security) {
        gaps.push(reason.into());
    } else if security.usd_price_per_share().is_none() {
        gaps.push("positive current price unavailable".into());
    }
    match security.price_date.as_deref() {
        None => gaps.push("price date unavailable".into()),
        Some(price_date) if price_date > snapshot.as_of.as_str() => {
            gaps.push("price date is after snapshot as-of date".into())
        }
        Some(price_date) => match crate::calendar::price_age(price_date, &snapshot.as_of) {
            Ok(age) if age <= policy.data.oldest_price_trading_days => {}
            Ok(age) => gaps.push(format!(
                "price is {age} trading days old; policy permits {}",
                policy.data.oldest_price_trading_days
            )),
            Err(_) => gaps.push("price date is invalid or not an exchange session".into()),
        },
    }
    if index.has_share_basis_gap(&issuer.id) {
        gaps.push("diluted share count split basis is unverified".into());
    }
    let active_value_available = if simple_sector_value {
        matches!(sector_value, NumericValue::Amount(value) if value > Decimal::ZERO)
    } else {
        matches!(no_growth.value_per_share, NumericValue::Amount(value) if value > Decimal::ZERO)
            || matches!(growth.value_per_share, NumericValue::Amount(value) if value > Decimal::ZERO)
    };
    let standard_value_available = matches!(no_growth.value_per_share, NumericValue::Amount(_))
        || matches!(growth.value_per_share, NumericValue::Amount(_));
    let active_value_unavailable = if legacy {
        !standard_value_available
    } else {
        !active_value_available
    };
    if active_value_unavailable {
        let detail = if simple_sector_value {
            numeric_state(&sector_value)
        } else {
            "not applicable"
        };
        gaps.push(format!(
            "no usable valuation lens: no-growth={}, growth={}, sector={detail}",
            numeric_state(&no_growth.value_per_share),
            numeric_state(&growth.value_per_share)
        ));
    }
    let complete = if legacy {
        let sector_complete =
            simple_sector_value && matches!(sector_value, NumericValue::Amount(_));
        let standard_value_available = matches!(no_growth.value_per_share, NumericValue::Amount(_))
            || matches!(growth.value_per_share, NumericValue::Amount(_));
        gaps.is_empty()
            && (sector_complete || standard_value_available)
            && security
                .price
                .amount()
                .is_some_and(|price| price > Decimal::ZERO)
    } else {
        gaps.is_empty() && active_value_available && valuation_price.is_some()
    };
    let worst_year = worst_margin_year.map(|entry| entry.0);
    Ok(Metrics {
        ticker: security.ticker.clone(),
        issuer_id: issuer.id.clone(),
        complete,
        gaps,
        no_growth,
        growth,
        sector_value,
        sector_lens,
        simple_sector_value,
        anchors,
        flags,
        normalized_operating_income: normalized,
        interest_coverage_normalized,
        interest_coverage_stressed,
        net_debt_to_operating_income_before_depreciation: net_debt,
        worst_year,
        worst_margin_year: worst_year,
        worst_revenue_decline_year: worst_revenue_decline.map(|entry| entry.0),
        revenue_history,
        real_growth_five_year,
        real_growth_ten_year,
        credited_growth_rate,
        reinvestment_rate,
        same_accession_one_year_share_change,
        derivations: derivations(
            issuer,
            security,
            effective_policy_hash,
            DerivationContext {
                semantics,
                sec_basis: snapshot.financial_basis
                    == Some(crate::model::FinancialBasis::SecCompanyFacts),
                include_same_accession_share_change: same_accession_one_year_share_change.is_some(),
            },
            ctx,
        )?,
    })
}

struct DerivationSpec<'a> {
    output: &'a str,
    formula: &'a str,
    annual_fields: &'a [&'a str],
    macro_series: &'a [&'a str],
    unit: &'a str,
    include_security: bool,
    include_filings: bool,
}

struct DerivationContext {
    semantics: NumericSemantics,
    sec_basis: bool,
    include_same_accession_share_change: bool,
}

fn derivations(
    issuer: &Issuer,
    security: &Security,
    effective_policy_hash: &str,
    context: DerivationContext,
    ctx: &ScreenContext<'_>,
) -> Result<Vec<MetricDerivation>> {
    let policy = ctx.policy;
    let index = ctx.index;
    let DerivationContext {
        semantics,
        sec_basis,
        include_same_accession_share_change,
    } = context;
    let sector_formula = if semantics.is_historic() {
        "bank: tangible book * min(normalized ROTE / equity discount, capped multiple); insurer: book * min(normalized ROE / equity discount, capped multiple); equity REIT: reported FFO less maintenance allowance, divided by equity discount and diluted shares"
    } else {
        "bank: tangible book * min(normalized ROTE / equity discount, capped multiple); insurer: book * min(normalized ROE / equity discount, capped multiple); equity REIT: real normalized FFO (historical flows restated to current dollars), less maintenance allowance, divided by equity discount and diluted shares"
    };
    let sector_macro = if semantics.is_historic() {
        Vec::new()
    } else {
        vec![policy.data.cpi_series.as_str()]
    };
    let mut derivations: Vec<MetricDerivation> = [
        DerivationSpec { output:"normalized_operating_income", formula:"mean(operatingIncome / revenue over last policy target_annual_years) * latest revenue", annual_fields:&["revenue","operatingIncome"], macro_series:&[], unit:"issuer currency amount", include_security:false, include_filings:false },
        DerivationSpec { output:"no_growth_value", formula:"(normalized operating income * (1 - tax rate) / operating discount rate + cash + short-term investments - total debt - finance leases outside debt - preferred equity - minority interests) / split-adjusted diluted shares", annual_fields:&["revenue","operatingIncome","cashAndCashEquivalents","shortTermInvestments","totalDebt","financeLeasesOutsideDebt","capitalLeaseObligations","preferredStock","minorityInterest","weightedAverageShsOutDil"], macro_series:&[], unit:"issuer currency per share", include_security:true, include_filings:false },
        DerivationSpec { output:"growth_value", formula:"discounted after-tax operating income cash flows using min(5y,10y) real revenue CAGR and bounded median 10y reinvestment; add discounted no-growth terminal value; apply equity bridge and shares", annual_fields:&["revenue","operatingIncome","capitalExpenditure","acquisitionsNet","depreciationAndAmortization","cashAndCashEquivalents","shortTermInvestments","totalDebt","financeLeasesOutsideDebt","capitalLeaseObligations","preferredStock","minorityInterest","weightedAverageShsOutDil"], macro_series:&["CPIAUCSL"], unit:"issuer currency per share", include_security:true, include_filings:false },
        DerivationSpec { output:"sector_value", formula:sector_formula, annual_fields:&["netIncome","totalStockholdersEquity","intangibleAssets","goodwill","weightedAverageShsOutDil","fundsFromOperations","realEstateDepreciationAndAmortization","gainOnSaleOfRealEstate","lossOnSaleOfRealEstate"], macro_series:&sector_macro, unit:"issuer currency per share", include_security:true, include_filings:false },
        DerivationSpec { output:"anchors", formula:"real cycle-average P/E; P/E times P/B; EPS yield minus latest IG yield; price/tangible book; NCAV per share; RoTE", annual_fields:&["netIncome","weightedAverageShsOutDil","totalStockholdersEquity","goodwill","intangibleAssets","totalCurrentAssets","totalLiabilities"], macro_series:&["CPIAUCSL","BAMLC0A0CMEY"], unit:"output-specific ratios or issuer currency per share", include_security:true, include_filings:false },
        DerivationSpec { output:"quality_flags_and_stress", formula:"policy thresholds over after-tax ROIC (reported cash and short-term investments treated as surplus cash), losses, real revenue changes, split-adjusted share CAGR, filing events, goodwill impairment/equity, capex/depreciation, interest coverage, net debt/EBITDA and worst years", annual_fields:&["revenue","operatingIncome","netIncome","weightedAverageShsOutDil","interestExpense","totalStockholdersEquity","totalDebt","cashAndCashEquivalents","shortTermInvestments","goodwillImpairment","capitalExpenditure","depreciationAndAmortization"], macro_series:&["CPIAUCSL"], unit:"output-specific ratios, counts and fiscal years", include_security:true, include_filings:true },
        DerivationSpec { output:"trigger_shock_and_research_band", formula:"value * certainty-tier or provisional cap; shocked value = value * (1 - shock); research price = trigger * research band; remaining cushion = (shocked value - current price) / shocked value", annual_fields:&[], macro_series:&[], unit:"issuer currency per share", include_security:true, include_filings:false },
    ]
    .into_iter()
    .map(|spec| derive_one(issuer, security, effective_policy_hash, sec_basis, spec))
    .collect();
    if include_same_accession_share_change
        && let Some(latest) = issuer.sec_annuals.last()
        && latest.same_accession_share_periods.len() == 2
        && let (Some(prior), Some(current)) = (
            latest.same_accession_share_periods.first(),
            latest.same_accession_share_periods.get(1),
        )
    {
        let latest_index = issuer.sec_annuals.len().saturating_sub(1);
        let issuer_index = index
            .issuer_index(&issuer.id)
            .ok_or_else(|| Error::Integrity("SEC issuer absent from snapshot array".into()))?;
        let prior_location =
            prior.fact.locations.first().ok_or_else(|| {
                Error::Integrity("prior share fact has no source location".into())
            })?;
        let current_location =
            current.fact.locations.first().ok_or_else(|| {
                Error::Integrity("current share fact has no source location".into())
            })?;
        derivations.push(MetricDerivation {
            output: "same_accession_one_year_share_change".into(),
            formula: "latest diluted weighted-average shares / prior-year diluted weighted-average shares - 1; both values from the same annual filing accession".into(),
            annual_fields: vec!["weightedAverageShsOutDil".into()],
            fiscal_periods: vec![prior.period_end.clone(), current.period_end.clone()],
            unit: "annual share-count change (fraction)".into(),
            source_paths: vec![
                format!(
                    "/issuers/{issuer_index}/sec_annuals/{latest_index}/accession"
                ),
                format!(
                    "/issuers/{issuer_index}/sec_annuals/{latest_index}/same_accession_share_periods/0/fact"
                ),
                format!(
                    "/issuers/{issuer_index}/sec_annuals/{latest_index}/same_accession_share_periods/1/fact"
                ),
                format!(
                    "{}#{}", latest.payload_hash, prior_location
                ),
                format!(
                    "{}#{}", latest.payload_hash, current_location
                ),
            ],
        });
    }
    Ok(derivations)
}

fn sec_same_accession_one_year_share_change(
    issuer: &Issuer,
    snapshot: &Snapshot,
) -> Result<Option<Decimal>> {
    let Some(latest) = issuer.sec_annuals.last() else {
        return Ok(None);
    };
    if latest.same_accession_share_periods.len() != 2
        || latest
            .same_accession_share_periods
            .get(1)
            .is_none_or(|period| period.period_end != latest.period_end)
    {
        return Ok(None);
    }
    let Some(prior) = latest.same_accession_share_periods.first() else {
        return Ok(None);
    };
    let Some(current) = latest.same_accession_share_periods.get(1) else {
        return Ok(None);
    };
    if latest.filing_date.as_str() > snapshot.as_of.as_str()
        || issuer.filings.iter().any(|filing| {
            filing.non_reliance
                && filing.filing_date.as_str() >= latest.filing_date.as_str()
                && filing.filing_date.as_str() <= snapshot.as_of.as_str()
        })
        || !issuer.filings.iter().any(|filing| {
            filing.accession == latest.accession
                && filing.form == latest.form
                && filing.filing_date == latest.filing_date
                && filing.report_date.as_deref() == Some(latest.period_end.as_str())
                && filing.filing_date.as_str() <= snapshot.as_of.as_str()
        })
    {
        return Ok(None);
    }
    if current.fiscal_year.checked_sub(prior.fiscal_year) != Some(1)
        || prior.fact.unit != "shares"
        || current.fact.unit != "shares"
        || prior.fact.concepts.as_slice() != ["WeightedAverageNumberOfDilutedSharesOutstanding"]
        || current.fact.concepts.as_slice() != ["WeightedAverageNumberOfDilutedSharesOutstanding"]
        || prior.fact.locations.is_empty()
        || current.fact.locations.is_empty()
        || prior.fact.state != crate::model::SecFactState::Value
        || current.fact.state != crate::model::SecFactState::Value
        || current.period_end != latest.period_end
        || current.fact
            != *latest
                .fields
                .get("weightedAverageShsOutDil")
                .ok_or_else(|| Error::Integrity("latest diluted shares absent".into()))?
        || !annual_duration(&prior.fact, &prior.period_end)
        || !annual_duration(&current.fact, &current.period_end)
        || next_calendar_day(&prior.period_end).as_deref() != current.fact.start_date.as_deref()
    {
        return Ok(None);
    }
    let (Some(prior_amount), Some(current_amount)) = (prior.fact.amount, current.fact.amount)
    else {
        return Ok(None);
    };
    if prior_amount <= Decimal::ZERO || current_amount <= Decimal::ZERO {
        return Ok(None);
    }
    let Some(days) = elapsed_calendar_days(&prior.period_end, &current.period_end) else {
        return Ok(None);
    };
    if !(350..=380).contains(&days) {
        return Ok(None);
    }
    let ratio = div(
        current_amount,
        prior_amount,
        "same-accession diluted shares",
    )?;
    sub(ratio, Decimal::ONE, "same-accession diluted share change").map(Some)
}

fn annual_duration(fact: &crate::model::SecFactValue, period_end: &str) -> bool {
    let Some(start) = fact.start_date.as_deref() else {
        return false;
    };
    elapsed_calendar_days(start, period_end).is_some_and(|days| (350..=380).contains(&days))
}

fn elapsed_calendar_days(start: &str, end: &str) -> Option<i64> {
    let format = iso_date_format()?;
    let start = time::Date::parse(start, format).ok()?;
    let end = time::Date::parse(end, format).ok()?;
    Some(i64::from(
        end.to_julian_day().checked_sub(start.to_julian_day())?,
    ))
}

fn next_calendar_day(date: &str) -> Option<String> {
    let format = iso_date_format()?;
    time::Date::parse(date, format)
        .ok()?
        .next_day()?
        .format(format)
        .ok()
}

fn derive_one(
    issuer: &Issuer,
    security: &Security,
    effective_policy_hash: &str,
    sec_basis: bool,
    spec: DerivationSpec<'_>,
) -> MetricDerivation {
    let mut paths = BTreeSet::new();
    if !spec.annual_fields.is_empty() {
        let annual_source = if sec_basis { "sec_annuals" } else { "annuals" };
        paths.extend([format!("/issuers/{}/{annual_source}", issuer.id)]);
    }
    if spec.include_security {
        paths.extend([
            format!("/securities/{}/price", security.ticker),
            format!("/securities/{}/price_date", security.ticker),
            format!("/securities/{}/splits", security.ticker),
            format!("/securities/{}/share_basis_override", security.ticker),
        ]);
    }
    if spec.include_filings {
        paths.extend([format!("/issuers/{}/filings", issuer.id)]);
    }
    for series_id in spec.macro_series {
        paths.extend([format!("/macro_series/{series_id}")]);
    }
    paths.extend([format!("/policy/{effective_policy_hash}")]);
    MetricDerivation {
        output: spec.output.into(),
        formula: spec.formula.into(),
        annual_fields: spec
            .annual_fields
            .iter()
            .map(|field| (*field).to_owned())
            .collect(),
        fiscal_periods: issuer
            .annuals
            .iter()
            .map(|annual| annual.period_end.clone())
            .collect(),
        unit: spec.unit.into(),
        source_paths: paths.into_iter().collect(),
    }
}

fn worst_real_revenue_decline(
    issuer: &Issuer,
    revenue_history: &[RevenuePoint],
    semantics: NumericSemantics,
) -> Result<Option<(i32, Decimal)>> {
    let comparable = if semantics.is_historic() {
        annual_window_comparable(issuer, issuer.annuals.len())
    } else {
        annual_window_comparable(issuer, 11)
    };
    if !comparable {
        return Ok(None);
    }
    let mut points = Vec::new();
    for point in revenue_history.iter().rev().take(11).rev() {
        let Some(real_revenue) = point.real.amount() else {
            return Ok(None);
        };
        points.push((point.fiscal_year, real_revenue));
    }
    let mut worst = None;
    for pair in points.windows(2) {
        let Some((prior_year, prior_value)) = pair.first().copied() else {
            continue;
        };
        let Some((year, current_value)) = pair.get(1).copied() else {
            continue;
        };
        if prior_value > Decimal::ZERO {
            let decline = div(
                sub(prior_value, current_value, "real revenue decline")?,
                prior_value,
                "real revenue decline",
            )?;
            if worst.is_none_or(|(_, old)| decline > old) {
                worst = Some((year.max(prior_year), decline));
            }
        }
    }
    Ok(worst)
}

fn revenue_history(issuer: &Issuer, index: &ScreenIndex<'_>) -> Result<Vec<RevenuePoint>> {
    let current_cpi = index.latest_cpi_mean();
    let mut output = Vec::new();
    output
        .try_reserve(issuer.annuals.len())
        .map_err(|_| Error::Limit("revenue history allocation".into()))?;
    for annual in &issuer.annuals {
        let nominal = field(annual, "revenue")
            .map(NumericValue::Amount)
            .unwrap_or_else(|| NumericValue::Missing("revenue unavailable".into()));
        let real = match (
            nominal.amount(),
            current_cpi,
            year_month(&annual.period_end),
        ) {
            (Some(value), Some(current), Some((year, month))) => {
                match index.cpi_mean(year, month) {
                    Some(cpi) => NumericValue::Amount(mul(
                        value,
                        div(current, cpi, "real revenue adjustment")?,
                        "real revenue",
                    )?),
                    None => NumericValue::Missing("fiscal CPI window unavailable".into()),
                }
            }
            (_, None, _) => NumericValue::Missing("current CPI window unavailable".into()),
            _ => NumericValue::Missing("revenue or fiscal period unavailable".into()),
        };
        output.push(RevenuePoint {
            fiscal_year: annual.fiscal_year,
            nominal,
            real,
        });
    }
    Ok(output)
}

fn revenue_growth(
    history: &[RevenuePoint],
    years: u32,
    policy: &Policy,
    semantics: NumericSemantics,
) -> Result<NumericValue> {
    let offset = usize::try_from(years).map_err(|_| Error::Limit("CAGR period".into()))?;
    if history.len() <= offset {
        return Ok(NumericValue::Missing(format!(
            "{} fiscal endpoints required",
            years.saturating_add(1)
        )));
    }
    let end_point = history.last();
    let end = end_point.and_then(|point| point.real.amount());
    let start_index = history
        .len()
        .checked_sub(offset.saturating_add(1))
        .ok_or_else(|| Error::Integrity("CAGR start index".into()))?;
    let start_point = history.get(start_index);
    let start = start_point.and_then(|point| point.real.amount());
    if semantics == NumericSemantics::Current
        && start_point.zip(end_point).is_none_or(|(start, end)| {
            end.fiscal_year.checked_sub(start.fiscal_year) != i32::try_from(years).ok()
        })
    {
        return Ok(NumericValue::Missing(
            "real revenue CAGR endpoints are not continuous fiscal years".into(),
        ));
    }
    match (start, end) {
        (Some(start), Some(end)) if start > Decimal::ZERO && end > Decimal::ZERO => {
            let rate = if semantics.is_current() {
                cagr_unbounded(start, end, years)?
            } else {
                cagr(start, end, years, policy.valuation.growth_cap)?
            };
            Ok(NumericValue::Amount(rate))
        }
        _ => Ok(NumericValue::Missing(
            "positive real revenue endpoints unavailable".into(),
        )),
    }
}

fn median_reinvestment(
    issuer: &Issuer,
    policy: &Policy,
    semantics: NumericSemantics,
) -> Result<NumericValue> {
    let legacy = semantics.is_historic();
    let mut values = Vec::new();
    for annual in issuer.annuals.iter().rev().take(10) {
        let (Some(capex), Some(acquisitions), Some(depreciation), Some(operating)) = (
            field(annual, "capitalExpenditure"),
            field(annual, "acquisitionsNet"),
            field(annual, "depreciationAndAmortization"),
            field(annual, "operatingIncome"),
        ) else {
            return Ok(NumericValue::Missing(
                "reinvestment input unavailable".into(),
            ));
        };
        let after = mul(
            operating,
            sub(
                Decimal::ONE,
                policy.normalization.tax_rate,
                "after-tax rate",
            )?,
            "reinvestment denominator",
        )?;
        if after <= Decimal::ZERO {
            return Ok(NumericValue::Missing(
                "nonpositive income prevents reinvestment estimate".into(),
            ));
        }
        let investment = sub(
            add(
                decimal_abs(capex)?,
                negate(acquisitions)
                    .ok_or_else(|| Error::Invalid("acquisition sign overflow".into()))?,
                "reinvestment",
            )?,
            depreciation,
            "reinvestment",
        )?;
        let rate = div(investment, after, "reinvestment rate")?;
        values.push(if legacy {
            rate.max(policy.valuation.reinvestment_min)
                .min(policy.valuation.reinvestment_max)
        } else {
            rate
        });
    }
    if values.len() != 10 {
        return Ok(NumericValue::Missing(
            "ten reinvestment years unavailable".into(),
        ));
    }
    values.sort();
    let median = div(
        add(
            *values
                .get(4)
                .ok_or_else(|| Error::Integrity("median lower missing".into()))?,
            *values
                .get(5)
                .ok_or_else(|| Error::Integrity("median upper missing".into()))?,
            "median",
        )?,
        Decimal::TWO,
        "median",
    )?;
    Ok(NumericValue::Amount(if legacy {
        median
    } else {
        median
            .max(policy.valuation.reinvestment_min)
            .min(policy.valuation.reinvestment_max)
    }))
}

fn has_recent_restatement(issuer: &Issuer, as_of: &str, years: u32) -> bool {
    let Ok(as_of_date) = time::Date::parse(
        as_of,
        &time::format_description::well_known::Iso8601::DEFAULT,
    ) else {
        return false;
    };
    let Ok(years) = i32::try_from(years) else {
        return false;
    };
    let Some(cutoff_year) = as_of_date.year().checked_sub(years) else {
        return false;
    };
    let cutoff = time::Date::from_calendar_date(cutoff_year, as_of_date.month(), as_of_date.day())
        .or_else(|_| time::Date::from_calendar_date(cutoff_year, as_of_date.month(), 28));
    let Ok(cutoff) = cutoff else {
        return false;
    };
    issuer.filings.iter().any(|filing| {
        (filing.amended_annual || filing.non_reliance)
            && time::Date::parse(
                &filing.filing_date,
                &time::format_description::well_known::Iso8601::DEFAULT,
            )
            .is_ok_and(|filed| filed >= cutoff && filed <= as_of_date)
    })
}

fn has_recent_restatement_legacy(issuer: &Issuer, as_of: &str, years: u32) -> bool {
    let Some((as_of_year, _)) = year_month(as_of) else {
        return false;
    };
    let Some(limit) = i32::try_from(years).ok() else {
        return false;
    };
    issuer.filings.iter().any(|filing| {
        (filing.amended_annual || filing.non_reliance)
            && year_month(&filing.filing_date).is_some_and(|(filed_year, _)| {
                filed_year <= as_of_year && as_of_year.saturating_sub(filed_year) <= limit
            })
    })
}

fn split_adjusted_dilution(
    issuer: &Issuer,
    security: &Security,
    as_of: &str,
    years: u32,
    legacy: bool,
    require_complete_split_history: bool,
) -> Result<Option<Decimal>> {
    let Some(end_offset) = usize::try_from(years).ok() else {
        return Ok(None);
    };
    let comparable_window = if legacy {
        issuer.annuals.len()
    } else {
        end_offset.saturating_add(1)
    };
    if !annual_window_comparable(issuer, comparable_window) {
        return Ok(None);
    }
    let length = issuer.annuals.len();
    if length <= end_offset {
        return Ok(None);
    }
    let start_index = length
        .checked_sub(end_offset.saturating_add(1))
        .ok_or_else(|| Error::Integrity("dilution start index".into()))?;
    let start = issuer
        .annuals
        .get(start_index)
        .ok_or_else(|| Error::Integrity("dilution start year absent".into()))?;
    let end = issuer
        .annuals
        .last()
        .ok_or_else(|| Error::Integrity("dilution latest year absent".into()))?;
    if end.fiscal_year.checked_sub(start.fiscal_year) != i32::try_from(years).ok() {
        return Ok(None);
    }
    if security.share_basis_override.is_none()
        && security.splits.iter().any(|split| {
            split.date > start.period_end
                && security
                    .price_date
                    .as_deref()
                    .is_some_and(|price_date| split.date.as_str() <= price_date)
        })
    {
        return Ok(None);
    }
    let Some(start_shares) = adjusted_shares_with_basis(
        start,
        security,
        as_of,
        require_complete_split_history,
        false,
    )?
    else {
        return Ok(None);
    };
    let Some(end_shares) =
        adjusted_shares_with_basis(end, security, as_of, require_complete_split_history, true)?
    else {
        return Ok(None);
    };
    cagr(start_shares, end_shares, years, Decimal::ONE).map(Some)
}

// Fiscal year and current revenue are restated with a 12-month moving mean of
// monthly CPI ending in the fiscal-period month. Current dollars use the newest
// complete 12-month CPI window available in this snapshot.
fn cpi_mean(snapshot: &Snapshot, series_id: &str, year: i32, month: u8) -> Result<Option<Decimal>> {
    let Some(series) = snapshot
        .macro_series
        .iter()
        .find(|item| item.series_id == series_id)
    else {
        return Ok(None);
    };
    if series.observations.len() > 25_000 {
        return Err(Error::Limit("CPI observation bound".into()));
    }
    let prefix = format!("{year:04}-{month:02}-");
    let Some(end) = series
        .observations
        .iter()
        .rposition(|item| item.date.starts_with(&prefix))
    else {
        return Ok(None);
    };
    let Some(start) = end.checked_sub(11) else {
        return Ok(None);
    };
    let window = series
        .observations
        .get(start..=end)
        .ok_or_else(|| Error::Integrity("CPI window missing".into()))?;
    if window.len() != 12 || window.iter().any(|item| item.value.amount().is_none()) {
        return Ok(None);
    }
    let mut previous_month: Option<i32> = None;
    for observation in window {
        let Some((observation_year, observation_month)) = year_month(&observation.date) else {
            return Ok(None);
        };
        let Some(ordinal) = observation_year
            .checked_mul(12)
            .and_then(|base| base.checked_add(i32::from(observation_month)))
        else {
            return Err(Error::Invalid("CPI month ordinal overflow".into()));
        };
        if previous_month.is_some_and(|previous| ordinal != previous.saturating_add(1)) {
            return Ok(None);
        }
        previous_month = Some(ordinal);
    }
    let total = window
        .iter()
        .filter_map(|item| item.value.amount())
        .try_fold(Decimal::ZERO, |acc, value| acc.checked_add(value));
    total
        .and_then(|value| value.checked_div(Decimal::from(12)))
        .map(Some)
        .ok_or_else(|| Error::Invalid("CPI average overflow".into()))
}

fn latest_cpi_mean(snapshot: &Snapshot, series_id: &str, as_of: &str) -> Result<Option<Decimal>> {
    let Some(series) = snapshot
        .macro_series
        .iter()
        .find(|item| item.series_id == series_id)
    else {
        return Ok(None);
    };
    let Some(last) = series
        .observations
        .iter()
        .rev()
        .find(|item| item.date.as_str() <= as_of && item.value.amount().is_some())
    else {
        return Ok(None);
    };
    let Some((year, month)) = year_month(&last.date) else {
        return Ok(None);
    };
    cpi_mean(snapshot, series_id, year, month)
}

fn year_month(date: &str) -> Option<(i32, u8)> {
    let mut parts = date.split('-');
    let year = parts.next()?.parse::<i32>().ok()?;
    let month = parts.next()?.parse::<u8>().ok()?;
    if (1..=12).contains(&month) {
        Some((year, month))
    } else {
        None
    }
}

fn cagr(start: Decimal, end: Decimal, years: u32, cap: Decimal) -> Result<Decimal> {
    if start <= Decimal::ZERO || end <= Decimal::ZERO {
        return Err(Error::Invalid("CAGR endpoints must be positive".into()));
    }
    let ratio = div(end, start, "CAGR ratio")?;
    let ceiling = add(Decimal::ONE, cap, "CAGR cap")?;
    if ratio
        >= powi(ceiling, years).ok_or_else(|| Error::Invalid("CAGR cap power overflow".into()))?
    {
        return Ok(cap);
    }
    let n = Decimal::from(years);
    let n_minus = sub(n, Decimal::ONE, "CAGR degree")?;
    let mut root = ratio.max(Decimal::ONE).min(ceiling);
    for _ in 0..64 {
        let power = powi(root, years.saturating_sub(1))
            .ok_or_else(|| Error::Invalid("CAGR power overflow".into()))?;
        let next = div(
            add(
                mul(n_minus, root, "CAGR Newton")?,
                div(ratio, power, "CAGR Newton")?,
                "CAGR Newton",
            )?,
            n,
            "CAGR Newton",
        )?;
        let delta = sub(next, root, "CAGR convergence")?.abs();
        root = next;
        if delta <= Decimal::new(1, 24) {
            break;
        }
    }
    sub(root, Decimal::ONE, "CAGR")
}

fn cagr_unbounded(start: Decimal, end: Decimal, years: u32) -> Result<Decimal> {
    let ratio = div(end, start, "CAGR ratio")?;
    if years == 0 {
        return Err(Error::Invalid("CAGR period must be positive".into()));
    }
    let (mut low, mut high) = if ratio >= Decimal::ONE {
        let mut high = Decimal::TWO;
        let mut bounded = false;
        for _ in 0..128 {
            if powi(high, years).is_none_or(|power| power >= ratio) {
                bounded = true;
                break;
            }
            high = mul(high, Decimal::TWO, "CAGR root bound")?;
        }
        if !bounded {
            return Err(Error::Invalid("CAGR root bound overflow".into()));
        }
        (Decimal::ONE, high)
    } else {
        (Decimal::ZERO, Decimal::ONE)
    };
    for _ in 0..128 {
        let middle = div(
            add(low, high, "CAGR root midpoint")?,
            Decimal::TWO,
            "CAGR root midpoint",
        )?;
        if middle == low || middle == high {
            break;
        }
        if powi(middle, years).is_none_or(|power| power > ratio) {
            high = middle;
        } else {
            low = middle;
        }
        if sub(high, low, "CAGR root convergence")?.abs() <= Decimal::new(1, 24) {
            break;
        }
    }
    sub(
        div(
            add(low, high, "CAGR root result")?,
            Decimal::TWO,
            "CAGR root result",
        )?,
        Decimal::ONE,
        "CAGR",
    )
}

fn growth_lens(
    issuer: &Issuer,
    latest: Option<&crate::model::AnnualRecord>,
    normalized: &NumericValue,
    security: &Security,
    revenue_history: &[RevenuePoint],
    reinvestment_rate: &NumericValue,
    ctx: &ScreenContext<'_>,
) -> Result<ValueLens> {
    let snapshot = ctx.snapshot;
    let policy = ctx.policy;
    let semantics = ctx.semantics;
    let legacy = semantics.is_legacy();
    let historic = semantics.is_historic();
    let require_complete_split_history =
        snapshot.financial_basis == Some(crate::model::FinancialBasis::SecCompanyFacts);
    let currency_supported = if semantics.is_current() {
        annual_window_usd(issuer, 11)
    } else {
        issuer.has_supported_usd_annual_currency()
    };
    let valuation_price = if legacy {
        security.price.amount()
    } else if currency_supported && split_history_usable(snapshot, security) {
        security.usd_price_per_share()
    } else {
        None
    };
    let growth_window = if historic { issuer.annuals.len() } else { 11 };
    if !annual_window_comparable(issuer, growth_window)
        || (semantics.is_current() && !annual_window_usd(issuer, 11))
    {
        return Ok(missing_lens("annual periods are noncomparable"));
    }
    let Some(latest) = latest else {
        return Ok(missing_lens("latest fiscal period unavailable"));
    };
    if ctx.index.latest_cpi_mean().is_none() {
        return Ok(missing_lens("current CPI window unavailable"));
    }
    let mut real = Vec::new();
    real.try_reserve(growth_window)
        .map_err(|_| Error::Limit("real revenue allocation".into()))?;
    let mut previous_fiscal_year = None;
    let start = revenue_history.len().saturating_sub(growth_window);
    for point in revenue_history.iter().skip(start).take(growth_window) {
        if previous_fiscal_year
            .is_some_and(|year: i32| point.fiscal_year.checked_sub(year) != Some(1))
        {
            return Ok(missing_lens(
                "annual revenue series has missing fiscal years",
            ));
        }
        if point.nominal.amount().is_none() {
            return Ok(missing_lens("nominal revenue unavailable"));
        }
        let Some(real_revenue) = point.real.amount() else {
            return Ok(missing_lens(numeric_state(&point.real)));
        };
        real.push(real_revenue);
        previous_fiscal_year = Some(point.fiscal_year);
    }
    if real.len() < 11 {
        return Ok(missing_lens(
            "eleven annual endpoints required for ten-year CAGR",
        ));
    }
    let final_real = *real
        .last()
        .ok_or_else(|| Error::Integrity("real revenue empty".into()))?;
    let start5 = *real
        .get(
            real.len()
                .checked_sub(6)
                .ok_or_else(|| Error::Integrity("five-year offset".into()))?,
        )
        .ok_or_else(|| Error::Integrity("five-year endpoint absent".into()))?;
    let start10 = *real
        .get(
            real.len()
                .checked_sub(11)
                .ok_or_else(|| Error::Integrity("ten-year offset".into()))?,
        )
        .ok_or_else(|| Error::Integrity("ten-year endpoint absent".into()))?;
    if !legacy
        && (start5 <= Decimal::ZERO || start10 <= Decimal::ZERO || final_real <= Decimal::ZERO)
    {
        return Ok(missing_lens(
            "positive real revenue endpoints unavailable for growth CAGR",
        ));
    }
    // Keep the observed historical CAGRs intact; only the credited growth rate
    // is bounded by policy after selecting the lower of the two periods.
    let cagr_value = |start, years| {
        if historic {
            cagr(start, final_real, years, policy.valuation.growth_cap)
        } else {
            cagr_unbounded(start, final_real, years)
        }
    };
    let rate = cagr_value(start5, 5)?
        .min(cagr_value(start10, 10)?)
        .max(Decimal::ZERO)
        .min(policy.valuation.growth_cap);
    let median = match reinvestment_rate {
        NumericValue::Amount(value) => *value,
        NumericValue::Missing(reason) | NumericValue::NotApplicable(reason) => {
            return Ok(missing_lens(reason));
        }
    };
    let Some(base) = amount(normalized) else {
        return Ok(missing_lens("normalized operating income unavailable"));
    };
    let mut income = mul(
        base,
        sub(
            Decimal::ONE,
            policy.normalization.tax_rate,
            "after-tax fraction",
        )?,
        "growth base",
    )?;
    let factor_base = add(
        Decimal::ONE,
        policy.valuation.operating_discount_rate,
        "discount factor",
    )?;
    let mut value = Decimal::ZERO;
    for year in 1..=policy.valuation.growth_years {
        income = mul(
            income,
            add(Decimal::ONE, rate, "growth factor")?,
            "growth income",
        )?;
        let cash = mul(
            income,
            sub(Decimal::ONE, median, "reinvestment")?,
            "growth cash flow",
        )?;
        let discount = powi(factor_base, year)
            .ok_or_else(|| Error::Invalid("discount factor overflow".into()))?;
        value = add(
            value,
            div(cash, discount, "discounted cash flow")?,
            "growth value",
        )?;
    }
    let terminal = div(
        income,
        policy.valuation.operating_discount_rate,
        "terminal value",
    )?;
    let terminal_discount = powi(factor_base, policy.valuation.growth_years)
        .ok_or_else(|| Error::Invalid("terminal discount overflow".into()))?;
    let enterprise = add(
        value,
        div(terminal, terminal_discount, "discounted terminal")?,
        "growth enterprise value",
    )?;
    equity_lens_from_enterprise(
        enterprise,
        latest,
        security,
        valuation_price,
        &snapshot.as_of,
        policy,
        require_complete_split_history,
    )
}

fn adjusted_shares(
    record: &crate::model::AnnualRecord,
    security: &Security,
    as_of: &str,
    require_complete_split_history: bool,
) -> Result<Option<Decimal>> {
    adjusted_shares_with_basis(
        record,
        security,
        as_of,
        require_complete_split_history,
        true,
    )
}

fn adjusted_shares_with_basis(
    record: &crate::model::AnnualRecord,
    security: &Security,
    as_of: &str,
    require_complete_split_history: bool,
    apply_share_basis_date: bool,
) -> Result<Option<Decimal>> {
    if require_complete_split_history
        && !security
            .split_history_coverage
            .as_ref()
            .is_some_and(|coverage| coverage.complete)
    {
        return Ok(None);
    }
    let Some(mut shares) =
        field(record, "weightedAverageShsOutDil").filter(|value| *value > Decimal::ZERO)
    else {
        return Ok(None);
    };
    let (basis_date, price_basis_date, claim_multiplier) = match &security.share_basis_override {
        Some(metadata) => {
            let basis = match &metadata.share_count_basis {
                crate::model::ShareCountBasis::LatestFiscalPeriodEnd => record.period_end.as_str(),
                crate::model::ShareCountBasis::Date(date) if apply_share_basis_date => {
                    date.as_str()
                }
                crate::model::ShareCountBasis::Date(_) => record.period_end.as_str(),
            };
            (
                basis,
                metadata.price_basis_date.as_str(),
                metadata.class_claim_multiplier,
            )
        }
        None => (
            record.period_end.as_str(),
            security.price_date.as_deref().unwrap_or(as_of),
            Decimal::ONE,
        ),
    };
    if security
        .share_basis_override
        .as_ref()
        .is_some_and(|metadata| {
            security.price_date.as_deref() != Some(metadata.price_basis_date.as_str())
        })
    {
        return Ok(None);
    }
    if claim_multiplier <= Decimal::ZERO {
        return Ok(None);
    }
    for split in &security.splits {
        if split.date.as_str() <= basis_date
            || split.date.as_str() > price_basis_date
            || split.date.as_str() > as_of
        {
            continue;
        }
        let (Some(numerator), Some(denominator)) =
            (split.numerator.amount(), split.denominator.amount())
        else {
            return Ok(None);
        };
        if numerator <= Decimal::ZERO || denominator <= Decimal::ZERO {
            return Ok(None);
        }
        shares = mul(
            shares,
            div(numerator, denominator, "split ratio")?,
            "split-adjusted shares",
        )?;
    }
    shares = div(shares, claim_multiplier, "class claim share adjustment")?;
    Ok(Some(shares))
}

fn equivalent_class_basis(issuer: &Issuer, snapshot: &Snapshot) -> bool {
    equivalent_class_basis_for_members(
        snapshot
            .securities
            .iter()
            .filter(|item| item.issuer_id == issuer.id),
    )
}

fn equivalent_class_basis_for_members<'a>(mut members: impl Iterator<Item = &'a Security>) -> bool {
    let Some(first) = members
        .next()
        .and_then(|security| security.share_basis_override.as_ref())
        .filter(|metadata| metadata.class_claim_multiplier > Decimal::ZERO)
    else {
        return false;
    };
    let Some(group) = first
        .economic_equivalence_group
        .as_ref()
        .filter(|value| !value.trim().is_empty())
    else {
        return false;
    };
    members.all(|security| {
        security
            .share_basis_override
            .as_ref()
            .is_some_and(|metadata| {
                metadata.economic_equivalence_group.as_ref() == Some(group)
                    && metadata.class_claim_multiplier > Decimal::ZERO
                    && metadata.share_count_basis == first.share_count_basis
                    && metadata.price_basis_date == first.price_basis_date
            })
    })
}

fn field(record: &crate::model::AnnualRecord, key: &str) -> Option<Decimal> {
    record.fields.get(key).and_then(Observation::amount)
}

fn value_lens(
    normalized: &NumericValue,
    latest: Option<&crate::model::AnnualRecord>,
    security: &Security,
    valuation_price: Option<Decimal>,
    as_of: &str,
    policy: &Policy,
    require_complete_split_history: bool,
) -> Result<ValueLens> {
    let Some(operating) = amount(normalized) else {
        return Ok(missing_lens("normalized operating income unavailable"));
    };
    let Some(year) = latest else {
        return Ok(missing_lens("latest fiscal year unavailable"));
    };
    let discount = policy.valuation.operating_discount_rate;
    let after_tax = mul(
        operating,
        Decimal::ONE
            .checked_sub(policy.normalization.tax_rate)
            .ok_or_else(|| Error::Invalid("decimal overflow applying tax".into()))?,
        "after-tax operating income",
    )?;
    let operating_value = div(after_tax, discount, "operating value")?;
    equity_lens_from_enterprise(
        operating_value,
        year,
        security,
        valuation_price,
        as_of,
        policy,
        require_complete_split_history,
    )
}

fn equity_lens_from_enterprise(
    operating_value: Decimal,
    year: &crate::model::AnnualRecord,
    security: &Security,
    valuation_price: Option<Decimal>,
    as_of: &str,
    policy: &Policy,
    require_complete_split_history: bool,
) -> Result<ValueLens> {
    let Some(shares) = adjusted_shares(year, security, as_of, require_complete_split_history)?
    else {
        return Ok(missing_lens("positive diluted shares unavailable"));
    };
    let bridge_keys = [
        "cashAndCashEquivalents",
        "shortTermInvestments",
        "totalDebt",
        "preferredStock",
        "minorityInterest",
    ];
    if let Some(missing_key) = bridge_keys.iter().find(|key| field(year, key).is_none()) {
        return Ok(missing_lens(&format!(
            "{missing_key} unavailable for equity bridge"
        )));
    }
    let lease_outside = match field(year, "financeLeasesOutsideDebt") {
        Some(value) if value >= Decimal::ZERO => value,
        Some(_) => return Ok(missing_lens("financeLeasesOutsideDebt is negative")),
        None if field(year, "capitalLeaseObligations") == Some(Decimal::ZERO) => Decimal::ZERO,
        None => {
            return Ok(missing_lens(
                "financeLeasesOutsideDebt unavailable and lease overlap cannot be excluded",
            ));
        }
    };
    let bridge = ["cashAndCashEquivalents", "shortTermInvestments"]
        .iter()
        .try_fold(operating_value, |acc, key| {
            field(year, key)
                .ok_or_else(|| Error::Invalid("bridge precondition lost".into()))
                .and_then(|amount| add(acc, amount, "equity bridge"))
        })?;
    let bridge = ["totalDebt", "preferredStock", "minorityInterest"]
        .iter()
        .try_fold(bridge, |acc, key| {
            field(year, key)
                .ok_or_else(|| Error::Invalid("bridge precondition lost".into()))
                .and_then(|amount| sub(acc, amount, "equity bridge"))
        })?;
    let bridge = sub(
        bridge,
        lease_outside,
        "equity bridge finance leases outside debt",
    )?;
    let value = div(bridge, shares, "value per share")?;
    let price = valuation_price.filter(|value| *value >= Decimal::ZERO);
    lens_from_value(
        value,
        price,
        policy.margin.provisional_cap,
        policy.margin.value_shock,
        policy.margin.research_band,
    )
}

fn lens_from_value(
    value: Decimal,
    price: Option<Decimal>,
    cap: Decimal,
    shock: Decimal,
    band: Decimal,
) -> Result<ValueLens> {
    let trigger = mul(value, cap, "trigger")?;
    let shocked = mul(
        value,
        Decimal::ONE
            .checked_sub(shock)
            .ok_or_else(|| Error::Invalid("shock exceeds one".into()))?,
        "shocked value",
    )?;
    let cushion = match price {
        Some(price) if shocked > Decimal::ZERO => NumericValue::Amount(div(
            sub(shocked, price, "post-shock cushion")?,
            shocked,
            "post-shock remaining cushion",
        )?),
        Some(_) => NumericValue::NotApplicable("nonpositive value".into()),
        None => NumericValue::Missing("current price unavailable".into()),
    };
    Ok(ValueLens {
        value_per_share: NumericValue::Amount(value),
        trigger_price: NumericValue::Amount(trigger),
        research_price: NumericValue::Amount(mul(trigger, band, "research price")?),
        shocked_value_per_share: NumericValue::Amount(shocked),
        remaining_cushion: cushion,
    })
}

fn missing_lens(reason: &str) -> ValueLens {
    let missing = || NumericValue::Missing(reason.into());
    ValueLens {
        value_per_share: missing(),
        trigger_price: missing(),
        research_price: missing(),
        shocked_value_per_share: missing(),
        remaining_cushion: missing(),
    }
}

fn anchors(
    issuer: &Issuer,
    latest: Option<&crate::model::AnnualRecord>,
    security: &Security,
    valuation_price: Option<Decimal>,
    ctx: &ScreenContext<'_>,
) -> Result<Anchors> {
    let snapshot = ctx.snapshot;
    let policy = ctx.policy;
    let semantics = ctx.semantics;
    let index = ctx.index;
    let require_complete_split_history =
        snapshot.financial_basis == Some(crate::model::FinancialBasis::SecCompanyFacts);
    let no = || {
        NumericValue::NotApplicable("anchor requires positive inputs or is sector specific".into())
    };
    let price = valuation_price;
    let shares = latest.and_then(|year| {
        adjusted_shares(
            year,
            security,
            &snapshot.as_of,
            require_complete_split_history,
        )
        .ok()
        .flatten()
    });
    let avg_income = average_real_net_income(issuer, index, policy, semantics.is_historic())?;
    let cycle_average_pe = match (price, shares, avg_income) {
        (Some(price), Some(shares), Some(income)) if income > Decimal::ZERO => {
            NumericValue::Amount(div(
                price,
                div(income, shares, "average earnings per share")?,
                "cycle P/E",
            )?)
        }
        (_, _, Some(income)) if semantics.is_current() && income <= Decimal::ZERO => {
            NumericValue::NotApplicable("average earnings are zero or negative".into())
        }
        (None, _, _) | (_, None, _) | (_, _, None) if semantics.is_current() => {
            NumericValue::Missing("price, diluted shares, or average earnings unavailable".into())
        }
        _ => no(),
    };
    let pe_times_book = match (
        price,
        shares,
        latest.and_then(|year| field(year, "netIncome")),
        latest.and_then(|year| field(year, "totalStockholdersEquity")),
    ) {
        (Some(price), Some(shares), Some(earnings), Some(book))
            if earnings > Decimal::ZERO && book > Decimal::ZERO =>
        {
            let pe = div(price, div(earnings, shares, "EPS")?, "P/E")?;
            let pb = div(price, div(book, shares, "book per share")?, "P/B")?;
            NumericValue::Amount(mul(pe, pb, "P/E times P/B")?)
        }
        (_, _, Some(earnings), _) if semantics.is_current() && earnings <= Decimal::ZERO => {
            NumericValue::NotApplicable("earnings or book value are zero or negative".into())
        }
        (_, _, _, Some(book)) if semantics.is_current() && book <= Decimal::ZERO => {
            NumericValue::NotApplicable("earnings or book value are zero or negative".into())
        }
        (_, _, None, _) | (_, _, _, None) if semantics.is_current() => {
            NumericValue::Missing("earnings or book value unavailable".into())
        }
        (None, _, _, _) | (_, None, _, _) if semantics.is_current() => {
            NumericValue::Missing("price or diluted shares unavailable".into())
        }
        _ => no(),
    };
    let yield_spread = match (
        price,
        shares,
        latest.and_then(|year| field(year, "netIncome")),
        index.latest_ig_yield,
    ) {
        (Some(price), Some(shares), Some(earnings), Some(yield_rate))
            if price > Decimal::ZERO && earnings > Decimal::ZERO =>
        {
            NumericValue::Amount(sub(
                div(div(earnings, shares, "EPS")?, price, "earnings yield")?,
                yield_rate,
                "earnings yield spread",
            )?)
        }
        (_, _, Some(earnings), _) if semantics.is_current() && earnings <= Decimal::ZERO => {
            NumericValue::NotApplicable("earnings are zero or negative".into())
        }
        (_, _, None, _) | (_, _, _, None) if semantics.is_current() => {
            NumericValue::Missing("earnings or investment-grade yield unavailable".into())
        }
        _ => NumericValue::Missing(
            "positive earnings, price, or investment-grade yield unavailable".into(),
        ),
    };
    let signed_earnings_yield = if !semantics.is_current() {
        None
    } else {
        Some(
            match (
                price,
                shares,
                latest.and_then(|year| field(year, "netIncome")),
            ) {
                (Some(price), Some(shares), Some(earnings)) if price > Decimal::ZERO => {
                    NumericValue::Amount(div(
                        div(earnings, shares, "EPS")?,
                        price,
                        "earnings yield",
                    )?)
                }
                (_, _, None) => NumericValue::Missing("net income unavailable".into()),
                _ => NumericValue::Missing("positive price or diluted shares unavailable".into()),
            },
        )
    };
    let tangible = latest.and_then(|year| {
        field(year, "totalStockholdersEquity")
            .zip(field(year, "goodwill"))
            .zip(field(year, "intangibleAssets"))
            .and_then(|((equity, goodwill), intangibles)| {
                sub(
                    sub(equity, goodwill, "tangible equity").ok()?,
                    intangibles,
                    "tangible equity",
                )
                .ok()
            })
    });
    let ptb = match (price, shares, tangible) {
        (Some(price), Some(shares), Some(value)) if value > Decimal::ZERO => {
            NumericValue::Amount(div(
                price,
                div(value, shares, "tangible book per share")?,
                "price to tangible book",
            )?)
        }
        (_, _, Some(value)) if semantics.is_current() && value <= Decimal::ZERO => {
            NumericValue::NotApplicable("tangible book is zero or negative".into())
        }
        (_, _, None) | (None, _, _) | (_, None, _) if semantics.is_current() => {
            NumericValue::Missing("tangible book, price, or diluted shares unavailable".into())
        }
        _ => no(),
    };
    let rote = match (
        average_reported_net_income(issuer, policy, semantics.is_historic()),
        tangible,
    ) {
        (Some(earnings), Some(book)) if earnings > Decimal::ZERO && book > Decimal::ZERO => {
            NumericValue::Amount(div(earnings, book, "return on tangible equity")?)
        }
        (Some(earnings), Some(book))
            if semantics.is_current() && (earnings <= Decimal::ZERO || book <= Decimal::ZERO) =>
        {
            NumericValue::NotApplicable("earnings or tangible book are zero or negative".into())
        }
        (None, _) | (_, None) if semantics.is_current() => {
            NumericValue::Missing("normalized earnings or tangible book unavailable".into())
        }
        _ => no(),
    };
    let is_financial = issuer
        .sector
        .as_deref()
        .is_some_and(|sector| sector.to_lowercase().contains("financial"));
    let ncav = if is_financial {
        NumericValue::NotApplicable("financial companies".into())
    } else {
        match (latest, shares) {
            (Some(year), Some(shares)) => match (
                field(year, "totalCurrentAssets"),
                field(year, "totalLiabilities"),
            ) {
                (Some(assets), Some(liabilities)) => NumericValue::Amount(div(
                    sub(assets, liabilities, "NCAV")?,
                    shares,
                    "NCAV per share",
                )?),
                _ => {
                    NumericValue::Missing("current assets or total liabilities unavailable".into())
                }
            },
            _ => NumericValue::Missing("latest annual statement or share count unavailable".into()),
        }
    };
    Ok(Anchors {
        cycle_average_pe,
        pe_times_book,
        earnings_yield_spread: yield_spread,
        earnings_yield: signed_earnings_yield,
        return_on_tangible_equity: rote,
        price_to_tangible_book: ptb,
        net_current_asset_value_per_share: ncav,
    })
}

fn average_real_net_income(
    issuer: &Issuer,
    index: &ScreenIndex<'_>,
    policy: &Policy,
    legacy: bool,
) -> Result<Option<Decimal>> {
    let comparable = if legacy {
        annual_window_comparable(issuer, issuer.annuals.len())
    } else {
        annual_window_comparable(
            issuer,
            policy.data.target_annual_years.min(issuer.annuals.len()),
        )
    };
    if issuer.annuals.len() < policy.data.minimum_annual_years || !comparable {
        return Ok(None);
    }
    let Some(current_cpi) = index.latest_cpi_mean() else {
        return Ok(None);
    };
    let mut sum = Decimal::ZERO;
    let mut count = 0_usize;
    for annual in issuer
        .annuals
        .iter()
        .rev()
        .take(policy.data.target_annual_years)
    {
        let Some(income) = field(annual, "netIncome") else {
            return Ok(None);
        };
        let Some((year, month)) = year_month(&annual.period_end) else {
            return Ok(None);
        };
        let Some(cpi) = index.cpi_mean(year, month) else {
            return Ok(None);
        };
        sum = add(
            sum,
            mul(
                income,
                div(current_cpi, cpi, "real earnings adjustment")?,
                "real net income",
            )?,
            "real average earnings",
        )?;
        count = count.saturating_add(1);
    }
    div(sum, Decimal::from(count), "average real net income").map(Some)
}

fn average_reported_net_income(issuer: &Issuer, policy: &Policy, legacy: bool) -> Option<Decimal> {
    let comparable = if legacy {
        annual_window_comparable(issuer, issuer.annuals.len())
    } else {
        annual_window_comparable(
            issuer,
            policy.data.target_annual_years.min(issuer.annuals.len()),
        )
    };
    if issuer.annuals.len() < policy.data.minimum_annual_years || !comparable {
        return None;
    }
    let mut sum = Decimal::ZERO;
    let mut count = 0_u32;
    for annual in issuer
        .annuals
        .iter()
        .rev()
        .take(policy.data.target_annual_years)
    {
        sum = sum.checked_add(field(annual, "netIncome")?)?;
        count = count.checked_add(1)?;
    }
    sum.checked_div(Decimal::from(count))
}

fn latest_yield(snapshot: &Snapshot) -> Option<Decimal> {
    snapshot
        .macro_series
        .iter()
        .find(|series| series.series_id == "BAMLC0A0CMEY")?
        .observations
        .iter()
        .rev()
        .find_map(|observation| {
            if observation.date > snapshot.as_of {
                return None;
            }
            match &observation.value {
                Observation::Value { amount, provenance } if provenance.unit == "percent" => {
                    amount.checked_div(Decimal::from(100))
                }
                _ => None,
            }
        })
}

fn coverage(
    normalized: &NumericValue,
    latest: Option<&crate::model::AnnualRecord>,
    stressed_fraction: Option<Decimal>,
) -> Result<NumericValue> {
    let Some(operating) = amount(normalized) else {
        return Ok(NumericValue::Missing(
            "normalized operating income unavailable".into(),
        ));
    };
    let interest = latest.and_then(|year| field(year, "interestExpense"));
    match interest {
        Some(value) if value > Decimal::ZERO => Ok(NumericValue::Amount(div(
            if let Some(fraction) = stressed_fraction {
                mul(operating, fraction, "stressed income")?
            } else {
                operating
            },
            value,
            "interest coverage",
        )?)),
        Some(_) => Ok(NumericValue::NotApplicable(
            "interest expense is zero or negative".into(),
        )),
        None => Ok(NumericValue::Missing("interest expense unavailable".into())),
    }
}

fn net_debt_to_ebitda(
    latest: Option<&crate::model::AnnualRecord>,
    normalized: &NumericValue,
) -> Result<NumericValue> {
    let Some(operating) = amount(normalized) else {
        return Ok(NumericValue::Missing(
            "normalized operating income unavailable".into(),
        ));
    };
    let depreciation = latest.and_then(|year| field(year, "depreciationAndAmortization"));
    let debt = latest.and_then(|year| field(year, "totalDebt"));
    let cash = latest.and_then(|year| field(year, "cashAndCashEquivalents"));
    let short_term = latest.and_then(|year| field(year, "shortTermInvestments"));
    match (depreciation, debt, cash, short_term) {
        (Some(dep), Some(debt), Some(cash), Some(short_term))
            if operating
                .checked_add(dep)
                .is_some_and(|v| v > Decimal::ZERO) =>
        {
            Ok(NumericValue::Amount(div(
                sub(debt, add(cash, short_term, "net cash")?, "net debt")?,
                add(operating, dep, "operating income before depreciation")?,
                "net debt multiple",
            )?))
        }
        _ => Ok(NumericValue::Missing(
            "debt, cash, short-term investments, depreciation or positive denominator unavailable"
                .into(),
        )),
    }
}

fn amount(value: &NumericValue) -> Option<Decimal> {
    if let NumericValue::Amount(value) = value {
        Some(*value)
    } else {
        None
    }
}

fn decimal_abs(value: Decimal) -> Result<Decimal> {
    if value < Decimal::ZERO {
        value
            .checked_mul(Decimal::NEGATIVE_ONE)
            .ok_or_else(|| Error::Invalid("decimal overflow taking absolute value".into()))
    } else {
        Ok(value)
    }
}

fn negate(value: Decimal) -> Option<Decimal> {
    value.checked_mul(Decimal::NEGATIVE_ONE)
}

fn powi(base: Decimal, exponent: u32) -> Option<Decimal> {
    if exponent > 40 {
        return None;
    }
    let mut output = Decimal::ONE;
    for _ in 0..exponent {
        output = output.checked_mul(base)?;
    }
    Some(output)
}
fn add(a: Decimal, b: Decimal, label: &str) -> Result<Decimal> {
    a.checked_add(b)
        .ok_or_else(|| Error::Invalid(format!("decimal overflow: {label}")))
}
fn sub(a: Decimal, b: Decimal, label: &str) -> Result<Decimal> {
    a.checked_sub(b)
        .ok_or_else(|| Error::Invalid(format!("decimal overflow: {label}")))
}
fn mul(a: Decimal, b: Decimal, label: &str) -> Result<Decimal> {
    a.checked_mul(b)
        .ok_or_else(|| Error::Invalid(format!("decimal overflow: {label}")))
}
fn div(a: Decimal, b: Decimal, label: &str) -> Result<Decimal> {
    a.checked_div(b)
        .filter(|_| b != Decimal::ZERO)
        .ok_or_else(|| Error::Invalid(format!("undefined or overflowing decimal: {label}")))
}

#[cfg(test)]
mod regression_tests {
    use super::*;
    use crate::model::{
        DatedObservation, MacroSeries, Provenance, ShareBasisMetadata, ShareCountBasis,
        SnapshotMode, Universe,
    };

    fn prov(unit: &str) -> Provenance {
        Provenance {
            payload_hash: "0".repeat(64),
            source: "test".into(),
            location: "/0".into(),
            fiscal_period: None,
            unit: unit.into(),
            retrieved_at: "2026-12-04T00:00:00Z".into(),
            transformations: Vec::new(),
        }
    }

    fn empty_universe() -> Universe {
        Universe {
            source: "test".into(),
            membership_complete: true,
            cross_check: "none".into(),
            etf_only: Vec::new(),
            feed_only: Vec::new(),
            sponsor_position_count: None,
            non_equity_positions: Vec::new(),
        }
    }

    #[test]
    fn latest_yield_skips_trailing_missing_observation() {
        let snapshot = Snapshot {
            schema_version: crate::model::SCHEMA_VERSION,
            producer_version: crate::ENGINE_VERSION.into(),
            as_of: "2026-12-04".into(),
            captured_at: "2026-12-04T00:00:00Z".into(),
            mode: SnapshotMode::Live,
            policy_hash: "0".repeat(64),
            derived_from_snapshot: None,
            universe: empty_universe(),
            issuers: Vec::new(),
            securities: Vec::new(),
            macro_series: vec![MacroSeries {
                series_id: "BAMLC0A0CMEY".into(),
                observations: vec![
                    DatedObservation {
                        date: "2026-12-02".into(),
                        value: Observation::Value {
                            amount: Decimal::new(525, 2),
                            provenance: prov("percent"),
                        },
                    },
                    DatedObservation {
                        date: "2026-12-03".into(),
                        value: Observation::Missing {
                            reason: "holiday".into(),
                        },
                    },
                ],
            }],
            payloads: Vec::new(),
            attempts: Vec::new(),
            gaps: Vec::new(),
            financial_basis: None,
        };
        assert_eq!(latest_yield(&snapshot), Some(Decimal::new(525, 4)));
    }

    #[test]
    fn equivalent_class_basis_rejects_non_positive_first_multiplier() {
        let issuer = Issuer {
            id: "cik:1".into(),
            cik: Some("0000000001".into()),
            cik_provenance: None,
            name: "Dual Co".into(),
            sector: None,
            industry: None,
            annuals: Vec::new(),
            sec_annuals: Vec::new(),
            filings: Vec::new(),
            filing_history_complete: None,
        };
        let make_sec = |ticker: &str, mult: Decimal| Security {
            ticker: ticker.into(),
            issuer_id: "cik:1".into(),
            exchange: None,
            price: Observation::Missing { reason: "x".into() },
            price_date: Some("2026-12-04".into()),
            splits: Vec::new(),
            split_history_coverage: None,
            price_history: None,
            share_basis: None,
            share_basis_override: Some(ShareBasisMetadata {
                reason: "test".into(),
                price_basis_date: "2026-12-04".into(),
                share_count_basis: ShareCountBasis::LatestFiscalPeriodEnd,
                class_claim_multiplier: mult,
                economic_equivalence_group: Some("g1".into()),
                source_hash: "0".repeat(64),
            }),
        };
        let snapshot = Snapshot {
            schema_version: crate::model::SCHEMA_VERSION,
            producer_version: crate::ENGINE_VERSION.into(),
            as_of: "2026-12-04".into(),
            captured_at: "2026-12-04T00:00:00Z".into(),
            mode: SnapshotMode::Live,
            policy_hash: "0".repeat(64),
            derived_from_snapshot: None,
            universe: empty_universe(),
            issuers: vec![issuer.clone()],
            securities: vec![
                make_sec("DUAL.A", Decimal::ZERO),
                make_sec("DUAL.B", Decimal::ONE),
            ],
            macro_series: Vec::new(),
            payloads: Vec::new(),
            attempts: Vec::new(),
            gaps: Vec::new(),
            financial_basis: None,
        };
        assert!(!equivalent_class_basis(&issuer, &snapshot));
    }
}
