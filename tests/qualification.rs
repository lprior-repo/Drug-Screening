use std::path::Path;

use screener::{
    model::{
        AnnualRecord, AttemptState, Dataset, FetchAttempt, Issuer, Observation, Provenance,
        RawPayload, sha256,
    },
    policy,
    qualification::{
        ReferenceAttestation, ReferenceCheck, ReferenceSet, qualify, validate_reference_set,
    },
    research::QuestionRegistry,
    sources::{
        ReconciliationStatus, RefreshOptions, SecTextMode, reconcile_companyfacts_for_accession,
        refresh,
    },
    store::Store,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn synthetic_qualification_measures_extraction_without_claiming_live_acceptance() -> TestResult {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let (policy, policy_bytes) = policy::load(&root.join("policy.toml"))?;
    let mut draft = refresh(
        &RefreshOptions {
            as_of: "2026-12-02".into(),
            captured_at: "2026-12-03T00:00:00Z".into(),
            fixture: Some(root.join("fixtures/synthetic")),
            etf_holdings: None,
            sec_text: SecTextMode::Fetch,
        },
        &policy,
        &sha256(&policy_bytes),
    )?;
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
        source: "local:policy.toml".into(),
        dataset: Dataset::Policy,
        subject: None,
        state: AttemptState::Success,
        payload_hash: Some(policy_payload.reference.hash.clone()),
        detail: "policy captured for qualification test".into(),
    });
    draft.payloads.push(policy_payload);
    let temp = tempfile::tempdir()?;
    let mut store = Store::open(temp.path())?;
    let snapshot_id = store.publish(draft)?;
    let mut snapshot = store.verify(&snapshot_id)?;
    let registry = QuestionRegistry::load(&root.join("questions.toml"))?;
    let report = qualify(&store, &snapshot, &registry, None)?;

    assert_eq!(report.snapshot_id, snapshot_id);
    assert!(report.extraction_attempts > 0);
    assert_eq!(
        report.extraction_attempts,
        report.extraction_passed + report.extraction_failed
    );
    assert!(report.extraction_passed > 0);
    assert!(!report.live_filing_qualification_passed);
    assert!(!report.reference_roles_complete);
    assert_eq!(report.universe_members, snapshot.securities.len());
    assert_eq!(report.members_attempted, snapshot.securities.len());
    assert_eq!(
        report.reference_tolerance,
        policy.data.reconciliation_tolerance
    );
    assert!(!report.outcomes.is_empty());
    assert!(
        report
            .outcomes
            .iter()
            .all(|outcome| !outcome.ticker.is_empty())
    );
    assert!(
        report
            .limitations
            .iter()
            .any(|item| item.contains("synthetic"))
    );
    assert!(report.registry_authoritative);

    let mut custom_registry = registry.clone();
    custom_registry.version.push_str("-custom");
    let custom_report = qualify(&store, &snapshot, &custom_registry, None)?;
    assert!(!custom_report.registry_authoritative);
    assert!(!custom_report.live_filing_qualification_passed);

    let annual = snapshot
        .payloads
        .iter()
        .find(|payload| payload.dataset == Dataset::AnnualReport)
        .ok_or("fixture annual payload missing")?;
    let subject = annual.subject.clone().ok_or("annual subject missing")?;
    let annual_hash = annual.hash.clone();
    let receipt = snapshot
        .attempts
        .iter_mut()
        .find(|attempt| {
            attempt.dataset == Dataset::AnnualReport
                && attempt.subject.as_deref() == Some(subject.as_str())
                && attempt.payload_hash.as_deref() == Some(annual_hash.as_str())
        })
        .ok_or("annual source attempt missing")?;
    receipt.state = AttemptState::Failed;
    let failed_receipt_report = qualify(&store, &snapshot, &registry, None)?;
    assert!(failed_receipt_report.outcomes.iter().any(|outcome| {
        outcome.issuer_id == subject
            && outcome
                .required_sources
                .iter()
                .any(|source| source == "annual_report")
            && !outcome.passed
    }));
    Ok(())
}

#[test]
fn reference_set_rejects_duplicate_issuers_and_duplicate_fields() -> TestResult {
    let roles = [
        "bank",
        "insurer",
        "equity_reit",
        "cyclical",
        "recent_spinoff",
        "serial_acquirer",
        "negative_equity",
        "dual_class",
        "non_calendar_fiscal_year",
        "plain_industrial",
    ];
    let fields = [
        "revenue",
        "operatingIncome",
        "netIncome",
        "weightedAverageShsOutDil",
        "totalDebt",
        "cashAndCashEquivalents",
    ];
    let entries = roles
        .iter()
        .enumerate()
        .map(|(number, role)| ReferenceAttestation {
            role: (*role).into(),
            ticker: format!("T{number}"),
            issuer_id: format!("issuer-{number}"),
            accession: format!("000000000{number}-25-000001"),
            source_url: format!(
                "https://www.sec.gov/Archives/edgar/data/{number}/000000000{number}25000001/a.htm"
            ),
            source_payload_hash: "a".repeat(64),
            period_end: "2025-12-31".into(),
            attested_by: "independent-reviewer".into(),
            checks: fields
                .iter()
                .map(|field| ReferenceCheck {
                    field: (*field).into(),
                    expected: rust_decimal::Decimal::ONE,
                    unit: if *field == "weightedAverageShsOutDil" {
                        "shares".into()
                    } else {
                        "USD".into()
                    },
                })
                .collect(),
        })
        .collect();
    let mut set = ReferenceSet {
        version: 1,
        entries,
    };
    assert!(validate_reference_set(&set).is_ok());

    let mut duplicate_fields = set.clone();
    if let Some(second) = duplicate_fields.entries.get_mut(1) {
        if let Some(first_field) = second.checks.first().map(|check| check.field.clone()) {
            if let Some(next) = second.checks.get_mut(1) {
                next.field = first_field;
            }
        }
    }
    assert!(validate_reference_set(&duplicate_fields).is_err());

    if let Some(first) = set.entries.first().map(|entry| entry.issuer_id.clone()) {
        if let Some(second) = set.entries.get_mut(1) {
            second.issuer_id = first;
        }
    }
    assert!(validate_reference_set(&set).is_err());
    Ok(())
}

#[test]
fn reference_reconciliation_uses_only_attested_sec_accession() -> TestResult {
    let provenance = Provenance {
        payload_hash: "a".repeat(64),
        source: "fixture".into(),
        location: "/annual/revenue".into(),
        fiscal_period: Some("2025-12-31".into()),
        unit: "USD".into(),
        retrieved_at: "2026-12-03T00:00:00Z".into(),
        transformations: Vec::new(),
    };
    let fields = std::collections::BTreeMap::from([(
        "revenue".into(),
        Observation::Value {
            amount: rust_decimal::Decimal::from(150),
            provenance,
        },
    )]);
    let issuer = Issuer {
        id: "issuer-2".into(),
        cik: Some("0000000002".into()),
        cik_provenance: None,
        name: "Reference Test".into(),
        sector: None,
        industry: None,
        annuals: vec![AnnualRecord {
            fiscal_year: 2025,
            period_end: "2025-12-31".into(),
            currency: "USD".into(),
            fields,
        }],
        sec_annuals: Vec::new(),
        filings: Vec::new(),
        filing_history_complete: None,
    };
    let companyfacts = br#"{"cik":2,"facts":{"us-gaap":{"RevenueFromContractWithCustomerExcludingAssessedTax":{"units":{"USD":[{"end":"2025-12-31","val":150,"accn":"target-accession","fy":2025,"fp":"FY","form":"10-K","filed":"2026-02-15","start":"2025-01-01"},{"end":"2025-12-31","val":999,"accn":"other-accession","fy":2025,"fp":"FY","form":"10-K","filed":"2026-03-01","start":"2025-01-01"}]}}}}}"#;
    let matched = reconcile_companyfacts_for_accession(
        &issuer,
        companyfacts,
        "2026-12-02",
        rust_decimal::Decimal::new(1, 2),
        "target-accession",
    )?;
    let mismatched = reconcile_companyfacts_for_accession(
        &issuer,
        companyfacts,
        "2026-12-02",
        rust_decimal::Decimal::new(1, 2),
        "missing-accession",
    )?;
    let matched_revenue = matched
        .findings
        .iter()
        .find(|finding| finding.field == "revenue")
        .ok_or("revenue finding missing")?;
    let other_revenue = mismatched
        .findings
        .iter()
        .find(|finding| finding.field == "revenue")
        .ok_or("revenue finding missing")?;
    assert!(matches!(
        matched_revenue.status,
        ReconciliationStatus::Checked { filing, .. }
            if filing == rust_decimal::Decimal::from(150)
    ));
    assert!(matches!(
        other_revenue.status,
        ReconciliationStatus::Missing { .. }
    ));
    Ok(())
}
