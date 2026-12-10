use std::fs::File;
use std::path::Path;

use crate::error::{Error, Result};
use crate::model::{
    AttemptState, FetchAttempt, Gap, MAX_PAYLOAD_BYTES, MAX_PAYLOADS, MAX_SNAPSHOT_PAYLOAD_BYTES,
    PayloadRef, RawPayload,
};
use crate::store::StagingStore;

use super::DurableRequestControl;
use super::parse::add_gap;
use super::transport::{Delivery, Provider, ReadState, Received, Request, Retry, read_bounded};

const MAX_ATTEMPTS_RECORDED: usize = MAX_PAYLOADS.saturating_mul(3);
const MAX_STAGED_CAPTURE_BYTES: u64 = 64 * 1024 * 1024 * 1024;
// Publication appends the exact policy bytes (policy loader caps them at256KiB).
// Leave room for that attribution and one entire bounded response before I/O.
const POLICY_RESERVE_BYTES: u64 = 256 * 1024;

pub(super) struct Collector<'a> {
    pub payloads: Vec<RawPayload>,
    pub references: Vec<PayloadRef>,
    batch_attributions: Vec<(PayloadRef, PayloadRef)>,
    current: Option<(usize, RawPayload)>,
    pub attempts: Vec<FetchAttempt>,
    pub gaps: Vec<Gap>,
    bytes: u64,
    max_attempts: u32,
    staging: Option<&'a mut StagingStore>,
}

impl<'a> Collector<'a> {
    pub fn new(max_attempts: u32, staging: Option<&'a mut StagingStore>) -> Self {
        Self {
            payloads: Vec::new(),
            references: Vec::new(),
            batch_attributions: Vec::new(),
            current: None,
            attempts: Vec::new(),
            gaps: Vec::new(),
            bytes: 0,
            max_attempts,
            staging,
        }
    }

    pub fn fetch(&mut self, provider: &mut Provider, request: &Request) -> Result<Option<usize>> {
        self.fetch_inner(provider, request, None)
    }

    pub fn fetch_controlled(
        &mut self,
        provider: &mut Provider,
        request: &Request,
        control: &mut dyn DurableRequestControl,
    ) -> Result<Option<usize>> {
        self.fetch_inner(provider, request, Some(control))
    }

    fn fetch_inner(
        &mut self,
        provider: &mut Provider,
        request: &Request,
        control: Option<&mut dyn DurableRequestControl>,
    ) -> Result<Option<usize>> {
        if self.max_attempts == 0 || self.max_attempts > 3 {
            return Err(Error::Invalid("max_attempts must be within 1..=3".into()));
        }
        let source = request.source(provider.synthetic());
        let mut control = control;
        for attempt in 1..=3_u32 {
            if attempt > self.max_attempts {
                break;
            }
            self.preflight()?;
            let delivery = match control.as_deref_mut() {
                Some(control) => provider.fetch_controlled(request, control)?,
                None => provider.fetch(request)?,
            };
            match delivery {
                Delivery::Cached(body) => {
                    let index = self.keep(request, &source, body)?;
                    let hash = self.payload(index)?.reference.hash.clone();
                    self.attempt(
                        request,
                        &source,
                        AttemptState::Success,
                        Some(hash),
                        "SEC filing cache hit; original retrieval retained".into(),
                    )?;
                    return Ok(Some(index));
                }
                Delivery::Received { body, status } => {
                    let index = self.keep(request, &source, body)?;
                    let hash = self.payload(index)?.reference.hash.clone();
                    self.attempt(request, &source, AttemptState::Success, Some(hash), format!("HTTP {status}; bounded response received on attempt {attempt}; content validation follows"))?;
                    return Ok(Some(index));
                }
                Delivery::NotConfigured { detail } => {
                    self.attempt(
                        request,
                        &source,
                        AttemptState::NotConfigured,
                        None,
                        detail.clone(),
                    )?;
                    let code = if provider.synthetic() {
                        "missing_fixture_payload"
                    } else {
                        "missing_credential"
                    };
                    add_gap(
                        &mut self.gaps,
                        request.subject.as_deref(),
                        request.dataset.clone(),
                        code,
                        detail,
                    )?;
                    return Ok(None);
                }
                Delivery::Throttled { detail } => {
                    self.attempt(request, &source, AttemptState::Failed, None, detail.clone())?;
                    add_gap(
                        &mut self.gaps,
                        request.subject.as_deref(),
                        request.dataset.clone(),
                        "provider_throttled",
                        detail,
                    )?;
                    return Ok(None);
                }
                Delivery::Failed {
                    body,
                    code,
                    detail,
                    retry,
                } => {
                    let hash = self.keep_optional(request, &source, body)?;
                    self.attempt(
                        request,
                        &source,
                        AttemptState::Failed,
                        hash,
                        format!("attempt {attempt}: {detail}"),
                    )?;
                    if retry == Retry::Stop || attempt == self.max_attempts {
                        add_gap(
                            &mut self.gaps,
                            request.subject.as_deref(),
                            request.dataset.clone(),
                            code,
                            detail,
                        )?;
                        return Ok(None);
                    }
                }
            }
        }
        Err(Error::Invalid(
            "HTTP attempt configuration outside 1–3".into(),
        ))
    }

    pub fn local(
        &mut self,
        request: &Request,
        path: &Path,
        captured_at: &str,
        synthetic: bool,
    ) -> Result<Option<usize>> {
        self.preflight()?;
        let source = request.source(synthetic);
        let file = match File::open(path) {
            Ok(file) => file,
            Err(_) => {
                let detail = "local ETF holdings file could not be opened";
                self.attempt(request, &source, AttemptState::Failed, None, detail.into())?;
                add_gap(
                    &mut self.gaps,
                    request.subject.as_deref(),
                    request.dataset.clone(),
                    "source_unavailable",
                    detail,
                )?;
                return Ok(None);
            }
        };
        let read = read_bounded(file, MAX_PAYLOAD_BYTES)?;
        let index = self.keep(
            request,
            &source,
            Received {
                bytes: read.bytes,
                retrieved_at: captured_at.into(),
            },
        )?;
        let hash = self.payload(index)?.reference.hash.clone();
        match read.state {
            ReadState::Complete => {
                self.attempt(
                    request,
                    &source,
                    AttemptState::Success,
                    Some(hash),
                    "bounded local holdings file received".into(),
                )?;
                Ok(Some(index))
            }
            ReadState::Truncated | ReadState::Interrupted => {
                let detail = "local holdings response exceeds limit or is interrupted; bounded prefix retained";
                self.attempt(
                    request,
                    &source,
                    AttemptState::Failed,
                    Some(hash),
                    detail.into(),
                )?;
                add_gap(
                    &mut self.gaps,
                    None,
                    request.dataset.clone(),
                    "incomplete_local_file",
                    detail,
                )?;
                Ok(None)
            }
        }
    }

    pub fn payload(&self, index: usize) -> Result<&RawPayload> {
        if let Some((current_index, payload)) = &self.current
            && *current_index == index
        {
            return Ok(payload);
        }
        self.payloads
            .get(index)
            .ok_or_else(|| Error::Integrity("received payload index absent".into()))
    }

    pub fn payload_and_gaps(&mut self, index: usize) -> Result<(&RawPayload, &mut Vec<Gap>)> {
        let payload = if let Some((current_index, payload)) = &self.current {
            if *current_index == index {
                Some(payload)
            } else {
                None
            }
        } else {
            None
        }
        .or_else(|| self.payloads.get(index))
        .ok_or_else(|| Error::Integrity("received payload index absent".into()))?;
        Ok((payload, &mut self.gaps))
    }

    /// Commit a completed worker's evidence in capture order.
    pub fn merge(&mut self, other: Collector<'_>) -> Result<()> {
        if other.staging.is_some() {
            return Err(Error::Invalid(
                "cannot merge a disk-staged worker collector".into(),
            ));
        }
        self.attempts
            .len()
            .checked_add(other.attempts.len())
            .filter(|count| *count < MAX_ATTEMPTS_RECORDED)
            .ok_or_else(|| Error::Limit("recorded fetch-attempt count".into()))?;
        self.gaps
            .len()
            .checked_add(other.gaps.len())
            .filter(|count| *count <= crate::model::MAX_GAPS)
            .ok_or_else(|| Error::Limit("recorded gap count".into()))?;
        let max_bytes = if self.staging.is_some() {
            MAX_STAGED_CAPTURE_BYTES
        } else {
            MAX_SNAPSHOT_PAYLOAD_BYTES
        };
        let added_refs = other
            .payloads
            .len()
            .checked_add(other.batch_attributions.len())
            .ok_or_else(|| Error::Limit("payload attribution count overflow".into()))?;
        let next_refs = self
            .references
            .len()
            .checked_add(added_refs)
            .ok_or_else(|| Error::Limit("payload attribution count overflow".into()))?;
        if next_refs > MAX_PAYLOADS {
            return Err(Error::Limit(format!(
                "refresh exceeds its aggregate byte bound or {MAX_PAYLOADS} payload attributions"
            )));
        }
        let added_bytes = other.payloads.iter().try_fold(0_u64, |acc, p| {
            acc.checked_add(p.reference.bytes)
                .ok_or_else(|| Error::Limit("aggregate payload bytes overflow".into()))
        })?;
        let next_bytes = self
            .bytes
            .checked_add(added_bytes)
            .ok_or_else(|| Error::Limit("aggregate payload bytes overflow".into()))?;
        if next_bytes > max_bytes {
            return Err(Error::Limit(format!(
                "refresh exceeds its aggregate byte bound or {MAX_PAYLOADS} payload attributions"
            )));
        }
        self.references
            .try_reserve(added_refs)
            .map_err(|_| Error::Limit("payload reference allocation".into()))?;
        if self.staging.is_none() {
            self.payloads
                .try_reserve(other.payloads.len())
                .map_err(|_| Error::Limit("payload attribution allocation".into()))?;
            self.batch_attributions
                .try_reserve(other.batch_attributions.len())
                .map_err(|_| Error::Limit("batch attribution allocation".into()))?;
        }
        self.attempts
            .try_reserve(other.attempts.len())
            .map_err(|_| Error::Limit("attempt allocation".into()))?;
        self.gaps
            .try_reserve(other.gaps.len())
            .map_err(|_| Error::Limit("gap allocation".into()))?;
        let initial_refs = self.references.len();
        let initial_payloads = self.payloads.len();
        let initial_batch_attrs = self.batch_attributions.len();
        let initial_bytes = self.bytes;
        let initial_current = self.current.clone();
        let replay = other
            .payloads
            .into_iter()
            .try_for_each(|payload| self.record_payload(payload).map(|_| ()))
            .and_then(|()| {
                for (batch_ref, subject_ref) in other.batch_attributions {
                    if let Some(stage) = self.staging.as_deref_mut() {
                        stage.attribute_batch_subject(&batch_ref, &subject_ref)?;
                    } else {
                        self.batch_attributions
                            .push((batch_ref, subject_ref.clone()));
                    }
                    self.references.push(subject_ref);
                }
                Ok(())
            });
        if let Err(error) = replay {
            self.references.truncate(initial_refs);
            self.payloads.truncate(initial_payloads);
            self.batch_attributions.truncate(initial_batch_attrs);
            self.bytes = initial_bytes;
            self.current = initial_current;
            return Err(error);
        }
        self.attempts.extend(other.attempts);
        self.gaps.extend(other.gaps);
        Ok(())
    }

    /// Records a symbol present in a parsed batch without another HTTP call
    /// and without duplicating batch bytes in memory or against byte ceilings.
    pub fn attribute_batch_subject(&mut self, batch: &RawPayload, ticker: &str) -> Result<()> {
        self.preflight()?;
        self.references
            .try_reserve(1)
            .map_err(|_| Error::Limit("batch payload reference allocation".into()))?;
        self.attempts
            .try_reserve(1)
            .map_err(|_| Error::Limit("batch attribution attempt allocation".into()))?;

        let mut reference = batch.reference.clone();
        reference.subject = Some(ticker.into());
        if let Some(stage) = self.staging.as_deref_mut() {
            stage.attribute_batch_subject(&batch.reference, &reference)?;
        } else {
            // Ensure the underlying batch bytes exist once (zero-copy for the
            // remaining 99 symbols in a 100-symbol batch).
            if !self
                .payloads
                .iter()
                .any(|existing| existing.reference.hash == batch.reference.hash)
            {
                self.payloads
                    .try_reserve(1)
                    .map_err(|_| Error::Limit("batch payload allocation".into()))?;
                self.bytes = self
                    .bytes
                    .checked_add(batch.reference.bytes)
                    .ok_or_else(|| Error::Limit("aggregate payload bytes overflow".into()))?;
                self.payloads.push(batch.clone());
            }
            self.batch_attributions
                .try_reserve(1)
                .map_err(|_| Error::Limit("batch attribution allocation".into()))?;
            self.batch_attributions
                .push((batch.reference.clone(), reference.clone()));
        }
        self.attempts.push(FetchAttempt {
            source: reference.source.clone(),
            dataset: reference.dataset.clone(),
            subject: reference.subject.clone(),
            state: AttemptState::Success,
            payload_hash: Some(reference.hash.clone()),
            detail: "Symbol observed in the archived batch response".into(),
        });
        self.references.push(reference);
        Ok(())
    }

    pub fn parse_gap(&mut self, request: &Request, error: &Error) -> Result<()> {
        let code = match error {
            Error::Source(detail) if detail.starts_with("provider error object") => {
                "entitlement_or_provider_error"
            }
            Error::Source(detail) if detail.starts_with("annual statement CIK") => {
                "issuer_identity_conflict"
            }
            _ => "parse_error",
        };
        add_gap(
            &mut self.gaps,
            request.subject.as_deref(),
            request.dataset.clone(),
            code,
            error.to_string(),
        )
    }

    fn preflight(&self) -> Result<()> {
        let required = self
            .bytes
            .checked_add(MAX_PAYLOAD_BYTES)
            .and_then(|bytes| bytes.checked_add(POLICY_RESERVE_BYTES))
            .ok_or_else(|| Error::Limit("response reservation overflow".into()))?;
        let max_bytes = if self.staging.is_some() {
            MAX_STAGED_CAPTURE_BYTES
        } else {
            MAX_SNAPSHOT_PAYLOAD_BYTES
        };
        if required > max_bytes
            || self.references.len() >= MAX_PAYLOADS.saturating_sub(1)
            || self.attempts.len() >= MAX_ATTEMPTS_RECORDED.saturating_sub(1)
        {
            return Err(Error::Limit("no capacity reserved for another full response and the policy; request not sent; prior evidence retained".into()));
        }
        Ok(())
    }

    pub fn not_requested(
        &mut self,
        request: &Request,
        synthetic: bool,
        code: &str,
        detail: &str,
    ) -> Result<()> {
        self.attempt(
            request,
            &request.source(synthetic),
            AttemptState::NotConfigured,
            None,
            detail.into(),
        )?;
        add_gap(
            &mut self.gaps,
            request.subject.as_deref(),
            request.dataset.clone(),
            code,
            detail,
        )
    }

    fn keep_optional(
        &mut self,
        request: &Request,
        source: &str,
        body: Option<Received>,
    ) -> Result<Option<String>> {
        match body {
            Some(body) => {
                let index = self.keep(request, source, body)?;
                Ok(Some(self.payload(index)?.reference.hash.clone()))
            }
            None => Ok(None),
        }
    }

    fn keep(&mut self, request: &Request, source: &str, body: Received) -> Result<usize> {
        let payload = RawPayload::new(
            source,
            request.dataset.clone(),
            request.subject.clone(),
            &body.retrieved_at,
            body.bytes,
        )?;
        self.record_payload(payload)
    }

    fn record_payload(&mut self, payload: RawPayload) -> Result<usize> {
        let bytes = self
            .bytes
            .checked_add(payload.reference.bytes)
            .ok_or_else(|| Error::Limit("aggregate payload bytes overflow".into()))?;
        let max_bytes = if self.staging.is_some() {
            MAX_STAGED_CAPTURE_BYTES
        } else {
            MAX_SNAPSHOT_PAYLOAD_BYTES
        };
        if bytes > max_bytes || self.references.len() >= MAX_PAYLOADS {
            return Err(Error::Limit(format!(
                "refresh exceeds its aggregate byte bound or {MAX_PAYLOADS} payload attributions"
            )));
        }
        self.references
            .try_reserve(1)
            .map_err(|_| Error::Limit("payload reference allocation".into()))?;
        if self.staging.is_none() {
            self.payloads
                .try_reserve(1)
                .map_err(|_| Error::Limit("payload attribution allocation".into()))?;
        }
        let index = if self.staging.is_some() {
            self.references.len()
        } else {
            self.payloads.len()
        };
        let reference = match self.staging.as_deref_mut() {
            Some(staging) => staging.put_payload(&payload)?,
            None => payload.reference.clone(),
        };
        if reference != payload.reference {
            return Err(Error::Integrity("staged payload reference mismatch".into()));
        }
        self.references.push(reference);
        if self.staging.is_some() {
            self.current = Some((index, payload));
        } else {
            self.payloads.push(payload);
        }
        self.bytes = bytes;
        Ok(index)
    }

    fn attempt(
        &mut self,
        request: &Request,
        source: &str,
        state: AttemptState,
        payload_hash: Option<String>,
        detail: String,
    ) -> Result<()> {
        if self.attempts.len() >= MAX_ATTEMPTS_RECORDED {
            return Err(Error::Limit("recorded fetch-attempt count".into()));
        }
        self.attempts
            .try_reserve(1)
            .map_err(|_| Error::Limit("attempt allocation".into()))?;
        self.attempts.push(FetchAttempt {
            source: source.into(),
            dataset: request.dataset.clone(),
            subject: request.subject.clone(),
            state,
            payload_hash,
            detail,
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Dataset;
    use crate::policy::Policy;
    use crate::sources::transport::{Provider, Request, Service};

    #[test]
    fn fetch_rejects_invalid_max_attempts_before_io() -> Result<()> {
        let policy: Policy = toml::from_str(include_str!("../../policy.toml"))?;
        let mut provider = Provider::live_free(&policy);
        let req = Request {
            dataset: Dataset::Prices,
            subject: Some("AAPL".into()),
            service: Service::Fmp,
            endpoint: "prices".into(),
            query: Vec::new(),
        };
        for invalid in [0_u32, 4_u32] {
            let mut collector = Collector::new(invalid, None);
            assert!(matches!(
                collector.fetch(&mut provider, &req),
                Err(Error::Invalid(_))
            ));
            assert!(collector.attempts.is_empty());
            assert!(collector.gaps.is_empty());
        }
        Ok(())
    }

    #[test]
    fn merge_enforces_gap_limit_atomically_and_rejects_staged_worker() -> Result<()> {
        let mut target = Collector::new(1, None);
        for i in 0..crate::model::MAX_GAPS {
            target.gaps.push(Gap {
                subject: None,
                dataset: Dataset::Prices,
                code: "gap".into(),
                detail: format!("g{i}"),
            });
        }
        let mut worker = Collector::new(1, None);
        worker.gaps.push(Gap {
            subject: None,
            dataset: Dataset::Prices,
            code: "gap".into(),
            detail: "overflow".into(),
        });
        worker.attempts.push(FetchAttempt {
            source: "fmp/prices".into(),
            dataset: Dataset::Prices,
            subject: None,
            state: AttemptState::Success,
            payload_hash: None,
            detail: "ok".into(),
        });
        assert!(matches!(target.merge(worker), Err(Error::Limit(_))));
        assert!(target.attempts.is_empty());
        assert_eq!(target.gaps.len(), crate::model::MAX_GAPS);

        let dir = tempfile::tempdir()?;
        let store = crate::store::Store::open(dir.path())?;
        let mut stage = store.begin_stage()?;
        let staged_worker = Collector::new(1, Some(&mut stage));
        let mut clean_target = Collector::new(1, None);
        assert!(matches!(
            clean_target.merge(staged_worker),
            Err(Error::Invalid(_))
        ));
        Ok(())
    }

    #[test]
    fn batch_attributions_avoid_byte_amplification_and_preserve_subsequent_payload_indices()
    -> Result<()> {
        let mut worker = Collector::new(1, None);
        let batch_body = vec![b'x'; 4096];
        let batch = RawPayload::new(
            "alpaca:historical_sip",
            Dataset::Prices,
            None,
            "2026-12-09T00:00:00Z",
            batch_body.clone(),
        )?;
        let idx0 = worker.record_payload(batch.clone())?;
        assert_eq!(worker.payload(idx0)?.bytes.len(), 4096);
        for i in 0..100_u32 {
            worker.attribute_batch_subject(&batch, &format!("T{i:03}"))?;
        }
        assert_eq!(worker.payloads.len(), 1);
        assert_eq!(worker.bytes, 4096);
        assert_eq!(worker.references.len(), 101);

        let second = RawPayload::new(
            "alpaca:corporate_actions",
            Dataset::Splits,
            None,
            "2026-12-09T00:00:01Z",
            b"{\"splits\":[]}".to_vec(),
        )?;
        let idx1 = worker.record_payload(second)?;
        assert_eq!(worker.payload(idx1)?.bytes, b"{\"splits\":[]}");

        let dir = tempfile::tempdir()?;
        let store = crate::store::Store::open(dir.path())?;
        let mut stage = store.begin_stage()?;
        let mut main_collector = Collector::new(1, Some(&mut stage));
        main_collector.merge(worker)?;
        assert_eq!(main_collector.references.len(), 102);
        assert_eq!(main_collector.bytes, 4096 + 13);
        Ok(())
    }
}
