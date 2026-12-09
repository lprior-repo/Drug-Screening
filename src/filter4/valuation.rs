//! Checked valuation calculations over the dated financial and market inputs.

use rust_decimal::Decimal;

use crate::{
    model::{SecFactState, Snapshot, SnapshotMode},
    policy::Policy,
};

use super::review::{balance_date_current, net_claims};
use super::{
    CertaintyTier, EpvYearEvidence, RiskReview, Valuation, ValuationReview, VerifiedSecurity, Work,
    Year, add, cpi_factor, date_days, div, mean, mul, roic, sub, use_continuing,
};

impl Year {
    /// This bridge includes only lease liabilities shown outside reported debt.
    pub(super) fn net_claims(&self) -> Option<Decimal> {
        let leases = self
            .leases_outside_debt
            .or_else(|| (self.leases == Some(Decimal::ZERO)).then_some(Decimal::ZERO))?;
        net_claims([
            self.debt?,
            leases,
            self.preferred?,
            self.minority?,
            self.cash?,
            self.short_investments?,
        ])
    }

    pub(super) fn net_claims_current(&self, mode: &SnapshotMode, as_of: &str) -> Option<Decimal> {
        if self.verified_current_claims.is_some() {
            return self.verified_current_claims;
        }
        if *mode == SnapshotMode::Fixture {
            return self.net_claims();
        }
        let balance = self.current_balance.as_ref()?;
        if balance.currency != "USD"
            || !balance_date_current(&balance.period_end, &balance.filing_date, as_of)
        {
            return None;
        }
        let amount = |key: &str| {
            balance
                .fields
                .get(key)
                .filter(|fact| fact.state == SecFactState::Value && fact.unit == "USD")
                .and_then(|fact| fact.amount)
        };
        net_claims([
            amount("totalDebt")?,
            amount("financeLeasesOutsideDebt")?,
            amount("preferredStock")?,
            amount("minorityInterest")?,
            amount("cashAndCashEquivalents")?,
            amount("shortTermInvestments")?,
        ])
    }

    pub(super) fn tangible_equity(&self) -> Option<Decimal> {
        sub(sub(self.equity?, self.goodwill?)?, self.intangibles?)
    }
}

pub(super) fn adjustments_match_periods(review: &ValuationReview, years: &[Year]) -> bool {
    review
        .cash_flow_adjustments
        .keys()
        .chain(review.maintenance_capex.keys())
        .chain(review.cash_interest.keys())
        .all(|period| years.iter().any(|year| year.period_end == *period))
}

pub(super) fn standard_value(
    item: &mut Work<'_>,
    snapshot: &Snapshot,
    policy: &Policy,
    reviews: &VerifiedSecurity,
    approved: &ValuationReview,
) {
    let Some(latest) = item.years.last() else {
        return;
    };
    let v = &mut item.result.valuation;
    let shares = item.result.shares.filter(|shares| *shares > Decimal::ZERO);
    let per_share = |value: Option<Decimal>| value.zip(shares).and_then(|(x, s)| div(x, s));
    let latest_ncav = latest
        .current_assets
        .zip(latest.liabilities)
        .and_then(|(a, l)| sub(a, l));
    let realizable_ncav = approved
        .realizable_ncav
        .zip(latest_ncav)
        .filter(|(verified, reported)| *verified <= *reported)
        .map(|(verified, _)| verified);
    v.ncav_per_share = per_share(realizable_ncav.or(latest_ncav));
    v.tangible_book_per_share = per_share(latest.tangible_equity());
    v.invested_capital_per_share = per_share(
        latest
            .equity
            .zip(latest.net_claims())
            .and_then(|(equity, claims)| add(equity, claims)),
    );
    v.reproduction_cost_per_share = per_share(approved.reproduction_cost);
    v.roic = roic(latest, policy.normalization.tax_rate);
    let cycle = epv_cycle(&item.years, snapshot, policy, approved);
    let eligible_years = cycle.len();
    v.epv_years = eligible_years;
    let operations = if eligible_years >= policy.filter4.epv_min_years {
        let cash: Vec<_> = cycle
            .iter()
            .map(|row| row.real_distributable_operating_cash)
            .collect();
        let net_income: Option<Vec<_>> = cycle
            .iter()
            .map(|row| mul(row.reported_net_income, row.cpi_factor))
            .collect();
        v.normalized_cycle_distributable_cash = mean(&cash);
        v.normalized_cycle_net_income = net_income.and_then(|values| mean(&values));
        v.normalized_cycle_distributable_cash
            .and_then(|cash| div(cash, policy.valuation.operating_discount_rate))
    } else {
        None
    };
    v.epv_cycle = cycle;
    let bridge = latest.net_claims_current(&snapshot.mode, &snapshot.as_of);
    let equity_value =
        |ops: Option<Decimal>| per_share(ops.zip(bridge).and_then(|(o, c)| sub(o, c)));
    v.epv_per_share = equity_value(operations);
    let growth = reviews
        .growth
        .as_ref()
        .filter(|review| review.value.filter6_passed)
        .and_then(|input| {
            growth_value(
                operations?,
                approved.reproduction_cost?,
                input.value.sustainable_growth,
                input.value.incremental_roic,
                policy,
            )
        });
    v.growth_value_per_share = equity_value(growth);
    v.growth_allowed = v
        .growth_value_per_share
        .zip(v.epv_per_share)
        .is_some_and(|(growth, epv)| growth > epv);
    v.growth_reason = if v.growth_allowed {
        "Verified Filter 6 input: earnings power exceeds reproduction cost and incremental returns exceed the cost of capital"
    } else {
        "No growth credit: require verified Filter 6, an EPV above reproduction cost and above-cost incremental returns"
    }.into();
    let supported_floor = realizable_ncav
        .zip(approved.reproduction_cost)
        .zip(bridge)
        .and_then(|((ncav, reproduction), bridge)| {
            (sub(reproduction, bridge)? >= ncav).then_some(ncav)
        });
    let earning_value = if v.growth_allowed {
        v.growth_value_per_share
    } else {
        v.epv_per_share
    };
    let (value, lens) = match (per_share(supported_floor), earning_value) {
        (Some(floor), ev) if floor > Decimal::ZERO && ev.is_none_or(|e| floor > e) => {
            (Some(floor), "verified realizable NCAV")
        }
        (_, Some(value)) if v.growth_allowed && value > Decimal::ZERO => {
            (Some(value), "growth value (verified Filter 6)")
        }
        (_, Some(value)) if value > Decimal::ZERO => {
            (Some(value), "earnings power value (no growth)")
        }
        _ => (None, "no supported positive intrinsic value"),
    };
    v.intrinsic_value_per_share = value.filter(|value| *value > Decimal::ZERO);
    v.lens = lens.into();
    v.net_net = item
        .result
        .price
        .zip(per_share(realizable_ncav))
        .map(|(price, floor)| price <= floor);
}

/// A missing fiscal year stops the consecutive cycle. A missing inflation basis,
/// cash interest or maintenance amount cannot substitute for a reported zero.
fn epv_cycle(
    years: &[Year],
    snapshot: &Snapshot,
    policy: &Policy,
    review: &ValuationReview,
) -> Vec<EpvYearEvidence> {
    let Some(after_tax) = sub(Decimal::ONE, policy.normalization.tax_rate) else {
        return Vec::new();
    };
    let mut previous = None;
    let start = years
        .iter()
        .rev()
        .take(policy.filter4.epv_max_years)
        .take_while(|year| {
            let consecutive = previous.is_none_or(|later| {
                date_days(&year.period_end, later).is_some_and(|days| (350..=380).contains(&days))
            });
            previous = Some(year.period_end.as_str());
            consecutive
        })
        .count();
    let Some(window) = years.get(years.len().saturating_sub(start)..) else {
        return Vec::new();
    };
    let continuing = use_continuing(window);
    window
        .iter()
        .rev()
        .map_while(|year| {
            reconcile_year(
                year,
                review,
                continuing,
                after_tax,
                cpi_factor(snapshot, &policy.data.cpi_series, &year.period_end)?,
            )
        })
        .collect()
}

fn reconcile_year(
    year: &Year,
    review: &ValuationReview,
    continuing: bool,
    after_tax: Decimal,
    cpi: Decimal,
) -> Option<EpvYearEvidence> {
    let (ocf, capex, net_income) = if continuing {
        (
            year.scoped_operating_cash_flow(true)?,
            year.continuing_capex,
            year.continuing_net_income?,
        )
    } else {
        (year.operating_cash_flow?, year.capex, year.net_income?)
    };
    // Consolidated D&A and interest cannot be mixed into a continuing scope.
    let estimate_maintenance = if continuing {
        None
    } else {
        capex.zip(year.depreciation).map(|(c, d)| c.min(d))
    };
    let estimate_interest = if continuing { None } else { year.cash_interest };
    let maintenance = review
        .maintenance_capex
        .get(&year.period_end)
        .copied()
        .or(estimate_maintenance)?;
    let cash_interest = review
        .cash_interest
        .get(&year.period_end)
        .copied()
        .or(estimate_interest)?;
    let interest_after_tax = mul(cash_interest, after_tax)?;
    let adjustment = review.cash_flow_adjustments.get(&year.period_end).copied();
    let adjusted_cash = adjustment.into_iter().try_fold(ocf, add)?;
    let flow = sub(add(adjusted_cash, interest_after_tax)?, maintenance)?;
    Some(EpvYearEvidence {
        period_end: year.period_end.clone(),
        continuing_operations: continuing,
        reported_operating_cash_flow: ocf,
        cash_flow_adjustment: adjustment,
        cash_interest_after_tax: interest_after_tax,
        maintenance_capex: maintenance,
        reported_net_income: net_income,
        cpi_factor: cpi,
        real_distributable_operating_cash: mul(flow, cpi)?,
    })
}

fn growth_value(
    epv_operations: Decimal,
    reproduction: Decimal,
    sustainable_growth: Decimal,
    incremental_roic: Decimal,
    policy: &Policy,
) -> Option<Decimal> {
    let cost = policy.valuation.operating_discount_rate;
    let growth = sustainable_growth.min(policy.filter4.growth_cap);
    if epv_operations <= reproduction
        || incremental_roic <= cost
        || growth <= Decimal::ZERO
        || growth >= cost
    {
        return None;
    }
    let earnings = mul(epv_operations, cost)?;
    let proportion_distributed = sub(Decimal::ONE, div(growth, incremental_roic)?)?;
    div(mul(earnings, proportion_distributed)?, sub(cost, growth)?)
}

pub(super) fn set_margin(
    value: &mut Valuation,
    price: Decimal,
    certainty: CertaintyTier,
    risk: &RiskReview,
    policy: &Policy,
) -> Option<Decimal> {
    let intrinsic = value.intrinsic_value_per_share?;
    let m = &policy.margin;
    let tier = match certainty {
        CertaintyTier::A => m.tier_a,
        CertaintyTier::B => m.tier_b,
        CertaintyTier::C => m.tier_c,
    };
    value.margin_cap = tier.min(risk.maximum_price_to_value);
    let stressed = mul(intrinsic, sub(Decimal::ONE, m.value_shock)?)?;
    value.price_to_value = div(price, intrinsic);
    value.stressed_intrinsic_value_per_share = Some(stressed);
    value.stress_discount = sub(Decimal::ONE, div(price, stressed)?);
    let stress_trigger = mul(stressed, value.margin_cap)?;
    value.stress_trigger_price = Some(stress_trigger);
    value.survives_25pct_error = Some(price <= stress_trigger);
    let trigger = if risk.preserve_margin_under_shock {
        stress_trigger
    } else {
        mul(intrinsic, value.margin_cap)?
    };
    value.trigger_price = Some(trigger);
    Some(trigger)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Result;

    fn policy() -> Result<Policy> {
        let policy = toml::from_str(include_str!("../../policy.toml"))?;
        Ok(policy)
    }

    #[test]
    fn margin_uses_exact_trigger_and_reports_stressed_discount() {
        let input = policy();
        assert!(input.is_ok(), "{input:?}");
        let Ok(policy) = input else { return };
        let mut value = Valuation {
            intrinsic_value_per_share: Some(Decimal::new(1_500_005, 5)),
            ..Valuation::default()
        };
        let risk = RiskReview {
            maximum_price_to_value: Decimal::new(66, 2),
            preserve_margin_under_shock: false,
        };
        let price = Decimal::new(9_900_035, 6);
        let trigger = set_margin(&mut value, price, CertaintyTier::A, &risk, &policy);
        assert_eq!(trigger, Some(Decimal::new(9_900_033, 6)));
        assert!(trigger.is_some_and(|trigger| price > trigger));
        assert_eq!(
            value.stress_trigger_price,
            Some(Decimal::new(742_502_475, 8))
        );
        assert_eq!(value.survives_25pct_error, Some(false));
        assert!(
            value
                .stress_discount
                .is_some_and(|discount| discount > Decimal::ZERO)
        );
    }

    #[test]
    fn senior_claims_exclude_leases_already_counted_in_debt() {
        let mut year = Year {
            debt: Some(Decimal::from(130)),
            leases: Some(Decimal::from(30)),
            leases_outside_debt: Some(Decimal::from(10)),
            preferred: Some(Decimal::from(15)),
            minority: Some(Decimal::from(5)),
            cash: Some(Decimal::from(30)),
            short_investments: Some(Decimal::from(20)),
            ..Year::default()
        };
        assert_eq!(year.net_claims(), Some(Decimal::from(110)));
        year.leases_outside_debt = None;
        assert_eq!(year.net_claims(), None);
    }

    #[test]
    fn greenwald_growth_requires_moat_and_incremental_return_above_cost() {
        let input = policy();
        assert!(input.is_ok(), "{input:?}");
        let Ok(policy) = input else { return };
        let epv = Decimal::from(500);
        let asset_cost = Decimal::from(400);
        let growth = Decimal::new(3, 2);
        let cost = policy.valuation.operating_discount_rate;
        assert_eq!(growth_value(epv, asset_cost, growth, cost, &policy), None);
        assert_eq!(growth_value(epv, epv, growth, Decimal::ONE, &policy), None);
        assert!(
            growth_value(epv, asset_cost, growth, Decimal::ONE, &policy)
                .is_some_and(|value| value > epv)
        );
    }
    #[test]
    fn cash_flow_bridge_keeps_the_adjustment_and_scope() {
        let date = "2025-12-31";
        let year = Year {
            period_end: date.into(),
            operating_cash_flow: Some(Decimal::from(200)),
            capex: Some(Decimal::from(30)),
            depreciation: Some(Decimal::from(20)),
            net_income: Some(Decimal::from(100)),
            cash_interest: Some(Decimal::from(5)),
            continuing_operating_cash_flow: Some(Decimal::from(190)),
            continuing_net_income: Some(Decimal::from(90)),
            ..Year::default()
        };
        let mut review = ValuationReview::default();
        review
            .cash_flow_adjustments
            .insert(date.into(), Decimal::from(-90));
        let reported = reconcile_year(&year, &review, false, Decimal::new(8, 1), Decimal::ONE);
        assert_eq!(
            reported
                .as_ref()
                .map(|row| row.real_distributable_operating_cash),
            Some(Decimal::from(94))
        );
        assert_eq!(
            reported.as_ref().map(|row| row.reported_net_income),
            Some(Decimal::from(100))
        );
        assert!(reconcile_year(&year, &review, true, Decimal::new(8, 1), Decimal::ONE).is_none());
        review
            .maintenance_capex
            .insert(date.into(), Decimal::from(12));
        review.cash_interest.insert(date.into(), Decimal::from(10));
        assert_eq!(
            reconcile_year(&year, &review, true, Decimal::new(8, 1), Decimal::ONE)
                .map(|row| row.real_distributable_operating_cash),
            Some(Decimal::from(96)),
        );
    }
}
