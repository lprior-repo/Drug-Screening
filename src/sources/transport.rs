//! Bounded blocking transport. Credentials are never included in persisted metadata.
//!
//! FMP stable endpoints: <https://site.financialmodelingprep.com/developer/docs>.
//! FRED observations: <https://fred.stlouisfed.org/docs/api/fred/series_observations.html>.
//! SEC identity, request rate, and archive paths:
//! <https://www.sec.gov/search-filings/edgar-search-assistance/accessing-edgar-data>.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::error::{Error, Result};
use crate::model::{Dataset, MAX_PAYLOAD_BYTES, MAX_PAYLOADS, validate_timestamp};
use crate::policy::Policy;

const MAX_MANIFEST_BYTES: u64 = 2 * 1024 * 1024;
const MAX_READ_STEPS: u64 = MAX_PAYLOAD_BYTES.saturating_add(1);
const BUFFER_BYTES: usize = 8192;
const DEFAULT_429_COOLDOWN: Duration = Duration::from_secs(60);
const MIN_429_COOLDOWN: Duration = Duration::from_secs(1);
const MAX_429_COOLDOWN: Duration = Duration::from_secs(900);

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Service {
    Fmp,
    Fred,
    Sec,
    Sponsor,
    LocalEtf,
    Alpaca,
}

pub(super) struct Request {
    pub dataset: Dataset,
    pub subject: Option<String>,
    pub service: Service,
    pub endpoint: String,
    pub query: Vec<(&'static str, String)>,
}

impl Request {
    pub fn source(&self, synthetic: bool) -> String {
        let prefix = if synthetic { "synthetic:" } else { "" };
        let provider = match self.service {
            Service::Fmp => "fmp:stable",
            Service::Fred => "fred",
            Service::Sec => "sec",
            Service::Sponsor => "ssga",
            Service::LocalEtf => "local:etf",
            Service::Alpaca if self.endpoint == "v2/stocks/bars" => "alpaca:historical_sip",
            Service::Alpaca => "alpaca:corporate_actions",
        };
        let endpoint = if self.service == Service::Alpaca {
            "".to_owned()
        } else {
            format!("/{}", self.endpoint)
        };
        format!("{prefix}{provider}{endpoint}")
    }
}

pub(super) enum ReadState {
    Complete,
    Truncated,
    Interrupted,
}

pub(super) struct ReadBody {
    pub bytes: Vec<u8>,
    pub state: ReadState,
}

/// At most `limit + 1` successful reads: every nonterminal read consumes a byte.
/// Only the first `limit` bytes are retained when an oversized response arrives.
pub(super) fn read_bounded(mut reader: impl Read, limit: u64) -> Result<ReadBody> {
    if limit > MAX_PAYLOAD_BYTES {
        return Err(Error::Limit("reader limit exceeds payload bound".into()));
    }
    let mut bytes = Vec::new();
    let mut buffer = [0_u8; BUFFER_BYTES];
    for _ in 0..MAX_READ_STEPS {
        let used = u64::try_from(bytes.len()).map_err(|_| Error::Limit("body length".into()))?;
        let remaining = limit
            .checked_sub(used)
            .ok_or_else(|| Error::Limit("body length".into()))?;
        if remaining == 0 {
            let mut extra = [0_u8; 1];
            let state = match reader.read(&mut extra) {
                Ok(0) => ReadState::Complete,
                Ok(_) => ReadState::Truncated,
                Err(_) => ReadState::Interrupted,
            };
            return Ok(ReadBody { bytes, state });
        }
        let count =
            usize::try_from(remaining.min(8192)).map_err(|_| Error::Limit("read length".into()))?;
        let target = buffer
            .get_mut(..count)
            .ok_or_else(|| Error::Limit("read buffer".into()))?;
        match reader.read(target) {
            Ok(0) => {
                return Ok(ReadBody {
                    bytes,
                    state: ReadState::Complete,
                });
            }
            Ok(received) => {
                let chunk = target
                    .get(..received)
                    .ok_or_else(|| Error::Limit("reader returned invalid length".into()))?;
                bytes
                    .try_reserve(chunk.len())
                    .map_err(|_| Error::Limit("body allocation".into()))?;
                bytes.extend_from_slice(chunk);
            }
            Err(_) => {
                return Ok(ReadBody {
                    bytes,
                    state: ReadState::Interrupted,
                });
            }
        }
    }
    Err(Error::Limit("bounded reader exhausted".into()))
}

pub(super) struct Received {
    pub bytes: Vec<u8>,
    pub retrieved_at: String,
}

pub(super) enum Delivery {
    Received {
        body: Received,
        status: u16,
    },
    Failed {
        body: Option<Received>,
        code: &'static str,
        detail: String,
        retry: Retry,
    },
    NotConfigured {
        detail: String,
    },
    Throttled {
        detail: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Retry {
    Stop,
    Allowed,
}

pub(super) enum Provider {
    Fixture(FixtureProvider),
    Live(Box<LiveProvider>),
}

impl Provider {
    pub fn fixture(path: &Path) -> Result<Self> {
        Ok(Self::Fixture(FixtureProvider::load(path)?))
    }

    pub fn live(policy: &Policy) -> Self {
        Self::Live(Box::new(LiveProvider::new(policy, true)))
    }

    pub fn live_free(policy: &Policy) -> Self {
        Self::Live(Box::new(LiveProvider::new(policy, false)))
    }

    pub fn synthetic(&self) -> bool {
        matches!(self, Self::Fixture(_))
    }

    pub fn fetch(&mut self, request: &Request) -> Result<Delivery> {
        match self {
            Self::Fixture(provider) => provider.fetch(request),
            Self::Live(provider) => provider.fetch(request),
        }
    }

    pub fn fixture_has(&self, dataset: &Dataset) -> bool {
        match self {
            Self::Fixture(provider) => provider
                .entries
                .iter()
                .any(|entry| &entry.dataset == dataset),
            Self::Live(_) => false,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FixtureManifest {
    synthetic: bool,
    description: String,
    payloads: Vec<FixtureEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FixtureEntry {
    source: String,
    dataset: Dataset,
    subject: Option<String>,
    path: PathBuf,
    retrieved_at: String,
    status: u16,
    #[serde(default)]
    endpoint: Option<String>,
    #[serde(default)]
    page_token: Option<String>,
}

pub(super) struct FixtureProvider {
    root: PathBuf,
    entries: Vec<FixtureEntry>,
}

impl FixtureProvider {
    fn load(path: &Path) -> Result<Self> {
        let root = path.canonicalize()?;
        let body = read_bounded(File::open(root.join("manifest.json"))?, MAX_MANIFEST_BYTES)?;
        if !matches!(body.state, ReadState::Complete) {
            return Err(Error::Limit(
                "fixture manifest exceeds limit or is unreadable".into(),
            ));
        }
        let manifest: FixtureManifest = serde_json::from_slice(&body.bytes)?;
        if !manifest.synthetic
            || !manifest
                .description
                .to_ascii_lowercase()
                .contains("synthetic")
        {
            return Err(Error::Invalid(
                "fixture manifest must explicitly identify synthetic data".into(),
            ));
        }
        if manifest.payloads.len() > MAX_PAYLOADS {
            return Err(Error::Limit("fixture payload count".into()));
        }
        let mut keys = BTreeSet::new();
        for entry in &manifest.payloads {
            validate_entry(&root, entry)?;
            if !keys.insert((
                entry.dataset.clone(),
                entry.subject.clone(),
                entry.endpoint.clone(),
                entry.page_token.clone(),
            )) {
                return Err(Error::Invalid(
                    "duplicate fixture dataset/subject/endpoint".into(),
                ));
            }
        }
        Ok(Self {
            root,
            entries: manifest.payloads,
        })
    }

    fn fetch(&self, request: &Request) -> Result<Delivery> {
        let entry = self.entries.iter().find(|entry| {
            let request_page_token = request
                .query
                .iter()
                .find(|(name, _)| *name == "page_token")
                .map(|(_, token)| token);
            entry.dataset == request.dataset
                && entry.subject == request.subject
                && entry.page_token.as_ref() == request_page_token
                && entry
                    .endpoint
                    .as_deref()
                    .is_none_or(|endpoint| endpoint == request.endpoint)
        });
        let Some(entry) = entry else {
            return Ok(Delivery::NotConfigured {
                detail: "synthetic fixture has no payload for this dataset and subject".into(),
            });
        };
        let expected = match request.service {
            Service::Fmp => "fmp",
            Service::Fred => "fred",
            Service::Sec => "sec",
            Service::Sponsor => "ssga",
            Service::LocalEtf => "local_etf",
            Service::Alpaca => "alpaca",
        };
        if entry.source != expected {
            return Ok(Delivery::Failed {
                body: None,
                code: "fixture_source_mismatch",
                detail: "fixture provider does not match requested dataset".into(),
                retry: Retry::Stop,
            });
        }
        let path = self.root.join(&entry.path).canonicalize()?;
        if !path.starts_with(&self.root) {
            return Err(Error::Invalid(
                "fixture payload escapes fixture root".into(),
            ));
        }
        let read = read_bounded(File::open(path)?, MAX_PAYLOAD_BYTES)?;
        classify_body(
            read,
            &entry.retrieved_at,
            entry.status,
            Retry::Stop,
            &[],
            false,
        )
    }
}

fn validate_entry(root: &Path, entry: &FixtureEntry) -> Result<()> {
    if entry.path.as_os_str().is_empty()
        || !entry
            .path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err(Error::Invalid(
            "fixture paths must be relative normal components".into(),
        ));
    }
    if !matches!(
        entry.source.as_str(),
        "fmp" | "fred" | "sec" | "local_etf" | "alpaca" | "ssga"
    ) {
        return Err(Error::Invalid("unsupported fixture source".into()));
    }
    if !(100..=599).contains(&entry.status)
        || entry
            .subject
            .as_ref()
            .is_some_and(|subject| subject.len() > 128)
        || entry.endpoint.as_ref().is_some_and(|endpoint| {
            endpoint.is_empty() || endpoint.len() > 512 || endpoint.chars().any(char::is_control)
        })
        || entry.page_token.as_ref().is_some_and(|token| {
            token.is_empty() || token.len() > 512 || token.chars().any(char::is_control)
        })
    {
        return Err(Error::Invalid("invalid fixture status or subject".into()));
    }
    validate_timestamp(&entry.retrieved_at)?;
    let resolved = root.join(&entry.path).canonicalize()?;
    if !resolved.starts_with(root) {
        return Err(Error::Invalid(
            "fixture payload escapes fixture root".into(),
        ));
    }
    Ok(())
}

struct Credentials {
    fmp: Option<String>,
    fred: Option<String>,
    sec: Option<String>,
    alpaca_key_id: Option<String>,
    alpaca_secret: Option<String>,
}

impl Credentials {
    fn from_env(include_fmp: bool) -> Self {
        Self {
            fmp: if include_fmp {
                env_value("FMP_API_KEY")
            } else {
                None
            },
            fred: env_value("FRED_API_KEY"),
            sec: env_value("SEC_USER_AGENT"),
            alpaca_key_id: env_value("APCA_API_KEY_ID"),
            alpaca_secret: env_value("APCA_API_SECRET_KEY"),
        }
    }

    fn get(&self, service: Service) -> Option<&str> {
        match service {
            Service::Fmp => self.fmp.as_deref(),
            Service::Fred => self.fred.as_deref(),
            Service::Sec => self.sec.as_deref(),
            Service::Sponsor | Service::LocalEtf => None,
            Service::Alpaca => self
                .alpaca_key_id
                .as_deref()
                .filter(|_| self.alpaca_secret.is_some()),
        }
    }

    fn alpaca_pair(&self) -> Option<(&str, &str)> {
        Some((
            self.alpaca_key_id.as_deref()?,
            self.alpaca_secret.as_deref()?,
        ))
    }

    fn values(&self, service: Service) -> Vec<&str> {
        match service {
            Service::Alpaca => self
                .alpaca_pair()
                .map(|(key, secret)| vec![key, secret])
                .unwrap_or_default(),
            _ => self.get(service).into_iter().collect(),
        }
    }
}

fn env_value(name: &str) -> Option<String> {
    match std::env::var(name) {
        Ok(value)
            if !value.trim().is_empty()
                && value.len() <= 1024
                && !value.chars().any(char::is_control) =>
        {
            Some(value)
        }
        Ok(_) | Err(_) => None,
    }
}

pub(super) struct LiveProvider {
    agent: ureq::Agent,
    credentials: Credentials,
    feed_spacing: Duration,
    sec_spacing: Duration,
    alpaca_spacing: Duration,
    last_feed: Option<Instant>,
    last_sec: Option<Instant>,
    last_alpaca: Option<Instant>,
    cooldowns: BTreeMap<Service, Option<Instant>>,
}

impl LiveProvider {
    fn new(policy: &Policy, include_fmp: bool) -> Self {
        let config = ureq::Agent::config_builder()
            .tls_config(
                ureq::tls::TlsConfig::builder()
                    .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                    .build(),
            )
            .https_only(true)
            .http_status_as_error(false)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .timeout_global(Some(Duration::from_secs(policy.data.timeout_seconds)))
            .build();
        Self {
            agent: config.into(),
            credentials: Credentials::from_env(include_fmp),
            feed_spacing: Duration::from_millis(policy.data.feed_spacing_ms),
            sec_spacing: Duration::from_millis(policy.data.sec_spacing_ms),
            alpaca_spacing: Duration::from_millis(300),
            last_feed: None,
            last_sec: None,
            last_alpaca: None,
            cooldowns: BTreeMap::new(),
        }
    }

    fn fetch(&mut self, request: &Request) -> Result<Delivery> {
        if let Some(cooldown) = self.cooldowns.get(&request.service).copied() {
            let detail = match cooldown {
                None => Some("provider disabled for the remainder of this refresh after an unrepresentable Retry-After".into()),
                Some(until) => until
                    .checked_duration_since(Instant::now())
                    .filter(|duration| !duration.is_zero())
                    .map(|remaining| {
                        let seconds = remaining
                            .as_secs()
                            .saturating_add(u64::from(remaining.subsec_nanos() > 0));
                        format!("provider cooldown active; request skipped for at least {seconds} seconds")
                    }),
            };
            if let Some(detail) = detail {
                return Ok(Delivery::Throttled { detail });
            }
        }
        if request.service != Service::Sponsor && self.credentials.get(request.service).is_none() {
            let name = match request.service {
                Service::Fmp => "FMP_API_KEY",
                Service::Fred => "FRED_API_KEY",
                Service::Sec => "SEC_USER_AGENT",
                Service::Sponsor => "public sponsor source",
                Service::LocalEtf => "local ETF path",
                Service::Alpaca => "APCA_API_KEY_ID and APCA_API_SECRET_KEY",
            };
            return Ok(Delivery::NotConfigured {
                detail: format!("{name} is missing or invalid; no request sent"),
            });
        }
        self.throttle(request.service);
        let response = self.call(request);
        let timestamp = time::OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .map_err(|_| Error::Invalid("failed to format retrieval time".into()))?;
        match response {
            Ok(mut response) => {
                let status = response.status().as_u16();
                let cooldown = if status == 429 {
                    let retry_after = response
                        .headers()
                        .get("retry-after")
                        .and_then(|value| value.to_str().ok());
                    let cooldown = self.register_cooldown(request.service, retry_after);
                    Some(cooldown)
                } else {
                    None
                };
                let read = read_bounded(response.body_mut().as_reader(), MAX_PAYLOAD_BYTES)?;
                let mut delivery = classify_body(
                    read,
                    &timestamp,
                    status,
                    Retry::Allowed,
                    &self.credentials.values(request.service),
                    true,
                )?;
                if let (Some(cooldown), Delivery::Failed { detail, .. }) = (cooldown, &mut delivery)
                {
                    *detail = cooldown.map_or_else(
                        || format!("{detail}; provider disabled for the remainder of this refresh"),
                        |duration| {
                            format!(
                                "{detail}; provider cooldown set to {} seconds",
                                duration.as_secs()
                            )
                        },
                    );
                }
                Ok(delivery)
            }
            Err(_) => Ok(Delivery::Failed {
                body: None,
                code: "fetch_error",
                detail: "transport or timeout failure; sensitive request details suppressed".into(),
                retry: Retry::Allowed,
            }),
        }
    }

    fn register_cooldown(
        &mut self,
        service: Service,
        retry_after: Option<&str>,
    ) -> Option<Duration> {
        let cooldown = cooldown_from_retry_after(retry_after, time::OffsetDateTime::now_utc());
        let until = cooldown.and_then(|duration| Instant::now().checked_add(duration));
        self.cooldowns.insert(service, until);
        cooldown
    }

    fn call(
        &self,
        request: &Request,
    ) -> std::result::Result<ureq::http::Response<ureq::Body>, ureq::Error> {
        let url = match request.service {
            Service::Fmp => format!(
                "https://financialmodelingprep.com/stable/{}",
                request.endpoint
            ),
            Service::Fred => format!("https://api.stlouisfed.org/{}", request.endpoint),
            Service::Sec
                if matches!(
                    request.dataset,
                    Dataset::SecSubmissions
                        | Dataset::SecCompanyFacts
                        | Dataset::SecSubmissionHistory
                ) =>
            {
                format!("https://data.sec.gov/{}", request.endpoint)
            }
            Service::Sec => format!("https://www.sec.gov/{}", request.endpoint),
            Service::Sponsor => format!("https://www.ssga.com/{}", request.endpoint),
            Service::LocalEtf => String::new(),
            Service::Alpaca => format!("https://data.alpaca.markets/{}", request.endpoint),
        };
        let mut builder = self
            .agent
            .get(&url)
            .header(
                "Accept",
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet, application/json, text/html, text/plain",
            )
            .header("Accept-Encoding", "identity");
        if let Some(secret) = self.credentials.get(request.service) {
            builder = match request.service {
                Service::Fmp => builder.query("apikey", secret),
                Service::Fred => builder.query("api_key", secret),
                Service::Sec => builder.header("User-Agent", secret),
                Service::Sponsor | Service::LocalEtf => builder,
                Service::Alpaca => {
                    if let Some((key_id, api_secret)) = self.credentials.alpaca_pair() {
                        builder
                            .header("APCA-API-KEY-ID", key_id)
                            .header("APCA-API-SECRET-KEY", api_secret)
                    } else {
                        builder
                    }
                }
            };
        }
        for (key, value) in request.query.iter().take(16) {
            builder = builder.query(*key, value);
        }
        builder.call()
    }

    fn throttle(&mut self, service: Service) {
        let (last, spacing) = if service == Service::Sec {
            (&mut self.last_sec, self.sec_spacing)
        } else if service == Service::Alpaca {
            (
                &mut self.last_alpaca,
                self.alpaca_spacing.max(self.feed_spacing),
            )
        } else {
            (&mut self.last_feed, self.feed_spacing)
        };
        if let Some(previous) = last
            && let Some(remaining) = spacing.checked_sub(previous.elapsed())
        {
            std::thread::sleep(remaining);
        }
        *last = Some(Instant::now());
    }
}

fn classify_body(
    read: ReadBody,
    timestamp: &str,
    status: u16,
    retry: Retry,
    credentials: &[&str],
    suppress_provider_body: bool,
) -> Result<Delivery> {
    validate_timestamp(timestamp)?;
    if !(200..=299).contains(&status) {
        let code = if status == 429 {
            "rate_limited"
        } else if matches!(status, 401..=403) {
            "entitlement_or_auth"
        } else {
            "http_status"
        };
        let body = if suppress_provider_body {
            None
        } else {
            Some(Received {
                bytes: read.bytes,
                retrieved_at: timestamp.into(),
            })
        };
        return Ok(Delivery::Failed {
            body,
            code,
            detail: if suppress_provider_body {
                format!("HTTP {status}; provider response body discarded")
            } else {
                format!("HTTP {status}; fixture response body retained")
            },
            retry: if status == 429 {
                Retry::Stop
            } else if status >= 500 {
                retry
            } else {
                Retry::Stop
            },
        });
    }
    let echoes_credential = credentials.iter().any(|secret| {
        !secret.is_empty()
            && read
                .bytes
                .windows(secret.len())
                .any(|window| window == secret.as_bytes())
    });
    if echoes_credential {
        return Ok(Delivery::Failed {
            body: None,
            code: "credential_echo_suppressed",
            detail: "response contained the configured credential; response body discarded".into(),
            retry: Retry::Stop,
        });
    }
    match read.state {
        ReadState::Truncated => Ok(Delivery::Failed {
            body: Some(Received {
                bytes: read.bytes,
                retrieved_at: timestamp.into(),
            }),
            code: "response_too_large",
            detail: "response exceeds 32 MiB; retained bounded prefix, never parsed as complete"
                .into(),
            retry: Retry::Stop,
        }),
        ReadState::Interrupted => Ok(Delivery::Failed {
            body: Some(Received {
                bytes: read.bytes,
                retrieved_at: timestamp.into(),
            }),
            code: "incomplete_response",
            detail: "response interrupted; received prefix retained, never parsed as complete"
                .into(),
            retry,
        }),
        ReadState::Complete => Ok(Delivery::Received {
            body: Received {
                bytes: read.bytes,
                retrieved_at: timestamp.into(),
            },
            status,
        }),
    }
}

fn cooldown_from_retry_after(
    retry_after: Option<&str>,
    now: time::OffsetDateTime,
) -> Option<Duration> {
    let Some(value) = retry_after.map(str::trim) else {
        return Some(DEFAULT_429_COOLDOWN);
    };
    if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
        return match value.parse::<u64>() {
            Ok(seconds) if seconds <= MAX_429_COOLDOWN.as_secs() => {
                Some(Duration::from_secs(seconds.max(MIN_429_COOLDOWN.as_secs())))
            }
            Ok(_) | Err(_) => None,
        };
    }
    let Some(retry_at) =
        time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc2822).ok()
    else {
        return Some(DEFAULT_429_COOLDOWN);
    };
    let seconds = retry_at
        .unix_timestamp()
        .checked_sub(now.unix_timestamp())?;
    if seconds <= 0 {
        return Some(MIN_429_COOLDOWN);
    }
    u64::try_from(seconds)
        .ok()
        .filter(|seconds| *seconds <= MAX_429_COOLDOWN.as_secs())
        .map(Duration::from_secs)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{
        Credentials, DEFAULT_429_COOLDOWN, Delivery, LiveProvider, ReadBody, ReadState, Request,
        Retry, Service, classify_body, cooldown_from_retry_after,
    };
    use crate::model::Dataset;

    const TIME: &str = "2026-12-03T00:00:00Z";

    fn body(bytes: &[u8]) -> ReadBody {
        ReadBody {
            bytes: bytes.to_vec(),
            state: ReadState::Complete,
        }
    }

    #[test]
    fn live_http_error_discards_body() -> Result<(), Box<dyn std::error::Error>> {
        let delivery = classify_body(
            body(b"provider secret details"),
            TIME,
            401,
            Retry::Allowed,
            &["key"],
            true,
        )?;
        match delivery {
            Delivery::Failed {
                body: None,
                code,
                detail,
                ..
            } => {
                assert_eq!(code, "entitlement_or_auth");
                assert_eq!(detail, "HTTP 401; provider response body discarded");
            }
            _ => return Err("live error response was not suppressed".into()),
        }
        Ok(())
    }

    #[test]
    fn rate_limit_stops_immediate_retries_and_discards_body()
    -> Result<(), Box<dyn std::error::Error>> {
        let delivery = classify_body(
            body(b"quota details"),
            TIME,
            429,
            Retry::Allowed,
            &["key"],
            true,
        )?;
        match delivery {
            Delivery::Failed {
                body: None,
                code,
                retry,
                ..
            } => {
                assert_eq!(code, "rate_limited");
                assert_eq!(retry, Retry::Stop);
            }
            _ => return Err("429 response was not suppressed and stopped".into()),
        }
        Ok(())
    }

    #[test]
    fn retry_after_is_bounded_and_defaults_conservatively() -> Result<(), Box<dyn std::error::Error>>
    {
        let now =
            time::OffsetDateTime::parse(TIME, &time::format_description::well_known::Rfc3339)?;
        assert_eq!(
            cooldown_from_retry_after(Some("45"), now),
            Some(Duration::from_secs(45))
        );
        assert_eq!(
            cooldown_from_retry_after(None, now),
            Some(DEFAULT_429_COOLDOWN)
        );
        assert_eq!(
            cooldown_from_retry_after(Some(" "), now),
            Some(DEFAULT_429_COOLDOWN)
        );
        assert_eq!(cooldown_from_retry_after(Some("86400"), now), None);
        let retry_at = (now + Duration::from_secs(90))
            .format(&time::format_description::well_known::Rfc2822)?;
        assert_eq!(
            cooldown_from_retry_after(Some(&retry_at), now),
            Some(Duration::from_secs(90))
        );
        assert_eq!(
            cooldown_from_retry_after(Some("Thu, 3 Dec 2026 00:01:30 GMT"), now),
            Some(Duration::from_secs(90))
        );
        Ok(())
    }

    #[test]
    fn fixture_http_error_retains_body() -> Result<(), Box<dyn std::error::Error>> {
        let delivery = classify_body(
            body(b"synthetic denial"),
            TIME,
            403,
            Retry::Stop,
            &[],
            false,
        )?;
        match delivery {
            Delivery::Failed {
                body: Some(body),
                code,
                ..
            } => {
                assert_eq!(code, "entitlement_or_auth");
                assert_eq!(body.bytes, b"synthetic denial");
            }
            _ => return Err("fixture error body was not retained".into()),
        }
        Ok(())
    }

    #[test]
    fn live_success_echoing_credential_discards_body() -> Result<(), Box<dyn std::error::Error>> {
        let delivery = classify_body(
            body(b"ok:secret-key"),
            TIME,
            200,
            Retry::Allowed,
            &["secret-key"],
            true,
        )?;
        match delivery {
            Delivery::Failed {
                body: None, code, ..
            } => assert_eq!(code, "credential_echo_suppressed"),
            _ => return Err("credential echo was not suppressed".into()),
        }
        Ok(())
    }

    #[test]
    fn free_credentials_skip_fmp_binding() {
        let credentials = Credentials::from_env(false);
        assert!(credentials.fmp.is_none());
    }

    #[test]
    fn alpaca_echo_check_covers_key_id_and_secret() -> Result<(), Box<dyn std::error::Error>> {
        for credential in ["synthetic-key-id", "synthetic-secret"] {
            let delivery = classify_body(
                body(format!("response contains {credential}").as_bytes()),
                TIME,
                200,
                Retry::Allowed,
                &["synthetic-key-id", "synthetic-secret"],
                true,
            )?;
            match delivery {
                Delivery::Failed {
                    body: None, code, ..
                } => assert_eq!(code, "credential_echo_suppressed"),
                _ => return Err("Alpaca credential echo was not suppressed".into()),
            }
        }
        Ok(())
    }

    fn offline_live_provider() -> LiveProvider {
        let config = ureq::Agent::config_builder()
            .tls_config(
                ureq::tls::TlsConfig::builder()
                    .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                    .build(),
            )
            .https_only(true)
            .http_status_as_error(false)
            .max_redirects(0)
            .build();
        LiveProvider {
            agent: config.into(),
            credentials: Credentials {
                fmp: None,
                fred: None,
                sec: None,
                alpaca_key_id: None,
                alpaca_secret: None,
            },
            feed_spacing: Duration::ZERO,
            sec_spacing: Duration::ZERO,
            alpaca_spacing: Duration::from_millis(300),
            last_feed: None,
            last_sec: None,
            last_alpaca: None,
            cooldowns: std::collections::BTreeMap::new(),
        }
    }

    #[test]
    fn missing_alpaca_credentials_skip_both_request_families_without_network()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut provider = offline_live_provider();
        for (dataset, endpoint) in [
            (Dataset::Prices, "v2/stocks/bars"),
            (Dataset::Splits, "v1/corporate-actions"),
        ] {
            let response = provider.fetch(&Request {
                dataset,
                subject: None,
                service: Service::Alpaca,
                endpoint: endpoint.into(),
                query: Vec::new(),
            })?;
            match response {
                Delivery::NotConfigured { detail } => {
                    assert!(detail.contains("APCA_API_KEY_ID"));
                    assert!(detail.contains("APCA_API_SECRET_KEY"));
                }
                _ => return Err("missing Alpaca credentials did not bypass HTTP".into()),
            }
        }
        Ok(())
    }

    #[test]
    fn alpaca_cooldown_blocks_bars_and_actions_through_one_service()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut provider = offline_live_provider();
        assert_eq!(
            provider.register_cooldown(Service::Alpaca, Some("90")),
            Some(Duration::from_secs(90))
        );
        for (dataset, endpoint) in [
            (Dataset::Prices, "v2/stocks/bars"),
            (Dataset::Splits, "v1/corporate-actions"),
        ] {
            let response = provider.fetch(&Request {
                dataset,
                subject: None,
                service: Service::Alpaca,
                endpoint: endpoint.into(),
                query: Vec::new(),
            })?;
            assert!(matches!(response, Delivery::Throttled { .. }));
        }
        Ok(())
    }
}
