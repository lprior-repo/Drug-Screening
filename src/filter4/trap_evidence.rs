//! Source-backed dispositions for the dilution and organic-growth exceptions.

use rust_decimal::Decimal;

use crate::policy::Policy;

use super::{
    AssetGrowthException, DilutionException, Gate, VerifiedSecurity, Work, Year, add,
    checked_power, date_days, div, latest_consecutive, mul, sub, verified_split_factor,
};

pub(super) fn resolve(item: &mut Work<'_>, policy: &Policy, review: &VerifiedSecurity) {
    if let Some(review) = &review.dilution
        && matches!(item.result.gates.dilution, Gate::Review(_))
    {
        let observations = policy.filter4.share_growth_years.saturating_add(1);
        let window = latest_consecutive(&item.years, observations);
        let value = window.and_then(|years| {
            dilution_disposition(
                &review.value,
                years,
                acquisition_dilution_measurement(item, years, policy)?,
            )
        });
        apply(&mut item.result.gates.dilution, value, &review.reference);
    }
    if let Some(review) = &review.asset_growth
        && matches!(item.result.gates.asset_growth, Gate::Review(_))
    {
        let window = latest_consecutive(&item.years, 2);
        let value = window.and_then(|years| asset_growth_disposition(&review.value, years, policy));
        apply(
            &mut item.result.gates.asset_growth,
            value,
            &review.reference,
        );
    }
}

fn apply(gate: &mut Gate, approved: Option<bool>, reference: &str) {
    let Gate::Review(previous) = gate else {
        return;
    };
    *gate = match approved {
        Some(true) => Gate::Pass(format!(
            "Verified exception accepted ({reference}). {previous}"
        )),
        Some(false) => Gate::Fail(format!(
            "Verified exception failed ({reference}). {previous}"
        )),
        None => Gate::Review(format!(
            "{previous}. The cited evidence could not be reconciled to the measured period."
        )),
    };
}

struct DilutionMeasurement {
    base_shares_restated: Decimal,
    latest_shares: Decimal,
    days: u32,
    maximum_annual_growth: Decimal,
}

fn acquisition_dilution_measurement(
    item: &Work<'_>,
    years: &[Year],
    policy: &Policy,
) -> Option<DilutionMeasurement> {
    let (base, latest) = years.first().zip(years.last())?;
    let adjustment = verified_split_factor(
        item.security,
        &base.share_basis_date,
        &latest.share_basis_date,
        item.as_of,
        item.fixture,
    )
    .ok()?;
    Some(DilutionMeasurement {
        base_shares_restated: mul(base.shares?, adjustment)?,
        latest_shares: latest.shares?,
        days: u32::try_from(date_days(&base.period_end, &latest.period_end)?).ok()?,
        maximum_annual_growth: policy.filter4.share_growth_max,
    })
}

fn dilution_disposition(
    review: &DilutionException,
    window: &[Year],
    measurement: DilutionMeasurement,
) -> Option<bool> {
    let DilutionException::Approved {
        fiscal_period,
        shares_issued_for_acquisition,
        normalized_per_share_before,
        normalized_per_share_after,
        ..
    } = review
    else {
        return Some(false);
    };
    let year = window
        .iter()
        .skip(1)
        .find(|row| row.period_end == *fiscal_period)?;
    if year.acquisition_share_consideration == Some(Decimal::ZERO)
        || *shares_issued_for_acquisition <= Decimal::ZERO
        || *normalized_per_share_before <= Decimal::ZERO
        || normalized_per_share_after <= normalized_per_share_before
    {
        return Some(false);
    }
    let remaining = sub(measurement.latest_shares, *shares_issued_for_acquisition)?;
    if remaining <= Decimal::ZERO {
        return None;
    }
    let ratio = div(remaining, measurement.base_shares_restated)?;
    let permitted = checked_power(
        add(Decimal::ONE, measurement.maximum_annual_growth)?,
        measurement.days,
    )?;
    Some(
        ratio <= Decimal::ONE
            || checked_power(ratio, 365).is_some_and(|actual| actual <= permitted),
    )
}

fn asset_growth_disposition(
    review: &AssetGrowthException,
    window: &[Year],
    policy: &Policy,
) -> Option<bool> {
    let AssetGrowthException::Approved {
        fiscal_period,
        organic_asset_increase,
        acquisition_related_increase,
        other_nonorganic_increase,
        new_invested_capital,
        after_tax_operating_profit_on_new_capital,
    } = review
    else {
        return Some(false);
    };
    let [prior, latest] = window else {
        return None;
    };
    if latest.period_end != *fiscal_period {
        return None;
    }
    let actual_growth = sub(latest.total_assets?, prior.total_assets?)?;
    let reconciled_growth = add(
        add(*organic_asset_increase, *acquisition_related_increase)?,
        *other_nonorganic_increase,
    )?;
    let gap = sub(reconciled_growth, actual_growth)?.abs();
    if actual_growth <= Decimal::ZERO
        || gap > mul(actual_growth, policy.data.reconciliation_tolerance)?
    {
        return None;
    }
    if *organic_asset_increase <= Decimal::ZERO
        || *acquisition_related_increase < Decimal::ZERO
        || *new_invested_capital <= Decimal::ZERO
    {
        return Some(false);
    }
    let nonorganic_increase = add(
        *acquisition_related_increase,
        *other_nonorganic_increase.max(&Decimal::ZERO),
    )?;
    let nonorganic_share = div(nonorganic_increase, actual_growth)?;
    let incremental_roic = div(
        *after_tax_operating_profit_on_new_capital,
        *new_invested_capital,
    )?;
    Some(
        nonorganic_share <= policy.filter4.organic_acquisition_share_max
            && incremental_roic > policy.valuation.operating_discount_rate,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dilution_needs_a_matching_acquisition_and_positive_per_share_accretion() {
        let period = "2025-12-31";
        let window = [
            Year::default(),
            Year {
                period_end: period.into(),
                ..Year::default()
            },
        ];
        let measurement = || DilutionMeasurement {
            base_shares_restated: Decimal::from(100),
            latest_shares: Decimal::from(105),
            days: 365,
            maximum_annual_growth: Decimal::new(2, 2),
        };
        let input = |period: &str, after, shares| DilutionException::Approved {
            fiscal_period: period.into(),
            transaction: "Acquisition evidence".into(),
            shares_issued_for_acquisition: shares,
            normalized_per_share_before: Decimal::ONE,
            normalized_per_share_after: after,
        };
        assert_eq!(
            dilution_disposition(
                &input("2024-12-31", Decimal::TWO, Decimal::from(4)),
                &window,
                measurement()
            ),
            None
        );
        assert_eq!(
            dilution_disposition(
                &input(period, Decimal::ONE, Decimal::from(4)),
                &window,
                measurement()
            ),
            Some(false)
        );
        assert_eq!(
            dilution_disposition(
                &input(period, Decimal::TWO, Decimal::ONE),
                &window,
                measurement()
            ),
            Some(false)
        );
        assert_eq!(
            dilution_disposition(
                &input(period, Decimal::TWO, Decimal::from(4)),
                &window,
                measurement()
            ),
            Some(true)
        );
    }

    #[test]
    fn asset_growth_needs_a_filed_bridge_and_strictly_above_cost_incremental_return() {
        let result = toml::from_str::<Policy>(include_str!("../../policy.toml"));
        assert!(result.is_ok(), "{result:?}");
        let Ok(policy) = result else { return };
        let period = "2025-12-31";
        let window = [
            Year {
                total_assets: Some(Decimal::from(100)),
                ..Year::default()
            },
            Year {
                period_end: period.into(),
                total_assets: Some(Decimal::from(120)),
                ..Year::default()
            },
        ];
        let input = |organic, acquisition, profit| AssetGrowthException::Approved {
            fiscal_period: period.into(),
            organic_asset_increase: Decimal::from(organic),
            acquisition_related_increase: Decimal::from(acquisition),
            other_nonorganic_increase: Decimal::ZERO,
            new_invested_capital: Decimal::ONE,
            after_tax_operating_profit_on_new_capital: profit,
        };
        let cost = policy.valuation.operating_discount_rate;
        assert_eq!(
            asset_growth_disposition(&input(20, 0, cost), &window, &policy),
            Some(false)
        );
        assert_eq!(
            asset_growth_disposition(&input(1, 1, Decimal::ONE), &window, &policy),
            None
        );
        assert_eq!(
            asset_growth_disposition(&input(10, 10, Decimal::ONE), &window, &policy),
            Some(false)
        );
        assert_eq!(
            asset_growth_disposition(&input(20, 0, Decimal::ONE), &window, &policy),
            Some(true)
        );
    }
}
