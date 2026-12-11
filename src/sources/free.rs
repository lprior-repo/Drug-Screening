//! Explicit free SEC/FRED live refresh route. This module never calls FMP.

use std::thread;

use crate::{
    error::{Error, Result},
    model::{
        Dataset, FailedRefresh, MacroSeries, Snapshot, SnapshotMode, validate_date, validate_hash,
        validate_timestamp,
    },
    policy::Policy,
    store::StagingStore,
};

use super::{
    RefreshOptions,
    alpaca::{self, ParsedMarketData},
    collect::Collector,
    enrich, entities,
    filing_cache::FilingCache,
    parallel,
    parse::add_gap,
    price_history,
    transport::Provider,
    universe,
};

/// Acquire the current SPY workbook, SEC issuer/facts/filings and optional FRED
/// observations. It uses the normal bounded collector and staging store so raw
/// bodies, hashes, source locations, timestamps, attempts, and failures follow
/// the same archival path as paid refreshes.
pub fn refresh_free_sec_into(
    options: &RefreshOptions,
    policy: &Policy,
    policy_hash: &str,
    stage: &mut StagingStore,
) -> Result<Snapshot> {
    if options.fixture.is_some() {
        return Err(Error::Invalid("free SEC refresh is a live-only route; fixtures are available only to the offline source harness".into()));
    }
    let mut provider = Provider::live_free(policy);
    if options.sec_text == super::SecTextMode::Fetch {
        provider.use_filing_cache(FilingCache::open(stage.archive_root())?);
    }
    refresh_free_with_provider(options, policy, policy_hash, stage, provider)
}

fn refresh_free_with_provider(
    options: &RefreshOptions,
    policy: &Policy,
    policy_hash: &str,
    stage: &mut StagingStore,
    mut provider: Provider,
) -> Result<Snapshot> {
    validate_date(&options.as_of)?;
    validate_timestamp(&options.captured_at)?;
    validate_hash(policy_hash)?;
    policy.validate()?;
    let mut collector = Collector::new(policy.data.max_attempts, Some(stage));
    match acquire(options, policy, policy_hash, &mut provider, &mut collector) {
        Ok(mut snapshot) => {
            snapshot.payloads = collector.references;
            snapshot.attempts = collector.attempts;
            snapshot.gaps = collector.gaps;
            Ok(snapshot)
        }
        Err(error) => {
            let reason = error.to_string();
            Err(Error::RefreshBlocked {
                reason: reason.clone(),
                evidence: Box::new(FailedRefresh {
                    as_of: options.as_of.clone(),
                    captured_at: options.captured_at.clone(),
                    policy_hash: policy_hash.into(),
                    reason,
                    payloads: collector.payloads,
                    attempts: collector.attempts,
                    gaps: collector.gaps,
                }),
            })
        }
    }
}

fn acquire(
    options: &RefreshOptions,
    policy: &Policy,
    policy_hash: &str,
    provider: &mut Provider,
    collector: &mut Collector,
) -> Result<Snapshot> {
    let membership = universe::collect_free(options, provider, collector)?;
    let mut members = membership.members;
    entities::resolve_missing_ciks(&mut members, provider, collector)?;
    let mut entities = entities::collect_free(members, collector)?;
    let mut macro_series =
        capture_live_inputs(options, policy, provider, collector, &mut entities)?;
    add_gap(
        &mut collector.gaps,
        None,
        Dataset::Income,
        "point_in_time_history_not_supported",
        "SEC Company Facts are current reported/restated observations; prior information availability is not reconstructed",
    )?;
    let mut issuers: Vec<_> = entities
        .issuers
        .into_values()
        .map(|work| work.issuer)
        .collect();
    let mut securities: Vec<_> = entities
        .securities
        .into_iter()
        .map(|work| work.security)
        .collect();
    issuers.sort_by(|left, right| left.id.cmp(&right.id));
    securities.sort_by(|left, right| {
        (&left.ticker, &left.issuer_id).cmp(&(&right.ticker, &right.issuer_id))
    });
    macro_series.sort_by(|left, right| left.series_id.cmp(&right.series_id));
    collector.gaps.sort();
    collector.gaps.dedup();
    Ok(Snapshot {
        schema_version: crate::model::SCHEMA_VERSION,
        producer_version: crate::ENGINE_VERSION.into(),
        as_of: options.as_of.clone(),
        captured_at: options.captured_at.clone(),
        mode: if provider.synthetic() {
            SnapshotMode::Fixture
        } else {
            SnapshotMode::Live
        },
        policy_hash: policy_hash.into(),
        derived_from_snapshot: None,
        universe: membership.universe,
        issuers,
        securities,
        macro_series,
        payloads: Vec::new(),
        attempts: Vec::new(),
        gaps: Vec::new(),
        // These fields are added by the integration model migration. They are
        // explicit so SEC-derived financials never masquerade as independent feed checks.
        financial_basis: Some(crate::model::FinancialBasis::SecCompanyFacts),
    })
}

fn capture_live_inputs(
    options: &RefreshOptions,
    policy: &Policy,
    provider: &mut Provider,
    collector: &mut Collector,
    entities: &mut entities::Entities,
) -> Result<Vec<MacroSeries>> {
    let (Some(mut prices), Some(mut macro_data)) = (provider.worker(), provider.worker()) else {
        acquire_market_data(
            options,
            policy,
            provider,
            collector,
            &mut entities.securities,
        )?;
        enrich::free_entities(options, policy, provider, collector, &mut entities.issuers)?;
        return enrich::free_macro_series(options, policy, provider, collector);
    };
    let (prices, macro_data, sec) = thread::scope(|scope| {
        let securities = &mut entities.securities;
        let prices = thread::Builder::new()
            .name("alpaca".into())
            .spawn_scoped(scope, move || {
                let mut evidence = Collector::new(policy.data.max_attempts, None);
                let result =
                    acquire_market_data(options, policy, &mut prices, &mut evidence, securities);
                (evidence, result)
            });
        let macro_data =
            thread::Builder::new()
                .name("fred".into())
                .spawn_scoped(scope, move || {
                    let mut evidence = Collector::new(policy.data.max_attempts, None);
                    let result =
                        enrich::free_macro_series(options, policy, &mut macro_data, &mut evidence);
                    (evidence, result)
                });
        let sec =
            enrich::free_entities(options, policy, provider, collector, &mut entities.issuers);
        (parallel::join(prices), parallel::join(macro_data), sec)
    });
    let (price_evidence, price_result) = prices?;
    let (macro_evidence, macro_result) = macro_data?;
    collector.merge(price_evidence)?;
    collector.merge(macro_evidence)?;
    sec.and(price_result).and(macro_result)
}

pub(super) fn acquire_market_data(
    options: &RefreshOptions,
    policy: &Policy,
    provider: &mut Provider,
    collector: &mut Collector,
    securities: &mut [entities::SecurityWork],
) -> Result<()> {
    let tickers: Vec<String> = securities
        .iter()
        .map(|work| work.security.ticker.trim().to_ascii_uppercase())
        .filter(|ticker| !ticker.is_empty())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let price_start = offset_date(&options.as_of, 30)?;
    let split_years = u32::try_from(policy.data.target_annual_years)
        .map_err(|_| Error::Limit("split-history range".into()))?
        .saturating_add(2)
        .max(policy.quality.restatement_years);
    let split_days = i64::from(split_years)
        .checked_mul(366)
        .ok_or_else(|| Error::Limit("split-history range".into()))?;
    let split_start = offset_date(&options.as_of, split_days)?;
    let batches = parallel::collect(
        provider,
        collector,
        8,
        policy.data.max_attempts,
        tickers.chunks(alpaca::MAX_SYMBOLS_PER_BAR_QUERY),
        |symbols, provider, collector| {
            alpaca::acquire_free_market_data(
                provider,
                collector,
                symbols,
                &price_start,
                &split_start,
                &options.as_of,
            )
        },
    )?;
    let data = batches
        .into_iter()
        .flatten()
        .collect::<std::collections::BTreeMap<_, _>>();
    for work in securities.iter_mut() {
        let ticker = work.security.ticker.trim().to_ascii_uppercase();
        match data.get(&ticker) {
            Some(ParsedMarketData {
                price,
                price_date,
                splits,
                split_coverage,
            }) => {
                work.security.price = price.clone();
                work.security.price_date = price_date.clone();
                work.security.splits = splits.clone();
                work.security.split_history_coverage = Some(split_coverage.clone());
                if work.security.price.amount().is_none() {
                    add_gap(
                        &mut collector.gaps,
                        Some(&ticker),
                        Dataset::Prices,
                        "free_close_price_unavailable",
                        "no validated USD close was available for the requested as-of date",
                    )?;
                }
                if !split_coverage.complete {
                    add_gap(
                        &mut collector.gaps,
                        Some(&ticker),
                        Dataset::Splits,
                        "free_split_history_incomplete",
                        split_coverage.limitation.clone().unwrap_or_else(|| {
                            "source does not certify complete split history".into()
                        }),
                    )?;
                }
            }
            None => {
                work.security.split_history_coverage = Some(crate::model::SplitHistoryCoverage {
                    from_date: Some(split_start.clone()),
                    through_date: options.as_of.clone(),
                    complete: false,
                    source: "unavailable".into(),
                    limitation: Some(
                        "no market-data response was captured; price and split history remain unverified".into(),
                    ),
                });
                add_gap(
                    &mut collector.gaps,
                    Some(&ticker),
                    Dataset::Prices,
                    "free_close_price_unavailable",
                    "no validated USD close was captured; price remains unknown",
                )?;
                add_gap(
                    &mut collector.gaps,
                    Some(&ticker),
                    Dataset::Splits,
                    "free_split_history_incomplete",
                    "no complete split-history response was captured; share basis remains unverified",
                )?;
            }
        }
    }
    let history = price_history::acquire_monthly_history(
        provider,
        collector,
        &tickers,
        &options.as_of,
        policy.data.max_attempts,
    )?;
    for work in securities {
        let ticker = work.security.ticker.trim().to_ascii_uppercase();
        work.security.price_history = history.get(&ticker).cloned();
    }
    Ok(())
}

fn offset_date(as_of: &str, days: i64) -> Result<String> {
    let format = time::format_description::parse_borrowed::<2>("[year]-[month]-[day]")
        .map_err(|_| Error::Invalid("date format".into()))?;
    let date =
        time::Date::parse(as_of, &format).map_err(|_| Error::Invalid("as_of date".into()))?;
    date.checked_sub(time::Duration::days(days))
        .ok_or_else(|| Error::Invalid("source date range underflow".into()))?
        .format(&format)
        .map_err(|_| Error::Invalid("source date formatting".into()))
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    use serde_json::json;

    use crate::{policy, store::Store};

    use super::*;

    #[test]
    fn free_fixture_acquisition_never_requests_fmp_and_keeps_membership_provisional() -> Result<()>
    {
        let temporary = tempfile::tempdir()?;
        let fixture_root = temporary.path().join("fixture");
        fs::create_dir_all(&fixture_root)?;
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/sponsor-spy/spy-synthetic.xlsx"),
            fixture_root.join("spy.xlsx"),
        )?;
        let manifest = json!({
            "synthetic": true,
            "description": "synthetic SPY sponsor workbook, no provider traffic",
            "payloads": [{
                "source": "ssga",
                "dataset": "etf_holdings",
                "subject": null,
                "path": "spy.xlsx",
                "retrieved_at": "2026-12-03T00:00:00Z",
                "status": 200,
                "endpoint": "library-content/products/fund-data/etfs/us/holdings-daily-us-en-spy.xlsx"
            }]
        });
        fs::write(
            fixture_root.join("manifest.json"),
            serde_json::to_vec(&manifest)?,
        )?;
        let policy_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("policy.toml");
        let (policy, policy_bytes) = policy::load(&policy_path)?;
        let options = RefreshOptions {
            as_of: "2026-12-02".into(),
            captured_at: "2026-12-03T00:00:00Z".into(),
            fixture: Some(fixture_root.clone()),
            etf_holdings: None,
            sec_text: super::super::SecTextMode::Fetch,
        };
        let store = Store::open(&temporary.path().join("store"))?;
        let mut stage = store.begin_stage()?;
        let snapshot = refresh_free_with_provider(
            &options,
            &policy,
            &crate::model::sha256(&policy_bytes),
            &mut stage,
            Provider::fixture(&fixture_root)?,
        )?;
        assert_eq!(snapshot.mode, SnapshotMode::Fixture);
        assert!(!snapshot.universe.membership_complete);
        assert_eq!(snapshot.universe.sponsor_position_count, Some(3));
        assert_eq!(snapshot.universe.non_equity_positions.len(), 2);
        assert_eq!(snapshot.securities.len(), 1);
        assert!(snapshot.issuers[0].annuals.is_empty());
        assert!(snapshot.securities[0].price.amount().is_none());
        assert!(
            snapshot
                .attempts
                .iter()
                .all(|attempt| !attempt.source.contains("fmp"))
        );
        assert!(
            snapshot
                .payloads
                .iter()
                .any(|reference| reference.source.contains("ssga/")
                    && reference.dataset == Dataset::EtfHoldings)
        );
        assert!(
            snapshot
                .gaps
                .iter()
                .any(|gap| gap.code == "free_close_price_unavailable")
        );
        assert!(
            snapshot
                .gaps
                .iter()
                .any(|gap| gap.code == "free_split_history_incomplete")
        );
        assert!(
            snapshot.securities[0]
                .split_history_coverage
                .as_ref()
                .is_some_and(|coverage| !coverage.complete)
        );
        assert!(
            snapshot
                .gaps
                .iter()
                .any(|gap| gap.code == "membership_provisional")
        );
        Ok(())
    }

    #[test]
    fn dated_csv_override_is_archived_as_user_input_not_official_index_membership() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let fixture_root = temporary.path().join("fixture");
        fs::create_dir_all(&fixture_root)?;
        fs::write(
            fixture_root.join("manifest.json"),
            br#"{"synthetic":true,"description":"synthetic empty provider fixture","payloads":[]}"#,
        )?;
        let roster = temporary.path().join("one-company.csv");
        fs::write(
            &roster,
            b"ticker,name,as_of\nAAPL,Example Issuer,2026-12-02\n",
        )?;
        let policy_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("policy.toml");
        let (policy, policy_bytes) = policy::load(&policy_path)?;
        let options = RefreshOptions {
            as_of: "2026-12-02".into(),
            captured_at: "2026-12-03T00:00:00Z".into(),
            fixture: Some(fixture_root.clone()),
            etf_holdings: Some(roster),
            sec_text: super::super::SecTextMode::IndexOnly,
        };
        let store = Store::open(&temporary.path().join("store"))?;
        let mut stage = store.begin_stage()?;
        let snapshot = refresh_free_with_provider(
            &options,
            &policy,
            &crate::model::sha256(&policy_bytes),
            &mut stage,
            Provider::fixture(&fixture_root)?,
        )?;
        assert_eq!(snapshot.universe.source, "synthetic:local:etf/holdings.csv");
        assert_eq!(snapshot.universe.sponsor_position_count, Some(1));
        assert!(!snapshot.universe.membership_complete);
        assert_eq!(snapshot.securities.len(), 1);
        assert!(snapshot.payloads.iter().any(|reference| {
            reference.source == "synthetic:local:etf/holdings.csv"
                && reference.dataset == Dataset::EtfHoldings
        }));
        assert!(
            snapshot
                .payloads
                .iter()
                .all(|reference| !reference.source.contains("ssga/"))
        );
        assert!(
            snapshot
                .attempts
                .iter()
                .all(|attempt| !attempt.source.contains("fmp"))
        );
        Ok(())
    }

    #[test]
    fn wrong_dated_csv_is_blocked_with_roster_payload_and_failure_attempt() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let fixture_root = temporary.path().join("fixture");
        fs::create_dir_all(&fixture_root)?;
        fs::write(
            fixture_root.join("manifest.json"),
            br#"{"synthetic":true,"description":"synthetic empty provider fixture","payloads":[]}"#,
        )?;
        let roster = temporary.path().join("wrong-date.csv");
        fs::write(
            &roster,
            b"ticker,name,as_of\nAAPL,Example Issuer,2026-12-02\n",
        )?;
        let policy_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("policy.toml");
        let (policy, policy_bytes) = policy::load(&policy_path)?;
        let options = RefreshOptions {
            as_of: "2026-12-03".into(),
            captured_at: "2026-12-03T00:00:00Z".into(),
            fixture: Some(fixture_root.clone()),
            etf_holdings: Some(roster),
            sec_text: super::super::SecTextMode::IndexOnly,
        };
        let store = Store::open(&temporary.path().join("store"))?;
        let mut stage = store.begin_stage()?;
        let result = refresh_free_with_provider(
            &options,
            &policy,
            &crate::model::sha256(&policy_bytes),
            &mut stage,
            Provider::fixture(&fixture_root)?,
        );
        let Error::RefreshBlocked { evidence, .. } =
            result.expect_err("wrong roster date must block")
        else {
            return Err(Error::Source(
                "wrong date did not produce archived failure evidence".into(),
            ));
        };
        assert!(
            evidence
                .gaps
                .iter()
                .any(|gap| gap.code == "holdings_effective_date_unverified")
        );
        assert!(evidence.attempts.iter().any(|attempt| {
            attempt.source == "synthetic:local:etf/holdings.csv" && attempt.payload_hash.is_some()
        }));
        assert!(stage.payload_refs()?.iter().any(|reference| {
            reference.source == "synthetic:local:etf/holdings.csv"
                && reference.dataset == Dataset::EtfHoldings
        }));
        Ok(())
    }

    #[test]
    fn cash_and_contra_only_roster_is_blocked_with_retained_failure_evidence() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let fixture_root = temporary.path().join("fixture");
        fs::create_dir_all(&fixture_root)?;
        fs::write(
            fixture_root.join("manifest.json"),
            br#"{"synthetic":true,"description":"synthetic empty provider fixture","payloads":[]}"#,
        )?;
        let roster = temporary.path().join("non-equity-only.csv");
        fs::write(
            &roster,
            b"ticker,name,as_of\n-,US DOLLAR,2026-12-02\n2602335D,HOLOGIC CONTRA,2026-12-02\n",
        )?;
        let policy_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("policy.toml");
        let (policy, policy_bytes) = policy::load(&policy_path)?;
        let options = RefreshOptions {
            as_of: "2026-12-02".into(),
            captured_at: "2026-12-03T00:00:00Z".into(),
            fixture: Some(fixture_root.clone()),
            etf_holdings: Some(roster),
            sec_text: super::super::SecTextMode::IndexOnly,
        };
        let store = Store::open(&temporary.path().join("store"))?;
        let mut stage = store.begin_stage()?;
        let result = refresh_free_with_provider(
            &options,
            &policy,
            &crate::model::sha256(&policy_bytes),
            &mut stage,
            Provider::fixture(&fixture_root)?,
        );
        let Error::RefreshBlocked { evidence, .. } =
            result.expect_err("a non-equity-only roster cannot produce an empty snapshot")
        else {
            return Err(Error::Source(
                "non-equity-only roster did not produce archived failure evidence".into(),
            ));
        };
        assert!(evidence.gaps.iter().any(|gap| {
            gap.code == "sponsor_roster_no_equity_positions" && gap.dataset == Dataset::EtfHoldings
        }));
        assert!(evidence.attempts.iter().any(|attempt| {
            attempt.source == "synthetic:local:etf/holdings.csv" && attempt.payload_hash.is_some()
        }));
        assert!(stage.payload_refs()?.iter().any(|reference| {
            reference.source == "synthetic:local:etf/holdings.csv"
                && reference.dataset == Dataset::EtfHoldings
        }));
        Ok(())
    }
}
