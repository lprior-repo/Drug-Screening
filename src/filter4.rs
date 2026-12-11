//! Filter 4 ("Is the price right?"), revised framework, computed end to end.
//!
//! Every number here is decimal arithmetic over one published snapshot and
//! the policy. There is no I/O, clock or randomness: the same snapshot,
//! policy and market inputs always give byte-identical output.
//!
//! What the code cannot settle (reproduction cost, whether an acquisition was
//! accretive, why the market misprices a name, whether Filters 1–2 are strong
//! enough for the P/E exception) becomes a named review item for the weekly AI
//! pass or the owner. Review items never change a status by themselves.

use std::collections::{BTreeMap, BTreeSet};

use rust_decimal::{Decimal, prelude::ToPrimitive};

use serde::{Deserialize, Serialize};

use crate::{
    error::{Error, Result},
    model::{
        FinancialBasis, Issuer, Observation, SecFactState, Security, ShareCountBasis, Snapshot,
        SnapshotMode,
    },
    policy::Policy,
};

#[cfg(test)]
mod gates_tests;

mod comparisons;
mod decision;
pub mod determinism;
mod review;
mod share_classes;
mod timing;
mod trap_evidence;
mod valuation;
pub use review::{
    Approval, AssetGrowthException, CertaintyTier, CurrentClaims, DilutionException, F4Context,
    FinancialValuation, GrowthReview, HistoricalEvEbit, MispricingCause, MispricingReview,
    QualityReview, RiskReview, TrendReview, ValuationReview, Verified, VerifiedMarket,
    VerifiedSecurity,
};

pub const F4_SCHEMA_VERSION: u32 = 2;
const MAX_YEARS: usize = 10;

// ---------------------------------------------------------------------------
// Output types
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum F4Status {
    /// Passes every deterministic F4 test and the price is at or below trigger.
    Pass,
    /// Passes F4 but sits in the weakest fifth on 12-month trend. Recheck monthly.
    WatchTrend,
    /// Passes pre-check and gates; price is above the trigger.
    WatchPrice,
    /// A judgment call is needed before the result can stand.
    ReviewRequired,
    /// A required anchor failed decisively.
    AnchorFailed,
    /// A value-trap gate failed.
    ValueTrap,
    /// Not cheap enough to reach full F4 work.
    ScreenedOut,
    /// A required input is missing; the named gaps say which.
    DataIncomplete,
}

impl F4Status {
    pub fn label(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::WatchTrend => "watch_trend",
            Self::WatchPrice => "watch_price",
            Self::ReviewRequired => "review_required",
            Self::AnchorFailed => "anchor_failed",
            Self::ValueTrap => "value_trap",
            Self::ScreenedOut => "screened_out",
            Self::DataIncomplete => "data_incomplete",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "outcome", content = "detail", rename_all = "snake_case")]
pub enum Gate {
    Pass(String),
    Fail(String),
    Review(String),
    Missing(String),
    NotApplicable(String),
}

impl Gate {
    fn is_fail(&self) -> bool {
        matches!(self, Self::Fail(_))
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct CheapnessMetrics {
    pub normalized_fcf_yield: Option<Decimal>,
    /// Optimistic ceiling for a missing normalized FCF yield when all five
    /// operating cash flows are known and unavailable outlays can only reduce FCF.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fcf_yield_upper_bound: Option<Decimal>,
    pub operating_cash_flow_yield: Option<Decimal>,
    pub ebitda_to_ev: Option<Decimal>,
    pub normalized_earnings_yield: Option<Decimal>,
    pub net_payout_yield: Option<Decimal>,
    pub book_to_price: Option<Decimal>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Ranking {
    /// Weighted percentile across the cheapness metrics; 1 is cheapest.
    pub composite: Option<Decimal>,
    /// 1-based position among ranked issuers, cheapest first.
    pub position: Option<usize>,
    pub ranked: usize,
    pub cutoff_position: usize,
    pub metrics_used: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ValueTrapGates {
    pub cash_profitability: Gate,
    pub cash_conversion: Gate,
    pub accruals: Gate,
    pub dilution: Gate,
    pub asset_growth: Gate,
}

/// A filed annual cash-flow bridge used in the normalized EPV cycle.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct EpvYearEvidence {
    pub period_end: String,
    pub continuing_operations: bool,
    pub reported_operating_cash_flow: Decimal,
    pub cash_flow_adjustment: Option<Decimal>,
    pub cash_interest_after_tax: Decimal,
    pub maintenance_capex: Decimal,
    pub reported_net_income: Decimal,
    pub cpi_factor: Decimal,
    pub real_distributable_operating_cash: Decimal,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Valuation {
    pub ncav_per_share: Option<Decimal>,
    pub tangible_book_per_share: Option<Decimal>,
    pub invested_capital_per_share: Option<Decimal>,
    pub epv_per_share: Option<Decimal>,
    pub growth_value_per_share: Option<Decimal>,
    pub growth_allowed: bool,
    pub growth_reason: String,
    pub intrinsic_value_per_share: Option<Decimal>,
    pub lens: String,
    pub roic: Option<Decimal>,
    pub fcf_to_net_income: Option<Decimal>,
    pub epv_years: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub epv_cycle: Vec<EpvYearEvidence>,
    #[serde(default)]
    pub normalized_cycle_net_income: Option<Decimal>,
    #[serde(default)]
    pub normalized_cycle_distributable_cash: Option<Decimal>,
    pub margin_cap: Decimal,
    pub trigger_price: Option<Decimal>,
    pub price_to_value: Option<Decimal>,
    /// True when the current price still meets the full required margin under the value shock.
    pub survives_25pct_error: Option<bool>,
    #[serde(default)]
    pub stress_discount: Option<Decimal>,
    #[serde(default)]
    pub stressed_intrinsic_value_per_share: Option<Decimal>,
    #[serde(default)]
    pub stress_trigger_price: Option<Decimal>,
    #[serde(default)]
    pub reproduction_cost_per_share: Option<Decimal>,
    pub net_net: Option<bool>,
    /// Greenwald maintenance-CapEx estimate floored/cross-checked against D&A.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_maintenance_capex: Option<Decimal>,
    /// Deterministic Step 2 stress test: true when current_price <= 0.75 * intrinsic_value
    /// or a 25% EPV cut still clears the hurdle yield.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stress_test_25pct: Option<bool>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct AnchorResults {
    pub fcf_yield_hurdle: Option<Decimal>,
    pub fcf_yield_passes: Option<bool>,
    pub normalized_pe: Option<Decimal>,
    pub pe_limit_applied: Option<Decimal>,
    pub pe_passes: Option<bool>,
    pub ev_to_ebit: Option<Decimal>,
    pub ev_to_ebit_own_median: Option<Decimal>,
    #[serde(default)]
    pub ev_to_ebit_own_min: Option<Decimal>,
    #[serde(default)]
    pub ev_to_ebit_own_max: Option<Decimal>,
    #[serde(default)]
    pub ev_to_ebit_own_source: Option<String>,
    pub ev_to_ebit_own_years: usize,
    pub ev_to_ebit_peer_median: Option<Decimal>,
    pub ev_to_ebit_peers: usize,
    pub earnings_yield_spread: Option<Decimal>,
    pub earnings_yield_passes: Option<bool>,
    pub net_payout_positive: Option<bool>,
    #[serde(default)]
    pub net_payout_sustainable: Option<bool>,
    pub pe_times_pb: Option<Decimal>,
    pub pe_times_pb_applicable: bool,
    #[serde(default)]
    pub pe_times_pb_exemption: Option<String>,
    pub pe_times_pb_passes: Option<bool>,
    pub price_to_tangible_book: Option<Decimal>,
    pub return_on_tangible_equity: Option<Decimal>,
    /// True when SIC code (6000-6799, 4900-4999, 4000-4799) or sector group enables P/B ranking.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pb_ranking_enabled: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Alternatives {
    pub fcf_spread_over_ig: Option<Decimal>,
    pub fcf_spread_over_tbill: Option<Decimal>,
    pub fcf_spread_over_median_passer: Option<Decimal>,
    #[serde(default)]
    pub comparable_issuers: usize,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Trend {
    pub twelve_month_return: Option<Decimal>,
    pub bottom_fifth: Option<bool>,
    #[serde(default)]
    pub state: Option<TimingState>,
    #[serde(default)]
    pub stabilization_required: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TimingState {
    Confirmed,
    Weak,
    Unverified,
    WaitForStabilization,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct SecurityResult {
    pub ticker: String,
    pub issuer_id: String,
    pub name: String,
    pub sector_group: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exchange: Option<String>,
    pub status: F4Status,
    pub reasons: Vec<String>,
    pub price: Option<Decimal>,
    pub shares: Option<Decimal>,
    pub market_cap: Option<Decimal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub market_cap_tier: Option<crate::model::MarketCapTier>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub market_cap_lower_bound: Option<Decimal>,
    pub enterprise_value: Option<Decimal>,
    pub annual_years: usize,
    pub latest_fiscal_period: Option<String>,
    pub metrics: CheapnessMetrics,
    pub ranking: Ranking,
    pub fcf_gate: Gate,
    pub gates: ValueTrapGates,
    pub valuation: Valuation,
    pub anchors: AnchorResults,
    pub alternatives: Alternatives,
    pub trend: Trend,
    pub mispricing_signals: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mispricing_tags: Vec<MispricingCause>,
    pub caveats: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct ReviewItem {
    pub id: String,
    pub ticker: String,
    pub code: String,
    /// True when the status depends on the answer.
    pub blocking: bool,
    pub question: String,
    pub evidence: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct MarketContext {
    pub ig_yield: Option<Decimal>,
    pub ig_yield_date: Option<String>,
    pub treasury_10y: Option<Decimal>,
    pub treasury_10y_date: Option<String>,
    pub tbill_3m: Option<Decimal>,
    pub tbill_3m_date: Option<String>,
    pub universe_cape: Option<Decimal>,
    pub universe_cape_issuers: usize,
    pub owner_cape: Option<Decimal>,
    pub owner_cape_source: Option<String>,
    pub cape_used: Option<Decimal>,
    pub universe_earnings_yield: Option<Decimal>,
    #[serde(default)]
    pub verified_sp500_earnings_yield: Option<Decimal>,
    #[serde(default)]
    pub verified_sp500_earnings_yield_source: Option<String>,
    #[serde(default)]
    pub tbill_series: Option<String>,
    pub defensive: Option<bool>,
    pub defensive_reason: String,
    pub fcf_yield_hurdle: Option<Decimal>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cpi_bridged_months: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct F4Run {
    pub schema_version: u32,
    pub engine_version: String,
    pub snapshot_id: String,
    pub as_of: String,
    pub policy_hash: String,
    pub market: MarketContext,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roster_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roster_membership_complete: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum_ranked_issuers: Option<usize>,
    pub status_counts: BTreeMap<String, usize>,
    pub cash_recommendation: Option<String>,
    pub securities: Vec<SecurityResult>,
    pub review_items: Vec<ReviewItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<F4Context>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_timing_snapshot_id: Option<String>,
}

/// Owner-supplied market inputs that the snapshot does not carry.
#[derive(Clone, Debug, Default)]
pub struct OwnerInputs {
    pub cape: Option<Decimal>,
    pub cape_source: Option<String>,
}

// ---------------------------------------------------------------------------
// Decimal helpers (checked; never panic)
// ---------------------------------------------------------------------------

fn add(a: Decimal, b: Decimal) -> Option<Decimal> {
    a.checked_add(b)
}
fn sub(a: Decimal, b: Decimal) -> Option<Decimal> {
    a.checked_sub(b)
}
fn mul(a: Decimal, b: Decimal) -> Option<Decimal> {
    a.checked_mul(b)
}
fn div(a: Decimal, b: Decimal) -> Option<Decimal> {
    if b.is_zero() { None } else { a.checked_div(b) }
}
fn pct(value: Decimal) -> Decimal {
    // FRED quotes yields in percent.
    value
        .checked_div(Decimal::ONE_HUNDRED)
        .unwrap_or(Decimal::ZERO)
}
fn mean(values: &[Decimal]) -> Option<Decimal> {
    if values.is_empty() {
        return None;
    }
    let mut total = Decimal::ZERO;
    for value in values {
        total = total.checked_add(*value)?;
    }
    div(total, Decimal::from(values.len()))
}
fn median(values: &[Decimal]) -> Option<Decimal> {
    let mut sorted = values.to_vec();
    sorted.sort();
    let count = sorted.len();
    if count == 0 {
        return None;
    }
    let middle = count.checked_div(2)?;
    if count.checked_rem(2)? == 1 {
        sorted.get(middle).copied()
    } else {
        let low = sorted.get(middle.checked_sub(1)?)?;
        let high = sorted.get(middle)?;
        div(add(*low, *high)?, Decimal::TWO)
    }
}
fn ceil_count(count: usize, fraction: Decimal) -> usize {
    mul(Decimal::from(count), fraction)
        .map(|value| value.ceil())
        .and_then(|value| value.to_usize())
        .unwrap_or(0)
}
fn yield_text(value: Option<Decimal>) -> String {
    value.map_or_else(|| "unavailable".into(), |v| format!("{}%", v.round_dp(2)))
}
fn fmt(value: Option<Decimal>) -> String {
    value.map_or_else(|| "n/a".into(), |value| value.round_dp(4).to_string())
}

// ---------------------------------------------------------------------------
// Per-issuer inputs
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
struct Year {
    period_end: String,
    /// Splits on or before this date are already reflected in the reported
    /// share count: the filing date for SEC records (a 10-K restates shares
    /// for splits between year-end and filing), the period end otherwise.
    share_basis_date: String,
    revenue: Option<Decimal>,
    operating_income: Option<Decimal>,
    net_income: Option<Decimal>,
    common_net_income: Option<Decimal>,
    shares: Option<Decimal>,
    diluted_eps: Option<Decimal>,
    cash_interest: Option<Decimal>,
    cash: Option<Decimal>,
    short_investments: Option<Decimal>,
    debt: Option<Decimal>,
    leases: Option<Decimal>,
    leases_outside_debt: Option<Decimal>,
    minority: Option<Decimal>,
    preferred: Option<Decimal>,
    equity: Option<Decimal>,
    goodwill: Option<Decimal>,
    intangibles: Option<Decimal>,
    current_assets: Option<Decimal>,
    liabilities: Option<Decimal>,
    total_assets: Option<Decimal>,
    depreciation: Option<Decimal>,
    /// Positive magnitude of capital spending.
    capex: Option<Decimal>,
    acquisition_share_consideration: Option<Decimal>,
    operating_cash_flow: Option<Decimal>,
    continuing_operating_cash_flow: Option<Decimal>,
    discontinued_operating_cash_flow: Option<Decimal>,
    continuing_net_income: Option<Decimal>,
    discontinued_net_income: Option<Decimal>,
    continuing_capex: Option<Decimal>,
    continuing_cash_scope_conflict: bool,
    dividends: Option<Decimal>,
    buybacks: Option<Decimal>,
    issuance: Option<Decimal>,
    current_balance: Option<crate::model::SecCurrentBalance>,
    verified_current_claims: Option<Decimal>,
}

impl Year {
    fn fcf(&self) -> Option<Decimal> {
        sub(self.operating_cash_flow?, self.capex?)
    }

    fn scoped_operating_cash_flow(&self, continuing: bool) -> Option<Decimal> {
        if continuing {
            self.continuing_operating_cash_flow
                .filter(|_| !self.continuing_cash_scope_conflict)
        } else {
            self.operating_cash_flow
        }
    }
}

fn field(record: &BTreeMap<String, Observation>, names: &[&str]) -> Option<Decimal> {
    names
        .iter()
        .find_map(|name| record.get(*name).and_then(Observation::amount))
}

fn magnitude(value: Option<Decimal>) -> Option<Decimal> {
    value.map(|amount| amount.abs())
}

fn years_for(issuer: &Issuer, basis: Option<&FinancialBasis>) -> Vec<Year> {
    let records: Vec<_> = if basis == Some(&FinancialBasis::SecCompanyFacts) {
        issuer
            .sec_annuals
            .iter()
            .filter_map(|record| {
                let annual = record.as_annual_record().or_else(|| {
                    // The exact period is usable even when fiscal labels were absent.
                    let mut dated = record.clone();
                    dated.fiscal_year = record.period_end.get(..4)?.parse().ok();
                    dated.as_annual_record()
                })?;
                Some((
                    annual,
                    Some(record.filing_date.clone()),
                    record.current_balance.clone(),
                    [
                        "continuingOperatingCashFlow",
                        "continuingCapitalExpenditure",
                    ]
                    .iter()
                    .any(|key| {
                        record
                            .fields
                            .get(*key)
                            .is_some_and(|fact| fact.state == SecFactState::Conflict)
                    }),
                ))
            })
            .collect()
    } else {
        issuer
            .annuals
            .iter()
            .cloned()
            .map(|annual| (annual, None, None, false))
            .collect()
    };
    let mut by_year = BTreeMap::new();
    for (record, filed, current_balance, continuing_cash_scope_conflict) in records {
        if record.currency != "USD" {
            continue;
        }
        let fields = &record.fields;
        let year = Year {
            period_end: record.period_end.clone(),
            share_basis_date: match filed {
                Some(date) if date.as_str() >= record.period_end.as_str() => date,
                _ => record.period_end.clone(),
            },
            revenue: field(fields, &["revenue"]),
            operating_income: field(fields, &["operatingIncome"]),
            net_income: field(fields, &["netIncome"]),
            common_net_income: field(fields, &["commonNetIncome"]),
            shares: field(fields, &["weightedAverageShsOutDil"]),
            diluted_eps: field(
                fields,
                &[
                    "earningsPerShareDiluted",
                    "dilutedEarningsPerShare",
                    "epsDiluted",
                ],
            ),
            cash_interest: {
                let debt = field(fields, &["totalDebt"]);
                let leases = field(fields, &["capitalLeaseObligations"]);
                let leases_outside_debt = field(fields, &["financeLeasesOutsideDebt"]);
                let interest_expense = field(fields, &["interestExpense"]);
                field(fields, &["interestPaid"])
                    .filter(|value| *value >= Decimal::ZERO)
                    .or_else(|| {
                        (debt == Some(Decimal::ZERO)
                            && leases.is_none_or(|value| value.is_zero())
                            && leases_outside_debt.is_none_or(|value| value.is_zero())
                            && interest_expense.is_none_or(|value| value.is_zero()))
                        .then_some(Decimal::ZERO)
                    })
            },
            cash: field(fields, &["cashAndCashEquivalents"]),
            short_investments: field(fields, &["shortTermInvestments"]),
            debt: field(fields, &["totalDebt"]),
            leases: field(fields, &["capitalLeaseObligations"]),
            leases_outside_debt: field(fields, &["financeLeasesOutsideDebt"]),
            minority: field(fields, &["minorityInterest"]),
            preferred: field(fields, &["preferredStock"]),
            equity: field(fields, &["totalStockholdersEquity"]),
            goodwill: field(fields, &["goodwill"]),
            intangibles: field(fields, &["intangibleAssets"]),
            current_assets: field(fields, &["totalCurrentAssets"]),
            liabilities: field(fields, &["totalLiabilities"]),
            total_assets: field(fields, &["totalAssets"]),
            depreciation: magnitude(field(fields, &["depreciationAndAmortization"])),
            capex: magnitude(field(fields, &["capitalExpenditure"])),
            acquisition_share_consideration: field(
                fields,
                &["stockConsiderationForBusinessAcquisitions"],
            )
            .filter(|amount| *amount >= Decimal::ZERO),
            operating_cash_flow: field(fields, &["operatingCashFlow"]),
            continuing_operating_cash_flow: field(fields, &["continuingOperatingCashFlow"]),
            discontinued_operating_cash_flow: field(fields, &["discontinuedOperatingCashFlow"]),
            continuing_net_income: field(fields, &["continuingNetIncome"]),
            discontinued_net_income: field(fields, &["discontinuedNetIncome"]),
            continuing_capex: magnitude(field(fields, &["continuingCapitalExpenditure"])),
            continuing_cash_scope_conflict,
            dividends: magnitude(field(fields, &["dividendPayments", "dividendsPaid"])),
            buybacks: magnitude(field(
                fields,
                &["shareRepurchasePayments", "commonStockRepurchased"],
            )),
            issuance: magnitude(field(
                fields,
                &["shareIssuanceProceeds", "commonStockIssued"],
            )),
            current_balance,
            verified_current_claims: None,
        };
        by_year
            .entry(record.period_end)
            .and_modify(|prior: &mut Year| {
                if year.share_basis_date > prior.share_basis_date {
                    *prior = year.clone();
                }
            })
            .or_insert(year);
    }
    let mut years: Vec<Year> = by_year.into_values().collect();
    let excess = years.len().saturating_sub(MAX_YEARS);
    years.drain(..excess);
    years
}

/// Product of split ratios with a date strictly after `after` and on or
/// before `through`. Returns `None` when a ratio is unreadable.
fn split_factor(security: &Security, after: &str, through: &str) -> Option<Decimal> {
    if after > through {
        return None;
    }
    security
        .splits
        .iter()
        .filter(|split| split.date.as_str() > after && split.date.as_str() <= through)
        .try_fold(Decimal::ONE, |factor, split| {
            let numerator = split
                .numerator
                .amount()
                .filter(|value| *value > Decimal::ZERO)?;
            let denominator = split
                .denominator
                .amount()
                .filter(|value| *value > Decimal::ZERO)?;
            mul(factor, div(numerator, denominator)?)
        })
}

/// Sector group from an SEC SIC label (`SIC dddd Name`). Balance-sheet
/// businesses are kept out of the free-cash-flow ranking.
fn sic_group(industry: Option<&str>) -> Option<&'static str> {
    let code: u32 = industry?.strip_prefix("SIC ")?.get(..4)?.parse().ok()?;
    match code {
        6020..=6036 => Some("bank"),
        6310..=6399 => Some("insurer"),
        6798 => Some("equity_reit"),
        6100..=6299 => Some("classification_required"),
        _ => None,
    }
}

enum SplitCheck {
    Agrees,
    Disagrees(String),
    Unavailable,
}

/// Ratios of raw to split-adjusted closes cancel splits outside their
/// bracket. Compare with recorded events over that same bracket.
fn split_cross_check(
    security: &Security,
    basis_date: &str,
    price_date: &str,
    as_of: &str,
) -> SplitCheck {
    let Some(history) = security.price_history.as_ref().filter(|h| h.complete) else {
        return SplitCheck::Unavailable;
    };
    let previous = basis_date
        .get(..7)
        .and_then(month_index)
        .and_then(|index| index.checked_sub(1))
        .and_then(month_label);
    let Some(previous) = previous else {
        return SplitCheck::Unavailable;
    };
    let ratio_at = |month: &str| -> Option<Decimal> {
        let find = |bars: &[crate::model::MonthlyClose]| {
            bars.iter()
                .find(|bar| bar.month == month)
                .map(|bar| bar.close)
                .filter(|close| *close > Decimal::ZERO)
        };
        div(
            find(&history.raw_monthly)?,
            find(&history.split_adjusted_monthly)?,
        )
    };
    let Some(previous_session) = month_last_session(&previous) else {
        return SplitCheck::Unavailable;
    };
    let daily = (security.price_date.as_deref() == Some(price_date))
        .then_some(())
        .and_then(|()| {
            history
                .daily_endpoints
                .iter()
                .find(|close| close.date == price_date)
        })
        .filter(|close| {
            close.split_adjusted_close > Decimal::ZERO
                && history.payload_hashes.contains(&close.payload_hash)
        })
        .and_then(|close| div(usd_price(security)?, close.split_adjusted_close))
        .map(|ratio| (ratio, price_date.to_owned()));
    let endpoint = daily.or_else(|| {
        let current = price_date.get(..7)?;
        let last_session = month_last_session(current)?;
        if last_session.as_str() > as_of {
            return None;
        }
        Some((ratio_at(current)?, last_session))
    });
    let Some((endpoint_ratio, endpoint_date)) = endpoint else {
        return SplitCheck::Unavailable;
    };
    let Some(implied) = ratio_at(&previous).and_then(|earlier| div(earlier, endpoint_ratio)) else {
        return SplitCheck::Unavailable;
    };
    let Some(recorded) = split_factor(security, &previous_session, &endpoint_date) else {
        return SplitCheck::Disagrees("a recorded split ratio is unreadable".into());
    };
    let tolerance = Decimal::new(2, 2);
    let close_enough = div(implied, recorded)
        .and_then(|ratio| sub(ratio, Decimal::ONE))
        .is_some_and(|gap| gap.abs() <= tolerance);
    if close_enough {
        SplitCheck::Agrees
    } else {
        SplitCheck::Disagrees(format!(
            "split records disagree: split-adjusted prices imply {}x from {previous_session} to {endpoint_date}, recorded split events give {}x",
            implied.round_dp(4),
            recorded.round_dp(4)
        ))
    }
}

fn month_last_session(month: &str) -> Option<String> {
    let next_month = month_label(month_index(month)?.checked_add(1)?)?;
    crate::calendar::last_session_before(&format!("{next_month}-01")).ok()
}

fn month_label(index: i32) -> Option<String> {
    let year = index.checked_div(12)?;
    let month = index.checked_rem(12)?.checked_add(1)?;
    Some(format!("{year:04}-{month:02}"))
}

fn usd_price(security: &Security) -> Option<Decimal> {
    match &security.price {
        Observation::Value { amount, provenance }
            if provenance.unit == "USD_per_share" && *amount > Decimal::ZERO =>
        {
            Some(*amount)
        }
        _ => None,
    }
}

fn dated_price(
    security: &Security,
    as_of: &str,
    max_age: u32,
) -> std::result::Result<Decimal, String> {
    let date = security
        .price_date
        .as_deref()
        .ok_or_else(|| "verified price date is missing".to_owned())?;
    let price_age = crate::calendar::price_age(date, as_of)
        .map_err(|error| format!("price date cannot be used: {error}"))?;
    if price_age > max_age {
        return Err(format!(
            "price is {price_age} market sessions old; maximum age is {max_age}"
        ));
    }
    usd_price(security).ok_or_else(|| "positive verified USD close is missing".to_owned())
}

fn month_index(month: &str) -> Option<i32> {
    let (year, month) = month.split_once('-')?;
    let year: i32 = year.parse().ok()?;
    let month: i32 = month.get(..2)?.parse().ok()?;
    year.checked_mul(12)?.checked_add(month.checked_sub(1)?)
}

fn latest_macro(snapshot: &Snapshot, id: &str, max_age: u32) -> (Option<Decimal>, Option<String>) {
    snapshot
        .macro_series
        .iter()
        .find(|series| series.series_id == id)
        .and_then(|series| {
            series
                .observations
                .iter()
                .filter(|item| item.date.as_str() <= snapshot.as_of.as_str())
                .filter_map(|item| match &item.value {
                    Observation::Value { amount, provenance } if provenance.unit == "percent" => {
                        Some((item.date.as_str(), *amount))
                    }
                    _ => None,
                })
                .max_by_key(|(date, _)| *date)
        })
        .map_or((None, None), |(date, amount)| {
            let usable =
                crate::calendar::price_age(date, &snapshot.as_of).is_ok_and(|age| age <= max_age);
            (usable.then_some(amount), Some(date.to_owned()))
        })
}

fn latest_macro_ratio(
    snapshot: &Snapshot,
    id: &str,
    max_calendar_days: i32,
) -> Option<(Decimal, String, String)> {
    let (date, amount, hash) = snapshot
        .macro_series
        .iter()
        .find(|series| series.series_id == id)
        .and_then(|series| {
            series
                .observations
                .iter()
                .filter(|item| item.date.as_str() <= snapshot.as_of.as_str())
                .filter_map(|item| match &item.value {
                    Observation::Value { amount, provenance } if provenance.unit == "ratio" => {
                        Some((
                            item.date.as_str(),
                            *amount,
                            provenance.payload_hash.as_str(),
                        ))
                    }
                    _ => None,
                })
                .max_by_key(|(date, _, _)| *date)
        })?;
    let age = date_days(date, &snapshot.as_of)?;
    (age <= max_calendar_days).then(|| {
        (
            amount,
            date.to_owned(),
            format!("macro_series:{id}@{date} ({hash})"),
        )
    })
}

fn parse_year_month(date: &str) -> Option<(i32, u8)> {
    let year = date.get(..4)?.parse::<i32>().ok()?;
    let month = date.get(5..7)?.parse::<u8>().ok()?;
    (1..=12).contains(&month).then_some((year, month))
}

/// Precomputed 12-month trailing CPI averages for one snapshot.
pub(super) struct CpiTable {
    latest_mean: Option<Decimal>,
    trailing_12m: BTreeMap<(i32, u8), Decimal>,
    bridged_months: Vec<String>,
}

impl CpiTable {
    fn build(snapshot: &Snapshot, series_id: &str) -> Self {
        let empty = Self {
            latest_mean: None,
            trailing_12m: BTreeMap::new(),
            bridged_months: Vec::new(),
        };
        let Some(series) = snapshot
            .macro_series
            .iter()
            .find(|series| series.series_id == series_id)
        else {
            return empty;
        };
        let mut monthly: BTreeMap<(i32, u8), (&str, Decimal)> = BTreeMap::new();
        for item in &series.observations {
            if item.date.as_str() > snapshot.as_of.as_str() {
                continue;
            }
            let Observation::Value { amount, provenance } = &item.value else {
                continue;
            };
            if *amount <= Decimal::ZERO || provenance.unit != "index_1982_1984_100" {
                continue;
            }
            let Some(ym) = parse_year_month(&item.date) else {
                continue;
            };
            monthly
                .entry(ym)
                .and_modify(|existing| {
                    if item.date.as_str() >= existing.0 {
                        *existing = (item.date.as_str(), *amount);
                    }
                })
                .or_insert((item.date.as_str(), *amount));
        }
        let Some((&latest_ym, &(latest_date, _))) = monthly.iter().next_back() else {
            return empty;
        };
        if date_days(latest_date, &snapshot.as_of).is_none_or(|days| days > 90) {
            return empty;
        }
        let observed: Vec<((i32, u8), i32, Decimal)> = monthly
            .into_iter()
            .filter_map(|((y, m), (_, amount))| {
                let ordinal = y.checked_mul(12)?.checked_add(i32::from(m))?;
                Some(((y, m), ordinal, amount))
            })
            .collect();
        let (entries, bridged_months) = bridge_single_missing_months(observed);
        let mut trailing_12m = BTreeMap::new();
        let twelve = Decimal::from(12);
        for window in entries.windows(12) {
            let (Some(first), Some(last)) = (window.first(), window.last()) else {
                continue;
            };
            if last.1.checked_sub(first.1) != Some(11) {
                continue;
            }
            if let Some(total) = window
                .iter()
                .try_fold(Decimal::ZERO, |acc, (_, _, amount)| {
                    acc.checked_add(*amount)
                })
                && let Some(avg) = div(total, twelve)
            {
                trailing_12m.insert(last.0, avg);
            }
        }
        let latest_mean = trailing_12m.get(&latest_ym).copied();
        Self {
            latest_mean,
            trailing_12m,
            bridged_months,
        }
    }

    pub(super) fn bridged_months(&self) -> &[String] {
        &self.bridged_months
    }

    pub(super) fn factor(&self, period_end: &str) -> Option<Decimal> {
        let latest = self.latest_mean?;
        let ym = parse_year_month(period_end)?;
        let then = self.trailing_12m.get(&ym).copied()?;
        div(latest, then)
    }
}

type CpiMonth = ((i32, u8), i32, Decimal);

/// BLS published no index for a month when collection was suspended, so the
/// 12 consecutive months a trailing average needs do not exist. An isolated
/// missing month is rebuilt as the mean of its two neighbours and reported;
/// gaps of two or more months stay missing.
fn bridge_single_missing_months(observed: Vec<CpiMonth>) -> (Vec<CpiMonth>, Vec<String>) {
    let mut entries = Vec::with_capacity(observed.len());
    let mut bridged = Vec::new();
    let mut previous: Option<CpiMonth> = None;
    for current in observed {
        if let Some(before) = previous
            && current.1.checked_sub(before.1) == Some(2)
            && let Some(sum) = before.2.checked_add(current.2)
            && let Some(mid) = div(sum, Decimal::from(2))
            && let Some(ordinal) = before.1.checked_add(1)
        {
            let month = if before.0.1 == 12 {
                (before.0.0.saturating_add(1), 1)
            } else {
                (before.0.0, before.0.1.saturating_add(1))
            };
            bridged.push(format!("{:04}-{:02}", month.0, month.1));
            entries.push((month, ordinal, mid));
        }
        entries.push(current);
        previous = Some(current);
    }
    (entries, bridged)
}

fn date_days(earlier: &str, later: &str) -> Option<i32> {
    let first = review::parse_date(earlier)?.to_julian_day();
    let last = review::parse_date(later)?.to_julian_day();
    last.checked_sub(first).filter(|days| *days >= 0)
}

fn consecutive_years(years: &[Year]) -> bool {
    years.windows(2).all(|pair| match pair {
        [earlier, later] => consecutive_periods(&earlier.period_end, &later.period_end),
        _ => false,
    })
}

fn latest_consecutive(years: &[Year], count: usize) -> Option<&[Year]> {
    let window = years.get(years.len().checked_sub(count)?..)?;
    consecutive_years(window).then_some(window)
}

// ---------------------------------------------------------------------------
// Per-security work state
// ---------------------------------------------------------------------------

struct Work<'a> {
    security: &'a Security,
    issuer: &'a Issuer,
    group: String,
    years: Vec<Year>,
    /// Representative listing for issuer-level ranks (first ticker of the issuer).
    representative: bool,
    fixture: bool,
    as_of: &'a str,
    annual_basis_current: bool,
    result: SecurityResult,
    cash_profitability: Option<Decimal>,
    accruals: Option<Decimal>,
    asset_growth: Option<Decimal>,
    real_net_income_avg: Option<Decimal>,
    real_net_income_years: usize,
    latest_net_income: Option<Decimal>,
    net_payout_sustainable: Option<bool>,
    definitive_cash_profitability_failure: Option<String>,
    definitive_accruals_failure: Option<String>,
    /// Inputs whose absence or disagreement makes any verdict unreliable.
    blocking_data: Vec<String>,
}

/// Run Filter 4 with research pending wherever verified owner evidence is absent.
pub fn evaluate(
    snapshot: &Snapshot,
    snapshot_id: &str,
    policy: &Policy,
    policy_hash: &str,
    owner: &OwnerInputs,
) -> Result<F4Run> {
    evaluate_weekly(
        snapshot,
        snapshot_id,
        policy,
        policy_hash,
        owner,
        None,
        None,
    )
}

/// Bind verified owner evidence to this exact snapshot and effective policy.
pub fn evaluate_with_context(
    snapshot: &Snapshot,
    snapshot_id: &str,
    policy: &Policy,
    policy_hash: &str,
    owner: &OwnerInputs,
    context: &F4Context,
) -> Result<F4Run> {
    evaluate_weekly(
        snapshot,
        snapshot_id,
        policy,
        policy_hash,
        owner,
        Some(context),
        None,
    )
}

/// Evaluate a weekly run with an optional prior timing record.
pub fn evaluate_weekly(
    snapshot: &Snapshot,
    snapshot_id: &str,
    policy: &Policy,
    policy_hash: &str,
    owner: &OwnerInputs,
    context: Option<&F4Context>,
    prior: Option<&F4Run>,
) -> Result<F4Run> {
    policy.validate_filter4()?;
    if snapshot.securities.len() > crate::model::MAX_SECURITIES {
        return Err(Error::Limit("filter 4 security count".into()));
    }
    let no_reviews = BTreeMap::new();
    let absent = VerifiedSecurity::default();
    if let Some(context) = context {
        context.validate(snapshot, snapshot_id, policy_hash)?;
    }
    let reviews = context.map_or(&no_reviews, |input| &input.securities);
    if prior.is_some_and(|run| {
        run.schema_version != F4_SCHEMA_VERSION
            || run.policy_hash != policy_hash
            || run.as_of > snapshot.as_of
            || (run.as_of == snapshot.as_of && run.snapshot_id != snapshot_id)
    }) {
        return Err(Error::Invalid("Prior Filter 4 timing requires the current report schema and policy and cannot be from a future capture".into()));
    }
    let cpi_table = CpiTable::build(snapshot, &policy.data.cpi_series);
    let mut work = measure_universe(snapshot, policy, reviews, &cpi_table)?;
    let mut market = market_context(snapshot, policy, owner, context, &work);
    market.cpi_bridged_months = cpi_table.bridged_months().to_vec();
    rank_universe(&mut work, policy);
    comparisons::peer_ev_ebit(&mut work);
    let mut review_items = Vec::new();
    for item in &mut work {
        let evidence = reviews
            .get(&item.result.ticker)
            .map_or(&absent, |input| input);
        decision::finish(
            item,
            snapshot,
            policy,
            &market,
            evidence,
            &cpi_table,
            &mut review_items,
        );
        if item.result.valuation.intrinsic_value_per_share.is_none() {
            let prev = &item.result.anchors;
            item.result.anchors = AnchorResults {
                ev_to_ebit: prev.ev_to_ebit,
                ev_to_ebit_peers: prev.ev_to_ebit_peers,
                ev_to_ebit_peer_median: prev.ev_to_ebit_peer_median,
                pb_ranking_enabled: issuer_pb_enabled(item),
                ..AnchorResults::default()
            };
        }
    }
    comparisons::compare_alternatives(&mut work, &market, reviews, &mut review_items);
    timing::trend_ranks(&mut work, policy, snapshot, reviews, prior);
    decision::enrich_mispricing_pretags(&mut work, snapshot, policy, &mut review_items);
    review_items.sort();
    review_items.dedup_by(|a, b| a.id == b.id);
    let status_counts = work.iter().fold(BTreeMap::new(), |mut counts, item| {
        let entry = counts
            .entry(item.result.status.label().to_owned())
            .or_insert(0_usize);
        *entry = entry.saturating_add(1);
        counts
    });
    Ok(F4Run {
        schema_version: F4_SCHEMA_VERSION,
        engine_version: crate::ENGINE_VERSION.into(),
        snapshot_id: snapshot_id.into(),
        as_of: snapshot.as_of.clone(),
        policy_hash: policy_hash.into(),
        roster_source: Some(snapshot.universe.source.clone()),
        roster_membership_complete: Some(snapshot.universe.membership_complete),
        minimum_ranked_issuers: Some(policy.filter4.min_universe_for_ranking),
        cash_recommendation: cash_context(&work, &market, snapshot.universe.membership_complete),
        market,
        status_counts,
        securities: work.into_iter().map(|item| item.result).collect(),
        review_items,
        context: context.cloned(),
        prior_timing_snapshot_id: prior.map(|run| run.snapshot_id.clone()),
    })
}

fn measure_universe<'a>(
    snapshot: &'a Snapshot,
    policy: &Policy,
    reviews: &BTreeMap<String, VerifiedSecurity>,
    cpi_table: &CpiTable,
) -> Result<Vec<Work<'a>>> {
    let issuers: BTreeMap<&str, &Issuer> = snapshot
        .issuers
        .iter()
        .map(|issuer| (issuer.id.as_str(), issuer))
        .collect();
    let gap_index: BTreeSet<(&str, &str)> = snapshot
        .gaps
        .iter()
        .filter_map(|gap| Some((gap.code.as_str(), gap.subject.as_deref()?)))
        .collect();
    let mut listings_by_issuer: BTreeMap<&str, Vec<&Security>> = BTreeMap::new();
    let mut securities: Vec<&Security> = snapshot.securities.iter().collect();
    securities.sort_unstable_by(|a, b| a.ticker.cmp(&b.ticker));
    for security in &securities {
        listings_by_issuer
            .entry(&security.issuer_id)
            .or_default()
            .push(security);
    }
    securities
        .into_iter()
        .map(|security| {
            let Some(issuer) = issuers.get(security.issuer_id.as_str()).copied() else {
                return Err(Error::Integrity(format!(
                    "security {} has no issuer",
                    security.ticker
                )));
            };
            let Some(listings) = listings_by_issuer.get(issuer.id.as_str()) else {
                return Err(Error::Integrity(format!(
                    "issuer {} has no listing",
                    issuer.id
                )));
            };
            let group = policy
                .sector_group(&issuer.id, issuer.industry.as_deref())
                .or_else(|| sic_group(issuer.industry.as_deref()))
                .map_or_else(|| "standard".into(), str::to_owned);
            let mut years = years_for(issuer, snapshot.financial_basis.as_ref());
            if let Some((year, approved)) = years
                .iter_mut()
                .rev()
                .find(|year| {
                    year.period_end <= year.share_basis_date
                        && year.share_basis_date <= snapshot.as_of
                })
                .zip(
                    reviews
                        .get(&security.ticker)
                        .and_then(|item| item.current_claims.as_ref()),
                )
            {
                year.verified_current_claims = approved.value.net_claims(&snapshot.as_of);
            }
            Ok(measure(
                snapshot, policy, security, issuer, group, years, listings, &gap_index, cpi_table,
            ))
        })
        .collect()
}

fn market_context(
    snapshot: &Snapshot,
    policy: &Policy,
    owner: &OwnerInputs,
    context: Option<&F4Context>,
    work: &[Work<'_>],
) -> MarketContext {
    let p = &policy.filter4;
    let max_age = policy.data.oldest_price_trading_days;
    let (ig_yield, ig_yield_date) = latest_macro(snapshot, "BAMLC0A0CMEY", max_age);
    let (treasury_10y, treasury_10y_date) = latest_macro(snapshot, "DGS10", max_age);
    let (dgs3mo, dgs3mo_date) = latest_macro(snapshot, "DGS3MO", max_age);
    let (dtb3, dtb3_date) = latest_macro(snapshot, "DTB3", max_age);
    let (tbill_3m, tbill_3m_date, tbill_series) = if dgs3mo.is_some() {
        (dgs3mo, dgs3mo_date, Some("DGS3MO".into()))
    } else if dtb3.is_some() {
        (dtb3, dtb3_date, Some("DTB3".into()))
    } else if dgs3mo_date.is_some() {
        (None, dgs3mo_date, Some("DGS3MO".into()))
    } else if dtb3_date.is_some() {
        (None, dtb3_date, Some("DTB3".into()))
    } else {
        (None, None, Some("DGS3MO".into()))
    };
    let verified = context.map(|context| &context.market);
    let cape = verified.and_then(|market| market.cape.as_ref());
    let sp500 = verified.and_then(|market| market.sp500_earnings_yield.as_ref());
    let auto_cape = cape
        .is_none()
        .then(|| latest_macro_ratio(snapshot, "SHILLER_CAPE", 90))
        .flatten();
    let auto_sp500 = sp500
        .is_none()
        .then(|| latest_macro_ratio(snapshot, "SP500_EARNINGS_YIELD", 90))
        .flatten();
    let cape_used = cape
        .map(|input| input.value)
        .or_else(|| auto_cape.as_ref().map(|(value, _, _)| *value));
    let sp500_yield = sp500
        .map(|input| input.value)
        .or_else(|| auto_sp500.as_ref().map(|(value, _, _)| *value));
    let ten_year = treasury_10y.map(pct);
    let defensive = {
        let tri = |flag: Option<bool>| match flag {
            None => crate::kernel::TRI_ABSENT,
            Some(false) => crate::kernel::TRI_FALSE,
            Some(true) => crate::kernel::TRI_TRUE,
        };
        let cape_trigger = cape_used.map(|cape| cape > p.defensive_cape);
        let yield_trigger = sp500_yield
            .zip(ten_year)
            .map(|(earnings, treasury)| earnings < treasury);
        match crate::kernel::defensive_market_state(tri(cape_trigger), tri(yield_trigger)) {
            crate::kernel::MARKET_DEFENSIVE => Some(true),
            crate::kernel::MARKET_NON_DEFENSIVE => Some(false),
            _ => None,
        }
    };
    let (universe_cape, universe_earnings_yield, universe_cape_issuers) =
        universe_proxies(work, policy);
    MarketContext {
        ig_yield,
        ig_yield_date,
        treasury_10y,
        treasury_10y_date,
        tbill_3m,
        tbill_3m_date,
        universe_cape,
        universe_cape_issuers,
        cape_used,
        owner_cape: cape_used.or(owner.cape),
        owner_cape_source: cape
            .map(|input| input.reference.clone())
            .or_else(|| auto_cape.map(|(_, _, source)| source))
            .or_else(|| owner.cape_source.clone()),
        universe_earnings_yield,
        verified_sp500_earnings_yield: sp500_yield,
        verified_sp500_earnings_yield_source: sp500
            .map(|input| input.reference.clone())
            .or_else(|| auto_sp500.map(|(_, _, source)| source)),
        tbill_series,
        defensive,
        defensive_reason: format!(
            "Verified CAPE {} vs limit {}; verified S&P 500 earnings yield {} vs 10-year Treasury {}",
            fmt(cape_used),
            p.defensive_cape,
            fmt(sp500_yield),
            fmt(ten_year)
        ),
        fcf_yield_hurdle: crate::sources::macro_valuation::compute_fcf_yield_hurdle(ig_yield, p)
            .ok()
            .flatten(),
        cpi_bridged_months: Vec::new(),
    }
}

fn universe_proxies(
    work: &[Work<'_>],
    policy: &Policy,
) -> (Option<Decimal>, Option<Decimal>, usize) {
    let mut total = (Decimal::ZERO, Decimal::ZERO, Decimal::ZERO, 0_usize);
    for item in work.iter().filter(|item| {
        item.representative
            && item.blocking_data.is_empty()
            && item.real_net_income_years == MAX_YEARS
    }) {
        if let Some(((cap, avg), latest)) = item
            .result
            .market_cap
            .zip(item.real_net_income_avg)
            .zip(item.latest_net_income)
            && let Some(((cap, avg), latest)) = add(total.0, cap)
                .zip(add(total.1, avg))
                .zip(add(total.2, latest))
        {
            total = (cap, avg, latest, total.3.saturating_add(1));
        }
    }
    if total.3 < policy.filter4.min_universe_for_ranking {
        return (None, None, total.3);
    }
    (
        div(total.0, total.1).filter(|ratio| *ratio > Decimal::ZERO),
        div(total.2, total.0),
        total.3,
    )
}

fn cash_context(
    work: &[Work<'_>],
    market: &MarketContext,
    membership_complete: bool,
) -> Option<String> {
    let completed_without_candidate = membership_complete
        && !work.is_empty()
        && work.iter().all(|item| {
            matches!(
                item.result.status,
                F4Status::AnchorFailed
                    | F4Status::ValueTrap
                    | F4Status::ScreenedOut
                    | F4Status::WatchPrice
            )
        });
    if !completed_without_candidate || market.tbill_3m.is_none() || market.ig_yield.is_none() {
        return None;
    }
    Some(format!(
        "No reviewed candidate qualifies at the captured closes. The framework allows cash or a Treasury-bill ladder. Three-month Treasury {} and investment-grade bonds {}.",
        yield_text(market.tbill_3m),
        yield_text(market.ig_yield)
    ))
}

fn empty_result(security: &Security, issuer: &Issuer, group: &str) -> SecurityResult {
    let missing = || Gate::Missing("not evaluated".into());
    SecurityResult {
        ticker: security.ticker.clone(),
        issuer_id: issuer.id.clone(),
        name: issuer.name.clone(),
        sector_group: group.into(),
        exchange: security.exchange.clone(),
        status: F4Status::DataIncomplete,
        reasons: Vec::new(),
        price: None,
        shares: None,
        market_cap: None,
        market_cap_tier: None,
        market_cap_lower_bound: None,
        enterprise_value: None,
        annual_years: 0,
        latest_fiscal_period: None,
        metrics: CheapnessMetrics::default(),
        ranking: Ranking::default(),
        fcf_gate: missing(),
        gates: ValueTrapGates {
            cash_profitability: missing(),
            cash_conversion: missing(),
            accruals: missing(),
            dilution: missing(),
            asset_growth: missing(),
        },
        valuation: Valuation::default(),
        anchors: AnchorResults::default(),
        alternatives: Alternatives::default(),
        trend: Trend::default(),
        mispricing_signals: Vec::new(),
        mispricing_tags: Vec::new(),
        caveats: Vec::new(),
    }
}

/// Per-security measures that need no universe context.
fn latest_indexed_annual<'a>(issuer: &'a Issuer, as_of: &str) -> Option<&'a str> {
    issuer
        .filings
        .iter()
        .filter(|filing| filing.filing_date.as_str() <= as_of)
        .filter(|filing| {
            matches!(
                filing.form.as_str(),
                "10-K" | "10-K/A" | "20-F" | "20-F/A" | "40-F" | "40-F/A"
            )
        })
        .filter_map(|filing| filing.report_date.as_deref())
        .filter(|period| *period <= as_of)
        .max()
}

fn scale_conflicts(value: Decimal, reference: Decimal, bound: u32) -> bool {
    let value = value.abs();
    let reference = reference.abs();
    let bound = Decimal::from(bound);
    value > Decimal::ZERO
        && reference > Decimal::ZERO
        && div(value.max(reference), value.min(reference)).is_none_or(|ratio| ratio >= bound)
}

fn annual_share_scale_conflicts(year: &Year) -> bool {
    year.net_income
        .zip(year.diluted_eps)
        .and_then(|(income, eps)| div(income, eps))
        .zip(year.shares)
        .is_some_and(|(implied, recorded)| scale_conflicts(recorded, implied, 10))
}

fn consecutive_periods(earlier: &str, later: &str) -> bool {
    date_days(earlier, later).is_some_and(|days| (350..=380).contains(&days))
}

fn verified_split_factor(
    security: &Security,
    basis: &str,
    quote: &str,
    as_of: &str,
    fixture: bool,
) -> std::result::Result<Decimal, String> {
    if date_days(basis, quote).is_none() {
        return Err("share observation is after the quote or has an invalid date".into());
    }
    if basis == quote {
        return Ok(Decimal::ONE);
    }
    let certified = security
        .split_history_coverage
        .as_ref()
        .is_some_and(|coverage| {
            coverage.complete
                && coverage
                    .from_date
                    .as_deref()
                    .is_some_and(|first| first <= basis)
                && coverage.through_date.as_str() >= quote
        });
    let checked = match split_cross_check(security, basis, quote, as_of) {
        SplitCheck::Agrees => true,
        SplitCheck::Disagrees(detail) => return Err(detail),
        SplitCheck::Unavailable => false,
    };
    if !certified && !checked && !(fixture && security.split_history_coverage.is_none()) {
        return Err("split history does not verify the interval between shares and price".into());
    }
    split_factor(security, basis, quote).ok_or_else(|| "split ratio unreadable".into())
}

fn current_shares<'a>(
    latest: &'a Year,
    issuer: &Issuer,
    snapshot: &Snapshot,
    quote: &str,
) -> std::result::Result<(Decimal, &'a str), String> {
    if snapshot.mode == SnapshotMode::Fixture {
        return latest
            .shares
            .filter(|value| *value > Decimal::ZERO)
            .map(|value| (value, latest.share_basis_date.as_str()))
            .ok_or_else(|| "fixture share count is missing or not positive".into());
    }
    let balance = latest.current_balance.as_ref().ok_or_else(|| {
        "dated actual common shares outstanding from a current filing are missing".to_owned()
    })?;
    if balance.currency != "USD" {
        return Err("the current issuer balance does not establish USD reporting currency".into());
    }
    let newer_period = issuer
        .filings
        .iter()
        .filter(|filing| {
            filing.filing_date.as_str() <= quote
                && matches!(filing.form.as_str(), "10-K" | "10-Q" | "20-F" | "40-F")
        })
        .filter_map(|filing| filing.report_date.as_deref())
        .filter(|period| *period <= quote)
        .max();
    if let Some(period) = newer_period.filter(|period| *period > balance.period_end.as_str()) {
        return Err(format!(
            "newest indexed financial filing for {period} lacks comparable actual shares outstanding"
        ));
    }
    let fact = balance.fields.get("commonStockSharesOutstanding");
    let value = fact
        .filter(|fact| fact.state == SecFactState::Value && fact.unit == "shares")
        .and_then(|fact| fact.amount)
        .filter(|value| *value > Decimal::ZERO && value.fract().is_zero())
        .ok_or_else(|| match fact.and_then(|fact| fact.reason.as_deref()) {
            Some(reason) => format!(
                "the current filing lacks verified actual common shares outstanding ({reason})"
            ),
            None => {
                "the current filing lacks a positive, unambiguous issuer common-share count".into()
            }
        })?;
    let basis = balance
        .shares_as_of
        .as_deref()
        .ok_or_else(|| "the common shares outstanding fact has no observation date".to_owned())?;
    let age = date_days(basis, quote)
        .ok_or_else(|| "the common shares outstanding observation is after the quote".to_owned())?;
    if age > 135
        || date_days(&balance.period_end, basis).is_none()
        || date_days(basis, &balance.filing_date).is_none()
        || balance.filing_date.as_str() > quote
    {
        return Err(
            "the actual common shares outstanding are stale or were filed after the quote".into(),
        );
    }
    Ok((value, basis))
}

#[allow(clippy::too_many_arguments)]
fn class_multiplier(
    snapshot: &Snapshot,
    work: &Work<'_>,
    listings: &[&Security],
    latest: &Year,
    basis: &str,
    quote: &str,
    max_age: u32,
    gap_index: &BTreeSet<(&str, &str)>,
) -> std::result::Result<Decimal, String> {
    let security = work.security;
    let mapping_gap = [
        "share_class_allocation_unverified",
        "share_basis_unverified",
    ]
    .into_iter()
    .any(|code| {
        gap_index.contains(&(code, work.issuer.id.as_str()))
            || gap_index.contains(&(code, security.ticker.as_str()))
    });
    let error =
        || "issuer common-share allocation and matching class prices are unverified".to_owned();
    if listings.len() == 1 && security.share_basis_override.is_none() && !mapping_gap {
        let period_end_total = latest
            .current_balance
            .as_ref()
            .and_then(|balance| balance.fields.get("commonStockSharesOutstanding"))
            .is_some_and(|fact| fact.concepts == ["CommonStockSharesOutstanding"]);
        if period_end_total
            && work
                .issuer
                .name
                .split(|character: char| !character.is_ascii_alphanumeric())
                .rfind(|token| !token.is_empty())
                .is_some_and(|token| matches!(token, "A" | "B" | "C" | "D"))
        {
            return Err("the fiscal-end issuer share total needs a verified allocation to the named share class".into());
        }
        return Ok(Decimal::ONE);
    }
    let verified = |listing: &Security| {
        let metadata = listing.share_basis_override.as_ref()?;
        let matches_count = match &metadata.share_count_basis {
            ShareCountBasis::LatestFiscalPeriodEnd => latest.period_end == basis,
            ShareCountBasis::Date(date) => date == basis,
        };
        let matches_price =
            listing.price_date.as_deref() == Some(quote) && metadata.price_basis_date == quote;
        (matches_count && matches_price && metadata.class_claim_multiplier > Decimal::ZERO)
            .then_some((
                metadata.class_claim_multiplier,
                metadata.economic_equivalence_group.clone(),
            ))
    };
    let (multiplier, group) = verified(security).ok_or_else(error)?;
    if listings.len() == 1 {
        return Ok(multiplier);
    }
    let group = group.filter(|group| !group.is_empty()).ok_or_else(error)?;
    let price_per_claim = dated_price(security, &snapshot.as_of, max_age)
        .ok()
        .and_then(|price| div(price, multiplier))
        .ok_or_else(error)?;
    let split = split_factor(security, basis, quote).ok_or_else(error)?;
    let parity_tolerance = Decimal::new(2, 2);
    for listing in listings {
        let (other_multiplier, other_group) = verified(listing).ok_or_else(error)?;
        let other_price = dated_price(listing, &snapshot.as_of, max_age)
            .ok()
            .and_then(|price| div(price, other_multiplier));
        let other_split = verified_split_factor(
            listing,
            basis,
            quote,
            &snapshot.as_of,
            snapshot.mode == SnapshotMode::Fixture,
        )
        .ok();
        let price_within_parity = other_price
            .and_then(|other| div(other, price_per_claim))
            .and_then(|ratio| sub(ratio, Decimal::ONE))
            .is_some_and(|gap| gap.abs() <= parity_tolerance);
        if other_group.as_deref() != Some(group.as_str())
            || !price_within_parity
            || other_split != Some(split)
        {
            return Err(error());
        }
    }
    Ok(multiplier)
}

fn normalized_listing_shares(
    snapshot: &Snapshot,
    work: &Work<'_>,
    listings: &[&Security],
    latest: &Year,
    max_age: u32,
    gap_index: &BTreeSet<(&str, &str)>,
) -> std::result::Result<Decimal, String> {
    let quote = work
        .security
        .price_date
        .as_deref()
        .ok_or_else(|| "verified price date is missing".to_owned())?;
    let (shares, basis) = current_shares(latest, work.issuer, snapshot, quote)?;
    let fixture = snapshot.mode == SnapshotMode::Fixture;
    let annual_conflict = annual_share_scale_conflicts(latest)
        || latest.shares.is_some_and(|annual| {
            if latest.share_basis_date.as_str() <= basis {
                split_factor(work.security, &latest.share_basis_date, basis)
                    .and_then(|split| mul(annual, split))
                    .is_some_and(|adjusted| scale_conflicts(adjusted, shares, 100))
            } else {
                split_factor(work.security, basis, &latest.share_basis_date)
                    .and_then(|split| mul(shares, split))
                    .is_some_and(|adjusted| scale_conflicts(annual, adjusted, 100))
            }
        })
        || work
            .years
            .iter()
            .rev()
            .nth(1)
            .filter(|prior| consecutive_periods(&prior.period_end, &latest.period_end))
            .and_then(|prior| {
                prior.shares.zip(split_factor(
                    work.security,
                    &prior.share_basis_date,
                    &latest.share_basis_date,
                ))
            })
            .and_then(|(prior, split)| mul(prior, split))
            .zip(latest.shares)
            .is_some_and(|(prior, annual)| scale_conflicts(prior, annual, 100));
    if annual_conflict {
        return Err("annual diluted shares have an unresolved scale discrepancy with earnings per share or comparable share facts".into());
    }
    let factor = verified_split_factor(work.security, basis, quote, &snapshot.as_of, fixture)?;
    let multiplier = class_multiplier(
        snapshot, work, listings, latest, basis, quote, max_age, gap_index,
    )?;
    mul(shares, factor)
        .and_then(|shares| div(shares, multiplier))
        .filter(|shares| *shares > Decimal::ZERO)
        .ok_or_else(|| "listing-equivalent shares could not be calculated".to_owned())
}

fn capital_bridge_gap(latest: &Year, as_of: &str) -> String {
    let Some(balance) = latest.current_balance.as_ref() else {
        return "the current filing is unavailable for the enterprise-value capital bridge".into();
    };
    if balance.currency != "USD"
        || !review::balance_date_current(&balance.period_end, &balance.filing_date, as_of)
    {
        return "the enterprise-value capital bridge needs a recent USD balance dated by its filing".into();
    }
    let required = [
        ("totalDebt", "debt"),
        ("financeLeasesOutsideDebt", "finance leases outside debt"),
        ("preferredStock", "preferred equity"),
        ("minorityInterest", "noncontrolling interests"),
        ("cashAndCashEquivalents", "cash"),
        ("shortTermInvestments", "short-term investments"),
    ];
    let missing: Vec<_> = required
        .iter()
        .filter_map(|(key, label)| {
            let complete = balance.fields.get(*key).is_some_and(|fact| {
                fact.state == SecFactState::Value
                    && fact.unit == "USD"
                    && fact.amount.is_some_and(|amount| amount >= Decimal::ZERO)
            });
            (!complete).then_some(*label)
        })
        .collect();
    if missing.is_empty() {
        "the current capital bridge could not be reconciled".into()
    } else {
        format!(
            "the current capital bridge lacks verified {}",
            missing.join(", ")
        )
    }
}

fn use_continuing(years: &[Year]) -> bool {
    years.iter().any(|year| {
        year.continuing_cash_scope_conflict
            || year
                .discontinued_operating_cash_flow
                .is_some_and(|amount| amount != Decimal::ZERO)
            || year
                .discontinued_net_income
                .is_some_and(|amount| amount != Decimal::ZERO)
            || (year.operating_cash_flow.is_none() && year.continuing_operating_cash_flow.is_some())
    })
}

fn earnings_income(year: &Year) -> Option<Decimal> {
    let discontinued = year.continuing_cash_scope_conflict
        || year
            .discontinued_net_income
            .is_some_and(|amount| amount != Decimal::ZERO)
        || year
            .discontinued_operating_cash_flow
            .is_some_and(|amount| amount != Decimal::ZERO);
    if discontinued {
        year.continuing_net_income
    } else {
        year.common_net_income.or(year.net_income)
    }
}

fn scoped_fcf(year: &Year, continuing: bool) -> Option<Decimal> {
    if continuing {
        sub(
            year.scoped_operating_cash_flow(true)?,
            year.continuing_capex?,
        )
    } else {
        year.fcf()
    }
}

fn optimistic_fcf_ceiling(years: &[Year], continuing: bool) -> Option<Decimal> {
    let flows: Option<Vec<_>> = years
        .iter()
        .map(|year| {
            let operating = year.scoped_operating_cash_flow(continuing)?;
            let spending = if continuing {
                year.continuing_capex
            } else {
                year.capex
            };
            match spending {
                Some(outflow) if outflow >= Decimal::ZERO => sub(operating, outflow),
                Some(_) => None,
                None => Some(operating),
            }
        })
        .collect();
    mean(&flows?)
}

fn scoped_net_income(year: &Year, continuing: bool) -> Option<Decimal> {
    if continuing {
        year.continuing_net_income
    } else {
        year.net_income
    }
}

fn net_payout(year: &Year) -> Option<Decimal> {
    sub(add(year.dividends?, year.buybacks?)?, year.issuance?)
}

fn sustainable_payout(years: &[Year]) -> Option<bool> {
    let latest = years.last().and_then(net_payout)?;
    if latest <= Decimal::ZERO {
        return Some(false);
    }
    let recent = latest_consecutive(years, 3)?;
    let continuing = use_continuing(recent);
    recent.iter().try_fold(true, |covered, year| {
        let payout = net_payout(year)?;
        Some(covered && payout > Decimal::ZERO && scoped_fcf(year, continuing)? >= payout)
    })
}

#[allow(clippy::too_many_arguments)]
fn measure<'a>(
    snapshot: &'a Snapshot,
    policy: &Policy,
    security: &'a Security,
    issuer: &'a Issuer,
    group: String,
    mut years: Vec<Year>,
    listings: &[&Security],
    gap_index: &BTreeSet<(&str, &str)>,
    cpi_table: &CpiTable,
) -> Work<'a> {
    let p = &policy.filter4;
    let max_price_age = policy.data.oldest_price_trading_days;
    years.retain(|year| {
        date_days(&year.period_end, &year.share_basis_date).is_some()
            && date_days(&year.share_basis_date, &snapshot.as_of).is_some()
    });
    let mut result = empty_result(security, issuer, &group);
    result.annual_years = years.len();
    result.latest_fiscal_period = years.last().map(|year| year.period_end.clone());
    let price = dated_price(security, &snapshot.as_of, max_price_age);
    result.price = price.as_ref().ok().copied();
    let mut work = Work {
        security,
        issuer,
        group,
        years,
        representative: listings
            .first()
            .is_some_and(|first| first.ticker == security.ticker),
        fixture: snapshot.mode == SnapshotMode::Fixture,
        as_of: &snapshot.as_of,
        annual_basis_current: false,
        result,
        cash_profitability: None,
        accruals: None,
        asset_growth: None,
        real_net_income_avg: None,
        real_net_income_years: 0,
        latest_net_income: None,
        net_payout_sustainable: None,
        definitive_cash_profitability_failure: None,
        definitive_accruals_failure: None,
        blocking_data: Vec::new(),
    };
    if let Err(reason) = price {
        work.blocking_data.push(reason);
    }
    let indexed = latest_indexed_annual(issuer, &snapshot.as_of);
    let Some(latest) = work.years.last().cloned() else {
        work.blocking_data.push(indexed.map_or_else(
            || "no usable USD annual statements available as of this run".into(),
            |period| format!("newest indexed annual filing for {period} has no usable USD financial statements"),
        ));
        return work;
    };
    if let Some(period) = indexed.filter(|period| *period > latest.period_end.as_str()) {
        work.blocking_data.push(format!(
            "the newest annual filing indexed for {period} is unavailable. The latest usable annual period is {}",
            latest.period_end
        ));
        return work;
    }
    if date_days(&latest.period_end, &snapshot.as_of).is_none_or(|days| days > 460) {
        work.blocking_data.push(format!(
            "latest usable annual financial period {} is stale",
            latest.period_end
        ));
        return work;
    }
    work.annual_basis_current = true;
    if annual_share_scale_conflicts(&latest) {
        work.blocking_data.push(
            "annual diluted shares have an unresolved scale discrepancy with earnings per share"
                .into(),
        );
    }
    if snapshot.financial_basis == Some(FinancialBasis::SecCompanyFacts)
        && issuer
            .sec_annuals
            .iter()
            .filter(|annual| annual.period_end == latest.period_end)
            .filter_map(|annual| annual.fields.get("weightedAverageShsOutDil"))
            .any(|fact| matches!(fact.state, SecFactState::Conflict))
    {
        work.blocking_data
            .push("annual diluted shares conflict with the selected filing evidence".into());
    }
    let price = work.result.price;
    let filed_equity =
        share_classes::filed_equity(snapshot, &work, listings, &latest, max_price_age);
    let mut class_market_cap = None;
    if work.blocking_data.is_empty() {
        if let Some(market_cap) = filed_equity.market_cap {
            work.result.shares = filed_equity.equivalent_shares;
            class_market_cap = Some(market_cap);
        } else {
            match normalized_listing_shares(
                snapshot,
                &work,
                listings,
                &latest,
                max_price_age,
                gap_index,
            ) {
                Ok(shares) => work.result.shares = Some(shares),
                Err(reason) => work.blocking_data.push(reason),
            }
        }
    }
    let market_cap =
        class_market_cap.or_else(|| price.zip(work.result.shares).and_then(|(p, s)| mul(p, s)));
    work.result.market_cap = market_cap;
    work.result.market_cap_tier = market_cap.map(crate::model::MarketCapTier::from_market_cap);
    if market_cap.is_none() {
        work.result.market_cap_lower_bound = filed_equity.lower_bound;
    }
    let enterprise_value = market_cap
        .zip(latest.net_claims_current(&snapshot.mode, &snapshot.as_of))
        .and_then(|(m, c)| add(m, c));
    work.result.enterprise_value = enterprise_value;
    if market_cap.is_some() && enterprise_value.is_none() && snapshot.mode == SnapshotMode::Live {
        work.result
            .reasons
            .push(capital_bridge_gap(&latest, &snapshot.as_of));
    }
    let fcf_window = latest_consecutive(&work.years, p.normalized_fcf_years);
    let continuing_fcf = fcf_window.is_some_and(use_continuing);
    let normalized_fcf = fcf_window.and_then(|window| {
        let flows: Option<Vec<_>> = window
            .iter()
            .map(|year| scoped_fcf(year, continuing_fcf))
            .collect();
        mean(&flows?)
    });
    if normalized_fcf.is_none() {
        let reason = if fcf_window.is_none() {
            format!(
                "normalized free cash flow requires {} consecutive fiscal years",
                p.normalized_fcf_years
            )
        } else if fcf_window
            .is_some_and(|years| years.iter().any(|year| year.continuing_cash_scope_conflict))
        {
            "filed continuing cash flow or capex has a scope conflict within the five-year window"
                .into()
        } else {
            "normalized free cash flow lacks consistently scoped operating cash flow and total capital expenditure".into()
        };
        work.result.reasons.push(reason);
    }
    let earnings_len = (1..=work.years.len())
        .take_while(|&count| latest_consecutive(&work.years, count).is_some())
        .last()
        .unwrap_or(0);
    let earnings: Vec<_> = (1..=earnings_len)
        .map_while(|count| {
            let year = latest_consecutive(&work.years, count)?.first()?;
            mul(earnings_income(year)?, cpi_table.factor(&year.period_end)?)
        })
        .collect();
    let real_earnings_avg = if earnings.len() >= p.earnings_min_years {
        mean(&earnings)
    } else {
        None
    };
    let continuing_latest = use_continuing(std::slice::from_ref(&latest));
    work.real_net_income_avg = real_earnings_avg;
    work.real_net_income_years = earnings.len();
    work.latest_net_income = earnings_income(&latest);
    if real_earnings_avg.is_none() {
        work.result.reasons.push(format!(
            "normalized earnings has {} of at least {} consecutive periods with income and fiscal-month CPI",
            earnings.len(), p.earnings_min_years
        ));
    }
    work.net_payout_sustainable = sustainable_payout(&work.years);
    let net_payout = net_payout(&latest);
    if net_payout.is_some_and(|payout| payout > Decimal::ZERO) {
        let detail = match work.net_payout_sustainable {
            Some(true) => {
                "free cash flow covered a positive net payout in each of the latest three fiscal years"
            }
            Some(false) => {
                "a positive net payout backed by free cash flow was absent in at least one of the latest three fiscal years"
            }
            None => {
                "three consecutive years of reconciled cash flow and payout components are required to verify payout funding"
            }
        };
        work.result.caveats.push(detail.into());
    }
    let cash_flow_yield = latest.scoped_operating_cash_flow(continuing_latest);
    let ebitda = latest
        .operating_income
        .zip(latest.depreciation)
        .and_then(|(o, d)| add(o, d));
    let fcf_yield_upper_bound = match (
        normalized_fcf,
        market_cap,
        work.result.market_cap_lower_bound,
    ) {
        (Some(_), Some(_), _) => None,
        (_, Some(cap), _) => {
            fcf_window.and_then(|window| div(optimistic_fcf_ceiling(window, continuing_fcf)?, cap))
        }
        (measured, None, Some(floor)) => measured
            .or_else(|| {
                fcf_window.and_then(|window| optimistic_fcf_ceiling(window, continuing_fcf))
            })
            .and_then(|maximum_cash| div(maximum_cash.max(Decimal::ZERO), floor)),
        _ => None,
    };
    work.result.metrics = CheapnessMetrics {
        normalized_fcf_yield: normalized_fcf.zip(market_cap).and_then(|(f, m)| div(f, m)),
        fcf_yield_upper_bound,
        operating_cash_flow_yield: cash_flow_yield.zip(market_cap).and_then(|(o, m)| div(o, m)),
        ebitda_to_ev: ebitda
            .zip(enterprise_value)
            .filter(|(_, ev)| *ev > Decimal::ZERO)
            .and_then(|(e, ev)| div(e, ev)),
        normalized_earnings_yield: real_earnings_avg
            .zip(market_cap)
            .and_then(|(e, m)| div(e, m)),
        net_payout_yield: net_payout.zip(market_cap).and_then(|(n, m)| div(n, m)),
        book_to_price: latest.equity.zip(market_cap).and_then(|(b, m)| div(b, m)),
    };

    // Universe-ranked gate inputs.
    work.cash_profitability = latest
        .operating_cash_flow
        .zip(latest.cash_interest)
        .zip(latest.total_assets)
        .filter(|(_, assets)| *assets > Decimal::ZERO)
        .and_then(|((ocf, interest), assets)| div(add(ocf, interest)?, assets));
    work.accruals = latest
        .net_income
        .zip(latest.operating_cash_flow)
        .zip(latest.total_assets)
        .filter(|(_, assets)| *assets > Decimal::ZERO)
        .and_then(|((ni, ocf), assets)| div(sub(ni, ocf)?, assets));
    let previous = latest_consecutive(&work.years, 2).and_then(|window| window.first());
    work.asset_growth = previous
        .and_then(|year| year.total_assets)
        .zip(latest.total_assets)
        .filter(|(before, now)| *before > Decimal::ZERO && *now > Decimal::ZERO)
        .and_then(|(before, now)| sub(div(now, before)?, Decimal::ONE));
    work
}

type MetricGetter = fn(&CheapnessMetrics) -> Option<Decimal>;

const CHEAPNESS_FACTORS: [(&str, MetricGetter); 5] = [
    ("normalized FCF yield", |metrics| {
        metrics.normalized_fcf_yield
    }),
    ("operating cash flow yield", |metrics| {
        metrics.operating_cash_flow_yield
    }),
    ("EBITDA / EV", |metrics| metrics.ebitda_to_ev),
    ("normalized earnings yield", |metrics| {
        metrics.normalized_earnings_yield
    }),
    ("net payout yield", |metrics| metrics.net_payout_yield),
];

fn issuer_pb_enabled(item: &Work<'_>) -> bool {
    determinism::pb_ranking_enabled_for_sic(
        determinism::SicCode::parse(item.issuer.industry.as_deref()),
        &item.group,
    )
}

fn factors_present(metrics: &CheapnessMetrics) -> usize {
    CHEAPNESS_FACTORS
        .iter()
        .filter(|(_, get)| get(metrics).is_some())
        .count()
}

fn factors_present_for(item: &Work<'_>) -> usize {
    factors_present(&item.result.metrics).saturating_add(usize::from(
        issuer_pb_enabled(item) && item.result.metrics.book_to_price.is_some(),
    ))
}

fn missing_cheapness_factors(metrics: &CheapnessMetrics) -> Vec<&'static str> {
    CHEAPNESS_FACTORS
        .iter()
        .filter_map(|(name, get)| get(metrics).is_none().then_some(*name))
        .collect()
}

/// Descending midrank rounded up at a tied boundary.
fn tied_position<T>(descending: &[(T, Decimal)], value: Decimal) -> usize {
    let before = descending.partition_point(|(_, candidate)| *candidate > value);
    let through = descending.partition_point(|(_, candidate)| *candidate >= value);
    before.saturating_add(through.saturating_sub(before).saturating_add(2) / 2)
}

/// High cash profitability helps. The most favorable completion puts every
/// unobserved issuer below the subject, preserving its observed tie position.
fn definitive_cash_profitability_failure(
    (position, observed): (usize, usize),
    roster: usize,
    minimum: usize,
    keep_fraction: Decimal,
) -> Option<String> {
    let unknown = roster.checked_sub(observed)?;
    let cutoff = ceil_count(roster, keep_fraction);
    (observed >= minimum && position > cutoff).then(|| {
        format!(
            "Best possible cash-profitability position is {position} of {roster} captured standard issuers with all {unknown} unmeasured peers below it. The gate requires top {cutoff}."
        )
    })
}

/// High accruals hurt. The safest completion puts every unobserved issuer
/// above the subject. Each new peer can move the cutoff by at most one place.
fn definitive_accruals_failure(
    (position, observed): (usize, usize),
    roster: usize,
    minimum: usize,
    failure_fraction: Decimal,
) -> Option<String> {
    let unknown = roster.checked_sub(observed)?;
    let safest_position = position.checked_add(unknown)?;
    let cutoff = ceil_count(roster, failure_fraction);
    (observed >= minimum && safest_position <= cutoff).then(|| {
        format!(
            "Even if all {unknown} unmeasured peers have higher accruals, position {safest_position} of {roster} captured standard issuers falls inside the worst {cutoff}."
        )
    })
}

/// Assign universe percentiles for the cheapness composite and the gates that
/// compare a company with the rest of the index.
fn rank_universe(work: &mut [Work<'_>], policy: &Policy) {
    let p = &policy.filter4;
    let min_investable = p.min_investable_market_cap;
    let roster = work
        .iter()
        .filter(|item| {
            item.representative
                && item.group == "standard"
                && crate::sources::us_universe::is_investable_for_ranking(
                    item.result.market_cap,
                    min_investable,
                )
        })
        .count();
    // Issuer-level ranking: one listing per issuer, standard companies only.
    let eligible: Vec<usize> = work
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            item.representative
                && item.group == "standard"
                && item.blocking_data.is_empty()
                && crate::sources::us_universe::is_investable_for_ranking(
                    item.result.market_cap,
                    min_investable,
                )
        })
        .map(|(index, _)| index)
        .collect();
    let cohort: Vec<_> = eligible
        .iter()
        .copied()
        .filter(|index| {
            work.get(*index)
                .is_some_and(|item| factors_present_for(item) >= p.min_metrics)
        })
        .collect();
    let mut scores: BTreeMap<usize, Option<(Decimal, Decimal, usize)>> = cohort
        .iter()
        .map(|index| (*index, Some((Decimal::ZERO, Decimal::ZERO, 0_usize))))
        .collect();
    for (factor, (_, getter)) in CHEAPNESS_FACTORS.iter().enumerate() {
        let weight = if factor == 0 {
            p.fcf_weight
        } else {
            Decimal::ONE
        };
        let values: Vec<_> = cohort
            .iter()
            .filter_map(|index| {
                getter(&work.get(*index)?.result.metrics).map(|value| (*index, value))
            })
            .collect();
        for (index, percentile) in percentiles(&values) {
            if let Some(entry) = scores.get_mut(&index) {
                *entry = entry.and_then(|(total, weight_sum, count)| {
                    Some((
                        add(total, mul(percentile, weight)?)?,
                        add(weight_sum, weight)?,
                        count.saturating_add(1),
                    ))
                });
            }
        }
    }
    let pb_values: Vec<_> = cohort
        .iter()
        .filter_map(|index| {
            work.get(*index)?
                .result
                .metrics
                .book_to_price
                .map(|value| (*index, value))
        })
        .collect();
    for (index, percentile) in percentiles(&pb_values) {
        if work.get(index).is_some_and(issuer_pb_enabled)
            && let Some(entry) = scores.get_mut(&index)
        {
            *entry = entry.and_then(|(total, weight_sum, count)| {
                Some((
                    add(total, percentile)?,
                    add(weight_sum, Decimal::ONE)?,
                    count.saturating_add(1),
                ))
            });
        }
    }
    let mut composites: Vec<((usize, usize), Decimal)> = scores
        .into_iter()
        .filter_map(|(index, entry)| {
            let (total, weight_sum, count) = entry?;
            (weight_sum > Decimal::ZERO && count >= p.min_metrics)
                .then(|| div(total, weight_sum).map(|value| ((index, count), value)))
                .flatten()
        })
        .collect();
    composites.sort_by_key(|(_, composite)| std::cmp::Reverse(*composite));
    let ranked = composites.len();
    let cutoff = ceil_count(ranked, p.precheck_fraction);
    let mut by_issuer: BTreeMap<String, (Ranking, CheapnessMetrics)> = BTreeMap::new();
    for ((index, count), composite) in &composites {
        if let Some(item) = work.get(*index) {
            by_issuer.insert(
                item.issuer.id.clone(),
                (
                    Ranking {
                        composite: Some(composite.round_dp(6)),
                        position: Some(tied_position(&composites, *composite)),
                        ranked,
                        cutoff_position: cutoff,
                        metrics_used: *count,
                    },
                    item.result.metrics.clone(),
                ),
            );
        }
    }

    let gate_rank = |getter: fn(&Work<'_>) -> Option<Decimal>,
                     work: &[Work<'_>]|
     -> BTreeMap<String, (usize, usize)> {
        let mut values: Vec<(String, Decimal)> = work
            .iter()
            .filter(|item| {
                item.representative
                    && item.group == "standard"
                    && item.annual_basis_current
                    && crate::sources::us_universe::is_investable_for_ranking(
                        item.result.market_cap,
                        min_investable,
                    )
            })
            .filter_map(|item| getter(item).map(|value| (item.issuer.id.clone(), value)))
            .collect();
        // Descending: position 1 is the highest value.
        values.sort_by_key(|(_, value)| std::cmp::Reverse(*value));
        let count = values.len();
        values
            .iter()
            .map(|(issuer, value)| (issuer.clone(), (tied_position(&values, *value), count)))
            .collect()
    };
    let profitability = gate_rank(|item| item.cash_profitability, work);
    let accruals = gate_rank(|item| item.accruals, work);
    let growth = gate_rank(|item| item.asset_growth, work);
    let min_universe = p.min_universe_for_ranking;
    for item in work.iter_mut() {
        item.definitive_cash_profitability_failure =
            profitability.get(&item.issuer.id).and_then(|rank| {
                definitive_cash_profitability_failure(
                    *rank,
                    roster,
                    min_universe,
                    p.cash_profitability_keep_fraction,
                )
            });
        item.definitive_accruals_failure = accruals.get(&item.issuer.id).and_then(|rank| {
            definitive_accruals_failure(*rank, roster, min_universe, p.accruals_worst_fraction)
        });
        if let Some((ranking, issuer_metrics)) = by_issuer
            .get(&item.issuer.id)
            .filter(|_| item.blocking_data.is_empty())
            && CHEAPNESS_FACTORS
                .iter()
                .all(|(_, get)| get(issuer_metrics) == get(&item.result.metrics))
            && (!issuer_pb_enabled(item)
                || issuer_metrics.book_to_price == item.result.metrics.book_to_price)
        {
            item.result.ranking = ranking.clone();
        } else if item.group == "standard" {
            item.result.ranking.ranked = ranked;
            item.result.ranking.cutoff_position = cutoff;
            item.result.ranking.metrics_used = factors_present_for(item);
        }
        item.result.gates.cash_profitability = match profitability.get(&item.issuer.id) {
            Some((_, count)) if *count < min_universe => {
                Gate::Missing(format!("only {count} companies have cash profitability"))
            }
            Some((position, count)) => {
                let keep = ceil_count(*count, p.cash_profitability_keep_fraction);
                if *position <= keep {
                    Gate::Pass(format!(
                        "cash-based operating profit / assets {} ranks {position} of {count} (top {keep} kept)",
                        fmt(item.cash_profitability)
                    ))
                } else {
                    Gate::Fail(format!(
                        "cash-based operating profit / assets {} ranks {position} of {count}; top {keep} required",
                        fmt(item.cash_profitability)
                    ))
                }
            }
            None if item.group != "standard" => Gate::NotApplicable(format!(
                "{} companies are not ranked on cash profitability",
                item.group
            )),
            None => Gate::Missing("verified operating cash flow, cash interest paid or total assets missing from the eligible comparison".into()),
        };
        item.result.gates.accruals = match accruals.get(&item.issuer.id) {
            Some((_, count)) if *count < min_universe => {
                Gate::Missing(format!("only {count} companies have accruals"))
            }
            Some((position, count)) => {
                let worst = ceil_count(*count, p.accruals_worst_fraction);
                if *position <= worst {
                    Gate::Fail(format!(
                        "operating accruals / assets {} rank {position} of {count} (worst {worst} fail)",
                        fmt(item.accruals)
                    ))
                } else {
                    Gate::Pass(format!(
                        "operating accruals / assets {} rank {position} of {count}",
                        fmt(item.accruals)
                    ))
                }
            }
            None if item.group != "standard" => Gate::NotApplicable(format!(
                "{} companies are not ranked on accruals",
                item.group
            )),
            None => Gate::Missing("verified net income, operating cash flow or total assets missing from the eligible comparison".into()),
        };
        let growth_rank = growth.get(&item.issuer.id).copied();
        item.result.gates.asset_growth = asset_growth_gate(item, growth_rank, policy);
    }
}

fn percentiles(values: &[(usize, Decimal)]) -> Vec<(usize, Decimal)> {
    let mut sorted = values.to_vec();
    sorted.sort_by_key(|(_, value)| *value);
    let span = sorted.len().saturating_sub(1);
    // Equal values share the mean of their positions, so ties are not
    // broken by ticker order.
    let mut result = Vec::with_capacity(sorted.len());
    let mut start = 0_usize;
    while start < sorted.len() {
        let value = sorted.get(start).map(|item| item.1);
        let mut end = start;
        while sorted.get(end.saturating_add(1)).map(|item| item.1) == value
            && end.saturating_add(1) < sorted.len()
        {
            end = end.saturating_add(1);
        }
        let mean_position = div(Decimal::from(start.saturating_add(end)), Decimal::TWO);
        let percentile = if span == 0 {
            Some(Decimal::new(5, 1))
        } else {
            mean_position.and_then(|position| div(position, Decimal::from(span)))
        };
        for position in start..=end {
            if let Some(((index, _), percentile)) = sorted.get(position).zip(percentile) {
                result.push((*index, percentile));
            }
        }
        start = end.saturating_add(1);
    }
    result
}

fn roic(year: &Year, tax_rate: Decimal) -> Option<Decimal> {
    let nopat = mul(year.operating_income?, sub(Decimal::ONE, tax_rate)?)?;
    let invested = add(year.equity?, year.net_claims()?)?;
    if invested <= Decimal::ZERO {
        return None;
    }
    div(nopat, invested)
}

fn asset_growth_gate(item: &Work<'_>, rank: Option<(usize, usize)>, policy: &Policy) -> Gate {
    let p = &policy.filter4;
    let Some((position, count)) = rank else {
        return if item.group == "standard" {
            Gate::Missing(
                "two consecutive fiscal years of total assets are not available for the comparison"
                    .into(),
            )
        } else {
            Gate::NotApplicable(format!(
                "{} companies are not ranked on asset growth",
                item.group
            ))
        };
    };
    if count < p.min_universe_for_ranking {
        return Gate::Missing(format!("only {count} companies have asset growth"));
    }
    let worst = ceil_count(count, p.asset_growth_worst_fraction);
    if position > worst
        || item
            .asset_growth
            .is_some_and(|growth| growth <= Decimal::ZERO)
    {
        return Gate::Pass(format!(
            "asset growth {} ranks {position} of {count}",
            fmt(item.asset_growth)
        ));
    }
    Gate::Review(format!(
        "asset growth {} ranks {position} of {count}; the exception requires a verified organic growth bridge and ROIC on the new capital above its cost",
        fmt(item.asset_growth)
    ))
}

fn checked_power(mut base: Decimal, mut exponent: u32) -> Option<Decimal> {
    let mut value = Decimal::ONE;
    while exponent > 0 {
        if exponent % 2 == 1 {
            value = mul(value, base)?;
        }
        exponent /= 2;
        if exponent > 0 {
            base = mul(base, base)?;
        }
    }
    Some(value)
}

fn dilution_gate(item: &Work<'_>, policy: &Policy) -> Gate {
    let p = &policy.filter4;
    let observations = p.share_growth_years.saturating_add(1);
    let Some(years) = latest_consecutive(&item.years, observations) else {
        return Gate::Missing(format!(
            "dilution requires {observations} consecutive fiscal-year diluted share observations"
        ));
    };
    let (Some(base), Some(latest)) = (years.first(), years.last()) else {
        return Gate::Missing("diluted share observations unavailable".into());
    };
    if years
        .iter()
        .any(|year| year.shares.is_none_or(|shares| shares <= Decimal::ZERO))
    {
        return Gate::Missing(
            "a positive diluted share count is missing in the comparison window".into(),
        );
    }
    if years.iter().any(annual_share_scale_conflicts) {
        return Gate::Missing(
            "a diluted share count has a scale discrepancy with the same-period earnings per share"
                .into(),
        );
    }
    let factor = verified_split_factor(
        item.security,
        &base.share_basis_date,
        &latest.share_basis_date,
        item.as_of,
        item.fixture,
    );
    let factor = match factor {
        Ok(value) => value,
        Err(reason) => return Gate::Missing(reason),
    };
    let ratio = latest
        .shares
        .zip(base.shares)
        .and_then(|(now, then)| div(now, mul(then, factor)?));
    let Some(ratio) = ratio else {
        return Gate::Missing("share growth not computable".into());
    };
    if scale_conflicts(ratio, Decimal::ONE, 100) {
        return Gate::Missing(
            "split-adjusted diluted shares have an unresolved scale discrepancy".into(),
        );
    }
    let Some(days) =
        date_days(&base.period_end, &latest.period_end).and_then(|days| u32::try_from(days).ok())
    else {
        return Gate::Missing("elapsed fiscal time cannot be computed".into());
    };
    let growth = sub(ratio, Decimal::ONE);
    let max_growth =
        add(Decimal::ONE, p.share_growth_max).and_then(|step| checked_power(step, days));
    // Compare equivalent daily-compounded powers without approximating a root.
    // Overflow on the ratio side alone implies it is above the representable limit.
    let Some(limit) = max_growth else {
        return Gate::Missing("share growth limit cannot be computed".into());
    };
    if ratio <= Decimal::ONE || checked_power(ratio, 365).is_some_and(|observed| observed <= limit)
    {
        return Gate::Pass(format!(
            "diluted shares changed {} over {days} days (limit {} a year)",
            fmt(growth),
            p.share_growth_max
        ));
    }
    if years
        .iter()
        .skip(1)
        .all(|year| year.acquisition_share_consideration == Some(Decimal::ZERO))
    {
        return Gate::Fail(format!(
            "diluted shares rose {} over {days} days, above {} a year, and verified stock consideration for acquisitions was zero throughout the window",
            fmt(growth),
            p.share_growth_max
        ));
    }
    Gate::Review(format!(
        "diluted shares rose {} over {days} days, above {} a year; the exception requires evidence linking the issuance to acquisition funding and showing per-share accretion",
        fmt(growth),
        p.share_growth_max
    ))
}

fn cash_conversion_gate(item: &Work<'_>, policy: &Policy) -> (Gate, Option<Decimal>) {
    let p = &policy.filter4;
    let Some(recent) = latest_consecutive(&item.years, p.fcf_ni_years) else {
        return (
            Gate::Missing(format!(
                "cash conversion requires {} consecutive fiscal years",
                p.fcf_ni_years
            )),
            None,
        );
    };
    let continuing = use_continuing(recent);
    let fcf: Option<Vec<_>> = recent
        .iter()
        .map(|year| scoped_fcf(year, continuing))
        .collect();
    let ni: Option<Vec<_>> = recent
        .iter()
        .map(|year| scoped_net_income(year, continuing))
        .collect();
    let Some(ni) = ni else {
        return (
            Gate::Missing("consistently scoped free cash flow and net income are required throughout the cash-conversion window".into()),
            None,
        );
    };
    let Some(avg_ni) = mean(&ni) else {
        return (Gate::Missing("average not computable".into()), None);
    };
    let Some(avg_fcf) = fcf.as_deref().and_then(mean) else {
        let ceiling = (avg_ni > Decimal::ZERO)
            .then(|| optimistic_fcf_ceiling(recent, continuing))
            .flatten()
            .and_then(|maximum| div(maximum, avg_ni));
        if let Some(ceiling) = ceiling.filter(|bound| *bound < p.fcf_to_net_income_min) {
            return (
                Gate::Fail(format!(
                    "even the highest possible cash conversion {ceiling} is below {} over the latest {} fiscal years",
                    p.fcf_to_net_income_min, p.fcf_ni_years
                )),
                None,
            );
        }
        return (
            Gate::Missing("consistently scoped free cash flow and net income are required throughout the cash-conversion window".into()),
            None,
        );
    };
    if avg_ni <= Decimal::ZERO {
        return (
            Gate::Review(format!(
                "average net income over {} years is not positive ({}); free cash flow {} — judge earnings quality directly",
                p.fcf_ni_years,
                fmt(Some(avg_ni)),
                fmt(Some(avg_fcf))
            )),
            None,
        );
    }
    let Some(ratio) = div(avg_fcf, avg_ni) else {
        return (
            Gate::Missing("cash conversion ratio cannot be computed".into()),
            None,
        );
    };
    let reported = Some(ratio);
    if ratio >= p.fcf_to_net_income_min {
        (
            Gate::Pass(format!(
                "free cash flow is {} of net income ({}-year average)",
                fmt(reported),
                p.fcf_ni_years
            )),
            reported,
        )
    } else {
        (
            Gate::Fail(format!(
                "free cash flow is only {} of net income ({}-year average), below {}",
                fmt(reported),
                p.fcf_ni_years,
                p.fcf_to_net_income_min
            )),
            reported,
        )
    }
}

#[cfg(test)]
/// Compound annual rate r with (1 + r)^years = ratio, found by decimal
/// bisection on [-50%, +100%] so no float enters the valuation.
fn annual_rate(ratio: Decimal, years: u32) -> Option<Decimal> {
    if years == 0 || ratio <= Decimal::ZERO {
        return None;
    }
    let mut low = Decimal::new(-5, 1);
    let mut high = Decimal::ONE;
    for _ in 0..64 {
        let middle = div(add(low, high)?, Decimal::TWO)?;
        let step = add(Decimal::ONE, middle)?;
        let mut value = Decimal::ONE;
        for _ in 0..years {
            value = mul(value, step)?;
        }
        if value > ratio {
            high = middle;
        } else {
            low = middle;
        }
    }
    Some(low.round_dp(6))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cpi_entry(year: i32, month: u8, amount: i64) -> CpiMonth {
        (
            (year, month),
            year * 12 + i32::from(month),
            Decimal::new(amount, 0),
        )
    }

    #[test]
    fn an_isolated_missing_cpi_month_is_bridged_and_reported() {
        let (entries, bridged) = bridge_single_missing_months(vec![
            cpi_entry(2025, 9, 324),
            cpi_entry(2025, 11, 326),
            cpi_entry(2025, 12, 327),
        ]);
        assert_eq!(bridged, vec!["2025-10".to_owned()]);
        let months: Vec<_> = entries.iter().map(|entry| entry.0).collect();
        assert_eq!(months, vec![(2025, 9), (2025, 10), (2025, 11), (2025, 12)]);
        assert_eq!(
            entries.get(1).map(|entry| entry.2),
            Some(Decimal::new(325, 0))
        );
    }

    #[test]
    fn cpi_bridge_crosses_the_year_end_and_ignores_longer_gaps() {
        let (entries, bridged) = bridge_single_missing_months(vec![
            cpi_entry(2025, 12, 300),
            cpi_entry(2026, 2, 302),
            cpi_entry(2026, 5, 305),
        ]);
        assert_eq!(bridged, vec!["2026-01".to_owned()]);
        assert_eq!(entries.len(), 4);
    }
    #[test]
    fn annual_rate_matches_compound_growth() {
        // 1.1^5 = 1.61051 exactly.
        assert_eq!(
            annual_rate(Decimal::new(161_051, 5), 5),
            Some(Decimal::new(1, 1))
        );
        // Doubling over ten years ≈ 7.1773%.
        assert_eq!(annual_rate(Decimal::TWO, 10), Some(Decimal::new(71_773, 6)));
        assert_eq!(annual_rate(Decimal::ONE, 7), Some(Decimal::ZERO));
        assert_eq!(annual_rate(Decimal::ZERO, 5), None);
    }

    #[test]
    fn sic_codes_route_balance_sheet_businesses_out_of_the_fcf_rank() {
        assert_eq!(
            sic_group(Some("SIC 6021 National Commercial Banks")),
            Some("bank")
        );
        assert_eq!(
            sic_group(Some("SIC 6331 Fire, Marine & Casualty Insurance")),
            Some("insurer")
        );
        assert_eq!(
            sic_group(Some("SIC 6798 Real Estate Investment Trusts")),
            Some("equity_reit")
        );
        assert_eq!(
            sic_group(Some("SIC 6211 Security Brokers")),
            Some("classification_required")
        );
        assert_eq!(sic_group(Some("SIC 3571 Electronic Computers")), None);
        assert_eq!(sic_group(Some("Banks - Regional")), None);
        assert_eq!(sic_group(None), None);
    }

    #[test]
    fn median_and_ceiling_helpers() {
        let values = [
            Decimal::from(3),
            Decimal::ONE,
            Decimal::TWO,
            Decimal::from(4),
        ];
        assert_eq!(median(&values), Some(Decimal::new(25, 1)));
        assert_eq!(ceil_count(500, Decimal::new(333_333, 6)), 167);
        assert_eq!(ceil_count(500, Decimal::new(2, 1)), 100);
    }

    #[test]
    fn conflicting_continuing_scope_cannot_supply_a_cash_flow_ceiling() {
        let current = Year {
            operating_cash_flow: Some(Decimal::from(300)),
            continuing_operating_cash_flow: Some(Decimal::from(120)),
            ..Year::default()
        };
        assert_eq!(
            optimistic_fcf_ceiling(std::slice::from_ref(&current), true),
            Some(Decimal::from(120))
        );
        let recast = Year {
            continuing_cash_scope_conflict: true,
            ..current
        };
        let window = std::slice::from_ref(&recast);
        assert!(use_continuing(window));
        assert_eq!(scoped_fcf(&recast, true), None);
        assert_eq!(optimistic_fcf_ceiling(window, true), None);
    }

    #[test]
    fn earnings_basis_is_chosen_per_year_not_from_unrelated_cash_flow_tags() {
        let retagged_cash_flow = Year {
            net_income: Some(Decimal::from(90)),
            continuing_operating_cash_flow: Some(Decimal::from(40)),
            ..Year::default()
        };
        assert!(use_continuing(std::slice::from_ref(&retagged_cash_flow)));
        assert_eq!(
            earnings_income(&retagged_cash_flow),
            Some(Decimal::from(90))
        );
        let discontinued = Year {
            net_income: Some(Decimal::from(90)),
            continuing_net_income: Some(Decimal::from(70)),
            discontinued_net_income: Some(Decimal::from(20)),
            ..Year::default()
        };
        assert_eq!(earnings_income(&discontinued), Some(Decimal::from(70)));
        let unsupported = Year {
            continuing_net_income: None,
            ..discontinued
        };
        assert_eq!(earnings_income(&unsupported), None);
    }
}
