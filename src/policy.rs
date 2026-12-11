use std::{collections::BTreeMap, fs::File, io::Read, path::Path};

use rust_decimal::Decimal;
use serde::Deserialize;

use crate::error::{Error, Result};
use crate::model::MAX_YEARS;

const MAX_POLICY_BYTES: u64 = 256 * 1024;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub version: u32,
    pub normalization: NormalizationPolicy,
    pub valuation: ValuationPolicy,
    pub margin: MarginPolicy,
    pub research: ResearchPolicy,
    pub data: DataPolicy,
    pub quality: QualityPolicy,
    pub sector_groups: BTreeMap<String, String>,
    #[serde(default)]
    pub issuer_sector_groups: BTreeMap<String, String>,
    pub circle_of_competence: Vec<Exclusion>,
    /// Revised Filter 4 thresholds. Older policy files omit the section and
    /// get the defaults below.
    #[serde(default)]
    pub filter4: Filter4Policy,
}

/// Every threshold of the revised Filter 4, with the framework defaults.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Filter4Policy {
    /// Step 0: fraction of the ranked universe that reaches full F4 work.
    pub precheck_fraction: Decimal,
    /// Weight of normalized FCF yield in the value composite.
    pub fcf_weight: Decimal,
    /// Fewest of the five cheapness metrics needed for a composite.
    pub min_metrics: usize,
    pub min_fcf_yield: Decimal,
    pub fcf_spread_over_ig: Decimal,
    pub normalized_fcf_years: usize,
    pub earnings_min_years: usize,
    pub epv_min_years: usize,
    pub epv_max_years: usize,
    pub cash_profitability_keep_fraction: Decimal,
    pub fcf_to_net_income_min: Decimal,
    pub fcf_ni_years: usize,
    pub accruals_worst_fraction: Decimal,
    pub share_growth_max: Decimal,
    pub share_growth_years: usize,
    /// A share-count ratio at or above this over the window is treated as a
    /// possible unrecorded split and sent for review instead of failing.
    pub suspected_split_ratio: Decimal,
    /// Acquisitions in the window at or above this share of total assets make
    /// the dilution exception worth reviewing.
    pub material_acquisition_share: Decimal,
    pub asset_growth_worst_fraction: Decimal,
    /// Asset growth counts as organic when acquisitions are at most this share
    /// of the increase in total assets.
    pub organic_acquisition_share_max: Decimal,
    /// Cap on real revenue growth credited in the Greenwald growth value.
    pub growth_cap: Decimal,
    pub defensive_cape: Decimal,
    pub pe_max: Decimal,
    pub pe_quality_max: Decimal,
    pub quality_min_fcf_yield: Decimal,
    /// Buybacks at or above this share of market cap make P/E × P/B inapplicable.
    pub heavy_buyback_yield: Decimal,
    /// Goodwill plus intangibles at or above this share of assets make P/E × P/B inapplicable.
    pub intangible_heavy_fraction: Decimal,
    pub earnings_yield_anchor_blocks: bool,
    pub trend_bottom_fraction: Decimal,
    /// Latest earnings below this fraction of the cycle average signal a
    /// temporary earnings depression.
    pub depressed_earnings_fraction: Decimal,
    /// Fewest companies needed before a universe rank is meaningful.
    pub min_universe_for_ranking: usize,
    /// Optional minimum USD market cap for inclusion in Step 0 universe percentile ranks
    /// (e.g., 50_000_000 excludes sub-$50M illiquid nano-caps). None preserves all equities.
    pub min_investable_market_cap: Option<Decimal>,
    /// Whether foreign-private 20-F/40-F filers are retained in full-US universe discovery.
    pub include_foreign_private_issuers: bool,
    /// Buybacks exceeding this share of FCF auto-exempt P/E × P/B <= 22.5 (default 0.50).
    pub heavy_buyback_fcf_fraction: Decimal,
    /// Relative divergence between reported CapEx and Greenwald maintenance CapEx
    /// above which an automatic ReviewItem is emitted (default 0.35).
    pub maintenance_capex_divergence_max: Decimal,
    /// Upper market-cap threshold (USD) tagging small/mid-cap neglect candidates (default $10B).
    pub small_mid_cap_max: Decimal,
}

impl Default for Filter4Policy {
    fn default() -> Self {
        Self {
            precheck_fraction: Decimal::new(333_333, 6),
            fcf_weight: Decimal::TWO,
            min_metrics: 3,
            min_fcf_yield: Decimal::new(6, 2),
            fcf_spread_over_ig: Decimal::new(15, 3),
            normalized_fcf_years: 5,
            earnings_min_years: 5,
            epv_min_years: 7,
            epv_max_years: 10,
            cash_profitability_keep_fraction: Decimal::new(5, 1),
            fcf_to_net_income_min: Decimal::new(8, 1),
            fcf_ni_years: 3,
            accruals_worst_fraction: Decimal::new(333_333, 6),
            share_growth_max: Decimal::new(2, 2),
            share_growth_years: 3,
            suspected_split_ratio: Decimal::new(18, 1),
            material_acquisition_share: Decimal::new(1, 1),
            asset_growth_worst_fraction: Decimal::new(2, 1),
            organic_acquisition_share_max: Decimal::new(25, 2),
            growth_cap: Decimal::new(4, 2),
            defensive_cape: Decimal::from(30),
            pe_max: Decimal::from(15),
            pe_quality_max: Decimal::from(20),
            quality_min_fcf_yield: Decimal::new(5, 2),
            heavy_buyback_yield: Decimal::new(3, 2),
            intangible_heavy_fraction: Decimal::new(4, 1),
            earnings_yield_anchor_blocks: false,
            trend_bottom_fraction: Decimal::new(2, 1),
            depressed_earnings_fraction: Decimal::new(7, 1),
            min_universe_for_ranking: 30,
            min_investable_market_cap: None,
            include_foreign_private_issuers: false,
            heavy_buyback_fcf_fraction: Decimal::new(5, 1),
            maintenance_capex_divergence_max: Decimal::new(35, 2),
            small_mid_cap_max: Decimal::from(10_000_000_000_i64),
        }
    }
}

impl Filter4Policy {
    pub fn validate(&self) -> Result<()> {
        let unit = |value: Decimal| value > Decimal::ZERO && value <= Decimal::ONE;
        let fractions = [
            self.precheck_fraction,
            self.cash_profitability_keep_fraction,
            self.accruals_worst_fraction,
            self.asset_growth_worst_fraction,
            self.trend_bottom_fraction,
            self.depressed_earnings_fraction,
            self.organic_acquisition_share_max,
            self.fcf_to_net_income_min,
            self.intangible_heavy_fraction,
            self.material_acquisition_share,
        ];
        let rates = [
            self.min_fcf_yield,
            self.fcf_spread_over_ig,
            self.share_growth_max,
            self.growth_cap,
            self.quality_min_fcf_yield,
            self.heavy_buyback_yield,
        ];
        if !fractions.into_iter().all(unit)
            || !rates
                .into_iter()
                .all(|rate| rate >= Decimal::ZERO && rate < Decimal::ONE)
            || self.fcf_weight <= Decimal::ZERO
            || !(1..=5).contains(&self.min_metrics)
            || !(1..=10).contains(&self.normalized_fcf_years)
            || !(1..=10).contains(&self.earnings_min_years)
            || !(1..=10).contains(&self.fcf_ni_years)
            || !(1..=10).contains(&self.share_growth_years)
            || self.epv_min_years == 0
            || self.epv_min_years > self.epv_max_years
            || self.epv_max_years > 10
            || self.pe_max <= Decimal::ZERO
            || self.pe_quality_max < self.pe_max
            || self.defensive_cape <= Decimal::ZERO
            || self.suspected_split_ratio <= Decimal::ONE
            || !(2..=15_000).contains(&self.min_universe_for_ranking)
            || !unit(self.heavy_buyback_fcf_fraction)
            || self.maintenance_capex_divergence_max <= Decimal::ZERO
            || self.small_mid_cap_max <= Decimal::ZERO
            || self
                .min_investable_market_cap
                .is_some_and(|floor| floor < Decimal::ZERO)
        {
            return Err(Error::Invalid(
                "filter4 policy value outside its supported range".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NormalizationPolicy {
    pub tax_rate: Decimal,
    pub earnings_base: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValuationPolicy {
    pub operating_discount_rate: Decimal,
    pub sector_discount_rate: Decimal,
    pub growth_years: u32,
    pub growth_cap: Decimal,
    pub reinvestment_min: Decimal,
    pub reinvestment_max: Decimal,
    pub book_multiple_cap: Decimal,
    pub reit_maintenance_allowance: Decimal,
    pub pe_anchor: Decimal,
    pub pe_book_anchor: Decimal,
    pub required_ig_spread: Decimal,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarginPolicy {
    pub tier_a: Decimal,
    pub tier_b: Decimal,
    pub tier_c: Decimal,
    pub provisional_cap: Decimal,
    pub value_shock: Decimal,
    pub research_band: Decimal,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResearchPolicy {
    pub unknown_share: Decimal,
    pub audit_sample_size: usize,
    pub light_pack_token_cap: usize,
    pub near_anchor_fraction: Decimal,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DataPolicy {
    pub requested_annual_years: usize,
    pub minimum_annual_years: usize,
    pub target_annual_years: usize,
    pub max_attempts: u32,
    pub timeout_seconds: u64,
    pub feed_spacing_ms: u64,
    pub sec_spacing_ms: u64,
    pub reconciliation_tolerance: Decimal,
    pub oldest_price_trading_days: u32,
    pub cpi_series: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QualityPolicy {
    pub low_return_years: usize,
    pub loss_years: usize,
    pub revenue_decline: Decimal,
    pub dilution_rate: Decimal,
    pub dilution_years: u32,
    pub restatement_years: u32,
    pub goodwill_equity_fraction: Decimal,
    pub capex_depreciation_multiple: Decimal,
    pub high_capex_years: usize,
    pub stressed_interest_coverage: Decimal,
    pub stressed_income_fraction: Decimal,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Exclusion {
    pub issuer_id: String,
    pub reason: String,
}

pub fn load(path: &Path) -> Result<(Policy, Vec<u8>)> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_POLICY_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).map_err(|_| Error::Limit("policy bytes".into()))?
        > MAX_POLICY_BYTES
    {
        return Err(Error::Limit("policy exceeds 256 KiB".into()));
    }
    let text =
        std::str::from_utf8(&bytes).map_err(|_| Error::Invalid("policy must be UTF-8".into()))?;
    let policy: Policy = toml::from_str(text)?;
    policy.validate()?;
    Ok((policy, bytes))
}

impl Policy {
    /// Validate the December 2026 Filter 4 rules while keeping legacy runs replayable.
    pub fn validate_filter4(&self) -> Result<()> {
        self.validate()?;
        let f4 = &self.filter4;
        f4.validate()?;
        let caps = [
            self.margin.tier_a,
            self.margin.tier_b,
            self.margin.tier_c,
            self.margin.provisional_cap,
        ];
        if caps
            .iter()
            .any(|cap| *cap <= Decimal::ZERO || *cap > Decimal::new(66, 2))
        {
            return Err(Error::Invalid(
                "Filter 4 purchase caps must be positive and at most 66% of intrinsic value".into(),
            ));
        }
        if self.margin.value_shock != Decimal::new(25, 2) {
            return Err(Error::Invalid(
                "Filter 4 requires a 25% intrinsic-value stress".into(),
            ));
        }
        if f4.precheck_fraction > Decimal::new(333_333, 6)
            || f4.fcf_weight != Decimal::TWO
            || f4.min_fcf_yield < Decimal::new(6, 2)
            || f4.fcf_spread_over_ig < Decimal::new(15, 3)
            || f4.normalized_fcf_years != 5
            || f4.earnings_min_years < 5
            || f4.epv_min_years < 7
            || f4.cash_profitability_keep_fraction > Decimal::new(5, 1)
            || f4.fcf_to_net_income_min < Decimal::new(8, 1)
            || f4.fcf_ni_years != 3
            || f4.accruals_worst_fraction < Decimal::new(333_333, 6)
            || f4.share_growth_max > Decimal::new(2, 2)
            || f4.share_growth_years != 3
            || f4.asset_growth_worst_fraction < Decimal::new(2, 1)
            || f4.defensive_cape > Decimal::from(30)
            || f4.pe_max > Decimal::from(15)
            || f4.pe_quality_max > Decimal::from(20)
            || f4.quality_min_fcf_yield < Decimal::new(5, 2)
            || f4.trend_bottom_fraction < Decimal::new(2, 1)
        {
            return Err(Error::Invalid(
                "Filter 4 policy weakens a December 2026 rule floor or ceiling".into(),
            ));
        }
        Ok(())
    }

    pub fn sector_group(&self, id: &str, industry: Option<&str>) -> Option<&str> {
        self.issuer_sector_groups
            .get(id)
            .or_else(|| industry.and_then(|i| self.sector_groups.get(i)))
            .map(String::as_str)
    }
    pub fn validate(&self) -> Result<()> {
        if self.version != 1 {
            return Err(Error::Invalid("unsupported policy version".into()));
        }
        if self.normalization.earnings_base != "average_margin_times_latest_revenue" {
            return Err(Error::Invalid("unsupported operating earnings base".into()));
        }
        let groups = [
            "standard",
            "bank",
            "insurer",
            "equity_reit",
            "classification_required",
        ];
        if self
            .sector_groups
            .values()
            .chain(self.issuer_sector_groups.values())
            .any(|g| !groups.contains(&g.as_str()))
            || self.issuer_sector_groups.len() > 15_000
        {
            return Err(Error::Invalid(
                "unsupported sector group or too many issuer overrides".into(),
            ));
        }
        if !(256..=100000).contains(&self.research.light_pack_token_cap)
            || self.research.audit_sample_size > 100
            || !(1..=40).contains(&self.quality.dilution_years)
            || !(1..=40).contains(&self.quality.restatement_years)
            || self.valuation.book_multiple_cap <= Decimal::ZERO
            || self.quality.capex_depreciation_multiple <= Decimal::ZERO
        {
            return Err(Error::Invalid(
                "research or valuation policy outside supported bounds".into(),
            ));
        }
        self.validate_ingestion()?;
        self.validate_investment_ranges()?;
        self.filter4.validate()?;
        if self.sector_groups.len() > 2_048 || self.circle_of_competence.len() > 15_000 {
            return Err(Error::Limit("policy mapping or exclusion count".into()));
        }
        for exclusion in &self.circle_of_competence {
            if exclusion.issuer_id.trim().is_empty() || exclusion.reason.trim().is_empty() {
                return Err(Error::Invalid(
                    "exclusions require an issuer id and a logged reason".into(),
                ));
            }
        }
        Ok(())
    }

    fn validate_ingestion(&self) -> Result<()> {
        let data = &self.data;
        if data.minimum_annual_years == 0
            || data.minimum_annual_years > data.target_annual_years
            || data.target_annual_years > data.requested_annual_years
            || data.requested_annual_years > MAX_YEARS
        {
            return Err(Error::Invalid(
                "history bounds require 0 < minimum <= target <= requested <= 40".into(),
            ));
        }
        if !(1..=3).contains(&data.max_attempts)
            || !(1..=60).contains(&data.timeout_seconds)
            || !(105..=10_000).contains(&data.sec_spacing_ms)
            || !(200..=10_000).contains(&data.feed_spacing_ms)
        {
            return Err(Error::Invalid(
                "HTTP bounds: 1–3 attempts, 1–60 second timeout, 105–10000 ms SEC spacing, 200–10000 ms feed spacing".into(),
            ));
        }
        if data.cpi_series != "CPIAUCSL" {
            return Err(Error::Invalid(
                "the CPI adapter supports CPIAUCSL; other series require an explicit source adapter".into(),
            ));
        }
        if !(1..=30).contains(&data.oldest_price_trading_days) {
            return Err(Error::Invalid("price age must be 1–30 trading days".into()));
        }
        Ok(())
    }

    fn validate_investment_ranges(&self) -> Result<()> {
        let fractions = [
            self.normalization.tax_rate,
            self.valuation.growth_cap,
            self.valuation.reinvestment_min,
            self.valuation.reinvestment_max,
            self.valuation.reit_maintenance_allowance,
            self.margin.tier_a,
            self.margin.tier_b,
            self.margin.tier_c,
            self.margin.provisional_cap,
            self.margin.value_shock,
            self.research.unknown_share,
            self.research.near_anchor_fraction,
            self.data.reconciliation_tolerance,
            self.quality.revenue_decline,
            self.quality.dilution_rate,
            self.quality.goodwill_equity_fraction,
            self.quality.stressed_income_fraction,
        ];
        if fractions
            .iter()
            .any(|value| *value < Decimal::ZERO || *value > Decimal::ONE)
        {
            return Err(Error::Invalid(
                "policy fractions must lie between zero and one".into(),
            ));
        }
        if self.valuation.operating_discount_rate <= Decimal::ZERO
            || self.valuation.sector_discount_rate <= Decimal::ZERO
            || self.valuation.reinvestment_min > self.valuation.reinvestment_max
            || self.margin.research_band < Decimal::ONE
            || self.margin.tier_c > self.margin.tier_b
            || self.margin.tier_b > self.margin.tier_a
            || !(1..=40).contains(&self.valuation.growth_years)
        {
            return Err(Error::Invalid(
                "discount rates, growth period, reinvestment or certainty tiers are invalid".into(),
            ));
        }
        Ok(())
    }
}
