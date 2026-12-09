//! Reuse accession-specific primary documents from the latest live snapshot.
//! SEC indexes and Company Facts are mutable and always fetched normally.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::model::{AttemptState, Dataset, PayloadRef, Snapshot};
use crate::store::{Store, read_archived_payload};

use super::transport::{Received, Request, Service};

pub(super) struct FilingCache {
    archive: PathBuf,
    filings: BTreeMap<(String, Dataset, Option<String>), PayloadRef>,
}

impl FilingCache {
    pub(super) fn open(archive: &Path) -> Result<Self> {
        let store = Store::open_read_only(archive)?;
        let filings = match store.latest_live_snapshot()? {
            Some(id) => Self::index(store.verify_manifest(&id)?),
            None => BTreeMap::new(),
        };
        Ok(Self {
            archive: archive.to_owned(),
            filings,
        })
    }

    fn index(snapshot: Snapshot) -> BTreeMap<(String, Dataset, Option<String>), PayloadRef> {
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
        snapshot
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
            .fold(
                BTreeMap::<(String, Dataset, Option<String>), PayloadRef>::new(),
                |mut index, receipt| {
                    let key = (
                        receipt.source.clone(),
                        receipt.dataset.clone(),
                        receipt.subject.clone(),
                    );
                    if index
                        .get(&key)
                        .is_none_or(|prior| prior.retrieved_at < receipt.retrieved_at)
                    {
                        index.insert(key, receipt);
                    }
                    index
                },
            )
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
}
