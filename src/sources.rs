//! Snapshot acquisition shell. This is the only module that constructs HTTP clients.
//! It collects current reported figures; it does not reconstruct historical vintages.

mod collect;
mod enrich;
mod entities;
mod fmp;
mod fred;
mod parse;
mod sec;
mod transport;
mod universe;

use std::path::PathBuf;

use crate::error::{Error, Result};
use crate::model::{
    Dataset, FailedRefresh, SCHEMA_VERSION, Snapshot, SnapshotDraft, SnapshotMode, validate_date,
    validate_hash, validate_timestamp,
};
use crate::policy::Policy;

use collect::Collector;
use parse::add_gap;
use transport::{Provider, Request, Service};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SecTextMode {
    Fetch,
    IndexOnly,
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
    validate_date(&options.as_of)?;
    validate_timestamp(&options.captured_at)?;
    validate_hash(policy_hash)?;
    policy.validate()?;
    let mut provider = match &options.fixture {
        Some(path) => Provider::fixture(path)?,
        None => Provider::live(policy),
    };
    let mut collector = Collector::new(policy.data.max_attempts);
    let result = acquire(options, policy, policy_hash, &mut provider, &mut collector);
    match result {
        Ok(mut snapshot) => {
            snapshot.payloads = collector
                .payloads
                .iter()
                .map(|payload| payload.reference.clone())
                .collect();
            snapshot.attempts = collector.attempts;
            snapshot.gaps = collector.gaps;
            Ok(SnapshotDraft {
                snapshot,
                payloads: collector.payloads,
            })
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
    let membership = universe::collect(options, provider, collector)?;
    let mut entities = entities::collect(membership.members, provider, collector)?;
    enrich::entities(options, policy, provider, collector, &mut entities)?;
    let mut macro_series = enrich::macro_series(options, policy, provider, collector)?;
    add_gap(
        &mut collector.gaps,
        None,
        Dataset::Income,
        "point_in_time_history_not_supported",
        "feed figures are current reported/restated observations; as_of filters periods and prices, not historical information availability",
    )?;
    add_gap(
        &mut collector.gaps,
        None,
        Dataset::SecSubmissions,
        "sec_fact_reconciliation_not_implemented",
        "SEC companyfacts reconciliation is a later stage; retained feed numbers are not independently reconciled filing facts",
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
