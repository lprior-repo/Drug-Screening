//! Live SEC document access for evidence dossiers.
//!
//! Wraps the shared live transport so dossier fetches inherit the SEC user agent,
//! request pacing, rate-limit cooldown and bounded reads used everywhere else.
use crate::error::{Error, Result};
use crate::model::Dataset;
use crate::policy::Policy;

use super::transport::{Delivery, Provider, Request, Service};

pub struct SecDocumentFetcher {
    provider: Provider,
}

impl SecDocumentFetcher {
    /// Live fetcher; requires `SEC_USER_AGENT` in the environment or key file.
    pub fn live(policy: &Policy) -> Self {
        Self {
            provider: Provider::live_free(policy),
        }
    }

    /// Raw `submissions/CIK##########.json` for a validated 10-digit CIK.
    pub fn submissions(&mut self, cik: &str) -> Result<Vec<u8>> {
        validate_cik(cik)?;
        self.get(Request {
            dataset: Dataset::SecSubmissions,
            subject: Some(format!("cik:{cik}")),
            service: Service::Sec,
            endpoint: format!("submissions/CIK{cik}.json"),
            query: Vec::new(),
        })
    }

    /// Raw primary filing document from the EDGAR archive.
    pub fn document(
        &mut self,
        cik: &str,
        accession: &str,
        primary_document: &str,
        quarterly: bool,
    ) -> Result<Vec<u8>> {
        validate_cik(cik)?;
        let digits = cik.trim_start_matches('0');
        let accession_path = accession.replace('-', "");
        if accession_path.len() != 18
            || !accession_path.bytes().all(|byte| byte.is_ascii_digit())
            || primary_document.is_empty()
            || !primary_document
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        {
            return Err(Error::Invalid(
                "invalid SEC archive document reference".into(),
            ));
        }
        self.get(Request {
            dataset: if quarterly {
                Dataset::QuarterlyReport
            } else {
                Dataset::AnnualReport
            },
            subject: Some(format!("cik:{cik}")),
            service: Service::Sec,
            endpoint: format!("Archives/edgar/data/{digits}/{accession_path}/{primary_document}"),
            query: Vec::new(),
        })
    }

    fn get(&mut self, request: Request) -> Result<Vec<u8>> {
        match self.provider.fetch(&request)? {
            Delivery::Cached(received) | Delivery::Received { body: received, .. } => {
                Ok(received.bytes)
            }
            Delivery::Failed { code, detail, .. } => Err(Error::Source(format!(
                "SEC fetch {} failed ({code}): {detail}",
                request.endpoint
            ))),
            Delivery::NotConfigured { detail } | Delivery::Throttled { detail } => {
                Err(Error::Source(format!(
                    "SEC fetch {} unavailable: {detail}",
                    request.endpoint
                )))
            }
        }
    }
}

fn validate_cik(cik: &str) -> Result<()> {
    if cik.len() == 10 && cik.bytes().all(|byte| byte.is_ascii_digit()) {
        Ok(())
    } else {
        Err(Error::Invalid("SEC fetch requires a 10-digit CIK".into()))
    }
}
