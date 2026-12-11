//! Owner review is explicit input to the deterministic evaluator. AI notes
//! and the production snapshot are separate and cannot confer approval.

use std::collections::{BTreeMap, BTreeSet};

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use time::{Date, format_description};

use crate::{
    error::{Error, Result},
    model::{MAX_SECURITIES, MAX_YEARS, Snapshot},
};

use super::{add, div, mul, sub};

const MAX_REFERENCE_BYTES: usize = 1_024;
const MAX_BALANCE_AGE_DAYS: i64 = 150;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct F4Context {
    pub snapshot_id: String,
    pub policy_hash: String,
    pub reviewer: String,
    #[serde(default)]
    pub market: VerifiedMarket,
    #[serde(default)]
    pub securities: BTreeMap<String, VerifiedSecurity>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Verified<T> {
    pub value: T,
    pub reference: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, default)]
pub struct VerifiedMarket {
    pub as_of: Option<String>,
    pub cape: Option<Verified<Decimal>>,
    /// Published index-level S&P 500 earnings yield as a fraction, e.g. 0.05.
    pub sp500_earnings_yield: Option<Verified<Decimal>>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, default)]
pub struct VerifiedSecurity {
    pub certainty: Option<Verified<CertaintyTier>>,
    pub quality: Option<Verified<QualityReview>>,
    pub valuation: Option<Verified<ValuationReview>>,
    pub current_claims: Option<Verified<CurrentClaims>>,
    pub risk: Option<Verified<RiskReview>>,
    pub growth: Option<Verified<GrowthReview>>,
    pub mispricing: Option<Verified<MispricingReview>>,
    pub cash_conversion: Option<Verified<Approval>>,
    pub dilution: Option<Verified<DilutionException>>,
    pub asset_growth: Option<Verified<AssetGrowthException>>,
    pub anchors: Option<Verified<Approval>>,
    pub ev_ebit_history: Option<Verified<Vec<HistoricalEvEbit>>>,
    pub alternatives: Option<Verified<Approval>>,
    pub financial_valuation: Option<Verified<FinancialValuation>>,
    pub trend: Option<Verified<TrendReview>>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Approval {
    Approved,
    Declined,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub enum DilutionException {
    Approved {
        fiscal_period: String,
        transaction: String,
        /// Contribution of the documented acquisition issuance to the latest diluted share count, on its matched split and time-weighted basis.
        shares_issued_for_acquisition: Decimal,
        normalized_per_share_before: Decimal,
        normalized_per_share_after: Decimal,
    },
    Declined,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub enum AssetGrowthException {
    Approved {
        fiscal_period: String,
        organic_asset_increase: Decimal,
        acquisition_related_increase: Decimal,
        other_nonorganic_increase: Decimal,
        new_invested_capital: Decimal,
        after_tax_operating_profit_on_new_capital: Decimal,
    },
    Declined,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CertaintyTier {
    A,
    B,
    C,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum QualityReview {
    BothStrong,
    BelowThreshold,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TrendReview {
    Stabilized,
    Waiting,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MispricingCause {
    TemporaryEarningsDepression,
    MacroFear,
    Complexity,
    Neglect,
    ForcedSelling,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MispricingReview {
    pub cause: MispricingCause,
    pub rationale: String,
    pub closing_mechanism: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RiskReview {
    /// Maximum purchase-price-to-value ratio allowed after reviewing Filter 5.
    pub maximum_price_to_value: Decimal,
    /// Whether the required margin also applies to stressed value.
    pub preserve_margin_under_shock: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, default)]
pub struct ValuationReview {
    /// Signed corrections to audited operating cash flow in dollars, keyed by fiscal period end.
    pub cash_flow_adjustments: BTreeMap<String, Decimal>,
    /// Reviewed maintenance spending in dollars, keyed by fiscal period end.
    pub maintenance_capex: BTreeMap<String, Decimal>,
    /// Verified cash interest in the same scope as the normalized operating cash flow.
    pub cash_interest: BTreeMap<String, Decimal>,
    /// Reproduction cost of operating assets, expressed as enterprise dollars.
    pub reproduction_cost: Option<Decimal>,
    /// Verified realizable current assets less liabilities and senior claims, expressed as common equity dollars.
    pub realizable_ncav: Option<Decimal>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HistoricalEvEbit {
    /// Filed fiscal balance-sheet date and matching last exchange close.
    pub period_end: String,
    pub price_date: String,
    pub price_per_share: Decimal,
    pub shares_outstanding: Decimal,
    /// Contemporaneous debt, unduplicated finance leases and senior claims,
    /// less excess liquid assets, in the same USD basis as market cap.
    pub current_net_claims: Decimal,
    pub ebit: Decimal,
    pub reference: String,
}

impl HistoricalEvEbit {
    pub(super) fn multiple(&self) -> Option<Decimal> {
        if self.price_per_share <= Decimal::ZERO
            || self.shares_outstanding <= Decimal::ZERO
            || self.ebit <= Decimal::ZERO
        {
            return None;
        }
        let ev = add(
            mul(self.price_per_share, self.shares_outstanding)?,
            self.current_net_claims,
        )?;
        div(ev, self.ebit).filter(|multiple| *multiple > Decimal::ZERO)
    }

    fn is_valid(&self, as_of: &str) -> bool {
        self.period_end.as_str() < as_of
            && self.reference.len() <= MAX_REFERENCE_BYTES
            && !self.reference.trim().is_empty()
            && crate::calendar::price_age(&self.price_date, &self.period_end)
                .is_ok_and(|age| age == 0)
            && self.multiple().is_some()
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CurrentClaims {
    pub period_end: String,
    pub filed_at: String,
    pub debt: Decimal,
    pub finance_leases_outside_debt: Decimal,
    pub preferred_equity: Decimal,
    pub minority_interest: Decimal,
    pub cash_equivalents: Decimal,
    pub short_term_investments: Decimal,
}

impl CurrentClaims {
    pub(super) fn net_claims(&self, as_of: &str) -> Option<Decimal> {
        let amounts = [
            self.debt,
            self.finance_leases_outside_debt,
            self.preferred_equity,
            self.minority_interest,
            self.cash_equivalents,
            self.short_term_investments,
        ];
        if amounts.iter().any(|amount| *amount < Decimal::ZERO)
            || !balance_date_current(&self.period_end, &self.filed_at, as_of)
        {
            return None;
        }
        net_claims(amounts)
    }
}

pub(super) fn net_claims(
    [debt, leases, preferred, minority, cash, investments]: [Decimal; 6],
) -> Option<Decimal> {
    if [debt, leases, preferred, minority, cash, investments]
        .iter()
        .any(|amount| *amount < Decimal::ZERO)
    {
        return None;
    }
    let claims = add(add(debt, leases)?, add(preferred, minority)?)?;
    sub(claims, add(cash, investments)?)
}

pub(super) fn balance_date_current(period_end: &str, filing_date: &str, as_of: &str) -> bool {
    if period_end > filing_date || filing_date > as_of {
        return false;
    }
    match (
        parse_date(period_end),
        parse_date(filing_date),
        parse_date(as_of),
    ) {
        (Some(period), Some(_), Some(today)) => i64::from(today.to_julian_day())
            .checked_sub(i64::from(period.to_julian_day()))
            .is_some_and(|age| (0..=MAX_BALANCE_AGE_DAYS).contains(&age)),
        _ => false,
    }
}

pub(super) fn parse_date(value: &str) -> Option<Date> {
    static FORMAT: std::sync::OnceLock<
        Option<Vec<format_description::BorrowedFormatItem<'static>>>,
    > = std::sync::OnceLock::new();
    let format = FORMAT
        .get_or_init(|| format_description::parse_borrowed::<2>("[year]-[month]-[day]").ok())
        .as_deref()?;
    Date::parse(value, format).ok()
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct GrowthReview {
    /// Verified conclusion that Filter 6 passed.
    #[serde(default)]
    pub filter6_passed: bool,
    /// Forward, sustainable annual growth, as a fraction.
    pub sustainable_growth: Decimal,
    /// Expected return on incremental investment, as a fraction.
    pub incremental_roic: Decimal,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FinancialValuation {
    #[serde(default)]
    pub passed_sector_precheck: bool,
    #[serde(default)]
    pub passed_sector_value_traps: bool,
    pub intrinsic_value_per_share: Decimal,
    /// Reviewed sustainable distributable earnings yield, on the same basis as a conventional FCF yield.
    pub comparable_cash_yield: Decimal,
}

impl F4Context {
    pub fn validate(
        &self,
        snapshot: &Snapshot,
        snapshot_id: &str,
        policy_hash: &str,
    ) -> Result<()> {
        if self.snapshot_id != snapshot_id || self.policy_hash != policy_hash {
            return Err(Error::Integrity(
                "Filter 4 owner evidence must match the snapshot and effective policy hashes"
                    .into(),
            ));
        }
        if self.securities.len() > MAX_SECURITIES
            || self.reviewer.trim().is_empty()
            || self.reviewer.len() > MAX_REFERENCE_BYTES
        {
            return Err(Error::Invalid(
                "Filter 4 reviewer or evidence count is invalid".into(),
            ));
        }
        self.market.validate(&snapshot.as_of)?;
        let tickers: BTreeSet<&str> = snapshot
            .securities
            .iter()
            .map(|row| row.ticker.as_str())
            .collect();
        self.securities.iter().try_for_each(|(ticker, evidence)| {
            if !tickers.contains(ticker.as_str()) {
                return Err(Error::Invalid(format!(
                    "Filter 4 evidence cites unknown ticker {ticker}"
                )));
            }
            evidence.validate(&snapshot.as_of)
        })
    }
}

impl VerifiedMarket {
    fn validate(&self, as_of: &str) -> Result<()> {
        check_references([reference(&self.cape), reference(&self.sp500_earnings_yield)])?;
        if (self.cape.is_some() || self.sp500_earnings_yield.is_some())
            && self.as_of.as_deref() != Some(as_of)
        {
            return Err(Error::Invalid(
                "Verified index inputs need the screen's as-of date".into(),
            ));
        }
        if self
            .cape
            .as_ref()
            .is_some_and(|item| item.value <= Decimal::ZERO || item.value > Decimal::from(200))
            || self
                .sp500_earnings_yield
                .as_ref()
                .is_some_and(|item| item.value < Decimal::NEGATIVE_ONE || item.value > Decimal::ONE)
        {
            return Err(Error::Invalid(
                "Verified index metrics are outside supported bounds".into(),
            ));
        }
        Ok(())
    }
}

impl VerifiedSecurity {
    fn validate(&self, as_of: &str) -> Result<()> {
        check_references([
            reference(&self.certainty),
            reference(&self.quality),
            reference(&self.valuation),
            reference(&self.current_claims),
            reference(&self.risk),
            reference(&self.growth),
            reference(&self.mispricing),
            reference(&self.cash_conversion),
            reference(&self.dilution),
            reference(&self.asset_growth),
            reference(&self.anchors),
            reference(&self.ev_ebit_history),
            reference(&self.alternatives),
            reference(&self.financial_valuation),
            reference(&self.trend),
        ])?;
        check_references([
            self.mispricing
                .as_ref()
                .map(|review| review.value.rationale.as_str()),
            self.mispricing
                .as_ref()
                .map(|review| review.value.closing_mechanism.as_str()),
        ])?;
        if let Some(input) = &self.ev_ebit_history {
            let mut dates = BTreeSet::new();
            if input.value.len() > super::MAX_YEARS
                || input
                    .value
                    .iter()
                    .any(|row| !row.is_valid(as_of) || !dates.insert(&row.period_end))
            {
                return Err(Error::Invalid("Filter 4 historical EV/EBIT requires bounded unique fiscal dates, matched closes, and source references".into()));
            }
        }
        if let Some(input) = &self.dilution
            && let DilutionException::Approved {
                fiscal_period,
                transaction,
                ..
            } = &input.value
        {
            check_references([Some(transaction.as_str())])?;
            validate_period(fiscal_period, as_of)?;
        }
        if let Some(input) = &self.asset_growth
            && let AssetGrowthException::Approved { fiscal_period, .. } = &input.value
        {
            validate_period(fiscal_period, as_of)?;
        }
        self.validate_amounts(as_of)
    }

    fn validate_amounts(&self, as_of: &str) -> Result<()> {
        let invalid = self.risk.as_ref().is_some_and(|item| {
            item.value.maximum_price_to_value <= Decimal::ZERO
                || item.value.maximum_price_to_value > Decimal::new(66, 2)
        }) || self.growth.as_ref().is_some_and(|item| {
            item.value.sustainable_growth <= Decimal::ZERO
                || item.value.sustainable_growth > Decimal::ONE
                || item.value.incremental_roic <= Decimal::ZERO
        }) || self.financial_valuation.as_ref().is_some_and(|item| {
            item.value.intrinsic_value_per_share <= Decimal::ZERO
                || item.value.comparable_cash_yield <= Decimal::ZERO
                || item.value.comparable_cash_yield > Decimal::ONE
        }) || self
            .current_claims
            .as_ref()
            .is_some_and(|item| item.value.net_claims(as_of).is_none());
        if invalid {
            return Err(Error::Invalid(
                "Filter 4 owner evidence has invalid amounts or dates".into(),
            ));
        }
        self.valuation
            .as_ref()
            .map_or(Ok(()), |item| item.value.validate(as_of))
    }
}

impl ValuationReview {
    fn validate(&self, as_of: &str) -> Result<()> {
        if self.cash_flow_adjustments.len() > MAX_YEARS
            || self.maintenance_capex.len() > MAX_YEARS
            || self.cash_interest.len() > MAX_YEARS
        {
            return Err(Error::Limit(
                "Filter 4 valuation adjustments exceed the fiscal-period bound".into(),
            ));
        }
        if self
            .cash_flow_adjustments
            .keys()
            .chain(self.maintenance_capex.keys())
            .chain(self.cash_interest.keys())
            .any(|date| date.as_str() > as_of || parse_date(date).is_none())
            || self
                .maintenance_capex
                .values()
                .chain(self.cash_interest.values())
                .any(|value| *value < Decimal::ZERO)
            || self
                .reproduction_cost
                .is_some_and(|value| value <= Decimal::ZERO)
            || self
                .realizable_ncav
                .is_some_and(|value| value <= Decimal::ZERO)
        {
            return Err(Error::Invalid(
                "Filter 4 valuation review has invalid fiscal dates or amounts".into(),
            ));
        }
        Ok(())
    }
}

fn validate_period(period: &str, as_of: &str) -> Result<()> {
    if period > as_of || parse_date(period).is_none() {
        return Err(Error::Invalid(
            "Verified Filter 4 exception must cite a valid filed fiscal period".into(),
        ));
    }
    Ok(())
}

fn reference<T>(input: &Option<Verified<T>>) -> Option<&str> {
    input.as_ref().map(|input| input.reference.as_str())
}

fn check_references<const N: usize>(references: [Option<&str>; N]) -> Result<()> {
    if references
        .into_iter()
        .flatten()
        .any(|item| item.trim().is_empty() || item.len() > MAX_REFERENCE_BYTES)
    {
        return Err(Error::Invalid(
            "Every verified Filter 4 input needs an evidence reference".into(),
        ));
    }
    Ok(())
}
