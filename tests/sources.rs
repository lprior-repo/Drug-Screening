use std::{
    fs,
    path::{Path, PathBuf},
};

use rust_decimal::Decimal;
use screener::{
    error::Error,
    model::{
        Dataset, Issuer, MAX_PAYLOAD_BYTES, Observation, SnapshotDraft, SnapshotMode,
        canonical_bytes, sha256,
    },
    policy,
    sources::{RefreshOptions, SecTextMode, refresh},
};
use serde_json::Value;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/synthetic")
}

fn draft_from(root: &Path) -> Result<SnapshotDraft, Error> {
    let policy_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("policy.toml");
    let (policy, bytes) = policy::load(&policy_path)?;
    refresh(
        &RefreshOptions {
            as_of: "2026-12-02".into(),
            captured_at: "2026-12-03T00:00:00Z".into(),
            fixture: Some(root.into()),
            etf_holdings: None,
            sec_text: SecTextMode::Fetch,
        },
        &policy,
        &sha256(&bytes),
    )
}

fn isolated_fixture() -> Result<tempfile::TempDir, Box<dyn std::error::Error>> {
    let temporary = tempfile::tempdir()?;
    let root = fixture_root();
    let manifest: Value = serde_json::from_slice(&fs::read(root.join("manifest.json"))?)?;
    let payloads = manifest
        .get("payloads")
        .and_then(Value::as_array)
        .ok_or("fixture payloads absent")?;
    assert!(payloads.len() < 64);
    for entry in payloads {
        let relative = entry
            .get("path")
            .and_then(Value::as_str)
            .ok_or("fixture path absent")?;
        let destination = temporary.path().join(relative);
        fs::create_dir_all(destination.parent().ok_or("fixture parent absent")?)?;
        fs::copy(root.join(relative), destination)?;
    }
    fs::copy(
        root.join("manifest.json"),
        temporary.path().join("manifest.json"),
    )?;
    Ok(temporary)
}

fn edit_json(path: &Path, edit: impl FnOnce(&mut Value)) -> TestResult {
    let mut value: Value = serde_json::from_slice(&fs::read(path)?)?;
    edit(&mut value);
    fs::write(path, serde_json::to_vec(&value)?)?;
    Ok(())
}

fn issuer_for<'a>(draft: &'a SnapshotDraft, ticker: &str) -> &'a Issuer {
    let security = draft
        .snapshot
        .securities
        .iter()
        .find(|security| security.ticker == ticker)
        .expect("synthetic security must remain accounted for");
    draft
        .snapshot
        .issuers
        .iter()
        .find(|issuer| issuer.id == security.issuer_id)
        .expect("synthetic security must reference an issuer")
}

fn annual_field<'a>(issuer: &'a Issuer, field: &str) -> &'a Observation {
    issuer
        .annuals
        .iter()
        .find(|annual| annual.fiscal_year == 2025)
        .and_then(|annual| annual.fields.get(field))
        .expect("latest annual field must have an explicit observation state")
}

#[test]
fn fixture_refresh_is_explicitly_synthetic_and_deterministic() -> TestResult {
    let first = draft_from(&fixture_root())?;
    let second = draft_from(&fixture_root())?;
    assert_eq!(first.snapshot.mode, SnapshotMode::Fixture);
    assert!(!first.snapshot.universe.membership_complete);
    assert_eq!(first.snapshot.securities.len(), 4);
    assert_eq!(first.snapshot.issuers.len(), 3);
    assert!(
        first
            .snapshot
            .issuers
            .iter()
            .all(|issuer| issuer.name.contains("Synthetic"))
    );
    assert!(
        first
            .snapshot
            .gaps
            .iter()
            .any(|gap| gap.code == "synthetic_fixture")
    );
    assert!(
        first
            .payloads
            .iter()
            .all(|payload| payload.reference.source.starts_with("synthetic:"))
    );
    assert_eq!(
        canonical_bytes(&first.snapshot)?,
        canonical_bytes(&second.snapshot)?
    );
    Ok(())
}

#[test]
fn dual_class_securities_share_one_statement_history_and_keep_distinct_prices() -> TestResult {
    let draft = draft_from(&fixture_root())?;
    let class_a = draft
        .snapshot
        .securities
        .iter()
        .find(|security| security.ticker == "SYN.A")
        .unwrap();
    let class_b = draft
        .snapshot
        .securities
        .iter()
        .find(|security| security.ticker == "SYN.B")
        .unwrap();
    assert_eq!(class_a.issuer_id, class_b.issuer_id);
    assert_eq!(class_a.price.amount(), Some(Decimal::new(3125, 2)));
    assert_eq!(class_b.price.amount(), Some(Decimal::new(3075, 2)));
    assert_eq!(issuer_for(&draft, "SYN.A").annuals.len(), 11);
    assert!(
        !draft
            .payloads
            .iter()
            .any(|payload| payload.reference.dataset == Dataset::Income
                && payload.reference.subject.as_deref() == Some("SYN.B"))
    );
    Ok(())
}

#[test]
fn reported_zero_null_absence_and_signed_cash_flows_are_distinct() -> TestResult {
    let draft = draft_from(&fixture_root())?;
    let complete = issuer_for(&draft, "FULL");
    let short = issuer_for(&draft, "SHORT");
    assert_eq!(
        annual_field(complete, "interestExpense").amount(),
        Some(Decimal::ZERO)
    );
    assert_eq!(
        annual_field(complete, "capitalExpenditure").amount(),
        Some(Decimal::from(-5_000_000))
    );
    assert!(matches!(
        annual_field(short, "interestExpense"),
        Observation::Missing { .. }
    ));
    assert!(matches!(
        annual_field(short, "cashAndCashEquivalents"),
        Observation::Missing { .. }
    ));
    assert_eq!(short.id, "provisional:SHORT");
    assert!(
        draft
            .snapshot
            .gaps
            .iter()
            .any(|gap| gap.code == "provisional_issuer_identity")
    );
    assert!(
        draft
            .snapshot
            .gaps
            .iter()
            .any(|gap| gap.subject.as_deref() == Some(short.id.as_str())
                && gap.code == "insufficient_history")
    );
    Ok(())
}

#[test]
fn observations_reference_received_bytes_without_decimal_rounding() -> TestResult {
    let draft = draft_from(&fixture_root())?;
    let check = |observation: &Observation| {
        if let Observation::Value { provenance, .. } = observation {
            let payload = draft
                .payloads
                .iter()
                .find(|payload| {
                    payload.reference.hash == provenance.payload_hash
                        && payload.reference.source == provenance.source
                })
                .expect("every number must reference stored source bytes");
            assert_eq!(provenance.retrieved_at, payload.reference.retrieved_at);
            assert!(!provenance.location.is_empty());
            assert!(!provenance.unit.is_empty());
            assert_eq!(sha256(&payload.bytes), provenance.payload_hash);
        }
    };
    for issuer in &draft.snapshot.issuers {
        for annual in &issuer.annuals {
            for observation in annual.fields.values() {
                check(observation);
            }
        }
    }
    for security in &draft.snapshot.securities {
        check(&security.price);
        for split in &security.splits {
            check(&split.numerator);
            check(&split.denominator);
        }
    }
    for series in &draft.snapshot.macro_series {
        for observation in &series.observations {
            check(&observation.value);
        }
    }
    let price = draft
        .snapshot
        .securities
        .iter()
        .find(|security| security.ticker == "FULL")
        .unwrap();
    assert_eq!(price.price.amount(), Some(Decimal::new(85125, 3)));
    let yield_series = draft
        .snapshot
        .macro_series
        .iter()
        .find(|series| series.series_id == "BAMLC0A0CMEY")
        .unwrap();
    assert!(
        yield_series
            .observations
            .iter()
            .any(|observation| observation.date == "2026-11-24"
                && observation.value.amount() == Some(Decimal::ZERO))
    );
    assert!(
        yield_series
            .observations
            .iter()
            .any(|observation| observation.date == "2026-11-26"
                && matches!(observation.value, Observation::Missing { .. }))
    );
    assert!(
        yield_series
            .observations
            .iter()
            .any(|observation| observation.date == "2026-12-02"
                && observation.value.amount() == Some(Decimal::new(4625, 3)))
    );
    Ok(())
}

#[test]
fn malformed_statement_payload_is_preserved_and_named_as_a_gap() -> TestResult {
    let fixture = isolated_fixture()?;
    let malformed = b"{ synthetically malformed JSON";
    fs::write(fixture.path().join("fmp/FULL/income.json"), malformed)?;
    let draft = draft_from(fixture.path())?;
    let hash = sha256(malformed);
    assert!(
        draft
            .payloads
            .iter()
            .any(|payload| payload.reference.hash == hash && payload.bytes == malformed)
    );
    assert!(
        draft
            .snapshot
            .gaps
            .iter()
            .any(|gap| gap.dataset == Dataset::Income && gap.code == "parse_error")
    );
    assert_eq!(draft.snapshot.securities.len(), 4);
    Ok(())
}

#[test]
fn denied_endpoint_body_survives_with_an_entitlement_gap() -> TestResult {
    let fixture = isolated_fixture()?;
    let denied = br#"{"Error Message":"Synthetic fixture: restricted endpoint for this account"}"#;
    fs::write(fixture.path().join("fmp/FULL/income.json"), denied)?;
    edit_json(&fixture.path().join("manifest.json"), |manifest| {
        let entry = manifest["payloads"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|entry| entry["dataset"] == "income" && entry["subject"] == "FULL")
            .unwrap();
        entry["status"] = Value::from(403);
    })?;
    let draft = draft_from(fixture.path())?;
    assert!(
        draft
            .payloads
            .iter()
            .any(|payload| payload.reference.hash == sha256(denied))
    );
    assert!(
        draft
            .snapshot
            .gaps
            .iter()
            .any(|gap| gap.dataset == Dataset::Income
                && gap.subject.as_deref() == Some("FULL")
                && gap.code == "entitlement_or_auth")
    );
    Ok(())
}

#[test]
fn invalid_numeric_field_does_not_become_zero() -> TestResult {
    let fixture = isolated_fixture()?;
    edit_json(&fixture.path().join("fmp/FULL/income.json"), |income| {
        income[0]["revenue"] = Value::Bool(false);
    })?;
    let draft = draft_from(fixture.path())?;
    assert!(matches!(
        annual_field(issuer_for(&draft, "FULL"), "revenue"),
        Observation::Missing { .. }
    ));
    assert!(
        draft
            .snapshot
            .gaps
            .iter()
            .any(|gap| gap.code == "invalid_field" && gap.detail.contains("revenue"))
    );
    Ok(())
}

#[test]
fn empty_and_malformed_membership_cannot_publish_an_empty_success() -> TestResult {
    for body in [b"[]".as_slice(), b"{invalid".as_slice()] {
        let fixture = isolated_fixture()?;
        fs::write(fixture.path().join("fmp/constituents.json"), body)?;
        fs::write(fixture.path().join("etf/holdings.csv"), b"ticker,name\n")?;
        assert!(draft_from(fixture.path()).is_err());
    }
    Ok(())
}

#[test]
fn membership_cross_check_disagreement_lists_both_directions() -> TestResult {
    let fixture = isolated_fixture()?;
    fs::write(fixture.path().join("etf/holdings.csv"),
        b"ticker,name\nFULL,Synthetic Complete Industrial\nSHORT,Synthetic Short History Labs\nSYN.A,Synthetic Dual Class Industries\nEXTRA,Synthetic Extra Holding\n")?;
    let draft = draft_from(fixture.path())?;
    assert!(!draft.snapshot.universe.membership_complete);
    assert_eq!(draft.snapshot.universe.etf_only, vec!["EXTRA"]);
    assert_eq!(draft.snapshot.universe.feed_only, vec!["SYN.B"]);
    assert!(
        draft
            .snapshot
            .gaps
            .iter()
            .any(|gap| gap.code == "membership_mismatch")
    );
    Ok(())
}

#[test]
fn missing_membership_cross_check_is_explicit() -> TestResult {
    let fixture = isolated_fixture()?;
    edit_json(&fixture.path().join("manifest.json"), |manifest| {
        manifest["payloads"]
            .as_array_mut()
            .unwrap()
            .retain(|entry| entry["dataset"] != "etf_holdings");
    })?;
    let draft = draft_from(fixture.path())?;
    assert!(!draft.snapshot.universe.membership_complete);
    assert!(
        draft
            .snapshot
            .gaps
            .iter()
            .any(|gap| gap.code == "missing_membership_cross_check")
    );
    Ok(())
}

#[test]
fn ten_observations_do_not_claim_ten_year_growth_inputs() -> TestResult {
    for (count, code) in [
        (10, "missing_ten_year_growth_endpoint"),
        (7, "partial_normalization_history"),
    ] {
        let fixture = isolated_fixture()?;
        for file in ["income.json", "balance.json", "cash_flow.json"] {
            edit_json(&fixture.path().join("fmp/FULL").join(file), |statements| {
                statements.as_array_mut().unwrap().truncate(count);
            })?;
        }
        let draft = draft_from(fixture.path())?;
        let issuer = issuer_for(&draft, "FULL");
        assert_eq!(issuer.annuals.len(), count);
        assert!(
            draft
                .snapshot
                .gaps
                .iter()
                .any(|gap| gap.subject.as_deref() == Some(issuer.id.as_str()) && gap.code == code)
        );
    }
    Ok(())
}

#[test]
fn fixture_must_be_explicitly_synthetic_and_cannot_escape_its_directory() -> TestResult {
    let fixture = isolated_fixture()?;
    edit_json(&fixture.path().join("manifest.json"), |manifest| {
        manifest["synthetic"] = Value::Bool(false)
    })?;
    assert!(draft_from(fixture.path()).is_err());
    edit_json(&fixture.path().join("manifest.json"), |manifest| {
        manifest["synthetic"] = Value::Bool(true);
        manifest["payloads"][0]["path"] = Value::String("../outside.json".into());
    })?;
    assert!(draft_from(fixture.path()).is_err());
    Ok(())
}

#[test]
fn oversized_payload_preserves_only_a_bounded_prefix_and_names_the_loss() -> TestResult {
    let fixture = isolated_fixture()?;
    let path = fixture.path().join("fmp/FULL/income.json");
    fs::File::create(path)?.set_len(MAX_PAYLOAD_BYTES + 1)?;
    let draft = draft_from(fixture.path())?;
    assert!(draft.snapshot.gaps.iter().any(|gap| {
        gap.dataset == Dataset::Income
            && gap.subject.as_deref() == Some("FULL")
            && gap.code == "response_too_large"
    }));
    let prefix = draft
        .payloads
        .iter()
        .find(|payload| {
            payload.reference.dataset == Dataset::Income
                && payload.reference.subject.as_deref() == Some("FULL")
        })
        .expect("received bounded prefix must be retained for inspection");
    assert_eq!(prefix.reference.bytes, MAX_PAYLOAD_BYTES);
    assert_eq!(u64::try_from(prefix.bytes.len())?, MAX_PAYLOAD_BYTES);
    assert!(prefix.bytes.iter().all(|byte| *byte == 0));
    assert_eq!(prefix.reference.hash, sha256(&prefix.bytes));
    assert!(
        draft
            .payloads
            .iter()
            .all(|payload| payload.reference.bytes <= MAX_PAYLOAD_BYTES)
    );
    Ok(())
}

#[test]
fn unadjusted_price_uses_endpoint_specific_adj_close_and_its_provenance() -> TestResult {
    let fixture = isolated_fixture()?;
    edit_json(&fixture.path().join("fmp/FULL/prices.json"), |prices| {
        prices[0]["close"] = Value::from(999);
    })?;
    let draft = draft_from(fixture.path())?;
    let security = draft
        .snapshot
        .securities
        .iter()
        .find(|security| security.ticker == "FULL")
        .unwrap();
    assert_eq!(security.price.amount(), Some(Decimal::new(85125, 3)));
    match &security.price {
        Observation::Value { provenance, .. } => {
            assert!(provenance.location.ends_with("/adjClose"))
        }
        _ => panic!("documented unadjusted field must be retained"),
    }
    Ok(())
}

#[test]
fn statement_cik_conflict_withholds_values_and_retains_received_payload() -> TestResult {
    let fixture = isolated_fixture()?;
    let path = fixture.path().join("fmp/FULL/income.json");
    edit_json(&path, |income| {
        income[0]["cik"] = Value::String("0000000999".into())
    })?;
    let conflicting = fs::read(path)?;
    let draft = draft_from(fixture.path())?;
    assert!(draft.snapshot.gaps.iter().any(
        |gap| gap.subject.as_deref() == Some("FULL") && gap.code == "issuer_identity_conflict"
    ));
    assert!(matches!(
        annual_field(issuer_for(&draft, "FULL"), "revenue"),
        Observation::Missing { .. }
    ));
    assert!(
        draft
            .payloads
            .iter()
            .any(|payload| payload.bytes == conflicting)
    );
    Ok(())
}

#[test]
fn duplicate_annual_dates_cannot_count_as_eleven_growth_endpoints() -> TestResult {
    let fixture = isolated_fixture()?;
    for name in ["income.json", "balance.json", "cash_flow.json"] {
        edit_json(&fixture.path().join("fmp/FULL").join(name), |statements| {
            for row in statements.as_array_mut().unwrap() {
                row["date"] = Value::String("2025-12-31".into());
            }
        })?;
    }
    let draft = draft_from(fixture.path())?;
    assert!(issuer_for(&draft, "FULL").annuals.is_empty());
    assert!(
        draft
            .snapshot
            .gaps
            .iter()
            .any(|gap| gap.subject.as_deref() == Some("cik:0000000002")
                && gap.code == "insufficient_history")
    );
    Ok(())
}

#[test]
fn blocked_refresh_returns_received_universe_evidence_without_a_snapshot() -> TestResult {
    let fixture = isolated_fixture()?;
    let malformed = b"{invalid synthetic membership";
    fs::write(fixture.path().join("fmp/constituents.json"), malformed)?;
    fs::write(fixture.path().join("etf/holdings.csv"), b"ticker,name\n")?;
    match draft_from(fixture.path()) {
        Err(Error::RefreshBlocked { evidence, .. }) => {
            assert!(
                evidence
                    .payloads
                    .iter()
                    .any(|payload| payload.bytes == malformed)
            );
            assert!(
                evidence
                    .gaps
                    .iter()
                    .any(|gap| gap.dataset == Dataset::Constituents && gap.code == "parse_error")
            );
        }
        other => panic!("expected blocked refresh with preserved evidence, received {other:?}"),
    }
    Ok(())
}

#[test]
fn daily_endpoints_cannot_claim_a_comparable_annual_history() -> TestResult {
    let fixture = isolated_fixture()?;
    for name in ["income.json", "balance.json", "cash_flow.json"] {
        edit_json(&fixture.path().join("fmp/FULL").join(name), |statements| {
            for (index, row) in statements.as_array_mut().unwrap().iter_mut().enumerate() {
                row["date"] = Value::String(format!("2025-01-{:02}", 11 - index));
            }
        })?;
    }
    let draft = draft_from(fixture.path())?;
    assert_eq!(issuer_for(&draft, "FULL").annuals.len(), 11);
    assert!(
        draft
            .snapshot
            .gaps
            .iter()
            .any(|gap| gap.subject.as_deref() == Some("cik:0000000002")
                && gap.code == "annual_duration_unverified")
    );
    assert!(
        draft
            .snapshot
            .gaps
            .iter()
            .any(|gap| gap.subject.as_deref() == Some("cik:0000000002")
                && gap.code == "insufficient_history")
    );
    Ok(())
}
