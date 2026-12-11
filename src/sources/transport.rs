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
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::error::{Error, Result};
use crate::model::{Dataset, MAX_PAYLOAD_BYTES, MAX_PAYLOADS, validate_timestamp};
use crate::policy::Policy;

use super::{
    DurableRequestControl, MarketProvider, filing_cache::FilingCache, request_pacing::RequestPacing,
};

const MAX_MANIFEST_BYTES: u64 = 2 * 1024 * 1024;
const MAX_ERROR_BODY_BYTES: u64 = 64 * 1024;
const MAX_RATE_LIMIT_BODY_BYTES: usize = 16 * 1024;
const MAX_CONSECUTIVE_EINTR: usize = 16;
const MAX_READ_STEPS: u64 = MAX_PAYLOAD_BYTES.saturating_add(1);
const BUFFER_BYTES: usize = 8192;
const DEFAULT_429_COOLDOWN: Duration = Duration::from_secs(60);
const MIN_429_COOLDOWN: Duration = Duration::from_secs(1);
const MAX_429_COOLDOWN: Duration = Duration::from_secs(900);
const TWELVE_DATA_FREE_SPACING: Duration = Duration::from_secs(8);
const EODHD_FREE_SPACING: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Service {
    Fmp,
    TwelveData,
    Eodhd,
    Fred,
    Sec,
    Sponsor,
    LocalEtf,
    Alpaca,
    NasdaqTrader,
    Shiller,
    GroupedDaily,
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
            Service::TwelveData => "twelve_data",
            Service::Eodhd => "eodhd",
            Service::Fred => "fred",
            Service::Sec => "sec",
            Service::Sponsor => "ssga",
            Service::LocalEtf => "local:etf",
            Service::Alpaca if self.endpoint == "v2/stocks/bars" => "alpaca:historical_sip",
            Service::Alpaca => "alpaca:corporate_actions",
            Service::NasdaqTrader => "nasdaq_trader",
            Service::Shiller => "shiller",
            Service::GroupedDaily => "grouped_daily",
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
    let mut eintr_count: usize = 0;
    for _ in 0..MAX_READ_STEPS {
        let used = u64::try_from(bytes.len()).map_err(|_| Error::Limit("body length".into()))?;
        let remaining = limit
            .checked_sub(used)
            .ok_or_else(|| Error::Limit("body length".into()))?;
        if remaining == 0 {
            let mut extra = [0_u8; 1];
            let mut state = ReadState::Interrupted;
            for _ in 0..=MAX_CONSECUTIVE_EINTR {
                match reader.read(&mut extra) {
                    Ok(0) => {
                        state = ReadState::Complete;
                        break;
                    }
                    Ok(_) => {
                        state = ReadState::Truncated;
                        break;
                    }
                    Err(ref err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => {
                        state = ReadState::Interrupted;
                        break;
                    }
                }
            }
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
                eintr_count = 0;
                let chunk = target
                    .get(..received)
                    .ok_or_else(|| Error::Limit("reader returned invalid length".into()))?;
                bytes
                    .try_reserve(chunk.len())
                    .map_err(|_| Error::Limit("body allocation".into()))?;
                bytes.extend_from_slice(chunk);
            }
            Err(ref err)
                if err.kind() == std::io::ErrorKind::Interrupted
                    && eintr_count < MAX_CONSECUTIVE_EINTR =>
            {
                eintr_count = eintr_count.saturating_add(1);
                continue;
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
    Cached(Received),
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

    pub fn use_filing_cache(&mut self, cache: FilingCache) {
        if let Self::Live(provider) = self {
            provider.filing_cache = Some(Arc::new(cache));
        }
    }

    pub fn worker(&self) -> Option<Self> {
        match self {
            Self::Live(provider) => Some(Self::Live(provider.clone())),
            Self::Fixture(_) => None,
        }
    }

    /// Live provider set used only by the explicit market-evidence command.
    /// The ordinary refresh keeps its existing FMP-only market-data route.
    pub fn live_market_evidence(
        policy: &Policy,
        selected: &[MarketProvider],
        allow_demo: bool,
    ) -> Self {
        Self::Live(Box::new(LiveProvider::new_market_evidence(
            policy, selected, allow_demo,
        )))
    }

    pub fn synthetic(&self) -> bool {
        matches!(self, Self::Fixture(_))
    }

    pub fn fetch(&mut self, request: &Request) -> Result<Delivery> {
        match self {
            Self::Fixture(provider) => provider.fetch(request),
            Self::Live(provider) => provider.fetch(request, None),
        }
    }

    pub fn fetch_controlled(
        &mut self,
        request: &Request,
        control: &mut dyn DurableRequestControl,
    ) -> Result<Delivery> {
        match self {
            Self::Fixture(provider) => provider.fetch(request),
            Self::Live(provider) => provider.fetch(request, Some(control)),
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
            Service::TwelveData => "twelve_data",
            Service::Eodhd => "eodhd",
            Service::Fred => "fred",
            Service::Sec => "sec",
            Service::Sponsor => "ssga",
            Service::LocalEtf => "local_etf",
            Service::Alpaca => "alpaca",
            Service::NasdaqTrader => "nasdaq_trader",
            Service::Shiller => "shiller",
            Service::GroupedDaily => "grouped_daily",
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
        "fmp"
            | "twelve_data"
            | "eodhd"
            | "fred"
            | "sec"
            | "local_etf"
            | "alpaca"
            | "ssga"
            | "nasdaq_trader"
            | "shiller"
            | "grouped_daily"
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

#[derive(Clone)]
struct Credentials {
    fmp: Option<String>,
    twelve_data: Option<String>,
    eodhd: Option<String>,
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
            twelve_data: None,
            eodhd: None,
            fred: env_value("FRED_API_KEY"),
            sec: env_value("SEC_USER_AGENT"),
            alpaca_key_id: env_value("APCA_API_KEY_ID"),
            alpaca_secret: env_value("APCA_API_SECRET_KEY"),
        }
    }

    fn for_market_evidence(selected: &[MarketProvider], allow_demo: bool) -> Self {
        let selected = selected.iter().copied().collect::<BTreeSet<_>>();
        Self {
            fmp: selected
                .contains(&MarketProvider::Fmp)
                .then(|| env_value("FMP_API_KEY"))
                .flatten(),
            twelve_data: selected
                .contains(&MarketProvider::TwelveData)
                .then(|| {
                    env_value("TWELVE_DATA_API_KEY")
                        .or_else(|| allow_demo.then(|| "demo".to_owned()))
                })
                .flatten(),
            // Both providers document/test AAPL as the public demo control.
            eodhd: selected
                .contains(&MarketProvider::Eodhd)
                .then(|| env_value("EODHD_API_KEY").or_else(|| allow_demo.then(|| "demo".into())))
                .flatten(),
            fred: None,
            sec: None,
            alpaca_key_id: None,
            alpaca_secret: None,
        }
    }

    fn get(&self, service: Service) -> Option<&str> {
        match service {
            Service::Fmp => self.fmp.as_deref(),
            Service::TwelveData => self.twelve_data.as_deref(),
            Service::Eodhd => self.eodhd.as_deref(),
            Service::Fred => self.fred.as_deref(),
            Service::Sec => self.sec.as_deref(),
            Service::Sponsor
            | Service::LocalEtf
            | Service::NasdaqTrader
            | Service::Shiller
            | Service::GroupedDaily => None,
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
            _ => self
                .get(service)
                .filter(|value| *value != "demo")
                .into_iter()
                .collect(),
        }
    }
}

/// A credential from the environment, or else from the keys file. The
/// environment always wins. Values are never logged or stored.
fn env_value(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .or_else(|| keys_file().get(name).cloned())
        .filter(|value| usable_credential(value))
}

fn usable_credential(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 1024 && !value.chars().any(char::is_control)
}

const MAX_KEYS_FILE_BYTES: u64 = 64 * 1024;

/// `KEY=value` lines (an optional leading `export ` and surrounding quotes are
/// allowed) from `$SCREENER_KEYS_FILE`, else `keys.env`, else `.env.screener`
/// in the working directory. Read once; unreadable or oversized files count
/// as absent.
fn keys_file() -> &'static BTreeMap<String, String> {
    static KEYS: std::sync::OnceLock<BTreeMap<String, String>> = std::sync::OnceLock::new();
    KEYS.get_or_init(|| {
        let candidates: Vec<std::path::PathBuf> = std::env::var_os("SCREENER_KEYS_FILE")
            .map(std::path::PathBuf::from)
            .into_iter()
            .chain([
                std::path::PathBuf::from("keys.env"),
                std::path::PathBuf::from(".env.screener"),
            ])
            .collect();
        candidates
            .iter()
            .find_map(|path| read_keys_file(path))
            .unwrap_or_default()
    })
}

fn read_keys_file(path: &std::path::Path) -> Option<BTreeMap<String, String>> {
    use std::io::Read as _;
    let mut text = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_KEYS_FILE_BYTES.saturating_add(1))
        .read_to_string(&mut text)
        .ok()?;
    if u64::try_from(text.len()).unwrap_or(u64::MAX) > MAX_KEYS_FILE_BYTES {
        return None;
    }
    Some(parse_keys(&text))
}

fn parse_keys(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(|line| {
            let line = line.strip_prefix("export ").unwrap_or(line);
            let (key, value) = line.split_once('=')?;
            let key = key.trim();
            let value = value.trim();
            let value = value
                .strip_prefix('"')
                .and_then(|inner| inner.strip_suffix('"'))
                .or_else(|| {
                    value
                        .strip_prefix('\'')
                        .and_then(|inner| inner.strip_suffix('\''))
                })
                .unwrap_or(value);
            (!key.is_empty()
                && key
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'))
            .then(|| (key.to_owned(), value.to_owned()))
        })
        .collect()
}

#[cfg(test)]
mod keys_file_tests {
    use super::parse_keys;

    #[test]
    fn parses_export_quotes_and_comments() {
        let keys = parse_keys(
            "# keys\nexport APCA_API_KEY_ID=\"AK123\"\nFRED_API_KEY='abc'\nSEC_USER_AGENT=Lewis Prior me@example.com\nnot a line\nlower=x\n",
        );
        assert_eq!(
            keys.get("APCA_API_KEY_ID").map(String::as_str),
            Some("AK123")
        );
        assert_eq!(keys.get("FRED_API_KEY").map(String::as_str), Some("abc"));
        assert_eq!(
            keys.get("SEC_USER_AGENT").map(String::as_str),
            Some("Lewis Prior me@example.com")
        );
        assert!(!keys.contains_key("lower"));
        assert_eq!(keys.len(), 3);
    }
}

struct FinishGuard<'a> {
    control: &'a mut dyn DurableRequestControl,
    provider: MarketProvider,
    active: bool,
}

impl FinishGuard<'_> {
    fn control_mut(&mut self) -> &mut dyn DurableRequestControl {
        self.control
    }

    fn disarm(&mut self) {
        self.active = false;
    }

    fn finish(mut self) -> Result<()> {
        if !self.active {
            return Ok(());
        }
        self.active = false;
        self.control.finish_request(self.provider)
    }
}

impl Drop for FinishGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            drop(self.control.finish_request(self.provider));
        }
    }
}

#[derive(Clone)]
pub(super) struct LiveProvider {
    agent: ureq::Agent,
    credentials: Credentials,
    fmp_pacing: Arc<RequestPacing>,
    twelve_data_pacing: Arc<RequestPacing>,
    eodhd_pacing: Arc<RequestPacing>,
    fred_pacing: Arc<RequestPacing>,
    sec_pacing: Arc<RequestPacing>,
    sponsor_pacing: Arc<RequestPacing>,
    alpaca_pacing: Arc<RequestPacing>,
    nasdaq_trader_pacing: Arc<RequestPacing>,
    shiller_pacing: Arc<RequestPacing>,
    filing_cache: Option<Arc<FilingCache>>,
    allow_demo: bool,
    selected_market: Option<BTreeSet<MarketProvider>>,
}

impl LiveProvider {
    fn new(policy: &Policy, include_fmp: bool) -> Self {
        Self::configured(policy, include_fmp, false)
    }

    fn new_market_evidence(policy: &Policy, selected: &[MarketProvider], allow_demo: bool) -> Self {
        Self::configured_with_credentials(
            policy,
            Credentials::for_market_evidence(selected, allow_demo),
            allow_demo,
            Some(selected.iter().copied().collect()),
        )
    }

    fn configured(policy: &Policy, include_fmp: bool, allow_demo: bool) -> Self {
        Self::configured_with_credentials(
            policy,
            Credentials::from_env(include_fmp),
            allow_demo,
            None,
        )
    }

    fn configured_with_credentials(
        policy: &Policy,
        credentials: Credentials,
        allow_demo: bool,
        selected_market: Option<BTreeSet<MarketProvider>>,
    ) -> Self {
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
        let feed_spacing = Duration::from_millis(policy.data.feed_spacing_ms);
        Self {
            agent: config.into(),
            credentials,
            fmp_pacing: Arc::new(RequestPacing::new(feed_spacing.max(Duration::from_secs(1)))),
            twelve_data_pacing: Arc::new(RequestPacing::new(TWELVE_DATA_FREE_SPACING)),
            eodhd_pacing: Arc::new(RequestPacing::new(EODHD_FREE_SPACING)),
            fred_pacing: Arc::new(RequestPacing::new(Duration::from_millis(
                policy.data.feed_spacing_ms.max(505),
            ))),
            sec_pacing: Arc::new(RequestPacing::new(Duration::from_millis(
                policy.data.sec_spacing_ms,
            ))),
            sponsor_pacing: Arc::new(RequestPacing::new(feed_spacing)),
            alpaca_pacing: Arc::new(RequestPacing::new(Duration::from_millis(
                policy.data.feed_spacing_ms.max(305),
            ))),
            nasdaq_trader_pacing: Arc::new(RequestPacing::new(feed_spacing)),
            shiller_pacing: Arc::new(RequestPacing::new(feed_spacing)),
            filing_cache: None,
            allow_demo,
            selected_market,
        }
    }

    fn fetch(
        &mut self,
        request: &Request,
        durable_control: Option<&mut dyn DurableRequestControl>,
    ) -> Result<Delivery> {
        if matches!(request.service, Service::LocalEtf | Service::GroupedDaily) {
            return Ok(Delivery::NotConfigured {
                detail: "local-only dataset does not use live HTTP transport".into(),
            });
        }
        if let Some(cache) = &self.filing_cache
            && let Some(body) = cache.find(request)?
        {
            return Ok(Delivery::Cached(body));
        }
        if let Some(pacing) = self.pacing(request.service)
            && let Some(detail) = pacing.active_cooldown()?
        {
            return Ok(Delivery::Throttled { detail });
        }
        if let Some(provider) = market_provider(request.service)
            && self
                .selected_market
                .as_ref()
                .is_some_and(|selected| !selected.contains(&provider))
        {
            return Ok(Delivery::NotConfigured {
                detail: "provider was not selected; no request sent".into(),
            });
        }
        let configured_credential = self.credentials.get(request.service);
        let demo_credential = configured_credential == Some("demo");
        if !matches!(
            request.service,
            Service::Sponsor | Service::NasdaqTrader | Service::Shiller | Service::GroupedDaily
        ) && (configured_credential.is_none()
            || (demo_credential && (!self.allow_demo || !demo_request_allowed(request))))
        {
            let detail = if demo_credential && !demo_request_allowed(request) {
                "demo credentials are not approved for this provider endpoint or symbol; no request sent".to_owned()
            } else if demo_credential && !self.allow_demo {
                "demo credentials require explicit demo mode; no request sent".to_owned()
            } else {
                let name = match request.service {
                    Service::Fmp => "FMP_API_KEY",
                    Service::TwelveData => "TWELVE_DATA_API_KEY",
                    Service::Eodhd => "EODHD_API_KEY",
                    Service::Fred => "FRED_API_KEY",
                    Service::Sec => "SEC_USER_AGENT",
                    Service::Sponsor => "public sponsor source",
                    Service::LocalEtf => "local ETF path",
                    Service::Alpaca => "APCA_API_KEY_ID and APCA_API_SECRET_KEY",
                    Service::NasdaqTrader => "public Nasdaq Trader symbol directory",
                    Service::Shiller => "public Shiller macro valuation feed",
                    Service::GroupedDaily => "local grouped-daily flat file",
                };
                format!("{name} is missing or invalid; no request sent")
            };
            return Ok(Delivery::NotConfigured { detail });
        }
        let mut finish_guard = if let (Some(provider), Some(control)) =
            (market_provider(request.service), durable_control)
        {
            let now = utc_now()?;
            if !control.reserve_request(provider, &now)? {
                return Ok(Delivery::Throttled {
                    detail: "persistent provider cooldown active; request skipped without network access".into(),
                });
            }
            Some(FinishGuard {
                control,
                provider,
                active: true,
            })
        } else {
            None
        };
        // When `finish_guard` is active, durable control already paced and reserved the request.
        if finish_guard.is_none()
            && let Some(pacing) = self.pacing(request.service)
            && let Some(detail) = pacing.reserve()?
        {
            return Ok(Delivery::Throttled { detail });
        }
        if let Some(guard) = finish_guard.as_mut() {
            let confirm_now = utc_now()?;
            let provider = guard.provider;
            if !guard
                .control_mut()
                .confirm_request(provider, &confirm_now)?
            {
                guard.disarm();
                return Ok(Delivery::Throttled {
                    detail:
                        "durable request reservation expired or was superseded before HTTP send"
                            .into(),
                });
            }
        }
        let response = self.call(request);
        let result = (|| {
            let timestamp = time::OffsetDateTime::now_utc()
                .format(&time::format_description::well_known::Rfc3339)
                .map_err(|_| Error::Invalid("failed to format retrieval time".into()))?;
            match response {
                Ok(mut response) => {
                    let status = response.status().as_u16();
                    let retry_after = response
                        .headers()
                        .get("retry-after")
                        .and_then(|value| value.to_str().ok())
                        .map(str::to_owned);
                    let is_gzip = response
                        .headers()
                        .get("content-encoding")
                        .and_then(|value| value.to_str().ok())
                        .is_some_and(|value| {
                            value
                                .split(',')
                                .any(|part| part.trim().eq_ignore_ascii_case("gzip"))
                        });
                    let mut cooldown = if status == 429 || (status == 503 && retry_after.is_some())
                    {
                        let (cooldown, persisted) =
                            self.register_cooldown(request.service, retry_after.as_deref())?;
                        if let Some(guard) = finish_guard.as_mut() {
                            let provider = guard.provider;
                            persist_market_cooldown(guard.control_mut(), provider, persisted)?;
                        }
                        Some(cooldown)
                    } else {
                        None
                    };
                    let read_limit = if (200..=299).contains(&status) {
                        MAX_PAYLOAD_BYTES
                    } else {
                        MAX_ERROR_BODY_BYTES
                    };
                    let read = if is_gzip {
                        read_bounded(
                            flate2::read::GzDecoder::new(response.body_mut().as_reader()),
                            read_limit,
                        )?
                    } else {
                        read_bounded(response.body_mut().as_reader(), read_limit)?
                    };
                    let api_rate_limited = status == 200
                        && market_provider(request.service).is_some()
                        && provider_body_is_rate_limited(request.service, &read.bytes);
                    let sec_rate_limited =
                        request.service == Service::Sec && sec_rate_limit_page(status, &read.bytes);
                    if (api_rate_limited || sec_rate_limited) && cooldown.is_none() {
                        let retry_after = retry_after.as_deref();
                        let (duration, persisted) =
                            self.register_cooldown(request.service, retry_after)?;
                        if let Some(guard) = finish_guard.as_mut() {
                            let provider = guard.provider;
                            persist_market_cooldown(guard.control_mut(), provider, persisted)?;
                        }
                        cooldown = Some(duration);
                    }
                    let mut delivery = if sec_rate_limited {
                        Delivery::Failed {
                            body: None,
                            code: "rate_limited",
                            detail: "HTTP 403; SEC request rate threshold exceeded".into(),
                            retry: Retry::Stop,
                        }
                    } else if api_rate_limited {
                        Delivery::Failed {
                            body: None,
                            code: "rate_limited",
                            detail: "provider returned a rate-limit error in an HTTP 200 response; body discarded and cooldown recorded".into(),
                            retry: Retry::Stop,
                        }
                    } else {
                        classify_body(
                            read,
                            &timestamp,
                            status,
                            Retry::Allowed,
                            &self.credentials.values(request.service),
                            true,
                        )?
                    };
                    if demo_credential
                        && matches!(status, 401..=403)
                        && let Delivery::Failed { code, detail, .. } = &mut delivery
                    {
                        *code = "demo_credential_restricted";
                        *detail =
                            "provider denied the documented demo control; response body discarded"
                                .into();
                    }
                    if let (Some(cooldown), Delivery::Failed { detail, .. }) =
                        (cooldown, &mut delivery)
                    {
                        *detail = cooldown.map_or_else(
                            || {
                                format!(
                                    "{detail}; provider disabled for the remainder of this refresh"
                                )
                            },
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
                    detail: "transport or timeout failure; sensitive request details suppressed"
                        .into(),
                    retry: Retry::Allowed,
                }),
            }
        })();
        if let Some(guard) = finish_guard
            && let Err(finish_err) = guard.finish()
        {
            return match result {
                Err(orig_err) => Err(orig_err),
                Ok(_) => Err(finish_err),
            };
        }
        result
    }

    fn register_cooldown(
        &self,
        service: Service,
        retry_after: Option<&str>,
    ) -> Result<(Option<Duration>, Option<Duration>)> {
        let now = time::OffsetDateTime::now_utc();
        let cooldown = cooldown_from_retry_after(retry_after, now);
        let persisted = persisted_hold(retry_after, now);
        let until = cooldown.and_then(|duration| Instant::now().checked_add(duration));
        if let Some(pacing) = self.pacing(service) {
            pacing.apply_cooldown(until)?;
        }
        Ok((cooldown, persisted))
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
            Service::TwelveData => format!("https://api.twelvedata.com/{}", request.endpoint),
            Service::Eodhd => format!("https://eodhd.com/api/{}", request.endpoint),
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
            Service::LocalEtf | Service::GroupedDaily => String::new(),
            Service::Alpaca => format!("https://data.alpaca.markets/{}", request.endpoint),
            Service::NasdaqTrader => format!("https://www.nasdaqtrader.com/{}", request.endpoint),
            Service::Shiller => format!("https://img1.wsimg.com/{}", request.endpoint),
        };
        let mut builder = self
            .agent
            .get(&url)
            .header(
                "Accept",
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet, application/json, text/html, text/plain",
            )
            .header("Accept-Encoding", "gzip");
        if let Some(secret) = self.credentials.get(request.service) {
            builder = match request.service {
                Service::Fmp => builder.query("apikey", secret),
                Service::TwelveData => builder.query("apikey", secret),
                Service::Eodhd => builder.query("api_token", secret),
                Service::Fred => builder.query("api_key", secret),
                Service::Sec => builder.header("User-Agent", secret),
                Service::Sponsor
                | Service::LocalEtf
                | Service::NasdaqTrader
                | Service::Shiller
                | Service::GroupedDaily => builder,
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

    fn pacing(&self, service: Service) -> Option<&RequestPacing> {
        match service {
            Service::Fmp => Some(&self.fmp_pacing),
            Service::TwelveData => Some(&self.twelve_data_pacing),
            Service::Eodhd => Some(&self.eodhd_pacing),
            Service::Fred => Some(&self.fred_pacing),
            Service::Sec => Some(&self.sec_pacing),
            Service::Sponsor => Some(&self.sponsor_pacing),
            Service::Alpaca => Some(&self.alpaca_pacing),
            Service::NasdaqTrader => Some(&self.nasdaq_trader_pacing),
            Service::Shiller => Some(&self.shiller_pacing),
            Service::LocalEtf | Service::GroupedDaily => None,
        }
    }
}

fn sec_rate_limit_page(status: u16, body: &[u8]) -> bool {
    const THRESHOLD: &[u8] = b"request rate threshold exceeded";
    status == 403
        && body
            .windows(THRESHOLD.len())
            .any(|part| part.eq_ignore_ascii_case(THRESHOLD))
}

fn demo_request_allowed(request: &Request) -> bool {
    request.subject.as_deref() == Some("AAPL")
        && match request.service {
            Service::TwelveData => matches!(request.endpoint.as_str(), "time_series" | "splits"),
            Service::Eodhd => matches!(request.endpoint.as_str(), "eod/AAPL.US" | "splits/AAPL.US"),
            _ => false,
        }
}

fn provider_body_is_rate_limited(service: Service, body: &[u8]) -> bool {
    if !matches!(service, Service::Fmp | Service::TwelveData | Service::Eodhd)
        || body.len() > MAX_RATE_LIMIT_BODY_BYTES
    {
        return false;
    }
    if body
        .iter()
        .copied()
        .find(|byte| !byte.is_ascii_whitespace())
        != Some(b'{')
    {
        return false;
    }
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return false;
    };
    let status_error = value
        .get("status")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|status| status.eq_ignore_ascii_case("error"));
    let code_is_429 = value.get("code").and_then(|code| {
        code.as_u64()
            .or_else(|| code.as_str().and_then(|text| text.parse().ok()))
    }) == Some(429);
    let message_rate_limited = status_error
        && value
            .get("message")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|message| {
                let message = message.to_ascii_lowercase();
                message.contains("rate limit") || message.contains("too many requests")
            });
    code_is_429 || message_rate_limited
}

fn persist_market_cooldown(
    control: &mut dyn DurableRequestControl,
    provider: MarketProvider,
    cooldown: Option<Duration>,
) -> Result<()> {
    let until = cooldown.map(format_utc_after).transpose()?;
    control.register_cooldown(provider, until.as_deref())
}

fn market_provider(service: Service) -> Option<MarketProvider> {
    match service {
        Service::Fmp => Some(MarketProvider::Fmp),
        Service::TwelveData => Some(MarketProvider::TwelveData),
        Service::Eodhd => Some(MarketProvider::Eodhd),
        Service::Fred
        | Service::Sec
        | Service::Sponsor
        | Service::LocalEtf
        | Service::Alpaca
        | Service::NasdaqTrader
        | Service::Shiller
        | Service::GroupedDaily => None,
    }
}

fn utc_now() -> Result<String> {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .map_err(|_| Error::Invalid("failed to format request control time".into()))
}

fn format_utc_after(duration: Duration) -> Result<String> {
    let seconds = i64::try_from(duration.as_secs())
        .map_err(|_| Error::Limit("provider cooldown seconds".into()))?;
    let deadline = time::OffsetDateTime::now_utc()
        .checked_add(time::Duration::seconds(seconds))
        .ok_or_else(|| Error::Limit("provider cooldown deadline overflow".into()))?;
    deadline
        .format(&time::format_description::well_known::Rfc3339)
        .map_err(|_| Error::Invalid("failed to format provider cooldown".into()))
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
            retry: if matches!(status, 500 | 502 | 503 | 504) {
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

const MAX_PERSISTED_HOLD: Duration = Duration::from_secs(24 * 60 * 60);

fn persisted_hold(retry_after: Option<&str>, now: time::OffsetDateTime) -> Option<Duration> {
    let cooldown = cooldown_from_retry_after(retry_after, now);
    if cooldown.is_some() {
        return cooldown;
    }
    let value = retry_after?.trim();
    let seconds = if value.bytes().all(|byte| byte.is_ascii_digit()) {
        value.parse::<u64>().ok()?
    } else {
        let retry_at =
            time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc2822)
                .ok()?;
        u64::try_from(
            retry_at
                .unix_timestamp()
                .checked_sub(now.unix_timestamp())?,
        )
        .ok()?
    };
    (seconds <= MAX_PERSISTED_HOLD.as_secs()).then(|| Duration::from_secs(seconds))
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
    use std::collections::BTreeSet;
    use std::time::Duration;

    use super::{
        Credentials, DEFAULT_429_COOLDOWN, Delivery, LiveProvider, ReadBody, ReadState, Request,
        Retry, Service, classify_body, cooldown_from_retry_after, demo_request_allowed,
        persist_market_cooldown, persisted_hold, provider_body_is_rate_limited,
    };
    use crate::model::Dataset;
    use crate::sources::{DurableRequestControl, MarketProvider};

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
    fn oversized_retry_after_persists_a_timed_hold_until_the_ceiling()
    -> Result<(), Box<dyn std::error::Error>> {
        let now =
            time::OffsetDateTime::parse(TIME, &time::format_description::well_known::Rfc3339)?;
        assert_eq!(
            persisted_hold(Some("1800"), now),
            Some(Duration::from_secs(1800))
        );
        assert_eq!(
            persisted_hold(Some("86400"), now),
            Some(Duration::from_secs(86_400))
        );
        assert_eq!(persisted_hold(Some("86401"), now), None);
        assert_eq!(persisted_hold(Some("99999999999999999999999"), now), None);
        assert_eq!(
            persisted_hold(Some("45"), now),
            Some(Duration::from_secs(45))
        );
        assert_eq!(persisted_hold(None, now), Some(DEFAULT_429_COOLDOWN));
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
    fn api_body_rate_limit_is_detected_and_persisted() -> Result<(), Box<dyn std::error::Error>> {
        let body = br#"{"code":429,"message":"API credits exhausted","status":"error"}"#;
        assert!(provider_body_is_rate_limited(Service::TwelveData, body));
        assert!(provider_body_is_rate_limited(
            Service::Eodhd,
            br#"{"status":"error","message":"Too many requests"}"#
        ));
        assert!(!provider_body_is_rate_limited(
            Service::TwelveData,
            br#"{"code":403,"message":"Demo endpoint unavailable","status":"error"}"#
        ));
        assert!(!provider_body_is_rate_limited(
            Service::TwelveData,
            br#"{"status":"ok","message":"429 historical observations"}"#
        ));

        #[derive(Default)]
        struct CooldownControl {
            deadline: Option<String>,
            held: bool,
        }
        impl DurableRequestControl for CooldownControl {
            fn reserve_request(
                &mut self,
                _: MarketProvider,
                _: &str,
            ) -> crate::error::Result<bool> {
                Ok(!self.held)
            }

            fn register_cooldown(
                &mut self,
                _: MarketProvider,
                until: Option<&str>,
            ) -> crate::error::Result<()> {
                self.deadline = until.map(str::to_owned);
                self.held = true;
                Ok(())
            }
        }
        let mut control = CooldownControl::default();
        persist_market_cooldown(
            &mut control,
            MarketProvider::TwelveData,
            Some(Duration::from_secs(60)),
        )?;
        assert!(control.deadline.is_some());
        assert!(!control.reserve_request(MarketProvider::TwelveData, TIME)?);
        persist_market_cooldown(&mut control, MarketProvider::Eodhd, None)?;
        assert_eq!(control.deadline, None);
        assert!(!control.reserve_request(MarketProvider::Eodhd, TIME)?);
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
                twelve_data: None,
                eodhd: None,
                fred: None,
                sec: None,
                alpaca_key_id: None,
                alpaca_secret: None,
            },
            fmp_pacing: std::sync::Arc::new(super::RequestPacing::new(Duration::ZERO)),
            twelve_data_pacing: std::sync::Arc::new(super::RequestPacing::new(Duration::ZERO)),
            eodhd_pacing: std::sync::Arc::new(super::RequestPacing::new(Duration::ZERO)),
            fred_pacing: std::sync::Arc::new(super::RequestPacing::new(Duration::ZERO)),
            sec_pacing: std::sync::Arc::new(super::RequestPacing::new(Duration::ZERO)),
            sponsor_pacing: std::sync::Arc::new(super::RequestPacing::new(Duration::ZERO)),
            alpaca_pacing: std::sync::Arc::new(super::RequestPacing::new(Duration::ZERO)),
            nasdaq_trader_pacing: std::sync::Arc::new(super::RequestPacing::new(Duration::ZERO)),
            shiller_pacing: std::sync::Arc::new(super::RequestPacing::new(Duration::ZERO)),
            filing_cache: None,
            allow_demo: false,
            selected_market: None,
        }
    }

    struct DenyRequestControl {
        reservations: usize,
        cooldowns: usize,
    }

    impl DurableRequestControl for DenyRequestControl {
        fn reserve_request(&mut self, _: MarketProvider, _: &str) -> crate::error::Result<bool> {
            self.reservations = self.reservations.saturating_add(1);
            Ok(false)
        }

        fn register_cooldown(
            &mut self,
            _: MarketProvider,
            _: Option<&str>,
        ) -> crate::error::Result<()> {
            self.cooldowns = self.cooldowns.saturating_add(1);
            Ok(())
        }
    }

    #[test]
    fn unselected_market_provider_is_skipped_before_transport()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut provider = offline_live_provider();
        provider.selected_market = Some(BTreeSet::from([MarketProvider::TwelveData]));
        provider.credentials.fmp = Some("private-fmp-key".into());
        let delivery = provider.fetch(
            &Request {
                dataset: Dataset::Prices,
                subject: Some("AAPL".into()),
                service: Service::Fmp,
                endpoint: "historical-price-eod/non-split-adjusted".into(),
                query: Vec::new(),
            },
            None,
        )?;
        match delivery {
            Delivery::NotConfigured { detail } => assert!(detail.contains("not selected")),
            _ => return Err("unselected provider was not skipped".into()),
        }
        Ok(())
    }

    #[test]
    fn persistent_cooldown_denial_skips_provider_http() -> Result<(), Box<dyn std::error::Error>> {
        let mut provider = offline_live_provider();
        provider.selected_market = Some(BTreeSet::from([MarketProvider::Eodhd]));
        provider.credentials.eodhd = Some("private-eodhd-key".into());
        let mut control = DenyRequestControl {
            reservations: 0,
            cooldowns: 0,
        };
        let delivery = provider.fetch(
            &Request {
                dataset: Dataset::Prices,
                subject: Some("AAPL".into()),
                service: Service::Eodhd,
                endpoint: "eod/AAPL.US".into(),
                query: vec![
                    ("from", "2020-01-01".into()),
                    ("to", "2026-12-07".into()),
                    ("period", "d".into()),
                    ("fmt", "json".into()),
                ],
            },
            Some(&mut control),
        )?;
        assert!(matches!(delivery, Delivery::Throttled { .. }));
        assert_eq!(control.reservations, 1);
        assert_eq!(control.cooldowns, 0);
        Ok(())
    }

    #[test]
    fn demo_credentials_are_aapl_only_for_documented_market_endpoints() {
        let request = |service, dataset, endpoint: &str| Request {
            dataset,
            subject: Some("AAPL".into()),
            service,
            endpoint: endpoint.into(),
            query: Vec::new(),
        };
        assert!(demo_request_allowed(&request(
            Service::Eodhd,
            Dataset::Prices,
            "eod/AAPL.US"
        )));
        assert!(demo_request_allowed(&request(
            Service::Eodhd,
            Dataset::Splits,
            "splits/AAPL.US"
        )));
        assert!(demo_request_allowed(&request(
            Service::TwelveData,
            Dataset::Prices,
            "time_series"
        )));
        assert!(demo_request_allowed(&request(
            Service::TwelveData,
            Dataset::Splits,
            "splits"
        )));
        let mut other = request(Service::TwelveData, Dataset::Prices, "time_series");
        other.subject = Some("O".into());
        assert!(!demo_request_allowed(&other));
    }

    #[test]
    fn public_demo_literal_is_not_treated_as_private_credential() {
        let mut credentials = Credentials {
            fmp: None,
            twelve_data: None,
            eodhd: Some("demo".into()),
            fred: None,
            sec: None,
            alpaca_key_id: None,
            alpaca_secret: None,
        };
        assert!(credentials.values(Service::Eodhd).is_empty());
        credentials.eodhd = Some("synthetic-private-key".into());
        assert_eq!(
            credentials.values(Service::Eodhd),
            vec!["synthetic-private-key"]
        );
    }

    #[test]
    fn missing_alpaca_credentials_skip_both_request_families_without_network()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut provider = offline_live_provider();
        for (dataset, endpoint) in [
            (Dataset::Prices, "v2/stocks/bars"),
            (Dataset::Splits, "v1/corporate-actions"),
        ] {
            let response = provider.fetch(
                &Request {
                    dataset,
                    subject: None,
                    service: Service::Alpaca,
                    endpoint: endpoint.into(),
                    query: Vec::new(),
                },
                None,
            )?;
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
        let provider = offline_live_provider();
        let mut worker = provider.clone();
        assert_eq!(
            provider.register_cooldown(Service::Alpaca, Some("90"))?.0,
            Some(Duration::from_secs(90))
        );
        for (dataset, endpoint) in [
            (Dataset::Prices, "v2/stocks/bars"),
            (Dataset::Splits, "v1/corporate-actions"),
        ] {
            let response = worker.fetch(
                &Request {
                    dataset,
                    subject: None,
                    service: Service::Alpaca,
                    endpoint: endpoint.into(),
                    query: Vec::new(),
                },
                None,
            )?;
            assert!(matches!(response, Delivery::Throttled { .. }));
        }
        Ok(())
    }

    #[test]
    fn live_provider_cooldown_is_monotonic_and_shared_across_workers()
    -> Result<(), Box<dyn std::error::Error>> {
        let provider = offline_live_provider();
        let worker = provider.clone();
        assert_eq!(
            provider.register_cooldown(Service::Fmp, Some("300"))?.0,
            Some(Duration::from_secs(300))
        );
        let first_deadline = worker
            .fmp_pacing
            .cooldown_until()?
            .ok_or("missing FMP timed cooldown")?;
        provider.register_cooldown(Service::Fmp, Some("5"))?;
        let after_short = worker
            .fmp_pacing
            .cooldown_until()?
            .ok_or("missing FMP timed cooldown after short")?;
        assert!(after_short >= first_deadline);
        // Oversized Retry-After produces indefinite hold (None), which must not be downgraded.
        assert_eq!(
            provider.register_cooldown(Service::Fmp, Some("86400"))?.0,
            None
        );
        assert!(worker.fmp_pacing.has_indefinite_cooldown()?);
        provider.register_cooldown(Service::Fmp, Some("5"))?;
        assert!(worker.fmp_pacing.has_indefinite_cooldown()?);
        Ok(())
    }

    #[test]
    fn expired_durable_reservation_is_fenced_before_http_send()
    -> Result<(), Box<dyn std::error::Error>> {
        struct StaleFenceControl;
        impl DurableRequestControl for StaleFenceControl {
            fn reserve_request(
                &mut self,
                _provider: MarketProvider,
                _now_utc: &str,
            ) -> crate::error::Result<bool> {
                Ok(true)
            }
            fn confirm_request(
                &mut self,
                _provider: MarketProvider,
                _now_utc: &str,
            ) -> crate::error::Result<bool> {
                Ok(false)
            }
            fn register_cooldown(
                &mut self,
                _provider: MarketProvider,
                _until_utc: Option<&str>,
            ) -> crate::error::Result<()> {
                Ok(())
            }
        }
        let mut provider = offline_live_provider();
        provider.credentials.fmp = Some("test-key".into());
        let mut control = StaleFenceControl;
        let response = provider.fetch(
            &Request {
                dataset: Dataset::Prices,
                subject: Some("AAPL".into()),
                service: Service::Fmp,
                endpoint: "historical-price-eod/non-split-adjusted".into(),
                query: Vec::new(),
            },
            Some(&mut control),
        )?;
        assert!(matches!(response, Delivery::Throttled { .. }));
        Ok(())
    }
}
