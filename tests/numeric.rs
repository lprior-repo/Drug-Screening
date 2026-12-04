use std::path::Path;

use rust_decimal::Decimal;
use screener::{
    model::{Observation, ShareBasisMetadata, ShareCountBasis, Split, sha256},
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
        "24.95198125015130",
        Decimal::new(1, 10),
    )?;
    close(
        full.growth
            .trigger_price
            .amount()
            .ok_or("growth trigger missing")?,
        "16.46830762509986",
        Decimal::new(1, 10),
    )?;
    Ok(())
}

#[test]
fn fixture_matches_independent_no_growth_and_growth_oracles() -> TestResult {
    fixture()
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
