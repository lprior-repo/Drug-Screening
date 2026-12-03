use std::{collections::BTreeMap, path::Path};

use screener::{
    decision::{Reconciliation, ResearchRecord, Status, VerifiedFilter, build_run},
    model::{Observation, sha256},
    numeric::{NumericValue, screen},
    policy,
    research::Verdict,
    sources::{RefreshOptions, SecTextMode, refresh},
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn fixture() -> TestResult {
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
        .map(|filter| VerifiedFilter {
            filter,
            verdict: Verdict::Pass,
            verified_fail: false,
        })
        .collect();
    let evidence = ResearchRecord {
        filing_hash: "f".repeat(64),
        light_complete: true,
        light_fresh: true,
        light_pass: true,
        certainty_tier: Some("A".into()),
        filters: answer_filters,
        answers: Vec::new(),
        deep_complete: true,
        deep_fresh: true,
        owner_filters: Vec::new(),
        run_level_complete: true,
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
    let run = build_run(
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
    assert_eq!(
        full_result.status,
        Status::ReadyForDecision,
        "reasons: {:?}; metric complete: {}; reconciliation: {:?}; price: {:?}; choices: {:?}",
        full_result.reasons,
        full_result.metrics.complete,
        full_result.reconciliation,
        full_result.price,
        full_result.choices
    );
    assert_eq!(full_result.trigger, NumericValue::Amount(trigger));
    assert_eq!(full_result.chosen_lens.as_deref(), Some("no_growth"));
    Ok(())
}

#[test]
fn confirmed_light_and_deep_answers_clear_exact_price_gate() -> TestResult {
    fixture()
}
