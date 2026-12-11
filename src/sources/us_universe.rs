//! Full-US operating-equity listing discovery, deterministic security
//! filtering, CIK multi-class grouping, and market-cap tiering.
//!
//! Pure parsers and classification rules run over bounded payloads from:
//! - SEC `files/company_tickers_exchange.json`
//! - Nasdaq Trader `dynamic/SymDir/nasdaqlisted.txt`
//! - Nasdaq Trader `dynamic/SymDir/otherlisted.txt`

use std::collections::{BTreeMap, BTreeSet};

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{Error, Result};
use crate::model::{
    Dataset, ExcludedSponsorPosition, MAX_ISSUERS, MAX_SECURITIES, MarketCapTier, RawPayload,
    SecFilerType, Universe, validate_date,
};

use super::collect::Collector;
use super::parse::{self, MAX_TEXT, add_gap};
use super::transport::{Provider, Request, Service};

pub const MAX_EXCHANGE_TICKER_ROWS: usize = 50_000;
pub const MAX_COMBINED_LISTINGS: usize = MAX_EXCHANGE_TICKER_ROWS.saturating_mul(2);
pub const MAX_EXCLUDED_LISTINGS: usize = MAX_COMBINED_LISTINGS;
const MAX_PIPE_LINES: usize = MAX_EXCHANGE_TICKER_ROWS.saturating_mul(2);
const MAX_SEC_FIELDS: usize = 64;
const MAX_SYMBOL_LEN: usize = 24;
const MAX_MALFORMED_DIRECTORY_ROWS: usize = 50;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecExchangeTickerEntry {
    pub cik: String,
    pub name: String,
    pub ticker: String,
    pub exchange: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NasdaqTraderFeed {
    NasdaqListed,
    OtherListed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ListingIssueClass {
    OperatingCommon,
    Etf,
    NextShares,
    TestIssue,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NasdaqTraderListing {
    pub feed: NasdaqTraderFeed,
    pub symbol: String,
    pub cqs_symbol: Option<String>,
    pub nasdaq_symbol: Option<String>,
    pub name: String,
    pub exchange: String,
    pub exchange_code: String,
    pub market_category: Option<String>,
    pub financial_status: Option<String>,
    pub round_lot_size: Option<u32>,
    pub issue_class: ListingIssueClass,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CikMetadata {
    pub sic_code: Option<u32>,
    pub filer_type: SecFilerType,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForeignIssuerPolicy {
    #[default]
    Exclude,
    Include,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecCikRequirement {
    #[default]
    Optional,
    Required,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsUniverseFilterConfig {
    pub foreign_issuers: ForeignIssuerPolicy,
    pub sec_cik: SecCikRequirement,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsEquityListing {
    pub ticker: String,
    pub canonical_ticker: String,
    pub name: String,
    pub exchange: String,
    pub cik: Option<String>,
    pub sic_code: Option<u32>,
    pub filer_type: SecFilerType,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsFilterResult {
    pub listings: Vec<UsEquityListing>,
    pub excluded: Vec<ExcludedSponsorPosition>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EquityIssuerKey {
    Cik(String),
    Provisional(String),
}

impl EquityIssuerKey {
    pub fn issuer_id(&self) -> String {
        match self {
            Self::Cik(cik) => format!("cik:{cik}"),
            Self::Provisional(ticker) => format!("provisional:{ticker}"),
        }
    }

    pub fn cik(&self) -> Option<&str> {
        match self {
            Self::Cik(cik) => Some(cik.as_str()),
            Self::Provisional(_) => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CikEquityGroup {
    pub issuer_key: EquityIssuerKey,
    pub primary_ticker: String,
    pub listings: Vec<UsEquityListing>,
}

impl CikEquityGroup {
    pub fn issuer_id(&self) -> String {
        self.issuer_key.issuer_id()
    }

    pub fn cik(&self) -> Option<&str> {
        self.issuer_key.cik()
    }

    pub fn share_class_count(&self) -> usize {
        self.listings.len()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsUniverseDiscovery {
    pub as_of: String,
    pub universe: Universe,
    pub listings: Vec<UsEquityListing>,
    pub groups: Vec<CikEquityGroup>,
    pub excluded: Vec<ExcludedSponsorPosition>,
}

#[derive(Clone, Copy)]
struct SecFieldIndices {
    cik: usize,
    name: usize,
    ticker: usize,
    exchange: usize,
}

/// Maps Nasdaq Trader exchange / market-category codes to canonical exchange names.
pub fn map_exchange_code(code: &str) -> String {
    match code.trim().to_ascii_uppercase().as_str() {
        "N" => "NYSE".into(),
        "A" => "NYSE American".into(),
        "P" => "NYSE Arca".into(),
        "Z" => "Cboe BZX".into(),
        "V" => "IEX".into(),
        "Q" | "G" | "S" => "NASDAQ".into(),
        other => other.to_owned(),
    }
}

/// Canonicalizes a ticker across SEC (`BRK-B`) and exchange (`BRK.B` / `BRK B`) formats.
pub fn canonical_ticker(symbol: &str) -> String {
    symbol
        .trim()
        .to_ascii_uppercase()
        .replace(['.', ' ', '/'], "-")
}

/// Parses SEC `files/company_tickers_exchange.json` into normalized entries.
pub fn parse_sec_ticker_exchange_map(payload: &RawPayload) -> Result<Vec<SecExchangeTickerEntry>> {
    let value = parse::json(payload)?;
    let fields = value
        .get("fields")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::Source("SEC ticker exchange map missing fields array".into()))?;
    let indices = sec_field_indices(fields)?;
    let rows = value
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::Source("SEC ticker exchange map missing data array".into()))?;
    if rows.len() > MAX_EXCHANGE_TICKER_ROWS {
        return Err(Error::Limit(format!(
            "SEC ticker exchange map exceeds {MAX_EXCHANGE_TICKER_ROWS} rows"
        )));
    }
    let mut entries = Vec::new();
    entries
        .try_reserve(rows.len())
        .map_err(|_| Error::Limit("SEC ticker exchange allocation".into()))?;
    let mut malformed = 0_usize;
    let mut first_error: Option<Error> = None;
    for row in rows {
        let parsed = row
            .as_array()
            .ok_or_else(|| Error::Source("SEC ticker exchange row must be an array".into()))
            .and_then(|cols| parse_sec_row(cols, indices));
        match parsed {
            Ok(entry) => entries.push(entry),
            Err(err) => {
                malformed = malformed.saturating_add(1);
                if first_error.is_none() {
                    first_error = Some(err);
                }
                if malformed > MAX_MALFORMED_DIRECTORY_ROWS {
                    return Err(first_error.unwrap_or_else(|| {
                        Error::Source(
                            "SEC ticker exchange map exceeded malformed row threshold".into(),
                        )
                    }));
                }
            }
        }
    }
    if entries.is_empty()
        && let Some(err) = first_error
    {
        return Err(err);
    }
    Ok(entries)
}

fn parse_sec_row(cols: &[Value], indices: SecFieldIndices) -> Result<SecExchangeTickerEntry> {
    let cik = parse::cik(cols.get(indices.cik))
        .ok_or_else(|| Error::Source("SEC ticker exchange row has an invalid CIK".into()))?;
    let name = clean_text(
        cols.get(indices.name).and_then(Value::as_str),
        MAX_TEXT,
        "SEC name",
    )?;
    let ticker = clean_text(
        cols.get(indices.ticker).and_then(Value::as_str),
        MAX_SYMBOL_LEN,
        "SEC ticker",
    )?
    .to_ascii_uppercase();
    let exchange = match cols.get(indices.exchange) {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(Value::String(s)) => Some(clean_text(Some(s.as_str()), MAX_TEXT, "SEC exchange")?),
        Some(_) => {
            return Err(Error::Source(
                "SEC ticker exchange row invalid exchange".into(),
            ));
        }
    };
    Ok(SecExchangeTickerEntry {
        cik,
        name,
        ticker,
        exchange,
    })
}

fn sec_field_indices(fields: &[Value]) -> Result<SecFieldIndices> {
    if fields.len() > MAX_SEC_FIELDS {
        return Err(Error::Limit(format!(
            "SEC ticker exchange fields exceed {MAX_SEC_FIELDS} columns"
        )));
    }
    let (mut cik, mut name, mut ticker, mut exchange) = (None, None, None, None);
    for (idx, field) in fields.iter().enumerate() {
        let col_name = field
            .as_str()
            .ok_or_else(|| Error::Source("SEC ticker exchange field name must be text".into()))?;
        let slot = match col_name {
            "cik" => &mut cik,
            "name" => &mut name,
            "ticker" => &mut ticker,
            "exchange" => &mut exchange,
            _ => continue,
        };
        if slot.replace(idx).is_some() {
            return Err(Error::Source(format!(
                "duplicate SEC ticker exchange field: {col_name}"
            )));
        }
    }
    match (cik, name, ticker, exchange) {
        (Some(cik), Some(name), Some(ticker), Some(exchange)) => Ok(SecFieldIndices {
            cik,
            name,
            ticker,
            exchange,
        }),
        _ => Err(Error::Source(
            "SEC ticker exchange fields must include cik, name, ticker, exchange".into(),
        )),
    }
}

fn clean_text(value: Option<&str>, max_len: usize, label: &str) -> Result<String> {
    let text = value
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= max_len && !s.chars().any(char::is_control))
        .ok_or_else(|| Error::Source(format!("invalid or missing {label}")))?;
    Ok(text.to_owned())
}

/// Parses Nasdaq Trader `nasdaqlisted.txt` into normalized directory listings.
pub fn parse_nasdaq_listed(payload: &RawPayload) -> Result<Vec<NasdaqTraderListing>> {
    const HEADER: [&str; 8] = [
        "Symbol",
        "Security Name",
        "Market Category",
        "Test Issue",
        "Financial Status",
        "Round Lot Size",
        "ETF",
        "NextShares",
    ];
    parse_pipe_directory(payload, &HEADER, parse_nasdaq_listed_row)
}

fn parse_nasdaq_listed_row(cols: &[&str; 8]) -> Result<NasdaqTraderListing> {
    let &[
        symbol_raw,
        name_raw,
        cat_raw,
        test_raw,
        status_raw,
        lot_raw,
        etf_raw,
        next_raw,
    ] = cols;
    let symbol = clean_text(Some(symbol_raw), MAX_SYMBOL_LEN, "Symbol")?;
    let name = clean_text(Some(name_raw), MAX_TEXT, "Security Name")?;
    let cat = cat_raw.trim().to_ascii_uppercase();
    let exchange = if cat.is_empty() {
        "NASDAQ".into()
    } else {
        map_exchange_code(&cat)
    };
    let test_issue = parse_yn(test_raw, "Test Issue")?;
    let financial_status = Some(status_raw.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let round_lot_size = parse_optional_u32(lot_raw, "Round Lot Size")?;
    let is_etf = parse_yn(etf_raw, "ETF")?;
    let is_next_shares = parse_optional_yn(next_raw, "NextShares")?;
    let issue_class = classify_issue(test_issue, is_etf, is_next_shares);
    Ok(NasdaqTraderListing {
        feed: NasdaqTraderFeed::NasdaqListed,
        nasdaq_symbol: Some(symbol.clone()),
        cqs_symbol: None,
        symbol,
        name,
        exchange,
        exchange_code: cat.clone(),
        market_category: (!cat.is_empty()).then_some(cat),
        financial_status,
        round_lot_size,
        issue_class,
    })
}

/// Parses Nasdaq Trader `otherlisted.txt` into normalized directory listings.
pub fn parse_other_listed(payload: &RawPayload) -> Result<Vec<NasdaqTraderListing>> {
    const HEADER: [&str; 8] = [
        "ACT Symbol",
        "Security Name",
        "Exchange",
        "CQS Symbol",
        "ETF",
        "Round Lot Size",
        "Test Issue",
        "NASDAQ Symbol",
    ];
    parse_pipe_directory(payload, &HEADER, parse_other_listed_row)
}

fn parse_other_listed_row(cols: &[&str; 8]) -> Result<NasdaqTraderListing> {
    let &[
        act_raw,
        name_raw,
        exch_raw,
        cqs_raw,
        etf_raw,
        lot_raw,
        test_raw,
        nasdaq_raw,
    ] = cols;
    let symbol = clean_text(Some(act_raw), MAX_SYMBOL_LEN, "ACT Symbol")?;
    let name = clean_text(Some(name_raw), MAX_TEXT, "Security Name")?;
    let exchange_code = clean_text(Some(exch_raw), 8, "Exchange")?.to_ascii_uppercase();
    let exchange = map_exchange_code(&exchange_code);
    let cqs_symbol = clean_optional_symbol(cqs_raw, "CQS Symbol")?;
    let is_etf = parse_yn(etf_raw, "ETF")?;
    let round_lot_size = parse_optional_u32(lot_raw, "Round Lot Size")?;
    let test_issue = parse_yn(test_raw, "Test Issue")?;
    let nasdaq_symbol = clean_optional_symbol(nasdaq_raw, "NASDAQ Symbol")?;
    let issue_class = classify_issue(test_issue, is_etf, false);
    Ok(NasdaqTraderListing {
        feed: NasdaqTraderFeed::OtherListed,
        symbol,
        cqs_symbol,
        nasdaq_symbol,
        name,
        exchange,
        exchange_code,
        market_category: None,
        financial_status: None,
        round_lot_size,
        issue_class,
    })
}

fn classify_issue(test_issue: bool, is_etf: bool, is_next_shares: bool) -> ListingIssueClass {
    if test_issue {
        ListingIssueClass::TestIssue
    } else if is_etf {
        ListingIssueClass::Etf
    } else if is_next_shares {
        ListingIssueClass::NextShares
    } else {
        ListingIssueClass::OperatingCommon
    }
}

fn parse_pipe_directory(
    payload: &RawPayload,
    expected_header: &[&str; 8],
    parse_row: fn(&[&str; 8]) -> Result<NasdaqTraderListing>,
) -> Result<Vec<NasdaqTraderListing>> {
    let text = std::str::from_utf8(&payload.bytes)
        .map_err(|_| Error::Source("Nasdaq Trader directory is not valid UTF-8".into()))?;
    let mut header_verified = false;
    let mut rows = Vec::new();
    let mut malformed = 0_usize;
    let mut first_error: Option<Error> = None;
    for (line_idx, raw_line) in text.lines().enumerate() {
        if line_idx >= MAX_PIPE_LINES {
            return Err(Error::Limit(format!(
                "Nasdaq Trader directory exceeds {MAX_PIPE_LINES} lines"
            )));
        }
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if !header_verified {
            verify_pipe_header(line, expected_header)?;
            header_verified = true;
            continue;
        }
        if line.starts_with("File Creation Time:") {
            continue;
        }
        if rows.len() >= MAX_EXCHANGE_TICKER_ROWS {
            return Err(Error::Limit(format!(
                "Nasdaq Trader directory exceeds {MAX_EXCHANGE_TICKER_ROWS} rows"
            )));
        }
        match parse_pipe_columns(line).and_then(|cols| parse_row(&cols)) {
            Ok(row) => {
                rows.try_reserve(1)
                    .map_err(|_| Error::Limit("Nasdaq Trader directory allocation".into()))?;
                rows.push(row);
            }
            Err(err) => {
                malformed = malformed.saturating_add(1);
                if first_error.is_none() {
                    first_error = Some(err);
                }
                if malformed > MAX_MALFORMED_DIRECTORY_ROWS {
                    return Err(first_error.unwrap_or_else(|| {
                        Error::Source(
                            "Nasdaq Trader directory exceeded malformed row threshold".into(),
                        )
                    }));
                }
            }
        }
    }
    if !header_verified {
        return Err(Error::Source("Nasdaq Trader directory is empty".into()));
    }
    if rows.is_empty()
        && let Some(err) = first_error
    {
        return Err(err);
    }
    Ok(rows)
}

fn parse_pipe_columns(line: &str) -> Result<[&str; 8]> {
    let mut cols = line.split('|');
    let c0 = cols.next();
    let c1 = cols.next();
    let c2 = cols.next();
    let c3 = cols.next();
    let c4 = cols.next();
    let c5 = cols.next();
    let c6 = cols.next();
    let c7 = cols.next();
    if cols.next().is_some() {
        return Err(Error::Source(
            "Nasdaq Trader directory row must have 8 pipe-delimited columns".into(),
        ));
    }
    match (c0, c1, c2, c3, c4, c5, c6, c7) {
        (Some(a), Some(b), Some(c), Some(d), Some(e), Some(f), Some(g), Some(h)) => {
            Ok([a, b, c, d, e, f, g, h])
        }
        _ => Err(Error::Source(
            "Nasdaq Trader directory row must have 8 pipe-delimited columns".into(),
        )),
    }
}

fn verify_pipe_header(header: &str, expected: &[&str; 8]) -> Result<()> {
    let actual = parse_pipe_columns(header)?;
    if actual
        .iter()
        .zip(expected.iter())
        .all(|(col, exp)| col.trim() == *exp)
    {
        Ok(())
    } else {
        Err(Error::Source(
            "Nasdaq Trader directory header mismatch".into(),
        ))
    }
}

fn clean_optional_symbol(raw: &str, label: &str) -> Result<Option<String>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        clean_text(Some(trimmed), MAX_SYMBOL_LEN, label).map(Some)
    }
}

fn parse_yn(raw: &str, field: &str) -> Result<bool> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "Y" => Ok(true),
        "N" => Ok(false),
        _ => Err(Error::Source(format!(
            "Nasdaq Trader row invalid Y/N flag for {field}"
        ))),
    }
}

fn parse_optional_yn(raw: &str, field: &str) -> Result<bool> {
    if raw.trim().is_empty() {
        Ok(false)
    } else {
        parse_yn(raw, field)
    }
}

fn parse_optional_u32(raw: &str, field: &str) -> Result<Option<u32>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    trimmed
        .parse::<u32>()
        .map(Some)
        .map_err(|_| Error::Source(format!("Nasdaq Trader row invalid integer for {field}")))
}

struct FilterContext<'a> {
    sec_index: SecTickerIndex,
    cik_metadata: &'a BTreeMap<String, CikMetadata>,
    config: &'a UsUniverseFilterConfig,
}

struct FilterAccumulator {
    kept: Vec<UsEquityListing>,
    excluded: Vec<ExcludedSponsorPosition>,
    seen_tickers: BTreeSet<String>,
}

impl FilterAccumulator {
    fn push_excluded(
        &mut self,
        row_id: String,
        ticker: Option<String>,
        name: String,
        reason: &str,
    ) -> Result<()> {
        if self.excluded.len() >= MAX_EXCLUDED_LISTINGS {
            return Err(Error::Limit(format!(
                "excluded US listings exceed {MAX_EXCLUDED_LISTINGS}"
            )));
        }
        self.excluded
            .try_reserve(1)
            .map_err(|_| Error::Limit("excluded listings allocation".into()))?;
        self.excluded.push(ExcludedSponsorPosition {
            row_id,
            ticker,
            name,
            reason: reason.into(),
        });
        Ok(())
    }

    fn push_kept(&mut self, item: UsEquityListing) -> Result<()> {
        if self.kept.len() >= MAX_SECURITIES {
            return Err(Error::Limit(format!(
                "US operating equity listings exceed {MAX_SECURITIES}"
            )));
        }
        self.kept
            .try_reserve(1)
            .map_err(|_| Error::Limit("kept listings allocation".into()))?;
        self.kept.push(item);
        Ok(())
    }
}

/// Deterministically filters Nasdaq Trader directory rows to US operating common equities,
/// attaching matched SEC CIK and issuer metadata and recording auditable exclusions.
pub fn filter_us_operating_equities(
    listings: &[NasdaqTraderListing],
    sec_entries: &[SecExchangeTickerEntry],
    cik_metadata: &BTreeMap<String, CikMetadata>,
    config: &UsUniverseFilterConfig,
) -> Result<UsFilterResult> {
    if listings.len() > MAX_COMBINED_LISTINGS {
        return Err(Error::Limit(format!(
            "Nasdaq Trader listings exceed {MAX_COMBINED_LISTINGS}"
        )));
    }
    let ctx = FilterContext {
        sec_index: SecTickerIndex::build(sec_entries)?,
        cik_metadata,
        config,
    };
    let mut acc = FilterAccumulator {
        kept: Vec::new(),
        excluded: Vec::new(),
        seen_tickers: BTreeSet::new(),
    };
    for (idx, listing) in listings.iter().enumerate() {
        classify_and_record_listing(idx, listing, &ctx, &mut acc)?;
    }
    acc.kept.sort_by(|left, right| {
        left.canonical_ticker
            .cmp(&right.canonical_ticker)
            .then_with(|| left.ticker.cmp(&right.ticker))
    });
    Ok(UsFilterResult {
        listings: acc.kept,
        excluded: acc.excluded,
    })
}

fn classify_and_record_listing(
    idx: usize,
    listing: &NasdaqTraderListing,
    ctx: &FilterContext<'_>,
    acc: &mut FilterAccumulator,
) -> Result<()> {
    let row_id = idx.saturating_add(1).to_string();
    let display_ticker = normalized_display_ticker(listing);
    let canonical = canonical_ticker(&display_ticker);
    let cik = ctx.sec_index.resolve(listing, &display_ticker, &canonical);
    let meta = cik
        .as_ref()
        .and_then(|id| ctx.cik_metadata.get(id))
        .copied();
    let sic_code = meta.and_then(|m| m.sic_code);
    let filer_type = meta.map_or(SecFilerType::Unknown, |m| m.filer_type);

    if let Some(reason) =
        exclusion_reason(listing, cik.as_deref(), sic_code, filer_type, ctx.config)
    {
        let ticker = (!display_ticker.is_empty()).then_some(display_ticker);
        return acc.push_excluded(row_id, ticker, listing.name.clone(), reason);
    }
    if !acc.seen_tickers.insert(canonical.clone()) {
        return acc.push_excluded(
            row_id,
            Some(display_ticker),
            listing.name.clone(),
            "excluded_duplicate_listing: duplicate canonical ticker across feeds",
        );
    }
    acc.push_kept(UsEquityListing {
        ticker: display_ticker,
        canonical_ticker: canonical,
        name: listing.name.clone(),
        exchange: listing.exchange.clone(),
        cik,
        sic_code,
        filer_type,
    })
}

struct SecTickerIndex {
    exact: BTreeMap<String, BTreeSet<String>>,
    canonical: BTreeMap<String, BTreeSet<String>>,
}

impl SecTickerIndex {
    fn build(entries: &[SecExchangeTickerEntry]) -> Result<Self> {
        if entries.len() > MAX_EXCHANGE_TICKER_ROWS {
            return Err(Error::Limit(format!(
                "SEC ticker exchange entries exceed {MAX_EXCHANGE_TICKER_ROWS}"
            )));
        }
        let mut exact = BTreeMap::new();
        let mut canonical = BTreeMap::new();
        for entry in entries {
            let upper = entry.ticker.trim().to_ascii_uppercase();
            let canon = canonical_ticker(&upper);
            exact
                .entry(upper)
                .or_insert_with(BTreeSet::new)
                .insert(entry.cik.clone());
            canonical
                .entry(canon)
                .or_insert_with(BTreeSet::new)
                .insert(entry.cik.clone());
        }
        Ok(Self { exact, canonical })
    }

    fn resolve(
        &self,
        listing: &NasdaqTraderListing,
        display_ticker: &str,
        canonical: &str,
    ) -> Option<String> {
        let mut exact_ciks = BTreeSet::new();
        for candidate in [
            Some(display_ticker),
            listing.cqs_symbol.as_deref(),
            listing.nasdaq_symbol.as_deref(),
            Some(listing.symbol.as_str()),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(ciks) = self.exact.get(&candidate.trim().to_ascii_uppercase()) {
                for cik in ciks {
                    exact_ciks.insert(cik.clone());
                    if exact_ciks.len() > 1 {
                        return None;
                    }
                }
            }
        }
        if exact_ciks.len() == 1 {
            return exact_ciks.into_iter().next();
        }
        self.canonical
            .get(canonical)
            .filter(|ciks| ciks.len() == 1)
            .and_then(|ciks| ciks.iter().next().cloned())
    }
}

fn normalized_display_ticker(listing: &NasdaqTraderListing) -> String {
    match listing.feed {
        NasdaqTraderFeed::NasdaqListed => listing.symbol.trim().to_ascii_uppercase(),
        NasdaqTraderFeed::OtherListed => listing
            .cqs_symbol
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.contains(' '))
            .map_or_else(
                || listing.symbol.trim().to_ascii_uppercase().replace(' ', "."),
                str::to_ascii_uppercase,
            ),
    }
}

fn exclusion_reason(
    listing: &NasdaqTraderListing,
    cik: Option<&str>,
    sic_code: Option<u32>,
    filer_type: SecFilerType,
    config: &UsUniverseFilterConfig,
) -> Option<&'static str> {
    match listing.issue_class {
        ListingIssueClass::TestIssue => {
            return Some("excluded_test_issue: Nasdaq Trader test issue");
        }
        ListingIssueClass::Etf | ListingIssueClass::NextShares => {
            return Some("excluded_etf_or_nextshares: ETF or NextShares product");
        }
        ListingIssueClass::OperatingCommon => {}
    }
    if sic_code == Some(6770) || is_spac_name(&listing.name) {
        return Some("excluded_spac: SIC 6770 or blank-check acquisition vehicle");
    }
    if sic_code.is_some_and(is_real_estate_sic) {
        return Some("excluded_real_estate: SIC 65xx real estate or 6798 REIT");
    }
    if let Some(reason) = non_common_instrument_reason(listing) {
        return Some(reason);
    }
    if config.foreign_issuers == ForeignIssuerPolicy::Exclude
        && is_foreign_private(filer_type, &listing.name)
    {
        return Some("excluded_foreign_private: foreign private issuer (20-F, 40-F, or ADR)");
    }
    if config.sec_cik == SecCikRequirement::Required && cik.is_none() {
        return Some("excluded_missing_cik: no unambiguous SEC CIK match");
    }
    None
}

/// SIC 6500-6599 (real estate operators, lessors, agents, developers) and
/// 6798 (real estate investment trusts) are outside the screen's scope.
fn is_real_estate_sic(code: u32) -> bool {
    matches!(code, 6500..=6599 | 6798)
}

fn non_common_instrument_reason(listing: &NasdaqTraderListing) -> Option<&'static str> {
    if is_preferred_listing(listing) {
        Some("excluded_preferred: preferred or depositary share")
    } else if is_warrant_listing(listing) {
        Some("excluded_warrant: warrant")
    } else if is_unit_listing(listing) {
        Some("excluded_unit: unit")
    } else if is_right_listing(listing) {
        Some("excluded_right: right")
    } else if is_note_or_etn_name(&listing.name) {
        Some("excluded_note_etn: note, debenture, or ETN")
    } else {
        None
    }
}

fn has_any_token(name: &str, targets: &[&str]) -> bool {
    name.to_ascii_uppercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| !tok.is_empty() && targets.contains(&tok))
}

fn listing_raw_symbols(listing: &NasdaqTraderListing) -> impl Iterator<Item = &str> {
    [
        Some(listing.symbol.as_str()),
        listing.cqs_symbol.as_deref(),
        listing.nasdaq_symbol.as_deref(),
    ]
    .into_iter()
    .flatten()
}

fn is_nasdaq_5char_suffix(listing: &NasdaqTraderListing, upper: &str, suffixes: &[&str]) -> bool {
    listing.feed == NasdaqTraderFeed::NasdaqListed
        && upper.len() == 5
        && upper.bytes().all(|b| b.is_ascii_alphanumeric())
        && suffixes.iter().any(|suffix| upper.ends_with(suffix))
}

fn is_spac_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    upper.contains("ACQUISITION CORP")
        || upper.contains("BLANK CHECK")
        || has_any_token(name, &["SPAC", "SPACS"])
}

fn has_preferred_symbol_suffix(upper: &str) -> bool {
    if upper.contains('$') || upper.contains("-PR") || upper.contains(".PR") {
        return true;
    }
    for sep in ["-P", ".P"] {
        if let Some((_, tail)) = upper.split_once(sep)
            && tail.len() == 1
            && tail.bytes().all(|b| b.is_ascii_uppercase())
        {
            return true;
        }
    }
    false
}

fn is_preferred_listing(listing: &NasdaqTraderListing) -> bool {
    for raw in listing_raw_symbols(listing) {
        let trimmed = raw.trim();
        if trimmed.bytes().any(|b| b == b'p') && trimmed.bytes().any(|b| b.is_ascii_uppercase()) {
            return true;
        }
        let upper = trimmed.to_ascii_uppercase();
        if has_preferred_symbol_suffix(&upper) {
            return true;
        }
    }
    let upper = listing.name.to_ascii_uppercase();
    if upper.contains("COMMON STOCK") || upper.contains("COMMON SHARES") {
        return false;
    }
    upper.contains("PREFERRED STOCK")
        || upper.contains("PREFERRED SHARES")
        || upper.contains("CUMULATIVE PREFERRED")
        || upper.contains("DEPOSITARY SHARES")
        || (upper.contains("SERIES ") && upper.contains("PREFERRED"))
}

fn is_warrant_listing(listing: &NasdaqTraderListing) -> bool {
    for raw in listing_raw_symbols(listing) {
        let upper = raw.trim().to_ascii_uppercase();
        if upper.contains('+')
            || upper.contains(".WS")
            || upper.contains("-WT")
            || upper.contains(".WT")
            || upper.contains("-WS")
            || is_nasdaq_5char_suffix(listing, &upper, &["W", "WS", "WT"])
        {
            return true;
        }
    }
    listing.name.to_ascii_uppercase().contains("WARRANT")
}

fn is_unit_listing(listing: &NasdaqTraderListing) -> bool {
    for raw in listing_raw_symbols(listing) {
        let upper = raw.trim().to_ascii_uppercase();
        if upper.contains('=')
            || upper.ends_with(".U")
            || upper.ends_with("-UN")
            || upper.ends_with(".UN")
            || upper.ends_with("-U")
            || is_nasdaq_5char_suffix(listing, &upper, &["U"])
        {
            return true;
        }
    }
    let upper = listing.name.to_ascii_uppercase();
    if upper.contains("COMMON UNITS")
        || upper.contains("COMMON UNIT")
        || upper.contains("LIMITED PARTNERSHIP")
        || upper.contains("COMMON STOCK")
    {
        return false;
    }
    has_any_token(&listing.name, &["UNIT", "UNITS"])
}

fn is_right_listing(listing: &NasdaqTraderListing) -> bool {
    for raw in listing_raw_symbols(listing) {
        let upper = raw.trim().to_ascii_uppercase();
        if upper.contains('^')
            || upper.ends_with(".RT")
            || upper.ends_with("-RI")
            || upper.ends_with(".R")
            || upper.ends_with("-RT")
            || is_nasdaq_5char_suffix(listing, &upper, &["R"])
        {
            return true;
        }
    }
    let upper = listing.name.to_ascii_uppercase();
    if upper.contains("COMMON STOCK")
        || upper.contains("COMMON SHARES")
        || upper.contains("COMMON UNITS")
    {
        return false;
    }
    has_any_token(&listing.name, &["RIGHT", "RIGHTS"])
}

fn is_note_or_etn_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    upper.contains("NOTES DUE")
        || upper.contains("DEBENTURE")
        || upper.contains("SUBORDINATED NOTES")
        || has_any_token(name, &["ETN", "ETNS"])
}

fn is_foreign_private(filer_type: SecFilerType, name: &str) -> bool {
    matches!(
        filer_type,
        SecFilerType::Foreign20F | SecFilerType::Canadian40F
    ) || name.to_ascii_uppercase().contains("AMERICAN DEPOSITARY")
        || has_any_token(name, &["ADR", "ADRS", "ADS"])
}

/// Groups surviving US operating equity listings by SEC CIK (or provisional ticker
/// when `cik` is `None`) and chooses a deterministic primary ticker per issuer.
pub fn group_by_cik(listings: &[UsEquityListing]) -> Result<Vec<CikEquityGroup>> {
    if listings.len() > MAX_SECURITIES {
        return Err(Error::Limit(format!(
            "US operating equity listings exceed {MAX_SECURITIES}"
        )));
    }
    let mut grouped: BTreeMap<EquityIssuerKey, Vec<UsEquityListing>> = BTreeMap::new();
    for listing in listings {
        let key = match &listing.cik {
            Some(cik) => EquityIssuerKey::Cik(cik.clone()),
            None => EquityIssuerKey::Provisional(listing.ticker.clone()),
        };
        if !grouped.contains_key(&key) && grouped.len() >= MAX_ISSUERS {
            return Err(Error::Limit(format!(
                "US equity issuer groups exceed {MAX_ISSUERS}"
            )));
        }
        let bucket = grouped.entry(key).or_default();
        bucket
            .try_reserve(1)
            .map_err(|_| Error::Limit("issuer group listing allocation".into()))?;
        bucket.push(listing.clone());
    }
    build_issuer_groups(grouped)
}

fn build_issuer_groups(
    grouped: BTreeMap<EquityIssuerKey, Vec<UsEquityListing>>,
) -> Result<Vec<CikEquityGroup>> {
    let mut result = Vec::new();
    result
        .try_reserve(grouped.len())
        .map_err(|_| Error::Limit("issuer group allocation".into()))?;
    for (issuer_key, mut class_listings) in grouped {
        class_listings.sort_by(|left, right| {
            primary_ticker_key(&left.ticker).cmp(&primary_ticker_key(&right.ticker))
        });
        let primary_ticker = class_listings
            .first()
            .map(|first| first.ticker.clone())
            .ok_or_else(|| Error::Integrity("empty issuer group in group_by_cik".into()))?;
        result.push(CikEquityGroup {
            issuer_key,
            primary_ticker,
            listings: class_listings,
        });
    }
    Ok(result)
}

fn primary_ticker_key(ticker: &str) -> (bool, usize, &str) {
    let has_class_suffix = ticker.contains('.') || ticker.contains('-');
    (has_class_suffix, ticker.len(), ticker)
}

/// Sums verified positive class market caps across all share classes for a CIK
/// using checked `Decimal` arithmetic, returning the combined market cap and tier.
pub fn sum_class_market_caps(class_market_caps: &[Decimal]) -> Option<(Decimal, MarketCapTier)> {
    if class_market_caps.is_empty() || class_market_caps.len() > MAX_SECURITIES {
        return None;
    }
    let mut total = Decimal::ZERO;
    for cap in class_market_caps {
        if *cap <= Decimal::ZERO {
            return None;
        }
        total = total.checked_add(*cap)?;
    }
    Some((total, assign_market_cap_tier(total)))
}

/// Classifies a USD market capitalization into its deterministic `MarketCapTier`.
pub fn assign_market_cap_tier(market_cap: Decimal) -> MarketCapTier {
    MarketCapTier::from_market_cap(market_cap)
}

/// Returns `true` when the security satisfies the configured Step 0 investable
/// market-capitalization floor (delegates integer USD bounds to the verified
/// `crate::kernel::meets_investable_floor_usd`).
pub fn is_investable_for_ranking(
    market_cap: Option<Decimal>,
    min_investable_cap: Option<Decimal>,
) -> bool {
    match (market_cap, min_investable_cap) {
        (Some(cap), Some(floor)) => {
            if cap.fract().is_zero()
                && floor.fract().is_zero()
                && let (Ok(cap_i64), Ok(floor_i64)) = (i64::try_from(cap), i64::try_from(floor))
            {
                crate::kernel::meets_investable_floor_usd(cap_i64, floor_i64)
            } else {
                cap > Decimal::ZERO && cap >= floor
            }
        }
        (Some(cap), None) => cap > Decimal::ZERO,
        (None, Some(_)) => false,
        (None, None) => true,
    }
}

pub(super) fn nasdaq_listed_request() -> Request {
    Request {
        dataset: Dataset::NasdaqListed,
        subject: None,
        service: Service::NasdaqTrader,
        endpoint: "dynamic/SymDir/nasdaqlisted.txt".into(),
        query: Vec::new(),
    }
}

pub(super) fn other_listed_request() -> Request {
    Request {
        dataset: Dataset::OtherListed,
        subject: None,
        service: Service::NasdaqTrader,
        endpoint: "dynamic/SymDir/otherlisted.txt".into(),
        query: Vec::new(),
    }
}

pub(super) fn sec_ticker_exchange_request() -> Request {
    Request {
        dataset: Dataset::SecTickerExchangeMap,
        subject: None,
        service: Service::Sec,
        endpoint: "files/company_tickers_exchange.json".into(),
        query: Vec::new(),
    }
}

struct RawUsFeeds {
    listings: Vec<NasdaqTraderListing>,
    sec_entries: Vec<SecExchangeTickerEntry>,
    nasdaq_ok: bool,
    other_ok: bool,
    sec_ok: bool,
}

struct BoundedVec<'a, T> {
    items: &'a mut Vec<T>,
    cap: usize,
    label: &'static str,
}

impl<T> BoundedVec<'_, T> {
    fn append_bounded(&mut self, mut rows: Vec<T>) -> Result<()> {
        let next_len = self
            .items
            .len()
            .checked_add(rows.len())
            .ok_or_else(|| Error::Limit(format!("{} count overflow", self.label)))?;
        if next_len > self.cap {
            return Err(Error::Limit(format!("{} exceeds {}", self.label, self.cap)));
        }
        self.items
            .try_reserve(rows.len())
            .map_err(|_| Error::Limit(format!("{} allocation", self.label)))?;
        self.items.append(&mut rows);
        Ok(())
    }
}

pub(super) fn collect_full_us(
    as_of: &str,
    config: &UsUniverseFilterConfig,
    provider: &mut Provider,
    collector: &mut Collector,
) -> Result<UsUniverseDiscovery> {
    let empty_metadata = BTreeMap::new();
    collect_full_us_with_metadata(as_of, config, &empty_metadata, provider, collector)
}

pub(super) fn collect_full_us_with_metadata(
    as_of: &str,
    config: &UsUniverseFilterConfig,
    metadata: &BTreeMap<String, CikMetadata>,
    provider: &mut Provider,
    collector: &mut Collector,
) -> Result<UsUniverseDiscovery> {
    validate_date(as_of)?;
    let feeds = fetch_raw_us_feeds(config, provider, collector)?;
    record_discovery_gaps(provider, collector, &feeds)?;

    let filtered =
        filter_us_operating_equities(&feeds.listings, &feeds.sec_entries, metadata, config)?;
    if filtered.listings.is_empty() {
        return Err(Error::Source(
            "full-US operating equity filter produced an empty universe".into(),
        ));
    }
    let groups = group_by_cik(&filtered.listings)?;
    Ok(build_us_discovery(
        as_of,
        provider.synthetic(),
        &feeds,
        filtered,
        groups,
    ))
}

/// Classifies an issuer's `SecFilerType` from its indexed SEC filing forms.
pub(super) fn classify_filer_type_from_forms<'a>(
    forms: impl IntoIterator<Item = &'a str>,
) -> SecFilerType {
    let mut has_10k = false;
    let mut has_40f = false;
    let mut has_20f = false;
    for form in forms {
        match form.trim() {
            "10-K" | "10-K/A" | "10-KT" | "10-KT/A" => has_10k = true,
            "40-F" | "40-F/A" => has_40f = true,
            "20-F" | "20-F/A" => has_20f = true,
            _ => {}
        }
    }
    if has_10k {
        SecFilerType::Domestic10K
    } else if has_40f {
        SecFilerType::Canadian40F
    } else if has_20f {
        SecFilerType::Foreign20F
    } else {
        SecFilerType::Unknown
    }
}

fn classify_filer_type_from_filings(filings: &[crate::model::FilingEvidence]) -> SecFilerType {
    let latest_annual = filings
        .iter()
        .filter(|f| {
            matches!(
                f.form.trim(),
                "10-K" | "10-K/A" | "10-KT" | "10-KT/A" | "20-F" | "20-F/A" | "40-F" | "40-F/A"
            )
        })
        .max_by(|left, right| {
            (
                left.report_date.as_deref().unwrap_or(""),
                left.filing_date.as_str(),
                left.accession.as_str(),
            )
                .cmp(&(
                    right.report_date.as_deref().unwrap_or(""),
                    right.filing_date.as_str(),
                    right.accession.as_str(),
                ))
        });
    match latest_annual {
        Some(filing) => classify_filer_type_from_forms([filing.form.as_str()]),
        None => SecFilerType::Unknown,
    }
}

/// Applies deterministic SIC-6770 SPAC and foreign-private (`20-F`/`40-F`)
/// exclusions after live SEC submissions populate `issuer.industry` and `filings`.
pub(super) fn post_enrichment_exclusion_reason(
    issuer: &crate::model::Issuer,
    config: &UsUniverseFilterConfig,
) -> Option<&'static str> {
    let sic = crate::filter4::determinism::SicCode::parse(issuer.industry.as_deref())
        .map(crate::filter4::determinism::SicCode::value);
    if sic == Some(6770) {
        return Some("spac_or_shell_sic_6770");
    }
    if sic.is_some_and(is_real_estate_sic) {
        return Some("real_estate_or_reit_sic");
    }
    if config.foreign_issuers == ForeignIssuerPolicy::Exclude {
        let filer_type = classify_filer_type_from_filings(&issuer.filings);
        if matches!(
            filer_type,
            SecFilerType::Foreign20F | SecFilerType::Canadian40F
        ) {
            return Some("foreign_private_issuer_20f_40f");
        }
    }
    None
}

fn fetch_raw_us_feeds(
    config: &UsUniverseFilterConfig,
    provider: &mut Provider,
    collector: &mut Collector,
) -> Result<RawUsFeeds> {
    let (listings, nasdaq_ok, other_ok) = fetch_nasdaq_directories(provider, collector)?;
    let mut sec_entries = Vec::new();
    let mut sec_out = BoundedVec {
        items: &mut sec_entries,
        cap: MAX_EXCHANGE_TICKER_ROWS,
        label: "SEC ticker exchange entries",
    };
    let sec_ok = fetch_and_parse(
        provider,
        collector,
        &sec_ticker_exchange_request(),
        parse_sec_ticker_exchange_map,
        &mut sec_out,
    )?;
    if !sec_ok && config.sec_cik == SecCikRequirement::Required {
        return Err(Error::Source(
            "SEC company_tickers_exchange.json unavailable while SecCikRequirement::Required is enabled"
                .into(),
        ));
    }
    Ok(RawUsFeeds {
        listings,
        sec_entries,
        nasdaq_ok,
        other_ok,
        sec_ok,
    })
}

fn fetch_nasdaq_directories(
    provider: &mut Provider,
    collector: &mut Collector,
) -> Result<(Vec<NasdaqTraderListing>, bool, bool)> {
    let mut listings = Vec::new();
    let mut listing_out = BoundedVec {
        items: &mut listings,
        cap: MAX_COMBINED_LISTINGS,
        label: "combined Nasdaq Trader listings",
    };
    let nasdaq_ok = fetch_and_parse(
        provider,
        collector,
        &nasdaq_listed_request(),
        parse_nasdaq_listed,
        &mut listing_out,
    )?;
    let other_ok = fetch_and_parse(
        provider,
        collector,
        &other_listed_request(),
        parse_other_listed,
        &mut listing_out,
    )?;
    if listings.is_empty() {
        return Err(Error::Source(
            "no usable Nasdaq Trader directory listings available".into(),
        ));
    }
    Ok((listings, nasdaq_ok, other_ok))
}

fn record_discovery_gaps(
    provider: &Provider,
    collector: &mut Collector,
    feeds: &RawUsFeeds,
) -> Result<()> {
    if provider.synthetic() {
        add_gap(
            &mut collector.gaps,
            None,
            Dataset::SecTickerExchangeMap,
            "synthetic_fixture",
            "synthetic data validates full-US discovery parsers only; live directory completeness is untested",
        )?;
    }
    if !feeds.nasdaq_ok || !feeds.other_ok || !feeds.sec_ok {
        add_gap(
            &mut collector.gaps,
            None,
            Dataset::NasdaqListed,
            "full_us_feed_incomplete",
            "one or more full-US directory feeds (nasdaqlisted, otherlisted, company_tickers_exchange) were unavailable",
        )?;
    }
    Ok(())
}

fn build_us_discovery(
    as_of: &str,
    synthetic: bool,
    feeds: &RawUsFeeds,
    filtered: UsFilterResult,
    groups: Vec<CikEquityGroup>,
) -> UsUniverseDiscovery {
    let membership_complete = feeds.nasdaq_ok && feeds.other_ok && feeds.sec_ok && !synthetic;
    let summary = format!(
        "{} raw Nasdaq Trader rows cross-checked against {} SEC exchange entries; {} surviving listings in {} issuer groups; {} excluded",
        feeds.listings.len(),
        feeds.sec_entries.len(),
        filtered.listings.len(),
        groups.len(),
        filtered.excluded.len()
    );
    let cross_check = if synthetic {
        format!("synthetic: {summary}")
    } else {
        summary
    };
    UsUniverseDiscovery {
        as_of: as_of.into(),
        universe: Universe {
            source: "us_equities:sec+nasdaq_trader".into(),
            membership_complete,
            cross_check,
            etf_only: Vec::new(),
            feed_only: Vec::new(),
            sponsor_position_count: Some(feeds.listings.len()),
            non_equity_positions: filtered.excluded.clone(),
        },
        listings: filtered.listings,
        groups,
        excluded: filtered.excluded,
    }
}

fn fetch_and_parse<T>(
    provider: &mut Provider,
    collector: &mut Collector,
    request: &Request,
    parser: fn(&RawPayload) -> Result<Vec<T>>,
    out: &mut BoundedVec<'_, T>,
) -> Result<bool> {
    let Some(index) = collector.fetch(provider, request)? else {
        return Ok(false);
    };
    match parser(collector.payload(index)?) {
        Ok(rows) => {
            out.append_bounded(rows)?;
            Ok(true)
        }
        Err(error) => {
            collector.parse_gap(request, &error)?;
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw_payload(dataset: Dataset, source: &str, bytes: &[u8]) -> Result<RawPayload> {
        RawPayload::new(
            source,
            dataset,
            None,
            "2026-12-10T00:00:00Z",
            bytes.to_vec(),
        )
    }

    fn sec_entry(cik: &str, name: &str, ticker: &str, exchange: &str) -> SecExchangeTickerEntry {
        SecExchangeTickerEntry {
            cik: cik.into(),
            name: name.into(),
            ticker: ticker.into(),
            exchange: Some(exchange.into()),
        }
    }

    fn nasdaq_row(symbol: &str, name: &str) -> NasdaqTraderListing {
        NasdaqTraderListing {
            feed: NasdaqTraderFeed::NasdaqListed,
            symbol: symbol.into(),
            cqs_symbol: None,
            nasdaq_symbol: Some(symbol.into()),
            name: name.into(),
            exchange: "NASDAQ".into(),
            exchange_code: "Q".into(),
            market_category: Some("Q".into()),
            financial_status: Some("N".into()),
            round_lot_size: Some(100),
            issue_class: ListingIssueClass::OperatingCommon,
        }
    }

    fn other_row(act: &str, cqs: &str, name: &str, exchange: &str) -> NasdaqTraderListing {
        NasdaqTraderListing {
            feed: NasdaqTraderFeed::OtherListed,
            symbol: act.into(),
            cqs_symbol: Some(cqs.into()),
            nasdaq_symbol: Some(cqs.into()),
            name: name.into(),
            exchange: exchange.into(),
            exchange_code: "N".into(),
            market_category: None,
            financial_status: None,
            round_lot_size: Some(100),
            issue_class: ListingIssueClass::OperatingCommon,
        }
    }

    #[test]
    fn parses_sec_ticker_exchange_map_and_normalizes_fields() -> Result<()> {
        let body = br#"{
            "fields": ["cik", "name", "ticker", "exchange"],
            "data": [
                [320193, "Apple Inc.", "aapl", "Nasdaq"],
                [1067983, "BERKSHIRE HATHAWAY INC", "BRK-B", "NYSE"],
                ["789019", "MICROSOFT CORP", "MSFT", null]
            ]
        }"#;
        let payload = raw_payload(
            Dataset::SecTickerExchangeMap,
            "sec/files/company_tickers_exchange.json",
            body,
        )?;
        let entries = parse_sec_ticker_exchange_map(&payload)?;
        assert_eq!(entries.len(), 3);
        let apple = entries
            .first()
            .ok_or_else(|| Error::Invalid("missing first entry".into()))?;
        assert_eq!(apple.cik, "0000320193");
        assert_eq!(apple.ticker, "AAPL");
        assert_eq!(apple.name, "Apple Inc.");
        assert_eq!(apple.exchange.as_deref(), Some("Nasdaq"));
        assert_eq!(entries.get(1).map(|e| e.cik.as_str()), Some("0001067983"));
        assert_eq!(entries.get(2).and_then(|e| e.exchange.as_deref()), None);
        Ok(())
    }

    #[test]
    fn parses_nasdaq_and_other_listed_ignoring_footer_and_mapping_exchanges() -> Result<()> {
        let nasdaq_body = concat!(
            "Symbol|Security Name|Market Category|Test Issue|Financial Status|Round Lot Size|ETF|NextShares\n",
            "AAPL|Apple Inc. - Common Stock|Q|N|N|100|N|N\n",
            "QQQ|Invesco QQQ Trust, Series 1|G|N|N|100|Y|N\n",
            "NXTS|Example NextShares Fund|S|N|N|100|N|Y\n",
            "ZTST|Example Test Issue|Q|Y|N|100|Y|Y\n",
            "File Creation Time: 1210202618:01|||||||\n"
        );
        let nasdaq_rows = parse_nasdaq_listed(&raw_payload(
            Dataset::NasdaqListed,
            "nasdaq_trader/dynamic/SymDir/nasdaqlisted.txt",
            nasdaq_body.as_bytes(),
        )?)?;
        assert_eq!(nasdaq_rows.len(), 4);
        assert_eq!(
            nasdaq_rows.first().map(|r| r.exchange.as_str()),
            Some("NASDAQ")
        );
        assert_eq!(
            nasdaq_rows.first().map(|r| r.issue_class),
            Some(ListingIssueClass::OperatingCommon)
        );
        assert_eq!(
            nasdaq_rows.get(1).map(|r| r.issue_class),
            Some(ListingIssueClass::Etf)
        );
        assert_eq!(
            nasdaq_rows.get(2).map(|r| r.issue_class),
            Some(ListingIssueClass::NextShares)
        );
        assert_eq!(
            nasdaq_rows.get(3).map(|r| r.issue_class),
            Some(ListingIssueClass::TestIssue)
        );

        let other_body = concat!(
            "ACT Symbol|Security Name|Exchange|CQS Symbol|ETF|Round Lot Size|Test Issue|NASDAQ Symbol\n",
            "BRK B|Berkshire Hathaway Inc. Class B|N|BRK.B|N|100|N|BRK.B\n",
            "SPY|SPDR S&P 500 ETF Trust|P|SPY|Y|100|N|SPY\n",
            "AMER|Example American Corp.|A|AMER|N|100|N|AMER\n",
            "CBOE|Example Cboe Stock|Z|CBOE|N|100|N|CBOE\n",
            "IEXS|Example IEX Stock|V|IEXS|N|100|N|IEXS\n",
            "File Creation Time: 1210202618:01|||||||\n"
        );
        let other_rows = parse_other_listed(&raw_payload(
            Dataset::OtherListed,
            "nasdaq_trader/dynamic/SymDir/otherlisted.txt",
            other_body.as_bytes(),
        )?)?;
        let exchanges: Vec<&str> = other_rows.iter().map(|r| r.exchange.as_str()).collect();
        assert_eq!(
            exchanges,
            vec!["NYSE", "NYSE Arca", "NYSE American", "Cboe BZX", "IEX"]
        );
        assert_eq!(
            other_rows.get(1).map(|r| r.issue_class),
            Some(ListingIssueClass::Etf)
        );
        Ok(())
    }

    #[test]
    fn filter_excludes_non_operating_and_toggles_foreign_private_issuers() -> Result<()> {
        let mut test_issue = nasdaq_row("ZTST", "Test Security");
        test_issue.issue_class = ListingIssueClass::TestIssue;
        let mut etf = other_row("SPY", "SPY", "SPDR S&P 500 ETF Trust", "NYSE Arca");
        etf.issue_class = ListingIssueClass::Etf;
        let mut next_shares = nasdaq_row("NXTS", "Example NextShares");
        next_shares.issue_class = ListingIssueClass::NextShares;

        let listings = vec![
            nasdaq_row("AAPL", "Apple Inc. - Common Stock"),
            nasdaq_row("UNH", "UnitedHealth Group Incorporated"),
            nasdaq_row("BFAM", "Bright Horizons Family Solutions Inc."),
            nasdaq_row("RXT", "Rackspace Technology, Inc."),
            test_issue,
            etf,
            next_shares,
            nasdaq_row("SPAC1", "Alpha Merger Vehicle Corp."),
            nasdaq_row("BLNK", "Apex Acquisition Corp."),
            other_row("BACpL", "BACpL", "Bank of America Preferred", "NYSE"),
            other_row("WFC$Z", "WFC$Z", "Wells Fargo Depositary Shares", "NYSE"),
            other_row("JPM-PA", "JPM-PA", "JPMorgan Series A Preferred", "NYSE"),
            nasdaq_row("AACIW", "Armada Warrant"),
            other_row("XYZ+", "XYZ+", "XYZ Corp", "NYSE"),
            other_row("ABC.WS", "ABC.WS", "ABC Equity", "NYSE"),
            nasdaq_row("AACIU", "Armada Unit"),
            other_row("DEF-UN", "DEF-UN", "DEF Equity", "NYSE"),
            other_row("GHI=", "GHI=", "GHI Corp", "NYSE"),
            nasdaq_row("AACIR", "Armada Right"),
            other_row("JKL.RT", "JKL.RT", "JKL Corp", "NYSE"),
            other_row("MNO^", "MNO^", "MNO Corp", "NYSE"),
            other_row("TWN", "TWN", "2029 Notes due 2029", "NYSE"),
            other_row("ETNX", "ETNX", "Macro Strategy ETN", "NYSE Arca"),
            other_row("BABA", "BABA", "Alibaba Group Holding Limited ADS", "NYSE"),
            nasdaq_row("SHOP", "Shopify Inc."),
        ];

        let sec_entries = vec![
            sec_entry("0000320193", "Apple Inc.", "AAPL", "Nasdaq"),
            sec_entry("0000731766", "UNITEDHEALTH GROUP INC", "UNH", "NYSE"),
            sec_entry(
                "0001437578",
                "Bright Horizons Family Solutions Inc.",
                "BFAM",
                "NYSE",
            ),
            sec_entry("0001810019", "Rackspace Technology, Inc.", "RXT", "Nasdaq"),
            sec_entry(
                "0001999999",
                "Alpha Merger Vehicle Corp.",
                "SPAC1",
                "Nasdaq",
            ),
            sec_entry("0001577552", "Alibaba Group Holding Ltd", "BABA", "NYSE"),
            sec_entry("0001594805", "SHOPIFY INC.", "SHOP", "NYSE"),
        ];

        let mut metadata = BTreeMap::new();
        metadata.insert(
            "0001999999".into(),
            CikMetadata {
                sic_code: Some(6770),
                filer_type: SecFilerType::Domestic10K,
            },
        );
        metadata.insert(
            "0001577552".into(),
            CikMetadata {
                sic_code: Some(7389),
                filer_type: SecFilerType::Foreign20F,
            },
        );
        metadata.insert(
            "0001594805".into(),
            CikMetadata {
                sic_code: Some(7372),
                filer_type: SecFilerType::Canadian40F,
            },
        );

        let domestic_only = filter_us_operating_equities(
            &listings,
            &sec_entries,
            &metadata,
            &UsUniverseFilterConfig::default(),
        )?;
        let kept_tickers: Vec<&str> = domestic_only
            .listings
            .iter()
            .map(|l| l.ticker.as_str())
            .collect();
        assert_eq!(kept_tickers, vec!["AAPL", "BFAM", "RXT", "UNH"]);
        assert_eq!(domestic_only.excluded.len(), 21);

        let with_foreign = filter_us_operating_equities(
            &listings,
            &sec_entries,
            &metadata,
            &UsUniverseFilterConfig {
                foreign_issuers: ForeignIssuerPolicy::Include,
                sec_cik: SecCikRequirement::Required,
            },
        )?;
        let foreign_tickers: Vec<&str> = with_foreign
            .listings
            .iter()
            .map(|l| l.ticker.as_str())
            .collect();
        assert_eq!(
            foreign_tickers,
            vec!["AAPL", "BABA", "BFAM", "RXT", "SHOP", "UNH"]
        );
        Ok(())
    }

    #[test]
    fn excludes_real_estate_and_reit_sics_before_any_fetch() -> Result<()> {
        let listings = vec![
            nasdaq_row("OFCE", "Office Operator Inc."),
            nasdaq_row("REIT", "Equity Trust Inc."),
            nasdaq_row("BRKR", "Realty Brokerage Inc."),
            nasdaq_row("TECH", "Software Inc."),
        ];
        let sec_entries = vec![
            sec_entry("0000000101", "Office Operator Inc.", "OFCE", "Nasdaq"),
            sec_entry("0000000102", "Equity Trust Inc.", "REIT", "Nasdaq"),
            sec_entry("0000000103", "Realty Brokerage Inc.", "BRKR", "Nasdaq"),
            sec_entry("0000000104", "Software Inc.", "TECH", "Nasdaq"),
        ];
        let mut metadata = BTreeMap::new();
        for (cik, sic) in [
            ("0000000101", 6512),
            ("0000000102", 6798),
            ("0000000103", 6531),
            ("0000000104", 7372),
        ] {
            metadata.insert(
                cik.into(),
                CikMetadata {
                    sic_code: Some(sic),
                    filer_type: SecFilerType::Domestic10K,
                },
            );
        }
        let result = filter_us_operating_equities(
            &listings,
            &sec_entries,
            &metadata,
            &UsUniverseFilterConfig::default(),
        )?;
        let kept: Vec<&str> = result.listings.iter().map(|l| l.ticker.as_str()).collect();
        assert_eq!(kept, vec!["TECH"]);
        assert_eq!(result.excluded.len(), 3);
        assert!(
            result
                .excluded
                .iter()
                .all(|e| e.reason.starts_with("excluded_real_estate"))
        );
        assert!(
            !is_real_estate_sic(6499) && !is_real_estate_sic(6600) && !is_real_estate_sic(6799)
        );
        Ok(())
    }

    #[test]
    fn groups_multiclass_cik_issuers_and_sums_market_caps() -> Result<()> {
        let listings = vec![
            UsEquityListing {
                ticker: "GOOGL".into(),
                canonical_ticker: "GOOGL".into(),
                name: "Alphabet Inc. Class A".into(),
                exchange: "NASDAQ".into(),
                cik: Some("0001652044".into()),
                sic_code: Some(7370),
                filer_type: SecFilerType::Domestic10K,
            },
            UsEquityListing {
                ticker: "GOOG".into(),
                canonical_ticker: "GOOG".into(),
                name: "Alphabet Inc. Class C".into(),
                exchange: "NASDAQ".into(),
                cik: Some("0001652044".into()),
                sic_code: Some(7370),
                filer_type: SecFilerType::Domestic10K,
            },
            UsEquityListing {
                ticker: "BRK.B".into(),
                canonical_ticker: "BRK-B".into(),
                name: "Berkshire Hathaway Inc. Class B".into(),
                exchange: "NYSE".into(),
                cik: Some("0001067983".into()),
                sic_code: Some(6331),
                filer_type: SecFilerType::Domestic10K,
            },
            UsEquityListing {
                ticker: "BRK.A".into(),
                canonical_ticker: "BRK-A".into(),
                name: "Berkshire Hathaway Inc. Class A".into(),
                exchange: "NYSE".into(),
                cik: Some("0001067983".into()),
                sic_code: Some(6331),
                filer_type: SecFilerType::Domestic10K,
            },
            UsEquityListing {
                ticker: "NOCIK".into(),
                canonical_ticker: "NOCIK".into(),
                name: "Provisional Corp".into(),
                exchange: "NYSE".into(),
                cik: None,
                sic_code: None,
                filer_type: SecFilerType::Unknown,
            },
        ];

        let groups = group_by_cik(&listings)?;
        assert_eq!(groups.len(), 3);

        let brk = groups
            .iter()
            .find(|g| g.cik() == Some("0001067983"))
            .ok_or_else(|| Error::Invalid("missing BRK group".into()))?;
        assert_eq!(brk.issuer_id(), "cik:0001067983");
        assert_eq!(brk.issuer_key, EquityIssuerKey::Cik("0001067983".into()));
        assert_eq!(brk.primary_ticker, "BRK.A");
        assert_eq!(brk.share_class_count(), 2);

        let goog = groups
            .iter()
            .find(|g| g.cik() == Some("0001652044"))
            .ok_or_else(|| Error::Invalid("missing GOOG group".into()))?;
        assert_eq!(goog.primary_ticker, "GOOG");
        assert_eq!(goog.share_class_count(), 2);

        let provisional = groups
            .iter()
            .find(|g| g.cik().is_none())
            .ok_or_else(|| Error::Invalid("missing provisional group".into()))?;
        assert_eq!(provisional.issuer_id(), "provisional:NOCIK");
        assert_eq!(
            provisional.issuer_key,
            EquityIssuerKey::Provisional("NOCIK".into())
        );
        assert_eq!(provisional.primary_ticker, "NOCIK");
        assert_eq!(provisional.share_class_count(), 1);

        let summed = sum_class_market_caps(&[
            Decimal::from(120_000_000_000_i64),
            Decimal::from(90_000_000_000_i64),
        ]);
        assert_eq!(
            summed,
            Some((Decimal::from(210_000_000_000_i64), MarketCapTier::Mega))
        );
        assert_eq!(sum_class_market_caps(&[]), None);
        assert_eq!(sum_class_market_caps(&[Decimal::ZERO]), None);
        assert_eq!(sum_class_market_caps(&[Decimal::MAX, Decimal::ONE]), None);
        Ok(())
    }

    #[test]
    fn assigns_market_cap_tiers_and_enforces_investable_floor() -> Result<()> {
        assert_eq!(
            assign_market_cap_tier(Decimal::from(250_000_000_000_i64)),
            MarketCapTier::Mega
        );
        assert_eq!(
            assign_market_cap_tier(Decimal::from(15_000_000_000_i64)),
            MarketCapTier::Large
        );
        assert_eq!(
            assign_market_cap_tier(Decimal::from(5_000_000_000_i64)),
            MarketCapTier::Mid
        );
        assert_eq!(
            assign_market_cap_tier(Decimal::from(500_000_000_i64)),
            MarketCapTier::Small
        );
        assert_eq!(
            assign_market_cap_tier(Decimal::from(75_000_000_i64)),
            MarketCapTier::Micro
        );
        assert_eq!(
            assign_market_cap_tier(Decimal::from(25_000_000_i64)),
            MarketCapTier::Nano
        );

        let floor = Some(Decimal::from(50_000_000_i64));
        assert!(!is_investable_for_ranking(
            Some(Decimal::from(49_999_999_i64)),
            floor
        ));
        assert!(is_investable_for_ranking(
            Some(Decimal::from(50_000_000_i64)),
            floor
        ));
        assert!(!is_investable_for_ranking(None, floor));
        assert!(is_investable_for_ranking(
            Some(Decimal::from(10_000_000_i64)),
            None
        ));
        assert!(!is_investable_for_ranking(Some(Decimal::ZERO), None));
        Ok(())
    }

    #[test]
    fn request_builders_and_error_paths_are_deterministic() -> Result<()> {
        let nasdaq = nasdaq_listed_request();
        assert_eq!(nasdaq.dataset, Dataset::NasdaqListed);
        assert!(nasdaq.service == Service::NasdaqTrader);
        assert_eq!(nasdaq.endpoint, "dynamic/SymDir/nasdaqlisted.txt");

        let other = other_listed_request();
        assert_eq!(other.dataset, Dataset::OtherListed);
        assert!(other.service == Service::NasdaqTrader);
        assert_eq!(other.endpoint, "dynamic/SymDir/otherlisted.txt");

        let sec = sec_ticker_exchange_request();
        assert_eq!(sec.dataset, Dataset::SecTickerExchangeMap);
        assert!(sec.service == Service::Sec);
        assert_eq!(sec.endpoint, "files/company_tickers_exchange.json");

        let missing_fields = raw_payload(
            Dataset::SecTickerExchangeMap,
            "sec/files/company_tickers_exchange.json",
            br#"{"fields":["cik","name"],"data":[]}"#,
        )?;
        assert!(matches!(
            parse_sec_ticker_exchange_map(&missing_fields),
            Err(Error::Source(_))
        ));

        let bad_header = raw_payload(
            Dataset::NasdaqListed,
            "nasdaq_trader/dynamic/SymDir/nasdaqlisted.txt",
            b"Wrong|Header\n",
        )?;
        assert!(matches!(
            parse_nasdaq_listed(&bad_header),
            Err(Error::Source(_))
        ));

        let extra_col = raw_payload(
            Dataset::NasdaqListed,
            "nasdaq_trader/dynamic/SymDir/nasdaqlisted.txt",
            concat!(
                "Symbol|Security Name|Market Category|Test Issue|Financial Status|Round Lot Size|ETF|NextShares\n",
                "AAPL|Apple Inc.|Q|N|N|100|N|N|EXTRA\n",
            )
            .as_bytes(),
        )?;
        assert!(matches!(
            parse_nasdaq_listed(&extra_col),
            Err(Error::Source(_))
        ));

        let config = UsUniverseFilterConfig::default();
        assert_eq!(config.foreign_issuers, ForeignIssuerPolicy::Exclude);
        assert_eq!(config.sec_cik, SecCikRequirement::Optional);

        let policy: crate::policy::Policy = toml::from_str(include_str!("../../policy.toml"))?;
        let mut provider = Provider::live_free(&policy);
        let mut collector = Collector::new(1, None);
        assert!(matches!(
            collect_full_us("2026-13-45", &config, &mut provider, &mut collector),
            Err(Error::Invalid(_))
        ));
        assert!(collector.attempts.is_empty());
        Ok(())
    }

    #[test]
    fn group_by_cik_enforces_max_issuers_bound() -> Result<()> {
        let mut listings = Vec::new();
        listings
            .try_reserve(MAX_ISSUERS.saturating_add(1))
            .map_err(|_| Error::Limit("test allocation".into()))?;
        for idx in 0..MAX_ISSUERS {
            listings.push(UsEquityListing {
                ticker: format!("T{idx}"),
                canonical_ticker: format!("T{idx}"),
                name: "Test Issuer".into(),
                exchange: "NASDAQ".into(),
                cik: None,
                sic_code: None,
                filer_type: SecFilerType::Unknown,
            });
        }
        assert_eq!(group_by_cik(&listings)?.len(), MAX_ISSUERS);
        listings.push(UsEquityListing {
            ticker: "TOVER".into(),
            canonical_ticker: "TOVER".into(),
            name: "Overflow Issuer".into(),
            exchange: "NASDAQ".into(),
            cik: None,
            sic_code: None,
            filer_type: SecFilerType::Unknown,
        });
        assert!(matches!(group_by_cik(&listings), Err(Error::Limit(_))));
        Ok(())
    }
}

#[cfg(test)]
mod proptests {
    use proptest::prelude::*;
    use rust_decimal::Decimal;

    use super::{assign_market_cap_tier, is_investable_for_ranking, sum_class_market_caps};
    use crate::kernel;

    proptest! {
        #[test]
        fn investable_floor_handles_integers_fractions_and_none(
            cap_cents in proptest::option::of(-10_000_000_00_i64..=50_000_000_000_i64),
            floor_cents in proptest::option::of(-10_000_000_00_i64..=20_000_000_000_i64),
        ) {
            let cap = cap_cents.map(|c| Decimal::new(c, 2));
            let floor = floor_cents.map(|f| Decimal::new(f, 2));
            let actual = is_investable_for_ranking(cap, floor);
            let expected = match (cap, floor) {
                (Some(c), Some(f)) => c > Decimal::ZERO && (f <= Decimal::ZERO || c >= f),
                (Some(c), None) => c > Decimal::ZERO,
                (None, Some(_)) => false,
                (None, None) => true,
            };
            prop_assert_eq!(actual, expected);
            if let (Some(c), Some(f)) = (cap, floor)
                && c.fract().is_zero()
                && f.fract().is_zero()
                && let (Ok(ci), Ok(fi)) = (i64::try_from(c), i64::try_from(f))
            {
                prop_assert_eq!(actual, kernel::meets_investable_floor_usd(ci, fi));
            }
        }

        #[test]
        fn sum_class_market_caps_handles_positive_nonpositive_empty_and_overflow(
            caps in prop::collection::vec(-1_000_000_i64..=100_000_000_000_i64, 0..=6),
        ) {
            let decs: Vec<Decimal> = caps.iter().map(|c| Decimal::from(*c)).collect();
            let summed = sum_class_market_caps(&decs);
            if caps.is_empty() || caps.iter().any(|c| *c <= 0) {
                prop_assert_eq!(summed, None);
            } else {
                let expected_sum: i128 = caps.iter().map(|c| i128::from(*c)).sum();
                prop_assert!(summed.is_some());
                if let Some((total, tier)) = summed {
                    prop_assert_eq!(total, Decimal::from(expected_sum));
                    prop_assert_eq!(tier, assign_market_cap_tier(total));
                }
            }
            prop_assert_eq!(sum_class_market_caps(&[Decimal::MAX, Decimal::ONE]), None);
        }
    }
}
