//! Deterministic extra logic for Filter 4 Steps 0–5:
//! - Greenwald maintenance CapEx estimator and cash-conversion divergence check
//! - SIC-driven P/B ranking enablement and P/E × P/B auto-exemptions
//! - Step 4 mispricing pre-tagger (exact 1.5σ EBIT margin depression, complexity, neglect/forced selling)
//! - 25% margin-of-safety sensitivity stress test

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::model::FilingEvidence;

use super::{MispricingCause, date_days, div, mean, median, mul, sub};

const GREENWALD_LOOKBACK_YEARS: usize = 5;
const EBIT_MIN_SAMPLES: usize = 7;
const EBIT_MAX_SAMPLES: usize = 10;
const COMPLEXITY_LOOKBACK_DAYS: i32 = 365;

// ---------------------------------------------------------------------------
// 1. Greenwald Maintenance CapEx Estimator
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct MaintenanceCapexSample {
    pub period_end: String,
    pub revenue: Option<Decimal>,
    pub capex: Option<Decimal>,
    pub depreciation: Option<Decimal>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct MaintenanceCapexAssessment {
    pub avg_5yr_capex_to_revenue: Option<Decimal>,
    pub greenwald_estimate: Option<Decimal>,
    pub depreciation_floor: Option<Decimal>,
    pub estimated_maintenance_capex: Option<Decimal>,
    pub reported_capex: Option<Decimal>,
    pub relative_divergence: Option<Decimal>,
    pub diverges_sharply: bool,
    pub fcf_conversion_below_min: bool,
    pub needs_review: bool,
    pub review_reasons: Vec<String>,
}

/// Estimates Greenwald maintenance CapEx from up to the latest 5 valid samples
/// (`revenue > 0`, `capex >= 0`), floors against latest depreciation when
/// positive, and checks relative divergence and 3-year FCF-to-NI conversion.
pub fn estimate_greenwald_maintenance_capex(
    samples_chronological: &[MaintenanceCapexSample],
    fcf_to_net_income_3yr: Option<Decimal>,
    divergence_threshold: Decimal,
    fcf_conversion_min: Decimal,
) -> MaintenanceCapexAssessment {
    let avg_5yr_capex_to_revenue = recent_capex_to_revenue_avg(samples_chronological);
    let latest = samples_chronological.last();
    let greenwald_estimate = avg_5yr_capex_to_revenue
        .zip(
            latest
                .and_then(|s| s.revenue)
                .filter(|rev| *rev > Decimal::ZERO),
        )
        .and_then(|(avg, rev)| mul(avg, rev));
    let depreciation_floor = latest
        .and_then(|s| s.depreciation)
        .filter(|d| *d > Decimal::ZERO);
    let estimated_maintenance_capex =
        floor_with_depreciation(greenwald_estimate, depreciation_floor);
    let reported_capex = latest.and_then(|s| s.capex).filter(|c| *c >= Decimal::ZERO);
    let relative_divergence = estimated_maintenance_capex
        .filter(|est| *est > Decimal::ZERO)
        .zip(reported_capex)
        .and_then(|(est, rep)| div(sub(rep, est)?.abs(), est));

    let diverges_sharply =
        relative_divergence.is_some_and(|divergence| divergence > divergence_threshold);
    let fcf_conversion_below_min =
        fcf_to_net_income_3yr.is_some_and(|ratio| ratio < fcf_conversion_min);
    let mut assessment = MaintenanceCapexAssessment {
        avg_5yr_capex_to_revenue,
        greenwald_estimate,
        depreciation_floor,
        estimated_maintenance_capex,
        reported_capex,
        relative_divergence,
        diverges_sharply,
        fcf_conversion_below_min,
        needs_review: diverges_sharply || fcf_conversion_below_min,
        review_reasons: Vec::new(),
    };
    assessment.review_reasons = collect_capex_review_reasons(
        &assessment,
        fcf_to_net_income_3yr,
        divergence_threshold,
        fcf_conversion_min,
    );
    assessment
}

fn floor_with_depreciation(
    greenwald_estimate: Option<Decimal>,
    depreciation_floor: Option<Decimal>,
) -> Option<Decimal> {
    match (greenwald_estimate, depreciation_floor) {
        (Some(greenwald), Some(depr)) => {
            if greenwald >= Decimal::ZERO && depr >= Decimal::ZERO {
                if let (Ok(g_whole), Ok(d_whole)) = (
                    i64::try_from(greenwald.floor()),
                    i64::try_from(depr.floor()),
                ) && g_whole != d_whole
                {
                    let winner = crate::kernel::maintenance_capex_floor_scaled(g_whole, d_whole);
                    return Some(if winner == g_whole { greenwald } else { depr });
                }
                let scale = Decimal::from(10_000_i64);
                if let (Some(g_scaled), Some(d_scaled)) = (mul(greenwald, scale), mul(depr, scale))
                    && g_scaled.fract().is_zero()
                    && d_scaled.fract().is_zero()
                    && let (Ok(g_i64), Ok(d_i64)) =
                        (i64::try_from(g_scaled), i64::try_from(d_scaled))
                {
                    let floored = crate::kernel::maintenance_capex_floor_scaled(g_i64, d_i64);
                    return Some(Decimal::new(floored, 4).normalize());
                }
            }
            Some(greenwald.max(depr))
        }
        (Some(greenwald), None) => Some(greenwald),
        (None, Some(depr)) => Some(depr),
        (None, None) => None,
    }
}

fn recent_capex_to_revenue_avg(
    samples_chronological: &[MaintenanceCapexSample],
) -> Option<Decimal> {
    let mut ratios: Vec<Decimal> = samples_chronological
        .iter()
        .rev()
        .filter_map(|sample| {
            let revenue = sample.revenue.filter(|rev| *rev > Decimal::ZERO)?;
            let capex = sample.capex.filter(|cap| *cap >= Decimal::ZERO)?;
            div(capex, revenue)
        })
        .take(GREENWALD_LOOKBACK_YEARS)
        .collect();
    ratios.reverse();
    mean(&ratios)
}

fn collect_capex_review_reasons(
    assessment: &MaintenanceCapexAssessment,
    fcf_to_net_income_3yr: Option<Decimal>,
    divergence_threshold: Decimal,
    fcf_conversion_min: Decimal,
) -> Vec<String> {
    let mut reasons = Vec::new();
    if assessment.diverges_sharply
        && let (Some(rep), Some(est), Some(rel)) = (
            assessment.reported_capex,
            assessment.estimated_maintenance_capex,
            assessment.relative_divergence,
        )
    {
        reasons.push(format!(
            "reported CapEx ({}) diverges from estimated maintenance CapEx ({}) by {} (threshold {})",
            rep.round_dp(2),
            est.round_dp(2),
            rel.round_dp(4),
            divergence_threshold.round_dp(4),
        ));
    }
    if assessment.fcf_conversion_below_min
        && let Some(ratio) = fcf_to_net_income_3yr
    {
        reasons.push(format!(
            "3-year FCF / net income ({}) is below minimum {}",
            ratio.round_dp(4),
            fcf_conversion_min.round_dp(4),
        ));
    }
    reasons
}

// ---------------------------------------------------------------------------
// 2. SIC-Driven Sector & Anchor Exemptions
// ---------------------------------------------------------------------------

/// Validated 4-digit SEC Standard Industrial Classification (SIC) code.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SicCode(u32);

impl SicCode {
    /// Parses a 4-digit SEC SIC code from an industry label formatted as `"SIC dddd ..."`.
    pub fn parse(industry: Option<&str>) -> Option<Self> {
        let rest = industry?.trim().strip_prefix("SIC ")?;
        let digits = rest.get(..4)?;
        if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        if rest
            .as_bytes()
            .get(4)
            .is_some_and(|byte| byte.is_ascii_digit())
        {
            return None;
        }
        digits.parse::<u32>().ok().map(Self)
    }

    pub fn value(self) -> u32 {
        self.0
    }
}

/// Parses a 4-digit SEC SIC code from an industry label formatted as `"SIC dddd ..."`.
pub fn parse_sic_code(industry: Option<&str>) -> Option<SicCode> {
    SicCode::parse(industry)
}

/// Automatically enables P/B ranking for financials/REITs (`6000..=6799`),
/// utilities (`4900..=4999`), transport (`4000..=4799`), or sector groups
/// `"bank"`, `"insurer"`, or `"equity_reit"`.
/// Delegates SIC range classification to `crate::kernel::pb_ranking_enabled_for_sic_code`.
pub fn pb_ranking_enabled_for_sic(sic: Option<SicCode>, sector_group: &str) -> bool {
    let sic_enabled =
        sic.is_some_and(|code| crate::kernel::pb_ranking_enabled_for_sic_code(code.value()));
    let group_enabled = matches!(sector_group, "bank" | "insurer" | "equity_reit");
    sic_enabled || group_enabled
}

fn pct_label(fraction: Decimal) -> String {
    mul(fraction, Decimal::ONE_HUNDRED).map_or_else(
        || fraction.normalize().to_string(),
        |pct| pct.normalize().to_string(),
    )
}

/// Issuer balance-sheet and payout inputs for `P/E × P/B` auto-exemption checks.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct PePbExemptionInput {
    pub buybacks: Option<Decimal>,
    pub fcf: Option<Decimal>,
    pub buybacks_over_market_cap: Option<Decimal>,
    pub goodwill_plus_intangibles: Option<Decimal>,
    pub total_assets: Option<Decimal>,
}

/// Policy thresholds governing `P/E × P/B` auto-exemption checks.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct ExemptionThresholds {
    pub heavy_buyback_fcf_fraction: Decimal,
    pub heavy_buyback_yield: Decimal,
    pub intangible_heavy_fraction: Decimal,
}

/// Auto-exempts `P/E × P/B <= 22.5` when heavy buybacks or intangible-heavy
/// balance sheets distort book equity.
pub fn pe_times_pb_auto_exemption(
    input: &PePbExemptionInput,
    thresholds: &ExemptionThresholds,
) -> Option<String> {
    let mut reasons = Vec::new();

    let heavy_buyback_fcf = input
        .buybacks
        .zip(input.fcf.filter(|cash| *cash > Decimal::ZERO))
        .and_then(|(repurchases, cash)| div(repurchases, cash))
        .is_some_and(|ratio| ratio > thresholds.heavy_buyback_fcf_fraction);

    let heavy_buyback_cap = input
        .buybacks_over_market_cap
        .is_some_and(|yield_| yield_ >= thresholds.heavy_buyback_yield);

    if heavy_buyback_fcf {
        reasons.push(format!(
            "heavy buybacks (>{}% of FCF) distort book equity",
            pct_label(thresholds.heavy_buyback_fcf_fraction)
        ));
    } else if heavy_buyback_cap {
        reasons.push("heavy buybacks distort book equity".to_owned());
    }

    let intangible_heavy = input
        .goodwill_plus_intangibles
        .zip(input.total_assets.filter(|assets| *assets > Decimal::ZERO))
        .and_then(|(intangibles, assets)| div(intangibles, assets))
        .is_some_and(|ratio| ratio >= thresholds.intangible_heavy_fraction);

    if intangible_heavy {
        reasons.push(format!(
            "intangible-heavy balance sheet (>={}% of assets)",
            pct_label(thresholds.intangible_heavy_fraction)
        ));
    }

    if reasons.is_empty() {
        None
    } else {
        Some(reasons.join("; "))
    }
}

// ---------------------------------------------------------------------------
// 3. Deterministic Step 4 Mispricing Pre-Tagger
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct EbitMarginSample {
    pub period_end: String,
    pub revenue: Option<Decimal>,
    pub operating_income: Option<Decimal>,
}

#[derive(Clone, Debug)]
pub struct MispricingPretagInput<'a> {
    pub margin_samples_chronological: &'a [EbitMarginSample],
    pub filings: &'a [FilingEvidence],
    pub as_of: &'a str,
    pub has_discontinued_ops: bool,
    pub has_restructuring_charge: bool,
    pub bottom_quintile_12m_trend: bool,
    pub market_cap: Option<Decimal>,
    pub small_mid_cap_max: Decimal,
    pub recent_index_drop: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct MispricingPretag {
    pub cause: MispricingCause,
    pub code: &'static str,
    pub detail: String,
}

/// Pre-tags deterministic Step 4 mispricing causes across earnings depression,
/// corporate complexity/events, and neglect/forced selling signals.
pub fn pretag_mispricing_causes(input: &MispricingPretagInput<'_>) -> Vec<MispricingPretag> {
    let mut tags = Vec::new();

    if let Some(tag) = temporary_earnings_depression_tag(input.margin_samples_chronological) {
        tags.push(tag);
    }

    if let Some(tag) = complexity_tag(input) {
        tags.push(tag);
    }

    if input.bottom_quintile_12m_trend {
        tags.push(MispricingPretag {
            cause: MispricingCause::ForcedSelling,
            code: "bottom_quintile_12m_trend",
            detail: "bottom-quintile 12-month price trend".to_owned(),
        });
    }

    if input
        .market_cap
        .is_some_and(|cap| cap > Decimal::ZERO && cap <= input.small_mid_cap_max)
    {
        tags.push(MispricingPretag {
            cause: MispricingCause::Neglect,
            code: "small_mid_cap_tier",
            detail: "small/mid-cap market tier".to_owned(),
        });
    }

    if input.recent_index_drop {
        tags.push(MispricingPretag {
            cause: MispricingCause::ForcedSelling,
            code: "recent_index_drop",
            detail: "recent index removal".to_owned(),
        });
    }

    tags
}

fn latest_ebit_window<'a>(
    samples_chronological: &'a [EbitMarginSample],
) -> Option<Vec<(&'a str, Decimal, Decimal)>> {
    let latest_raw = samples_chronological.last()?;
    if latest_raw.revenue.is_none_or(|rev| rev <= Decimal::ZERO)
        || latest_raw.operating_income.is_none()
    {
        return None;
    }

    let valid: Vec<(&'a str, Decimal, Decimal)> = samples_chronological
        .iter()
        .filter_map(|sample| {
            let revenue = sample.revenue.filter(|rev| *rev > Decimal::ZERO)?;
            let operating_income = sample.operating_income?;
            let margin = div(operating_income, revenue)?;
            Some((sample.period_end.as_str(), revenue, margin))
        })
        .collect();

    let window = valid.get(valid.len().saturating_sub(EBIT_MAX_SAMPLES)..)?;
    if window.len() < EBIT_MIN_SAMPLES {
        return None;
    }
    Some(window.to_vec())
}

fn margin_variance(margins: &[Decimal], mean_margin: Decimal) -> Option<Decimal> {
    let mut squared_diffs = Vec::new();
    squared_diffs.try_reserve(margins.len()).ok()?;
    for margin in margins {
        let diff = sub(*margin, mean_margin)?;
        squared_diffs.push(mul(diff, diff)?);
    }
    mean(&squared_diffs)
}

fn temporary_earnings_depression_tag(
    samples_chronological: &[EbitMarginSample],
) -> Option<MispricingPretag> {
    let window = latest_ebit_window(samples_chronological)?;
    let prior_len = window.len().checked_sub(1)?;
    let prior = window.get(prior_len.checked_sub(1)?)?;
    let latest = window.last()?;
    let (prior_period, prior_revenue, _) = *prior;
    let (latest_period, latest_revenue, latest_margin) = *latest;
    if !date_days(prior_period, latest_period).is_some_and(|days| (350..=380).contains(&days)) {
        return None;
    }
    if latest_revenue < prior_revenue {
        return None;
    }

    let baseline: Vec<Decimal> = window
        .get(..prior_len)?
        .iter()
        .map(|(_, _, margin)| *margin)
        .collect();
    let median_margin = median(&baseline)?;
    if latest_margin >= median_margin {
        return None;
    }

    let mean_margin = mean(&baseline)?;
    let variance = margin_variance(&baseline, mean_margin)?;
    let gap = sub(median_margin, latest_margin)?;
    let gap_sq = mul(gap, gap)?;
    let sigma_sq_threshold = mul(Decimal::new(225, 2), variance)?;

    if variance.is_zero() || gap_sq >= sigma_sq_threshold {
        Some(MispricingPretag {
            cause: MispricingCause::TemporaryEarningsDepression,
            code: "temporary_earnings_depression",
            detail: format!(
                "latest EBIT margin {} is >=1.5 sigma below prior {}-year median {} with flat/growing revenue ({} vs {})",
                latest_margin.round_dp(4),
                baseline.len(),
                median_margin.round_dp(4),
                latest_revenue.round_dp(2),
                prior_revenue.round_dp(2),
            ),
        })
    } else {
        None
    }
}

fn filing_complexity_trigger(filing: &FilingEvidence, as_of: &str) -> Option<String> {
    let within_window =
        date_days(&filing.filing_date, as_of).is_some_and(|days| days <= COMPLEXITY_LOOKBACK_DAYS);
    if !within_window {
        return None;
    }
    let form = filing.form.trim();
    if form == "10" || form.starts_with("10-12B") || form.starts_with("10-12G") {
        return Some(format!("Form {} filed on {}", form, filing.filing_date));
    }
    if matches!(form, "8-K" | "8-K/A")
        && let Some(items) = filing.items.as_deref()
    {
        let has_event_item = items
            .split(|ch: char| !ch.is_ascii_digit() && ch != '.')
            .any(|token| matches!(token, "2.01" | "2.05"));
        if has_event_item {
            return Some(format!(
                "{} items ({}) filed on {}",
                form,
                items.trim(),
                filing.filing_date
            ));
        }
    }
    None
}

fn complexity_tag(input: &MispricingPretagInput<'_>) -> Option<MispricingPretag> {
    let mut triggers: Vec<String> = input
        .filings
        .iter()
        .filter_map(|filing| filing_complexity_trigger(filing, input.as_of))
        .collect();

    if input.has_discontinued_ops {
        triggers.push("discontinued operations reported".to_owned());
    }
    if input.has_restructuring_charge {
        triggers.push("restructuring charge reported".to_owned());
    }

    if triggers.is_empty() {
        None
    } else {
        Some(MispricingPretag {
            cause: MispricingCause::Complexity,
            code: "complexity_corporate_event",
            detail: triggers.join("; "),
        })
    }
}

// ---------------------------------------------------------------------------
// 4. 25% Margin-of-Safety Sensitivity Stress Test
// ---------------------------------------------------------------------------

/// Valuation and yield inputs for the 25% margin-of-safety sensitivity stress test.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct StressTestInput {
    pub current_price: Option<Decimal>,
    pub intrinsic_value_per_share: Option<Decimal>,
    pub normalized_cycle_distributable_cash: Option<Decimal>,
    pub market_cap: Option<Decimal>,
    pub fcf_yield_hurdle: Option<Decimal>,
}

/// Outcome of the 25% margin-of-safety sensitivity stress test.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StressTestOutcome {
    Passed,
    Failed,
    InsufficientData,
}

impl StressTestOutcome {
    pub fn as_option_bool(self) -> Option<bool> {
        match self {
            Self::Passed => Some(true),
            Self::Failed => Some(false),
            Self::InsufficientData => None,
        }
    }
}

/// Evaluates whether either the stressed intrinsic value (`0.75 * IV`) or
/// stressed EPV distributable cash yield (`0.75 * cash / denominator >= hurdle`,
/// where `market_cap` carries positive enterprise value for unlevered EPV cash)
/// clears the 25% margin-of-safety sensitivity stress test.
/// Delegates exact price-margin and outcome lattice resolution to `crate::kernel`.
pub fn evaluate_stress_test_25pct(input: &StressTestInput) -> StressTestOutcome {
    let stress_factor = Decimal::new(75, 2);

    let price_clears = input
        .current_price
        .filter(|price| *price >= Decimal::ZERO)
        .zip(
            input
                .intrinsic_value_per_share
                .filter(|iv| *iv > Decimal::ZERO),
        )
        .and_then(|(price, iv)| {
            let scale = Decimal::from(10_000_i64);
            if let (Some(p_s), Some(iv_s)) = (mul(price, scale), mul(iv, scale))
                && p_s.fract().is_zero()
                && iv_s.fract().is_zero()
                && let (Ok(p_i64), Ok(iv_i64)) = (i64::try_from(p_s), i64::try_from(iv_s))
                && p_i64 <= crate::kernel::MAX_BOUNDED_SCALED_PRICE
                && iv_i64 <= crate::kernel::MAX_BOUNDED_SCALED_PRICE
            {
                return Some(crate::kernel::stress_test_price_margin_ok(p_i64, iv_i64));
            }
            let stressed_iv = mul(iv, stress_factor)?;
            Some(price <= stressed_iv)
        });

    let epv_yield_clears = input
        .normalized_cycle_distributable_cash
        .zip(input.market_cap.filter(|cap| *cap > Decimal::ZERO))
        .zip(input.fcf_yield_hurdle)
        .and_then(|((cash, cap), hurdle)| {
            let stressed_cash = mul(cash, stress_factor)?;
            let stressed_yield = div(stressed_cash, cap)?;
            Some(stressed_yield >= hurdle)
        });

    let encode = |opt: Option<bool>| match opt {
        None => crate::kernel::TRI_ABSENT,
        Some(false) => crate::kernel::TRI_FALSE,
        Some(true) => crate::kernel::TRI_TRUE,
    };
    match crate::kernel::combine_stress_test_outcomes(
        encode(price_clears),
        encode(epv_yield_clears),
    ) {
        crate::kernel::STRESS_PASSED => StressTestOutcome::Passed,
        crate::kernel::STRESS_FAILED => StressTestOutcome::Failed,
        _ => StressTestOutcome::InsufficientData,
    }
}

// ---------------------------------------------------------------------------
// 5. Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        error::{Error, Result},
        model::MarketCapTier,
        policy::Filter4Policy,
    };

    fn ensure(condition: bool, message: &str) -> Result<()> {
        if condition {
            Ok(())
        } else {
            Err(Error::Invalid(message.to_owned()))
        }
    }

    fn ensure_eq<T: PartialEq + std::fmt::Debug>(
        actual: &T,
        expected: &T,
        label: &str,
    ) -> Result<()> {
        if actual == expected {
            Ok(())
        } else {
            Err(Error::Invalid(format!(
                "{label}: expected {expected:?}, got {actual:?}"
            )))
        }
    }

    fn sample(
        period_end: &str,
        revenue: Option<i64>,
        capex: Option<i64>,
        depreciation: Option<i64>,
    ) -> MaintenanceCapexSample {
        MaintenanceCapexSample {
            period_end: period_end.to_owned(),
            revenue: revenue.map(Decimal::from),
            capex: capex.map(Decimal::from),
            depreciation: depreciation.map(Decimal::from),
        }
    }

    fn ebit_sample(
        period_end: &str,
        revenue: Option<i64>,
        operating_income: Option<i64>,
    ) -> EbitMarginSample {
        EbitMarginSample {
            period_end: period_end.to_owned(),
            revenue: revenue.map(Decimal::from),
            operating_income: operating_income.map(Decimal::from),
        }
    }

    fn filing(form: &str, filing_date: &str, items: Option<&str>) -> FilingEvidence {
        FilingEvidence {
            form: form.to_owned(),
            accession: "0000000000-26-000001".to_owned(),
            filing_date: filing_date.to_owned(),
            report_date: Some(filing_date.to_owned()),
            primary_document: "doc.htm".to_owned(),
            items: items.map(str::to_owned),
            amended_annual: false,
            non_reliance: false,
        }
    }

    #[test]
    fn greenwald_capex_normal_and_window_limit() -> Result<()> {
        let policy = Filter4Policy::default();
        let samples = vec![
            sample("2019-12-31", Some(1000), Some(500), Some(40)), // outside 5-yr window
            sample("2020-12-31", Some(1000), Some(50), Some(40)),
            sample("2021-12-31", Some(1100), Some(55), Some(45)),
            sample("2022-12-31", Some(1200), Some(60), Some(50)),
            sample("2023-12-31", Some(1300), Some(65), Some(55)),
            sample("2024-12-31", Some(1400), Some(70), Some(60)),
        ];
        let out = estimate_greenwald_maintenance_capex(
            &samples,
            Some(Decimal::new(95, 2)),
            policy.maintenance_capex_divergence_max,
            policy.fcf_to_net_income_min,
        );
        ensure_eq(
            &out.avg_5yr_capex_to_revenue,
            &Some(Decimal::new(5, 2)),
            "avg_5yr",
        )?;
        ensure_eq(
            &out.greenwald_estimate,
            &Some(Decimal::from(70)),
            "greenwald",
        )?;
        ensure_eq(
            &out.depreciation_floor,
            &Some(Decimal::from(60)),
            "depreciation_floor",
        )?;
        ensure_eq(
            &out.estimated_maintenance_capex,
            &Some(Decimal::from(70)),
            "est_maint_capex",
        )?;
        ensure_eq(
            &out.relative_divergence,
            &Some(Decimal::ZERO),
            "relative_divergence",
        )?;
        ensure(!out.diverges_sharply, "should not diverge sharply")?;
        ensure(
            !out.fcf_conversion_below_min,
            "fcf conversion should be above minimum",
        )?;
        ensure(!out.needs_review, "should not need review")?;
        ensure(
            out.review_reasons.is_empty(),
            "review reasons should be empty",
        )
    }

    #[test]
    fn greenwald_capex_depreciation_floor_and_missing_capex() -> Result<()> {
        let policy = Filter4Policy::default();
        let floored = vec![
            sample("2020-12-31", Some(1000), Some(40), Some(50)),
            sample("2021-12-31", Some(1000), Some(40), Some(50)),
            sample("2022-12-31", Some(1000), Some(40), Some(50)),
            sample("2023-12-31", Some(1000), Some(40), Some(50)),
            sample("2024-12-31", Some(1000), Some(40), Some(90)),
        ];
        let out = estimate_greenwald_maintenance_capex(
            &floored,
            Some(Decimal::new(9, 1)),
            policy.maintenance_capex_divergence_max,
            policy.fcf_to_net_income_min,
        );
        ensure_eq(
            &out.greenwald_estimate,
            &Some(Decimal::from(40)),
            "greenwald estimate",
        )?;
        ensure_eq(
            &out.estimated_maintenance_capex,
            &Some(Decimal::from(90)),
            "depreciation floor",
        )?;
        ensure(out.diverges_sharply, "40 vs 90 exceeds 35% threshold")?;
        ensure(out.needs_review, "sharp divergence triggers review")?;

        let depr_only = vec![sample("2024-12-31", None, None, Some(75))];
        let out_depr = estimate_greenwald_maintenance_capex(
            &depr_only,
            None,
            policy.maintenance_capex_divergence_max,
            policy.fcf_to_net_income_min,
        );
        ensure_eq(&out_depr.greenwald_estimate, &None, "no greenwald estimate")?;
        ensure_eq(
            &out_depr.estimated_maintenance_capex,
            &Some(Decimal::from(75)),
            "depreciation fallback",
        )
    }

    #[test]
    fn greenwald_capex_sharp_divergence_and_low_fcf_conversion_triggers() -> Result<()> {
        let policy = Filter4Policy::default();
        let samples = vec![
            sample("2020-12-31", Some(1000), Some(50), Some(40)),
            sample("2021-12-31", Some(1000), Some(50), Some(40)),
            sample("2022-12-31", Some(1000), Some(50), Some(40)),
            sample("2023-12-31", Some(1000), Some(50), Some(40)),
            sample("2024-12-31", Some(1000), Some(120), Some(40)),
        ];
        let out = estimate_greenwald_maintenance_capex(
            &samples,
            Some(Decimal::new(72, 2)),
            policy.maintenance_capex_divergence_max,
            policy.fcf_to_net_income_min,
        );
        ensure(out.diverges_sharply, "expected sharp divergence")?;
        ensure(
            out.fcf_conversion_below_min,
            "expected FCF conversion below minimum",
        )?;
        ensure(out.needs_review, "expected review")?;
        ensure_eq(&out.review_reasons.len(), &2, "expected 2 review reasons")
    }

    #[test]
    fn sic_parsing_and_pb_ranking_enablement() -> Result<()> {
        ensure_eq(
            &parse_sic_code(Some("SIC 6021 National Commercial Banks")).map(SicCode::value),
            &Some(6021),
            "bank SIC",
        )?;
        ensure_eq(
            &SicCode::parse(Some("SIC 4911")).map(SicCode::value),
            &Some(4911),
            "exact 4 digits",
        )?;
        ensure_eq(
            &parse_sic_code(Some("SIC 60215 Bad")),
            &None,
            "5 digits rejected",
        )?;
        ensure_eq(&parse_sic_code(Some("Banks")), &None, "missing SIC prefix")?;

        ensure(
            pb_ranking_enabled_for_sic(SicCode::parse(Some("SIC 6021")), "standard"),
            "bank SIC enables P/B",
        )?;
        ensure(
            pb_ranking_enabled_for_sic(SicCode::parse(Some("SIC 6798")), "standard"),
            "REIT SIC enables P/B",
        )?;
        ensure(
            pb_ranking_enabled_for_sic(SicCode::parse(Some("SIC 4911")), "standard"),
            "utility SIC enables P/B",
        )?;
        ensure(
            pb_ranking_enabled_for_sic(SicCode::parse(Some("SIC 4512")), "standard"),
            "transport SIC enables P/B",
        )?;
        ensure(
            pb_ranking_enabled_for_sic(None, "equity_reit"),
            "equity_reit enables P/B",
        )?;
        ensure(
            !pb_ranking_enabled_for_sic(SicCode::parse(Some("SIC 7372")), "standard"),
            "software tech SIC off",
        )
    }

    #[test]
    fn pe_times_pb_auto_exemption_cases() -> Result<()> {
        let p = Filter4Policy::default();
        let thresholds = ExemptionThresholds {
            heavy_buyback_fcf_fraction: p.heavy_buyback_fcf_fraction,
            heavy_buyback_yield: p.heavy_buyback_yield,
            intangible_heavy_fraction: p.intangible_heavy_fraction,
        };
        let exempt_fcf = pe_times_pb_auto_exemption(
            &PePbExemptionInput {
                buybacks: Some(Decimal::from(60)),
                fcf: Some(Decimal::from(100)),
                buybacks_over_market_cap: Some(Decimal::new(1, 2)),
                goodwill_plus_intangibles: Some(Decimal::from(100)),
                total_assets: Some(Decimal::from(1000)),
            },
            &thresholds,
        );
        ensure_eq(
            &exempt_fcf,
            &Some("heavy buybacks (>50% of FCF) distort book equity".to_owned()),
            "buybacks > 50% of FCF",
        )?;

        let exempt_intang = pe_times_pb_auto_exemption(
            &PePbExemptionInput {
                buybacks: Some(Decimal::from(10)),
                fcf: Some(Decimal::from(100)),
                buybacks_over_market_cap: Some(Decimal::new(1, 2)),
                goodwill_plus_intangibles: Some(Decimal::from(450)),
                total_assets: Some(Decimal::from(1000)),
            },
            &thresholds,
        );
        ensure_eq(
            &exempt_intang,
            &Some("intangible-heavy balance sheet (>=40% of assets)".to_owned()),
            "intangibles >= 40% of assets",
        )?;

        let exempt_yield = pe_times_pb_auto_exemption(
            &PePbExemptionInput {
                buybacks: Some(Decimal::from(10)),
                fcf: Some(Decimal::from(100)),
                buybacks_over_market_cap: Some(Decimal::new(3, 2)),
                goodwill_plus_intangibles: Some(Decimal::from(200)),
                total_assets: Some(Decimal::from(1000)),
            },
            &thresholds,
        );
        ensure_eq(
            &exempt_yield,
            &Some("heavy buybacks distort book equity".to_owned()),
            "buybacks / market_cap >= heavy_buyback_yield",
        )?;

        let non_exempt = pe_times_pb_auto_exemption(
            &PePbExemptionInput {
                buybacks: Some(Decimal::from(50)),
                fcf: Some(Decimal::from(100)),
                buybacks_over_market_cap: Some(Decimal::new(2, 2)),
                goodwill_plus_intangibles: Some(Decimal::from(399)),
                total_assets: Some(Decimal::from(1000)),
            },
            &thresholds,
        );
        ensure_eq(&non_exempt, &None, "strict boundary should not exempt")
    }

    #[test]
    fn mispricing_pretagger_ebit_depression_requires_flat_or_growing_revenue() -> Result<()> {
        let policy = Filter4Policy::default();
        let growing_rev_samples = vec![
            ebit_sample("2018-12-31", Some(1000), Some(200)),
            ebit_sample("2019-12-31", Some(1000), Some(200)),
            ebit_sample("2020-12-31", Some(1000), Some(200)),
            ebit_sample("2021-12-31", Some(1000), Some(220)),
            ebit_sample("2022-12-31", Some(1000), Some(180)),
            ebit_sample("2023-12-31", Some(1000), Some(200)),
            ebit_sample("2024-12-31", Some(1000), Some(200)),
            ebit_sample("2025-12-31", Some(1050), Some(105)),
        ];
        let input = MispricingPretagInput {
            margin_samples_chronological: &growing_rev_samples,
            filings: &[],
            as_of: "2026-03-01",
            has_discontinued_ops: false,
            has_restructuring_charge: false,
            bottom_quintile_12m_trend: false,
            market_cap: Some(Decimal::from(50_000_000_000_i64)),
            small_mid_cap_max: policy.small_mid_cap_max,
            recent_index_drop: false,
        };
        let tags = pretag_mispricing_causes(&input);
        ensure(
            tags.iter()
                .any(|t| t.cause == MispricingCause::TemporaryEarningsDepression),
            "expected TemporaryEarningsDepression with growing revenue",
        )?;

        // Falling revenue blocks TemporaryEarningsDepression pre-tag.
        let mut falling_rev_samples = growing_rev_samples.clone();
        if let Some(last) = falling_rev_samples.last_mut() {
            last.revenue = Some(Decimal::from(900));
            last.operating_income = Some(Decimal::from(90));
        }
        let falling_input = MispricingPretagInput {
            margin_samples_chronological: &falling_rev_samples,
            ..input
        };
        let falling_tags = pretag_mispricing_causes(&falling_input);
        ensure(
            !falling_tags
                .iter()
                .any(|t| t.cause == MispricingCause::TemporaryEarningsDepression),
            "falling revenue should not tag TemporaryEarningsDepression",
        )?;

        // Zero-variance with prior identical margins and depressed latest margin (7 samples).
        let zero_var_samples = vec![
            ebit_sample("2019-12-31", Some(1000), Some(200)),
            ebit_sample("2020-12-31", Some(1000), Some(200)),
            ebit_sample("2021-12-31", Some(1000), Some(200)),
            ebit_sample("2022-12-31", Some(1000), Some(200)),
            ebit_sample("2023-12-31", Some(1000), Some(200)),
            ebit_sample("2024-12-31", Some(1000), Some(200)),
            ebit_sample("2025-12-31", Some(1000), Some(190)),
        ];
        let zero_var_input = MispricingPretagInput {
            margin_samples_chronological: &zero_var_samples,
            filings: &[],
            as_of: "2026-03-01",
            has_discontinued_ops: false,
            has_restructuring_charge: false,
            bottom_quintile_12m_trend: false,
            market_cap: Some(Decimal::from(50_000_000_000_i64)),
            small_mid_cap_max: policy.small_mid_cap_max,
            recent_index_drop: false,
        };
        let zero_var_tags = pretag_mispricing_causes(&zero_var_input);
        ensure(
            zero_var_tags
                .iter()
                .any(|t| t.cause == MispricingCause::TemporaryEarningsDepression),
            "7-sample depression with flat revenue should tag",
        )?;

        // High-volatility margins where latest dip is within 1.5 sigma should not tag.
        let volatile_samples = vec![
            ebit_sample("2018-12-31", Some(1000), Some(250)),
            ebit_sample("2019-12-31", Some(1000), Some(100)),
            ebit_sample("2020-12-31", Some(1000), Some(250)),
            ebit_sample("2021-12-31", Some(1000), Some(100)),
            ebit_sample("2022-12-31", Some(1000), Some(250)),
            ebit_sample("2023-12-31", Some(1000), Some(100)),
            ebit_sample("2024-12-31", Some(1000), Some(250)),
            ebit_sample("2025-12-31", Some(1000), Some(150)),
        ];
        let volatile_tags = pretag_mispricing_causes(&MispricingPretagInput {
            margin_samples_chronological: &volatile_samples,
            ..zero_var_input
        });
        ensure(
            !volatile_tags
                .iter()
                .any(|t| t.cause == MispricingCause::TemporaryEarningsDepression),
            "dip within 1.5 sigma of volatile margins should not tag",
        )?;

        // Fewer than 7 samples should not tag.
        let Some(short_samples) = zero_var_samples.get(1..) else {
            return Err(Error::Invalid("expected slice".to_owned()));
        };
        let short_tags = pretag_mispricing_causes(&MispricingPretagInput {
            margin_samples_chronological: short_samples,
            ..zero_var_input
        });
        ensure(
            !short_tags
                .iter()
                .any(|t| t.cause == MispricingCause::TemporaryEarningsDepression),
            "fewer than 7 samples should not tag",
        )
    }

    #[test]
    fn mispricing_pretagger_complexity_neglect_and_forced_selling() -> Result<()> {
        let policy = Filter4Policy::default();
        let filings = vec![
            filing("10-12B", "2025-06-15", None),
            filing("8-K", "2025-11-01", Some("2.01,9.01")),
            filing("8-K/A", "2024-01-01", Some("2.05")), // stale (>365 days)
        ];
        let small_cap = Decimal::from(1_500_000_000_i64);
        ensure(
            MarketCapTier::from_market_cap(small_cap).is_small_or_mid(),
            "1.5B should be small/mid tier",
        )?;
        let input = MispricingPretagInput {
            margin_samples_chronological: &[],
            filings: &filings,
            as_of: "2026-03-01",
            has_discontinued_ops: false,
            has_restructuring_charge: true,
            bottom_quintile_12m_trend: true,
            market_cap: Some(small_cap),
            small_mid_cap_max: policy.small_mid_cap_max,
            recent_index_drop: true,
        };
        let tags = pretag_mispricing_causes(&input);
        ensure(
            tags.iter().any(|t| {
                t.cause == MispricingCause::Complexity
                    && t.detail.contains("10-12B")
                    && t.detail.contains("2.01")
            }),
            "expected Complexity tag with Form 10-12B and 8-K 2.01",
        )?;
        ensure(
            tags.iter()
                .any(|t| t.detail == "bottom-quintile 12-month price trend"),
            "expected bottom-quintile trend tag",
        )?;
        ensure(
            tags.iter().any(|t| {
                t.cause == MispricingCause::Neglect && t.detail == "small/mid-cap market tier"
            }),
            "expected small/mid-cap Neglect tag",
        )?;
        ensure(
            tags.iter().any(|t| {
                t.cause == MispricingCause::ForcedSelling && t.detail == "recent index removal"
            }),
            "expected ForcedSelling index removal tag",
        )?;

        // Stale 8-K 2.05 alone (>365 days) without flags should not trigger Complexity.
        let stale_filings = vec![filing("8-K", "2024-01-01", Some("2.05"))];
        let stale_input = MispricingPretagInput {
            margin_samples_chronological: &[],
            filings: &stale_filings,
            as_of: "2026-03-01",
            has_discontinued_ops: false,
            has_restructuring_charge: false,
            bottom_quintile_12m_trend: false,
            market_cap: Some(Decimal::from(50_000_000_000_i64)),
            small_mid_cap_max: policy.small_mid_cap_max,
            recent_index_drop: false,
        };
        ensure(
            pretag_mispricing_causes(&stale_input).is_empty(),
            "stale filing without flags should emit no pretags",
        )
    }

    #[test]
    fn stress_test_25pct_cases() -> Result<()> {
        let price_clear = evaluate_stress_test_25pct(&StressTestInput {
            current_price: Some(Decimal::from(75)),
            intrinsic_value_per_share: Some(Decimal::from(100)),
            ..StressTestInput::default()
        });
        ensure_eq(
            &price_clear,
            &StressTestOutcome::Passed,
            "price clears at exact 25% discount",
        )?;
        ensure_eq(
            &price_clear.as_option_bool(),
            &Some(true),
            "Passed maps to Some(true)",
        )?;

        let epv_clear = evaluate_stress_test_25pct(&StressTestInput {
            current_price: Some(Decimal::from(80)),
            intrinsic_value_per_share: Some(Decimal::from(100)),
            normalized_cycle_distributable_cash: Some(Decimal::from(120)),
            market_cap: Some(Decimal::from(1000)),
            fcf_yield_hurdle: Some(Decimal::new(8, 2)),
        });
        ensure_eq(&epv_clear, &StressTestOutcome::Passed, "EPV yield passes")?;

        let both_fail = evaluate_stress_test_25pct(&StressTestInput {
            current_price: Some(Decimal::from(80)),
            intrinsic_value_per_share: Some(Decimal::from(100)),
            normalized_cycle_distributable_cash: Some(Decimal::from(80)),
            market_cap: Some(Decimal::from(1000)),
            fcf_yield_hurdle: Some(Decimal::new(8, 2)),
        });
        ensure_eq(&both_fail, &StressTestOutcome::Failed, "both fail")?;
        ensure_eq(
            &both_fail.as_option_bool(),
            &Some(false),
            "Failed maps to Some(false)",
        )?;

        let missing = evaluate_stress_test_25pct(&StressTestInput {
            current_price: Some(Decimal::from(80)),
            ..StressTestInput::default()
        });
        ensure_eq(
            &missing,
            &StressTestOutcome::InsufficientData,
            "missing inputs return InsufficientData",
        )?;
        ensure_eq(
            &missing.as_option_bool(),
            &None,
            "InsufficientData maps to None",
        )
    }
}

#[cfg(test)]
mod proptests {
    use proptest::prelude::*;
    use rust_decimal::Decimal;

    use super::{
        ExemptionThresholds, MaintenanceCapexSample, PePbExemptionInput, SicCode, StressTestInput,
        StressTestOutcome, estimate_greenwald_maintenance_capex, evaluate_stress_test_25pct,
        pb_ranking_enabled_for_sic, pe_times_pb_auto_exemption,
    };
    use crate::kernel;

    proptest! {
        #[test]
        fn sic_pb_ranking_matches_exact_industry_ranges_and_sector_overrides(
            sic in 0_u32..=9999_u32,
        ) {
            let label = format!("SIC {sic:04} Sample Industry");
            let parsed = SicCode::parse(Some(&label));
            prop_assert_eq!(parsed.map(SicCode::value), Some(sic));
            let expected_by_sic = (6000..=6799).contains(&sic)
                || (4900..=4999).contains(&sic)
                || (4000..=4799).contains(&sic);
            prop_assert_eq!(pb_ranking_enabled_for_sic(parsed, "standard"), expected_by_sic);
            prop_assert_eq!(pb_ranking_enabled_for_sic(parsed, "industrial"), expected_by_sic);
            prop_assert_eq!(kernel::pb_ranking_enabled_for_sic_code(sic), expected_by_sic);
            prop_assert!(pb_ranking_enabled_for_sic(parsed, "bank"));
            prop_assert!(pb_ranking_enabled_for_sic(parsed, "insurer"));
            prop_assert!(pb_ranking_enabled_for_sic(parsed, "equity_reit"));
        }

        #[test]
        fn stress_test_25pct_covers_price_epv_negative_and_fractional_fallback(
            price_micro in -50_000_i64..=5_000_000_i64,
            iv_micro in 0_i64..=5_000_000_i64,
            epv_cash in proptest::option::of(0_i64..=5_000_000_i64),
            mcap in 1_i64..=50_000_000_i64,
            hurdle_bps in 100_i64..=2_000_i64,
        ) {
            let price = Decimal::new(price_micro, 5);
            let iv = Decimal::new(iv_micro, 5);
            let hurdle = Decimal::new(hurdle_bps, 4);
            let outcome = evaluate_stress_test_25pct(&StressTestInput {
                current_price: Some(price),
                intrinsic_value_per_share: Some(iv),
                normalized_cycle_distributable_cash: epv_cash.map(Decimal::from),
                market_cap: Some(Decimal::from(mcap)),
                fcf_yield_hurdle: Some(hurdle),
            });
            let price_ok = if price_micro >= 0 && iv_micro > 0 {
                Some(i128::from(price_micro) * 4 <= i128::from(iv_micro) * 3)
            } else {
                None
            };
            let epv_ok = epv_cash.map(|cash| {
                let stressed_cash = Decimal::from(cash) * Decimal::new(75, 2);
                stressed_cash / Decimal::from(mcap) >= hurdle
            });
            let expected = match (price_ok, epv_ok) {
                (Some(true), _) | (_, Some(true)) => StressTestOutcome::Passed,
                (Some(false), _) | (_, Some(false)) => StressTestOutcome::Failed,
                (None, None) => StressTestOutcome::InsufficientData,
            };
            prop_assert_eq!(outcome, expected);
            if price_micro < 0 && epv_cash.is_none() {
                prop_assert_eq!(outcome, StressTestOutcome::InsufficientData);
            }
        }

        #[test]
        fn greenwald_maintenance_capex_multi_year_lookback_and_depreciation_floor(
            rows in prop::collection::vec((100_i64..=10_000_000_i64, 0_i64..=5_000_000_i64, 1_i64..=5_000_000_i64), 1..=8),
            fcf_ni_bps in 0_i64..=20_000_i64,
        ) {
            let samples: Vec<MaintenanceCapexSample> = rows
                .iter()
                .enumerate()
                .map(|(idx, (rev, capex, depr))| MaintenanceCapexSample {
                    period_end: format!("{}-12-31", 2018_usize.saturating_add(idx)),
                    revenue: Some(Decimal::from(*rev)),
                    capex: Some(Decimal::from(*capex)),
                    depreciation: Some(Decimal::from(*depr)),
                })
                .collect();
            let threshold = Decimal::new(35, 2);
            let min_conv = Decimal::new(80, 2);
            let fcf_ni = Decimal::new(fcf_ni_bps, 4);
            let out = estimate_greenwald_maintenance_capex(&samples, Some(fcf_ni), threshold, min_conv);
            prop_assert!(out.estimated_maintenance_capex.is_some());
            if let (Some(est), Some((_, _, latest_depr))) = (out.estimated_maintenance_capex, rows.last()) {
                prop_assert!(est >= Decimal::from(*latest_depr));
                if let Some(g) = out.greenwald_estimate {
                    prop_assert!(est >= g);
                    prop_assert_eq!(est, g.max(Decimal::from(*latest_depr)));
                }
            }
            prop_assert!(out.avg_5yr_capex_to_revenue.is_some());
            prop_assert_eq!(out.needs_review, out.diverges_sharply || out.fcf_conversion_below_min);
            prop_assert_eq!(out.fcf_conversion_below_min, fcf_ni < min_conv);
        }

        #[test]
        fn pe_pb_auto_exemption_triggers_monotonically_above_thresholds(
            buybacks in 0_i64..=1_000_000_i64,
            fcf in 1_i64..=1_000_000_i64,
            intangibles in 0_i64..=1_000_000_i64,
            assets in 1_i64..=1_000_000_i64,
        ) {
            let thresholds = ExemptionThresholds {
                heavy_buyback_fcf_fraction: Decimal::new(50, 2),
                heavy_buyback_yield: Decimal::new(5, 2),
                intangible_heavy_fraction: Decimal::new(40, 2),
            };
            let input = PePbExemptionInput {
                buybacks: Some(Decimal::from(buybacks)),
                fcf: Some(Decimal::from(fcf)),
                buybacks_over_market_cap: None,
                goodwill_plus_intangibles: Some(Decimal::from(intangibles)),
                total_assets: Some(Decimal::from(assets)),
            };
            let exempt = pe_times_pb_auto_exemption(&input, &thresholds).is_some();
            let expected = (buybacks.saturating_mul(2) > fcf)
                || (intangibles.saturating_mul(5) >= assets.saturating_mul(2));
            prop_assert_eq!(exempt, expected);
        }
    }
}
