use std::path::Path;

use rust_decimal::Decimal;
use screener::{
    decision::{self, Status},
    model::{
        AnnualRecord, FilingEvidence, FinancialBasis, Observation, SecAnnualRecord, SecFactState,
        SecFactValue, ShareBasisMetadata, ShareCountBasis, Split, SplitHistoryCoverage, sha256,
    },
    numeric::{NumericValue, screen},
    policy,
    sources::{RefreshOptions, SecTextMode, refresh},
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn close(actual: Decimal, expected: &str, tolerance: Decimal) -> TestResult {
    let expected = Decimal::from_str_exact(expected)?;
    assert!(
        actual
            .checked_sub(expected)
            .ok_or("difference overflow")?
            .abs()
            <= tolerance
    );
    Ok(())
}

fn sec_record_from_annual(annual: &AnnualRecord, currency: &str) -> SecAnnualRecord {
    let fields = annual
        .fields
        .iter()
        .map(|(name, observation)| {
            let fact = match observation {
                Observation::Value { amount, provenance } => SecFactValue {
                    state: SecFactState::Value,
                    amount: Some(*amount),
                    unit: provenance.unit.clone(),
                    concepts: vec![name.clone()],
                    locations: vec![provenance.location.clone()],
                    start_date: None,
                    reason: None,
                    transformations: provenance.transformations.clone(),
                },
                Observation::Missing { reason } | Observation::NotApplicable { reason } => {
                    SecFactValue {
                        state: SecFactState::Missing,
                        amount: None,
                        unit: currency.into(),
                        concepts: vec![name.clone()],
                        locations: Vec::new(),
                        start_date: None,
                        reason: Some(reason.clone()),
                        transformations: Vec::new(),
                    }
                }
            };
            (name.clone(), fact)
        })
        .collect();
    SecAnnualRecord {
        fiscal_year: Some(annual.fiscal_year),
        period_end: annual.period_end.clone(),
        currency: currency.into(),
        accession: format!(
            "0000000001-{:02}-000001",
            annual.fiscal_year.rem_euclid(100)
        ),
        form: "10-K".into(),
        filing_date: format!("{}-12-01", annual.fiscal_year),
        report_date: annual.period_end.clone(),
        payload_hash: "a".repeat(64),
        source: "sec/api/xbrl/companyfacts/CIK0000000001.json".into(),
        retrieved_at: "2026-12-03T00:00:00Z".into(),
        fields,
        same_accession_share_periods: Vec::new(),
        current_balance: None,
    }
}

fn fixture() -> TestResult {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let (policy, bytes) = policy::load(&root.join("policy.toml"))?;
    let snapshot = refresh(
        &RefreshOptions {
            as_of: "2026-12-02".into(),
            captured_at: "2026-12-03T00:00:00Z".into(),
            fixture: Some(root.join("fixtures/synthetic")),
            etf_holdings: None,
            sec_text: SecTextMode::IndexOnly,
        },
        &policy,
        &sha256(&bytes),
    )?
    .snapshot;
    let output = screen(&snapshot, &policy)?;
    let full = output
        .iter()
        .find(|row| row.ticker == "FULL")
        .ok_or("FULL absent")?;
    assert!(matches!(
        full.anchors.earnings_yield,
        Some(NumericValue::Amount(_))
    ));
    close(
        full.normalized_operating_income
            .amount()
            .ok_or("normalized income missing")?,
        "27616515.15733974504589197243",
        Decimal::new(1, 20),
    )?;
    close(
        full.no_growth
            .value_per_share
            .amount()
            .ok_or("no-growth value missing")?,
        "23.01376263111645420490997702",
        Decimal::new(1, 24),
    )?;
    close(
        full.no_growth
            .trigger_price
            .amount()
            .ok_or("no-growth trigger missing")?,
        "15.18908333653685977524058484",
        Decimal::new(1, 24),
    )?;
    close(
        full.growth
            .value_per_share
            .amount()
            .ok_or("growth value missing")?,
        "24.95198125015130247733521776",
        Decimal::new(1, 20),
    )?;
    close(
        full.growth
            .trigger_price
            .amount()
            .ok_or("growth trigger missing")?,
        "16.46830762509985963504124372",
        Decimal::new(1, 20),
    )?;
    Ok(())
}

#[test]
fn fixture_matches_independent_no_growth_and_growth_oracles() -> TestResult {
    fixture()
}

#[test]
fn reinvestment_median_is_bounded_after_the_median() -> TestResult {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let (policy, bytes) = policy::load(&root.join("policy.toml"))?;
    let mut snapshot = refresh(
        &RefreshOptions {
            as_of: "2026-12-02".into(),
            captured_at: "2026-12-03T00:00:00Z".into(),
            fixture: Some(root.join("fixtures/synthetic")),
            etf_holdings: None,
            sec_text: SecTextMode::IndexOnly,
        },
        &policy,
        &sha256(&bytes),
    )?
    .snapshot;
    let issuer_id = snapshot
        .securities
        .iter()
        .find(|security| security.ticker == "FULL")
        .ok_or("FULL security absent")?
        .issuer_id
        .clone();
    let issuer = snapshot
        .issuers
        .iter_mut()
        .find(|issuer| issuer.id == issuer_id)
        .ok_or("FULL issuer absent")?;
    for (index, annual) in issuer.annuals.iter_mut().rev().take(10).enumerate() {
        let operating = match annual.fields.get("operatingIncome") {
            Some(Observation::Value { amount, .. }) => *amount,
            _ => return Err("operating income absent".into()),
        };
        let after_tax = operating
            .checked_mul(
                Decimal::ONE
                    .checked_sub(policy.normalization.tax_rate)
                    .ok_or("tax fraction")?,
            )
            .ok_or("after tax overflow")?;
        let amount = after_tax
            .checked_mul(Decimal::new(4, 1))
            .ok_or("investment amount overflow")?;
        let capex_provenance = match annual.fields.get("capitalExpenditure") {
            Some(Observation::Value { provenance, .. }) => provenance.clone(),
            _ => return Err("capex absent".into()),
        };
        let depreciation_provenance = match annual.fields.get("depreciationAndAmortization") {
            Some(Observation::Value { provenance, .. }) => provenance.clone(),
            _ => return Err("depreciation absent".into()),
        };
        let (capex, depreciation) = if index < 5 {
            (Decimal::ZERO, amount)
        } else {
            (-amount, Decimal::ZERO)
        };
        annual.fields.insert(
            "capitalExpenditure".into(),
            Observation::Value {
                amount: capex,
                provenance: capex_provenance,
            },
        );
        annual.fields.insert(
            "depreciationAndAmortization".into(),
            Observation::Value {
                amount: depreciation,
                provenance: depreciation_provenance,
            },
        );
    }
    let current = screen(&snapshot, &policy)?;
    let current_row = current
        .iter()
        .find(|row| row.ticker == "FULL")
        .ok_or("FULL metrics absent")?;
    assert_eq!(current_row.reinvestment_rate.amount(), Some(Decimal::ZERO));
    let legacy = screener::numeric::screen_legacy(&snapshot, &policy)?;
    let legacy_row = legacy
        .iter()
        .find(|row| row.ticker == "FULL")
        .ok_or("legacy FULL metrics absent")?;
    assert_eq!(
        legacy_row.reinvestment_rate.amount(),
        Some(Decimal::new(2, 1))
    );
    let version_022 = screener::numeric::screen_0_2_2(&snapshot, &policy)?;
    let version_022_row = version_022
        .iter()
        .find(|row| row.ticker == "FULL")
        .ok_or("0.2.2 FULL metrics absent")?;
    assert_eq!(
        version_022_row.reinvestment_rate.amount(),
        Some(Decimal::new(2, 1))
    );
    Ok(())
}

#[test]
fn disclosed_real_growth_is_uncapped_but_credit_remains_capped() -> TestResult {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let (policy, bytes) = policy::load(&root.join("policy.toml"))?;
    let mut snapshot = refresh(
        &RefreshOptions {
            as_of: "2026-12-02".into(),
            captured_at: "2026-12-03T00:00:00Z".into(),
            fixture: Some(root.join("fixtures/synthetic")),
            etf_holdings: None,
            sec_text: SecTextMode::IndexOnly,
        },
        &policy,
        &sha256(&bytes),
    )?
    .snapshot;
    let issuer_id = snapshot
        .securities
        .iter()
        .find(|security| security.ticker == "FULL")
        .ok_or("FULL security absent")?
        .issuer_id
        .clone();
    let issuer = snapshot
        .issuers
        .iter_mut()
        .find(|issuer| issuer.id == issuer_id)
        .ok_or("FULL issuer absent")?;
    let latest = issuer
        .annuals
        .last_mut()
        .ok_or("latest fiscal year absent")?;
    let (amount, provenance) = match latest.fields.get("revenue") {
        Some(Observation::Value { amount, provenance }) => (*amount, provenance.clone()),
        _ => return Err("latest revenue absent".into()),
    };
    latest.fields.insert(
        "revenue".into(),
        Observation::Value {
            // This makes the decade endpoint ratio large enough that ratio^10
            // overflows Decimal, while the actual annualized CAGR is representable.
            amount: amount
                .checked_mul(Decimal::from(1024))
                .ok_or("revenue scale overflow")?,
            provenance,
        },
    );
    let rows = screen(&snapshot, &policy)?;
    let full = rows
        .iter()
        .find(|row| row.ticker == "FULL")
        .ok_or("FULL metrics absent")?;
    let five_year = full
        .real_growth_five_year
        .amount()
        .ok_or("five-year growth missing")?;
    let ten_year = full
        .real_growth_ten_year
        .amount()
        .ok_or("ten-year growth missing")?;
    let cap = policy.valuation.growth_cap;
    assert!(five_year > cap && ten_year > cap);
    assert_eq!(full.credited_growth_rate.amount(), Some(cap));
    let legacy = screener::numeric::screen_legacy(&snapshot, &policy)?;
    let legacy_full = legacy
        .iter()
        .find(|row| row.ticker == "FULL")
        .ok_or("legacy FULL metrics absent")?;
    assert_eq!(legacy_full.real_growth_five_year.amount(), Some(cap));
    let version_022 = screener::numeric::screen_0_2_2(&snapshot, &policy)?;
    let version_022_full = version_022
        .iter()
        .find(|row| row.ticker == "FULL")
        .ok_or("0.2.2 FULL metrics absent")?;
    assert_eq!(version_022_full.real_growth_five_year.amount(), Some(cap));
    Ok(())
}

#[test]
fn effective_policy_hash_is_used_only_by_current_derivations() -> TestResult {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let (policy, bytes) = policy::load(&root.join("policy.toml"))?;
    let snapshot = refresh(
        &RefreshOptions {
            as_of: "2026-12-02".into(),
            captured_at: "2026-12-03T00:00:00Z".into(),
            fixture: Some(root.join("fixtures/synthetic")),
            etf_holdings: None,
            sec_text: SecTextMode::IndexOnly,
        },
        &policy,
        &sha256(&bytes),
    )?
    .snapshot;
    let rows =
        screener::numeric::screen_with_policy_hash(&snapshot, &policy, "effective-policy-hash")?;
    let full = rows
        .iter()
        .find(|row| row.ticker == "FULL")
        .ok_or("FULL metrics absent")?;
    assert!(full.derivations.iter().all(|item| {
        item.source_paths
            .iter()
            .any(|path| path == "/policy/effective-policy-hash")
    }));
    let sector_derivation = full
        .derivations
        .iter()
        .find(|item| item.output == "sector_value")
        .ok_or("sector derivation absent")?;
    assert!(
        sector_derivation
            .source_paths
            .iter()
            .any(|path| path == "/macro_series/CPIAUCSL")
    );
    assert!(
        sector_derivation
            .formula
            .contains("restated to current dollars")
    );
    let legacy = screener::numeric::screen_legacy(&snapshot, &policy)?;
    let legacy_full = legacy
        .iter()
        .find(|row| row.ticker == "FULL")
        .ok_or("legacy FULL metrics absent")?;
    assert!(legacy_full.derivations.iter().all(|item| {
        item.source_paths
            .iter()
            .any(|path| path == &format!("/policy/{}", snapshot.policy_hash))
    }));
    let legacy_sector_derivation = legacy_full
        .derivations
        .iter()
        .find(|item| item.output == "sector_value")
        .ok_or("legacy sector derivation absent")?;
    assert!(
        !legacy_sector_derivation
            .source_paths
            .iter()
            .any(|path| path == "/macro_series/CPIAUCSL")
    );
    // Historical replay embeds the snapshot's policy identity, even when the
    // current capture policy changes transport settings.
    let frozen_snapshot = screener::model::Snapshot {
        policy_hash: "fb2e520d005b7b3e7c63734dea57940cd26f22d0ade7cbb1c725d4047a7d3d8a".into(),
        ..snapshot
    };
    let version_022 = screener::numeric::screen_0_2_2(&frozen_snapshot, &policy)?;
    assert_eq!(
        sha256(&serde_json::to_vec(&version_022)?),
        "413a57ea0ec892e8a3088eeab806bfa5b0da8dcb73239be75f9f5db26301dd2a"
    );
    let version_022_full = version_022
        .iter()
        .find(|row| row.ticker == "FULL")
        .ok_or("0.2.2 FULL metrics absent")?;
    assert!(version_022_full.derivations.iter().all(|item| {
        item.source_paths
            .iter()
            .any(|path| path == &format!("/policy/{}", frozen_snapshot.policy_hash))
    }));
    let version_022_sector = version_022_full
        .derivations
        .iter()
        .find(|item| item.output == "sector_value")
        .ok_or("0.2.2 sector derivation absent")?;
    assert!(
        !version_022_sector
            .source_paths
            .iter()
            .any(|path| path == "/macro_series/CPIAUCSL")
    );
    Ok(())
}

#[test]
fn stale_older_period_does_not_invalidate_current_window_value() -> TestResult {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let (policy, bytes) = policy::load(&root.join("policy.toml"))?;
    let mut snapshot = refresh(
        &RefreshOptions {
            as_of: "2026-12-02".into(),
            captured_at: "2026-12-03T00:00:00Z".into(),
            fixture: Some(root.join("fixtures/synthetic")),
            etf_holdings: None,
            sec_text: SecTextMode::IndexOnly,
        },
        &policy,
        &sha256(&bytes),
    )?
    .snapshot;
    let issuer_id = snapshot
        .securities
        .iter()
        .find(|security| security.ticker == "FULL")
        .ok_or("FULL security absent")?
        .issuer_id
        .clone();
    let issuer = snapshot
        .issuers
        .iter_mut()
        .find(|issuer| issuer.id == issuer_id)
        .ok_or("FULL issuer absent")?;
    let oldest = issuer.annuals.first_mut().ok_or("oldest annual absent")?;
    oldest.fiscal_year = 2010;
    oldest.period_end = "2010-12-31".into();
    let rows = screen(&snapshot, &policy)?;
    let full = rows
        .iter()
        .find(|row| row.ticker == "FULL")
        .ok_or("FULL metrics absent")?;
    assert!(matches!(
        full.no_growth.value_per_share,
        NumericValue::Amount(_)
    ));
    assert!(matches!(
        full.real_growth_ten_year,
        NumericValue::Missing(_)
    ));
    assert!(matches!(
        full.growth.value_per_share,
        NumericValue::Missing(_)
    ));
    Ok(())
}

#[test]
fn trigger_boundary_and_price_change_are_monotone() -> TestResult {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let (policy, bytes) = policy::load(&root.join("policy.toml"))?;
    let mut snapshot = refresh(
        &RefreshOptions {
            as_of: "2026-12-02".into(),
            captured_at: "2026-12-03T00:00:00Z".into(),
            fixture: Some(root.join("fixtures/synthetic")),
            etf_holdings: None,
            sec_text: SecTextMode::IndexOnly,
        },
        &policy,
        &sha256(&bytes),
    )?
    .snapshot;
    let baseline = screen(&snapshot, &policy)?;
    let full = baseline
        .iter()
        .find(|row| row.ticker == "FULL")
        .ok_or("FULL absent")?;
    let trigger = match full.no_growth.trigger_price {
        NumericValue::Amount(value) => value,
        _ => return Err("trigger unavailable".into()),
    };
    let security = snapshot
        .securities
        .iter_mut()
        .find(|item| item.ticker == "FULL")
        .ok_or("security absent")?;
    security.price = match &security.price {
        screener::model::Observation::Value { provenance, .. } => {
            screener::model::Observation::Value {
                amount: trigger,
                provenance: provenance.clone(),
            }
        }
        _ => return Err("price unavailable".into()),
    };
    let at_trigger = screen(&snapshot, &policy)?;
    let exact = at_trigger
        .iter()
        .find(|row| row.ticker == "FULL")
        .ok_or("FULL absent")?;
    assert_eq!(
        exact.no_growth.remaining_cushion,
        NumericValue::Amount(Decimal::new(12, 2))
    );
    security_price_lower(
        &mut snapshot,
        trigger.checked_sub(Decimal::ONE).ok_or("price underflow")?,
    )?;
    let lower = screen(&snapshot, &policy)?;
    let lower_value = lower
        .iter()
        .find(|row| row.ticker == "FULL")
        .ok_or("FULL absent")?;
    let lower_cushion = lower_value
        .no_growth
        .remaining_cushion
        .amount()
        .ok_or("lower cushion absent")?;
    let exact_cushion = exact
        .no_growth
        .remaining_cushion
        .amount()
        .ok_or("exact cushion absent")?;
    assert!(lower_cushion > exact_cushion);
    Ok(())
}

fn security_price_lower(snapshot: &mut screener::model::Snapshot, price: Decimal) -> TestResult {
    let security = snapshot
        .securities
        .iter_mut()
        .find(|item| item.ticker == "FULL")
        .ok_or("security absent")?;
    if let screener::model::Observation::Value { provenance, .. } = &security.price {
        security.price = screener::model::Observation::Value {
            amount: price,
            provenance: provenance.clone(),
        };
        Ok(())
    } else {
        Err("price unavailable".into())
    }
}

#[test]
fn split_preserves_price_to_value_ratio() -> TestResult {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let (policy, bytes) = policy::load(&root.join("policy.toml"))?;
    let mut snapshot = refresh(
        &RefreshOptions {
            as_of: "2026-12-02".into(),
            captured_at: "2026-12-03T00:00:00Z".into(),
            fixture: Some(root.join("fixtures/synthetic")),
            etf_holdings: None,
            sec_text: SecTextMode::IndexOnly,
        },
        &policy,
        &sha256(&bytes),
    )?
    .snapshot;
    let before = screen(&snapshot, &policy)?;
    let baseline_value = before
        .iter()
        .find(|row| row.ticker == "FULL")
        .ok_or("FULL absent")?
        .no_growth
        .value_per_share
        .amount()
        .ok_or("baseline value missing")?;
    let baseline_price = snapshot
        .securities
        .iter()
        .find(|item| item.ticker == "FULL")
        .and_then(|item| item.price.amount())
        .ok_or("baseline price missing")?;
    let baseline_ratio = baseline_price
        .checked_div(baseline_value)
        .ok_or("baseline ratio division")?;
    let security = snapshot
        .securities
        .iter_mut()
        .find(|item| item.ticker == "FULL")
        .ok_or("security absent")?;
    if let Observation::Value { amount, provenance } = security.price.clone() {
        security.price = Observation::Value {
            amount: amount
                .checked_div(Decimal::TWO)
                .ok_or("split price division")?,
            provenance: provenance.clone(),
        };
        security.splits.push(Split {
            date: "2026-06-01".into(),
            numerator: Observation::Value {
                amount: Decimal::TWO,
                provenance: provenance.clone(),
            },
            denominator: Observation::Value {
                amount: Decimal::ONE,
                provenance,
            },
        });
    }
    let after = screen(&snapshot, &policy)?;
    let split_row = after
        .iter()
        .find(|row| row.ticker == "FULL")
        .ok_or("FULL absent")?;
    let split_value = split_row
        .no_growth
        .value_per_share
        .amount()
        .ok_or("split value missing")?;
    let split_price = snapshot
        .securities
        .iter()
        .find(|item| item.ticker == "FULL")
        .and_then(|item| item.price.amount())
        .ok_or("split price missing")?;
    assert_eq!(
        split_price
            .checked_div(split_value)
            .ok_or("split ratio division")?,
        baseline_ratio
    );
    Ok(())
}

#[test]
fn negative_earnings_and_missing_denominators_are_named_not_passes() -> TestResult {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let (policy, bytes) = policy::load(&root.join("policy.toml"))?;
    let base = refresh(
        &RefreshOptions {
            as_of: "2026-12-02".into(),
            captured_at: "2026-12-03T00:00:00Z".into(),
            fixture: Some(root.join("fixtures/synthetic")),
            etf_holdings: None,
            sec_text: SecTextMode::IndexOnly,
        },
        &policy,
        &sha256(&bytes),
    )?
    .snapshot;

    let mut negative = base.clone();
    let ticker_issuer = negative
        .securities
        .iter()
        .find(|item| item.ticker == "FULL")
        .ok_or("FULL absent")?
        .issuer_id
        .clone();
    let issuer = negative
        .issuers
        .iter_mut()
        .find(|item| item.id == ticker_issuer)
        .ok_or("issuer absent")?;
    for annual in &mut issuer.annuals {
        if let Some(Observation::Value { provenance, .. }) = annual.fields.get("netIncome").cloned()
        {
            annual.fields.insert(
                "netIncome".into(),
                Observation::Value {
                    amount: Decimal::NEGATIVE_ONE,
                    provenance,
                },
            );
        }
    }
    let negative_result = screen(&negative, &policy)?;
    let full = negative_result
        .iter()
        .find(|row| row.ticker == "FULL")
        .ok_or("FULL absent")?;
    assert!(matches!(
        full.anchors.cycle_average_pe,
        NumericValue::NotApplicable(_)
    ));
    assert!(matches!(
        full.anchors.pe_times_book,
        NumericValue::NotApplicable(_)
    ));
    assert!(matches!(
        full.anchors.earnings_yield_spread,
        NumericValue::NotApplicable(_)
    ));
    assert!(matches!(
        full.anchors.earnings_yield,
        Some(NumericValue::Amount(value)) if value < Decimal::ZERO
    ));

    let mut missing_cash = base.clone();
    let ticker_issuer = missing_cash
        .securities
        .iter()
        .find(|item| item.ticker == "FULL")
        .ok_or("FULL absent")?
        .issuer_id
        .clone();
    let issuer = missing_cash
        .issuers
        .iter_mut()
        .find(|item| item.id == ticker_issuer)
        .ok_or("issuer absent")?;
    let latest = issuer.annuals.last_mut().ok_or("latest year absent")?;
    latest.fields.insert(
        "cashAndCashEquivalents".into(),
        Observation::Missing {
            reason: "test omitted".into(),
        },
    );
    let missing_result = screen(&missing_cash, &policy)?;
    let full = missing_result
        .iter()
        .find(|row| row.ticker == "FULL")
        .ok_or("FULL absent")?;
    assert!(
        matches!(&full.no_growth.value_per_share,NumericValue::Missing(reason) if reason.contains("cashAndCashEquivalents"))
    );
    assert!(
        full.gaps
            .iter()
            .any(|reason| reason.contains("cashAndCashEquivalents"))
    );

    let mut zero_shares = base;
    let ticker_issuer = zero_shares
        .securities
        .iter()
        .find(|item| item.ticker == "FULL")
        .ok_or("FULL absent")?
        .issuer_id
        .clone();
    let issuer = zero_shares
        .issuers
        .iter_mut()
        .find(|item| item.id == ticker_issuer)
        .ok_or("issuer absent")?;
    let latest = issuer.annuals.last_mut().ok_or("latest year absent")?;
    let provenance = match latest.fields.get("weightedAverageShsOutDil") {
        Some(Observation::Value { provenance, .. }) => provenance.clone(),
        _ => return Err("share provenance absent".into()),
    };
    latest.fields.insert(
        "weightedAverageShsOutDil".into(),
        Observation::Value {
            amount: Decimal::ZERO,
            provenance,
        },
    );
    let zero_result = screen(&zero_shares, &policy)?;
    let full = zero_result
        .iter()
        .find(|row| row.ticker == "FULL")
        .ok_or("FULL absent")?;
    assert!(
        matches!(&full.no_growth.value_per_share,NumericValue::Missing(reason) if reason.contains("diluted shares"))
    );
    Ok(())
}

#[test]
fn explicit_different_class_claims_scale_each_security_value() -> TestResult {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let (policy, bytes) = policy::load(&root.join("policy.toml"))?;
    let mut snapshot = refresh(
        &RefreshOptions {
            as_of: "2026-12-02".into(),
            captured_at: "2026-12-03T00:00:00Z".into(),
            fixture: Some(root.join("fixtures/synthetic")),
            etf_holdings: None,
            sec_text: SecTextMode::IndexOnly,
        },
        &policy,
        &sha256(&bytes),
    )?
    .snapshot;
    for security in snapshot
        .securities
        .iter_mut()
        .filter(|item| item.ticker == "SYN.A" || item.ticker == "SYN.B")
    {
        let multiplier = if security.ticker == "SYN.A" {
            Decimal::ONE
        } else {
            Decimal::new(5, 1)
        };
        let price_date = security.price_date.clone().ok_or("price date missing")?;
        security.share_basis_override = Some(ShareBasisMetadata {
            reason: "synthetic class claim assumptions".into(),
            price_basis_date: price_date,
            share_count_basis: ShareCountBasis::LatestFiscalPeriodEnd,
            class_claim_multiplier: multiplier,
            economic_equivalence_group: Some("synthetic-common-claim".into()),
            source_hash: sha256(b"unit-test-basis"),
        });
    }
    let output = screen(&snapshot, &policy)?;
    let value_a = output
        .iter()
        .find(|row| row.ticker == "SYN.A")
        .and_then(|row| row.no_growth.value_per_share.amount())
        .ok_or("class A value missing")?;
    let value_b = output
        .iter()
        .find(|row| row.ticker == "SYN.B")
        .and_then(|row| row.no_growth.value_per_share.amount())
        .ok_or("class B value missing")?;
    assert_eq!(
        value_b.checked_div(value_a).ok_or("class ratio division")?,
        Decimal::new(5, 1)
    );
    assert!(
        !output
            .iter()
            .find(|row| row.ticker == "SYN.B")
            .ok_or("class B absent")?
            .gaps
            .iter()
            .any(|reason| reason.contains("economic claim allocation"))
    );
    Ok(())
}

#[test]
fn certainty_tier_caps_follow_policy_at_exact_boundaries() -> TestResult {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let (policy, _) = policy::load(&root.join("policy.toml"))?;
    let value = Decimal::from(100);
    for (tier, cap) in [
        (
            Some(screener::numeric::CertaintyTier::A),
            policy.margin.tier_a,
        ),
        (
            Some(screener::numeric::CertaintyTier::B),
            policy.margin.tier_b,
        ),
        (
            Some(screener::numeric::CertaintyTier::C),
            policy.margin.tier_c,
        ),
        (None, policy.margin.provisional_cap),
    ] {
        let lens = screener::numeric::value_lens_for_tier(
            value,
            Some(cap.checked_mul(value).ok_or("trigger overflow")?),
            tier,
            &policy,
        )?;
        assert_eq!(
            lens.trigger_price,
            NumericValue::Amount(cap.checked_mul(value).ok_or("trigger overflow")?)
        );
        assert!(matches!(lens.remaining_cushion, NumericValue::Amount(_)));
    }
    Ok(())
}

#[test]
fn policy_minimum_allows_a_no_growth_only_window_without_fake_growth() -> TestResult {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let (mut policy, bytes) = policy::load(&root.join("policy.toml"))?;
    policy.data.minimum_annual_years = 5;
    policy.data.target_annual_years = 5;
    policy.validate()?;
    let mut snapshot = refresh(
        &RefreshOptions {
            as_of: "2026-12-02".into(),
            captured_at: "2026-12-03T00:00:00Z".into(),
            fixture: Some(root.join("fixtures/synthetic")),
            etf_holdings: None,
            sec_text: SecTextMode::IndexOnly,
        },
        &policy,
        &sha256(&bytes),
    )?
    .snapshot;
    let issuer_id = snapshot
        .securities
        .iter()
        .find(|item| item.ticker == "FULL")
        .ok_or("FULL absent")?
        .issuer_id
        .clone();
    let issuer = snapshot
        .issuers
        .iter_mut()
        .find(|item| item.id == issuer_id)
        .ok_or("issuer absent")?;
    let remove = issuer
        .annuals
        .len()
        .checked_sub(5)
        .ok_or("history shorter than test window")?;
    issuer.annuals.drain(..remove);
    let rows = screen(&snapshot, &policy)?;
    let row = rows
        .iter()
        .find(|item| item.ticker == "FULL")
        .ok_or("FULL absent")?;
    assert!(matches!(
        row.no_growth.value_per_share,
        NumericValue::Amount(_)
    ));
    assert!(matches!(
        row.growth.value_per_share,
        NumericValue::Missing(_)
    ));
    assert!(
        row.complete,
        "policy minimum/target, current price and usable no-growth value should qualify the numeric lane"
    );
    Ok(())
}

#[test]
fn zero_or_negative_historic_revenue_does_not_erase_other_metrics() -> TestResult {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let (policy, bytes) = policy::load(&root.join("policy.toml"))?;
    let base = refresh(
        &RefreshOptions {
            as_of: "2026-12-02".into(),
            captured_at: "2026-12-03T00:00:00Z".into(),
            fixture: Some(root.join("fixtures/synthetic")),
            etf_holdings: None,
            sec_text: SecTextMode::IndexOnly,
        },
        &policy,
        &sha256(&bytes),
    )?
    .snapshot;

    for invalid_revenue in [Decimal::ZERO, Decimal::NEGATIVE_ONE] {
        let mut snapshot = base.clone();
        let issuer_id = snapshot
            .securities
            .iter()
            .find(|item| item.ticker == "FULL")
            .ok_or("FULL absent")?
            .issuer_id
            .clone();
        let issuer = snapshot
            .issuers
            .iter_mut()
            .find(|item| item.id == issuer_id)
            .ok_or("FULL issuer absent")?;
        let oldest = issuer.annuals.first_mut().ok_or("oldest annual absent")?;
        let provenance = match oldest.fields.get("revenue") {
            Some(Observation::Value { provenance, .. }) => provenance.clone(),
            _ => return Err("oldest revenue provenance absent".into()),
        };
        oldest.fields.insert(
            "revenue".into(),
            Observation::Value {
                amount: invalid_revenue,
                provenance,
            },
        );

        let rows = screen(&snapshot, &policy)?;
        let full = rows
            .iter()
            .find(|row| row.ticker == "FULL")
            .ok_or("FULL result absent")?;
        assert!(matches!(
            full.normalized_operating_income,
            NumericValue::Amount(_)
        ));
        assert!(matches!(
            full.no_growth.value_per_share,
            NumericValue::Amount(_)
        ));
        assert!(matches!(
            full.growth.value_per_share,
            NumericValue::Missing(ref reason) if reason.contains("positive real revenue endpoints")
        ));
        assert!(
            !full
                .gaps
                .iter()
                .any(|gap| gap.contains("numeric calculation failed"))
        );
        let legacy = screener::numeric::screen_legacy(&snapshot, &policy)?;
        let legacy_full = legacy
            .iter()
            .find(|row| row.ticker == "FULL")
            .ok_or("legacy FULL metrics absent")?;
        assert!(
            legacy_full
                .gaps
                .iter()
                .any(|gap| gap.contains("numeric calculation failed"))
        );
    }
    Ok(())
}

#[test]
fn valid_sector_lens_is_not_blocked_by_missing_standard_lenses() -> TestResult {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let (mut policy, bytes) = policy::load(&root.join("policy.toml"))?;
    let mut snapshot = refresh(
        &RefreshOptions {
            as_of: "2026-12-02".into(),
            captured_at: "2026-12-03T00:00:00Z".into(),
            fixture: Some(root.join("fixtures/synthetic")),
            etf_holdings: None,
            sec_text: SecTextMode::IndexOnly,
        },
        &policy,
        &sha256(&bytes),
    )?
    .snapshot;
    let issuer_id = snapshot
        .securities
        .iter()
        .find(|item| item.ticker == "FULL")
        .ok_or("FULL absent")?
        .issuer_id
        .clone();
    policy
        .issuer_sector_groups
        .insert(issuer_id.clone(), "bank".into());
    policy.validate()?;
    let issuer = snapshot
        .issuers
        .iter_mut()
        .find(|item| item.id == issuer_id)
        .ok_or("FULL issuer absent")?;
    for annual in &mut issuer.annuals {
        annual.fields.insert(
            "revenue".into(),
            Observation::Missing {
                reason: "test missing operating lens input".into(),
            },
        );
        annual.fields.insert(
            "operatingIncome".into(),
            Observation::Missing {
                reason: "test missing operating lens input".into(),
            },
        );
    }

    let rows = screen(&snapshot, &policy)?;
    let full = rows
        .iter()
        .find(|row| row.ticker == "FULL")
        .ok_or("FULL result absent")?;
    assert!(full.simple_sector_value);
    assert!(matches!(full.sector_value, NumericValue::Amount(value) if value > Decimal::ZERO));
    assert!(matches!(
        full.no_growth.value_per_share,
        NumericValue::Missing(_)
    ));
    assert!(matches!(
        full.growth.value_per_share,
        NumericValue::Missing(_)
    ));
    assert!(
        full.complete,
        "the valid active sector lens should qualify this numeric lane"
    );
    assert!(
        !full
            .gaps
            .iter()
            .any(|gap| gap.contains("no usable valuation lens"))
    );
    let legacy = screener::numeric::screen_legacy(&snapshot, &policy)?;
    let legacy_full = legacy
        .iter()
        .find(|row| row.ticker == "FULL")
        .ok_or("legacy FULL metrics absent")?;
    assert!(
        legacy_full
            .gaps
            .iter()
            .any(|gap| gap.contains("no usable valuation lens"))
    );
    Ok(())
}

#[test]
fn price_unit_must_match_usd_valuation_before_comparison_or_anchors() -> TestResult {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let (policy, bytes) = policy::load(&root.join("policy.toml"))?;
    let base = refresh(
        &RefreshOptions {
            as_of: "2026-12-02".into(),
            captured_at: "2026-12-03T00:00:00Z".into(),
            fixture: Some(root.join("fixtures/synthetic")),
            etf_holdings: None,
            sec_text: SecTextMode::IndexOnly,
        },
        &policy,
        &sha256(&bytes),
    )?
    .snapshot;
    let baseline_metrics = screen(&base, &policy)?;
    let baseline_full = baseline_metrics
        .iter()
        .find(|row| row.ticker == "FULL")
        .ok_or("FULL metrics absent")?;
    assert!(
        !baseline_full
            .gaps
            .iter()
            .any(|gap| gap.contains("quote currency is unknown or mismatched"))
    );
    assert!(matches!(
        baseline_full.anchors.cycle_average_pe,
        NumericValue::Amount(_)
    ));

    for unsupported_unit in ["CAD_per_share", "currency_unknown_per_share"] {
        let mut snapshot = base.clone();
        let security = snapshot
            .securities
            .iter_mut()
            .find(|item| item.ticker == "FULL")
            .ok_or("FULL security absent")?;
        if let Observation::Value { amount, provenance } = security.price.clone() {
            let mut provenance = provenance;
            provenance.unit = unsupported_unit.into();
            security.price = Observation::Value { amount, provenance };
        } else {
            return Err("FULL price absent".into());
        }

        let metrics = screen(&snapshot, &policy)?;
        let full = metrics
            .iter()
            .find(|row| row.ticker == "FULL")
            .ok_or("FULL metrics absent")?;
        assert!(full.gaps.iter().any(|gap| {
            gap.contains("quote currency is unknown or mismatched") && gap.contains("USD per share")
        }));
        assert!(matches!(
            full.no_growth.remaining_cushion,
            NumericValue::Missing(_)
        ));
        assert!(matches!(
            full.anchors.cycle_average_pe,
            NumericValue::Missing(_)
        ));
        let version_022_metrics = screener::numeric::screen_0_2_2(&snapshot, &policy)?;
        let version_022_full = version_022_metrics
            .iter()
            .find(|row| row.ticker == "FULL")
            .ok_or("0.2.2 FULL metrics absent")?;
        assert!(matches!(
            version_022_full.anchors.cycle_average_pe,
            NumericValue::NotApplicable(_)
        ));
        assert!(version_022_full.anchors.earnings_yield.is_none());
        let legacy_metrics = screener::numeric::screen_legacy(&snapshot, &policy)?;
        let legacy_full = legacy_metrics
            .iter()
            .find(|row| row.ticker == "FULL")
            .ok_or("legacy FULL metrics absent")?;
        assert!(
            !legacy_full
                .gaps
                .iter()
                .any(|gap| gap.contains("quote currency is unknown or mismatched"))
        );
        assert!(matches!(
            legacy_full.anchors.cycle_average_pe,
            NumericValue::Amount(_)
        ));
        let legacy_run = decision::build_run_previous(
            &sha256(&bytes),
            &snapshot,
            &policy,
            &legacy_metrics,
            &std::collections::BTreeMap::new(),
            &std::collections::BTreeMap::new(),
            None,
        )?;
        let legacy_company = legacy_run
            .companies
            .iter()
            .find(|company| company.ticker == "FULL")
            .ok_or("legacy FULL decision absent")?;
        assert!(matches!(legacy_company.price, NumericValue::Amount(_)));
        let run = decision::build_run(
            &sha256(&bytes),
            &snapshot,
            &policy,
            &metrics,
            &std::collections::BTreeMap::new(),
            &std::collections::BTreeMap::new(),
            None,
        )?;
        let company = run
            .companies
            .iter()
            .find(|company| company.ticker == "FULL")
            .ok_or("FULL decision absent")?;
        assert_eq!(company.status, Status::DataIncomplete);
        assert!(
            matches!(company.price, NumericValue::Missing(ref reason) if reason.contains("quote currency"))
        );
        assert!(company.choices.iter().all(|choice| !choice.eligible));
        assert_eq!(
            screener::report::coverage(&snapshot).members_with_price,
            screener::report::coverage(&base).members_with_price,
            "quote coverage counts stored quotes independently of valuation eligibility"
        );
    }

    for invalid_price in [Decimal::ZERO, Decimal::NEGATIVE_ONE] {
        let mut nonpositive_price = base.clone();
        let security = nonpositive_price
            .securities
            .iter_mut()
            .find(|item| item.ticker == "FULL")
            .ok_or("FULL security absent")?;
        if let Observation::Value { provenance, .. } = security.price.clone() {
            security.price = Observation::Value {
                amount: invalid_price,
                provenance,
            };
        }
        let metrics = screen(&nonpositive_price, &policy)?;
        let run = decision::build_run(
            &sha256(&bytes),
            &nonpositive_price,
            &policy,
            &metrics,
            &std::collections::BTreeMap::new(),
            &std::collections::BTreeMap::new(),
            None,
        )?;
        let company = run
            .companies
            .iter()
            .find(|company| company.ticker == "FULL")
            .ok_or("FULL decision absent")?;
        assert!(matches!(
            company.price,
            NumericValue::Missing(ref reason) if reason.contains("positive current price")
        ));
        assert!(company.choices.iter().all(|choice| !choice.eligible));
    }

    // Reverse mismatch: USD quote with CAD statements must not make CAD
    // values comparable through USD price-dependent lenses.
    let mut foreign_annuals = base.clone();
    let full_id = foreign_annuals
        .securities
        .iter()
        .find(|security| security.ticker == "FULL")
        .ok_or("FULL security absent")?
        .issuer_id
        .clone();
    let issuer = foreign_annuals
        .issuers
        .iter_mut()
        .find(|issuer| issuer.id == full_id)
        .ok_or("FULL issuer absent")?;
    for annual in &mut issuer.annuals {
        annual.currency = "CAD".into();
    }
    let metrics = screen(&foreign_annuals, &policy)?;
    let full = metrics
        .iter()
        .find(|row| row.ticker == "FULL")
        .ok_or("FULL metrics absent")?;
    assert!(
        full.gaps
            .iter()
            .any(|gap| gap.contains("reporting currency"))
    );
    assert!(matches!(
        full.no_growth.value_per_share,
        NumericValue::Missing(_)
    ));
    assert!(matches!(
        full.anchors.cycle_average_pe,
        NumericValue::Missing(_)
    ));
    let run = decision::build_run(
        &sha256(&bytes),
        &foreign_annuals,
        &policy,
        &metrics,
        &std::collections::BTreeMap::new(),
        &std::collections::BTreeMap::new(),
        None,
    )?;
    let company = run
        .companies
        .iter()
        .find(|company| company.ticker == "FULL")
        .ok_or("FULL decision absent")?;
    assert!(matches!(
        company.price,
        NumericValue::Missing(ref reason) if reason.contains("annual valuation currency")
    ));
    assert!(
        !company
            .reasons
            .iter()
            .any(|reason| reason.contains("quote currency"))
    );

    // A USD quote remains observable when annual financial history is absent.
    let mut no_history = base.clone();
    no_history
        .issuers
        .iter_mut()
        .find(|issuer| issuer.id == full_id)
        .ok_or("FULL issuer absent")?
        .annuals
        .clear();
    let metrics = screen(&no_history, &policy)?;
    let run = decision::build_run(
        &sha256(&bytes),
        &no_history,
        &policy,
        &metrics,
        &std::collections::BTreeMap::new(),
        &std::collections::BTreeMap::new(),
        None,
    )?;
    let company = run
        .companies
        .iter()
        .find(|company| company.ticker == "FULL")
        .ok_or("FULL decision absent")?;
    assert!(matches!(company.price, NumericValue::Amount(_)));
    assert!(
        company
            .reasons
            .iter()
            .any(|reason| reason.contains("history"))
    );
    assert!(
        !company
            .reasons
            .iter()
            .any(|reason| reason.contains("quote currency"))
    );
    Ok(())
}

#[test]
fn sec_basis_uses_sec_currency_and_provenance_and_withholds_unmapped_latest_period() -> TestResult {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let (policy, bytes) = policy::load(&root.join("policy.toml"))?;
    let mut base = refresh(
        &RefreshOptions {
            as_of: "2026-12-02".into(),
            captured_at: "2026-12-03T00:00:00Z".into(),
            fixture: Some(root.join("fixtures/synthetic")),
            etf_holdings: None,
            sec_text: SecTextMode::IndexOnly,
        },
        &policy,
        &sha256(&bytes),
    )?
    .snapshot;
    base.financial_basis = Some(FinancialBasis::SecCompanyFacts);
    for security in &mut base.securities {
        security.split_history_coverage = Some(SplitHistoryCoverage {
            from_date: Some("2014-12-02".into()),
            through_date: "2026-12-02".into(),
            complete: true,
            source: "synthetic:verified-splits".into(),
            limitation: None,
        });
    }
    let issuer_id = base
        .securities
        .iter()
        .find(|security| security.ticker == "FULL")
        .ok_or("FULL security absent")?
        .issuer_id
        .clone();
    let issuer = base
        .issuers
        .iter_mut()
        .find(|issuer| issuer.id == issuer_id)
        .ok_or("FULL issuer absent")?;
    issuer.filings.clear();
    issuer.sec_annuals = issuer
        .annuals
        .iter()
        .map(|annual| sec_record_from_annual(annual, "USD"))
        .collect();
    for annual in &mut issuer.annuals {
        annual.currency = "CAD".into();
    }
    let full_security = base
        .securities
        .iter_mut()
        .find(|security| security.ticker == "FULL")
        .ok_or("FULL security absent when installing split control")?;
    let price_provenance = match &full_security.price {
        Observation::Value { provenance, .. } => provenance.clone(),
        _ => return Err("FULL price unavailable for split control".into()),
    };
    let mut numerator_provenance = price_provenance.clone();
    numerator_provenance.unit = "ratio".into();
    numerator_provenance.fiscal_period = Some("2026-01-01".into());
    numerator_provenance.location = "/synthetic/splits/0/numerator".into();
    let mut denominator_provenance = numerator_provenance.clone();
    denominator_provenance.location = "/synthetic/splits/0/denominator".into();
    full_security.splits = vec![Split {
        date: "2026-01-01".into(),
        numerator: Observation::Value {
            amount: Decimal::TWO,
            provenance: numerator_provenance,
        },
        denominator: Observation::Value {
            amount: Decimal::ONE,
            provenance: denominator_provenance,
        },
    }];

    let usd_metrics = screen(&base, &policy)?;
    let usd_full = usd_metrics
        .iter()
        .find(|row| row.ticker == "FULL")
        .ok_or("FULL SEC metrics absent")?;
    assert!(
        !usd_full
            .gaps
            .iter()
            .any(|gap| gap.contains("reporting currency"))
    );
    assert!(matches!(
        usd_full.no_growth.value_per_share,
        NumericValue::Amount(_)
    ));
    assert!(
        usd_full
            .derivations
            .iter()
            .filter(|derivation| !derivation.annual_fields.is_empty())
            .all(|derivation| derivation
                .source_paths
                .contains(&format!("/issuers/{issuer_id}/sec_annuals")))
    );
    assert!(usd_full.derivations.iter().any(|derivation| {
        derivation
            .source_paths
            .contains(&format!("/securities/FULL/price"))
    }));

    let mut positive_finance_lease = base.clone();
    let issuer = positive_finance_lease
        .issuers
        .iter_mut()
        .find(|issuer| issuer.id == issuer_id)
        .ok_or("FULL issuer absent in positive lease case")?;
    let latest = issuer
        .sec_annuals
        .last_mut()
        .ok_or("FULL SEC annuals absent in positive lease case")?;
    latest.fields.insert(
        "capitalLeaseObligations".into(),
        SecFactValue {
            state: SecFactState::Value,
            amount: Some(Decimal::from(1_000_000)),
            unit: "USD".into(),
            concepts: vec!["FinanceLeaseLiability".into()],
            locations: vec!["/facts/us-gaap/FinanceLeaseLiability/units/USD/0".into()],
            start_date: None,
            reason: None,
            transformations: vec!["reported total finance lease liability".into()],
        },
    );
    let lease_metrics = screen(&positive_finance_lease, &policy)?;
    let lease_full = lease_metrics
        .iter()
        .find(|row| row.ticker == "FULL")
        .ok_or("FULL metrics absent in positive lease case")?;
    assert!(matches!(
        lease_full.no_growth.value_per_share,
        NumericValue::Missing(ref reason)
            if reason.contains("financeLeasesOutsideDebt unavailable")
    ));

    let mut unknown_split_basis = base.clone();
    let full_security = unknown_split_basis
        .securities
        .iter_mut()
        .find(|security| security.ticker == "FULL")
        .ok_or("FULL security absent in unknown split case")?;
    full_security.split_history_coverage = None;
    let unknown_split_metrics = screen(&unknown_split_basis, &policy)?;
    let unknown_split_full = unknown_split_metrics
        .iter()
        .find(|row| row.ticker == "FULL")
        .ok_or("FULL unknown split metrics absent")?;
    assert!(matches!(
        unknown_split_full.no_growth.value_per_share,
        NumericValue::Missing(_)
    ));
    assert!(
        unknown_split_full
            .gaps
            .iter()
            .any(|gap| gap.contains("split-history coverage is unknown"))
    );

    let mut incomplete_split_basis = base.clone();
    let full_security = incomplete_split_basis
        .securities
        .iter_mut()
        .find(|security| security.ticker == "FULL")
        .ok_or("FULL security absent in incomplete split case")?;
    full_security.split_history_coverage = Some(SplitHistoryCoverage {
        from_date: Some("2014-12-02".into()),
        through_date: "2026-12-02".into(),
        complete: false,
        source: "synthetic:partial-splits".into(),
        limitation: Some("coverage gap in split history".into()),
    });
    let incomplete_split_metrics = screen(&incomplete_split_basis, &policy)?;
    let incomplete_split_full = incomplete_split_metrics
        .iter()
        .find(|row| row.ticker == "FULL")
        .ok_or("FULL incomplete split metrics absent")?;
    assert!(matches!(
        incomplete_split_full.no_growth.value_per_share,
        NumericValue::Missing(_)
    ));

    let mut cad_basis = base.clone();
    let issuer = cad_basis
        .issuers
        .iter_mut()
        .find(|issuer| issuer.id == issuer_id)
        .ok_or("FULL issuer absent in CAD case")?;
    for annual in &mut issuer.sec_annuals {
        annual.currency = "CAD".into();
        for fact in annual.fields.values_mut() {
            if fact.unit == "USD" {
                fact.unit = "CAD".into();
            }
        }
    }
    let cad_metrics = screen(&cad_basis, &policy)?;
    let cad_full = cad_metrics
        .iter()
        .find(|row| row.ticker == "FULL")
        .ok_or("FULL CAD metrics absent")?;
    assert!(
        cad_full
            .gaps
            .iter()
            .any(|gap| gap.contains("reporting currency"))
    );
    assert!(matches!(
        cad_full.no_growth.value_per_share,
        NumericValue::Missing(_)
    ));

    let mut unknown_latest = base.clone();
    let issuer = unknown_latest
        .issuers
        .iter_mut()
        .find(|issuer| issuer.id == issuer_id)
        .ok_or("FULL issuer absent in unmapped case")?;
    let latest_index = issuer
        .sec_annuals
        .iter()
        .enumerate()
        .max_by_key(|(_, annual)| annual.period_end.as_str())
        .map(|(index, _)| index)
        .ok_or("SEC annual rows absent")?;
    issuer.sec_annuals[latest_index].fiscal_year = None;
    let unknown_metrics = screen(&unknown_latest, &policy)?;
    let unknown_full = unknown_metrics
        .iter()
        .find(|row| row.ticker == "FULL")
        .ok_or("FULL unknown-latest metrics absent")?;
    assert!(matches!(
        &unknown_full.no_growth.value_per_share,
        NumericValue::Missing(reason) if reason.contains("latest SEC annual period") && reason.contains("no earlier period is substituted")
    ));
    assert!(
        unknown_full
            .gaps
            .iter()
            .any(|gap| gap.contains("latest SEC annual period")
                && gap.contains("no earlier period is substituted"))
    );

    let mut absent_latest = base;
    let issuer = absent_latest
        .issuers
        .iter_mut()
        .find(|issuer| issuer.id == issuer_id)
        .ok_or("FULL issuer absent in missing-period case")?;
    issuer.filings.push(FilingEvidence {
        form: "10-K".into(),
        accession: "0000000001-26-000002".into(),
        filing_date: "2026-11-01".into(),
        report_date: Some("2026-09-26".into()),
        primary_document: "annual.htm".into(),
        items: None,
        amended_annual: false,
        non_reliance: false,
    });
    let absent_metrics = screen(&absent_latest, &policy)?;
    let absent_full = absent_metrics
        .iter()
        .find(|row| row.ticker == "FULL")
        .ok_or("FULL missing-period metrics absent")?;
    assert!(matches!(
        &absent_full.no_growth.value_per_share,
        NumericValue::Missing(reason) if reason.contains("2026-09-26") && reason.contains("no unique mapped record")
    ));
    Ok(())
}

#[test]
fn same_accession_share_change_is_informational_and_does_not_unlock_price_value() -> TestResult {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let (policy, bytes) = policy::load(&root.join("policy.toml"))?;
    let mut snapshot = refresh(
        &RefreshOptions {
            as_of: "2026-12-02".into(),
            captured_at: "2026-12-03T00:00:00Z".into(),
            fixture: Some(root.join("fixtures/synthetic")),
            etf_holdings: None,
            sec_text: SecTextMode::IndexOnly,
        },
        &policy,
        &sha256(&bytes),
    )?
    .snapshot;
    snapshot.financial_basis = Some(FinancialBasis::SecCompanyFacts);
    let issuer_id = snapshot
        .securities
        .iter()
        .find(|security| security.ticker == "FULL")
        .ok_or("FULL security absent")?
        .issuer_id
        .clone();
    let issuer = snapshot
        .issuers
        .iter_mut()
        .find(|issuer| issuer.id == issuer_id)
        .ok_or("FULL issuer absent")?;
    issuer.filings.clear();
    issuer.sec_annuals = issuer
        .annuals
        .iter()
        .map(|annual| sec_record_from_annual(annual, "USD"))
        .collect();
    let prior = issuer
        .sec_annuals
        .get(issuer.sec_annuals.len().saturating_sub(2))
        .ok_or("prior SEC period absent")?;
    let prior_period_end = prior.period_end.clone();
    let prior_fiscal_year = prior.fiscal_year.ok_or("prior fiscal year absent")?;
    let prior_start = format!("{prior_fiscal_year}-01-01");
    let latest = issuer
        .sec_annuals
        .last_mut()
        .ok_or("latest SEC period absent")?;
    let latest_period_end = latest.period_end.clone();
    let latest_fiscal_year = latest.fiscal_year.ok_or("latest fiscal year absent")?;
    let latest_start = format!("{latest_fiscal_year}-01-01");
    let accession = latest.accession.clone();
    let form = latest.form.clone();
    let filing_date = latest.filing_date.clone();
    let current_fact = SecFactValue {
        state: SecFactState::Value,
        amount: Some(Decimal::from(12_000_000)),
        unit: "shares".into(),
        concepts: vec!["WeightedAverageNumberOfDilutedSharesOutstanding".into()],
        locations: vec![
            "/facts/us-gaap/WeightedAverageNumberOfDilutedSharesOutstanding/units/shares/0".into(),
        ],
        start_date: Some(latest_start),
        reason: None,
        transformations: Vec::new(),
    };
    latest
        .fields
        .insert("weightedAverageShsOutDil".into(), current_fact.clone());
    latest.same_accession_share_periods = vec![
        screener::model::SecSharePeriod {
            fiscal_year: prior_fiscal_year,
            period_end: prior_period_end.clone(),
            fact: SecFactValue {
                state: SecFactState::Value,
                amount: Some(Decimal::from(10_000_000)),
                unit: "shares".into(),
                concepts: vec!["WeightedAverageNumberOfDilutedSharesOutstanding".into()],
                locations: vec![
                    "/facts/us-gaap/WeightedAverageNumberOfDilutedSharesOutstanding/units/shares/1"
                        .into(),
                ],
                start_date: Some(prior_start),
                reason: None,
                transformations: Vec::new(),
            },
        },
        screener::model::SecSharePeriod {
            fiscal_year: latest_fiscal_year,
            period_end: latest_period_end.clone(),
            fact: current_fact,
        },
    ];
    issuer.filings.push(FilingEvidence {
        form,
        accession,
        filing_date,
        report_date: Some(latest_period_end.clone()),
        primary_document: "latest-annual.htm".into(),
        items: None,
        amended_annual: false,
        non_reliance: false,
    });
    let security = snapshot
        .securities
        .iter_mut()
        .find(|security| security.ticker == "FULL")
        .ok_or("FULL security absent for coverage control")?;
    security.split_history_coverage = None;

    let results = screen(&snapshot, &policy)?;
    let full = results
        .iter()
        .find(|result| result.ticker == "FULL")
        .ok_or("FULL metrics absent")?;
    assert_eq!(
        full.same_accession_one_year_share_change,
        Some(Decimal::new(2, 1))
    );
    assert!(matches!(
        full.no_growth.value_per_share,
        NumericValue::Missing(_)
    ));
    assert!(!full.complete);
    assert!(full.derivations.iter().any(|derivation| {
        derivation.output == "same_accession_one_year_share_change"
            && derivation.fiscal_periods
                == vec![prior_period_end.clone(), latest_period_end.clone()]
            && derivation
                .source_paths
                .iter()
                .any(|path| path.contains("same_accession_share_periods"))
    }));

    let mut archived_024 = snapshot;
    archived_024.producer_version = "0.2.4".into();
    let archived_issuer = archived_024
        .issuers
        .iter_mut()
        .find(|issuer| issuer.id == issuer_id)
        .ok_or("archived FULL issuer absent")?;
    let archived_latest = archived_issuer
        .sec_annuals
        .last_mut()
        .ok_or("archived FULL latest SEC record absent")?;
    archived_latest.same_accession_share_periods.clear();
    let archived_results = screen(&archived_024, &policy)?;
    let archived_full = archived_results
        .iter()
        .find(|result| result.ticker == "FULL")
        .ok_or("archived FULL metrics absent")?;
    assert_eq!(archived_full.same_accession_one_year_share_change, None);
    assert!(
        !archived_full
            .derivations
            .iter()
            .any(|derivation| derivation.output == "same_accession_one_year_share_change")
    );
    Ok(())
}
