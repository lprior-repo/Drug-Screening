//! Reuse accession-specific primary documents from the latest live snapshot.
//! SEC indexes and Company Facts are mutable and always fetched normally.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::model::{AttemptState, Dataset, PayloadRef, Snapshot};
use crate::store::{Store, read_archived_payload};

use super::transport::{Received, Request, Service};

type FilingIndex = BTreeMap<(String, Dataset, Option<String>), PayloadRef>;

pub(super) struct FilingCache {
    archive: PathBuf,
    filings: FilingIndex,
}

impl FilingCache {
    pub(super) fn open(archive: &Path) -> Result<Self> {
        let store = Store::open_read_only(archive)?;
        let filings = match store.latest_live_snapshot()? {
            Some(id) => Self::index(store.verify_manifest(&id)?)?,
            None => BTreeMap::new(),
        };
        Ok(Self {
            archive: archive.to_owned(),
            filings,
        })
    }

    fn index(snapshot: Snapshot) -> Result<FilingIndex> {
        let successful = snapshot
            .attempts
            .iter()
            .filter(|attempt| attempt.state == AttemptState::Success)
            .filter_map(|attempt| {
                Some((
                    attempt.source.as_str(),
                    attempt.subject.as_deref(),
                    &attempt.dataset,
                    attempt.payload_hash.as_deref()?,
                ))
            })
            .collect::<BTreeSet<_>>();
        let mut index = BTreeMap::<(String, Dataset, Option<String>), PayloadRef>::new();
        for receipt in snapshot
            .payloads
            .into_iter()
            .filter(|receipt| {
                receipt.bytes != 0 && is_primary_filing(&receipt.dataset, &receipt.source)
            })
            .filter(|receipt| {
                successful.contains(&(
                    receipt.source.as_str(),
                    receipt.subject.as_deref(),
                    &receipt.dataset,
                    receipt.hash.as_str(),
                ))
            })
        {
            let key = (
                receipt.source.clone(),
                receipt.dataset.clone(),
                receipt.subject.clone(),
            );
            let replace = match index.get(&key) {
                None => true,
                Some(prior) => {
                    parse_rfc3339(&prior.retrieved_at)? < parse_rfc3339(&receipt.retrieved_at)?
                }
            };
            if replace {
                index.insert(key, receipt);
            }
        }
        Ok(index)
    }

    pub(super) fn find(&self, request: &Request) -> Result<Option<Received>> {
        if request.service != Service::Sec
            || !request.query.is_empty()
            || !request.endpoint.starts_with("Archives/edgar/data/")
        {
            return Ok(None);
        }
        let key = (
            request.source(false),
            request.dataset.clone(),
            request.subject.clone(),
        );
        let Some(entry) = self.filings.get(&key) else {
            return Ok(None);
        };
        let bytes = read_archived_payload(&self.archive, &entry.hash)?;
        if u64::try_from(bytes.len()).ok() != Some(entry.bytes) {
            return Err(Error::Integrity(
                "cached SEC filing size differs from its receipt".into(),
            ));
        }
        Ok(Some(Received {
            bytes,
            retrieved_at: entry.retrieved_at.clone(),
        }))
    }
}

fn parse_rfc3339(value: &str) -> Result<time::OffsetDateTime> {
    time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339).map_err(
        |_| {
            Error::Integrity(format!(
                "cached SEC filing receipt has invalid timestamp {value}"
            ))
        },
    )
}

fn is_primary_filing(dataset: &Dataset, source: &str) -> bool {
    matches!(
        dataset,
        Dataset::AnnualReport
            | Dataset::Proxy
            | Dataset::AnnualReportAmendment
            | Dataset::QuarterlyReport
    ) && source.starts_with("sec/Archives/edgar/data/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::RawPayload;

    #[test]
    fn reuses_exact_filing_with_original_time_and_checks_hash() -> Result<()> {
        let root = tempfile::tempdir()?;
        let payloads = root.path().join("payloads");
        std::fs::create_dir(&payloads)?;
        let endpoint = "Archives/edgar/data/123/000000012326000001/annual.htm";
        let original = RawPayload::new(
            &format!("sec/{endpoint}"),
            Dataset::AnnualReport,
            Some("cik:0000000123".into()),
            "2026-12-01T00:00:00Z",
            b"<html>annual filing</html>".to_vec(),
        )?;
        let path = payloads.join(&original.reference.hash);
        std::fs::write(&path, &original.bytes)?;
        let cache = FilingCache {
            archive: root.path().to_owned(),
            filings: BTreeMap::from([(
                (
                    original.reference.source.clone(),
                    original.reference.dataset.clone(),
                    original.reference.subject.clone(),
                ),
                original.reference.clone(),
            )]),
        };
        let mut request = Request {
            dataset: Dataset::AnnualReport,
            subject: original.reference.subject.clone(),
            service: Service::Sec,
            endpoint: endpoint.into(),
            query: Vec::new(),
        };
        let hit = cache
            .find(&request)?
            .ok_or_else(|| Error::Integrity("cache miss".into()))?;
        assert_eq!(hit.bytes, original.bytes);
        assert_eq!(hit.retrieved_at, original.reference.retrieved_at);

        request.subject = Some("cik:0000000124".into());
        assert!(cache.find(&request)?.is_none());
        request.subject = original.reference.subject;
        request.dataset = Dataset::Proxy;
        assert!(cache.find(&request)?.is_none());
        request.dataset = Dataset::AnnualReport;
        request.query.push(("key", "value".into()));
        assert!(cache.find(&request)?.is_none());

        request.query.clear();
        std::fs::write(&path, b"changed body")?;
        assert!(matches!(cache.find(&request), Err(Error::Integrity(_))));
        Ok(())
    }

    #[test]
    fn index_keeps_distinct_entries_when_source_url_is_shared_across_dataset_or_subject()
    -> Result<()> {
        let root = tempfile::tempdir()?;
        let payloads = root.path().join("payloads");
        std::fs::create_dir(&payloads)?;
        let endpoint = "Archives/edgar/data/123/000000012326000001/shared.htm";
        let source = format!("sec/{endpoint}");
        let p1 = RawPayload::new(
            &source,
            Dataset::AnnualReport,
            Some("cik:0000000123".into()),
            "2026-12-01T00:00:00Z",
            b"<html>annual 123</html>".to_vec(),
        )?;
        let p2 = RawPayload::new(
            &source,
            Dataset::Proxy,
            Some("cik:0000000123".into()),
            "2026-12-02T00:00:00Z",
            b"<html>proxy 123</html>".to_vec(),
        )?;
        let p3 = RawPayload::new(
            &source,
            Dataset::AnnualReport,
            Some("cik:0000000456".into()),
            "2026-12-03T00:00:00Z",
            b"<html>annual 456</html>".to_vec(),
        )?;
        for p in [&p1, &p2, &p3] {
            std::fs::write(payloads.join(&p.reference.hash), &p.bytes)?;
        }
        let make_attempt = |p: &RawPayload| crate::model::FetchAttempt {
            source: p.reference.source.clone(),
            dataset: p.reference.dataset.clone(),
            subject: p.reference.subject.clone(),
            state: AttemptState::Success,
            payload_hash: Some(p.reference.hash.clone()),
            detail: "ok".into(),
        };
        let snapshot = Snapshot {
            schema_version: crate::model::SCHEMA_VERSION,
            producer_version: crate::ENGINE_VERSION.into(),
            as_of: "2026-12-04".into(),
            captured_at: "2026-12-04T00:00:00Z".into(),
            mode: crate::model::SnapshotMode::Live,
            policy_hash: "0".repeat(64),
            derived_from_snapshot: None,
            universe: crate::model::Universe {
                source: "test".into(),
                membership_complete: true,
                cross_check: "none".into(),
                etf_only: Vec::new(),
                feed_only: Vec::new(),
                sponsor_position_count: None,
                non_equity_positions: Vec::new(),
            },
            issuers: Vec::new(),
            securities: Vec::new(),
            macro_series: Vec::new(),
            payloads: vec![
                p1.reference.clone(),
                p2.reference.clone(),
                p3.reference.clone(),
            ],
            attempts: vec![make_attempt(&p1), make_attempt(&p2), make_attempt(&p3)],
            gaps: Vec::new(),
            financial_basis: None,
        };
        let cache = FilingCache {
            archive: root.path().to_owned(),
            filings: FilingCache::index(snapshot)?,
        };
        assert_eq!(cache.filings.len(), 3);
        for expected in [&p1, &p2, &p3] {
            let req = Request {
                dataset: expected.reference.dataset.clone(),
                subject: expected.reference.subject.clone(),
                service: Service::Sec,
                endpoint: endpoint.into(),
                query: Vec::new(),
            };
            let hit = cache
                .find(&req)?
                .ok_or_else(|| Error::Integrity("expected cache hit".into()))?;
            assert_eq!(hit.bytes, expected.bytes);
        }
        Ok(())
    }

    #[test]
    fn index_orders_retrieved_at_by_rfc3339_instant_not_lexicographic_string() -> Result<()> {
        let endpoint = "Archives/edgar/data/123/000000012326000001/subsec.htm";
        let source = format!("sec/{endpoint}");
        let older_whole_second = RawPayload::new(
            &source,
            Dataset::AnnualReport,
            Some("cik:0000000123".into()),
            "2026-12-03T12:00:00Z",
            b"<html>older</html>".to_vec(),
        )?;
        let newer_subsecond = RawPayload::new(
            &source,
            Dataset::AnnualReport,
            Some("cik:0000000123".into()),
            "2026-12-03T12:00:00.123456789Z",
            b"<html>newer subsecond</html>".to_vec(),
        )?;
        let newest_offset = RawPayload::new(
            &source,
            Dataset::AnnualReport,
            Some("cik:0000000123".into()),
            "2026-12-03T11:00:00-05:00",
            b"<html>newest offset (16:00Z)</html>".to_vec(),
        )?;
        let make_attempt = |p: &RawPayload| crate::model::FetchAttempt {
            source: p.reference.source.clone(),
            dataset: p.reference.dataset.clone(),
            subject: p.reference.subject.clone(),
            state: AttemptState::Success,
            payload_hash: Some(p.reference.hash.clone()),
            detail: "ok".into(),
        };
        let make_snap = |payloads: Vec<&RawPayload>| Snapshot {
            schema_version: crate::model::SCHEMA_VERSION,
            producer_version: crate::ENGINE_VERSION.into(),
            as_of: "2026-12-04".into(),
            captured_at: "2026-12-04T00:00:00Z".into(),
            mode: crate::model::SnapshotMode::Live,
            policy_hash: "0".repeat(64),
            derived_from_snapshot: None,
            universe: crate::model::Universe {
                source: "test".into(),
                membership_complete: true,
                cross_check: "none".into(),
                etf_only: Vec::new(),
                feed_only: Vec::new(),
                sponsor_position_count: None,
                non_equity_positions: Vec::new(),
            },
            issuers: Vec::new(),
            securities: Vec::new(),
            macro_series: Vec::new(),
            payloads: payloads.iter().map(|p| p.reference.clone()).collect(),
            attempts: payloads.iter().map(|p| make_attempt(p)).collect(),
            gaps: Vec::new(),
            financial_basis: None,
        };
        let key = (
            source.clone(),
            Dataset::AnnualReport,
            Some("cik:0000000123".into()),
        );
        let subsec_index =
            FilingCache::index(make_snap(vec![&older_whole_second, &newer_subsecond]))?;
        assert_eq!(
            subsec_index.get(&key).map(|r| r.hash.as_str()),
            Some(newer_subsecond.reference.hash.as_str())
        );
        let offset_index = FilingCache::index(make_snap(vec![
            &newer_subsecond,
            &newest_offset,
            &older_whole_second,
        ]))?;
        assert_eq!(
            offset_index.get(&key).map(|r| r.hash.as_str()),
            Some(newest_offset.reference.hash.as_str())
        );
        Ok(())
    }
}
