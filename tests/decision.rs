use std::{collections::BTreeMap, path::Path};

use screener::{
    decision::{
        Reconciliation, ResearchRecord, RunResult, Status, VerifiedFilter, build_run,
        build_run_0_2_2, build_run_legacy, build_run_previous,
    },
    model::{Observation, sha256},
    numeric::{NumericValue, screen},
    policy,
    research::Verdict,
    sources::{RefreshOptions, SecTextMode, refresh},
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

#[derive(Clone, Copy)]
enum Engine {
    Current,
    Version022,
    Previous,
    Legacy,
}

fn fixture(
    run_level_complete: bool,
    light_filter3_fail: bool,
    engine: Engine,
    reconciliation_passed: bool,
    run_note_present: bool,
) -> TestResult<RunResult> {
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
        run_note_present,
        answer_fingerprint: "a".repeat(64),
    };
    let research = BTreeMap::from([("FULL".into(), evidence)]);
    let reconciliations = BTreeMap::from([(
        "FULL".into(),
        Reconciliation {
            passed: reconciliation_passed,
            reasons: if reconciliation_passed {
                Vec::new()
            } else {
                vec!["synthetic reconciliation mismatch".into()]
            },
        },
    )]);
    let run = match engine {
        Engine::Current => build_run(
            &"b".repeat(64),
            &snapshot,
            &policy,
            &metrics,
            &research,
            &reconciliations,
            Some("Cycle is mid-range.".into()),
        )?,
        Engine::Version022 => build_run_0_2_2(
            &"b".repeat(64),
            &snapshot,
            &policy,
            &metrics,
            &research,
            &reconciliations,
            Some("Cycle is mid-range.".into()),
        )?,
        Engine::Previous => build_run_previous(
            &"b".repeat(64),
            &snapshot,
            &policy,
            &metrics,
            &research,
            &reconciliations,
            Some("Cycle is mid-range.".into()),
        )?,
        Engine::Legacy => build_run_legacy(
            &"b".repeat(64),
            &snapshot,
            &policy,
            &metrics,
            &research,
            &reconciliations,
            Some("Cycle is mid-range.".into()),
        )?,
    };
    let full_result = run
        .companies
        .iter()
        .find(|company| company.ticker == "FULL")
        .ok_or("FULL decision missing")?;
    if !light_filter3_fail {
        assert_eq!(full_result.trigger, NumericValue::Amount(trigger));
        assert_eq!(full_result.chosen_lens.as_deref(), Some("no_growth"));
    }
    Ok(run)
}

fn fixture_status(
    run_level_complete: bool,
    light_filter3_fail: bool,
    engine: Engine,
) -> TestResult<Status> {
    let run = fixture(run_level_complete, light_filter3_fail, engine, true, true)?;
    run.companies
        .iter()
        .find(|company| company.ticker == "FULL")
        .map(|company| company.status.clone())
        .ok_or_else(|| "FULL decision missing".into())
}

#[test]
fn confirmed_light_and_deep_answers_clear_exact_price_gate() -> TestResult {
    assert_eq!(
        fixture_status(true, false, Engine::Current)?,
        Status::ReadyForDecision
    );
    Ok(())
}

#[test]
fn incomplete_run_level_answers_block_current_readiness() -> TestResult {
    assert_eq!(
        fixture_status(false, false, Engine::Current)?,
        Status::DeepReview
    );
    Ok(())
}

#[test]
fn verified_light_filter_three_failure_rejects_without_deep_answers() -> TestResult {
    let run = fixture(true, true, Engine::Current, true, true)?;
    let full = run
        .companies
        .iter()
        .find(|company| company.ticker == "FULL")
        .ok_or("FULL absent")?;
    assert_eq!(full.status, Status::Rejected);
    assert!(
        full.reasons
            .iter()
            .any(|reason| reason.contains("verified hard-stop failure: filters 3"))
    );
    let audit = run
        .audit
        .iter()
        .find(|item| item.ticker == "FULL")
        .ok_or("audit item absent")?;
    assert_eq!(audit.original_failures, vec![3]);
    let near_miss = run
        .near_misses
        .iter()
        .find(|item| item.ticker == "FULL")
        .ok_or("near miss absent")?;
    assert!(
        near_miss
            .reasons
            .iter()
            .any(|reason| reason == "rejected on exactly one filter")
    );
    Ok(())
}

#[test]
fn current_decision_keeps_all_simultaneous_blockers() -> TestResult {
    let run = fixture(false, true, Engine::Current, false, false)?;
    let full = run
        .companies
        .iter()
        .find(|company| company.ticker == "FULL")
        .ok_or("FULL absent")?;
    assert_eq!(full.status, Status::Rejected);
    for expected in [
        "synthetic reconciliation mismatch",
        "verified hard-stop failure: filters 3",
        "run-level cycle note or owner decision missing",
        "run-level framework answers incomplete",
    ] {
        assert!(
            full.reasons.iter().any(|reason| reason.contains(expected)),
            "missing blocker: {expected}"
        );
    }
    let archived = fixture(false, true, Engine::Version022, false, false)?;
    let archived_full = archived
        .companies
        .iter()
        .find(|company| company.ticker == "FULL")
        .ok_or("archived FULL absent")?;
    assert_eq!(archived_full.status, Status::Rejected);
    assert!(
        !archived_full
            .reasons
            .iter()
            .any(|reason| reason.contains("run-level framework answers incomplete"))
    );
    let prior = fixture(false, true, Engine::Previous, false, false)?;
    let prior_full = prior
        .companies
        .iter()
        .find(|company| company.ticker == "FULL")
        .ok_or("prior FULL absent")?;
    assert_eq!(prior_full.status, Status::Rejected);
    assert!(
        !prior_full
            .reasons
            .iter()
            .any(|reason| reason.contains("run-level framework answers incomplete"))
    );
    Ok(())
}

#[test]
fn replay_022_audit_selection_matches_current_while_blockers_differ() -> TestResult {
    let current = fixture(false, true, Engine::Current, false, false)?;
    let archived = fixture(false, true, Engine::Version022, false, false)?;
    let prior = fixture(false, true, Engine::Previous, false, false)?;
    let failed = current
        .audit
        .iter()
        .find(|item| item.ticker == "FULL")
        .ok_or("FULL audit item absent")?;
    assert_eq!(failed.original_failures, vec![3]);
    assert_eq!(archived.audit, current.audit);
    assert_eq!(prior.audit, current.audit);
    let archived_full = archived
        .companies
        .iter()
        .find(|company| company.ticker == "FULL")
        .ok_or("archived FULL absent")?;
    assert!(
        !archived_full
            .reasons
            .iter()
            .any(|reason| reason.contains("run-level framework answers incomplete"))
    );
    Ok(())
}

#[test]
fn summary_names_selected_lens_and_simple_sector_value() -> TestResult {
    let mut run = fixture(true, false, Engine::Current, true, true)?;
    let full = run
        .companies
        .iter_mut()
        .find(|company| company.ticker == "FULL")
        .ok_or("FULL absent")?;
    full.chosen_lens = Some("sector".into());
    full.metrics.simple_sector_value = true;
    let summary = screener::decision::summary(&run)?;
    assert!(summary.contains("lens sector (simple sector value)"));
    Ok(())
}

#[test]
fn legacy_engine_keeps_its_historical_decision_semantics() -> TestResult {
    assert_eq!(
        fixture_status(false, false, Engine::Legacy)?,
        Status::ReadyForDecision
    );
    assert_eq!(
        fixture_status(true, true, Engine::Legacy)?,
        Status::NeedsResearch
    );
    Ok(())
}

#[test]
fn require_revised_filter4_recomputes_coverage_and_near_misses_after_demotion() -> TestResult {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let (policy, policy_bytes) = policy::load(&root.join("policy.toml"))?;
    let policy_hash = sha256(&policy_bytes);
    let snapshot = refresh(
        &RefreshOptions {
            as_of: "2026-12-02".into(),
            captured_at: "2026-12-03T00:00:00Z".into(),
            fixture: Some(root.join("fixtures/synthetic")),
            etf_holdings: None,
            sec_text: SecTextMode::IndexOnly,
        },
        &policy,
        &policy_hash,
    )?
    .snapshot;
    let mut run = fixture(true, false, Engine::Current, true, true)?;
    let before_ready = run
        .status_counts
        .get("ready_for_decision")
        .copied()
        .unwrap_or(0);
    assert_eq!(before_ready, 1);
    assert_eq!(run.members_at_or_below_trigger, 1);
    let before_queue = run.coverage.queue;
    run.near_misses.push(screener::decision::NearMiss {
        ticker: "STALE".into(),
        reasons: vec!["stale entry before recompute".into()],
    });

    let f4 = screener::filter4::evaluate(
        &snapshot,
        &run.snapshot_id,
        &policy,
        &policy_hash,
        &screener::filter4::OwnerInputs::default(),
    )?;
    screener::decision::require_revised_filter4(&mut run, &f4, &policy)?;
    let demoted = run
        .companies
        .iter()
        .find(|c| c.ticker == "FULL")
        .ok_or("FULL absent")?;
    assert_eq!(demoted.status, Status::DeepReview);
    assert_eq!(
        run.status_counts
            .get("ready_for_decision")
            .copied()
            .unwrap_or(0),
        0
    );
    assert_eq!(run.members_at_or_below_trigger, 0);
    assert_eq!(run.coverage.queue, before_queue.saturating_add(1));
    assert!(!run.near_misses.iter().any(|item| item.ticker == "STALE"));
    assert!(!run.near_misses.iter().any(|item| {
        item.ticker == "FULL"
            && item
                .reasons
                .iter()
                .any(|reason| reason == "watchlist inside research band")
    }));
    Ok(())
}
