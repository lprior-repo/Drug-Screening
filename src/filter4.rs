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
    model::{FinancialBasis, Issuer, Observation, Security, Snapshot},
    policy::Policy,
};

pub const F4_SCHEMA_VERSION: u32 = 1;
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
    pub margin_cap: Decimal,
    pub trigger_price: Option<Decimal>,
    pub price_to_value: Option<Decimal>,
    /// Price still at or below value if value were 25% lower.
    pub survives_25pct_error: Option<bool>,
    pub net_net: Option<bool>,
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
    pub ev_to_ebit_own_years: usize,
    pub ev_to_ebit_peer_median: Option<Decimal>,
    pub ev_to_ebit_peers: usize,
    pub earnings_yield_spread: Option<Decimal>,
    pub earnings_yield_passes: Option<bool>,
    pub net_payout_positive: Option<bool>,
    pub pe_times_pb: Option<Decimal>,
    pub pe_times_pb_applicable: bool,
    pub pe_times_pb_passes: Option<bool>,
    pub price_to_tangible_book: Option<Decimal>,
    pub return_on_tangible_equity: Option<Decimal>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Alternatives {
    pub fcf_spread_over_ig: Option<Decimal>,
    pub fcf_spread_over_tbill: Option<Decimal>,
    pub fcf_spread_over_median_passer: Option<Decimal>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Trend {
    pub twelve_month_return: Option<Decimal>,
    pub bottom_fifth: Option<bool>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct SecurityResult {
    pub ticker: String,
    pub issuer_id: String,
    pub name: String,
    pub sector_group: String,
    pub status: F4Status,
    pub reasons: Vec<String>,
    pub price: Option<Decimal>,
    pub shares: Option<Decimal>,
    pub market_cap: Option<Decimal>,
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
    pub defensive: Option<bool>,
    pub defensive_reason: String,
    pub fcf_yield_hurdle: Option<Decimal>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct F4Run {
    pub schema_version: u32,
    pub engine_version: String,
    pub snapshot_id: String,
    pub as_of: String,
    pub policy_hash: String,
    pub market: MarketContext,
    pub status_counts: BTreeMap<String, usize>,
    pub cash_recommendation: Option<String>,
    pub securities: Vec<SecurityResult>,
    pub review_items: Vec<ReviewItem>,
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
    fiscal_year: i32,
    period_end: String,
    /// Splits on or before this date are already reflected in the reported
    /// share count: the filing date for SEC records (a 10-K restates shares
    /// for splits between year-end and filing), the period end otherwise.
    share_basis_date: String,
    revenue: Option<Decimal>,
    operating_income: Option<Decimal>,
    net_income: Option<Decimal>,
    shares: Option<Decimal>,
    interest: Option<Decimal>,
    cash: Option<Decimal>,
    short_investments: Option<Decimal>,
    debt: Option<Decimal>,
    leases: Option<Decimal>,
    minority: Option<Decimal>,
    equity: Option<Decimal>,
    goodwill: Option<Decimal>,
    intangibles: Option<Decimal>,
    current_assets: Option<Decimal>,
    liabilities: Option<Decimal>,
    total_assets: Option<Decimal>,
    depreciation: Option<Decimal>,
    /// Positive magnitude of capital spending.
    capex: Option<Decimal>,
    /// Positive magnitude of acquisition spending.
    acquisitions: Option<Decimal>,
    operating_cash_flow: Option<Decimal>,
    dividends: Option<Decimal>,
    buybacks: Option<Decimal>,
    issuance: Option<Decimal>,
}

impl Year {
    fn fcf(&self) -> Option<Decimal> {
        sub(self.operating_cash_flow?, self.capex?)
    }

    /// Cash, short-term investments and the debt-like claims, as one bridge.
    /// Missing leases or minority interest count as zero and are named as
    /// caveats by the caller; missing cash or debt leaves the bridge missing.
    fn net_claims(&self) -> Option<Decimal> {
        let claims = add(
            add(self.debt?, self.leases.unwrap_or(Decimal::ZERO))?,
            self.minority.unwrap_or(Decimal::ZERO),
        )?;
        let liquid = add(self.cash?, self.short_investments.unwrap_or(Decimal::ZERO))?;
        sub(claims, liquid)
    }

    fn tangible_equity(&self) -> Option<Decimal> {
        sub(
            sub(self.equity?, self.goodwill.unwrap_or(Decimal::ZERO))?,
            self.intangibles.unwrap_or(Decimal::ZERO),
        )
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
    let records: Vec<(crate::model::AnnualRecord, Option<String>)> =
        if basis == Some(&FinancialBasis::SecCompanyFacts) {
            issuer
                .sec_annuals
                .iter()
                .filter_map(|record| {
                    record
                        .as_annual_record()
                        .map(|annual| (annual, Some(record.filing_date.clone())))
                })
                .collect()
        } else {
            issuer
                .annuals
                .iter()
                .cloned()
                .map(|annual| (annual, None))
                .collect()
        };
    let mut by_year = BTreeMap::new();
    for (record, filed) in records {
        if record.currency != "USD" {
            continue;
        }
        let fields = &record.fields;
        let year = Year {
            fiscal_year: record.fiscal_year,
            period_end: record.period_end.clone(),
            share_basis_date: filed
                .filter(|date| date.as_str() >= record.period_end.as_str())
                .unwrap_or_else(|| record.period_end.clone()),
            revenue: field(fields, &["revenue"]),
            operating_income: field(fields, &["operatingIncome"]),
            net_income: field(fields, &["netIncome"]),
            shares: field(fields, &["weightedAverageShsOutDil"]),
            interest: magnitude(field(fields, &["interestExpense"])),
            cash: field(fields, &["cashAndCashEquivalents"]),
            short_investments: field(fields, &["shortTermInvestments"]),
            debt: field(fields, &["totalDebt"]),
            leases: field(fields, &["capitalLeaseObligations"]),
            minority: field(fields, &["minorityInterest"]),
            equity: field(fields, &["totalStockholdersEquity"]),
            goodwill: field(fields, &["goodwill"]),
            intangibles: field(fields, &["intangibleAssets"]),
            current_assets: field(fields, &["totalCurrentAssets"]),
            liabilities: field(fields, &["totalLiabilities"]),
            total_assets: field(fields, &["totalAssets"]),
            depreciation: magnitude(field(fields, &["depreciationAndAmortization"])),
            capex: magnitude(field(fields, &["capitalExpenditure"])),
            acquisitions: magnitude(field(fields, &["acquisitionsNet"])),
            operating_cash_flow: field(fields, &["operatingCashFlow"]),
            dividends: magnitude(field(fields, &["dividendPayments", "dividendsPaid"])),
            buybacks: magnitude(field(
                fields,
                &["shareRepurchasePayments", "commonStockRepurchased"],
            )),
            issuance: magnitude(field(
                fields,
                &["shareIssuanceProceeds", "commonStockIssued"],
            )),
        };
        by_year.insert(record.fiscal_year, year);
    }
    let mut years: Vec<Year> = by_year.into_values().collect();
    let excess = years.len().saturating_sub(MAX_YEARS);
    years.drain(..excess);
    years
}

/// Product of split ratios with a date strictly after `after` and on or
/// before `through`. Returns `None` when a ratio is unreadable.
fn split_factor(security: &Security, after: &str, through: &str) -> Option<Decimal> {
    let mut factor = Decimal::ONE;
    for split in &security.splits {
        if split.date.as_str() > after && split.date.as_str() <= through {
            let ratio = div(split.numerator.amount()?, split.denominator.amount()?)?;
            factor = mul(factor, ratio)?;
        }
    }
    Some(factor)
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

/// Cross-check recorded split events against Alpaca's raw and split-adjusted
/// monthly closes. For any month m, raw ÷ adjusted is the product of splits
/// after m's end up to when the bars were fetched. So the splits between the
/// end of the month before the basis month and the end of the price month are
/// (raw ÷ adjusted at the earlier month) ÷ (raw ÷ adjusted at the price
/// month); they must match the recorded split events over the same window
/// within 2% (adjusted closes are rounded). Starting a month early covers a
/// split later in the filing month; dividing by the price month cancels
/// splits after the price date on a backdated run.
fn split_cross_check(security: &Security, basis_date: &str, price_date: &str) -> SplitCheck {
    let Some(history) = security.price_history.as_ref().filter(|h| h.complete) else {
        return SplitCheck::Unavailable;
    };
    let previous = basis_date
        .get(..7)
        .and_then(month_index)
        .and_then(|index| index.checked_sub(1))
        .and_then(month_label);
    let (Some(previous), Some(current)) = (previous, price_date.get(..7)) else {
        return SplitCheck::Unavailable;
    };
    let ratio_at = |month: &str| -> Option<Decimal> {
        let find = |bars: &[crate::model::MonthlyClose]| {
            bars.iter()
                .find(|bar| bar.month == month)
                .map(|bar| bar.close)
        };
        div(
            find(&history.raw_monthly)?,
            find(&history.split_adjusted_monthly)?,
        )
    };
    let Some(implied) = ratio_at(&previous)
        .zip(ratio_at(current))
        .and_then(|(earlier, now)| div(earlier, now))
    else {
        return SplitCheck::Unavailable;
    };
    // "-31" sorts after every day of its month.
    let Some(recorded) = split_factor(
        security,
        &format!("{previous}-31"),
        &format!("{current}-31"),
    ) else {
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
            "split records disagree: split-adjusted prices imply {}x from {previous} to {current}, recorded split events give {}x",
            implied.round_dp(4),
            recorded.round_dp(4)
        ))
    }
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

fn month_index(month: &str) -> Option<i32> {
    let (year, month) = month.split_once('-')?;
    let year: i32 = year.parse().ok()?;
    let month: i32 = month.get(..2)?.parse().ok()?;
    year.checked_mul(12)?.checked_add(month.checked_sub(1)?)
}

/// 12-month split-adjusted price change. Only a complete history whose last
/// bar is in the month of the price date counts.
fn twelve_month_return(security: &Security, as_of: &str) -> Option<Decimal> {
    let history = security.price_history.as_ref().filter(|h| h.complete)?;
    let latest = history.split_adjusted_monthly.last()?;
    let current = security.price_date.as_deref().unwrap_or(as_of).get(..7)?;
    if latest.month != current {
        return None;
    }
    let target = month_index(&latest.month)?.checked_sub(12)?;
    let prior = history
        .split_adjusted_monthly
        .iter()
        .find(|bar| month_index(&bar.month) == Some(target))?;
    sub(div(latest.close, prior.close)?, Decimal::ONE)
}

fn raw_close_for(security: &Security, period_end: &str) -> Option<Decimal> {
    let month = period_end.get(..7)?;
    security
        .price_history
        .as_ref()?
        .raw_monthly
        .iter()
        .find(|bar| bar.month == month)
        .map(|bar| bar.close)
}

fn latest_macro(snapshot: &Snapshot, id: &str) -> (Option<Decimal>, Option<String>) {
    snapshot
        .macro_series
        .iter()
        .find(|series| series.series_id == id)
        .and_then(|series| {
            series
                .observations
                .iter()
                .rev()
                .find_map(|item| item.value.amount().map(|value| (value, item.date.clone())))
        })
        .map_or((None, None), |(value, date)| (Some(value), Some(date)))
}

/// CPI factor that restates a fiscal period into the latest CPI dollars.
fn cpi_factor(snapshot: &Snapshot, series_id: &str, period_end: &str) -> Option<Decimal> {
    let series = snapshot
        .macro_series
        .iter()
        .find(|series| series.series_id == series_id)?;
    let month = period_end.get(..7)?;
    let latest = series
        .observations
        .iter()
        .rev()
        .find_map(|item| item.value.amount())?;
    let then = series
        .observations
        .iter()
        .rev()
        .filter(|item| item.date.get(..7).is_some_and(|date| date <= month))
        .find_map(|item| item.value.amount())?;
    div(latest, then)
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
    result: SecurityResult,
    cash_profitability: Option<Decimal>,
    accruals: Option<Decimal>,
    asset_growth: Option<Decimal>,
    real_net_income_avg: Option<Decimal>,
    latest_net_income: Option<Decimal>,
    /// Inputs whose absence or disagreement makes any verdict unreliable.
    blocking_data: Vec<String>,
}

/// Run the full Filter 4 computation over one snapshot.
pub fn evaluate(
    snapshot: &Snapshot,
    snapshot_id: &str,
    policy: &Policy,
    policy_hash: &str,
    owner: &OwnerInputs,
) -> Result<F4Run> {
    policy.validate()?;
    let p = &policy.filter4;
    p.validate()?;
    if snapshot.securities.len() > crate::model::MAX_SECURITIES {
        return Err(Error::Limit("filter 4 security count".into()));
    }
    let issuers: BTreeMap<&str, &Issuer> = snapshot
        .issuers
        .iter()
        .map(|issuer| (issuer.id.as_str(), issuer))
        .collect();
    let mut seen_issuers = BTreeSet::new();
    let mut securities: Vec<&Security> = snapshot.securities.iter().collect();
    securities.sort_by(|a, b| a.ticker.cmp(&b.ticker));

    let mut market = MarketContext::default();
    (market.ig_yield, market.ig_yield_date) = latest_macro(snapshot, "BAMLC0A0CMEY");
    (market.treasury_10y, market.treasury_10y_date) = latest_macro(snapshot, "DGS10");
    (market.tbill_3m, market.tbill_3m_date) = latest_macro(snapshot, "DTB3");
    let ig = market.ig_yield.map(pct);
    let hurdle = ig
        .and_then(|ig| add(ig, p.fcf_spread_over_ig))
        .map(|value| value.max(p.min_fcf_yield));
    market.fcf_yield_hurdle = hurdle;

    let mut work = Vec::new();
    for security in securities {
        let Some(issuer) = issuers.get(security.issuer_id.as_str()).copied() else {
            return Err(Error::Integrity(format!(
                "security {} has no issuer",
                security.ticker
            )));
        };
        let representative = seen_issuers.insert(issuer.id.clone());
        let group = policy
            .sector_group(&issuer.id, issuer.industry.as_deref())
            .map(str::to_owned)
            .or_else(|| sic_group(issuer.industry.as_deref()).map(str::to_owned))
            .unwrap_or_else(|| "standard".into());
        let years = years_for(issuer, snapshot.financial_basis.as_ref());
        work.push(measure(
            snapshot,
            policy,
            security,
            issuer,
            group,
            years,
            representative,
        ));
    }

    // Universe CAPE and earnings yield from the screener's own data.
    let mut cap_total = Decimal::ZERO;
    let mut earnings_total = Decimal::ZERO;
    let mut latest_total = Decimal::ZERO;
    let mut cape_count: usize = 0;
    for item in work
        .iter()
        .filter(|item| item.representative && item.blocking_data.is_empty())
    {
        if let (Some(cap), Some(avg), Some(latest)) = (
            item.result.market_cap,
            item.real_net_income_avg,
            item.latest_net_income,
        ) && item.years.len() >= p.epv_min_years
            && let (Some(c), Some(e), Some(l)) = (
                add(cap_total, cap),
                add(earnings_total, avg),
                add(latest_total, latest),
            )
        {
            cap_total = c;
            earnings_total = e;
            latest_total = l;
            cape_count = cape_count.saturating_add(1);
        }
    }
    market.universe_cape_issuers = cape_count;
    if cape_count >= p.min_universe_for_ranking && earnings_total > Decimal::ZERO {
        market.universe_cape = div(cap_total, earnings_total);
        market.universe_earnings_yield = div(latest_total, cap_total);
    }
    market.owner_cape = owner.cape;
    market.owner_cape_source = owner.cape_source.clone();
    market.cape_used = owner.cape.or(market.universe_cape);
    let ten_year = market.treasury_10y.map(pct);
    let cape_high = market.cape_used.map(|cape| cape > p.defensive_cape);
    let yield_low = match (market.universe_earnings_yield, ten_year) {
        (Some(ey), Some(ty)) => Some(ey < ty),
        _ => None,
    };
    market.defensive = match (cape_high, yield_low) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (Some(false), Some(false)) => Some(false),
        _ => None,
    };
    market.defensive_reason = format!(
        "CAPE {} vs limit {}; index earnings yield {} vs 10-year Treasury {}",
        fmt(market.cape_used),
        p.defensive_cape,
        fmt(market.universe_earnings_yield),
        fmt(ten_year)
    );

    rank_universe(&mut work, policy);
    let mut review_items = Vec::new();
    for item in &mut work {
        finish(item, snapshot, policy, &market, hurdle, &mut review_items);
    }
    peer_ev_ebit(&mut work);
    trend_ranks(&mut work, policy, &snapshot.as_of);
    let passers: Vec<Decimal> = work
        .iter()
        .filter(|item| item.result.status == F4Status::Pass)
        .filter_map(|item| item.result.metrics.normalized_fcf_yield)
        .collect();
    let passer_median = median(&passers);
    let tbill = market.tbill_3m.map(pct);
    for item in &mut work {
        let fcf = item.result.metrics.normalized_fcf_yield;
        item.result.alternatives = Alternatives {
            fcf_spread_over_ig: fcf.zip(ig).and_then(|(f, i)| sub(f, i)),
            fcf_spread_over_tbill: fcf.zip(tbill).and_then(|(f, t)| sub(f, t)),
            fcf_spread_over_median_passer: fcf.zip(passer_median).and_then(|(f, m)| sub(f, m)),
        };
    }

    let mut status_counts = BTreeMap::new();
    for item in &work {
        let entry = status_counts
            .entry(item.result.status.label().to_owned())
            .or_insert(0_usize);
        *entry = entry.saturating_add(1);
    }
    let evaluated = work
        .iter()
        .any(|item| item.result.status != F4Status::DataIncomplete);
    let cash_recommendation = if !evaluated {
        Some(
            "No company could be evaluated this week: required data is missing (see Coverage). This is not a signal to buy or to hold cash."
                .into(),
        )
    } else if passers.is_empty()
        && work
            .iter()
            .any(|item| item.result.status == F4Status::WatchTrend)
    {
        Some(
            "No company is actionable this week, but some pass Filter 4 on price and wait only on the 12-month trend (a timing aid, not a veto). See the watchlist; recheck monthly.".into(),
        )
    } else if passers.is_empty() {
        Some(format!(
            "No company passes Filter 4 at today's prices. Holding cash (SWVXX or a T-bill ladder) is acceptable: 3-month T-bill {}, investment-grade bonds {}. Entry triggers are on the watchlist.",
            yield_text(market.tbill_3m),
            yield_text(market.ig_yield)
        ))
    } else {
        None
    };
    review_items.sort();
    review_items.dedup_by(|a, b| a.id == b.id);
    Ok(F4Run {
        schema_version: F4_SCHEMA_VERSION,
        engine_version: crate::ENGINE_VERSION.into(),
        snapshot_id: snapshot_id.into(),
        as_of: snapshot.as_of.clone(),
        policy_hash: policy_hash.into(),
        market,
        status_counts,
        cash_recommendation,
        securities: work.into_iter().map(|item| item.result).collect(),
        review_items,
    })
}

fn empty_result(security: &Security, issuer: &Issuer, group: &str) -> SecurityResult {
    let missing = || Gate::Missing("not evaluated".into());
    SecurityResult {
        ticker: security.ticker.clone(),
        issuer_id: issuer.id.clone(),
        name: issuer.name.clone(),
        sector_group: group.into(),
        status: F4Status::DataIncomplete,
        reasons: Vec::new(),
        price: None,
        shares: None,
        market_cap: None,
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
        caveats: Vec::new(),
    }
}

/// Per-security measures that need no universe context.
fn measure<'a>(
    snapshot: &Snapshot,
    policy: &Policy,
    security: &'a Security,
    issuer: &'a Issuer,
    group: String,
    years: Vec<Year>,
    representative: bool,
) -> Work<'a> {
    let p = &policy.filter4;
    let mut result = empty_result(security, issuer, &group);
    result.annual_years = years.len();
    result.latest_fiscal_period = years.last().map(|year| year.period_end.clone());
    result.price = usd_price(security);
    let mut work = Work {
        security,
        issuer,
        group,
        years,
        representative,
        result,
        cash_profitability: None,
        accruals: None,
        asset_growth: None,
        real_net_income_avg: None,
        latest_net_income: None,
        blocking_data: Vec::new(),
    };
    let Some(latest) = work.years.last().cloned() else {
        work.result
            .reasons
            .push("no USD annual statements in the snapshot".into());
        return work;
    };
    let price = work.result.price;
    if price.is_none() {
        work.result
            .reasons
            .push("no current USD close price (Alpaca keys missing or no bar)".into());
    }
    let price_date = security.price_date.as_deref().unwrap_or(&snapshot.as_of);
    let factor = split_factor(security, &latest.share_basis_date, price_date);
    let coverage_unverified = security
        .split_history_coverage
        .as_ref()
        .is_some_and(|coverage| !coverage.complete);
    match split_cross_check(security, &latest.share_basis_date, price_date) {
        SplitCheck::Agrees => {}
        SplitCheck::Disagrees(detail) => work.blocking_data.push(detail),
        SplitCheck::Unavailable if coverage_unverified => work.result.caveats.push(
            "split history is not certified complete and could not be cross-checked against split-adjusted prices; share count uses known split events only"
                .into(),
        ),
        SplitCheck::Unavailable => {}
    }
    let shares = latest.shares.zip(factor).and_then(|(s, f)| mul(s, f));
    work.result.shares = shares;
    if shares.is_none() {
        work.result
            .reasons
            .push("latest diluted share count is missing".into());
    }
    let market_cap = price.zip(shares).and_then(|(p, s)| mul(p, s));
    work.result.market_cap = market_cap;
    let enterprise_value = market_cap
        .zip(latest.net_claims())
        .and_then(|(m, c)| add(m, c));
    work.result.enterprise_value = enterprise_value;
    if latest.leases.is_none() || latest.minority.is_none() {
        work.result.caveats.push(
            "finance leases or minority interest not reported; counted as zero in enterprise value"
                .into(),
        );
    }

    // Normalized free cash flow (Step 0): average of the last N years.
    let fcf_years: Vec<Decimal> = work
        .years
        .iter()
        .rev()
        .take(p.normalized_fcf_years)
        .filter_map(Year::fcf)
        .collect();
    let normalized_fcf = if fcf_years.len() >= p.normalized_fcf_years {
        mean(&fcf_years)
    } else {
        work.result.reasons.push(format!(
            "only {} of {} years have operating cash flow and capex",
            fcf_years.len(),
            p.normalized_fcf_years
        ));
        None
    };
    let cpi = policy.data.cpi_series.as_str();
    let mut nominal_years: usize = 0;
    let mut earnings: Vec<Decimal> = Vec::new();
    for year in &work.years {
        let Some(value) = year.net_income else {
            continue;
        };
        match cpi_factor(snapshot, cpi, &year.period_end).and_then(|f| mul(value, f)) {
            Some(real) => earnings.push(real),
            None => {
                nominal_years = nominal_years.saturating_add(1);
                earnings.push(value);
            }
        }
    }
    if nominal_years > 0 {
        work.blocking_data.push(format!(
            "CPI unavailable for {nominal_years} fiscal year(s), so cycle-average earnings cannot be put in current dollars (set FRED_API_KEY)"
        ));
    }
    if latest.interest.is_none() {
        work.result.caveats.push(
            "interest expense not reported; counted as zero in cash profitability and earnings power value".into(),
        );
    }
    if latest.short_investments.is_none() {
        work.result.caveats.push(
            "short-term investments not reported; counted as zero in enterprise value".into(),
        );
    }
    let real_earnings_avg = if earnings.len() >= p.earnings_min_years {
        mean(&earnings)
    } else {
        None
    };
    work.real_net_income_avg = real_earnings_avg;
    work.latest_net_income = latest.net_income;

    let payout_parts = (latest.dividends, latest.buybacks, latest.issuance);
    if latest.operating_cash_flow.is_some()
        && (payout_parts.0.is_none() || payout_parts.1.is_none() || payout_parts.2.is_none())
    {
        work.result.caveats.push(
            "a dividend, buyback or issuance line is not tagged; the untagged line is counted as zero in net payout yield".into(),
        );
    }
    let net_payout = latest.operating_cash_flow.and_then(|_| {
        sub(
            add(
                payout_parts.0.unwrap_or(Decimal::ZERO),
                payout_parts.1.unwrap_or(Decimal::ZERO),
            )?,
            payout_parts.2.unwrap_or(Decimal::ZERO),
        )
    });
    let ebitda = latest
        .operating_income
        .zip(latest.depreciation)
        .and_then(|(o, d)| add(o, d));
    work.result.metrics = CheapnessMetrics {
        normalized_fcf_yield: normalized_fcf.zip(market_cap).and_then(|(f, m)| div(f, m)),
        operating_cash_flow_yield: latest
            .operating_cash_flow
            .zip(market_cap)
            .and_then(|(o, m)| div(o, m)),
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
        .zip(latest.total_assets)
        .filter(|(_, assets)| *assets > Decimal::ZERO)
        .and_then(|(ocf, assets)| div(add(ocf, latest.interest.unwrap_or(Decimal::ZERO))?, assets));
    work.accruals = latest
        .net_income
        .zip(latest.operating_cash_flow)
        .zip(latest.total_assets)
        .filter(|(_, assets)| *assets > Decimal::ZERO)
        .and_then(|((ni, ocf), assets)| div(sub(ni, ocf)?, assets));
    let previous = work
        .years
        .len()
        .checked_sub(2)
        .and_then(|index| work.years.get(index));
    work.asset_growth = previous
        .and_then(|year| year.total_assets)
        .zip(latest.total_assets)
        .filter(|(before, _)| *before > Decimal::ZERO)
        .and_then(|(before, now)| sub(div(now, before)?, Decimal::ONE));
    work
}

type MetricGetter = fn(&CheapnessMetrics) -> Option<Decimal>;

/// Assign universe percentiles for the cheapness composite and the gates that
/// compare a company with the rest of the index.
fn rank_universe(work: &mut [Work<'_>], policy: &Policy) {
    let p = &policy.filter4;
    // Issuer-level ranking: one listing per issuer, standard companies only.
    let eligible: Vec<usize> = work
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            item.representative && item.group == "standard" && item.blocking_data.is_empty()
        })
        .map(|(index, _)| index)
        .collect();
    let metrics: [(MetricGetter, Decimal); 5] = [
        (|m| m.normalized_fcf_yield, p.fcf_weight),
        (|m| m.operating_cash_flow_yield, Decimal::ONE),
        (|m| m.ebitda_to_ev, Decimal::ONE),
        (|m| m.normalized_earnings_yield, Decimal::ONE),
        (|m| m.net_payout_yield, Decimal::ONE),
    ];
    let mut scores: BTreeMap<usize, (Decimal, Decimal, usize)> = BTreeMap::new();
    for (getter, weight) in metrics {
        let values: Vec<(usize, Decimal)> = eligible
            .iter()
            .filter_map(|index| {
                work.get(*index)
                    .and_then(|item| getter(&item.result.metrics).map(|value| (*index, value)))
            })
            .collect();
        for (index, percentile) in percentiles(work, &values) {
            let entry = scores
                .entry(index)
                .or_insert((Decimal::ZERO, Decimal::ZERO, 0));
            if let (Some(total), Some(weights)) = (
                mul(percentile, weight).and_then(|v| add(entry.0, v)),
                add(entry.1, weight),
            ) {
                *entry = (total, weights, entry.2.saturating_add(1));
            }
        }
    }
    let mut composites: Vec<(usize, Decimal, usize)> = scores
        .into_iter()
        .filter(|(index, (_, _, used))| {
            *used >= p.min_metrics
                && work
                    .get(*index)
                    .is_some_and(|item| item.result.metrics.normalized_fcf_yield.is_some())
        })
        .filter_map(|(index, (total, weights, used))| {
            div(total, weights).map(|value| (index, value, used))
        })
        .collect();
    composites.sort_by(|a, b| {
        b.1.cmp(&a.1).then_with(|| {
            let left = work.get(a.0).map(|item| item.result.ticker.as_str());
            let right = work.get(b.0).map(|item| item.result.ticker.as_str());
            left.cmp(&right)
        })
    });
    let ranked = composites.len();
    let cutoff = ceil_count(ranked, p.precheck_fraction);
    let mut by_issuer: BTreeMap<String, Ranking> = BTreeMap::new();
    for (position, (index, composite, used)) in composites.iter().enumerate() {
        if let Some(item) = work.get(*index) {
            by_issuer.insert(
                item.issuer.id.clone(),
                Ranking {
                    composite: Some(composite.round_dp(6)),
                    position: position.checked_add(1),
                    ranked,
                    cutoff_position: cutoff,
                    metrics_used: *used,
                },
            );
        }
    }

    let gate_rank = |getter: fn(&Work<'_>) -> Option<Decimal>,
                     work: &[Work<'_>]|
     -> BTreeMap<String, (usize, usize)> {
        let mut values: Vec<(String, String, Decimal)> = eligible
            .iter()
            .filter_map(|index| work.get(*index))
            .filter_map(|item| {
                getter(item)
                    .map(|value| (item.issuer.id.clone(), item.result.ticker.clone(), value))
            })
            .collect();
        // Descending: position 1 is the highest value.
        values.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.1.cmp(&b.1)));
        let count = values.len();
        values
            .into_iter()
            .enumerate()
            .map(|(position, (issuer, _, _))| (issuer, (position.saturating_add(1), count)))
            .collect()
    };
    let profitability = gate_rank(|item| item.cash_profitability, work);
    let accruals = gate_rank(|item| item.accruals, work);
    let growth = gate_rank(|item| item.asset_growth, work);
    let min_universe = p.min_universe_for_ranking;
    for item in work.iter_mut() {
        if let Some(ranking) = by_issuer.get(&item.issuer.id) {
            item.result.ranking = ranking.clone();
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
                        "cash-based operating profit / assets {} ranks {position} of {count}; below the top half",
                        fmt(item.cash_profitability)
                    ))
                }
            }
            None if item.group != "standard" => Gate::NotApplicable(format!(
                "{} companies are not ranked on cash profitability",
                item.group
            )),
            None => Gate::Missing("operating cash flow or total assets missing".into()),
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
            None => Gate::Missing("net income, operating cash flow or total assets missing".into()),
        };
        let growth_rank = growth.get(&item.issuer.id).copied();
        item.result.gates.asset_growth = asset_growth_gate(item, growth_rank, policy);
    }
}

fn percentiles(work: &[Work<'_>], values: &[(usize, Decimal)]) -> Vec<(usize, Decimal)> {
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| {
        a.1.cmp(&b.1).then_with(|| {
            let left = work.get(a.0).map(|item| item.result.ticker.as_str());
            let right = work.get(b.0).map(|item| item.result.ticker.as_str());
            left.cmp(&right)
        })
    });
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
        let mean_position =
            div(Decimal::from(start.saturating_add(end)), Decimal::TWO).unwrap_or(Decimal::ZERO);
        let percentile = if span == 0 {
            Decimal::ONE
        } else {
            div(mean_position, Decimal::from(span)).unwrap_or(Decimal::ZERO)
        };
        for position in start..=end {
            if let Some((index, _)) = sorted.get(position) {
                result.push((*index, percentile));
            }
        }
        start = end.saturating_add(1);
    }
    result
}

fn roic(year: &Year, tax_rate: Decimal) -> Option<Decimal> {
    let nopat = mul(year.operating_income?, sub(Decimal::ONE, tax_rate)?)?;
    let invested = sub(
        add(
            year.equity?,
            add(year.debt?, year.leases.unwrap_or(Decimal::ZERO))?,
        )?,
        year.cash?,
    )?;
    if invested <= Decimal::ZERO {
        return None;
    }
    div(nopat, invested)
}

fn asset_growth_gate(item: &Work<'_>, rank: Option<(usize, usize)>, policy: &Policy) -> Gate {
    let p = &policy.filter4;
    let Some((position, count)) = rank else {
        return if item.group == "standard" {
            Gate::Missing("two years of total assets are not available".into())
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
    let years = &item.years;
    let latest = years.last();
    let before = years
        .len()
        .checked_sub(2)
        .and_then(|index| years.get(index));
    let increase = latest
        .and_then(|year| year.total_assets)
        .zip(before.and_then(|year| year.total_assets))
        .and_then(|(now, then)| sub(now, then));
    let acquisitions = latest.and_then(|year| year.acquisitions);
    let acquired_share = match (acquisitions, increase) {
        (Some(spent), Some(up)) if up > Decimal::ZERO => div(spent, up),
        // Untagged acquisition spending is unknown, not zero: send to review.
        _ => None,
    };
    let return_on_capital = latest.and_then(|year| roic(year, policy.normalization.tax_rate));
    let cost = policy.valuation.operating_discount_rate;
    match (acquired_share, return_on_capital) {
        (Some(share), Some(r)) if share <= p.organic_acquisition_share_max && r > cost => {
            Gate::Pass(format!(
                "asset growth {} is in the top fifth but organic (acquisitions {} of the increase) with ROIC {} above the {} cost of capital",
                fmt(item.asset_growth),
                fmt(Some(share)),
                fmt(Some(r)),
                cost
            ))
        }
        (Some(share), _) if share > p.organic_acquisition_share_max => Gate::Fail(format!(
            "asset growth {} ranks {position} of {count}; acquisitions are {} of the increase",
            fmt(item.asset_growth),
            fmt(Some(share))
        )),
        (_, Some(r)) if r <= cost => Gate::Fail(format!(
            "asset growth {} ranks {position} of {count}; ROIC {} does not beat the {} cost of capital",
            fmt(item.asset_growth),
            fmt(Some(r)),
            cost
        )),
        _ => Gate::Review(format!(
            "asset growth {} ranks {position} of {count}; whether it is organic with ROIC above the cost of capital cannot be computed",
            fmt(item.asset_growth)
        )),
    }
}

fn dilution_gate(item: &Work<'_>, policy: &Policy) -> Gate {
    let p = &policy.filter4;
    let years = &item.years;
    let Some(latest) = years.last() else {
        return Gate::Missing("no annual statements".into());
    };
    let base_index = years
        .len()
        .checked_sub(p.share_growth_years.saturating_add(1));
    let Some(base) = base_index.and_then(|index| years.get(index)) else {
        return Gate::Missing(format!(
            "fewer than {} years of diluted share counts",
            p.share_growth_years.saturating_add(1)
        ));
    };
    let (Some(now), Some(then)) = (latest.shares, base.shares) else {
        return Gate::Missing("diluted share count missing".into());
    };
    if let SplitCheck::Disagrees(detail) = split_cross_check(
        item.security,
        &base.share_basis_date,
        &latest.share_basis_date,
    ) {
        return Gate::Missing(detail);
    }
    let Some(factor) = split_factor(
        item.security,
        &base.share_basis_date,
        &latest.share_basis_date,
    ) else {
        return Gate::Missing("split ratio unreadable".into());
    };
    let Some(then_adjusted) = mul(then, factor).filter(|value| *value > Decimal::ZERO) else {
        return Gate::Missing("base share count not positive".into());
    };
    let Some(ratio) = div(now, then_adjusted) else {
        return Gate::Missing("share growth not computable".into());
    };
    let Ok(periods) = i32::try_from(p.share_growth_years) else {
        return Gate::Missing("share growth window".into());
    };
    // Compare against compound growth: (1 + max)^years.
    let mut limit = Decimal::ONE;
    for _ in 0..periods {
        match add(Decimal::ONE, p.share_growth_max).and_then(|step| mul(limit, step)) {
            Some(next) => limit = next,
            None => return Gate::Missing("share growth limit overflow".into()),
        }
    }
    let growth = sub(ratio, Decimal::ONE);
    if ratio <= limit {
        return Gate::Pass(format!(
            "diluted shares changed {} over {} years (limit {} a year)",
            fmt(growth),
            p.share_growth_years,
            p.share_growth_max
        ));
    }
    if ratio >= p.suspected_split_ratio {
        return Gate::Review(format!(
            "diluted shares rose {} over {} years with no recorded split; confirm whether an unrecorded split explains it",
            fmt(growth),
            p.share_growth_years
        ));
    }
    if years
        .iter()
        .rev()
        .take(p.share_growth_years)
        .any(|year| year.acquisitions.is_none())
    {
        return Gate::Review(format!(
            "diluted shares rose {} over {} years and acquisition spending is not tagged in every year, so an accretive acquisition cannot be ruled out",
            fmt(growth),
            p.share_growth_years
        ));
    }
    let acquired = years
        .iter()
        .rev()
        .take(p.share_growth_years)
        .filter_map(|year| year.acquisitions)
        .fold(Decimal::ZERO, |total, value| {
            total.checked_add(value).unwrap_or(total)
        });
    let assets = latest.total_assets.unwrap_or(Decimal::ZERO);
    let material = div(acquired, assets).is_some_and(|share| share >= p.material_acquisition_share);
    if material {
        Gate::Review(format!(
            "diluted shares rose {} over {} years alongside material acquisitions ({} of assets); allowed only if the acquisition was clearly accretive",
            fmt(growth),
            p.share_growth_years,
            fmt(div(acquired, assets))
        ))
    } else {
        Gate::Fail(format!(
            "diluted shares rose {} over {} years, above {} a year, with no material acquisition",
            fmt(growth),
            p.share_growth_years,
            p.share_growth_max
        ))
    }
}

fn cash_conversion_gate(item: &Work<'_>, policy: &Policy) -> (Gate, Option<Decimal>) {
    let p = &policy.filter4;
    let recent: Vec<&Year> = item.years.iter().rev().take(p.fcf_ni_years).collect();
    if recent.len() < p.fcf_ni_years {
        return (
            Gate::Missing(format!("fewer than {} years", p.fcf_ni_years)),
            None,
        );
    }
    let fcf: Vec<Decimal> = recent.iter().filter_map(|year| year.fcf()).collect();
    let ni: Vec<Decimal> = recent.iter().filter_map(|year| year.net_income).collect();
    if fcf.len() < p.fcf_ni_years || ni.len() < p.fcf_ni_years {
        return (
            Gate::Missing("free cash flow or net income missing in the window".into()),
            None,
        );
    }
    let (Some(avg_fcf), Some(avg_ni)) = (mean(&fcf), mean(&ni)) else {
        return (Gate::Missing("average not computable".into()), None);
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
    let ratio = div(avg_fcf, avg_ni);
    if ratio.is_some_and(|value| value >= p.fcf_to_net_income_min) {
        (
            Gate::Pass(format!(
                "free cash flow is {} of net income ({}-year average)",
                fmt(ratio),
                p.fcf_ni_years
            )),
            ratio,
        )
    } else {
        (
            Gate::Fail(format!(
                "free cash flow is only {} of net income ({}-year average), below {}",
                fmt(ratio),
                p.fcf_ni_years,
                p.fcf_to_net_income_min
            )),
            ratio,
        )
    }
}

/// Earnings power value (Greenwald): cycle-average unlevered free cash flow
/// with maintenance capex, in current dollars, capitalized at the cost of
/// capital, then bridged to equity once.
fn epv(item: &Work<'_>, snapshot: &Snapshot, policy: &Policy) -> (Option<Decimal>, usize) {
    let p = &policy.filter4;
    let tax = policy.normalization.tax_rate;
    let after_tax = sub(Decimal::ONE, tax).unwrap_or(Decimal::ONE);
    let cpi = policy.data.cpi_series.as_str();
    let flows: Vec<Decimal> = item
        .years
        .iter()
        .rev()
        .take(p.epv_max_years)
        .filter_map(|year| {
            let ocf = year.operating_cash_flow?;
            let maintenance = year.capex?.min(year.depreciation.unwrap_or(year.capex?));
            let interest_back = mul(year.interest.unwrap_or(Decimal::ZERO), after_tax)?;
            let flow = sub(add(ocf, interest_back)?, maintenance)?;
            let factor = cpi_factor(snapshot, cpi, &year.period_end).unwrap_or(Decimal::ONE);
            mul(flow, factor)
        })
        .collect();
    if flows.len() < p.epv_min_years {
        return (None, flows.len());
    }
    (
        mean(&flows).and_then(|flow| div(flow, policy.valuation.operating_discount_rate)),
        flows.len(),
    )
}

fn real_revenue_growth(item: &Work<'_>, snapshot: &Snapshot, policy: &Policy) -> Option<Decimal> {
    let cpi = policy.data.cpi_series.as_str();
    let first = item.years.iter().find(|year| year.revenue.is_some())?;
    let last = item
        .years
        .iter()
        .rev()
        .find(|year| year.revenue.is_some())?;
    let span = last.fiscal_year.checked_sub(first.fiscal_year)?;
    if span < 5 {
        return None;
    }
    let start = mul(
        first.revenue?,
        cpi_factor(snapshot, cpi, &first.period_end)?,
    )?;
    let end = mul(last.revenue?, cpi_factor(snapshot, cpi, &last.period_end)?)?;
    if start <= Decimal::ZERO || end <= Decimal::ZERO {
        return None;
    }
    annual_rate(div(end, start)?, u32::try_from(span).ok()?)
}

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

/// Complete the per-security result once universe ranks exist.
fn finish(
    item: &mut Work<'_>,
    snapshot: &Snapshot,
    policy: &Policy,
    market: &MarketContext,
    hurdle: Option<Decimal>,
    reviews: &mut Vec<ReviewItem>,
) {
    let p = &policy.filter4;
    let ticker = item.result.ticker.clone();
    let mut review =
        |code: &str, blocking: bool, question: String, evidence: Vec<(&str, String)>| {
            reviews.push(ReviewItem {
                id: format!("{ticker}:{code}"),
                ticker: ticker.clone(),
                code: code.into(),
                blocking,
                question,
                evidence: evidence
                    .into_iter()
                    .map(|(key, value)| (key.to_owned(), value))
                    .collect(),
            });
        };

    let (conversion, ratio) = cash_conversion_gate(item, policy);
    item.result.gates.cash_conversion = conversion;
    item.result.valuation.fcf_to_net_income = ratio;
    item.result.gates.dilution = dilution_gate(item, policy);

    // Step 0, gate 2: the normalized FCF yield hurdle.
    let fcf_yield = item.result.metrics.normalized_fcf_yield;
    item.result.fcf_gate = match (fcf_yield, hurdle) {
        (Some(y), Some(h)) if y >= h => Gate::Pass(format!(
            "normalized FCF yield {} meets the {} hurdle",
            fmt(Some(y)),
            fmt(Some(h))
        )),
        (Some(y), Some(h)) => Gate::Fail(format!(
            "normalized FCF yield {} is below the {} hurdle (higher of {} or IG + {})",
            fmt(Some(y)),
            fmt(Some(h)),
            p.min_fcf_yield,
            p.fcf_spread_over_ig
        )),
        (None, _) => Gate::Missing("normalized FCF yield not computable".into()),
        (_, None) => Gate::Missing("investment-grade yield missing (FRED key)".into()),
    };

    // Valuation (Step 1) and margin (Step 2).
    let latest = item.years.last().cloned().unwrap_or_default();
    let shares = item.result.shares;
    let per_share = |value: Option<Decimal>| value.zip(shares).and_then(|(v, s)| div(v, s));
    let ncav = latest
        .current_assets
        .zip(latest.liabilities)
        .and_then(|(a, l)| sub(a, l));
    item.result.valuation.ncav_per_share = per_share(ncav);
    item.result.valuation.tangible_book_per_share = per_share(latest.tangible_equity());
    let invested = latest
        .equity
        .zip(latest.net_claims())
        .and_then(|(e, c)| add(e, c));
    item.result.valuation.invested_capital_per_share = per_share(invested);
    let (epv_ops, epv_years) = epv(item, snapshot, policy);
    item.result.valuation.epv_years = epv_years;
    let bridge = latest.net_claims();
    let epv_equity = epv_ops.zip(bridge).and_then(|(v, c)| sub(v, c));
    item.result.valuation.epv_per_share = per_share(epv_equity);
    let return_on_capital = roic(&latest, policy.normalization.tax_rate);
    item.result.valuation.roic = return_on_capital;
    let cost = policy.valuation.operating_discount_rate;
    let moat = epv_ops.zip(invested).map(|(e, a)| e > a);
    let returns_beat = return_on_capital.map(|r| r > cost);
    let growth =
        real_revenue_growth(item, snapshot, policy).map(|g| g.max(Decimal::ZERO).min(p.growth_cap));
    let growth_value = match (moat, returns_beat, growth, return_on_capital, epv_ops) {
        (Some(true), Some(true), Some(g), Some(r), Some(ops)) if g > Decimal::ZERO => {
            // Greenwald: V = E × (1 − g/ROIC) / (R − g), with E = EPV × R.
            mul(ops, cost)
                .and_then(|e| mul(e, sub(Decimal::ONE, div(g, r)?)?))
                .and_then(|numerator| div(numerator, sub(cost, g)?))
                .zip(bridge)
                .and_then(|(v, c)| sub(v, c))
        }
        _ => None,
    };
    item.result.valuation.growth_allowed = growth_value.is_some();
    item.result.valuation.growth_reason = match (moat, returns_beat, growth) {
        (Some(true), Some(true), Some(g)) if g > Decimal::ZERO => format!(
            "EPV exceeds invested capital and ROIC {} beats the {} cost of capital; growth {} credited",
            fmt(return_on_capital),
            cost,
            fmt(Some(g))
        ),
        (Some(false), _, _) => {
            "EPV does not exceed invested capital: no evidence of a moat, no growth credit".into()
        }
        (_, Some(false), _) => {
            "ROIC does not beat the cost of capital: growth would destroy value, no credit".into()
        }
        _ => "growth credit not computable".into(),
    };
    item.result.valuation.growth_value_per_share = per_share(growth_value);
    let (value, lens) = match (per_share(growth_value), per_share(epv_equity)) {
        (Some(g), Some(e)) if g > e => (Some(g), "growth (Greenwald, needs Filter 6)"),
        (_, Some(e)) => (Some(e), "earnings power value (no growth)"),
        _ => (None, "not computable"),
    };
    item.result.valuation.lens = lens.into();
    item.result.valuation.intrinsic_value_per_share = value.filter(|v| *v > Decimal::ZERO);
    item.result.valuation.margin_cap = policy.margin.provisional_cap;
    let value = item.result.valuation.intrinsic_value_per_share;
    item.result.valuation.trigger_price = value
        .and_then(|v| mul(v, policy.margin.provisional_cap))
        .map(|t| t.round_dp(4));
    let price = item.result.price;
    item.result.valuation.price_to_value = price.zip(value).and_then(|(p, v)| div(p, v));
    item.result.valuation.survives_25pct_error = price
        .zip(value)
        .and_then(|(p, v)| mul(v, sub(Decimal::ONE, policy.margin.value_shock)?).map(|s| p <= s));
    item.result.valuation.net_net = price
        .zip(item.result.valuation.ncav_per_share)
        .map(|(p, n)| n > Decimal::ZERO && p <= n);

    // Step 3 anchors.
    // Unknown market stance is treated as defensive: no quality exception.
    let defensive = market.defensive != Some(false);
    let avg_earnings_ps = per_share(item.real_net_income_avg);
    let normalized_pe = price
        .zip(avg_earnings_ps)
        .filter(|(_, e)| *e > Decimal::ZERO)
        .and_then(|(p, e)| div(p, e));
    let a = &mut item.result.anchors;
    a.fcf_yield_hurdle = hurdle;
    a.fcf_yield_passes = fcf_yield.zip(hurdle).map(|(y, h)| y >= h);
    a.normalized_pe = normalized_pe;
    a.pe_passes = normalized_pe.map(|pe| pe <= p.pe_max);
    a.pe_limit_applied = Some(p.pe_max);
    let quality_exception_possible = !defensive
        && normalized_pe.is_some_and(|pe| pe > p.pe_max && pe <= p.pe_quality_max)
        && fcf_yield.is_some_and(|y| y >= p.quality_min_fcf_yield);
    let book_ps = per_share(latest.equity);
    let pb = price
        .zip(book_ps)
        .filter(|(_, b)| *b > Decimal::ZERO)
        .and_then(|(p, b)| div(p, b));
    let intangible_heavy = latest
        .total_assets
        .filter(|assets| *assets > Decimal::ZERO)
        .and_then(|assets| {
            div(
                add(
                    latest.goodwill.unwrap_or(Decimal::ZERO),
                    latest.intangibles.unwrap_or(Decimal::ZERO),
                )?,
                assets,
            )
        })
        .is_some_and(|share| share >= p.intangible_heavy_fraction);
    let heavy_buyback = latest
        .buybacks
        .zip(item.result.market_cap)
        .and_then(|(b, m)| div(b, m))
        .is_some_and(|share| share >= p.heavy_buyback_yield);
    a.pe_times_pb_applicable = !intangible_heavy && !heavy_buyback && pb.is_some();
    a.pe_times_pb = normalized_pe.zip(pb).and_then(|(pe, pb)| mul(pe, pb));
    a.pe_times_pb_passes = if a.pe_times_pb_applicable {
        a.pe_times_pb
            .map(|value| value <= policy.valuation.pe_book_anchor)
    } else {
        None
    };
    let earnings_yield = item.result.metrics.normalized_earnings_yield;
    let ig = market.ig_yield.map(pct);
    a.earnings_yield_spread = earnings_yield.zip(ig).and_then(|(e, i)| sub(e, i));
    a.earnings_yield_passes = a
        .earnings_yield_spread
        .map(|spread| spread >= policy.valuation.required_ig_spread);
    a.net_payout_positive = item
        .result
        .metrics
        .net_payout_yield
        .map(|value| value > Decimal::ZERO);
    a.price_to_tangible_book = price
        .zip(item.result.valuation.tangible_book_per_share)
        .filter(|(_, t)| *t > Decimal::ZERO)
        .and_then(|(p, t)| div(p, t));
    a.return_on_tangible_equity = item
        .real_net_income_avg
        .zip(latest.tangible_equity())
        .filter(|(_, t)| *t > Decimal::ZERO)
        .and_then(|(n, t)| div(n, t));
    a.ev_to_ebit = item
        .result
        .enterprise_value
        .zip(latest.operating_income)
        .filter(|(_, o)| *o > Decimal::ZERO)
        .and_then(|(ev, o)| div(ev, o));
    let own: Vec<Decimal> = item
        .years
        .iter()
        .filter_map(|year| {
            let close = raw_close_for(item.security, &year.period_end)?;
            // The raw close is from the period-end month; undo any split the
            // filing applied to shares after that month.
            let month_end = format!("{}-31", year.period_end.get(..7)?);
            let restated = split_factor(item.security, &month_end, &year.share_basis_date)?;
            let cap = mul(close, div(year.shares?, restated)?)?;
            let ev = add(cap, year.net_claims()?)?;
            let ebit = year.operating_income.filter(|o| *o > Decimal::ZERO)?;
            div(ev, ebit)
        })
        .collect();
    a.ev_to_ebit_own_years = own.len();
    a.ev_to_ebit_own_median = median(&own);

    // Mispricing signals (Step 4) for the AI and owner.
    if let (Some(latest_ni), Some(avg)) = (item.latest_net_income, item.real_net_income_avg)
        && avg > Decimal::ZERO
        && mul(avg, p.depressed_earnings_fraction).is_some_and(|limit| latest_ni < limit)
    {
        item.result.mispricing_signals.push(format!(
            "temporary earnings depression: latest net income {} is below {} of the cycle average {}",
            fmt(Some(latest_ni)),
            p.depressed_earnings_fraction,
            fmt(Some(avg))
        ));
    }
    if item.group != "standard" {
        item.result
            .mispricing_signals
            .push(format!("complexity: {} accounting", item.group));
    }

    // Status.
    let r = &mut item.result;
    if r.price.is_none() || r.shares.is_none() || r.annual_years == 0 {
        r.status = F4Status::DataIncomplete;
        return;
    }
    if !item.blocking_data.is_empty() {
        r.status = F4Status::DataIncomplete;
        r.reasons.extend(item.blocking_data.iter().cloned());
        return;
    }
    if item.group != "standard" {
        r.status = F4Status::ReviewRequired;
        r.reasons.push(format!(
            "{}: free cash flow does not measure this business's earnings; the Step 0 ranking excludes it",
            item.group
        ));
        review(
            "financial_company",
            true,
            format!(
                "{} is classified {}. Is it cheap on normalized earnings (or funds from operations for a REIT) and price-to-book versus its own history and peers, and is book value reliable?",
                r.name, item.group
            ),
            vec![
                (
                    "normalized_earnings_yield",
                    fmt(r.metrics.normalized_earnings_yield),
                ),
                ("book_to_price", fmt(r.metrics.book_to_price)),
                (
                    "price_to_tangible_book",
                    fmt(r.anchors.price_to_tangible_book),
                ),
                (
                    "return_on_tangible_equity",
                    fmt(r.anchors.return_on_tangible_equity),
                ),
            ],
        );
        return;
    }
    // A gate that cannot be computed is not a passed gate. Checked before the
    // cheapness cut so a lower price can never turn screened_out into
    // data_incomplete.
    let missing: Vec<String> = [
        ("cash profitability", &r.gates.cash_profitability),
        ("cash conversion", &r.gates.cash_conversion),
        ("accruals", &r.gates.accruals),
        ("dilution", &r.gates.dilution),
        ("asset growth", &r.gates.asset_growth),
    ]
    .iter()
    .filter_map(|(name, gate)| match gate {
        Gate::Missing(detail) => Some(format!("{name} ({detail})")),
        _ => None,
    })
    .collect();
    if !missing.is_empty() {
        r.status = F4Status::DataIncomplete;
        r.reasons.push(format!(
            "value-trap gate not computable: {}",
            missing.join("; ")
        ));
        return;
    }
    let in_cheapest = r
        .ranking
        .position
        .is_some_and(|position| position <= r.ranking.cutoff_position);
    if r.ranking.ranked < p.min_universe_for_ranking {
        r.reasons.push(format!(
            "only {} companies have enough data to rank; the cheapest-third test needs {}",
            r.ranking.ranked, p.min_universe_for_ranking
        ));
        r.status = F4Status::DataIncomplete;
        return;
    }
    if r.metrics.normalized_fcf_yield.is_none() {
        r.status = F4Status::DataIncomplete;
        return;
    }
    if let Gate::Missing(detail) = &r.fcf_gate {
        // Never fall back to the bare 6% floor: the hurdle needs the IG yield.
        r.status = F4Status::DataIncomplete;
        r.reasons
            .push(format!("FCF-yield hurdle cannot be applied: {detail}"));
        return;
    }
    if !in_cheapest {
        r.status = F4Status::ScreenedOut;
        r.reasons.push(format!(
            "value composite ranks {} of {}; only the cheapest {} reach full Filter 4 work",
            r.ranking
                .position
                .map_or_else(|| "unranked".into(), |p| p.to_string()),
            r.ranking.ranked,
            r.ranking.cutoff_position
        ));
        return;
    }
    if r.fcf_gate.is_fail() {
        r.status = F4Status::ScreenedOut;
        r.reasons
            .push("normalized FCF yield is below the hurdle".into());
        return;
    }
    let gates = [
        ("cash profitability", &r.gates.cash_profitability),
        ("cash conversion", &r.gates.cash_conversion),
        ("accruals", &r.gates.accruals),
        ("dilution", &r.gates.dilution),
        ("asset growth", &r.gates.asset_growth),
    ];
    let failed: Vec<&str> = gates
        .iter()
        .filter(|(_, gate)| gate.is_fail())
        .map(|(name, _)| *name)
        .collect();
    if !failed.is_empty() {
        r.status = F4Status::ValueTrap;
        r.reasons
            .push(format!("value-trap gate failed: {}", failed.join(", ")));
        return;
    }
    let gate_reviews: Vec<(String, String)> = gates
        .iter()
        .filter_map(|(name, gate)| match gate {
            Gate::Review(detail) => Some(((*name).to_owned(), detail.clone())),
            _ => None,
        })
        .collect();
    if r.valuation.intrinsic_value_per_share.is_none() {
        r.status = F4Status::ScreenedOut;
        r.reasons.push(
            "earnings power value is not positive or not computable: no demonstrated earning power"
                .into(),
        );
        return;
    }
    if !p.earnings_yield_anchor_blocks && r.anchors.earnings_yield_passes == Some(false) {
        r.caveats.push(format!(
            "earnings yield anchor not met: normalized earnings yield exceeds the IG yield by {}, below the {} the framework calls required",
            fmt(r.anchors.earnings_yield_spread),
            policy.valuation.required_ig_spread
        ));
    }
    if p.earnings_yield_anchor_blocks && r.anchors.earnings_yield_passes == Some(false) {
        r.status = F4Status::AnchorFailed;
        r.reasons.push(format!(
            "normalized earnings yield exceeds the IG yield by only {}; {} required",
            fmt(r.anchors.earnings_yield_spread),
            policy.valuation.required_ig_spread
        ));
        return;
    }
    // Blocking gate questions are raised only for companies still in contention.
    let blocked = !gate_reviews.is_empty();
    for (name, detail) in gate_reviews {
        review(
            &format!("gate_{}", name.replace(' ', "_")),
            true,
            format!(
                "{}: {detail}. Does the exception in Filter 4 apply?",
                r.name
            ),
            vec![("gate", name)],
        );
    }
    if r.anchors.pe_passes == Some(false) {
        // Anchors are not rigid screens (only FCF yield is), so the P/E
        // question informs the owner without holding the status.
        r.caveats.push(format!(
            "normalized P/E {} is above the {}x anchor",
            fmt(r.anchors.normalized_pe),
            p.pe_max
        ));
        if quality_exception_possible {
            review(
                "pe_quality_exception",
                false,
                format!(
                    "{} trades at {}x normalized earnings (limit {}x, up to {}x only if Filters 1 and 2 are rated strong). Are both strong?",
                    r.name,
                    fmt(r.anchors.normalized_pe),
                    p.pe_max,
                    p.pe_quality_max
                ),
                vec![("normalized_fcf_yield", fmt(fcf_yield))],
            );
        } else if defensive {
            r.caveats.push(
                "the market is defensive (or its stance is unknown), so no P/E quality exception applies".into(),
            );
        }
    }
    if r.valuation
        .fcf_to_net_income
        .is_some_and(|v| v < p.fcf_to_net_income_min)
        || matches!(r.gates.cash_conversion, Gate::Review(_))
    {
        review(
            "explain_fcf_gap",
            false,
            format!(
                "{}: free cash flow has run below 80% of net income. What explains the gap?",
                r.name
            ),
            vec![("fcf_to_net_income", fmt(r.valuation.fcf_to_net_income))],
        );
    }
    if blocked {
        r.status = F4Status::ReviewRequired;
    } else {
        let price = r.price.unwrap_or(Decimal::ZERO);
        r.status = match r.valuation.trigger_price {
            Some(trigger) if price <= trigger => F4Status::Pass,
            _ => F4Status::WatchPrice,
        };
    }
    // Research effort is spent only near the trigger: passes, blocked results
    // and watchlist names within the policy research band (125% of trigger).
    let in_band = r
        .price
        .zip(r.valuation.trigger_price)
        .and_then(|(price, trigger)| {
            mul(trigger, policy.margin.research_band).map(|band| price <= band)
        })
        .unwrap_or(false);
    let near_trigger = match r.status {
        F4Status::Pass | F4Status::ReviewRequired => true,
        F4Status::WatchPrice => in_band,
        _ => false,
    };
    if near_trigger {
        review(
            "reproduction_cost",
            false,
            format!(
                "{}: what would it cost a new entrant to reproduce this asset base? Earnings power value {} per share vs invested capital {} per share and tangible book {}.",
                r.name,
                fmt(r.valuation.epv_per_share),
                fmt(r.valuation.invested_capital_per_share),
                fmt(r.valuation.tangible_book_per_share)
            ),
            vec![("lens", r.valuation.lens.clone())],
        );
    }
    if r.status == F4Status::Pass {
        review(
            "explain_mispricing",
            true,
            format!(
                "{}: why is the market mispricing this? Name the cause (temporary earnings depression, macro fear, complexity, neglect or forced selling) with evidence.",
                r.name
            ),
            vec![("signals", r.mispricing_signals.join("; "))],
        );
        if r.valuation.growth_allowed && r.valuation.lens.starts_with("growth") {
            review(
                "growth_needs_filter6",
                true,
                format!(
                    "{}: the value relies on growth credit, so Filter 6 must pass.",
                    r.name
                ),
                vec![("growth_reason", r.valuation.growth_reason.clone())],
            );
        }
    }
    if r.caveats.iter().any(|c| c.contains("split history")) && near_trigger {
        review(
            "share_basis",
            false,
            format!(
                "{}: confirm no stock split since the last annual report; the market cap uses {} diluted shares.",
                r.name,
                fmt(r.shares)
            ),
            vec![],
        );
    }
}

fn peer_ev_ebit(work: &mut [Work<'_>]) {
    let mut by_industry: BTreeMap<String, Vec<Decimal>> = BTreeMap::new();
    for item in work
        .iter()
        .filter(|item| item.representative && item.blocking_data.is_empty())
    {
        if let (Some(industry), Some(value)) = (
            item.issuer.industry.as_ref(),
            item.result.anchors.ev_to_ebit,
        ) {
            by_industry.entry(industry.clone()).or_default().push(value);
        }
    }
    for item in work.iter_mut() {
        if let Some(values) = item
            .issuer
            .industry
            .as_ref()
            .and_then(|industry| by_industry.get(industry))
        {
            item.result.anchors.ev_to_ebit_peers = values.len();
            item.result.anchors.ev_to_ebit_peer_median = median(values);
        }
    }
}

fn trend_ranks(work: &mut [Work<'_>], policy: &Policy, as_of: &str) {
    let p = &policy.filter4;
    let mut returns: Vec<(String, Decimal)> = work
        .iter()
        .filter_map(|item| {
            twelve_month_return(item.security, as_of)
                .map(|value| (item.result.ticker.clone(), value))
        })
        .collect();
    returns.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    let count = returns.len();
    let weakest = ceil_count(count, p.trend_bottom_fraction);
    let positions: BTreeMap<String, usize> = returns
        .iter()
        .enumerate()
        .map(|(position, (ticker, _))| (ticker.clone(), position))
        .collect();
    for item in work.iter_mut() {
        let value = twelve_month_return(item.security, as_of);
        item.result.trend.twelve_month_return = value;
        item.result.trend.bottom_fifth = if count < p.min_universe_for_ranking {
            None
        } else {
            positions
                .get(&item.result.ticker)
                .map(|position| *position < weakest)
        };
        if item.result.status == F4Status::Pass && item.result.trend.bottom_fifth == Some(true) {
            item.result.status = F4Status::WatchTrend;
            item.result.reasons.push(format!(
                "passes Filter 4 but the 12-month price change {} is in the weakest fifth; recheck monthly and buy once the trend stabilizes and the price still passes",
                fmt(value)
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
