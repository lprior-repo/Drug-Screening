//! Grouped-daily flat-file price provider and full-US batch price orchestration.
//!
//! Each grouped-daily flat file holds one trading day across the US equity
//! universe (up to `MAX_GROUPED_ROWS`). Files are filtered in a single O(N) pass
//! to requested tickers, keeping `raw_close` and `split_adjusted_close`
//! strictly distinct; a raw close is never silently copied into
//! `split_adjusted_close`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use rust_decimal::Decimal;
use serde_json::Value;

use crate::{
    error::{Error, Result},
    model::{
        DailyPriceAnchor, Dataset, MAX_PAYLOAD_BYTES, MonthlyClose, Observation, PriceHistory,
        Provenance, RawPayload, Split, SplitHistoryCoverage, validate_date, validate_timestamp,
    },
};

use super::{
    collect::Collector,
    transport::{Request, Service},
};

pub const MAX_GROUPED_ROWS: usize = 30_000;
pub const MAX_US_BATCH_TICKERS: usize = 15_000;
pub const SYMBOLS_PER_QUERY: usize = 100;

const MAX_CSV_COLUMNS: usize = 64;
const MAX_SYMBOL_BYTES: usize = 24;
const MAX_CURRENCY_BYTES: usize = 16;
const MAX_DECIMAL_BYTES: usize = 64;
const MAX_GROUPED_DATES: usize = 5_000;
const MAX_MONTHS_PER_SYMBOL: usize = 400;
const MAX_SPLITS_PER_TICKER: usize = 1_000;
const CURRENT_ENDPOINT_LOOKBACK_DAYS: i64 = 14;
const PRIOR_ENDPOINT_LOOKBACK_DAYS: i64 = 21;

/// Quote currency classification for a grouped-daily equity row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuoteCurrency {
    Usd,
    NonUsd(String),
    Unspecified,
}

impl QuoteCurrency {
    pub fn is_usd(&self) -> bool {
        matches!(self, Self::Usd)
    }
}

/// One validated row extracted from a grouped-daily CSV or JSONL payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupedDailyRow {
    pub ticker: String,
    pub source_symbol: String,
    pub date: String,
    pub raw_close: Decimal,
    pub split_adjusted_close: Option<Decimal>,
    pub volume: Option<u64>,
    pub currency: QuoteCurrency,
    pub location: String,
    pub payload_hash: String,
    pub source: String,
    pub retrieved_at: String,
}

/// Assembled latest raw close and multi-horizon price history for one security.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupedDailyMarketData {
    pub price: Observation,
    pub price_date: Option<String>,
    pub price_history: Option<PriceHistory>,
}

/// Deterministic batch plan for full-US symbol queries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BatchPlan {
    pub total_tickers: usize,
    pub batch_count: usize,
    pub batches: Vec<Vec<String>>,
}

struct EndpointQueryContext<'a> {
    as_of: &'a str,
    as_of_month: &'a str,
    current_window: (String, String),
    prior_window: (String, String),
}

impl<'a> EndpointQueryContext<'a> {
    fn new(as_of: &'a str) -> Result<Self> {
        validate_date(as_of)?;
        let (current_window, prior_window) = endpoint_windows(as_of)?;
        let as_of_month = as_of
            .get(..7)
            .ok_or_else(|| Error::Invalid("as-of date lacks YYYY-MM prefix".into()))?;
        Ok(Self {
            as_of,
            as_of_month,
            current_window,
            prior_window,
        })
    }
}

struct TickerIndex {
    exact: BTreeSet<String>,
    by_canonical: BTreeMap<String, Vec<String>>,
}

impl TickerIndex {
    fn build(tickers: &BTreeSet<String>) -> Result<Self> {
        if tickers.len() > MAX_US_BATCH_TICKERS {
            return Err(Error::Limit(
                "requested ticker set exceeds MAX_US_BATCH_TICKERS".into(),
            ));
        }
        let mut exact = BTreeSet::new();
        let mut by_canonical: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for ticker in tickers {
            let normalized = normalize_requested_ticker(ticker)?;
            let canonical = canonical_symbol_key(&normalized);
            exact.insert(normalized.clone());
            if let Some(entry) = by_canonical.get_mut(&canonical) {
                if !entry.contains(&normalized) {
                    if entry.len() >= MAX_US_BATCH_TICKERS {
                        return Err(Error::Limit(
                            "canonical ticker bucket exceeds MAX_US_BATCH_TICKERS".into(),
                        ));
                    }
                    entry
                        .try_reserve(1)
                        .map_err(|_| Error::Limit("ticker index bucket allocation".into()))?;
                    entry.push(normalized);
                }
            } else {
                let mut entry = Vec::new();
                entry
                    .try_reserve(1)
                    .map_err(|_| Error::Limit("ticker index bucket allocation".into()))?;
                entry.push(normalized);
                by_canonical.insert(canonical, entry);
            }
        }
        Ok(Self {
            exact,
            by_canonical,
        })
    }

    fn resolve(&self, raw_symbol: &str) -> Result<Option<(String, String)>> {
        let trimmed = raw_symbol.trim().to_ascii_uppercase();
        if !valid_flat_file_symbol(&trimmed) {
            return Ok(None);
        }
        if let Some(exact) = self.exact.get(&trimmed) {
            return Ok(Some((exact.clone(), trimmed)));
        }
        let Some(candidates) = self.by_canonical.get(&canonical_symbol_key(&trimmed)) else {
            return Ok(None);
        };
        if candidates.len() == 1 {
            let matched = candidates
                .first()
                .ok_or_else(|| Error::Integrity("ticker index candidate missing".into()))?;
            return Ok(Some((matched.clone(), trimmed)));
        }
        Err(Error::Invalid(format!(
            "ambiguous requested ticker separator match for symbol {trimmed}"
        )))
    }
}

#[derive(Clone, Copy)]
struct CsvColumns {
    ticker: usize,
    date: usize,
    raw_close: usize,
    split_adjusted_close: Option<usize>,
    volume: Option<usize>,
    currency: Option<usize>,
}

struct RawFields {
    ticker: String,
    source_symbol: String,
    date: String,
    raw_close: Decimal,
    split_adjusted_close: Option<Decimal>,
    volume: Option<u64>,
    currency: QuoteCurrency,
    line_num: u64,
}

struct TickerHistoryAccumulator<'a> {
    months: BTreeMap<String, &'a GroupedDailyRow>,
    daily_endpoints: Vec<DailyPriceAnchor>,
    hashes: BTreeSet<String>,
    saw_non_usd: bool,
    saw_unadjusted_usable: bool,
}

/// Parses one grouped-daily CSV flat file in a single O(N) pass filtered to
/// `tickers`. Never copies `raw_close` into `split_adjusted_close`.
pub fn parse_grouped_daily_csv(
    payload: &RawPayload,
    tickers: &BTreeSet<String>,
) -> Result<Vec<GroupedDailyRow>> {
    parse_csv_with_index(payload, &TickerIndex::build(tickers)?)
}

/// Parses one grouped-daily JSONL flat file in a single O(N) pass filtered to
/// `tickers`. Never copies `raw_close` into `split_adjusted_close`.
pub fn parse_grouped_daily_jsonl(
    payload: &RawPayload,
    tickers: &BTreeSet<String>,
) -> Result<Vec<GroupedDailyRow>> {
    parse_jsonl_with_index(payload, &TickerIndex::build(tickers)?)
}

/// Auto-detects CSV vs JSONL grouped-daily payload and parses in one O(N) pass.
pub fn parse_grouped_daily_payload(
    payload: &RawPayload,
    tickers: &BTreeSet<String>,
) -> Result<Vec<GroupedDailyRow>> {
    parse_payload_with_index(payload, &TickerIndex::build(tickers)?)
}

fn parse_payload_with_index(
    payload: &RawPayload,
    index: &TickerIndex,
) -> Result<Vec<GroupedDailyRow>> {
    validate_payload_size(payload)?;
    let bytes = strip_utf8_bom(&payload.bytes);
    let first_non_ws = bytes.iter().copied().find(|b| !b.is_ascii_whitespace());
    if first_non_ws == Some(b'{') || payload.reference.source.ends_with(".jsonl") {
        parse_jsonl_with_index(payload, index)
    } else {
        parse_csv_with_index(payload, index)
    }
}

fn open_csv_reader(bytes: &[u8]) -> Result<(csv::Reader<&[u8]>, CsvColumns)> {
    if bytes.is_empty() {
        return Err(Error::Source("grouped-daily CSV payload is empty".into()));
    }
    let mut reader = csv::ReaderBuilder::new()
        .trim(csv::Trim::All)
        .from_reader(bytes);
    let headers = reader.headers()?.clone();
    if headers.is_empty() {
        return Err(Error::Source("grouped-daily CSV header is empty".into()));
    }
    if headers.len() > MAX_CSV_COLUMNS {
        return Err(Error::Limit(
            "grouped-daily CSV exceeds column limit".into(),
        ));
    }
    let cols = resolve_csv_columns(&headers)?;
    Ok((reader, cols))
}

fn parse_csv_record(
    record: &csv::StringRecord,
    cols: CsvColumns,
    index: &TickerIndex,
    line_num: u64,
) -> Result<Option<RawFields>> {
    let raw_symbol = record
        .get(cols.ticker)
        .ok_or_else(|| Error::Source("grouped-daily CSV ticker cell missing".into()))?;
    let Some((ticker, source_symbol)) = index.resolve(raw_symbol)? else {
        return Ok(None);
    };
    let date = csv_cell(record, Some(cols.date))
        .ok_or_else(|| Error::Source("grouped-daily CSV date cell missing".into()))?
        .to_owned();
    let raw_close = parse_positive_decimal_text(
        record
            .get(cols.raw_close)
            .ok_or_else(|| Error::Source("grouped-daily CSV close cell missing".into()))?,
        "raw close",
    )?;
    let split_adjusted_close = csv_cell(record, cols.split_adjusted_close)
        .map(|t| parse_positive_decimal_text(t, "split_adjusted_close"))
        .transpose()?;
    let volume = csv_cell(record, cols.volume)
        .map(|t| {
            t.parse::<u64>()
                .map_err(|_| Error::Source("invalid grouped-daily volume".into()))
        })
        .transpose()?;
    let currency = parse_optional_currency(csv_cell(record, cols.currency))?;
    Ok(Some(RawFields {
        ticker,
        source_symbol,
        date,
        raw_close,
        split_adjusted_close,
        volume,
        currency,
        line_num,
    }))
}

fn parse_csv_with_index(payload: &RawPayload, index: &TickerIndex) -> Result<Vec<GroupedDailyRow>> {
    validate_payload_size(payload)?;
    let bytes = strip_utf8_bom(&payload.bytes);
    let (mut reader, cols) = open_csv_reader(bytes)?;
    let (mut rows, mut seen_keys, mut total_rows) = (Vec::new(), BTreeSet::new(), 0_usize);
    for record_result in reader.records() {
        total_rows = total_rows.saturating_add(1);
        if total_rows > MAX_GROUPED_ROWS {
            return Err(Error::Limit(
                "grouped-daily CSV exceeds MAX_GROUPED_ROWS".into(),
            ));
        }
        let record = record_result?;
        let line_num = match record.position() {
            Some(pos) => pos.line(),
            None => u64::try_from(total_rows)
                .ok()
                .and_then(|n| n.checked_add(1))
                .ok_or_else(|| Error::Limit("grouped-daily CSV line counter overflow".into()))?,
        };
        if let Some(fields) = parse_csv_record(&record, cols, index, line_num)? {
            push_validated_row(&mut rows, &mut seen_keys, payload, fields)?;
        }
    }
    Ok(rows)
}

fn parse_jsonl_line(line: &str, line_num: u64, index: &TickerIndex) -> Result<Option<RawFields>> {
    let value: Value = serde_json::from_str(line)?;
    let object = value.as_object().ok_or_else(|| {
        Error::Source(format!(
            "grouped-daily JSONL line {line_num} is not a JSON object"
        ))
    })?;
    let raw_symbol = json_symbol(object, line_num)?;
    let Some((ticker, source_symbol)) = index.resolve(&raw_symbol)? else {
        return Ok(None);
    };
    let date = object
        .get("date")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| {
            Error::Source(format!(
                "grouped-daily JSONL line {line_num} missing date field"
            ))
        })?
        .to_owned();
    Ok(Some(RawFields {
        ticker,
        source_symbol,
        date,
        raw_close: json_raw_close(object, line_num)?,
        split_adjusted_close: json_split_adjusted_close(object, line_num)?,
        volume: json_optional_volume(object.get("volume"), line_num)?,
        currency: json_optional_currency(object.get("currency"), line_num)?,
        line_num,
    }))
}

fn parse_jsonl_with_index(
    payload: &RawPayload,
    index: &TickerIndex,
) -> Result<Vec<GroupedDailyRow>> {
    validate_payload_size(payload)?;
    let text = std::str::from_utf8(strip_utf8_bom(&payload.bytes))
        .map_err(|_| Error::Source("grouped-daily JSONL payload is not valid UTF-8".into()))?;
    if text.trim().is_empty() {
        return Err(Error::Source("grouped-daily JSONL payload is empty".into()));
    }
    let (mut rows, mut seen_keys, mut total_rows) = (Vec::new(), BTreeSet::new(), 0_usize);
    for (line_idx, raw_line) in text.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        total_rows = total_rows.saturating_add(1);
        if total_rows > MAX_GROUPED_ROWS {
            return Err(Error::Limit(
                "grouped-daily JSONL exceeds MAX_GROUPED_ROWS".into(),
            ));
        }
        let line_num = u64::try_from(line_idx)
            .ok()
            .and_then(|n| n.checked_add(1))
            .ok_or_else(|| Error::Limit("grouped-daily JSONL line counter overflow".into()))?;
        if let Some(fields) = parse_jsonl_line(line, line_num, index)? {
            push_validated_row(&mut rows, &mut seen_keys, payload, fields)?;
        }
    }
    Ok(rows)
}

fn push_validated_row(
    rows: &mut Vec<GroupedDailyRow>,
    seen_keys: &mut BTreeSet<(String, String)>,
    payload: &RawPayload,
    fields: RawFields,
) -> Result<()> {
    validate_date(&fields.date)?;
    if !seen_keys.insert((fields.ticker.clone(), fields.date.clone())) {
        return Err(Error::Source(format!(
            "duplicate grouped-daily row for {} on {}",
            fields.ticker, fields.date
        )));
    }
    if rows.len() >= MAX_GROUPED_ROWS {
        return Err(Error::Limit(
            "grouped-daily matched rows exceed MAX_GROUPED_ROWS".into(),
        ));
    }
    rows.try_reserve(1)
        .map_err(|_| Error::Limit("grouped-daily row allocation".into()))?;
    rows.push(GroupedDailyRow {
        ticker: fields.ticker,
        source_symbol: fields.source_symbol,
        date: fields.date,
        raw_close: fields.raw_close,
        split_adjusted_close: fields.split_adjusted_close,
        volume: fields.volume,
        currency: fields.currency,
        location: format!("line:{}", fields.line_num),
        payload_hash: payload.reference.hash.clone(),
        source: payload.reference.source.clone(),
        retrieved_at: payload.reference.retrieved_at.clone(),
    });
    Ok(())
}

fn validate_split_coverage(
    raw_close: Decimal,
    row_date: &str,
    as_of: &str,
    coverage: &SplitHistoryCoverage,
) -> Result<()> {
    if raw_close <= Decimal::ZERO {
        return Err(Error::Invalid(
            "raw_close must be positive for split adjustment".into(),
        ));
    }
    validate_date(row_date)?;
    validate_date(as_of)?;
    if row_date > as_of {
        return Err(Error::Invalid(
            "row_date cannot follow as_of during split adjustment".into(),
        ));
    }
    if !coverage.complete {
        return Err(Error::Integrity(
            "cannot derive split_adjusted_close without verified complete split-history coverage"
                .into(),
        ));
    }
    let from_date = coverage.from_date.as_deref().ok_or_else(|| {
        Error::Integrity("verified split-history coverage requires from_date".into())
    })?;
    validate_date(from_date)?;
    validate_date(&coverage.through_date)?;
    if from_date > row_date || coverage.through_date.as_str() < as_of {
        return Err(Error::Integrity(
            "split-history coverage does not span [row_date, as_of]".into(),
        ));
    }
    Ok(())
}

fn collect_applicable_splits<'a>(
    splits: &'a [Split],
    row_date: &str,
    as_of: &str,
) -> Result<Vec<(&'a str, Decimal, Decimal)>> {
    if splits.len() > MAX_SPLITS_PER_TICKER {
        return Err(Error::Limit(
            "verified split schedule exceeds MAX_SPLITS_PER_TICKER".into(),
        ));
    }
    let mut seen_dates = BTreeSet::new();
    let mut applicable = Vec::new();
    applicable
        .try_reserve(splits.len())
        .map_err(|_| Error::Limit("applicable splits allocation".into()))?;
    for split in splits {
        validate_date(&split.date)?;
        if !seen_dates.insert(split.date.as_str()) {
            return Err(Error::Integrity(format!(
                "duplicate split date {} in verified schedule",
                split.date
            )));
        }
        let num = split
            .numerator
            .amount()
            .filter(|v| *v > Decimal::ZERO)
            .ok_or_else(|| {
                Error::Integrity(format!("split {} lacks positive numerator", split.date))
            })?;
        let den = split
            .denominator
            .amount()
            .filter(|v| *v > Decimal::ZERO)
            .ok_or_else(|| {
                Error::Integrity(format!("split {} lacks positive denominator", split.date))
            })?;
        if split.date.as_str() > row_date && split.date.as_str() <= as_of {
            applicable.push((split.date.as_str(), num, den));
        }
    }
    applicable.sort_by(|a, b| a.0.cmp(b.0));
    Ok(applicable)
}

fn compute_split_adjusted_close(
    raw_close: Decimal,
    applicable: &[(&str, Decimal, Decimal)],
) -> Result<Decimal> {
    let combined = applicable
        .iter()
        .try_fold((Decimal::ONE, Decimal::ONE), |(an, ad), (_, n, d)| {
            Some((an.checked_mul(*n)?, ad.checked_mul(*d)?))
        });
    let adjusted = if let Some((tn, td)) = combined
        && let Some(prod) = raw_close.checked_mul(td)
        && let Some(q) = prod.checked_div(tn)
    {
        q
    } else {
        let mut running = raw_close;
        for (_, num, den) in applicable {
            running = running
                .checked_mul(*den)
                .and_then(|v| v.checked_div(*num))
                .ok_or_else(|| Error::Limit("split adjustment arithmetic overflow".into()))?;
        }
        running
    };
    if adjusted <= Decimal::ZERO {
        return Err(Error::Integrity(
            "split-adjusted close underflowed to non-positive decimal".into(),
        ));
    }
    Ok(adjusted)
}

/// Deterministically computes a backward-adjusted close from a verified
/// complete `Split` schedule covering `[row_date, as_of]`.
///
/// Only splits strictly after `row_date` and on or before `as_of` apply:
/// `split_adjusted_close = raw_close * product(denominator / numerator)`.
pub fn apply_verified_splits(
    raw_close: Decimal,
    row_date: &str,
    as_of: &str,
    splits: &[Split],
    coverage: &SplitHistoryCoverage,
) -> Result<Decimal> {
    validate_split_coverage(raw_close, row_date, as_of, coverage)?;
    let applicable = collect_applicable_splits(splits, row_date, as_of)?;
    compute_split_adjusted_close(raw_close, &applicable)
}

fn split_adjusted_close_agrees(existing: Decimal, adjusted: Decimal) -> bool {
    let tolerance = Decimal::new(5, 3);
    existing
        .checked_sub(adjusted)
        .is_some_and(|diff| diff.abs() <= tolerance)
}

/// Applies a verified complete split schedule to rows belonging to `ticker`
/// when `split_adjusted_close` was omitted, or verifies agreement if present.
pub fn apply_verified_splits_to_rows(
    rows: &mut [GroupedDailyRow],
    ticker: &str,
    as_of: &str,
    splits: &[Split],
    coverage: &SplitHistoryCoverage,
) -> Result<()> {
    let target = normalize_requested_ticker(ticker)?;
    for row in rows.iter_mut().filter(|r| r.ticker == target) {
        let adjusted = apply_verified_splits(row.raw_close, &row.date, as_of, splits, coverage)?;
        match row.split_adjusted_close {
            Some(existing) if !split_adjusted_close_agrees(existing, adjusted) => {
                return Err(Error::Integrity(format!(
                    "feed split_adjusted_close disagrees with verified split schedule for {} on {}",
                    row.ticker, row.date
                )));
            }
            Some(_) => {}
            None => row.split_adjusted_close = Some(adjusted),
        }
    }
    Ok(())
}

struct ValidatedSplitSchedule<'a> {
    from_date: &'a str,
    splits: Vec<(&'a str, Decimal, Decimal)>,
}

fn build_verified_split_index<'a>(
    verified_splits: &'a BTreeMap<String, (Vec<Split>, SplitHistoryCoverage)>,
    as_of: &str,
) -> Result<HashMap<String, ValidatedSplitSchedule<'a>>> {
    validate_date(as_of)?;
    let mut indexed = HashMap::new();
    indexed
        .try_reserve(verified_splits.len())
        .map_err(|_| Error::Limit("verified split index allocation".into()))?;
    for (raw_ticker, (splits, coverage)) in verified_splits {
        let normalized = normalize_requested_ticker(raw_ticker)?;
        let key = canonical_symbol_key(&normalized);
        if !coverage.complete {
            return Err(Error::Integrity(
                "cannot derive split_adjusted_close without verified complete split-history coverage"
                    .into(),
            ));
        }
        let from_date = coverage.from_date.as_deref().ok_or_else(|| {
            Error::Integrity("verified split-history coverage requires from_date".into())
        })?;
        validate_date(from_date)?;
        validate_date(&coverage.through_date)?;
        if coverage.through_date.as_str() < as_of {
            return Err(Error::Integrity(
                "split-history coverage does not span [row_date, as_of]".into(),
            ));
        }
        if splits.len() > MAX_SPLITS_PER_TICKER {
            return Err(Error::Limit(
                "verified split schedule exceeds MAX_SPLITS_PER_TICKER".into(),
            ));
        }
        let mut seen_dates = BTreeSet::new();
        let mut validated = Vec::new();
        validated
            .try_reserve(splits.len())
            .map_err(|_| Error::Limit("validated splits allocation".into()))?;
        for split in splits {
            validate_date(&split.date)?;
            if !seen_dates.insert(split.date.as_str()) {
                return Err(Error::Integrity(format!(
                    "duplicate split date {} in verified schedule",
                    split.date
                )));
            }
            let num = split
                .numerator
                .amount()
                .filter(|v| *v > Decimal::ZERO)
                .ok_or_else(|| {
                    Error::Integrity(format!("split {} lacks positive numerator", split.date))
                })?;
            let den = split
                .denominator
                .amount()
                .filter(|v| *v > Decimal::ZERO)
                .ok_or_else(|| {
                    Error::Integrity(format!("split {} lacks positive denominator", split.date))
                })?;
            if split.date.as_str() <= as_of {
                validated.push((split.date.as_str(), num, den));
            }
        }
        validated.sort_by(|a, b| a.0.cmp(b.0));
        if indexed
            .insert(
                key,
                ValidatedSplitSchedule {
                    from_date,
                    splits: validated,
                },
            )
            .is_some()
        {
            return Err(Error::Invalid(format!(
                "ambiguous verified split schedules for canonical ticker {normalized}"
            )));
        }
    }
    Ok(indexed)
}

fn apply_indexed_split_to_row(
    row: &mut GroupedDailyRow,
    as_of: &str,
    schedule: &ValidatedSplitSchedule<'_>,
) -> Result<()> {
    if row.raw_close <= Decimal::ZERO {
        return Err(Error::Invalid(
            "raw_close must be positive for split adjustment".into(),
        ));
    }
    if row.date.as_str() > as_of {
        return Err(Error::Invalid(
            "row_date cannot follow as_of during split adjustment".into(),
        ));
    }
    if schedule.from_date > row.date.as_str() {
        return Err(Error::Integrity(
            "split-history coverage does not span [row_date, as_of]".into(),
        ));
    }
    let start_idx = schedule
        .splits
        .partition_point(|(split_date, _, _)| *split_date <= row.date.as_str());
    let applicable = schedule.splits.get(start_idx..).unwrap_or(&[]);
    let adjusted = compute_split_adjusted_close(row.raw_close, applicable)?;
    match row.split_adjusted_close {
        Some(existing) if !split_adjusted_close_agrees(existing, adjusted) => {
            return Err(Error::Integrity(format!(
                "feed split_adjusted_close disagrees with verified split schedule for {} on {}",
                row.ticker, row.date
            )));
        }
        Some(_) => {}
        None => row.split_adjusted_close = Some(adjusted),
    }
    Ok(())
}

/// Builds per-ticker latest `Observation` + `PriceHistory` from a sorted slice
/// of dated grouped-daily `RawPayload`s.
pub fn build_grouped_daily_market_data(
    payloads: &[RawPayload],
    tickers: &BTreeSet<String>,
    as_of: &str,
) -> Result<BTreeMap<String, GroupedDailyMarketData>> {
    build_grouped_daily_market_data_inner(payloads, tickers, as_of, None)
}

/// Builds per-ticker latest `Observation` + `PriceHistory`, optionally applying
/// verified complete per-ticker split schedules where raw-only feeds omit
/// `split_adjusted_close`.
pub fn build_grouped_daily_market_data_with_splits(
    payloads: &[RawPayload],
    tickers: &BTreeSet<String>,
    as_of: &str,
    verified_splits: &BTreeMap<String, (Vec<Split>, SplitHistoryCoverage)>,
) -> Result<BTreeMap<String, GroupedDailyMarketData>> {
    build_grouped_daily_market_data_inner(payloads, tickers, as_of, Some(verified_splits))
}

fn merge_grouped_daily_row(
    by_ticker: &mut BTreeMap<String, BTreeMap<String, GroupedDailyRow>>,
    row: GroupedDailyRow,
) -> Result<()> {
    let Some(ticker_dates) = by_ticker.get_mut(&row.ticker) else {
        let mut ticker_dates = BTreeMap::new();
        let ticker = row.ticker.clone();
        ticker_dates.insert(row.date.clone(), row);
        by_ticker.insert(ticker, ticker_dates);
        return Ok(());
    };
    if let Some(prior) = ticker_dates.get(&row.date) {
        if prior.raw_close != row.raw_close
            || prior.currency != row.currency
            || (prior.split_adjusted_close.is_some()
                && row.split_adjusted_close.is_some()
                && prior.split_adjusted_close != row.split_adjusted_close)
        {
            return Err(Error::Source(format!(
                "conflicting grouped-daily observations for {} on {}",
                row.ticker, row.date
            )));
        }
        if prior.split_adjusted_close.is_none() && row.split_adjusted_close.is_some() {
            ticker_dates.insert(row.date.clone(), row);
        }
    } else {
        if ticker_dates.len() >= MAX_GROUPED_DATES {
            return Err(Error::Limit(
                "grouped-daily dates per ticker exceed MAX_GROUPED_DATES".into(),
            ));
        }
        ticker_dates.insert(row.date.clone(), row);
    }
    Ok(())
}

fn collect_grouped_daily_rows(
    payloads: &[RawPayload],
    index: &TickerIndex,
    as_of: &str,
    verified_splits: Option<&BTreeMap<String, (Vec<Split>, SplitHistoryCoverage)>>,
) -> Result<BTreeMap<String, BTreeMap<String, GroupedDailyRow>>> {
    let split_index = verified_splits
        .map(|schedules| build_verified_split_index(schedules, as_of))
        .transpose()?;
    let mut by_ticker: BTreeMap<String, BTreeMap<String, GroupedDailyRow>> = BTreeMap::new();
    for payload in payloads {
        let parsed = parse_payload_with_index(payload, index)?;
        for row in parsed {
            if row.date.as_str() <= as_of {
                merge_grouped_daily_row(&mut by_ticker, row)?;
            }
        }
    }
    if let Some(split_index) = &split_index {
        for (ticker, dated_rows) in &mut by_ticker {
            if let Some(schedule) = split_index.get(&canonical_symbol_key(ticker)) {
                for row in dated_rows.values_mut() {
                    apply_indexed_split_to_row(row, as_of, schedule)?;
                }
            }
        }
    }
    Ok(by_ticker)
}

fn build_grouped_daily_market_data_inner(
    payloads: &[RawPayload],
    tickers: &BTreeSet<String>,
    as_of: &str,
    verified_splits: Option<&BTreeMap<String, (Vec<Split>, SplitHistoryCoverage)>>,
) -> Result<BTreeMap<String, GroupedDailyMarketData>> {
    if payloads.len() > MAX_GROUPED_DATES {
        return Err(Error::Limit(
            "grouped-daily payload count exceeds MAX_GROUPED_DATES".into(),
        ));
    }
    let ctx = EndpointQueryContext::new(as_of)?;
    let index = TickerIndex::build(tickers)?;
    let by_ticker = collect_grouped_daily_rows(payloads, &index, as_of, verified_splits)?;
    let mut out = BTreeMap::new();
    for (ticker, dated_rows) in by_ticker {
        let data = assemble_ticker_market_data(&ticker, &dated_rows, &ctx)?;
        out.insert(ticker, data);
    }
    Ok(out)
}

fn build_row_provenance(row: &GroupedDailyRow, as_of: &str) -> Result<Provenance> {
    let mut transformations = Vec::new();
    transformations
        .try_reserve(4)
        .map_err(|_| Error::Limit("provenance transformations allocation".into()))?;
    transformations.push("grouped-daily flat-file close".into());
    transformations.push("raw close; no split or dividend adjustment".into());
    transformations.push("currency=USD".into());
    transformations.push(format!("asof={as_of}"));
    Ok(Provenance {
        payload_hash: row.payload_hash.clone(),
        source: row.source.clone(),
        location: row.location.clone(),
        fiscal_period: Some(row.date.clone()),
        unit: "USD_per_share".into(),
        retrieved_at: row.retrieved_at.clone(),
        transformations,
    })
}

fn build_latest_price_observation(
    ticker: &str,
    latest_row: Option<&GroupedDailyRow>,
    as_of: &str,
) -> Result<(Observation, Option<String>)> {
    match latest_row {
        Some(row) => match &row.currency {
            QuoteCurrency::Usd => Ok((
                Observation::Value {
                    amount: row.raw_close,
                    provenance: build_row_provenance(row, as_of)?,
                },
                Some(row.date.clone()),
            )),
            QuoteCurrency::NonUsd(curr) => Ok((
                Observation::Missing {
                    reason: format!(
                        "grouped-daily quote currency {curr} for {ticker} on {} is not USD",
                        row.date
                    ),
                },
                None,
            )),
            QuoteCurrency::Unspecified => Ok((
                Observation::Missing {
                    reason: format!(
                        "grouped-daily quote currency for {ticker} on {} is absent; USD is required",
                        row.date
                    ),
                },
                None,
            )),
        },
        None => Ok((
            Observation::Missing {
                reason: format!("no grouped-daily quote available for {ticker} through {as_of}"),
            },
            None,
        )),
    }
}

fn record_history_row<'a>(
    acc: &mut TickerHistoryAccumulator<'a>,
    row: &'a GroupedDailyRow,
    ctx: &EndpointQueryContext<'_>,
) -> Result<()> {
    if !row.currency.is_usd() {
        acc.saw_non_usd = true;
        return Ok(());
    }
    acc.hashes.insert(row.payload_hash.clone());
    if row.split_adjusted_close.is_none() {
        acc.saw_unadjusted_usable = true;
    }
    let month = row
        .date
        .get(..7)
        .ok_or_else(|| Error::Integrity("grouped-daily date lacks YYYY-MM prefix".into()))?
        .to_owned();
    if month.as_str() < ctx.as_of_month {
        if !acc.months.contains_key(&month) && acc.months.len() >= MAX_MONTHS_PER_SYMBOL {
            return Err(Error::Limit(
                "grouped-daily monthly closes per symbol exceed limit".into(),
            ));
        }
        acc.months.insert(month, row);
    }
    let in_current = row.date >= ctx.current_window.0 && row.date <= ctx.current_window.1;
    let in_prior = row.date >= ctx.prior_window.0 && row.date <= ctx.prior_window.1;
    if (in_current || in_prior)
        && let Some(split_adjusted_close) = row.split_adjusted_close
    {
        if acc.daily_endpoints.len() >= MAX_GROUPED_DATES {
            return Err(Error::Limit(
                "grouped-daily endpoints per symbol exceed MAX_GROUPED_DATES".into(),
            ));
        }
        acc.daily_endpoints
            .try_reserve(1)
            .map_err(|_| Error::Limit("daily endpoint allocation".into()))?;
        acc.daily_endpoints.push(DailyPriceAnchor {
            date: row.date.clone(),
            split_adjusted_close,
            payload_hash: row.payload_hash.clone(),
        });
    }
    Ok(())
}

fn collect_ticker_history_rows<'a>(
    dated_rows: &'a BTreeMap<String, GroupedDailyRow>,
    ctx: &EndpointQueryContext<'_>,
) -> Result<TickerHistoryAccumulator<'a>> {
    if dated_rows.len() > MAX_GROUPED_DATES {
        return Err(Error::Limit(
            "grouped-daily rows per symbol exceed MAX_GROUPED_DATES".into(),
        ));
    }
    let mut acc = TickerHistoryAccumulator {
        months: BTreeMap::new(),
        daily_endpoints: Vec::new(),
        hashes: BTreeSet::new(),
        saw_non_usd: false,
        saw_unadjusted_usable: false,
    };
    for row in dated_rows.values() {
        record_history_row(&mut acc, row, ctx)?;
    }
    Ok(acc)
}

fn build_monthly_close_series(
    months: BTreeMap<String, &GroupedDailyRow>,
) -> Result<(Vec<MonthlyClose>, Vec<MonthlyClose>)> {
    let mut raw_monthly = Vec::new();
    raw_monthly
        .try_reserve(months.len())
        .map_err(|_| Error::Limit("raw monthly closes allocation".into()))?;
    let mut split_adjusted_monthly = Vec::new();
    split_adjusted_monthly
        .try_reserve(months.len())
        .map_err(|_| Error::Limit("split-adjusted monthly closes allocation".into()))?;
    for (month, row) in months {
        raw_monthly.push(MonthlyClose {
            month: month.clone(),
            close: row.raw_close,
        });
        if let Some(adjusted) = row.split_adjusted_close {
            split_adjusted_monthly.push(MonthlyClose {
                month,
                close: adjusted,
            });
        }
    }
    Ok((raw_monthly, split_adjusted_monthly))
}

fn finalize_price_history(
    acc: TickerHistoryAccumulator<'_>,
    price_date: Option<&str>,
) -> Result<Option<PriceHistory>> {
    if acc.months.is_empty() && acc.daily_endpoints.is_empty() {
        return Ok(None);
    }
    let (raw_monthly, split_adjusted_monthly) = build_monthly_close_series(acc.months)?;
    let mut payload_hashes = Vec::new();
    payload_hashes
        .try_reserve(acc.hashes.len())
        .map_err(|_| Error::Limit("price history payload hashes allocation".into()))?;
    payload_hashes.extend(acc.hashes);
    let has_adjusted_endpoint = match price_date {
        Some(pd) => acc.daily_endpoints.iter().any(|anchor| anchor.date == pd),
        None => true,
    };
    let complete = !acc.saw_non_usd
        && !acc.saw_unadjusted_usable
        && raw_monthly.len() == split_adjusted_monthly.len()
        && has_adjusted_endpoint
        && (!raw_monthly.is_empty() || !acc.daily_endpoints.is_empty());
    Ok(Some(PriceHistory {
        source: "grouped_daily:flat_file".into(),
        payload_hashes,
        complete,
        raw_monthly,
        split_adjusted_monthly,
        daily_endpoints: acc.daily_endpoints,
    }))
}

fn assemble_ticker_market_data(
    ticker: &str,
    dated_rows: &BTreeMap<String, GroupedDailyRow>,
    ctx: &EndpointQueryContext<'_>,
) -> Result<GroupedDailyMarketData> {
    let latest_row = dated_rows.iter().next_back().map(|(_, row)| row);
    let (price, price_date) = build_latest_price_observation(ticker, latest_row, ctx.as_of)?;
    let acc = collect_ticker_history_rows(dated_rows, ctx)?;
    let price_history = finalize_price_history(acc, price_date.as_deref())?;
    Ok(GroupedDailyMarketData {
        price,
        price_date,
        price_history,
    })
}

fn load_grouped_daily_file(
    dir: &Path,
    date: &str,
    retrieved_at: &str,
    collector: &mut Collector<'_>,
    payloads: &mut Vec<RawPayload>,
) -> Result<()> {
    let csv_path = dir.join(format!("{date}.csv"));
    let jsonl_path = dir.join(format!("{date}.jsonl"));
    if csv_path.is_file() && jsonl_path.is_file() {
        return Err(Error::Integrity(format!(
            "ambiguous grouped-daily files for {date}: both .csv and .jsonl exist"
        )));
    }
    let (path, endpoint) = if jsonl_path.is_file() {
        (jsonl_path, format!("{date}.jsonl"))
    } else {
        (csv_path, format!("{date}.csv"))
    };
    let request = Request {
        dataset: Dataset::GroupedDailyPrices,
        subject: Some(date.to_owned()),
        service: Service::GroupedDaily,
        endpoint,
        query: Vec::new(),
    };
    if let Some(index) = collector.local(&request, &path, retrieved_at, false)? {
        if payloads.len() >= MAX_GROUPED_DATES {
            return Err(Error::Limit(
                "grouped-daily directory payload count exceeds limit".into(),
            ));
        }
        payloads
            .try_reserve(1)
            .map_err(|_| Error::Limit("grouped-daily directory payload allocation".into()))?;
        payloads.push(collector.payload(index)?.clone());
    }
    Ok(())
}

/// Loads dated grouped-daily flat files (`<dir>/{date}.csv` or `<dir>/{date}.jsonl`)
/// through `Collector::local` with `Dataset::GroupedDailyPrices` and
/// `Service::GroupedDaily`, returning payloads sorted by date.
pub(super) fn load_grouped_daily_directory(
    dir: &Path,
    dates: &[String],
    retrieved_at: &str,
    collector: &mut Collector<'_>,
) -> Result<Vec<RawPayload>> {
    validate_timestamp(retrieved_at)?;
    if dates.len() > MAX_GROUPED_DATES {
        return Err(Error::Limit(
            "grouped-daily directory date count exceeds limit".into(),
        ));
    }
    let mut unique_dates = BTreeSet::new();
    for date in dates {
        validate_date(date)?;
        unique_dates.insert(date.clone());
    }
    let mut payloads = Vec::new();
    for date in unique_dates {
        load_grouped_daily_file(dir, &date, retrieved_at, collector, &mut payloads)?;
    }
    Ok(payloads)
}

fn chunk_ordered_batches(ordered: &[String]) -> Result<Vec<Vec<String>>> {
    let max_batches = MAX_US_BATCH_TICKERS
        .checked_add(SYMBOLS_PER_QUERY.saturating_sub(1))
        .and_then(|n| n.checked_div(SYMBOLS_PER_QUERY))
        .ok_or_else(|| Error::Limit("alpaca batch count overflow".into()))?;
    let expected_batches = ordered.chunks(SYMBOLS_PER_QUERY).len();
    if expected_batches > max_batches {
        return Err(Error::Limit("alpaca batch count exceeds bound".into()));
    }
    let mut batches = Vec::new();
    batches
        .try_reserve(expected_batches)
        .map_err(|_| Error::Limit("alpaca batch vector allocation".into()))?;
    for chunk in ordered.chunks(SYMBOLS_PER_QUERY) {
        let mut batch = Vec::new();
        batch
            .try_reserve(chunk.len())
            .map_err(|_| Error::Limit("alpaca batch chunk allocation".into()))?;
        batch.extend(chunk.iter().cloned());
        batches.push(batch);
    }
    Ok(batches)
}

/// Deduplicates and sorts valid tickers up to `MAX_US_BATCH_TICKERS` (15,000),
/// then chunks them deterministically into batches of `SYMBOLS_PER_QUERY` (100).
pub fn plan_alpaca_batches(tickers: &[String]) -> Result<BatchPlan> {
    if tickers.len() > MAX_US_BATCH_TICKERS {
        return Err(Error::Limit(
            "input ticker count exceeds MAX_US_BATCH_TICKERS".into(),
        ));
    }
    let mut unique = BTreeSet::new();
    for raw in tickers {
        let normalized = raw.trim().to_ascii_uppercase();
        if valid_requested_symbol(&normalized) {
            unique.insert(normalized);
        }
    }
    if unique.len() > MAX_US_BATCH_TICKERS {
        return Err(Error::Limit(
            "deduplicated ticker count exceeds MAX_US_BATCH_TICKERS".into(),
        ));
    }
    let mut ordered = Vec::new();
    ordered
        .try_reserve(unique.len())
        .map_err(|_| Error::Limit("ordered ticker allocation".into()))?;
    ordered.extend(unique);
    let total_tickers = ordered.len();
    let batches = chunk_ordered_batches(&ordered)?;
    let batch_count = batches.len();
    Ok(BatchPlan {
        total_tickers,
        batch_count,
        batches,
    })
}

fn validate_payload_size(payload: &RawPayload) -> Result<()> {
    let size = u64::try_from(payload.bytes.len())
        .map_err(|_| Error::Limit("grouped-daily payload byte length".into()))?;
    if size > MAX_PAYLOAD_BYTES {
        return Err(Error::Limit(
            "grouped-daily payload exceeds MAX_PAYLOAD_BYTES".into(),
        ));
    }
    Ok(())
}

fn strip_utf8_bom(bytes: &[u8]) -> &[u8] {
    match bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        Some(stripped) => stripped,
        None => bytes,
    }
}

fn valid_requested_symbol(symbol: &str) -> bool {
    !symbol.is_empty()
        && symbol.len() <= MAX_SYMBOL_BYTES
        && symbol
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-'))
}

fn valid_flat_file_symbol(symbol: &str) -> bool {
    !symbol.is_empty()
        && symbol.len() <= MAX_SYMBOL_BYTES
        && symbol.bytes().all(|b| {
            b.is_ascii_uppercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'/')
        })
}

fn normalize_requested_ticker(raw: &str) -> Result<String> {
    let normalized = raw.trim().to_ascii_uppercase();
    if !valid_requested_symbol(&normalized) {
        return Err(Error::Invalid(format!(
            "invalid requested grouped-daily ticker: {raw}"
        )));
    }
    Ok(normalized)
}

fn canonical_symbol_key(symbol: &str) -> String {
    symbol.replace(['-', '/'], ".")
}

fn csv_cell(record: &csv::StringRecord, col: Option<usize>) -> Option<&str> {
    col.and_then(|idx| record.get(idx))
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

fn resolve_csv_columns(headers: &csv::StringRecord) -> Result<CsvColumns> {
    let (mut ticker, mut date, mut raw_close) = (None, None, None);
    let (mut split_adjusted_close, mut volume, mut currency) = (None, None, None);
    for (idx, header) in headers.iter().enumerate() {
        match header.trim().to_ascii_lowercase().as_str() {
            "ticker" | "symbol" => set_unique_col(&mut ticker, idx, "ticker")?,
            "date" => set_unique_col(&mut date, idx, "date")?,
            "close" | "raw_close" => set_unique_col(&mut raw_close, idx, "close")?,
            "split_adjusted_close" => {
                set_unique_col(&mut split_adjusted_close, idx, "split_adjusted_close")?;
            }
            "volume" => set_unique_col(&mut volume, idx, "volume")?,
            "currency" => set_unique_col(&mut currency, idx, "currency")?,
            _ => {}
        }
    }
    Ok(CsvColumns {
        ticker: ticker.ok_or_else(|| {
            Error::Source("grouped-daily CSV requires ticker/symbol column".into())
        })?,
        date: date.ok_or_else(|| Error::Source("grouped-daily CSV requires date column".into()))?,
        raw_close: raw_close
            .ok_or_else(|| Error::Source("grouped-daily CSV requires close column".into()))?,
        split_adjusted_close,
        volume,
        currency,
    })
}

fn set_unique_col(slot: &mut Option<usize>, idx: usize, name: &str) -> Result<()> {
    if slot.is_some() {
        return Err(Error::Source(format!(
            "grouped-daily CSV has duplicate {name} column"
        )));
    }
    *slot = Some(idx);
    Ok(())
}

fn parse_positive_decimal_text(text: &str, label: &str) -> Result<Decimal> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_DECIMAL_BYTES {
        return Err(Error::Source(format!(
            "grouped-daily {label} is empty or oversized"
        )));
    }
    let value = Decimal::from_str_exact(trimmed)
        .ok()
        .or_else(|| {
            trimmed
                .contains(['e', 'E'])
                .then(|| Decimal::from_scientific(trimmed).ok())
                .flatten()
        })
        .ok_or_else(|| Error::Source(format!("grouped-daily {label} is not a valid decimal")))?;
    if value <= Decimal::ZERO {
        return Err(Error::Source(format!(
            "grouped-daily {label} must be strictly positive"
        )));
    }
    Ok(value)
}

fn parse_optional_currency(text: Option<&str>) -> Result<QuoteCurrency> {
    let Some(raw) = text else {
        return Ok(QuoteCurrency::Unspecified);
    };
    let upper = raw.trim().to_ascii_uppercase();
    if upper.is_empty()
        || upper.len() > MAX_CURRENCY_BYTES
        || !upper.bytes().all(|b| b.is_ascii_alphabetic())
    {
        return Err(Error::Source(format!(
            "invalid grouped-daily currency code: {raw}"
        )));
    }
    if upper == "USD" {
        Ok(QuoteCurrency::Usd)
    } else {
        Ok(QuoteCurrency::NonUsd(upper))
    }
}

fn json_symbol(object: &serde_json::Map<String, Value>, line_num: u64) -> Result<String> {
    let ticker = object.get("ticker").and_then(Value::as_str).map(str::trim);
    let symbol = object.get("symbol").and_then(Value::as_str).map(str::trim);
    match (ticker, symbol) {
        (Some(t), Some(s)) if !t.eq_ignore_ascii_case(s) => Err(Error::Source(format!(
            "grouped-daily JSONL line {line_num} has conflicting ticker and symbol"
        ))),
        (Some(t), _) if !t.is_empty() => Ok(t.to_owned()),
        (_, Some(s)) if !s.is_empty() => Ok(s.to_owned()),
        _ => Err(Error::Source(format!(
            "grouped-daily JSONL line {line_num} missing ticker/symbol"
        ))),
    }
}

fn json_raw_close(object: &serde_json::Map<String, Value>, line_num: u64) -> Result<Decimal> {
    let close = json_optional_decimal(object.get("close"), "close", line_num)?;
    let raw_close = json_optional_decimal(object.get("raw_close"), "raw_close", line_num)?;
    match (close, raw_close) {
        (Some(c), Some(r)) if c != r => Err(Error::Source(format!(
            "grouped-daily JSONL line {line_num} has conflicting close and raw_close"
        ))),
        (Some(c), _) => Ok(c),
        (None, Some(r)) => Ok(r),
        (None, None) => Err(Error::Source(format!(
            "grouped-daily JSONL line {line_num} missing close"
        ))),
    }
}

fn json_split_adjusted_close(
    object: &serde_json::Map<String, Value>,
    line_num: u64,
) -> Result<Option<Decimal>> {
    json_optional_decimal(
        object.get("split_adjusted_close"),
        "split_adjusted_close",
        line_num,
    )
}

fn json_optional_decimal(
    value: Option<&Value>,
    label: &str,
    line_num: u64,
) -> Result<Option<Decimal>> {
    let Some(value) = value.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let text = match value {
        Value::String(s) => s.trim().to_owned(),
        Value::Number(n) => n.to_string(),
        _ => {
            return Err(Error::Source(format!(
                "grouped-daily JSONL line {line_num} {label} must be string or number"
            )));
        }
    };
    if text.is_empty() {
        Ok(None)
    } else {
        parse_positive_decimal_text(&text, label).map(Some)
    }
}

fn json_optional_volume(value: Option<&Value>, line_num: u64) -> Result<Option<u64>> {
    let Some(value) = value.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    match value {
        Value::Number(n) => n.as_u64().map(Some).ok_or_else(|| {
            Error::Source(format!(
                "grouped-daily JSONL line {line_num} volume must be non-negative integer"
            ))
        }),
        Value::String(s) if s.trim().is_empty() => Ok(None),
        Value::String(s) => s.trim().parse::<u64>().map(Some).map_err(|_| {
            Error::Source(format!(
                "grouped-daily JSONL line {line_num} volume invalid"
            ))
        }),
        _ => Err(Error::Source(format!(
            "grouped-daily JSONL line {line_num} volume must be integer or string"
        ))),
    }
}

fn json_optional_currency(value: Option<&Value>, line_num: u64) -> Result<QuoteCurrency> {
    let Some(value) = value.filter(|v| !v.is_null()) else {
        return Ok(QuoteCurrency::Unspecified);
    };
    let text = value.as_str().ok_or_else(|| {
        Error::Source(format!(
            "grouped-daily JSONL line {line_num} currency must be string"
        ))
    })?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        Ok(QuoteCurrency::Unspecified)
    } else {
        parse_optional_currency(Some(trimmed))
    }
}

fn endpoint_windows(as_of: &str) -> Result<((String, String), (String, String))> {
    let format = time::format_description::parse_borrowed::<2>("[year]-[month]-[day]")
        .map_err(|error| Error::Invalid(error.to_string()))?;
    let date =
        time::Date::parse(as_of, &format).map_err(|error| Error::Invalid(error.to_string()))?;
    let last_year = date
        .year()
        .checked_sub(1)
        .ok_or_else(|| Error::Invalid("invalid comparison year".into()))?;
    let year_ago_day = if date.month() == time::Month::February && date.day() == 29 {
        28
    } else {
        date.day()
    };
    let year_ago = time::Date::from_calendar_date(last_year, date.month(), year_ago_day)
        .map_err(|error| Error::Invalid(error.to_string()))?;
    let make_window = |end: time::Date, lookback_days: i64| -> Result<(String, String)> {
        let start = end
            .checked_sub(time::Duration::days(lookback_days))
            .ok_or_else(|| Error::Invalid("daily endpoint window underflow".into()))?;
        Ok((start.to_string(), end.to_string()))
    };
    Ok((
        make_window(date, CURRENT_ENDPOINT_LOOKBACK_DAYS)?,
        make_window(year_ago, PRIOR_ENDPOINT_LOOKBACK_DAYS)?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::AttemptState;

    fn make_payload(source: &str, body: &str) -> Result<RawPayload> {
        RawPayload::new(
            source,
            Dataset::GroupedDailyPrices,
            None,
            "2026-12-05T00:00:00Z",
            body.as_bytes().to_vec(),
        )
    }

    fn make_split(date: &str, numerator: i64, denominator: i64) -> Split {
        let prov = Provenance {
            payload_hash: "split-hash".into(),
            source: "verified:splits".into(),
            location: "event:1".into(),
            fiscal_period: Some(date.into()),
            unit: "ratio".into(),
            retrieved_at: "2026-12-05T00:00:00Z".into(),
            transformations: Vec::new(),
        };
        Split {
            date: date.into(),
            numerator: Observation::Value {
                amount: Decimal::from(numerator),
                provenance: prov.clone(),
            },
            denominator: Observation::Value {
                amount: Decimal::from(denominator),
                provenance: prov,
            },
        }
    }

    #[test]
    fn parses_csv_with_provenance_and_safe_separator_normalization() -> Result<()> {
        let csv = "\
ticker,date,close,split_adjusted_close,volume,currency
ZZZZ,2026-12-04,10.00,10.00,100,USD
AAPL,2026-12-04,195.50,195.50,45000000,USD
BRK-B,2026-12-04,475.25,,1200000,USD
BRK-A,2026-12-04,712500.00,712500.00,1500,USD
";
        let payload = make_payload("grouped_daily/2026-12-04.csv", csv)?;
        let tickers: BTreeSet<String> = ["AAPL", "BRK.B", "BRK.A"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let rows = parse_grouped_daily_csv(&payload, &tickers)?;
        assert_eq!(rows.len(), 3);

        let aapl = rows
            .first()
            .ok_or_else(|| Error::Integrity("missing AAPL".into()))?;
        assert_eq!(aapl.ticker, "AAPL");
        assert_eq!(aapl.raw_close, Decimal::new(19550, 2));
        assert_eq!(aapl.split_adjusted_close, Some(Decimal::new(19550, 2)));
        assert_eq!(aapl.volume, Some(45_000_000));
        assert_eq!(aapl.currency, QuoteCurrency::Usd);
        assert!(aapl.currency.is_usd());
        assert_eq!(aapl.location, "line:3");
        assert_eq!(aapl.payload_hash, payload.reference.hash);

        let brk_b = rows
            .get(1)
            .ok_or_else(|| Error::Integrity("missing BRK.B".into()))?;
        assert_eq!(brk_b.ticker, "BRK.B");
        assert_eq!(brk_b.source_symbol, "BRK-B");
        assert_eq!(brk_b.split_adjusted_close, None);
        assert_eq!(brk_b.location, "line:4");

        let brk_a = rows
            .get(2)
            .ok_or_else(|| Error::Integrity("missing BRK.A".into()))?;
        assert_eq!(brk_a.ticker, "BRK.A");
        assert_eq!(brk_a.raw_close, Decimal::new(71_250_000, 2));
        Ok(())
    }

    #[test]
    fn parses_alternate_csv_and_jsonl_without_promoting_raw_to_split_adjusted() -> Result<()> {
        let alt_csv = "symbol,date,close,adj_close,volume\nMSFT,2026-12-04,420.10,,900000\n";
        let csv_payload = make_payload("grouped_daily/2026-12-04.csv", alt_csv)?;
        let csv_rows =
            parse_grouped_daily_payload(&csv_payload, &["MSFT".into()].into_iter().collect())?;
        let msft = csv_rows
            .first()
            .ok_or_else(|| Error::Integrity("missing MSFT".into()))?;
        assert_eq!(msft.raw_close, Decimal::new(42010, 2));
        assert_eq!(msft.split_adjusted_close, None);
        assert_eq!(msft.currency, QuoteCurrency::Unspecified);
        assert!(!msft.currency.is_usd());
        assert_eq!(msft.location, "line:2");

        let jsonl = concat!(
            "{\"ticker\":\"AAPL\",\"date\":\"2026-12-04\",\"close\":\"195.50\",\"split_adjusted_close\":\"195.50\",\"volume\":45000000,\"currency\":\"USD\"}\n",
            "{\"ticker\":\"NVDA\",\"date\":\"2026-12-04\",\"close\":\"140.00\",\"currency\":\"USD\"}\n",
            "{\"ticker\":\"SHOP\",\"date\":\"2026-12-04\",\"close\":\"120.00\",\"currency\":\"CAD\"}\n",
        );
        let jsonl_payload = make_payload("grouped_daily/2026-12-04.jsonl", jsonl)?;
        let tickers: BTreeSet<String> = ["AAPL", "NVDA", "SHOP"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let rows = parse_grouped_daily_payload(&jsonl_payload, &tickers)?;
        assert_eq!(rows.len(), 3);
        let nvda = rows
            .get(1)
            .ok_or_else(|| Error::Integrity("missing NVDA".into()))?;
        assert_eq!(nvda.location, "line:2");
        assert_eq!(nvda.split_adjusted_close, None);
        assert_eq!(nvda.currency, QuoteCurrency::Usd);
        assert!(nvda.currency.is_usd());
        let shop = rows
            .get(2)
            .ok_or_else(|| Error::Integrity("missing SHOP".into()))?;
        assert_eq!(shop.currency, QuoteCurrency::NonUsd("CAD".into()));
        assert!(!shop.currency.is_usd());
        Ok(())
    }

    #[test]
    fn rejects_duplicates_non_positive_closes_bad_dates_and_row_overflow() -> Result<()> {
        let tickers: BTreeSet<String> = ["BRK.B", "AAPL", "S00000"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let dup = make_payload(
            "grouped_daily/dup.csv",
            "ticker,date,close,currency\nBRK.B,2026-12-04,475.00,USD\nBRK-B,2026-12-04,475.00,USD\n",
        )?;
        assert!(matches!(
            parse_grouped_daily_csv(&dup, &tickers),
            Err(Error::Source(_))
        ));

        let zero = make_payload(
            "grouped_daily/zero.jsonl",
            "{\"ticker\":\"AAPL\",\"date\":\"2026-12-04\",\"close\":\"0\",\"currency\":\"USD\"}\n",
        )?;
        assert!(matches!(
            parse_grouped_daily_jsonl(&zero, &tickers),
            Err(Error::Source(_))
        ));

        let bad_date = make_payload(
            "grouped_daily/date.csv",
            "ticker,date,close,currency\nAAPL,2026-02-30,195.00,USD\n",
        )?;
        assert!(matches!(
            parse_grouped_daily_csv(&bad_date, &tickers),
            Err(Error::Invalid(_))
        ));

        let mut oversized = String::from("ticker,date,close,currency\n");
        for idx in 0..MAX_GROUPED_ROWS.saturating_add(1) {
            oversized.push_str(&format!("S{idx:05},2026-12-04,10.00,USD\n"));
        }
        let over_payload = make_payload("grouped_daily/too_many.csv", &oversized)?;
        assert!(matches!(
            parse_grouped_daily_csv(&over_payload, &tickers),
            Err(Error::Limit(_))
        ));
        Ok(())
    }

    #[test]
    fn verified_splits_adjust_raw_closes_only_with_complete_coverage() -> Result<()> {
        let splits = vec![
            make_split("2020-08-31", 4, 1),
            make_split("2024-06-10", 10, 1),
        ];
        let unverified = SplitHistoryCoverage {
            from_date: Some("2016-01-01".into()),
            through_date: "2026-12-04".into(),
            complete: false,
            source: "alpaca:corporate_actions".into(),
            limitation: Some("unverified".into()),
        };
        assert!(matches!(
            apply_verified_splits(
                Decimal::from(400),
                "2020-01-31",
                "2026-12-04",
                &splits,
                &unverified
            ),
            Err(Error::Integrity(_))
        ));

        let verified = SplitHistoryCoverage {
            complete: true,
            limitation: None,
            ..unverified
        };
        assert_eq!(
            apply_verified_splits(
                Decimal::from(400),
                "2020-01-31",
                "2026-12-04",
                &splits,
                &verified
            )?,
            Decimal::from(10)
        );
        assert_eq!(
            apply_verified_splits(
                Decimal::from(120),
                "2024-06-10",
                "2026-12-04",
                &splits,
                &verified
            )?,
            Decimal::from(120)
        );
        let reverse_and_forward = vec![
            make_split("2022-01-15", 1, 3),
            make_split("2024-01-15", 3, 1),
        ];
        assert_eq!(
            apply_verified_splits(
                Decimal::from(10),
                "2021-12-31",
                "2026-12-04",
                &reverse_and_forward,
                &verified
            )?,
            Decimal::from(10)
        );

        let too_many_splits: Vec<Split> = (0..MAX_SPLITS_PER_TICKER.saturating_add(1))
            .map(|_| make_split("2024-01-15", 2, 1))
            .collect();
        assert!(matches!(
            apply_verified_splits(
                Decimal::from(10),
                "2021-12-31",
                "2026-12-04",
                &too_many_splits,
                &verified
            ),
            Err(Error::Limit(_))
        ));
        Ok(())
    }

    #[test]
    fn builds_price_history_and_latest_close_across_multiple_dates() -> Result<()> {
        let payloads = [
            make_payload(
                "grouped_daily/2024-12-31.csv",
                "ticker,date,close,split_adjusted_close,currency\nAAPL,2024-12-31,180.00,180.00,USD\n",
            )?,
            make_payload(
                "grouped_daily/2025-11-28.csv",
                "ticker,date,close,split_adjusted_close,currency\nAAPL,2025-11-28,220.00,220.00,USD\n",
            )?,
            make_payload(
                "grouped_daily/2025-12-04.csv",
                "ticker,date,close,split_adjusted_close,currency\nAAPL,2025-12-04,225.00,225.00,USD\n",
            )?,
            make_payload(
                "grouped_daily/2026-11-30.csv",
                "ticker,date,close,split_adjusted_close,currency\nAAPL,2026-11-30,240.00,240.00,USD\nRAWONLY,2026-11-30,48.00,,USD\n",
            )?,
            make_payload(
                "grouped_daily/2026-12-04.csv",
                "ticker,date,close,split_adjusted_close,currency\nAAPL,2026-12-04,250.00,250.00,USD\nRAWONLY,2026-12-04,50.00,,USD\nFOREIGN,2026-12-04,100.00,100.00,CAD\n",
            )?,
        ];
        let tickers: BTreeSet<String> = ["AAPL", "RAWONLY", "FOREIGN"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let built = build_grouped_daily_market_data(&payloads, &tickers, "2026-12-04")?;

        let aapl = built
            .get("AAPL")
            .ok_or_else(|| Error::Integrity("missing AAPL".into()))?;
        assert_eq!(aapl.price_date.as_deref(), Some("2026-12-04"));
        match &aapl.price {
            Observation::Value { amount, provenance } => {
                assert_eq!(*amount, Decimal::new(25000, 2));
                assert_eq!(provenance.unit, "USD_per_share");
                assert_eq!(provenance.location, "line:2");
                assert_eq!(
                    provenance.payload_hash,
                    payloads
                        .get(4)
                        .ok_or_else(|| Error::Integrity("missing p4".into()))?
                        .reference
                        .hash
                );
            }
            _ => return Err(Error::Integrity("expected AAPL Observation::Value".into())),
        }

        let history = aapl
            .price_history
            .as_ref()
            .ok_or_else(|| Error::Integrity("missing AAPL history".into()))?;
        assert_eq!(history.source, "grouped_daily:flat_file");
        assert!(history.complete);
        assert_eq!(history.payload_hashes.len(), 5);
        assert_eq!(history.raw_monthly.len(), 4);
        assert_eq!(history.split_adjusted_monthly, history.raw_monthly);
        assert_eq!(history.daily_endpoints.len(), 4);

        let raw_hist = built
            .get("RAWONLY")
            .and_then(|d| d.price_history.as_ref())
            .ok_or_else(|| Error::Integrity("missing RAWONLY history".into()))?;
        assert!(!raw_hist.complete);
        assert_eq!(raw_hist.raw_monthly.len(), 1);
        assert!(raw_hist.split_adjusted_monthly.is_empty());
        assert!(raw_hist.daily_endpoints.is_empty());

        let foreign = built
            .get("FOREIGN")
            .ok_or_else(|| Error::Integrity("missing FOREIGN".into()))?;
        assert_eq!(foreign.price_date, None);
        assert!(matches!(foreign.price, Observation::Missing { .. }));
        assert!(foreign.price_history.is_none());

        let sample = make_payload("grouped_daily/2026-12-04.csv", "ticker,date,close\n")?;
        let excess_payloads = vec![sample; MAX_GROUPED_DATES.saturating_add(1)];
        assert!(matches!(
            build_grouped_daily_market_data(&excess_payloads, &tickers, "2026-12-04"),
            Err(Error::Limit(_))
        ));
        Ok(())
    }

    #[test]
    fn loads_grouped_daily_directory_via_collector_and_records_missing_gaps() -> Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::write(
            dir.path().join("2026-12-03.csv"),
            "ticker,date,close,split_adjusted_close,currency\nAAPL,2026-12-03,194.00,194.00,USD\n",
        )?;
        std::fs::write(
            dir.path().join("2026-12-04.jsonl"),
            "{\"ticker\":\"AAPL\",\"date\":\"2026-12-04\",\"close\":\"195.50\",\"split_adjusted_close\":\"195.50\",\"currency\":\"USD\"}\n",
        )?;

        let mut bad_ts_collector = Collector::new(1, None);
        assert!(matches!(
            load_grouped_daily_directory(
                dir.path(),
                &["2026-12-03".into()],
                "not-a-timestamp",
                &mut bad_ts_collector,
            ),
            Err(Error::Invalid(_))
        ));

        let mut collector = Collector::new(1, None);
        let dates = vec![
            "2026-12-04".into(),
            "2026-12-03".into(),
            "2026-12-02".into(),
        ];
        let retrieved_at = "2026-12-05T00:00:00Z";
        let payloads =
            load_grouped_daily_directory(dir.path(), &dates, retrieved_at, &mut collector)?;
        assert_eq!(payloads.len(), 2);
        assert!(
            payloads
                .iter()
                .all(|p| p.reference.retrieved_at == retrieved_at)
        );
        assert!(
            collector
                .references
                .iter()
                .all(|r| r.dataset == Dataset::GroupedDailyPrices)
        );
        assert_eq!(collector.attempts.len(), 3);
        assert_eq!(
            collector
                .attempts
                .first()
                .ok_or_else(|| Error::Integrity("missing attempt 0".into()))?
                .state,
            AttemptState::Failed
        );
        assert_eq!(collector.gaps.len(), 1);

        std::fs::write(
            dir.path().join("2026-12-04.csv"),
            "ticker,date,close,currency\nAAPL,2026-12-04,195.50,USD\n",
        )?;
        let mut clean_collector = Collector::new(1, None);
        assert!(matches!(
            load_grouped_daily_directory(
                dir.path(),
                &["2026-12-04".into()],
                retrieved_at,
                &mut clean_collector,
            ),
            Err(Error::Integrity(_))
        ));
        Ok(())
    }

    #[test]
    fn plans_six_thousand_us_equities_into_sixty_deterministic_batches() -> Result<()> {
        let mut tickers: Vec<String> = (0..6_000_usize)
            .rev()
            .map(|idx| format!("T{idx:04}"))
            .collect();
        tickers.push("T0000".into());
        tickers.push("t0001".into());
        tickers.push(String::new());
        tickers.push("BAD$SYM".into());
        let plan = plan_alpaca_batches(&tickers)?;
        assert_eq!(plan.total_tickers, 6_000);
        assert_eq!(plan.batch_count, 60);
        assert_eq!(plan.batches.len(), 60);
        for batch in &plan.batches {
            assert_eq!(batch.len(), SYMBOLS_PER_QUERY);
        }
        assert_eq!(
            plan.batches
                .first()
                .and_then(|b| b.first())
                .map(String::as_str),
            Some("T0000")
        );
        assert_eq!(
            plan.batches
                .last()
                .and_then(|b| b.last())
                .map(String::as_str),
            Some("T5999")
        );

        let too_many: Vec<String> = (0..MAX_US_BATCH_TICKERS.saturating_add(1))
            .map(|idx| format!("X{idx:05}"))
            .collect();
        assert!(matches!(
            plan_alpaca_batches(&too_many),
            Err(Error::Limit(_))
        ));
        Ok(())
    }
}
