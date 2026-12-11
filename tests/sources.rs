use std::{
    fs,
    path::{Path, PathBuf},
};

use rust_decimal::Decimal;
use screener::{
    error::Error,
    model::{
        AttemptState, Dataset, FetchAttempt, Issuer, MAX_PAYLOAD_BYTES, Observation, RawPayload,
        SnapshotDraft, SnapshotMode, canonical_bytes, sha256,
    },
    policy,
    sources::{
        ReconciliationStatus, RefreshOptions, SecTextMode, reconcile_companyfacts, refresh,
        refresh_into, refresh_with_share_basis,
    },
    store::Store,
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
    assert_eq!(draft.snapshot.universe.feed_only, vec!["SYN-B"]);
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
fn partially_dated_holdings_cannot_establish_the_effective_date() -> TestResult {
    let fixture = isolated_fixture()?;
    edit_json(&fixture.path().join("manifest.json"), |manifest| {
        if let Some(payloads) = manifest["payloads"].as_array_mut() {
            payloads.retain(|entry| entry["dataset"] != "constituents");
        }
    })?;
    fs::write(
        fixture.path().join("etf/holdings.csv"),
        b"ticker,name,as_of\nETFONLY,Synthetic ETF Only One,2026-12-02\nETFSECOND,Synthetic ETF Only Two,\n",
    )?;
    let draft = draft_from(fixture.path())?;
    assert!(!draft.snapshot.universe.membership_complete);
    assert_eq!(draft.snapshot.securities.len(), 2);
    assert!(
        draft
            .snapshot
            .securities
            .iter()
            .any(|security| security.ticker == "ETFONLY")
    );
    assert!(
        draft
            .snapshot
            .securities
            .iter()
            .any(|security| security.ticker == "ETFSECOND")
    );
    assert!(draft.snapshot.gaps.iter().any(|gap| {
        gap.dataset == Dataset::EtfHoldings && gap.code == "holdings_effective_date_unverified"
    }));
    assert!(
        !draft
            .snapshot
            .universe
            .cross_check
            .contains("dated ETF ticker sets match")
    );
    Ok(())
}

#[test]
fn official_sec_ticker_map_resolves_only_unconflicted_ciks_with_provenance() -> TestResult {
    let fixture = isolated_fixture()?;
    edit_json(&fixture.path().join("fmp/constituents.json"), |rows| {
        if let Some(rows) = rows.as_array_mut() {
            for row in rows {
                match row.get("symbol").and_then(Value::as_str) {
                    Some("SHORT") => row["cik"] = Value::Null,
                    Some("FULL") => row["cik"] = Value::String("0000000002".into()),
                    _ => {}
                }
            }
        }
    })?;
    fs::create_dir_all(fixture.path().join("sec"))?;
    let ticker_bytes = br#"{"0":{"cik_str":1,"ticker":"SYN-A","title":"Synthetic Dual Class Industries"},"1":{"cik_str":1,"ticker":"SYN-B","title":"Synthetic Dual Class Industries"},"2":{"cik_str":9,"ticker":"FULL","title":"Synthetic Complete Industrial"},"3":{"cik_str":3,"ticker":"SHORT","title":"Synthetic Short History Labs"}}"#;
    fs::write(
        fixture.path().join("sec/company_tickers.json"),
        ticker_bytes,
    )?;
    edit_json(&fixture.path().join("manifest.json"), |manifest| {
        if let Some(payloads) = manifest.get_mut("payloads").and_then(Value::as_array_mut) {
            payloads.push(serde_json::json!({
                "source": "sec",
                "dataset": "sec_ticker_map",
                "subject": null,
                "path": "sec/company_tickers.json",
                "retrieved_at": "2026-12-03T00:00:00Z",
                "status": 200,
                "endpoint": "files/company_tickers.json"
            }));
        }
    })?;

    let mut draft = draft_from(fixture.path())?;
    let short = draft
        .snapshot
        .securities
        .iter()
        .find(|security| security.ticker == "SHORT")
        .ok_or("SHORT security missing")?;
    assert_eq!(short.issuer_id, "cik:0000000003");
    let short_issuer = draft
        .snapshot
        .issuers
        .iter()
        .find(|issuer| issuer.id == short.issuer_id)
        .ok_or("resolved SHORT issuer missing")?;
    let provenance = short_issuer
        .cik_provenance
        .as_ref()
        .ok_or("resolved CIK has no provenance")?;
    assert_eq!(provenance.location, "/3/cik_str");
    assert_eq!(provenance.unit, "SEC CIK");
    assert!(draft.snapshot.payloads.iter().any(|payload| {
        payload.dataset == Dataset::SecTickerMap
            && payload.hash == provenance.payload_hash
            && payload.source == provenance.source
    }));

    let full = draft
        .snapshot
        .securities
        .iter()
        .find(|security| security.ticker == "FULL")
        .ok_or("FULL security missing")?;
    assert_eq!(full.issuer_id, "provisional:FULL");
    assert!(draft.snapshot.gaps.iter().any(|gap| {
        gap.subject.as_deref() == Some("FULL") && gap.code == "issuer_identity_conflict"
    }));
    assert!(!draft.snapshot.universe.membership_complete);
    let policy_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("policy.toml");
    let (_, policy_bytes) = policy::load(&policy_path)?;
    let policy_payload = RawPayload::new(
        "local:policy.toml",
        Dataset::Policy,
        None,
        "2026-12-03T00:00:00Z",
        policy_bytes,
    )?;
    draft
        .snapshot
        .payloads
        .push(policy_payload.reference.clone());
    draft.snapshot.attempts.push(FetchAttempt {
        source: policy_payload.reference.source.clone(),
        dataset: Dataset::Policy,
        subject: None,
        state: AttemptState::Success,
        payload_hash: Some(policy_payload.reference.hash.clone()),
        detail: "policy captured for fixture publication test".into(),
    });
    draft.payloads.push(policy_payload);
    let temporary_store = tempfile::tempdir()?;
    let mut store = Store::open(temporary_store.path())?;
    store.publish(draft)?;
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

#[test]
fn companyfacts_reconciliation_and_filing_invalidation_evidence_are_available_offline() -> TestResult
{
    let draft = draft_from(&fixture_root())?;
    let issuer = issuer_for(&draft, "FULL");
    assert_eq!(issuer.filing_history_complete, Some(true));
    assert!(
        issuer
            .filings
            .iter()
            .any(|filing| filing.report_date.as_deref() == Some("2021-12-31"))
    );
    let facts = draft
        .payloads
        .iter()
        .find(|payload| {
            payload.reference.dataset == Dataset::SecCompanyFacts
                && payload.reference.subject.as_deref() == Some(issuer.id.as_str())
        })
        .ok_or("SEC companyfacts payload missing")?;
    let report = reconcile_companyfacts(issuer, &facts.bytes, "2026-12-02", Decimal::new(1, 2))?;
    assert_eq!(report.fiscal_year, Some(2025));
    assert_eq!(report.period_end.as_deref(), Some("2025-12-31"));
    assert!(report.findings.len() == 6);
    assert!(
        report
            .findings
            .iter()
            .all(|finding| matches!(finding.status, ReconciliationStatus::Checked { .. }))
    );
    assert!(
        issuer
            .filings
            .iter()
            .any(|filing| filing.form == "10-K" && filing.filing_date == "2026-02-15")
    );
    assert!(issuer.filings.iter().any(|filing| filing.form == "DEF 14A"));
    assert!(
        draft
            .payloads
            .iter()
            .any(|payload| payload.reference.dataset == Dataset::AnnualReport
                && payload.reference.subject.as_deref() == Some(issuer.id.as_str())
                && payload.bytes.len() > 100)
    );
    assert!(
        draft
            .payloads
            .iter()
            .any(|payload| payload.reference.dataset == Dataset::Proxy
                && payload.reference.subject.as_deref() == Some(issuer.id.as_str())
                && payload.bytes.len() > 100)
    );
    Ok(())
}

#[test]
fn amendments_and_non_reliance_entries_are_retained_as_invalidation_evidence() -> TestResult {
    let fixture = isolated_fixture()?;
    edit_json(
        &fixture.path().join("sec/0000000002/submissions.json"),
        |value| {
            let recent = value
                .get_mut("filings")
                .and_then(|filings| filings.get_mut("recent"))
                .and_then(Value::as_object_mut)
                .expect("recent filings object");
            for (column, item) in [
                ("accessionNumber", "0000000002-26-000003"),
                ("filingDate", "2026-03-01"),
                ("reportDate", "2025-12-31"),
                ("form", "10-K/A"),
                ("primaryDocument", "synthetic-annual.htm"),
                ("items", ""),
            ] {
                recent
                    .get_mut(column)
                    .and_then(Value::as_array_mut)
                    .expect("SEC recent column")
                    .push(Value::String(item.into()));
            }
            for (column, item) in [
                ("accessionNumber", "0000000002-26-000004"),
                ("filingDate", "2026-03-02"),
                ("reportDate", "2026-03-02"),
                ("form", "8-K"),
                ("primaryDocument", "synthetic-non-reliance.htm"),
                ("items", "4.02"),
            ] {
                recent
                    .get_mut(column)
                    .and_then(Value::as_array_mut)
                    .expect("SEC recent column")
                    .push(Value::String(item.into()));
            }
        },
    )?;
    let draft = draft_from(fixture.path())?;
    let issuer = issuer_for(&draft, "FULL");
    assert!(issuer.filings.iter().any(|filing| filing.amended_annual
        && filing.form == "10-K/A"
        && filing.accession.ends_with("000003")));
    assert!(
        issuer
            .filings
            .iter()
            .any(|filing| filing.non_reliance && filing.items.as_deref() == Some("4.02"))
    );
    Ok(())
}

#[test]
fn reconciliation_rejects_ambiguous_old_and_wrong_period_facts() -> TestResult {
    let draft = draft_from(&fixture_root())?;
    let issuer = issuer_for(&draft, "FULL");
    let facts = draft
        .payloads
        .iter()
        .find(|payload| {
            payload.reference.dataset == Dataset::SecCompanyFacts
                && payload.reference.subject.as_deref() == Some(issuer.id.as_str())
        })
        .ok_or("companyfacts payload absent")?;

    let mut prioritized: Value = serde_json::from_slice(&facts.bytes)?;
    let taxonomy = prioritized
        .get_mut("facts")
        .and_then(|value| value.get_mut("us-gaap"))
        .and_then(Value::as_object_mut)
        .ok_or("us-gaap facts object absent")?;
    taxonomy.insert("Revenues".into(), serde_json::json!({"units":{"USD":[{"start":"2025-01-01","end":"2025-12-31","val":149000000,"fy":2025,"fp":"FY","form":"10-K","filed":"2026-02-15"}]}}));
    let report = reconcile_companyfacts(
        issuer,
        &serde_json::to_vec(&prioritized)?,
        "2026-12-02",
        Decimal::new(1, 2),
    )?;
    assert!(matches!(
        report
            .findings
            .iter()
            .find(|finding| finding.field == "revenue")
            .map(|finding| &finding.status),
        Some(ReconciliationStatus::Checked { feed, filing })
            if *feed == Decimal::from(150_000_000) && *filing == Decimal::from(150_000_000)
    ));

    // Conflicting duplicate rows for one concept and filed date must not be
    // resolved by whichever row happens to appear first in companyfacts.
    let concept = "RevenueFromContractWithCustomerExcludingAssessedTax";
    let mut duplicate: Value = serde_json::from_slice(&facts.bytes)?;
    {
        let rows = duplicate["facts"]["us-gaap"][concept]["units"]["USD"]
            .as_array_mut()
            .ok_or("revenue fact rows absent")?;
        let mut conflicting_row = rows[0].clone();
        conflicting_row["val"] = Value::Number(serde_json::Number::from(149000000));
        rows.push(conflicting_row);
    }
    for reverse in [false, true] {
        if reverse {
            duplicate["facts"]["us-gaap"][concept]["units"]["USD"]
                .as_array_mut()
                .ok_or("revenue fact rows absent")?
                .reverse();
        }
        let report = reconcile_companyfacts(
            issuer,
            &serde_json::to_vec(&duplicate)?,
            "2026-12-02",
            Decimal::new(1, 2),
        )?;
        assert!(matches!(
            report
                .findings
                .iter()
                .find(|finding| finding.field == "revenue")
                .map(|finding| &finding.status),
            Some(ReconciliationStatus::Missing { .. })
        ));
    }

    let mut malformed: Value = serde_json::from_slice(&facts.bytes)?;
    let rows = malformed["facts"]["us-gaap"][concept]["units"]["USD"]
        .as_array_mut()
        .ok_or("revenue fact rows absent")?;
    let mut missing_value = rows[0].clone();
    missing_value
        .as_object_mut()
        .ok_or("revenue fact row is not an object")?
        .remove("val");
    rows.push(missing_value);
    let report = reconcile_companyfacts(
        issuer,
        &serde_json::to_vec(&malformed)?,
        "2026-12-02",
        Decimal::new(1, 2),
    )?;
    assert!(matches!(
        report
            .findings
            .iter()
            .find(|finding| finding.field == "revenue")
            .map(|finding| &finding.status),
        Some(ReconciliationStatus::Checked { feed, filing })
            if *feed == Decimal::from(150_000_000) && *filing == Decimal::from(150_000_000)
    ));

    let mut mismatch: Value = serde_json::from_slice(&facts.bytes)?;
    mismatch["facts"]["us-gaap"]["RevenueFromContractWithCustomerExcludingAssessedTax"]["units"]
        ["USD"][0]["val"] = serde_json::Number::from(160000000).into();
    let report = reconcile_companyfacts(
        issuer,
        &serde_json::to_vec(&mismatch)?,
        "2026-12-02",
        Decimal::new(1, 2),
    )?;
    assert!(matches!(
        report
            .findings
            .iter()
            .find(|finding| finding.field == "revenue")
            .map(|finding| &finding.status),
        Some(ReconciliationStatus::Mismatch { .. })
    ));

    let mut old: Value = serde_json::from_slice(&facts.bytes)?;
    old["facts"]["us-gaap"]["RevenueFromContractWithCustomerExcludingAssessedTax"]["units"]["USD"]
        [0]["filed"] = Value::String("2027-01-01".into());
    let report = reconcile_companyfacts(
        issuer,
        &serde_json::to_vec(&old)?,
        "2026-12-02",
        Decimal::new(1, 2),
    )?;
    assert!(matches!(
        report
            .findings
            .iter()
            .find(|finding| finding.field == "revenue")
            .map(|finding| &finding.status),
        Some(ReconciliationStatus::Missing { .. })
    ));

    let mut wrong_period: Value = serde_json::from_slice(&facts.bytes)?;
    wrong_period["facts"]["us-gaap"]["RevenueFromContractWithCustomerExcludingAssessedTax"]["units"]
        ["USD"][0]["start"] = Value::String("2025-12-30".into());
    let report = reconcile_companyfacts(
        issuer,
        &serde_json::to_vec(&wrong_period)?,
        "2026-12-02",
        Decimal::new(1, 2),
    )?;
    assert!(matches!(
        report
            .findings
            .iter()
            .find(|finding| finding.field == "revenue")
            .map(|finding| &finding.status),
        Some(ReconciliationStatus::Missing { .. })
    ));

    let mut wrong_cik: Value = serde_json::from_slice(&facts.bytes)?;
    wrong_cik["cik"] = Value::Number(serde_json::Number::from(99));
    let report = reconcile_companyfacts(
        issuer,
        &serde_json::to_vec(&wrong_cik)?,
        "2026-12-02",
        Decimal::new(1, 2),
    )?;
    assert!(
        report
            .findings
            .iter()
            .all(|finding| matches!(finding.status, ReconciliationStatus::Missing { .. }))
    );

    let mut foreign_currency_issuer = issuer.clone();
    if let Some(annual) = foreign_currency_issuer
        .annuals
        .iter_mut()
        .find(|annual| annual.fiscal_year == 2025)
    {
        annual.currency = "EUR".into();
    }
    let report = reconcile_companyfacts(
        &foreign_currency_issuer,
        &facts.bytes,
        "2026-12-02",
        Decimal::new(1, 2),
    )?;
    assert!(
        matches!(report.findings.iter().find(|finding| finding.field == "revenue").map(|finding| &finding.status), Some(ReconciliationStatus::Missing { reason }) if reason.contains("currency is not USD"))
    );
    Ok(())
}

#[test]
fn staged_refresh_keeps_payload_bytes_out_of_the_returned_draft() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let mut store = Store::open(temporary.path())?;
    let mut stage = store.begin_stage()?;
    let policy_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("policy.toml");
    let (policy, bytes) = policy::load(&policy_path)?;
    let snapshot = refresh_into(
        &RefreshOptions {
            as_of: "2026-12-02".into(),
            captured_at: "2026-12-03T00:00:00Z".into(),
            fixture: Some(fixture_root()),
            etf_holdings: None,
            sec_text: SecTextMode::Fetch,
        },
        &policy,
        &sha256(&bytes),
        &mut stage,
    )?;
    let policy_payload = RawPayload::new(
        "local:policy.toml",
        Dataset::Policy,
        None,
        "2026-12-03T00:00:00Z",
        bytes,
    )?;
    let policy_reference = stage.put_payload(&policy_payload)?;
    let mut snapshot = snapshot;
    snapshot.payloads.push(policy_reference);
    snapshot.attempts.push(FetchAttempt {
        source: "local:policy.toml".into(),
        dataset: Dataset::Policy,
        subject: None,
        state: AttemptState::Success,
        payload_hash: Some(policy_payload.reference.hash.clone()),
        detail: "policy captured for staged source test".into(),
    });
    let refs = stage.payload_refs()?;
    assert_eq!(snapshot.payloads.len(), refs.len());
    assert!(
        snapshot
            .payloads
            .iter()
            .all(|reference| stage.contains(&reference.hash).unwrap_or(false))
    );
    let snapshot_id = store.publish_staged(snapshot, &stage)?;
    let stored = store.verify(&snapshot_id)?;
    assert!(!stored.payloads.is_empty());
    Ok(())
}

#[test]
fn owner_share_basis_input_qualifies_equivalent_and_divergent_class_claims() -> TestResult {
    let temporary = tempfile::tempdir()?;
    let input = temporary.path().join("share-basis.json");
    fs::write(&input, br#"{"schema_version":1,"securities":[{"ticker":"SYN.A","price_basis_date":"2026-12-02","diluted_shares_basis_date":"latest_fiscal_period_end","class_claim_multiplier":"1","economic_equivalence_group":"ordinary","reason":"synthetic owner review verifies equal economic claims"},{"ticker":"SYN.B","price_basis_date":"2026-12-02","diluted_shares_basis_date":"latest_fiscal_period_end","class_claim_multiplier":"1","economic_equivalence_group":"ordinary","reason":"synthetic owner review verifies equal economic claims"},{"ticker":"FULL","price_basis_date":"2026-12-02","diluted_shares_basis_date":"latest_fiscal_period_end","class_claim_multiplier":"1","economic_equivalence_group":null,"reason":"single-class synthetic reference"}]}"#)?;
    let policy_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("policy.toml");
    let (policy, bytes) = policy::load(&policy_path)?;
    let draft = refresh_with_share_basis(
        &RefreshOptions {
            as_of: "2026-12-02".into(),
            captured_at: "2026-12-03T00:00:00Z".into(),
            fixture: Some(fixture_root()),
            etf_holdings: None,
            sec_text: SecTextMode::Fetch,
        },
        &policy,
        &sha256(&bytes),
        Some(&input),
    )?;
    let dual = issuer_for(&draft, "SYN.A");
    assert!(
        !draft
            .snapshot
            .gaps
            .iter()
            .any(|gap| gap.subject.as_deref() == Some(dual.id.as_str())
                && gap.code == "share_class_allocation_unverified")
    );
    assert!(
        draft
            .snapshot
            .securities
            .iter()
            .filter(|security| security.issuer_id == dual.id)
            .all(|security| security
                .share_basis_override
                .as_ref()
                .is_some_and(|basis| basis.class_claim_multiplier == Decimal::ONE))
    );
    let full = draft
        .snapshot
        .securities
        .iter()
        .find(|security| security.ticker == "FULL")
        .ok_or("FULL security absent")?;
    assert_eq!(
        full.share_basis_override
            .as_ref()
            .map(|basis| basis.share_count_basis.clone()),
        Some(screener::model::ShareCountBasis::LatestFiscalPeriodEnd)
    );
    assert!(
        draft
            .payloads
            .iter()
            .any(
                |payload| payload.reference.dataset == Dataset::ShareBasisMetadata
                    && payload.reference.source == "user_input"
            )
    );

    let mut input_value: Value = serde_json::from_slice(&fs::read(&input)?)?;
    let rows = input_value
        .get_mut("securities")
        .and_then(Value::as_array_mut)
        .ok_or("share-basis securities absent")?;
    let second_class = rows.get_mut(1).ok_or("second class absent")?;
    second_class["class_claim_multiplier"] = Value::String("2".into());
    second_class["economic_equivalence_group"] = Value::String("preferred-claim".into());
    fs::write(&input, serde_json::to_vec(&input_value)?)?;
    let divergent = refresh_with_share_basis(
        &RefreshOptions {
            as_of: "2026-12-02".into(),
            captured_at: "2026-12-03T00:00:00Z".into(),
            fixture: Some(fixture_root()),
            etf_holdings: None,
            sec_text: SecTextMode::Fetch,
        },
        &policy,
        &sha256(&bytes),
        Some(&input),
    )?;
    assert_eq!(
        divergent
            .snapshot
            .securities
            .iter()
            .find(|security| security.ticker == "SYN.A")
            .and_then(|security| security.share_basis_override.as_ref())
            .map(|basis| basis.class_claim_multiplier),
        Some(Decimal::ONE)
    );
    assert_eq!(
        divergent
            .snapshot
            .securities
            .iter()
            .find(|security| security.ticker == "SYN.B")
            .and_then(|security| security.share_basis_override.as_ref())
            .map(|basis| basis.class_claim_multiplier),
        Some(Decimal::new(2, 0))
    );
    Ok(())
}
