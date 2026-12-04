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
            || self.issuer_sector_groups.len() > 2000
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
        if self.sector_groups.len() > 256 || self.circle_of_competence.len() > 2_000 {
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
            || data.target_annual_years >= data.requested_annual_years
            || data.requested_annual_years > MAX_YEARS
        {
            return Err(Error::Invalid(
                "history bounds require 0 < minimum <= target < requested <= 40".into(),
            ));
        }
        if !(1..=3).contains(&data.max_attempts)
            || !(1..=60).contains(&data.timeout_seconds)
            || !(200..=10_000).contains(&data.sec_spacing_ms)
            || !(200..=10_000).contains(&data.feed_spacing_ms)
        {
            return Err(Error::Invalid(
                "HTTP bounds: 1–3 attempts, 1–60 second timeout, 200–10000 ms spacing".into(),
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
