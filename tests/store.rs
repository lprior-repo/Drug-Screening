use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Barrier};

use rust_decimal::Decimal;
use screener::error::{Error, Result};
use screener::model::{
    AnnualRecord, AttemptState, Dataset, DatedObservation, FailedRefresh, FetchAttempt,
    FilingEvidence, Gap, Issuer, MAX_PAYLOAD_BYTES, MAX_SECURITIES, MacroSeries, Observation,
    Provenance, RawPayload, SCHEMA_VERSION, SecAnnualRecord, SecFactState, SecFactValue,
    SecSharePeriod, Security, ShareBasisMetadata, ShareCountBasis, Snapshot, SnapshotDraft,
    SnapshotMode, Split, Universe, sha256,
};
use screener::store::Store;

const CAPTURE: &str = "2026-12-02T12:00:00Z";
const DATE: &str = "2026-12-02";
const ISSUER: &str = "cik:0000000001";

fn raw(dataset: Dataset, subject: Option<&str>, bytes: &[u8]) -> Result<RawPayload> {
    let source = if dataset == Dataset::Policy {
        "local:policy.toml"
    } else {
        "synthetic:test"
    };
    RawPayload::new(
        source,
        dataset,
        subject.map(str::to_owned),
        CAPTURE,
        bytes.to_vec(),
    )
}

fn observed(payload: &RawPayload, amount: i64, date: &str, location: &str) -> Observation {
    Observation::Value {
        amount: Decimal::from(amount),
        provenance: Provenance {
            payload_hash: payload.reference.hash.clone(),
            source: payload.reference.source.clone(),
            location: location.into(),
            fiscal_period: Some(date.into()),
            unit: "USD".into(),
            retrieved_at: CAPTURE.into(),
            transformations: Vec::new(),
        },
    }
}

fn attempt(payload: &RawPayload) -> FetchAttempt {
    FetchAttempt {
        source: payload.reference.source.clone(),
        dataset: payload.reference.dataset.clone(),
        subject: payload.reference.subject.clone(),
        state: AttemptState::Success,
        payload_hash: Some(payload.reference.hash.clone()),
        detail: String::new(),
    }
}

fn annual(payload: &RawPayload, year: i32, date: &str, amount: i64) -> AnnualRecord {
    AnnualRecord {
        fiscal_year: year,
        period_end: date.into(),
        currency: "USD".into(),
        fields: BTreeMap::from([(
            "revenue".into(),
            observed(payload, amount, date, "/0/revenue"),
        )]),
    }
}

fn draft() -> Result<SnapshotDraft> {
    let policy = raw(Dataset::Policy, None, b"schema_version = 1\n")?;
    let universe = raw(
        Dataset::Constituents,
        None,
        br#"[{"symbol":"AAA"},{"symbol":"AAA.B"}]"#,
    )?;
    let income = raw(
        Dataset::Income,
        Some("AAA"),
        br#"[{"revenue":100},{"revenue":90}]"#,
    )?;
    let price_a = raw(Dataset::Prices, Some("AAA"), br#"[{"close":50}]"#)?;
    let price_b = raw(Dataset::Prices, Some("AAA.B"), br#"[{"close":60}]"#)?;
    let splits = raw(
        Dataset::Splits,
        Some("AAA"),
        br#"[{"numerator":2,"denominator":1}]"#,
    )?;
    let cpi = raw(
        Dataset::Cpi,
        Some("CPIAUCSL"),
        br#"{"observations":[{"value":"300"}]}"#,
    )?;
    let yields = raw(
        Dataset::IgYield,
        Some("BAMLC0A0CMEY"),
        br#"{"observations":[{"value":"5"}]}"#,
    )?;
    let securities = vec![
        Security {
            ticker: "AAA".into(),
            issuer_id: ISSUER.into(),
            exchange: Some("NYSE".into()),
            price: observed(&price_a, 50, DATE, "/0/close"),
            price_date: Some(DATE.into()),
            splits: vec![
                Split {
                    date: "2020-06-01".into(),
                    numerator: observed(&splits, 2, "2020-06-01", "/0/numerator"),
                    denominator: observed(&splits, 1, "2020-06-01", "/0/denominator"),
                },
                Split {
                    date: "2022-06-01".into(),
                    numerator: observed(&splits, 3, "2022-06-01", "/1/numerator"),
                    denominator: observed(&splits, 1, "2022-06-01", "/1/denominator"),
                },
            ],
            split_history_coverage: None,
            share_basis: Some("reported".into()),
            share_basis_override: None,
            price_history: None,
        },
        Security {
            ticker: "AAA.B".into(),
            issuer_id: ISSUER.into(),
            exchange: Some("NYSE".into()),
            price: observed(&price_b, 60, DATE, "/0/close"),
            price_date: Some(DATE.into()),
            splits: Vec::new(),
            split_history_coverage: None,
            share_basis: Some("reported".into()),
            share_basis_override: None,
            price_history: None,
        },
    ];
    let macro_series = vec![
        MacroSeries {
            series_id: "CPIAUCSL".into(),
            observations: vec![
                DatedObservation {
                    date: "2026-10-01".into(),
                    value: observed(&cpi, 300, "2026-10-01", "/observations/0/value"),
                },
                DatedObservation {
                    date: "2026-11-01".into(),
                    value: observed(&cpi, 301, "2026-11-01", "/observations/1/value"),
                },
            ],
        },
        MacroSeries {
            series_id: "BAMLC0A0CMEY".into(),
            observations: vec![DatedObservation {
                date: DATE.into(),
                value: observed(&yields, 5, DATE, "/observations/0/value"),
            }],
        },
    ];
    let policy_hash = policy.reference.hash.clone();
    let issuers = vec![Issuer {
        id: ISSUER.into(),
        cik: Some("0000000001".into()),
        cik_provenance: None,
        name: "Synthetic dual-class issuer".into(),
        sector: Some("Industrials".into()),
        industry: Some("Test fixtures".into()),
        annuals: vec![
            annual(&income, 2024, "2024-12-31", 90),
            annual(&income, 2025, "2025-12-31", 100),
        ],
        sec_annuals: Vec::new(),
        filings: Vec::new(),
        filing_history_complete: None,
    }];
    let payloads = vec![
        policy, universe, income, price_a, price_b, splits, cpi, yields,
    ];
    let snapshot = Snapshot {
        schema_version: SCHEMA_VERSION,
        producer_version: screener::ENGINE_VERSION.into(),
        as_of: DATE.into(),
        captured_at: CAPTURE.into(),
        mode: SnapshotMode::Fixture,
        policy_hash,
        financial_basis: None,
        derived_from_snapshot: None,
        universe: Universe {
            source: "synthetic:test".into(),
            membership_complete: false,
            cross_check: "synthetic fixture only".into(),
            etf_only: vec!["XAA".into(), "XBB".into()],
            feed_only: vec!["YAA".into(), "YBB".into()],
            sponsor_position_count: None,
            non_equity_positions: Vec::new(),
        },
        issuers,
        securities,
        macro_series,
        payloads: payloads
            .iter()
            .map(|value| value.reference.clone())
            .collect(),
        attempts: payloads.iter().map(attempt).collect(),
        gaps: vec![
            Gap {
                subject: Some(ISSUER.into()),
                dataset: Dataset::AnnualReport,
                code: "not_implemented".into(),
                detail: "Text extraction is a later slice".into(),
            },
            Gap {
                subject: Some(ISSUER.into()),
                dataset: Dataset::Proxy,
                code: "not_implemented".into(),
                detail: "Proxy parsing is a later slice".into(),
            },
        ],
    };
    Ok(SnapshotDraft { snapshot, payloads })
}

#[test]
fn staged_failure_archives_payload_refs_without_reassembling_payloads() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut store = Store::open(directory.path())?;
    let draft = draft()?;
    let mut stage = store.begin_stage()?;
    for payload in &draft.payloads {
        stage.put_payload(payload)?;
    }
    let failure = FailedRefresh {
        as_of: draft.snapshot.as_of,
        captured_at: draft.snapshot.captured_at,
        policy_hash: draft.snapshot.policy_hash,
        reason: "synthetic staged acquisition blocked".into(),
        payloads: Vec::new(),
        attempts: draft.snapshot.attempts,
        gaps: draft.snapshot.gaps,
    };
    let failure_id = store.record_staged_failure(failure, &stage)?;
    assert_eq!(failure_id.len(), 64);
    assert_eq!(stage.payload_refs()?.len(), 8);
    for reference in stage.payload_refs()? {
        assert!(store.payload_bytes(&reference.hash).is_ok());
    }
    Ok(())
}

#[test]
fn staged_snapshot_publishes_with_the_original_canonical_identity() -> Result<()> {
    let expected_directory = tempfile::tempdir()?;
    let mut expected_store = Store::open(expected_directory.path())?;
    let expected_id = expected_store.publish(draft()?)?;
    let directory = tempfile::tempdir()?;
    let mut store = Store::open(directory.path())?;
    let draft = draft()?;
    let snapshot = draft.snapshot.clone();
    let mut stage = store.begin_stage()?;
    for payload in &draft.payloads {
        stage.put_payload(payload)?;
    }
    let actual_id = store.publish_staged(snapshot, &stage)?;
    assert_eq!(actual_id, expected_id);
    assert_eq!(store.load(&actual_id)?.as_of, DATE);
    Ok(())
}

#[test]
fn quarterly_supplement_preserves_frozen_inputs_and_checks_exact_accession() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut store = Store::open(dir.path())?;
    let mut parent = draft()?;
    parent
        .snapshot
        .issuers
        .first_mut()
        .ok_or_else(|| Error::Integrity("missing test issuer".into()))?
        .filings
        .push(FilingEvidence {
            form: "10-Q".into(),
            accession: "0000000001-26-000001".into(),
            filing_date: "2026-11-01".into(),
            report_date: Some("2026-09-30".into()),
            primary_document: "quarter.htm".into(),
            items: None,
            amended_annual: false,
            non_reliance: false,
        });
    let id = store.publish(parent)?;
    let original = store.verify(&id)?;
    let number = |source| {
        RawPayload::new(
            source,
            Dataset::QuarterlyReport,
            Some(ISSUER.into()),
            CAPTURE,
            b"<html>test body</html>".to_vec(),
        )
    };
    let mut stage = store.begin_stage()?;
    let wrong = number("sec/Archives/edgar/data/1/000000000126000099/quarter.htm")?;
    let mut invalid = original.clone();
    invalid.payloads.push(stage.put_payload(&wrong)?);
    invalid.attempts.push(attempt(&wrong));
    assert!(
        store
            .publish_sec_filing_supplement(&id, invalid, &stage)
            .is_err()
    );
    assert!(store.payload_bytes(&wrong.reference.hash).is_err());

    let right = number("sec/Archives/edgar/data/1/000000000126000001/quarter.htm")?;
    let mut candidate = original.clone();
    candidate.payloads.push(stage.put_payload(&right)?);
    candidate.attempts.push(attempt(&right));
    let mut wrong_roster = candidate.clone();
    wrong_roster.universe.membership_complete = true;
    assert!(
        store
            .publish_sec_filing_supplement(&id, wrong_roster, &stage)
            .is_err()
    );
    let result = store.publish_sec_filing_supplement(&id, candidate, &stage)?;
    let published = store.verify(&result)?;
    assert_eq!(
        published.derived_from_snapshot.as_deref(),
        Some(id.as_str())
    );
    assert_eq!(published.securities, original.securities);
    assert_eq!(published.macro_series, original.macro_series);
    assert_eq!(published.policy_hash, original.policy_hash);
    assert_eq!(store.payload_bytes(&right.reference.hash)?, right.bytes);
    assert_eq!(store.verify(&id)?, original);
    Ok(())
}

#[test]
fn same_accession_share_comparison_is_preserved_and_validated_in_manifest() -> Result<()> {
    let mut candidate = draft()?;
    let facts = raw(
        Dataset::SecCompanyFacts,
        Some(ISSUER),
        br#"{"cik":1,"facts":{"us-gaap":{}}}"#,
    )?;
    candidate.snapshot.financial_basis = Some(screener::model::FinancialBasis::SecCompanyFacts);
    candidate.snapshot.payloads.push(facts.reference.clone());
    candidate.snapshot.attempts.push(attempt(&facts));
    candidate.payloads.push(facts.clone());

    let prior_accession = "0000000001-25-000001";
    let current_accession = "0000000001-26-000001";
    let share_fact = |amount: i64, start: &str, index: usize| SecFactValue {
        state: SecFactState::Value,
        amount: Some(Decimal::from(amount)),
        unit: "shares".into(),
        concepts: vec!["WeightedAverageNumberOfDilutedSharesOutstanding".into()],
        locations: vec![format!(
            "/facts/us-gaap/WeightedAverageNumberOfDilutedSharesOutstanding/units/shares/{index}"
        )],
        start_date: Some(start.into()),
        reason: None,
        transformations: Vec::new(),
    };
    let issuer = candidate
        .snapshot
        .issuers
        .first_mut()
        .ok_or_else(|| Error::Integrity("test issuer missing".into()))?;
    issuer.filings = vec![
        FilingEvidence {
            form: "10-K".into(),
            accession: prior_accession.into(),
            filing_date: "2025-02-15".into(),
            report_date: Some("2024-12-31".into()),
            primary_document: "prior.htm".into(),
            items: None,
            amended_annual: false,
            non_reliance: false,
        },
        FilingEvidence {
            form: "10-K".into(),
            accession: current_accession.into(),
            filing_date: "2026-02-15".into(),
            report_date: Some("2025-12-31".into()),
            primary_document: "current.htm".into(),
            items: None,
            amended_annual: false,
            non_reliance: false,
        },
    ];
    let prior_fact = share_fact(1_000, "2024-01-01", 0);
    let current_fact = share_fact(600, "2025-01-01", 2);
    issuer.sec_annuals = vec![
        SecAnnualRecord {
            fiscal_year: Some(2024),
            period_end: "2024-12-31".into(),
            currency: "USD".into(),
            accession: prior_accession.into(),
            form: "10-K".into(),
            filing_date: "2025-02-15".into(),
            report_date: "2024-12-31".into(),
            payload_hash: facts.reference.hash.clone(),
            source: facts.reference.source.clone(),
            retrieved_at: CAPTURE.into(),
            fields: BTreeMap::from([("weightedAverageShsOutDil".into(), prior_fact)]),
            same_accession_share_periods: Vec::new(),
            current_balance: None,
        },
        SecAnnualRecord {
            fiscal_year: Some(2025),
            period_end: "2025-12-31".into(),
            currency: "USD".into(),
            accession: current_accession.into(),
            form: "10-K".into(),
            filing_date: "2026-02-15".into(),
            report_date: "2025-12-31".into(),
            payload_hash: facts.reference.hash.clone(),
            source: facts.reference.source.clone(),
            retrieved_at: CAPTURE.into(),
            fields: BTreeMap::from([("weightedAverageShsOutDil".into(), current_fact.clone())]),
            same_accession_share_periods: vec![
                SecSharePeriod {
                    fiscal_year: 2024,
                    period_end: "2024-12-31".into(),
                    fact: share_fact(500, "2024-01-01", 1),
                },
                SecSharePeriod {
                    fiscal_year: 2025,
                    period_end: "2025-12-31".into(),
                    fact: current_fact,
                },
            ],
            current_balance: None,
        },
    ];

    let directory = tempfile::tempdir()?;
    let mut store = Store::open(directory.path())?;
    let id = store.publish(candidate)?;
    let saved = store.load(&id)?;
    let issuer = saved
        .issuers
        .first()
        .ok_or_else(|| Error::Integrity("saved issuer missing".into()))?;
    let latest = issuer
        .sec_annuals
        .last()
        .ok_or_else(|| Error::Integrity("saved SEC record missing".into()))?;
    assert_eq!(latest.same_accession_share_periods.len(), 2);
    assert_eq!(
        latest.same_accession_share_periods[0].fact.amount,
        Some(Decimal::from(500))
    );
    assert_eq!(
        latest.same_accession_share_periods[1].fact.amount,
        Some(Decimal::from(600))
    );

    let mut invalid = saved;
    let latest = invalid
        .issuers
        .first_mut()
        .and_then(|issuer| issuer.sec_annuals.last_mut())
        .ok_or_else(|| Error::Integrity("mutable SEC record missing".into()))?;
    latest
        .same_accession_share_periods
        .first_mut()
        .ok_or_else(|| Error::Integrity("prior cohort point missing".into()))?
        .period_end = "2024-12-30".into();
    assert!(store.publish_derived_from(&id, invalid).is_err());
    Ok(())
}

#[test]
fn sec_derived_snapshot_reuses_raw_objects_and_indexes_exact_queryable_rows() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut store = Store::open(directory.path())?;
    let mut parent = draft()?;
    let split_hash = parent
        .payloads
        .iter()
        .find(|payload| payload.reference.dataset == Dataset::Splits)
        .map(|payload| payload.reference.hash.clone())
        .ok_or_else(|| Error::Invalid("split payload missing".into()))?;
    let price_hash = parent
        .payloads
        .iter()
        .find(|payload| {
            payload.reference.dataset == Dataset::Prices
                && payload.reference.subject.as_deref() == Some("AAA")
        })
        .map(|payload| payload.reference.hash.clone())
        .ok_or_else(|| Error::Invalid("price payload missing".into()))?;
    let companyfacts = raw(
        Dataset::SecCompanyFacts,
        Some(ISSUER),
        br#"{"cik":1,"facts":{"us-gaap":{}}}"#,
    )?;
    parent
        .snapshot
        .payloads
        .push(companyfacts.reference.clone());
    parent.snapshot.attempts.push(attempt(&companyfacts));
    parent.payloads.push(companyfacts.clone());
    let parent_id = store.publish(parent.clone())?;

    let mut derived = store.verify(&parent_id)?;
    derived.financial_basis = Some(screener::model::FinancialBasis::SecCompanyFacts);
    derived.captured_at = "2026-12-03T12:00:00Z".into();
    if let Some(security) = derived
        .securities
        .iter_mut()
        .find(|security| security.ticker == "AAA")
    {
        if let Observation::Value { provenance, .. } = &mut security.price {
            provenance.unit = "USD_per_share".into();
        }
    }
    let issuer = derived
        .issuers
        .iter_mut()
        .find(|issuer| issuer.id == ISSUER)
        .ok_or_else(|| Error::Invalid("test issuer missing".into()))?;
    issuer.filings.push(FilingEvidence {
        form: "10-K".into(),
        accession: "0000000001-26-000001".into(),
        filing_date: "2026-02-15".into(),
        report_date: Some("2025-12-31".into()),
        primary_document: "example-2025.htm".into(),
        items: None,
        amended_annual: false,
        non_reliance: false,
    });
    issuer.sec_annuals = vec![SecAnnualRecord {
        fiscal_year: Some(2025),
        period_end: "2025-12-31".into(),
        currency: "USD".into(),
        accession: "0000000001-26-000001".into(),
        form: "10-K".into(),
        filing_date: "2026-02-15".into(),
        report_date: "2025-12-31".into(),
        payload_hash: companyfacts.reference.hash.clone(),
        source: companyfacts.reference.source.clone(),
        retrieved_at: CAPTURE.into(),
        same_accession_share_periods: Vec::new(),
        current_balance: None,
        fields: BTreeMap::from([
            (
                "revenue".into(),
                SecFactValue {
                    state: SecFactState::Value,
                    amount: Some(Decimal::new(12345, 2)),
                    unit: "USD".into(),
                    concepts: vec!["RevenueFromContractWithCustomerExcludingAssessedTax".into()],
                    locations: vec!["/facts/us-gaap/Revenue/units/USD/0".into()],
                    start_date: Some("2025-01-01".into()),
                    reason: None,
                    transformations: Vec::new(),
                },
            ),
            (
                "net_income".into(),
                SecFactValue {
                    state: SecFactState::Conflict,
                    amount: None,
                    unit: "USD".into(),
                    concepts: vec!["NetIncomeLoss".into(), "ProfitLoss".into()],
                    locations: vec!["/facts/us-gaap/NetIncomeLoss/units/USD/0".into()],
                    start_date: Some("2025-01-01".into()),
                    reason: Some("same-period SEC concepts conflict".into()),
                    transformations: Vec::new(),
                },
            ),
            (
                "cash".into(),
                SecFactValue {
                    state: SecFactState::Missing,
                    amount: None,
                    unit: "USD".into(),
                    concepts: vec!["CashAndCashEquivalentsAtCarryingValue".into()],
                    locations: Vec::new(),
                    start_date: None,
                    reason: Some("no eligible instant row for this filing period".into()),
                    transformations: Vec::new(),
                },
            ),
        ]),
    }];
    derived.gaps.push(Gap {
        subject: Some(ISSUER.into()),
        dataset: Dataset::Prices,
        code: "price_not_captured".into(),
        detail: "test fixture has no close quote".into(),
    });
    let mut no_history = derived.clone();
    let derived_id = store.publish_derived_from(&parent_id, derived.clone())?;
    assert_ne!(derived_id, parent_id);
    assert_eq!(store.sec_financial_fact_count(&derived_id)?, 6);
    let read_only = Store::open_read_only(directory.path())?;
    let loaded = read_only.verify(&derived_id)?;
    assert_eq!(
        loaded.derived_from_snapshot.as_deref(),
        Some(parent_id.as_str())
    );
    assert_eq!(loaded.payloads, store.verify(&parent_id)?.payloads);
    let database = rusqlite::Connection::open(directory.path().join("index.sqlite3"))?;
    let row: (String, String, String, String, String, String) = database.query_row(
        "SELECT amount, unit, accession, payload_hash, concepts_json, locations_json FROM sec_financial_facts WHERE snapshot_id = ?1 AND ticker = 'AAA' AND field = 'revenue'",
        [&derived_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
    )?;
    assert_eq!(row.0, "123.45");
    assert_eq!(row.1, "USD");
    assert_eq!(row.2, "0000000001-26-000001");
    assert_eq!(row.3, companyfacts.reference.hash);
    assert!(
        row.4
            .contains("RevenueFromContractWithCustomerExcludingAssessedTax")
    );
    assert!(row.5.contains("/facts/us-gaap/Revenue/units/USD/0"));
    let missing: i64 = database.query_row(
        "SELECT count(*) FROM sec_financial_facts WHERE snapshot_id = ?1 AND state = 'missing' AND reason IS NOT NULL",
        [&derived_id],
        |row| row.get(0),
    )?;
    let conflicts: i64 = database.query_row(
        "SELECT count(*) FROM sec_financial_facts WHERE snapshot_id = ?1 AND state = 'conflict' AND amount IS NULL AND reason IS NOT NULL",
        [&derived_id],
        |row| row.get(0),
    )?;
    assert_eq!((missing, conflicts), (2, 2));
    assert_eq!(store.security_observation_count(&derived_id)?, 2);
    assert_eq!(store.security_split_count(&derived_id)?, 2);
    assert!(store.snapshot_gap_count(&derived_id)? > 0);
    let security_row: (String, String, i64, i64, String, String) = database.query_row(
        "SELECT price_state,split_coverage_state,split_event_count,sec_annual_record_count,issuer_status,issuer_reason FROM security_observations WHERE snapshot_id=?1 AND ticker='AAA'",
        [&derived_id],
        |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?)),
    )?;
    assert_eq!(security_row.1, "unknown");
    assert_eq!(security_row.2, 2);
    assert_eq!(security_row.3, 1);
    assert_eq!(security_row.4, "partial");
    assert!(security_row.5.contains("mapped"));
    let price_row: (Option<String>, Option<String>, Option<String>) = database.query_row(
        "SELECT price_amount,price_unit,price_provenance_json FROM security_observations WHERE snapshot_id=?1 AND ticker='AAA'",
        [&derived_id],
        |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
    )?;
    assert_eq!(price_row.0.as_deref(), Some("50"));
    assert_eq!(price_row.1.as_deref(), Some("USD_per_share"));
    assert!(
        price_row
            .2
            .as_deref()
            .is_some_and(|json| json.contains(&price_hash))
    );
    let split_reason: String = database.query_row(
        "SELECT split_coverage_limitation FROM security_observations WHERE snapshot_id=?1 AND ticker='AAA'",
        [&derived_id],
        |row| row.get(0),
    )?;
    assert!(split_reason.contains("does not establish complete history"));
    let price_gap: i64 = database.query_row(
        "SELECT count(*) FROM snapshot_gaps WHERE snapshot_id=?1 AND subject='cik:0000000001' AND dataset='prices'",
        [&derived_id],
        |row| row.get(0),
    )?;
    assert!(price_gap > 0);
    let split_row: (String, String, String, String) = database.query_row(
        "SELECT numerator_amount,denominator_amount,numerator_observation_json,denominator_observation_json FROM security_splits WHERE snapshot_id=?1 AND ticker='AAA' AND split_date='2020-06-01'",
        [&derived_id],
        |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?)),
    )?;
    assert_eq!((split_row.0.as_str(), split_row.1.as_str()), ("2", "1"));
    assert!(split_row.2.contains(&split_hash));

    let repeated_id = store.publish_derived_from(&parent_id, derived)?;
    assert_eq!(derived_id, repeated_id);
    assert_eq!(store.sec_financial_fact_count(&derived_id)?, 6);
    database.execute(
        "UPDATE sec_financial_facts SET amount = '999' WHERE snapshot_id = ?1 AND ticker = 'AAA' AND field = 'revenue'",
        [&derived_id],
    )?;
    assert!(matches!(
        store.verify(&derived_id),
        Err(Error::Integrity(_))
    ));
    database.execute(
        "UPDATE sec_financial_facts SET amount='123.45' WHERE snapshot_id=?1 AND ticker='AAA' AND field='revenue'",
        [&derived_id],
    )?;
    database.execute(
        "UPDATE security_observations SET issuer_reason='tampered' WHERE snapshot_id=?1 AND ticker='AAA'",
        [&derived_id],
    )?;
    assert!(matches!(
        store.verify(&derived_id),
        Err(Error::Integrity(_))
    ));
    database.execute(
        "UPDATE security_observations SET issuer_reason=?1 WHERE snapshot_id=?2 AND ticker='AAA'",
        rusqlite::params![security_row.5, derived_id],
    )?;
    database.execute(
        "UPDATE security_splits SET numerator_amount='999' WHERE snapshot_id=?1 AND ticker='AAA' AND split_date='2020-06-01'",
        [&derived_id],
    )?;
    assert!(matches!(
        store.verify(&derived_id),
        Err(Error::Integrity(_))
    ));
    let no_history_issuer = no_history
        .issuers
        .iter_mut()
        .find(|issuer| issuer.id == ISSUER)
        .ok_or_else(|| Error::Invalid("test issuer missing".into()))?;
    no_history_issuer.sec_annuals.clear();
    no_history.captured_at = "2026-12-04T12:00:00Z".into();
    let no_history_security = no_history
        .securities
        .iter_mut()
        .find(|security| security.ticker == "AAA.B")
        .ok_or_else(|| Error::Invalid("test security missing".into()))?;
    no_history_security.price = Observation::Missing {
        reason: "price not captured".into(),
    };
    no_history_security.price_date = None;
    let no_history_id = store.publish_derived_from(&parent_id, no_history)?;
    let status: (String, String, String, String, i64) = database.query_row(
        "SELECT issuer_status,issuer_reason,price_state,split_coverage_state,split_event_count FROM security_observations WHERE snapshot_id=?1 AND ticker='AAA.B'",
        [&no_history_id],
        |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?)),
    )?;
    assert_eq!(status.0, "no_sec_annual_periods");
    assert!(status.1.contains("no SEC annual records"));
    assert_eq!(status.3, "unknown");
    assert_eq!(status.4, 0);
    assert_eq!(status.2, "missing");
    Ok(())
}

#[test]
fn staged_corruption_is_rejected_before_publication_and_stages_are_owned() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut store = Store::open(directory.path())?;
    let draft = draft()?;
    let snapshot = draft.snapshot.clone();
    let payload = draft
        .payloads
        .first()
        .ok_or_else(|| Error::Invalid("missing raw".into()))?;
    let original = payload.bytes.clone();
    let reference = payload.reference.clone();
    let mut stage = store.begin_stage()?;
    let other_stage = store.begin_stage()?;
    for payload in &draft.payloads {
        stage.put_payload(payload)?;
    }
    let stage_dir = fs::read_dir(directory.path().join("staging"))?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()?
        .into_iter()
        .find(|path| path.join("objects").join(&reference.hash).exists())
        .ok_or_else(|| Error::Invalid("stage object missing".into()))?;
    let staged_object = stage_dir.join("objects").join(&reference.hash);
    let mut damaged = original.clone();
    if let Some(first) = damaged.first_mut() {
        *first ^= 1;
    }
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&staged_object, fs::Permissions::from_mode(0o600))?;
    fs::write(&staged_object, &damaged)?;
    assert!(store.publish_staged(snapshot.clone(), &stage).is_err());
    assert!(store.list(10)?.is_empty());
    fs::write(&staged_object, &original)?;
    assert!(store.publish_staged(snapshot, &stage).is_ok());
    drop(stage);
    assert!(!stage_dir.exists());
    drop(other_stage);
    assert!(
        fs::read_dir(directory.path().join("staging"))?
            .next()
            .is_none()
    );
    Ok(())
}

#[test]
fn previous_snapshot_json_keeps_its_content_hash_when_filings_are_absent() -> Result<()> {
    let bytes = fs::read("evidence/replay-a.json")?;
    let snapshot: Snapshot = serde_json::from_slice(&bytes)?;
    let canonical = screener::model::canonical_bytes(&snapshot)?;
    assert_eq!(canonical, bytes);
    assert_eq!(
        sha256(&canonical),
        "51d8974a3de46e663c4c0df6eb2ea4c7865d9c22beecf4cdcf9d86f19ee704bb"
    );
    assert!(
        snapshot
            .issuers
            .iter()
            .all(|issuer| issuer.filings.is_empty())
    );
    Ok(())
}

#[test]
fn owner_share_basis_override_requires_dated_content_addressed_evidence() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut store = Store::open(directory.path())?;
    let mut draft = draft()?;
    let basis = raw(
        Dataset::ShareBasisMetadata,
        Some("AAA"),
        b"owner supplied basis",
    )?;
    let reference = basis.reference.clone();
    let fetch = attempt(&basis);
    draft.snapshot.payloads.push(reference);
    draft.snapshot.attempts.push(fetch);
    draft.payloads.push(basis);
    let security = draft
        .snapshot
        .securities
        .iter_mut()
        .find(|security| security.ticker == "AAA")
        .ok_or_else(|| Error::Invalid("test fixture missing AAA".into()))?;
    security.share_basis_override = Some(ShareBasisMetadata {
        reason: "owner verified split-adjusted per-share basis".into(),
        price_basis_date: DATE.into(),
        share_count_basis: ShareCountBasis::Date("2025-12-31".into()),
        class_claim_multiplier: Decimal::ONE,
        economic_equivalence_group: Some("synthetic-common".into()),
        source_hash: sha256(b"owner supplied basis"),
    });
    let snapshot_id = store.publish(draft)?;
    assert!(
        store
            .verify(&snapshot_id)?
            .securities
            .iter()
            .any(|security| {
                security.ticker == "AAA" && security.share_basis_override.is_some()
            })
    );
    Ok(())
}

fn reverse_collections(draft: &mut SnapshotDraft) {
    draft.snapshot.issuers.reverse();
    draft.snapshot.securities.reverse();
    draft.snapshot.macro_series.reverse();
    draft.snapshot.payloads.reverse();
    draft.snapshot.attempts.reverse();
    draft.snapshot.gaps.reverse();
    draft.snapshot.universe.etf_only.reverse();
    draft.snapshot.universe.feed_only.reverse();
    draft.payloads.reverse();
    for issuer in &mut draft.snapshot.issuers {
        issuer.annuals.reverse();
    }
    for security in &mut draft.snapshot.securities {
        security.splits.reverse();
    }
    for series in &mut draft.snapshot.macro_series {
        series.observations.reverse();
    }
}

fn first_security(draft: &mut SnapshotDraft) -> Result<&mut Security> {
    draft
        .snapshot
        .securities
        .first_mut()
        .ok_or_else(|| Error::Invalid("test has no security".into()))
}

fn price_provenance(draft: &mut SnapshotDraft) -> Result<&mut Provenance> {
    match &mut first_security(draft)?.price {
        Observation::Value { provenance, .. } => Ok(provenance),
        _ => Err(Error::Invalid("test price has no provenance".into())),
    }
}

fn entry_count(path: &Path) -> Result<usize> {
    Ok(fs::read_dir(path)?
        .collect::<std::io::Result<Vec<_>>>()?
        .len())
}

fn tamper(path: &Path, bytes: &[u8]) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    fs::write(path, bytes)?;
    Ok(())
}

#[test]
fn round_trip_is_hashed_immutable_and_idempotent() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let original = draft()?;
    let mut store = Store::open(temp.path())?;
    let id = store.publish(original.clone())?;
    let loaded = store.load(&id)?;
    assert_eq!(loaded.securities.len(), 2);
    assert_eq!(loaded.issuers.len(), 1);
    assert_eq!(
        loaded
            .securities
            .first()
            .and_then(|security| security.price.amount()),
        Some(Decimal::from(50))
    );
    assert_eq!(
        loaded
            .securities
            .get(1)
            .and_then(|security| security.price.amount()),
        Some(Decimal::from(60))
    );
    assert_eq!(
        id,
        sha256(&fs::read(temp.path().join("manifests").join(&id))?)
    );
    for payload in &original.payloads {
        assert_eq!(
            fs::read(temp.path().join("payloads").join(&payload.reference.hash))?,
            payload.bytes
        );
    }
    assert_eq!(store.publish(original)?, id);
    assert_eq!(store.list(10)?, vec![id.clone()]);
    let read_only = Store::open_read_only(temp.path())?;
    assert_eq!(read_only.verify(&id)?, loaded);
    Ok(())
}

#[test]
fn every_unordered_collection_has_the_same_identity_after_reordering() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut original = draft()?;
    original.snapshot.issuers.push(Issuer {
        id: "cik:0000000002".into(),
        cik: Some("0000000002".into()),
        cik_provenance: None,
        name: "Second synthetic issuer".into(),
        sector: None,
        industry: None,
        annuals: Vec::new(),
        sec_annuals: Vec::new(),
        filings: Vec::new(),
        filing_history_complete: None,
    });
    original.snapshot.securities.push(Security {
        ticker: "ZZZ".into(),
        issuer_id: "cik:0000000002".into(),
        exchange: None,
        price: Observation::Missing {
            reason: "unavailable fixture price".into(),
        },
        price_date: None,
        splits: Vec::new(),
        split_history_coverage: None,
        share_basis: None,
        share_basis_override: None,
        price_history: None,
    });
    let mut reversed = original.clone();
    reverse_collections(&mut reversed);
    let mut store = Store::open(temp.path())?;
    assert_eq!(store.publish(original)?, store.publish(reversed)?);
    assert_eq!(store.list(10)?.len(), 1);
    Ok(())
}

#[test]
fn transformation_order_is_preserved_in_the_identity() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut original = draft()?;
    price_provenance(&mut original)?.transformations =
        vec!["convert_currency".into(), "round_display".into()];
    let mut changed = original.clone();
    price_provenance(&mut changed)?.transformations.reverse();
    let mut store = Store::open(temp.path())?;
    assert_ne!(store.publish(original)?, store.publish(changed)?);
    Ok(())
}

#[test]
fn malformed_drafts_are_rejected_before_any_object_or_index_write() -> Result<()> {
    let mut invalid = Vec::new();
    let mut missing_issuer = draft()?;
    first_security(&mut missing_issuer)?.issuer_id = "cik:0000000099".into();
    invalid.push(missing_issuer);
    let mut bad_hash = draft()?;
    price_provenance(&mut bad_hash)?.payload_hash = "0".repeat(64);
    invalid.push(bad_hash);
    let mut bad_source = draft()?;
    price_provenance(&mut bad_source)?.source = "different-provider".into();
    invalid.push(bad_source);
    let mut bad_time = draft()?;
    price_provenance(&mut bad_time)?.retrieved_at = "2026-12-02T13:00:00Z".into();
    invalid.push(bad_time);
    let mut bad_period = draft()?;
    price_provenance(&mut bad_period)?.fiscal_period = Some("2026-12-01".into());
    invalid.push(bad_period);
    let mut bad_location = draft()?;
    price_provenance(&mut bad_location)?.location.clear();
    invalid.push(bad_location);
    let mut empty = draft()?;
    empty.snapshot.securities.clear();
    invalid.push(empty);
    let mut duplicate = draft()?;
    duplicate
        .snapshot
        .securities
        .push(first_security(&mut draft()?)?.clone());
    invalid.push(duplicate);
    let mut raw_mismatch = draft()?;
    raw_mismatch
        .payloads
        .first_mut()
        .ok_or_else(|| Error::Invalid("missing raw".into()))?
        .bytes = b"broken\n".to_vec();
    invalid.push(raw_mismatch);
    let mut raw_hash_mismatch = draft()?;
    let raw = raw_hash_mismatch
        .payloads
        .first_mut()
        .ok_or_else(|| Error::Invalid("missing raw".into()))?;
    if let Some(byte) = raw.bytes.first_mut() {
        *byte = b'x';
    }
    invalid.push(raw_hash_mismatch);
    let mut bad_payload_size = draft()?;
    bad_payload_size
        .snapshot
        .payloads
        .first_mut()
        .ok_or_else(|| Error::Invalid("missing ref".into()))?
        .bytes = MAX_PAYLOAD_BYTES.saturating_add(1);
    invalid.push(bad_payload_size);
    let mut missing_attempt = draft()?;
    missing_attempt.snapshot.attempts.clear();
    invalid.push(missing_attempt);
    let mut missing_policy = draft()?;
    missing_policy.snapshot.policy_hash = "0".repeat(64);
    invalid.push(missing_policy);
    let mut missing_reason = draft()?;
    first_security(&mut missing_reason)?.price = Observation::Missing {
        reason: String::new(),
    };
    invalid.push(missing_reason);
    let mut missing_producer = draft()?;
    missing_producer.snapshot.producer_version.clear();
    invalid.push(missing_producer);
    let mut too_many = draft()?;
    let security = first_security(&mut too_many)?.clone();
    too_many.snapshot.securities = vec![security; MAX_SECURITIES.saturating_add(1)];
    invalid.push(too_many);
    let temp = tempfile::tempdir()?;
    let mut store = Store::open(temp.path())?;
    for draft in invalid {
        assert!(store.publish(draft).is_err());
        assert!(store.list(10)?.is_empty());
        assert_eq!(entry_count(&temp.path().join("payloads"))?, 0);
        assert_eq!(entry_count(&temp.path().join("manifests"))?, 0);
    }
    Ok(())
}

#[test]
fn numeric_provenance_cannot_be_reassigned_to_another_share_class() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut candidate = draft()?;
    let other = candidate
        .snapshot
        .securities
        .get(1)
        .cloned()
        .ok_or_else(|| Error::Invalid("missing other class".into()))?;
    first_security(&mut candidate)?.price = other.price;
    let mut store = Store::open(temp.path())?;
    assert!(matches!(store.publish(candidate), Err(Error::Integrity(_))));
    assert!(store.list(10)?.is_empty());
    Ok(())
}

#[test]
fn payload_corruption_is_detected_and_never_overwritten_by_republication() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let original = draft()?;
    let hash = original
        .payloads
        .first()
        .ok_or_else(|| Error::Invalid("missing raw".into()))?
        .reference
        .hash
        .clone();
    let mut store = Store::open(temp.path())?;
    let id = store.publish(original.clone())?;
    let path = temp.path().join("payloads").join(hash);
    tamper(&path, b"tampered payload")?;
    assert!(store.verify(&id).is_err());
    assert!(store.load(&id).is_err());
    assert!(store.publish(original).is_err());
    assert_eq!(fs::read(path)?, b"tampered payload");
    Ok(())
}

#[test]
fn manifest_corruption_and_index_disagreement_are_detected() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut store = Store::open(temp.path())?;
    let id = store.publish(draft()?)?;
    let path = temp.path().join("manifests").join(&id);
    let original = fs::read(&path)?;
    tamper(&path, b"{}")?;
    assert!(matches!(store.verify(&id), Err(Error::Integrity(_))));
    tamper(&path, &original)?;
    let connection = rusqlite::Connection::open(temp.path().join("index.sqlite3"))?;
    connection.execute(
        "UPDATE snapshots SET as_of = '1999-01-01' WHERE id = ?1",
        [&id],
    )?;
    assert!(matches!(store.verify(&id), Err(Error::Integrity(_))));
    Ok(())
}

#[test]
fn a_hash_matching_manifest_still_must_have_canonical_bytes() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut store = Store::open(temp.path())?;
    let id = store.publish(draft()?)?;
    let snapshot = store.load(&id)?;
    let noncanonical = serde_json::to_vec_pretty(&snapshot)?;
    let forged_id = sha256(&noncanonical);
    assert_ne!(forged_id, id);
    fs::write(
        temp.path().join("manifests").join(&forged_id),
        &noncanonical,
    )?;
    let connection = rusqlite::Connection::open(temp.path().join("index.sqlite3"))?;
    let size =
        i64::try_from(noncanonical.len()).map_err(|_| Error::Limit("test manifest".into()))?;
    connection.execute(
        "INSERT INTO snapshots(id,as_of,captured_at,mode,policy_hash,manifest_bytes) VALUES(?1,?2,?3,'fixture',?4,?5)",
        rusqlite::params![forged_id, snapshot.as_of, snapshot.captured_at, snapshot.policy_hash, size],
    )?;
    assert!(matches!(store.verify(&forged_id), Err(Error::Integrity(_))));
    Ok(())
}

#[test]
fn preexisting_wrong_bytes_block_publication_without_replacement() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let original = draft()?;
    let hash = original
        .payloads
        .first()
        .ok_or_else(|| Error::Invalid("missing raw".into()))?
        .reference
        .hash
        .clone();
    let mut store = Store::open(temp.path())?;
    let path = temp.path().join("payloads").join(hash);
    fs::write(&path, b"wrong content")?;
    assert!(store.publish(original).is_err());
    assert!(store.list(10)?.is_empty());
    assert_eq!(fs::read(path)?, b"wrong content");
    Ok(())
}

#[test]
fn hash_parameters_cannot_escape_the_store() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let store = Store::open(temp.path())?;
    for id in ["../outside", "/tmp/outside", "A", "", "..\\outside"] {
        assert!(matches!(store.load(id), Err(Error::Invalid(_))));
        assert!(matches!(store.verify(id), Err(Error::Invalid(_))));
    }
    assert!(store.load(&"g".repeat(64)).is_err());
    assert!(store.load(&"A".repeat(64)).is_err());
    assert!(store.list(10_001).is_err());
    Ok(())
}

#[test]
fn v2_projection_migration_commits_atomically_and_rolls_back_on_error() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut store = Store::open(temp.path())?;
    let id = store.publish(draft()?)?;
    drop(store);

    let db_path = temp.path().join("index.sqlite3");
    let conn = rusqlite::Connection::open(&db_path)?;
    conn.pragma_update(None, "user_version", 2_u32)?;
    conn.execute("DELETE FROM store_migrations WHERE version = 3", [])?;
    conn.execute("DELETE FROM security_splits", [])?;
    conn.execute("DELETE FROM security_observations", [])?;
    drop(conn);

    // Corrupt manifest so migration fails; user_version must remain 2 and store_migrations empty.
    let manifest_path = temp.path().join("manifests").join(&id);
    let original_manifest = fs::read(&manifest_path)?;
    let mut perms = fs::metadata(&manifest_path)?.permissions();
    perms.set_readonly(false);
    fs::set_permissions(&manifest_path, perms)?;
    fs::write(&manifest_path, b"corrupted")?;
    assert!(Store::open(temp.path()).is_err());
    let conn = rusqlite::Connection::open(&db_path)?;
    let ver: u32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let mig: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM store_migrations WHERE version=3)",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(ver, 2);
    assert!(!mig);
    drop(conn);

    // Restore manifest and verify atomic backfill succeeds and advances user_version to 3.
    fs::write(&manifest_path, &original_manifest)?;
    let mut ro = fs::metadata(&manifest_path)?.permissions();
    ro.set_readonly(true);
    fs::set_permissions(&manifest_path, ro)?;
    let reopened = Store::open(temp.path())?;
    let conn = rusqlite::Connection::open(&db_path)?;
    let ver: u32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let mig: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM store_migrations WHERE version=3)",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(ver, 3);
    assert!(mig);
    assert!(reopened.verify(&id).is_ok());
    Ok(())
}

type FileState = Vec<(String, u64, std::time::SystemTime, String)>;

fn file_state(root: &Path) -> Result<FileState> {
    let mut state = Vec::new();
    for directory in [
        root.to_path_buf(),
        root.join("payloads"),
        root.join("manifests"),
        root.join("failures"),
    ] {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            if entry.file_type()?.is_file() {
                let metadata = entry.metadata()?;
                state.push((
                    entry.path().to_string_lossy().into_owned(),
                    metadata.len(),
                    metadata.modified()?,
                    sha256(&fs::read(entry.path())?),
                ));
            }
        }
    }
    state.sort();
    Ok(state)
}

#[test]
fn read_only_commands_create_no_files_or_content_changes() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let absent = temp.path().join("absent");
    assert!(Store::open_read_only(&absent).is_err());
    assert!(!absent.exists());
    let mut writer = Store::open(temp.path())?;
    let id = writer.publish(draft()?)?;
    drop(writer);
    let before = file_state(temp.path())?;
    let mut reader = Store::open_read_only(temp.path())?;
    assert_eq!(reader.list(10)?, vec![id.clone()]);
    reader.load(&id)?;
    reader.verify(&id)?;
    assert!(reader.publish(draft()?).is_err());
    assert!(reader.record_failure(failed_refresh()?).is_err());
    drop(reader);
    assert_eq!(file_state(temp.path())?, before);
    Ok(())
}

#[test]
fn read_only_refuses_wal_before_sqlite_can_create_shared_memory() -> Result<()> {
    let temp = tempfile::tempdir()?;
    drop(Store::open(temp.path())?);
    let connection = rusqlite::Connection::open(temp.path().join("index.sqlite3"))?;
    connection.pragma_update(None, "journal_mode", "WAL")?;
    connection
        .close()
        .map_err(|(_, error)| Error::Sqlite(error))?;
    let before = file_state(temp.path())?;
    assert!(matches!(
        Store::open_read_only(temp.path()),
        Err(Error::Integrity(_))
    ));
    assert_eq!(file_state(temp.path())?, before);
    assert!(!temp.path().join("index.sqlite3-shm").exists());
    Ok(())
}

#[test]
fn an_unindexed_manifest_is_not_a_published_snapshot() -> Result<()> {
    let first = tempfile::tempdir()?;
    let second = tempfile::tempdir()?;
    let mut publisher = Store::open(first.path())?;
    let id = publisher.publish(draft()?)?;
    let reader = Store::open(second.path())?;
    fs::copy(
        first.path().join("manifests").join(&id),
        second.path().join("manifests").join(&id),
    )?;
    assert!(matches!(reader.load(&id), Err(Error::NotFound(_))));
    assert!(reader.list(10)?.is_empty());
    Ok(())
}

#[test]
fn competing_publishers_return_complete_identical_snapshots() -> Result<()> {
    let temp = tempfile::tempdir()?;
    drop(Store::open(temp.path())?);
    let barrier = Arc::new(Barrier::new(3));
    let mut handles = Vec::new();
    for _ in 0..3 {
        let root = temp.path().to_path_buf();
        let barrier = Arc::clone(&barrier);
        let input = draft()?;
        handles.push(std::thread::spawn(move || -> Result<String> {
            let mut store = Store::open(&root)?;
            barrier.wait();
            let id = store.publish(input)?;
            store.verify(&id)?;
            Ok(id)
        }));
    }
    let mut ids = Vec::new();
    for handle in handles {
        ids.push(
            handle
                .join()
                .map_err(|_| Error::Invalid("publisher thread failed".into()))??,
        );
    }
    assert_eq!(ids.len(), 3);
    assert!(ids.iter().all(|id| Some(id) == ids.first()));
    let store = Store::open_read_only(temp.path())?;
    assert_eq!(store.list(10)?.len(), 1);
    assert_eq!(
        entry_count(&temp.path().join("payloads"))?,
        draft()?.payloads.len()
    );
    assert_eq!(entry_count(&temp.path().join("manifests"))?, 1);
    Ok(())
}

fn failed_refresh() -> Result<FailedRefresh> {
    let policy = raw(Dataset::Policy, None, b"schema_version = 1\n")?;
    let rejected = raw(
        Dataset::Constituents,
        None,
        br#"{"error":"entitlement required"}"#,
    )?;
    let mut failed = attempt(&rejected);
    failed.state = AttemptState::Failed;
    failed.detail = "Membership endpoint could not be normalized".into();
    let attempts = vec![attempt(&policy), failed];
    Ok(FailedRefresh {
        as_of: DATE.into(),
        captured_at: CAPTURE.into(),
        policy_hash: policy.reference.hash.clone(),
        reason: "No usable constituent universe".into(),
        payloads: vec![policy, rejected],
        attempts,
        gaps: vec![Gap {
            subject: None,
            dataset: Dataset::Constituents,
            code: "universe_unavailable".into(),
            detail: "No usable constituent universe".into(),
        }],
    })
}

#[test]
fn failed_refresh_retains_received_evidence_without_publishing_a_snapshot() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let failure = failed_refresh()?;
    let mut store = Store::open(temp.path())?;
    let id = store.record_failure(failure.clone())?;
    let bytes = fs::read(temp.path().join("failures").join(format!("{id}.json")))?;
    assert_eq!(id, sha256(&bytes));
    let record: serde_json::Value = serde_json::from_slice(&bytes)?;
    assert_eq!(
        record.get("kind").and_then(serde_json::Value::as_str),
        Some("blocked_refresh")
    );
    for payload in &failure.payloads {
        assert_eq!(
            fs::read(temp.path().join("payloads").join(&payload.reference.hash))?,
            payload.bytes
        );
    }
    let mut reversed = failure;
    reversed.payloads.reverse();
    reversed.attempts.reverse();
    assert_eq!(store.record_failure(reversed)?, id);
    assert!(store.list(10)?.is_empty());
    assert!(matches!(store.load(&id), Err(Error::NotFound(_))));
    assert_eq!(entry_count(&temp.path().join("manifests"))?, 0);
    Ok(())
}

#[test]
fn invalid_failure_evidence_is_rejected_before_archiving() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut failure = failed_refresh()?;
    failure
        .payloads
        .first_mut()
        .ok_or_else(|| Error::Invalid("missing failure raw".into()))?
        .reference
        .hash = "0".repeat(64);
    let mut store = Store::open(temp.path())?;
    assert!(store.record_failure(failure).is_err());
    assert_eq!(entry_count(&temp.path().join("failures"))?, 0);
    assert_eq!(entry_count(&temp.path().join("payloads"))?, 0);
    assert!(store.list(10)?.is_empty());
    Ok(())
}

#[test]
fn distinct_attributions_can_share_identical_raw_bytes() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut candidate = draft()?;
    let original = candidate
        .payloads
        .iter()
        .find(|payload| payload.reference.dataset == Dataset::Constituents)
        .cloned()
        .ok_or_else(|| Error::Invalid("missing universe raw".into()))?;
    let mut copy = original;
    copy.reference.source = "synthetic:other-provider".into();
    candidate.snapshot.payloads.push(copy.reference.clone());
    candidate.snapshot.attempts.push(attempt(&copy));
    candidate.payloads.push(copy);
    let attribution_count = candidate.payloads.len();
    let mut store = Store::open(temp.path())?;
    let id = store.publish(candidate)?;
    assert_eq!(store.verify(&id)?.payloads.len(), attribution_count);
    assert_eq!(
        entry_count(&temp.path().join("payloads"))?.saturating_add(1),
        attribution_count
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn symlinked_content_is_rejected_on_publication_and_read() -> Result<()> {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir()?;
    let outside = tempfile::tempdir()?;
    let original = draft()?;
    let first = original
        .payloads
        .first()
        .ok_or_else(|| Error::Invalid("missing raw".into()))?;
    let external = outside.path().join("payload");
    fs::write(&external, &first.bytes)?;
    let mut store = Store::open(temp.path())?;
    let object = temp.path().join("payloads").join(&first.reference.hash);
    symlink(&external, &object)?;
    assert!(matches!(
        store.publish(original.clone()),
        Err(Error::Integrity(_))
    ));
    assert!(store.list(10)?.is_empty());
    fs::remove_file(&object)?;
    let id = store.publish(original)?;
    fs::remove_file(&object)?;
    symlink(&external, &object)?;
    assert!(matches!(store.verify(&id), Err(Error::Integrity(_))));
    Ok(())
}
