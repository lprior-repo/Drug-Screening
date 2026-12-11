//! Snapshot acquisition shell. This is the only module that constructs HTTP clients.
//! It collects current reported figures; it does not reconstruct historical vintages.

mod alpaca;
mod collect;
mod companyfacts;
mod dossier_fetch;
mod enrich;
mod entities;
mod eodhd;
mod filing_cache;
mod fmp;
mod fred;
pub mod free;
pub mod grouped_prices;
pub mod macro_valuation;
mod market_capture;
mod market_evidence;
mod parallel;
mod parse;
mod price_history;
mod reconcile;
mod request_pacing;
mod sec;
pub mod sec_bulk;
mod share_basis;
mod sponsor;
mod transport;
mod twelve_data;
mod universe;
pub mod us_universe;

use std::path::PathBuf;
use std::{fs::File, path::Path};

use crate::error::{Error, Result};
use crate::model::{
    AttemptState, Dataset, FailedRefresh, FetchAttempt, Gap, MAX_PAYLOAD_BYTES, MAX_PAYLOADS,
    MAX_SECURITIES, RawPayload, SCHEMA_VERSION, Snapshot, SnapshotDraft, SnapshotMode,
    validate_date, validate_hash, validate_timestamp,
};
use crate::policy::Policy;
use crate::store::StagingStore;

use collect::Collector;
use parse::add_gap;
use transport::{Provider, ReadState, Request, Service, read_bounded};

pub use market_capture::{
    MarketAdjustmentBasis, MarketCapture, MarketCurrencyBasis, MarketPriceStatus,
    MarketProviderOutcome, MarketRequestStatus, MarketSplitEvent, MarketSplitState,
    MarketSplitStatus, acquire_market_evidence,
};

pub fn market_capture_not_requested(
    symbol: &str,
    from_date: &str,
    as_of: &str,
    captured_at: &str,
    providers: &[MarketProvider],
    reason: &str,
) -> Result<MarketCapture> {
    MarketCapture::not_requested(symbol, from_date, as_of, captured_at, providers, reason)
}

pub use companyfacts::{
    CompanyFactsAnnualMappings, CompanyFactsMappingGap, map_companyfacts_annual,
    map_companyfacts_annual_with_documents, record_mapping_gaps,
};
pub use companyfacts::{
    XOM_PREDECESSOR_CIK, XOM_SUCCESSION_DATE, XOM_SUCCESSOR_CIK, XOM_SUCCESSOR_QUARTER_PATH,
    XomPredecessorEvidence, map_xom_successor_history,
};
pub use dossier_fetch::SecDocumentFetcher;
pub(crate) use reconcile::reconcile_companyfacts_for_accession_period;
pub use reconcile::{
    ReconciliationFinding, ReconciliationReport, ReconciliationStatus, reconcile_companyfacts,
    reconcile_companyfacts_for_accession, reconcile_companyfacts_legacy,
};
pub use sec::{companyfacts_quarterly_filings, proxy_filing_for_source};

/// Append the latest applicable quarterly filing body for each captured issuer.
/// The existing roster, facts, quote date and policy stay frozen.
pub fn capture_sec_quarters(
    snapshot: &mut Snapshot,
    policy: &Policy,
    stage: &mut StagingStore,
) -> Result<()> {
    let requests = snapshot
        .issuers
        .iter()
        .map(|issuer| enrich::current_quarter_request(issuer, &snapshot.as_of))
        .collect::<Result<Vec<_>>>()?;
    capture_sec_documents(snapshot, policy, stage, requests.into_iter().flatten())
}

/// Capture selected original annual filings and the latest known amendment per period.
pub fn capture_sec_history(
    snapshot: &mut Snapshot,
    policy: &Policy,
    stage: &mut StagingStore,
    tickers: &[String],
    periods: usize,
) -> Result<()> {
    let mut issuer_ids = std::collections::BTreeSet::new();
    if !(1..=5).contains(&periods) || tickers.is_empty() || tickers.len() > 200 {
        return Err(Error::Invalid(
            "annual evidence requires 1–200 tickers and 1–5 fiscal periods".into(),
        ));
    }
    for ticker in tickers {
        let ticker = ticker.trim().to_ascii_uppercase();
        let security = snapshot
            .securities
            .iter()
            .find(|item| item.ticker == ticker)
            .ok_or_else(|| Error::NotFound(format!("ticker {ticker} in the frozen snapshot")))?;
        issuer_ids.insert(security.issuer_id.as_str());
    }
    let requests = snapshot
        .issuers
        .iter()
        .filter(|issuer| issuer_ids.contains(issuer.id.as_str()))
        .map(|issuer| enrich::annual_history_requests(issuer, &snapshot.as_of, periods))
        .collect::<Result<Vec<_>>>()?;
    let xom_history = tickers
        .iter()
        .any(|ticker| ticker.trim().eq_ignore_ascii_case("XOM"))
        && has_xom_successor_quarter(snapshot);
    let predecessor_requests = xom_history
        .then(|| {
            [
                (Dataset::SecCompanyFacts, "api/xbrl/companyfacts"),
                (Dataset::SecSubmissions, "submissions"),
            ]
            .map(|(dataset, path)| Request {
                dataset,
                subject: Some(format!("cik:{XOM_PREDECESSOR_CIK}")),
                service: Service::Sec,
                endpoint: format!("{path}/CIK{XOM_PREDECESSOR_CIK}.json"),
                query: Vec::new(),
            })
        })
        .into_iter()
        .flatten();
    capture_sec_documents(
        snapshot,
        policy,
        stage,
        requests.into_iter().flatten().chain(predecessor_requests),
    )
}

pub(crate) fn has_xom_successor_quarter(snapshot: &Snapshot) -> bool {
    let successor = format!("cik:{XOM_SUCCESSOR_CIK}");
    snapshot.as_of.as_str() >= XOM_SUCCESSION_DATE
        && snapshot
            .securities
            .iter()
            .any(|security| security.ticker == "XOM" && security.issuer_id == successor)
        && snapshot.issuers.iter().any(|issuer| {
            issuer.id == successor
                && issuer.cik.as_deref() == Some(XOM_SUCCESSOR_CIK)
                && issuer.filings.iter().any(|filing| {
                    filing.form == "10-Q"
                        && filing.filing_date <= snapshot.as_of
                        && format!(
                            "sec/Archives/edgar/data/{}/{}/{}",
                            XOM_SUCCESSOR_CIK.trim_start_matches('0'),
                            filing.accession.replace('-', ""),
                            filing.primary_document,
                        ) == XOM_SUCCESSOR_QUARTER_PATH
                })
        })
        && snapshot.payloads.iter().any(|receipt| {
            receipt.subject.as_deref() == Some(successor.as_str())
                && receipt.dataset == Dataset::QuarterlyReport
                && receipt.source == XOM_SUCCESSOR_QUARTER_PATH
                && snapshot.attempts.iter().any(|attempt| {
                    attempt.state == AttemptState::Success
                        && attempt.dataset == receipt.dataset
                        && attempt.subject == receipt.subject
                        && attempt.source == receipt.source
                        && attempt.payload_hash.as_deref() == Some(receipt.hash.as_str())
                })
        })
}

fn capture_sec_documents(
    snapshot: &mut Snapshot,
    policy: &Policy,
    stage: &mut StagingStore,
    requests: impl Iterator<Item = Request> + Send,
) -> Result<()> {
    let existing = snapshot
        .payloads
        .iter()
        .filter(|payload| {
            payload.bytes != 0
                && matches!(
                    payload.dataset,
                    Dataset::QuarterlyReport
                        | Dataset::AnnualReport
                        | Dataset::AnnualReportAmendment
                        | Dataset::Proxy
                        | Dataset::SecCompanyFacts
                        | Dataset::SecSubmissions
                )
        })
        .map(|payload| {
            (
                payload.subject.as_deref(),
                payload.source.as_str(),
                &payload.dataset,
                payload.hash.as_str(),
            )
        })
        .collect::<std::collections::BTreeSet<_>>();
    let successful = snapshot
        .attempts
        .iter()
        .filter_map(|attempt| {
            let hash = attempt.payload_hash.as_deref()?;
            let key = (
                attempt.subject.as_deref(),
                attempt.source.as_str(),
                &attempt.dataset,
                hash,
            );
            (attempt.state == AttemptState::Success && existing.contains(&key)).then_some((
                attempt.subject.as_deref(),
                attempt.source.as_str(),
                &attempt.dataset,
            ))
        })
        .collect::<std::collections::BTreeSet<_>>();
    let mut provider = Provider::live_free(policy);
    provider.use_filing_cache(filing_cache::FilingCache::open(stage.archive_root())?);
    let mut collector = Collector::new(policy.data.max_attempts, Some(stage));
    parallel::collect(
        &mut provider,
        &mut collector,
        8,
        policy.data.max_attempts,
        requests.filter(|request| {
            !successful.contains(&(
                request.subject.as_deref(),
                request.source(false).as_str(),
                &request.dataset,
            ))
        }),
        |request, provider, collector| collector.fetch(provider, &request).map(|_| ()),
    )?;
    let mut seen_attempts: std::collections::BTreeSet<_> =
        snapshot.attempts.iter().map(attempt_dedup_key).collect();
    for attempt in collector.attempts {
        if seen_attempts.insert(attempt_dedup_key(&attempt)) {
            snapshot.attempts.push(attempt);
        }
    }
    let mut seen_gaps: std::collections::BTreeSet<_> = snapshot.gaps.iter().cloned().collect();
    for gap in collector.gaps {
        if seen_gaps.insert(gap.clone()) {
            snapshot.gaps.push(gap);
        }
    }
    let mut seen_payloads: std::collections::BTreeSet<_> =
        snapshot.payloads.iter().cloned().collect();
    for reference in collector.references {
        if seen_payloads.insert(reference.clone()) {
            snapshot.payloads.push(reference);
        }
    }
    Ok(())
}

fn attempt_dedup_key(
    attempt: &FetchAttempt,
) -> (String, Dataset, Option<String>, u8, Option<String>, String) {
    let state = match attempt.state {
        AttemptState::Success => 0_u8,
        AttemptState::Failed => 1_u8,
        AttemptState::NotConfigured => 2_u8,
    };
    (
        attempt.source.clone(),
        attempt.dataset.clone(),
        attempt.subject.clone(),
        state,
        attempt.payload_hash.clone(),
        attempt.detail.clone(),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SecTextMode {
    Fetch,
    IndexOnly,
}

/// Providers queried by the explicit market-evidence command. These are kept
/// independent so the capture can preserve disagreements and missing access.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub enum MarketProvider {
    Fmp,
    TwelveData,
    Eodhd,
}

impl MarketProvider {
    pub fn id(self) -> &'static str {
        match self {
            Self::Fmp => "fmp",
            Self::TwelveData => "twelve_data",
            Self::Eodhd => "eodhd",
        }
    }
}

/// Durable request admission and 429 suppression supplied by the evidence
/// archive. It stores only provider IDs and UTC cooldown deadlines.
pub trait DurableRequestControl {
    fn reserve_request(&mut self, provider: MarketProvider, now_utc: &str) -> Result<bool>;
    /// `None` means the Retry-After value was outside supported bounds and the
    /// provider must be held until an operator clears the persistent state.
    fn register_cooldown(
        &mut self,
        provider: MarketProvider,
        until_utc: Option<&str>,
    ) -> Result<()>;
    fn finish_request(&mut self, _provider: MarketProvider) -> Result<()> {
        Ok(())
    }
    /// Re-verifies that the caller's durable reservation token is still active
    /// and unexpired immediately before issuing a live HTTP request (`BUG-03`).
    fn confirm_request(&mut self, _provider: MarketProvider, _now_utc: &str) -> Result<bool> {
        Ok(true)
    }
}

#[derive(Clone, Debug)]
pub struct RefreshOptions {
    pub as_of: String,
    pub captured_at: String,
    pub fixture: Option<PathBuf>,
    pub etf_holdings: Option<PathBuf>,
    pub sec_text: SecTextMode,
}

/// Acquires bounded source evidence. A usable universe may contain named data
/// gaps, but an absent universe is returned as `RefreshBlocked` with its evidence.
/// No fixture can assert paid-feed entitlement or live index completeness.
pub fn refresh(
    options: &RefreshOptions,
    policy: &Policy,
    policy_hash: &str,
) -> Result<SnapshotDraft> {
    let (snapshot, payloads) = refresh_internal(options, policy, policy_hash, None)?;
    Ok(SnapshotDraft { snapshot, payloads })
}

/// Refresh with an owner supplied, content-addressed per-security basis file.
pub fn refresh_with_share_basis(
    options: &RefreshOptions,
    policy: &Policy,
    policy_hash: &str,
    input_path: Option<&Path>,
) -> Result<SnapshotDraft> {
    let Some(input_path) = input_path else {
        return refresh(options, policy, policy_hash);
    };
    let payload = read_share_basis(input_path, &options.captured_at)?;
    let entries = share_basis::parse_file(&payload)?;
    let mut draft = refresh(options, policy, policy_hash)?;
    if let Err(error) = share_basis::apply(&mut draft.snapshot, &entries, &payload.reference) {
        return Err(blocked_share_basis(
            ShareBasisFailure {
                as_of: options.as_of.clone(),
                captured_at: options.captured_at.clone(),
                policy_hash: policy_hash.into(),
                payloads: draft.payloads,
                input: payload,
                attempts: draft.snapshot.attempts,
                gaps: draft.snapshot.gaps,
                staged: false,
            },
            error,
        ));
    }
    if draft.snapshot.payloads.len() >= MAX_PAYLOADS {
        return Err(Error::Limit("snapshot payload attribution count".into()));
    }
    draft
        .snapshot
        .payloads
        .try_reserve(1)
        .map_err(|_| Error::Limit("share-basis payload reference allocation".into()))?;
    draft
        .payloads
        .try_reserve(1)
        .map_err(|_| Error::Limit("share-basis payload allocation".into()))?;
    draft.snapshot.attempts.push(user_input_attempt(
        &payload,
        AttemptState::Success,
        "owner share-basis metadata validated and captured",
    ));
    draft.snapshot.payloads.push(payload.reference.clone());
    draft.payloads.push(payload);
    Ok(draft)
}

/// Acquire a snapshot while writing every received raw payload to a bounded
/// staging store. Only the currently parsed response remains resident in RAM.
pub fn refresh_into(
    options: &RefreshOptions,
    policy: &Policy,
    policy_hash: &str,
    stage: &mut StagingStore,
) -> Result<Snapshot> {
    refresh_internal(options, policy, policy_hash, Some(stage)).map(|(snapshot, _)| snapshot)
}

/// Staged refresh with an owner supplied, content-addressed share-basis file.
pub fn refresh_into_with_share_basis(
    options: &RefreshOptions,
    policy: &Policy,
    policy_hash: &str,
    stage: &mut StagingStore,
    input_path: Option<&Path>,
) -> Result<Snapshot> {
    let Some(input_path) = input_path else {
        return refresh_into(options, policy, policy_hash, stage);
    };
    let payload = read_share_basis(input_path, &options.captured_at)?;
    let entries = share_basis::parse_file(&payload)?;
    let mut snapshot = refresh_into(options, policy, policy_hash, stage)?;
    stage.put_payload(&payload)?;
    if let Err(error) = share_basis::apply(&mut snapshot, &entries, &payload.reference) {
        return Err(blocked_share_basis(
            ShareBasisFailure {
                as_of: options.as_of.clone(),
                captured_at: options.captured_at.clone(),
                policy_hash: policy_hash.into(),
                payloads: Vec::new(),
                input: payload,
                attempts: snapshot.attempts,
                gaps: snapshot.gaps,
                staged: true,
            },
            error,
        ));
    }
    snapshot.attempts.push(user_input_attempt(
        &payload,
        AttemptState::Success,
        "owner share-basis metadata validated and captured",
    ));
    snapshot.payloads = stage.payload_refs()?;
    Ok(snapshot)
}

fn distinct_validated_issuer_count<'a>(issuer_ids: impl Iterator<Item = &'a str>) -> usize {
    issuer_ids
        .filter(|issuer_id| issuer_id.starts_with("cik:"))
        .collect::<std::collections::BTreeSet<_>>()
        .len()
}

#[cfg(test)]
mod membership_count_tests {
    use super::distinct_validated_issuer_count;

    #[test]
    fn multi_class_tickers_do_not_inflate_whole_index_count() {
        let companies: Vec<String> = (0..450).map(|number| format!("cik:{number:010}")).collect();
        let mut securities: Vec<&str> = companies.iter().map(String::as_str).collect();
        securities.extend(companies.iter().take(50).map(String::as_str));
        assert_eq!(securities.len(), 500);
        assert_eq!(distinct_validated_issuer_count(securities.into_iter()), 450);
    }
}

#[cfg(test)]
mod full_us_entity_tests {
    use super::build_full_us_entities;
    use crate::model::{SecFilerType, Universe};
    use crate::sources::us_universe::{UsEquityListing, UsUniverseDiscovery};

    fn listing(ticker: &str, cik: Option<&str>) -> UsEquityListing {
        UsEquityListing {
            ticker: ticker.into(),
            canonical_ticker: ticker.into(),
            name: ticker.into(),
            exchange: "NASDAQ".into(),
            cik: cik.map(Into::into),
            sic_code: None,
            filer_type: SecFilerType::Unknown,
        }
    }

    fn discovery(listings: Vec<UsEquityListing>) -> UsUniverseDiscovery {
        UsUniverseDiscovery {
            as_of: "2026-12-04".into(),
            universe: Universe {
                source: "test".into(),
                membership_complete: true,
                cross_check: "test".into(),
                etf_only: Vec::new(),
                feed_only: Vec::new(),
                sponsor_position_count: None,
                non_equity_positions: Vec::new(),
            },
            listings,
            groups: Vec::new(),
            excluded: Vec::new(),
        }
    }

    #[test]
    fn cik_less_listings_are_reported_for_a_provisional_identity_gap() {
        let mut universe = discovery(vec![
            listing("NOCIK", None),
            listing("WITHCIK", Some("0000320193")),
            listing("BRK-B", None),
        ]);
        let (issuers, securities, provisional_ids) = build_full_us_entities(&mut universe, 10_000);
        assert_eq!(
            provisional_ids,
            vec![
                "provisional:NOCIK".to_owned(),
                "provisional:BRK-B".to_owned()
            ]
        );
        assert_eq!(issuers.len(), 3);
        assert_eq!(securities.len(), 3);
        assert!(
            issuers
                .iter()
                .all(|issuer| issuer.cik.is_none() == issuer.id.starts_with("provisional:"))
        );
    }
}

fn read_share_basis(path: &Path, captured_at: &str) -> Result<RawPayload> {
    let read = read_bounded(File::open(path)?, MAX_PAYLOAD_BYTES)?;
    if !matches!(read.state, ReadState::Complete) {
        return Err(Error::Limit(
            "share-basis file exceeds the 32 MiB payload bound".into(),
        ));
    }
    RawPayload::new(
        "user_input",
        Dataset::ShareBasisMetadata,
        None,
        captured_at,
        read.bytes,
    )
}

struct ShareBasisFailure {
    as_of: String,
    captured_at: String,
    policy_hash: String,
    payloads: Vec<RawPayload>,
    input: RawPayload,
    attempts: Vec<FetchAttempt>,
    gaps: Vec<Gap>,
    staged: bool,
}

fn blocked_share_basis(mut failure: ShareBasisFailure, error: Error) -> Error {
    let reason = error.to_string();
    if !failure.staged {
        failure.payloads.push(failure.input.clone());
    }
    failure.gaps.push(Gap {
        subject: None,
        dataset: Dataset::ShareBasisMetadata,
        code: "invalid_share_basis_input".into(),
        detail: reason.clone(),
    });
    failure.attempts.push(user_input_attempt(
        &failure.input,
        AttemptState::Failed,
        &reason,
    ));
    Error::RefreshBlocked {
        reason: reason.clone(),
        evidence: Box::new(FailedRefresh {
            as_of: failure.as_of,
            captured_at: failure.captured_at,
            policy_hash: failure.policy_hash,
            reason,
            payloads: failure.payloads,
            attempts: failure.attempts,
            gaps: failure.gaps,
        }),
    }
}

fn user_input_attempt(payload: &RawPayload, state: AttemptState, detail: &str) -> FetchAttempt {
    FetchAttempt {
        source: payload.reference.source.clone(),
        dataset: payload.reference.dataset.clone(),
        subject: payload.reference.subject.clone(),
        state,
        payload_hash: Some(payload.reference.hash.clone()),
        detail: detail.into(),
    }
}

fn refresh_internal(
    options: &RefreshOptions,
    policy: &Policy,
    policy_hash: &str,
    staging: Option<&mut StagingStore>,
) -> Result<(Snapshot, Vec<crate::model::RawPayload>)> {
    validate_date(&options.as_of)?;
    validate_timestamp(&options.captured_at)?;
    validate_hash(policy_hash)?;
    policy.validate()?;
    let mut provider = match &options.fixture {
        Some(path) => Provider::fixture(path)?,
        None => Provider::live(policy),
    };
    if let Some(stage) = staging.as_deref()
        && !provider.synthetic()
    {
        provider.use_filing_cache(filing_cache::FilingCache::open(stage.archive_root())?);
    }
    let mut collector = Collector::new(policy.data.max_attempts, staging);
    let result = acquire(options, policy, policy_hash, &mut provider, &mut collector);
    match result {
        Ok(mut snapshot) => {
            snapshot.payloads = collector.references;
            snapshot.attempts = collector.attempts;
            snapshot.gaps = collector.gaps;
            Ok((snapshot, collector.payloads))
        }
        Err(error) => {
            let reason = error.to_string();
            let evidence = FailedRefresh {
                as_of: options.as_of.clone(),
                captured_at: options.captured_at.clone(),
                policy_hash: policy_hash.into(),
                reason: reason.clone(),
                payloads: collector.payloads,
                attempts: collector.attempts,
                gaps: collector.gaps,
            };
            Err(Error::RefreshBlocked {
                reason,
                evidence: Box::new(evidence),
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
    let mut membership = universe::collect(options, provider, collector)?;
    let mut members = membership.members;
    entities::resolve_missing_ciks(&mut members, provider, collector)?;
    let mut entities = entities::collect(members, provider, collector)?;
    // Count resolved issuer identities, not tickers: share classes collapse
    // under one CIK and conflicting/unresolved CIKs cannot certify coverage.
    let validated_issuer_count =
        distinct_validated_issuer_count(entities.issuers.keys().map(String::as_str));
    membership.universe.membership_complete &= validated_issuer_count >= 500;
    if !provider.synthetic() && validated_issuer_count < 500 {
        add_gap(
            &mut collector.gaps,
            None,
            Dataset::Constituents,
            "universe_issuer_count_sanity_check",
            "fewer than 500 distinct reconciled issuer CIKs; full S&P 500 membership has not been established",
        )?;
    }
    enrich::entities(options, policy, provider, collector, &mut entities)?;
    let mut macro_series = enrich::macro_series(options, policy, provider, collector)?;
    add_gap(
        &mut collector.gaps,
        None,
        Dataset::Income,
        "point_in_time_history_not_supported",
        "feed figures are current reported/restated observations; as_of filters periods and prices, not historical information availability",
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
        schema_version: SCHEMA_VERSION,
        producer_version: crate::ENGINE_VERSION.into(),
        as_of: options.as_of.clone(),
        captured_at: options.captured_at.clone(),
        mode: if provider.synthetic() {
            SnapshotMode::Fixture
        } else {
            SnapshotMode::Live
        },
        policy_hash: policy_hash.into(),
        financial_basis: None,
        derived_from_snapshot: None,
        universe: membership.universe,
        issuers,
        securities,
        macro_series,
        payloads: Vec::new(),
        attempts: Vec::new(),
        gaps: Vec::new(),
    })
}

fn fmp_request(dataset: Dataset, ticker: &str, endpoint: &str) -> Request {
    Request {
        dataset,
        subject: Some(ticker.into()),
        service: Service::Fmp,
        endpoint: endpoint.into(),
        query: vec![("symbol", ticker.into())],
    }
}

/// Discovers the full-US operating-equity universe by combining SEC
/// `company_tickers_exchange.json` with Nasdaq Trader's `nasdaqlisted.txt` and
/// `otherlisted.txt`, applying deterministic non-operating security filters and
/// multi-class CIK grouping.
pub fn discover_full_us_universe(
    as_of: &str,
    policy: &Policy,
    config: &us_universe::UsUniverseFilterConfig,
) -> Result<us_universe::UsUniverseDiscovery> {
    validate_date(as_of)?;
    let mut provider = Provider::live_free(policy);
    let mut collector = Collector::new(policy.data.max_attempts, None);
    us_universe::collect_full_us(as_of, config, &mut provider, &mut collector)
}

/// Fetches a single SEC EDGAR daily index (`master.idx` or `xbrl.idx`) for
/// `date` and parses all CIKs with 10-K/10-K/A/10-Q/10-Q/A/8-K/Form-10 filings
/// newer than `since`.
pub fn fetch_sec_daily_delta(
    date: &str,
    since: Option<&str>,
    as_of: &str,
    feed: sec_bulk::DailyIndexFeed,
    policy: &Policy,
) -> Result<sec_bulk::DailyDelta> {
    let request = sec_bulk::daily_index_request(date, feed)?;
    let mut provider = Provider::live_free(policy);
    let mut collector = Collector::new(policy.data.max_attempts, None);
    let Some(index) = collector.fetch(&mut provider, &request)? else {
        return Err(Error::Source(format!(
            "SEC daily index for {date} could not be retrieved"
        )));
    };
    let payload = collector.payload(index)?;
    sec_bulk::parse_daily_index(&payload.bytes, date, since, as_of)
}

/// Fetches deterministic macro valuation series (`SHILLER_CAPE` and/or
/// `SP500_EARNINGS_YIELD`) for Step 2's defensive-market trigger.
pub fn fetch_macro_valuation_series(
    shiller_cape_endpoint: Option<&str>,
    sp500_ey_endpoint: Option<&str>,
    as_of: &str,
    policy: &Policy,
) -> Result<(Vec<crate::model::MacroSeries>, Vec<Gap>)> {
    validate_date(as_of)?;
    let mut provider = Provider::live_free(policy);
    let mut collector = Collector::new(policy.data.max_attempts, None);
    let series = collect_macro_valuation_series(
        shiller_cape_endpoint,
        sp500_ey_endpoint,
        as_of,
        &mut provider,
        &mut collector,
    )?;
    Ok((series, collector.gaps))
}

fn collect_macro_valuation_series(
    shiller_cape_endpoint: Option<&str>,
    sp500_ey_endpoint: Option<&str>,
    as_of: &str,
    provider: &mut Provider,
    collector: &mut Collector,
) -> Result<Vec<crate::model::MacroSeries>> {
    let mut series = Vec::new();
    let mut gaps = Vec::new();
    if let Some(endpoint) = shiller_cape_endpoint {
        let request = macro_valuation::shiller_cape_request(endpoint);
        if let Some(index) = collector.fetch(provider, &request)? {
            let lower = endpoint.to_ascii_lowercase();
            let parsed = {
                let payload = collector.payload(index)?;
                if lower.ends_with(".xls") || lower.ends_with(".xlsx") {
                    macro_valuation::parse_shiller_ie_data_xls(payload, as_of, &mut gaps).map(
                        |(cape, ey)| {
                            let mut out = vec![cape];
                            if sp500_ey_endpoint.is_none() {
                                out.push(ey);
                            }
                            out
                        },
                    )
                } else {
                    macro_valuation::parse_shiller_cape_csv(payload, as_of, &mut gaps)
                        .map(|cape| vec![cape])
                }
            };
            match parsed {
                Ok(parsed_series) => series.extend(parsed_series),
                Err(error) => collector.parse_gap(&request, &error)?,
            }
        }
    }
    if let Some(endpoint) = sp500_ey_endpoint {
        let request = macro_valuation::sp500_earnings_yield_request(endpoint);
        if let Some(index) = collector.fetch(provider, &request)? {
            let parsed = {
                let payload = collector.payload(index)?;
                macro_valuation::parse_sp500_earnings_yield_csv(payload, as_of, &mut gaps)
            };
            match parsed {
                Ok(ey) => series.push(ey),
                Err(error) => collector.parse_gap(&request, &error)?,
            }
        }
    }
    collector.gaps.extend(gaps);
    Ok(series)
}

/// Loads grouped-daily flat-file prices (`<dir>/{date}.csv` or `.jsonl`) for
/// `dates` and builds latest USD closes and `PriceHistory` for up to 10,000 US
/// tickers.
pub fn load_grouped_daily_prices(
    dir: &Path,
    dates: &[String],
    tickers: &std::collections::BTreeSet<String>,
    as_of: &str,
    retrieved_at: &str,
) -> Result<std::collections::BTreeMap<String, grouped_prices::GroupedDailyMarketData>> {
    validate_date(as_of)?;
    validate_timestamp(retrieved_at)?;
    let mut collector = Collector::new(1, None);
    let payloads =
        grouped_prices::load_grouped_daily_directory(dir, dates, retrieved_at, &mut collector)?;
    grouped_prices::build_grouped_daily_market_data(&payloads, tickers, as_of)
}

/// Configuration for a live full-US acquisition run (`FullUsPipeline.tla`).
pub struct FullUsLiveConfig<'a> {
    pub as_of: &'a str,
    pub captured_at: &'a str,
    pub policy_hash: &'a str,
    pub shiller_endpoint: &'a str,
    pub max_tickers: usize,
    pub universe_filter: us_universe::UsUniverseFilterConfig,
    /// Optional local `sec_bulk.sqlite3` database providing upfront per-CIK SIC
    /// codes and `10-K`/`20-F`/`40-F` filer classifications.
    pub sec_bulk_db: Option<&'a Path>,
}

/// Result of a live full-US acquisition run prior to partitioned Merkle publication.
pub struct FullUsLiveOutput {
    pub snapshot: Snapshot,
    pub discovery: us_universe::UsUniverseDiscovery,
    pub macro_summary: macro_valuation::MacroValuationSummary,
    pub priced_tickers: usize,
    pub requested_tickers: usize,
    pub post_enrichment_excluded: usize,
}

/// Executes the live full-US acquisition pipeline without disk staging.
pub fn acquire_full_us_live(
    config: &FullUsLiveConfig<'_>,
    policy: &Policy,
) -> Result<FullUsLiveOutput> {
    acquire_full_us_live_staged(config, policy, None)
}

/// Executes the live full-US acquisition pipeline, persisting raw payloads into
/// `staging` when supplied so the archive store can verify and retain raw bytes:
/// 1. Full-US operating-equity discovery (SEC `company_tickers_exchange.json` +
///    Nasdaq Trader `dynamic/SymDir/nasdaqlisted.txt` & `otherlisted.txt`),
///    enriched with upfront `SecBulkStore` SIC/`20-F`/`40-F` metadata when available.
/// 2. Live FRED macro series (`BAMLC0A0CMEY`, `DGS10`, `DTB3`, `DGS3MO`, `CPIAUCSL`)
///    plus Yale Shiller `ie_data.xls` (`SHILLER_CAPE` + `SP500_EARNINGS_YIELD`).
/// 3. Live SEC submissions + companyfacts (`SecTextMode::IndexOnly`) with
///    post-enrichment SIC-6770 SPAC & `20-F`/`40-F` exclusion.
/// 4. Live Alpaca batch bars, splits, and monthly history across retained tickers.
pub fn acquire_full_us_live_staged(
    config: &FullUsLiveConfig<'_>,
    policy: &Policy,
    staging: Option<&mut StagingStore>,
) -> Result<FullUsLiveOutput> {
    validate_date(config.as_of)?;
    validate_timestamp(config.captured_at)?;
    validate_hash(config.policy_hash)?;
    policy.validate()?;
    policy.validate_filter4()?;
    let bulk_store = match config.sec_bulk_db {
        Some(path) if path.exists() => Some(sec_bulk::SecBulkStore::open(path)?),
        _ => None,
    };
    let bulk_metadata = match &bulk_store {
        Some(store) => store.load_cik_metadata()?,
        None => std::collections::BTreeMap::new(),
    };
    let mut provider = Provider::live_free(policy);
    if let Some(stage) = staging.as_deref() {
        provider.use_filing_cache(filing_cache::FilingCache::open(stage.archive_root())?);
    }
    let mut collector = Collector::new(policy.data.max_attempts, staging);
    let mut discovery = us_universe::collect_full_us_with_metadata(
        config.as_of,
        &config.universe_filter,
        &bulk_metadata,
        &mut provider,
        &mut collector,
    )?;
    let options = RefreshOptions {
        as_of: config.as_of.into(),
        captured_at: config.captured_at.into(),
        fixture: None,
        etf_holdings: None,
        sec_text: SecTextMode::IndexOnly,
    };
    let (issuers, securities, provisional_ids) =
        build_full_us_entities(&mut discovery, config.max_tickers);
    for issuer_id in &provisional_ids {
        add_gap(
            &mut collector.gaps,
            Some(issuer_id),
            Dataset::Profile,
            "provisional_issuer_identity",
            "no unambiguous SEC CIK match; issuer identity is provisional and never inferred from a company name",
        )?;
    }
    let mut first_ticker_by_issuer: std::collections::BTreeMap<String, String> =
        std::collections::BTreeMap::new();
    for security in &securities {
        first_ticker_by_issuer
            .entry(security.issuer_id.clone())
            .or_insert_with(|| security.ticker.clone());
    }
    let mut issuer_work = issuers
        .into_iter()
        .map(|issuer| {
            let representative = first_ticker_by_issuer
                .get(&issuer.id)
                .cloned()
                .unwrap_or_default();
            (
                issuer.id.clone(),
                entities::IssuerWork::new(issuer, representative),
            )
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    let mut unhydrated_work = match &bulk_store {
        Some(store) => {
            hydrate_from_sec_bulk(store, &options, policy, &mut collector, &mut issuer_work)?
        }
        None => std::mem::take(&mut issuer_work),
    };
    let mut security_work: Vec<entities::SecurityWork> = securities
        .into_iter()
        .map(entities::SecurityWork::new)
        .collect();
    let macro_series = if let (Some(mut prices_provider), Some(mut macro_provider)) =
        (provider.worker(), provider.worker())
    {
        let (prices, macro_data, sec) = std::thread::scope(|scope| {
            let securities_slice = security_work.as_mut_slice();
            let options_ref = &options;
            let prices = std::thread::Builder::new()
                .name("alpaca".into())
                .spawn_scoped(scope, move || {
                    let mut evidence = Collector::new(policy.data.max_attempts, None);
                    let result = free::acquire_market_data(
                        options_ref,
                        policy,
                        &mut prices_provider,
                        &mut evidence,
                        securities_slice,
                    );
                    (evidence, result)
                });
            let shiller_endpoint = config.shiller_endpoint;
            let as_of = config.as_of;
            let macro_data = std::thread::Builder::new()
                .name("macro".into())
                .spawn_scoped(scope, move || {
                    let mut evidence = Collector::new(policy.data.max_attempts, None);
                    let result = enrich::free_macro_series(
                        options_ref,
                        policy,
                        &mut macro_provider,
                        &mut evidence,
                    )
                    .and_then(|mut series| {
                        let shiller = collect_macro_valuation_series(
                            Some(shiller_endpoint),
                            None,
                            as_of,
                            &mut macro_provider,
                            &mut evidence,
                        )?;
                        series.extend(shiller);
                        Ok(series)
                    });
                    (evidence, result)
                });
            let sec = enrich::free_entities(
                &options,
                policy,
                &mut provider,
                &mut collector,
                &mut unhydrated_work,
            );
            (parallel::join(prices), parallel::join(macro_data), sec)
        });
        let (price_evidence, price_result) = prices?;
        let (macro_evidence, macro_result) = macro_data?;
        collector.merge(price_evidence)?;
        collector.merge(macro_evidence)?;
        sec.and(price_result).and(macro_result)?
    } else {
        let mut series =
            enrich::free_macro_series(&options, policy, &mut provider, &mut collector)?;
        let shiller = collect_macro_valuation_series(
            Some(config.shiller_endpoint),
            None,
            config.as_of,
            &mut provider,
            &mut collector,
        )?;
        series.extend(shiller);
        enrich::free_entities(
            &options,
            policy,
            &mut provider,
            &mut collector,
            &mut unhydrated_work,
        )?;
        free::acquire_market_data(
            &options,
            policy,
            &mut provider,
            &mut collector,
            &mut security_work,
        )?;
        series
    };
    let macro_summary = macro_valuation::evaluate_macro_triggers(
        &macro_series,
        config.as_of,
        &policy.filter4,
        policy.data.oldest_price_trading_days,
        90,
    )?;
    issuer_work.extend(unhydrated_work);
    let mut excluded_issuer_ids = std::collections::BTreeSet::new();
    let mut post_enrichment_excluded = 0_usize;
    for (issuer_id, work) in &issuer_work {
        if let Some(reason) =
            us_universe::post_enrichment_exclusion_reason(&work.issuer, &config.universe_filter)
        {
            excluded_issuer_ids.insert(issuer_id.clone());
            post_enrichment_excluded = post_enrichment_excluded.saturating_add(1);
            let exclusion = crate::model::ExcludedSponsorPosition {
                row_id: format!("sec_post:{issuer_id}"),
                ticker: Some(work.representative.clone()),
                name: work.issuer.name.clone(),
                reason: reason.into(),
            };
            discovery.excluded.push(exclusion.clone());
            discovery.universe.non_equity_positions.push(exclusion);
            for sibling in security_work.iter().filter(|candidate| {
                candidate.security.issuer_id == *issuer_id
                    && candidate.security.ticker != work.representative
            }) {
                let sibling_exclusion = crate::model::ExcludedSponsorPosition {
                    row_id: format!("sec_post:{issuer_id}:{}", sibling.security.ticker),
                    ticker: Some(sibling.security.ticker.clone()),
                    name: work.issuer.name.clone(),
                    reason: reason.into(),
                };
                discovery.excluded.push(sibling_exclusion.clone());
                discovery
                    .universe
                    .non_equity_positions
                    .push(sibling_exclusion);
            }
        }
    }
    issuer_work.retain(|id, _| !excluded_issuer_ids.contains(id));
    security_work.retain(|work| !excluded_issuer_ids.contains(&work.security.issuer_id));
    let requested_tickers = security_work.len();
    let mut issuers: Vec<crate::model::Issuer> =
        issuer_work.into_values().map(|work| work.issuer).collect();
    let securities: Vec<crate::model::Security> = security_work
        .into_iter()
        .map(|work| work.security)
        .collect();
    issuers.sort_by(|left, right| left.id.cmp(&right.id));
    let priced_tickers = securities
        .iter()
        .filter(|security| security.price.amount().is_some())
        .count();
    collector.gaps.sort();
    collector.gaps.dedup();
    let snapshot = Snapshot {
        schema_version: SCHEMA_VERSION,
        producer_version: crate::ENGINE_VERSION.into(),
        as_of: config.as_of.into(),
        captured_at: config.captured_at.into(),
        mode: SnapshotMode::Live,
        policy_hash: config.policy_hash.into(),
        derived_from_snapshot: None,
        universe: discovery.universe.clone(),
        issuers,
        securities,
        macro_series,
        payloads: collector.references,
        attempts: collector.attempts,
        gaps: collector.gaps,
        financial_basis: Some(crate::model::FinancialBasis::SecCompanyFacts),
    };
    Ok(FullUsLiveOutput {
        snapshot,
        discovery,
        macro_summary,
        priced_tickers,
        requested_tickers,
        post_enrichment_excluded,
    })
}

fn build_full_us_entities(
    discovery: &mut us_universe::UsUniverseDiscovery,
    max_tickers: usize,
) -> (
    Vec<crate::model::Issuer>,
    Vec<crate::model::Security>,
    Vec<String>,
) {
    let cap = max_tickers.min(MAX_SECURITIES);
    let mut issuers = Vec::new();
    let mut securities = Vec::new();
    let mut provisional_ids = Vec::new();
    let mut seen_issuers = std::collections::BTreeSet::new();
    for entry in &discovery.listings {
        if !alpaca_symbol_is_valid(&entry.ticker) {
            discovery
                .universe
                .non_equity_positions
                .push(crate::model::ExcludedSponsorPosition {
                    row_id: format!("alpaca_symbol:{}", entry.ticker),
                    ticker: Some(entry.ticker.clone()),
                    name: entry.name.clone(),
                    reason: "ticker contains characters unsupported by Alpaca batch market queries"
                        .into(),
                });
            continue;
        }
        let issuer_id = match &entry.cik {
            Some(cik) => format!("cik:{cik}"),
            None => format!("provisional:{}", entry.ticker),
        };
        // `max_tickers` bounds distinct issuers so multi-class share classes of
        // an admitted issuer are never split across the cutoff.
        if (!seen_issuers.contains(&issuer_id) && seen_issuers.len() >= cap)
            || securities.len() >= MAX_SECURITIES
        {
            discovery
                .universe
                .non_equity_positions
                .push(crate::model::ExcludedSponsorPosition {
                    row_id: format!("universe_cap:{}", entry.ticker),
                    ticker: Some(entry.ticker.clone()),
                    name: entry.name.clone(),
                    reason: format!("exceeds full-US entity cap ({cap})"),
                });
            continue;
        }
        if seen_issuers.insert(issuer_id.clone()) {
            if entry.cik.is_none() {
                provisional_ids.push(issuer_id.clone());
            }
            issuers.push(crate::model::Issuer {
                id: issuer_id.clone(),
                cik: entry.cik.clone(),
                cik_provenance: None,
                name: entry.name.clone(),
                sector: None,
                industry: entry.sic_code.map(|sic| format!("SIC {sic:04}")),
                annuals: Vec::new(),
                sec_annuals: Vec::new(),
                filings: Vec::new(),
                filing_history_complete: None,
            });
        }
        securities.push(crate::model::Security {
            ticker: entry.ticker.clone(),
            issuer_id,
            exchange: Some(entry.exchange.clone()),
            price: crate::model::Observation::Missing {
                reason: "not yet fetched".into(),
            },
            price_date: None,
            splits: Vec::new(),
            split_history_coverage: None,
            share_basis: None,
            share_basis_override: None,
            price_history: None,
        });
    }
    (issuers, securities, provisional_ids)
}

fn hydrate_from_sec_bulk(
    bulk_store: &sec_bulk::SecBulkStore,
    options: &RefreshOptions,
    policy: &Policy,
    collector: &mut Collector<'_>,
    issuer_work: &mut std::collections::BTreeMap<String, entities::IssuerWork>,
) -> Result<std::collections::BTreeMap<String, entities::IssuerWork>> {
    let history_years = u32::try_from(policy.data.target_annual_years)
        .map_err(|_| Error::Limit("annual filing history range".into()))?
        .saturating_add(2)
        .max(policy.quality.restatement_years);
    let history_days = i64::from(history_years)
        .checked_mul(366)
        .ok_or_else(|| Error::Limit("SEC filing-history range".into()))?;
    let format = time::format_description::parse_borrowed::<2>("[year]-[month]-[day]")
        .map_err(|_| Error::Invalid("ISO date format".into()))?;
    let as_of_date = time::Date::parse(&options.as_of, &format)
        .map_err(|_| Error::Invalid(format!("invalid as_of date {}", options.as_of)))?;
    let history_start = as_of_date
        .checked_sub(time::Duration::days(history_days))
        .ok_or_else(|| Error::Limit("SEC filing-history start underflow".into()))?
        .format(&format)
        .map_err(|_| Error::Invalid("ISO date formatting".into()))?;

    let mut unhydrated = std::collections::BTreeMap::new();
    let all_keys: Vec<String> = issuer_work.keys().cloned().collect();
    for key in all_keys {
        let Some(mut work) = issuer_work.remove(&key) else {
            continue;
        };
        let Some(cik) = work.issuer.cik.clone() else {
            unhydrated.insert(key, work);
            continue;
        };
        let Some(bulk_issuer) = bulk_store.issuer(&cik)? else {
            unhydrated.insert(key, work);
            continue;
        };
        if let Some(industry) = format_bulk_sic_industry(&bulk_issuer) {
            work.issuer.industry = Some(industry);
        }
        let mut filings = filter_bulk_filings(
            bulk_store.filings_for_cik(&cik)?,
            &history_start,
            &options.as_of,
        );
        let history_complete = filings.len() <= crate::store::MAX_FILINGS;
        if !history_complete {
            filings.sort_by(|a, b| {
                b.filing_date
                    .cmp(&a.filing_date)
                    .then_with(|| b.accession.cmp(&a.accession))
            });
            filings.truncate(crate::store::MAX_FILINGS);
            filings.sort();
        }
        work.issuer.filings = filings;
        work.issuer.filing_history_complete = Some(history_complete);
        if !history_complete {
            add_gap(
                &mut collector.gaps,
                Some(&work.issuer.id),
                Dataset::SecSubmissions,
                "sec_filing_history_incomplete",
                format!(
                    "SEC bulk submissions hold more than {} filings in the history window; the oldest were dropped, so continuous coverage from {history_start} through as_of is not established",
                    crate::store::MAX_FILINGS
                ),
            )?;
        }

        let Some(payload) = bulk_store.reconstruct_companyfacts_payload(
            &cik,
            &work.issuer.id,
            &options.captured_at,
        )?
        else {
            unhydrated.insert(key, work);
            continue;
        };
        match companyfacts::map_companyfacts_annual_with_documents(
            &payload,
            &cik,
            &work.issuer.filings,
            &[],
            &options.as_of,
        ) {
            Ok(mapped) => {
                collector.record_preloaded(
                    payload,
                    "SEC Company Facts hydrated from local bulk SQLite store",
                )?;
                work.issuer.sec_annuals = mapped.sec_annuals;
                enrich::record_critical_mapping_gaps(
                    &mut collector.gaps,
                    &work.issuer.id,
                    mapped.gaps,
                )?;
                add_gap(
                    &mut collector.gaps,
                    Some(&work.issuer.id),
                    Dataset::SecCompanyFacts,
                    "sec_financials_not_independently_reconciled",
                    "SEC-derived annual facts are the sole financial source in free/bulk mode; comparison against the same SEC payload is not an independent check",
                )?;
                enrich::annual_history_gaps(&work.issuer, policy, &mut collector.gaps)?;
                issuer_work.insert(key, work);
            }
            Err(_) => {
                unhydrated.insert(key, work);
            }
        }
    }
    Ok(unhydrated)
}

fn format_bulk_sic_industry(record: &sec_bulk::BulkIssuerRecord) -> Option<String> {
    let sic = record.sic.as_deref()?.trim();
    if sic.len() != 4 || !sic.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    match record
        .sic_description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(desc) => Some(format!("SIC {sic} {desc}")),
        None => Some(format!("SIC {sic}")),
    }
}

fn filter_bulk_filings(
    filings: Vec<crate::model::FilingEvidence>,
    history_start: &str,
    as_of: &str,
) -> Vec<crate::model::FilingEvidence> {
    let mut kept: Vec<crate::model::FilingEvidence> = filings
        .into_iter()
        .filter(|filing| {
            filing.filing_date.as_str() >= history_start
                && filing.filing_date.as_str() <= as_of
                && !filing.primary_document.trim().is_empty()
                && filing.form.len() <= 32
                && !(matches!(
                    filing.form.as_str(),
                    "10-K"
                        | "10-K/A"
                        | "10-KT"
                        | "10-KT/A"
                        | "20-F"
                        | "20-F/A"
                        | "40-F"
                        | "40-F/A"
                        | "10-Q"
                        | "10-Q/A"
                ) && filing
                    .report_date
                    .as_deref()
                    .is_some_and(|rd| rd > filing.filing_date.as_str()))
        })
        .collect();
    kept.sort();
    kept.dedup_by(|left, right| left.accession == right.accession);
    kept
}

/// Alpaca accepts only `[A-Z0-9.-]` symbols of at most 20 bytes; anything else
/// would abort an entire 100-symbol batch, so it is excluded up front.
fn alpaca_symbol_is_valid(symbol: &str) -> bool {
    !symbol.is_empty()
        && symbol.len() <= 20
        && symbol.bytes().all(|byte| {
            byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'.' || byte == b'-'
        })
}
