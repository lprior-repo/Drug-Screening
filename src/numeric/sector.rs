//! Sector-specific, no-growth equity values.
//!
//! Banks and insurers use a historical mean return on their matching annual
//! equity denominator and the latest matching book value. REIT FFO is consumed
//! only when the source reports FFO or every conventional component is present.

use rust_decimal::Decimal;

use crate::{
    error::{Error, Result},
    model::{AnnualRecord, Issuer, Observation, Security, Snapshot},
    numeric::NumericValue,
    policy::Policy,
};

#[cfg(test)]
pub(super) fn calculate(
    issuer: &Issuer,
    latest: Option<&AnnualRecord>,
    security: &Security,
    snapshot: &Snapshot,
    policy: &Policy,
) -> Result<(NumericValue, bool)> {
    calculate_with_real_ffo(issuer, latest, security, snapshot, policy, None, false)
}

#[cfg(test)]
pub(super) fn calculate_current(
    issuer: &Issuer,
    latest: Option<&AnnualRecord>,
    security: &Security,
    snapshot: &Snapshot,
    policy: &Policy,
) -> Result<(NumericValue, bool)> {
    calculate_with_real_ffo(issuer, latest, security, snapshot, policy, None, true)
}

pub(super) fn calculate_with_index(
    issuer: &Issuer,
    latest: Option<&AnnualRecord>,
    security: &Security,
    snapshot: &Snapshot,
    policy: &Policy,
    index: &super::ScreenIndex<'_>,
    real_ffo: bool,
) -> Result<(NumericValue, bool)> {
    calculate_with_real_ffo(
        issuer,
        latest,
        security,
        snapshot,
        policy,
        Some(index),
        real_ffo,
    )
}

fn calculate_with_real_ffo(
    issuer: &Issuer,
    latest: Option<&AnnualRecord>,
    security: &Security,
    snapshot: &Snapshot,
    policy: &Policy,
    index: Option<&super::ScreenIndex<'_>>,
    real_ffo: bool,
) -> Result<(NumericValue, bool)> {
    let Some(group) = policy.sector_group(&issuer.id, issuer.industry.as_deref()) else {
        return Ok((
            NumericValue::NotApplicable("standard operating lenses apply".into()),
            false,
        ));
    };
    if group == "standard" {
        return Ok((
            NumericValue::NotApplicable("standard operating lenses apply".into()),
            false,
        ));
    }

    let (class_count, class_basis_ok) = if let Some(index) = index {
        (
            index.securities_for(&issuer.id).len(),
            index.equivalent_class_basis(&issuer.id),
        )
    } else {
        (
            snapshot
                .securities
                .iter()
                .filter(|item| item.issuer_id == issuer.id)
                .count(),
            super::equivalent_class_basis(issuer, snapshot),
        )
    };
    if class_count > 1 && !class_basis_ok {
        return Ok((
            NumericValue::Missing("multi-class economic claim basis is unverified".into()),
            true,
        ));
    }
    let Some(latest) = latest else {
        return Ok((
            NumericValue::Missing("latest fiscal year unavailable".into()),
            true,
        ));
    };

    match group {
        "bank" => bank_value(issuer, latest, security, snapshot, policy),
        "insurer" => insurer_value(issuer, latest, security, snapshot, policy),
        "equity_reit" => reit_value(issuer, latest, security, snapshot, policy, index, real_ffo),
        "classification_required" => Ok((
            NumericValue::Missing("industry requires an explicit sector valuation group".into()),
            true,
        )),
        _ => Ok((
            NumericValue::Missing("unsupported sector valuation group".into()),
            true,
        )),
    }
}

fn bank_value(
    issuer: &Issuer,
    latest: &AnnualRecord,
    security: &Security,
    snapshot: &Snapshot,
    policy: &Policy,
) -> Result<(NumericValue, bool)> {
    let Some(tangible_book) = tangible_book(latest)? else {
        return Ok((
            NumericValue::Missing("latest tangible book is unavailable".into()),
            true,
        ));
    };
    if tangible_book <= Decimal::ZERO {
        return Ok((
            NumericValue::NotApplicable("nonpositive tangible book".into()),
            true,
        ));
    }
    let Some(normalized_rote) = mean_return(
        issuer,
        policy.data.minimum_annual_years,
        policy.data.target_annual_years,
        true,
    )?
    else {
        return Ok((
            NumericValue::Missing(
                "insufficient comparable annual return-on-tangible-equity history".into(),
            ),
            true,
        ));
    };
    sector_value(
        tangible_book,
        normalized_rote,
        latest,
        security,
        snapshot,
        policy,
        "bank",
    )
}

fn insurer_value(
    issuer: &Issuer,
    latest: &AnnualRecord,
    security: &Security,
    snapshot: &Snapshot,
    policy: &Policy,
) -> Result<(NumericValue, bool)> {
    let Some(book) = field(latest, "totalStockholdersEquity") else {
        return Ok((
            NumericValue::Missing("latest insurer book value is unavailable".into()),
            true,
        ));
    };
    if book <= Decimal::ZERO {
        return Ok((
            NumericValue::NotApplicable("nonpositive insurer book value".into()),
            true,
        ));
    }
    let Some(normalized_roe) = mean_return(
        issuer,
        policy.data.minimum_annual_years,
        policy.data.target_annual_years,
        false,
    )?
    else {
        return Ok((
            NumericValue::Missing("insufficient comparable annual return-on-equity history".into()),
            true,
        ));
    };
    sector_value(
        book,
        normalized_roe,
        latest,
        security,
        snapshot,
        policy,
        "insurer",
    )
}

fn sector_value(
    book: Decimal,
    normalized_return: Decimal,
    latest: &AnnualRecord,
    security: &Security,
    snapshot: &Snapshot,
    policy: &Policy,
    label: &str,
) -> Result<(NumericValue, bool)> {
    if normalized_return <= Decimal::ZERO {
        return Ok((
            NumericValue::NotApplicable(format!("nonpositive normalized {label} return")),
            true,
        ));
    }
    let Some(shares) = super::adjusted_shares(
        latest,
        security,
        &snapshot.as_of,
        snapshot.financial_basis == Some(crate::model::FinancialBasis::SecCompanyFacts),
    )?
    else {
        return Ok((
            NumericValue::Missing("positive diluted shares unavailable".into()),
            true,
        ));
    };
    let raw_multiple = div(
        normalized_return,
        policy.valuation.sector_discount_rate,
        "sector equity multiple",
    )?;
    let multiple = raw_multiple.min(policy.valuation.book_multiple_cap);
    let total_value = mul(book, multiple, "sector book value")?;
    Ok((
        NumericValue::Amount(div(total_value, shares, "sector value per share")?),
        true,
    ))
}

fn reit_value(
    issuer: &Issuer,
    latest: &AnnualRecord,
    security: &Security,
    snapshot: &Snapshot,
    policy: &Policy,
    index: Option<&super::ScreenIndex<'_>>,
    real_ffo: bool,
) -> Result<(NumericValue, bool)> {
    let normalized_ffo = mean_ffo(
        issuer,
        policy.data.minimum_annual_years,
        policy.data.target_annual_years,
        snapshot,
        policy,
        index,
        real_ffo,
    )?;
    let Some(normalized_ffo) = normalized_ffo else {
        return Ok((
            NumericValue::Missing("insufficient complete annual FFO history".into()),
            true,
        ));
    };
    if normalized_ffo <= Decimal::ZERO {
        return Ok((
            NumericValue::NotApplicable("nonpositive normalized funds from operations".into()),
            true,
        ));
    }
    let Some(shares) = super::adjusted_shares(
        latest,
        security,
        &snapshot.as_of,
        snapshot.financial_basis == Some(crate::model::FinancialBasis::SecCompanyFacts),
    )?
    else {
        return Ok((
            NumericValue::Missing("positive diluted shares unavailable".into()),
            true,
        ));
    };
    let maintained_ffo = mul(
        normalized_ffo,
        Decimal::ONE
            .checked_sub(policy.valuation.reit_maintenance_allowance)
            .ok_or_else(|| Error::Invalid("REIT maintenance allowance arithmetic".into()))?,
        "REIT FFO after maintenance",
    )?;
    let equity_value = div(
        maintained_ffo,
        policy.valuation.sector_discount_rate,
        "REIT equity value",
    )?;
    Ok((
        NumericValue::Amount(div(equity_value, shares, "REIT value per share")?),
        true,
    ))
}

fn mean_return(
    issuer: &Issuer,
    minimum_years: usize,
    target_years: usize,
    tangible: bool,
) -> Result<Option<Decimal>> {
    let window = target_years.min(issuer.annuals.len());
    if window < minimum_years || !super::annual_window_comparable(issuer, window) {
        return Ok(None);
    }
    let mut returns = Vec::new();
    returns
        .try_reserve(target_years)
        .map_err(|_| Error::Limit("sector return allocation".into()))?;
    for annual in issuer.annuals.iter().rev().take(target_years).rev() {
        let Some(income) = field(annual, "netIncome") else {
            continue;
        };
        let denominator = if tangible {
            tangible_book(annual)?
        } else {
            field(annual, "totalStockholdersEquity")
        };
        let Some(denominator) = denominator else {
            continue;
        };
        if denominator <= Decimal::ZERO {
            return Ok(None);
        }
        returns.push(div(income, denominator, "historical sector return")?);
    }
    if returns.len() < minimum_years {
        return Ok(None);
    }
    let sum = returns
        .iter()
        .try_fold(Decimal::ZERO, |total, value| total.checked_add(*value))
        .ok_or_else(|| Error::Invalid("decimal overflow averaging sector returns".into()))?;
    Ok(Some(div(
        sum,
        Decimal::from(returns.len()),
        "mean historical sector return",
    )?))
}

fn tangible_book(annual: &AnnualRecord) -> Result<Option<Decimal>> {
    let (Some(equity), Some(intangibles), Some(goodwill)) = (
        field(annual, "totalStockholdersEquity"),
        field(annual, "intangibleAssets"),
        field(annual, "goodwill"),
    ) else {
        return Ok(None);
    };
    Ok(Some(sub(
        sub(equity, intangibles, "tangible equity")?,
        goodwill,
        "tangible equity",
    )?))
}

fn mean_ffo(
    issuer: &Issuer,
    minimum_years: usize,
    target_years: usize,
    snapshot: &Snapshot,
    policy: &Policy,
    index: Option<&super::ScreenIndex<'_>>,
    real_ffo: bool,
) -> Result<Option<Decimal>> {
    let window = target_years.min(issuer.annuals.len());
    if window < minimum_years || !super::annual_window_comparable(issuer, window) {
        return Ok(None);
    }
    let mut values = Vec::new();
    values
        .try_reserve(target_years)
        .map_err(|_| Error::Limit("REIT FFO allocation".into()))?;
    let current_cpi = if real_ffo {
        match index {
            Some(index) => index.latest_cpi_mean(),
            None => super::latest_cpi_mean(snapshot, &policy.data.cpi_series, &snapshot.as_of)?,
        }
    } else {
        None
    };
    if real_ffo && current_cpi.is_none() {
        return Ok(None);
    }
    for annual in issuer.annuals.iter().rev().take(target_years).rev() {
        let nominal = if let Some(reported) = field(annual, "fundsFromOperations") {
            Some(reported)
        } else {
            let (Some(net_income), Some(real_estate_da), Some(property_gain), Some(property_loss)) = (
                field(annual, "netIncome"),
                field(annual, "realEstateDepreciationAndAmortization"),
                field(annual, "gainOnSaleOfRealEstate"),
                field(annual, "lossOnSaleOfRealEstate"),
            ) else {
                continue;
            };
            let before_gain_loss =
                add(net_income, real_estate_da, "REIT FFO before property sales")?;
            Some(add(
                sub(before_gain_loss, property_gain, "REIT FFO property gain")?,
                property_loss,
                "REIT FFO property loss",
            )?)
        };
        let Some(nominal) = nominal else {
            continue;
        };
        let value = if let Some(current_cpi) = current_cpi {
            let Some((year, month)) = super::year_month(&annual.period_end) else {
                return Ok(None);
            };
            let period_cpi = match index {
                Some(index) => index.cpi_mean(year, month),
                None => super::cpi_mean(snapshot, &policy.data.cpi_series, year, month)?,
            };
            let Some(period_cpi) = period_cpi else {
                return Ok(None);
            };
            mul(
                nominal,
                div(current_cpi, period_cpi, "REIT FFO CPI restatement")?,
                "real REIT FFO",
            )?
        } else {
            nominal
        };
        values.push(value);
    }
    if values.len() < minimum_years {
        return Ok(None);
    }
    let sum = values
        .iter()
        .try_fold(Decimal::ZERO, |total, value| total.checked_add(*value))
        .ok_or_else(|| Error::Invalid("decimal overflow averaging FFO".into()))?;
    Ok(Some(div(
        sum,
        Decimal::from(values.len()),
        "mean funds from operations",
    )?))
}

fn field(annual: &AnnualRecord, key: &str) -> Option<Decimal> {
    annual.fields.get(key).and_then(Observation::amount)
}

fn add(left: Decimal, right: Decimal, label: &str) -> Result<Decimal> {
    left.checked_add(right)
        .ok_or_else(|| Error::Invalid(format!("decimal overflow: {label}")))
}

fn sub(left: Decimal, right: Decimal, label: &str) -> Result<Decimal> {
    left.checked_sub(right)
        .ok_or_else(|| Error::Invalid(format!("decimal overflow: {label}")))
}

fn mul(left: Decimal, right: Decimal, label: &str) -> Result<Decimal> {
    left.checked_mul(right)
        .ok_or_else(|| Error::Invalid(format!("decimal overflow: {label}")))
}

fn div(left: Decimal, right: Decimal, label: &str) -> Result<Decimal> {
    left.checked_div(right)
        .filter(|_| right != Decimal::ZERO)
        .ok_or_else(|| Error::Invalid(format!("undefined or overflowing decimal: {label}")))
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, path::Path};

    use super::*;
    use crate::model::{
        DatedObservation, MacroSeries, Observation, Provenance, SCHEMA_VERSION, SnapshotMode,
        Universe,
    };

    const AS_OF: &str = "2026-12-02";

    fn policy() -> Result<Policy> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("policy.toml");
        crate::policy::load(&path).map(|(policy, _)| policy)
    }

    fn observation(amount: i64, date: &str) -> Observation {
        Observation::Value {
            amount: Decimal::from(amount),
            provenance: Provenance {
                payload_hash: "a".repeat(64),
                source: "synthetic:test".into(),
                location: "/value".into(),
                fiscal_period: Some(date.into()),
                unit: "USD".into(),
                retrieved_at: "2026-12-02T12:00:00Z".into(),
                transformations: Vec::new(),
            },
        }
    }

    fn annual(year: i32, mut fields: BTreeMap<String, Observation>) -> AnnualRecord {
        let date = format!("{year}-12-31");
        let fields = fields
            .iter_mut()
            .map(|(key, value)| {
                if let Observation::Value { provenance, .. } = value {
                    provenance.fiscal_period = Some(date.clone());
                }
                (key.clone(), value.clone())
            })
            .collect();
        AnnualRecord {
            fiscal_year: year,
            period_end: date,
            currency: "USD".into(),
            fields,
        }
    }

    fn input(industry: &str, annuals: Vec<AnnualRecord>) -> (Issuer, Security, Snapshot) {
        let issuer = Issuer {
            id: "cik:0000000001".into(),
            cik: Some("0000000001".into()),
            cik_provenance: None,
            name: "Synthetic sector issuer".into(),
            sector: Some("Financials".into()),
            industry: Some(industry.into()),
            annuals,
            sec_annuals: Vec::new(),
            filings: Vec::new(),
            filing_history_complete: None,
        };
        let security = Security {
            ticker: "SYN".into(),
            issuer_id: issuer.id.clone(),
            exchange: Some("NYSE".into()),
            price: Observation::Missing {
                reason: "not needed".into(),
            },
            price_date: None,
            splits: Vec::new(),
            split_history_coverage: None,
            share_basis: None,
            share_basis_override: None,
            price_history: None,
        };
        let snapshot = Snapshot {
            schema_version: SCHEMA_VERSION,
            producer_version: "test".into(),
            as_of: AS_OF.into(),
            captured_at: "2026-12-02T12:00:00Z".into(),
            mode: SnapshotMode::Fixture,
            policy_hash: "a".repeat(64),
            financial_basis: None,
            derived_from_snapshot: None,
            universe: Universe {
                source: "test".into(),
                membership_complete: false,
                cross_check: "test fixture".into(),
                etf_only: Vec::new(),
                feed_only: Vec::new(),
                sponsor_position_count: None,
                non_equity_positions: Vec::new(),
            },
            issuers: vec![issuer.clone()],
            securities: vec![security.clone()],
            macro_series: Vec::new(),
            payloads: Vec::new(),
            attempts: Vec::new(),
            gaps: Vec::new(),
        };
        (issuer, security, snapshot)
    }

    fn history(fields: &[(&str, i64)]) -> Vec<AnnualRecord> {
        (2018..=2024)
            .map(|year| {
                annual(
                    year,
                    fields
                        .iter()
                        .map(|(key, value)| ((*key).into(), observation(*value, "2018-12-31")))
                        .collect(),
                )
            })
            .collect()
    }

    #[test]
    fn bank_uses_mean_return_on_tangible_equity_and_tangible_book() -> Result<()> {
        let fields = [
            ("netIncome", 10),
            ("totalStockholdersEquity", 100),
            ("intangibleAssets", 10),
            ("goodwill", 10),
            ("weightedAverageShsOutDil", 10),
        ];
        let (issuer, security, snapshot) = input("Banks - Regional", history(&fields));
        let latest = issuer.annuals.last();
        let (value, sector) = calculate(&issuer, latest, &security, &snapshot, &policy()?)?;
        assert!(sector);
        assert_eq!(value, NumericValue::Amount(Decimal::from(10)));
        Ok(())
    }

    #[test]
    fn insurer_uses_mean_return_on_book_equity() -> Result<()> {
        let (issuer, security, snapshot) = input(
            "Insurance - Life",
            history(&[
                ("netIncome", 10),
                ("totalStockholdersEquity", 100),
                ("weightedAverageShsOutDil", 10),
            ]),
        );
        let (value, sector) = calculate(
            &issuer,
            issuer.annuals.last(),
            &security,
            &snapshot,
            &policy()?,
        )?;
        assert!(sector);
        assert_eq!(value, NumericValue::Amount(Decimal::from(10)));
        Ok(())
    }

    #[test]
    fn reit_uses_reported_historical_ffo_and_maintenance_allowance() -> Result<()> {
        let (issuer, security, snapshot) = input(
            "REIT - Industrial",
            history(&[
                ("fundsFromOperations", 10),
                ("weightedAverageShsOutDil", 10),
            ]),
        );
        let (value, sector) = calculate(
            &issuer,
            issuer.annuals.last(),
            &security,
            &snapshot,
            &policy()?,
        )?;
        assert!(sector);
        assert_eq!(value, NumericValue::Amount(Decimal::new(85, 1)));
        Ok(())
    }

    #[test]
    fn current_reit_value_normalizes_historical_ffo_to_current_dollars() -> Result<()> {
        let (issuer, security, mut snapshot) = input(
            "REIT - Industrial",
            history(&[
                ("fundsFromOperations", 10),
                ("weightedAverageShsOutDil", 10),
            ]),
        );
        let mut observations = Vec::new();
        for year in 2017..=2026 {
            for month in 1..=12 {
                observations.push(DatedObservation {
                    date: format!("{year}-{month:02}-01"),
                    value: observation(
                        i64::from(year - 2016) * 100,
                        &format!("{year}-{month:02}-01"),
                    ),
                });
            }
        }
        snapshot.macro_series.push(MacroSeries {
            series_id: "CPIAUCSL".into(),
            observations,
        });
        let policy = policy()?;
        let (legacy_value, _) = calculate(
            &issuer,
            issuer.annuals.last(),
            &security,
            &snapshot,
            &policy,
        )?;
        let (current_value, _) = calculate_current(
            &issuer,
            issuer.annuals.last(),
            &security,
            &snapshot,
            &policy,
        )?;
        assert_eq!(legacy_value, NumericValue::Amount(Decimal::new(85, 1)));
        assert!(
            current_value
                .amount()
                .is_some_and(|value| value > Decimal::new(85, 1))
        );
        Ok(())
    }

    #[test]
    fn reit_missing_ffo_remains_missing_instead_of_zero() -> Result<()> {
        let (issuer, security, snapshot) = input(
            "REIT - Industrial",
            history(&[("weightedAverageShsOutDil", 10)]),
        );
        let (value, sector) = calculate(
            &issuer,
            issuer.annuals.last(),
            &security,
            &snapshot,
            &policy()?,
        )?;
        assert!(sector);
        assert!(matches!(value, NumericValue::Missing(_)));
        Ok(())
    }

    #[test]
    fn unresolved_financial_group_is_a_named_missing_sector_value() -> Result<()> {
        let (issuer, security, snapshot) = input("Financial - Credit Services", history(&[]));
        let (value, sector) = calculate(
            &issuer,
            issuer.annuals.last(),
            &security,
            &snapshot,
            &policy()?,
        )?;
        assert!(sector);
        assert_eq!(
            value,
            NumericValue::Missing("industry requires an explicit sector valuation group".into())
        );
        Ok(())
    }
}
