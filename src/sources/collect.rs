use std::fs::File;
use std::path::Path;

use crate::error::{Error, Result};
use crate::model::{
    AttemptState, FetchAttempt, Gap, MAX_PAYLOAD_BYTES, MAX_PAYLOADS, MAX_SNAPSHOT_PAYLOAD_BYTES,
    RawPayload,
};

use super::parse::add_gap;
use super::transport::{Delivery, Provider, ReadState, Received, Request, Retry, read_bounded};

const MAX_ATTEMPTS_RECORDED: usize = MAX_PAYLOADS.saturating_mul(3);
// Publication appends the exact policy bytes (policy loader caps them at256KiB).
// Leave room for that attribution and one entire bounded response before I/O.
const POLICY_RESERVE_BYTES: u64 = 256 * 1024;

pub(super) struct Collector {
    pub payloads: Vec<RawPayload>,
    pub attempts: Vec<FetchAttempt>,
    pub gaps: Vec<Gap>,
    bytes: u64,
    max_attempts: u32,
}

impl Collector {
    pub fn new(max_attempts: u32) -> Self {
        Self {
            payloads: Vec::new(),
            attempts: Vec::new(),
            gaps: Vec::new(),
            bytes: 0,
            max_attempts,
        }
    }

    pub fn fetch(&mut self, provider: &mut Provider, request: &Request) -> Result<Option<usize>> {
        let source = request.source(provider.synthetic());
        for attempt in 1..=3_u32 {
            if attempt > self.max_attempts {
                break;
            }
            self.preflight()?;
            match provider.fetch(request)? {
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
        self.payloads
            .get(index)
            .ok_or_else(|| Error::Integrity("received payload index absent".into()))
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
        if required > MAX_SNAPSHOT_PAYLOAD_BYTES
            || self.payloads.len() >= MAX_PAYLOADS.saturating_sub(1)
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
        let bytes = self
            .bytes
            .checked_add(payload.reference.bytes)
            .ok_or_else(|| Error::Limit("aggregate payload bytes overflow".into()))?;
        if bytes > MAX_SNAPSHOT_PAYLOAD_BYTES || self.payloads.len() >= MAX_PAYLOADS {
            return Err(Error::Limit(
                "refresh exceeds 512 MiB or 20,000 payload attributions".into(),
            ));
        }
        self.payloads
            .try_reserve(1)
            .map_err(|_| Error::Limit("payload attribution allocation".into()))?;
        let index = self.payloads.len();
        self.payloads.push(payload);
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
