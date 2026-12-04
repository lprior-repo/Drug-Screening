use std::{collections::BTreeMap, path::Path};

use screener::{
    decision::{
        Reconciliation, ResearchRecord, Status, VerifiedFilter, build_run, build_run_legacy,
    },
    model::{Observation, sha256},
    numeric::{NumericValue, screen},
    policy,
    research::Verdict,
    sources::{RefreshOptions, SecTextMode, refresh},
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn fixture(run_level_complete: bool, light_filter3_fail: bool, legacy: bool) -> TestResult<Status> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let (policy, policy_bytes) = policy::load(&root.join("policy.toml"))?;
    let mut snapshot = refresh(
        &RefreshOptions {
            as_of: "2026-12-02".into(),
            captured_at: "2026-12-03T00:00:00Z".into(),
            fixture: Some(root.join("fixtures/synthetic")),
            etf_holdings: None,
            sec_text: SecTextMode::IndexOnly,
        },
        &policy,
        &sha256(&policy_bytes),
    )?
    .snapshot;
    let provenance = snapshot
        .securities
        .iter()
        .find(|security| security.ticker == "FULL")
        .ok_or("FULL fixture security missing")?
        .price
        .clone();
    let provenance = match provenance {
        Observation::Value { provenance, .. } => provenance,
        _ => return Err("FULL fixture price missing".into()),
    };
    let metrics_before = screen(&snapshot, &policy)?;
    let full_metrics = metrics_before
        .iter()
        .find(|metrics| metrics.ticker == "FULL")
        .ok_or("FULL numeric metrics missing")?;
    let value = match &full_metrics.no_growth.value_per_share {
        NumericValue::Amount(value) => *value,
        _ => return Err("FULL value missing".into()),
    };
    let trigger = value
        .checked_mul(policy.margin.tier_a)
        .ok_or("trigger overflow")?;
    let full = snapshot
        .securities
        .iter_mut()
        .find(|security| security.ticker == "FULL")
        .ok_or("FULL fixture security missing")?;
    full.price = Observation::Value {
        amount: trigger,
        provenance,
    };
    let metrics = screen(&snapshot, &policy)?;
    let answer_filters = [1_u8, 2, 3, 5]
        .into_iter()
        .map(|filter| {
            let failed = filter == 3 && light_filter3_fail;
            VerifiedFilter {
                filter,
                verdict: if failed { Verdict::Fail } else { Verdict::Pass },
                verified_fail: failed,
            }
        })
        .collect();
    let evidence = ResearchRecord {
        filing_hash: "f".repeat(64),
        light_complete: true,
        light_fresh: true,
        light_pass: !light_filter3_fail,
        certainty_tier: Some("A".into()),
        filters: answer_filters,
        answers: Vec::new(),
        deep_complete: !light_filter3_fail,
        deep_fresh: !light_filter3_fail,
        owner_filters: Vec::new(),
        run_level_complete,
        run_note_present: true,
        answer_fingerprint: "a".repeat(64),
    };
    let research = BTreeMap::from([("FULL".into(), evidence)]);
    let reconciliations = BTreeMap::from([(
        "FULL".into(),
        Reconciliation {
            passed: true,
            reasons: Vec::new(),
        },
    )]);
    let build = if legacy { build_run_legacy } else { build_run };
    let run = build(
        &"b".repeat(64),
        &snapshot,
        &policy,
        &metrics,
        &research,
        &reconciliations,
        Some("Cycle is mid-range.".into()),
    )?;
    let full_result = run
        .companies
        .iter()
        .find(|company| company.ticker == "FULL")
        .ok_or("FULL decision missing")?;
    if !light_filter3_fail {
        assert_eq!(full_result.trigger, NumericValue::Amount(trigger));
        assert_eq!(full_result.chosen_lens.as_deref(), Some("no_growth"));
    }
    Ok(full_result.status.clone())
}

#[test]
fn confirmed_light_and_deep_answers_clear_exact_price_gate() -> TestResult {
    assert_eq!(fixture(true, false, false)?, Status::ReadyForDecision);
    Ok(())
}

#[test]
fn incomplete_run_level_answers_block_current_readiness() -> TestResult {
    assert_eq!(fixture(false, false, false)?, Status::DeepReview);
    Ok(())
}

#[test]
fn verified_light_filter_three_failure_rejects_without_deep_answers() -> TestResult {
    assert_eq!(fixture(true, true, false)?, Status::Rejected);
    Ok(())
}

#[test]
fn legacy_engine_keeps_its_historical_decision_semantics() -> TestResult {
    assert_eq!(fixture(false, false, true)?, Status::ReadyForDecision);
    assert_eq!(fixture(true, true, true)?, Status::NeedsResearch);
    Ok(())
}
