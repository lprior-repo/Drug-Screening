//! Bounded parsing for Alpaca's free Basic historical SIP data.
//!
//! The caller must request `feed=sip`, `timeframe=1Day`, `adjustment=raw`,
//! `currency=USD`, and a bounded date interval. Basic historical data is
//! documented since 2016 with a 15-minute recency limit. Alpaca's corporate
//! actions endpoint does not publish a history-completeness guarantee and
//! warns that actions can be delayed. We therefore preserve returned actions
//! as known events but never infer that an empty/fully paginated response means
//! no splits; coverage remains explicitly unverified.
//!
//! Official documentation: [Basic market-data plan](https://docs.alpaca.markets/us/v1.1/docs/about-market-data-api),
//! [historical bars](https://docs.alpaca.markets/us/reference/stockbars), and
//! [corporate actions](https://docs.alpaca.markets/us/reference/corporateactions-1).
//! The Basic tier documents 200 calls per minute for historical requests.

use std::collections::{BTreeMap, BTreeSet};

use rust_decimal::Decimal;
use serde_json::Value;

use crate::{
    error::{Error, Result},
    model::{
        Dataset, Gap, Observation, Provenance, RawPayload, Split, SplitHistoryCoverage,
        validate_date,
    },
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use super::parse::add_gap;
use super::{
    collect::Collector,
    transport::{Provider, Request, Service},
};

#[cfg(test)]
const MAX_PAGES: usize = 128;
const MAX_BARS_PER_SYMBOL: usize = 5_000;
const MAX_ACTIONS_PER_SYMBOL: usize = 5_000;
const MAX_PAGE_TOKEN_BYTES: usize = 512;
const MAX_FETCH_PAGES: usize = 64;
const MAX_REQUESTED_TICKERS: usize = 15_000;
pub(super) const MAX_SYMBOLS_PER_BAR_QUERY: usize = 100;
const DOCUMENTED_BAR_HISTORY_START: &str = "2016-01-01";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Feed {
    Sip,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Adjustment {
    Raw,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct BarQuery {
    pub symbols: Vec<String>,
    pub start: String,
    pub end: String,
    pub as_of: String,
    pub currency: String,
    pub feed: Feed,
    pub adjustment: Adjustment,
    pub limit: usize,
}

impl BarQuery {
    pub fn new(
        symbols: Vec<String>,
        start: &str,
        end: &str,
        as_of: &str,
        limit: usize,
    ) -> Result<Self> {
        validate_date(start)?;
        validate_date(end)?;
        validate_date(as_of)?;
        if start > end || end > as_of || start < DOCUMENTED_BAR_HISTORY_START {
            return Err(Error::Invalid(
                "Alpaca Basic daily bars are only documented since 2016; requested window is outside that range".into(),
            ));
        }
        if symbols.is_empty()
            || symbols.len() > MAX_SYMBOLS_PER_BAR_QUERY
            || limit == 0
            || limit > 10_000
        {
            return Err(Error::Limit("Alpaca bar query symbol/page bound".into()));
        }
        let mut unique = std::collections::BTreeSet::new();
        for symbol in &symbols {
            if symbol.is_empty()
                || symbol.len() > 20
                || !symbol.bytes().all(|byte| {
                    byte.is_ascii_uppercase()
                        || byte.is_ascii_digit()
                        || matches!(byte, b'.' | b'-')
                })
                || !unique.insert(symbol)
            {
                return Err(Error::Invalid(
                    "Alpaca symbols must be unique uppercase US ticker strings".into(),
                ));
            }
        }
        let symbols = unique.into_iter().cloned().collect();
        Ok(Self {
            symbols,
            start: start.into(),
            end: end.into(),
            as_of: as_of.into(),
            currency: "USD".into(),
            feed: Feed::Sip,
            adjustment: Adjustment::Raw,
            limit,
        })
    }

    /// Query fields to pass to the shared bounded transport. The current query
    /// type cannot represent adjusted prices, non-SIP feeds or another currency.
    pub fn params(&self, page_token: Option<&str>) -> Vec<(&'static str, String)> {
        let mut params = vec![
            ("symbols", self.symbols.join(",")),
            ("timeframe", "1Day".into()),
            ("start", self.start.clone()),
            ("end", self.end.clone()),
            ("asof", self.as_of.clone()),
            ("adjustment", "raw".into()),
            ("feed", "sip".into()),
            ("currency", "USD".into()),
            ("limit", self.limit.to_string()),
        ];
        if let Some(page_token) = page_token.filter(|token| !token.is_empty()) {
            params.push(("page_token", page_token.into()));
        }
        params
    }
}

#[cfg(test)]
fn split_params(
    ticker: &str,
    start: &str,
    end: &str,
    page_token: Option<&str>,
) -> Result<Vec<(&'static str, String)>> {
    split_params_many(&[ticker.to_owned()], start, end, page_token)
}

fn split_params_many(
    symbols: &[String],
    start: &str,
    end: &str,
    page_token: Option<&str>,
) -> Result<Vec<(&'static str, String)>> {
    validate_date(start)?;
    validate_date(end)?;
    if start > end || symbols.is_empty() || symbols.len() > MAX_SYMBOLS_PER_BAR_QUERY {
        return Err(Error::Invalid("invalid Alpaca split query scope".into()));
    }
    let mut unique = BTreeSet::new();
    for symbol in symbols {
        if symbol.is_empty()
            || symbol.len() > 20
            || !symbol.bytes().all(|byte| {
                byte.is_ascii_uppercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'-')
            })
            || !unique.insert(symbol)
        {
            return Err(Error::Invalid("invalid Alpaca split query ticker".into()));
        }
    }
    let mut params = vec![
        (
            "symbols",
            unique.into_iter().cloned().collect::<Vec<_>>().join(","),
        ),
        (
            "types",
            "forward_split,reverse_split,unit_split,stock_dividend".into(),
        ),
        ("region", "us".into()),
        ("start", start.into()),
        ("end", end.into()),
        ("data_quality", "all".into()),
        ("sort", "asc".into()),
        ("limit", "1000".into()),
    ];
    if let Some(page_token) = page_token.filter(|token| !token.is_empty()) {
        params.push(("page_token", page_token.into()));
    }
    Ok(params)
}

#[derive(Clone, Debug)]
#[cfg(test)]
pub(super) struct Page<'a> {
    /// Opaque `page_token` value sent for this request. The first page has no
    /// token. Tokens are held only in memory and are never written to evidence.
    pub request_token: Option<&'a str>,
    pub payload: &'a RawPayload,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ParsedMarketData {
    pub price: Observation,
    pub price_date: Option<String>,
    pub splits: Vec<Split>,
    pub split_coverage: SplitHistoryCoverage,
}

/// Fetch current Alpaca observations for the supplied listed share classes.
/// Requests are grouped by symbol, bounded to eight linked pages per family and
/// stop on the shared transport cooldown after a 429. Every response is first
/// recorded by Collector, so raw evidence and attempt/gap attributions survive
/// even when a page cannot be parsed.
pub(super) fn acquire_free_market_data(
    provider: &mut Provider,
    collector: &mut Collector,
    tickers: &[String],
    price_start: &str,
    split_start: &str,
    as_of: &str,
) -> Result<BTreeMap<String, ParsedMarketData>> {
    validate_date(price_start)?;
    validate_date(split_start)?;
    validate_date(as_of)?;
    if price_start > as_of || split_start > as_of || tickers.len() > MAX_REQUESTED_TICKERS {
        return Err(Error::Invalid("invalid Alpaca acquisition bounds".into()));
    }
    let mut unique = BTreeSet::new();
    for ticker in tickers {
        if ticker.is_empty()
            || ticker.len() > 20
            || !ticker.bytes().all(|byte| {
                byte.is_ascii_uppercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'-')
            })
            || !unique.insert(ticker.clone())
        {
            return Err(Error::Invalid(
                "Alpaca acquisition requires unique uppercase US tickers".into(),
            ));
        }
    }
    let tickers = unique.into_iter().collect::<Vec<_>>();
    let mut prices = BTreeMap::<String, (Observation, Option<String>)>::new();
    let mut split_results = BTreeMap::<String, Vec<Split>>::new();
    let price_end = crate::calendar::last_session_before(as_of)?;

    for symbols in tickers.chunks(MAX_SYMBOLS_PER_BAR_QUERY) {
        let query = BarQuery::new(symbols.to_vec(), price_start, &price_end, as_of, 10_000)?;
        let mut candidates = symbols
            .iter()
            .map(|ticker| (ticker.clone(), CloseCandidates::default()))
            .collect::<BTreeMap<_, _>>();
        let mut parse_failed = BTreeSet::new();
        let (complete, _received_pages) = fetch_bar_pages(
            provider,
            collector,
            &query,
            as_of,
            &mut candidates,
            &mut parse_failed,
        )?;
        for ticker in symbols {
            let candidate = candidates
                .get(ticker)
                .ok_or_else(|| Error::Integrity("Alpaca close candidate missing".into()))?;
            let (price, date) = finish_close(
                ticker,
                &query,
                candidate,
                complete && !parse_failed.contains(ticker),
                &mut collector.gaps,
            )?;
            prices.insert(ticker.clone(), (price, date));
        }
    }

    for symbols in tickers.chunks(MAX_SYMBOLS_PER_BAR_QUERY) {
        let mut candidates = symbols
            .iter()
            .map(|ticker| (ticker.clone(), SplitCandidates::default()))
            .collect::<BTreeMap<_, _>>();
        let mut parse_failed = BTreeSet::new();
        let split_batch = SplitBatch {
            symbols,
            start: split_start,
            end: as_of,
        };
        let (complete, _received_pages) = fetch_split_pages(
            provider,
            collector,
            &split_batch,
            &mut candidates,
            &mut parse_failed,
        )?;
        for ticker in symbols {
            let candidate = candidates
                .get(ticker)
                .ok_or_else(|| Error::Integrity("Alpaca split candidate missing".into()))?;
            let splits = finish_splits(
                ticker,
                candidate,
                complete && !parse_failed.contains(ticker),
                &mut collector.gaps,
            )?;
            split_results.insert(ticker.clone(), splits);
        }
    }

    let mut parsed = BTreeMap::new();
    for ticker in tickers {
        let (price, price_date) = prices
            .remove(&ticker)
            .ok_or_else(|| Error::Integrity("Alpaca price result missing".into()))?;
        let splits = split_results
            .remove(&ticker)
            .ok_or_else(|| Error::Integrity("Alpaca split result missing".into()))?;
        let split_coverage = SplitHistoryCoverage {
            from_date: Some(split_start.into()),
            through_date: as_of.into(),
            complete: false,
            source: if provider.synthetic() {
                "synthetic:alpaca:corporate_actions".into()
            } else {
                "alpaca:corporate_actions".into()
            },
            limitation: Some("Alpaca corporate actions have no documented complete-history guarantee; returned split events are known events only".into()),
        };
        add_gap(
            &mut collector.gaps,
            Some(&ticker),
            Dataset::Splits,
            "split_history_coverage_unverified",
            format!(
                "Alpaca split events queried from {split_start} through {as_of}; complete history is unverified, so split-dependent value comparison is withheld"
            ),
        )?;
        parsed.insert(
            ticker,
            ParsedMarketData {
                price,
                price_date,
                splits,
                split_coverage,
            },
        );
    }
    Ok(parsed)
}

fn canonical_symbol_key(symbol: &str) -> String {
    symbol.trim().to_ascii_uppercase().replace(['-', '/'], ".")
}

fn build_symbol_lookup<T>(candidates: &BTreeMap<String, T>) -> BTreeMap<String, Vec<String>> {
    let mut by_canonical: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for ticker in candidates.keys() {
        by_canonical
            .entry(canonical_symbol_key(ticker))
            .or_default()
            .push(ticker.clone());
    }
    by_canonical
}

fn resolve_batch_symbol<T>(
    returned: &str,
    candidates: &BTreeMap<String, T>,
    by_canonical: &BTreeMap<String, Vec<String>>,
) -> Option<String> {
    let trimmed = returned.trim().to_ascii_uppercase();
    if candidates.contains_key(&trimmed) {
        return Some(trimmed);
    }
    let matches = by_canonical.get(&canonical_symbol_key(&trimmed))?;
    if matches.len() == 1 {
        matches.first().cloned()
    } else {
        None
    }
}

fn batch_label(symbols: &[String]) -> String {
    let first = symbols.first().map_or("none", String::as_str);
    let last = symbols.last().map_or("none", String::as_str);
    format!("{first}..{last}")
}
fn fetch_bar_pages(
    provider: &mut Provider,
    collector: &mut Collector,
    query: &BarQuery,
    as_of: &str,
    candidates: &mut BTreeMap<String, CloseCandidates>,
    parse_failed: &mut BTreeSet<String>,
) -> Result<(bool, usize)> {
    validate_bar_query(query, as_of)?;
    let by_canonical = build_symbol_lookup(candidates);
    let mut page_token: Option<String> = None;
    let mut seen_tokens = BTreeSet::new();
    let mut received_pages: usize = 0;
    for _ in 0..MAX_FETCH_PAGES {
        if let Some(token) = &page_token
            && (token.len() > MAX_PAGE_TOKEN_BYTES || !seen_tokens.insert(token.clone()))
        {
            return Ok((false, received_pages));
        }
        let request = Request {
            dataset: Dataset::Prices,
            subject: None,
            service: Service::Alpaca,
            endpoint: "v2/stocks/bars".into(),
            query: query.params(page_token.as_deref()),
        };
        let Some(index) =
            collector.fetch_batch(provider, &request, &batch_label(&query.symbols))?
        else {
            return Ok((false, received_pages));
        };
        received_pages = received_pages
            .checked_add(1)
            .ok_or_else(|| Error::Limit("Alpaca bar page count overflow".into()))?;
        let payload = collector.payload(index)?.clone();
        if payload.reference.dataset != Dataset::Prices
            || !source_matches(&payload.reference.source, "alpaca:historical_sip")
        {
            let error = Error::Source("Alpaca bar page has a non-price dataset".into());
            collector.parse_gap(&request, &error)?;
            return Ok((false, received_pages));
        }
        let body = match response_json(&payload) {
            Ok(body) => body,
            Err(error) => {
                collector.parse_gap(&request, &error)?;
                return Ok((false, received_pages));
            }
        };
        match body.get("bars") {
            Some(Value::Object(bars)) => {
                for (returned_symbol, rows_val) in bars {
                    let Some(ticker) =
                        resolve_batch_symbol(returned_symbol, candidates, &by_canonical)
                    else {
                        continue;
                    };
                    let Some(candidate) = candidates.get_mut(&ticker) else {
                        continue;
                    };
                    let previous_count = candidate.counted_bars;
                    if let Err(error) = parse_close_rows(
                        &ticker,
                        returned_symbol,
                        query,
                        &payload,
                        rows_val,
                        candidate,
                        &mut collector.gaps,
                    ) {
                        collector.parse_gap(&request, &error)?;
                        parse_failed.insert(ticker);
                    } else if candidate.counted_bars > previous_count {
                        collector.attribute_batch_subject(&payload, &ticker)?;
                    }
                }
            }
            Some(Value::Null) => {}
            _ => {
                let error = Error::Source("Alpaca bars response lacks bars object".into());
                collector.parse_gap(&request, &error)?;
                return Ok((false, received_pages));
            }
        }
        match next_page_token_from_body(&body) {
            Ok(None) => return Ok((true, received_pages)),
            Ok(Some(next)) if next.len() <= MAX_PAGE_TOKEN_BYTES => page_token = Some(next),
            Ok(Some(_)) | Err(_) => {
                let error =
                    Error::Source("Alpaca bar page token is invalid or exceeds its bound".into());
                collector.parse_gap(&request, &error)?;
                return Ok((false, received_pages));
            }
        }
    }
    Ok((false, received_pages))
}

struct SplitBatch<'a> {
    symbols: &'a [String],
    start: &'a str,
    end: &'a str,
}

fn fetch_split_pages(
    provider: &mut Provider,
    collector: &mut Collector,
    batch: &SplitBatch<'_>,
    candidates: &mut BTreeMap<String, SplitCandidates>,
    parse_failed: &mut BTreeSet<String>,
) -> Result<(bool, usize)> {
    let by_canonical = build_symbol_lookup(candidates);
    let mut page_token: Option<String> = None;
    let mut seen_tokens = BTreeSet::new();
    let mut received_pages: usize = 0;
    for _ in 0..MAX_FETCH_PAGES {
        if let Some(token) = &page_token
            && (token.len() > MAX_PAGE_TOKEN_BYTES || !seen_tokens.insert(token.clone()))
        {
            return Ok((false, received_pages));
        }
        let request = Request {
            dataset: Dataset::Splits,
            subject: None,
            service: Service::Alpaca,
            endpoint: "v1/corporate-actions".into(),
            query: split_params_many(batch.symbols, batch.start, batch.end, page_token.as_deref())?,
        };
        let Some(index) = collector.fetch_batch(provider, &request, &batch_label(batch.symbols))?
        else {
            return Ok((false, received_pages));
        };
        received_pages = received_pages
            .checked_add(1)
            .ok_or_else(|| Error::Limit("Alpaca corporate-action page count overflow".into()))?;
        let payload = collector.payload(index)?.clone();
        if payload.reference.dataset != Dataset::Splits
            || !source_matches(&payload.reference.source, "alpaca:corporate_actions")
        {
            let error = Error::Source("Alpaca split page has a non-split dataset".into());
            collector.parse_gap(&request, &error)?;
            return Ok((false, received_pages));
        }
        let body = match response_json(&payload) {
            Ok(body) => body,
            Err(error) => {
                collector.parse_gap(&request, &error)?;
                return Ok((false, received_pages));
            }
        };
        let Some(action_root) = body.get("corporate_actions").and_then(Value::as_object) else {
            let error = Error::Source("Alpaca response lacks corporate_actions object".into());
            collector.parse_gap(&request, &error)?;
            return Ok((false, received_pages));
        };
        let mut attributed_tickers = BTreeSet::new();
        for kind in ["forward_splits", "reverse_splits"] {
            let Some(rows) = action_root.get(kind).and_then(Value::as_array) else {
                continue;
            };
            for (index, row) in rows.iter().enumerate() {
                let Some(symbol) = row.get("symbol").and_then(Value::as_str) else {
                    add_gap(
                        &mut collector.gaps,
                        None,
                        Dataset::Splits,
                        "market_action_identity_mismatch",
                        "Alpaca split event is missing its requested security identity",
                    )?;
                    continue;
                };
                let Some(ticker) = resolve_batch_symbol(symbol, candidates, &by_canonical) else {
                    add_gap(
                        &mut collector.gaps,
                        None,
                        Dataset::Splits,
                        "market_action_identity_mismatch",
                        format!(
                            "Alpaca split event symbol {} is outside the requested security batch",
                            symbol.chars().take(16).collect::<String>()
                        ),
                    )?;
                    continue;
                };
                let Some(candidate) = candidates.get_mut(&ticker) else {
                    continue;
                };
                let previous_count = candidate.events.len();
                let item = SplitRowRef {
                    kind,
                    index,
                    row,
                    payload: &payload,
                    start: batch.start,
                    end: batch.end,
                };
                if parse_failed.contains(&ticker) {
                    continue;
                }
                if let Err(error) = parse_split_row(&ticker, &item, candidate, &mut collector.gaps)
                {
                    collector.parse_gap(&request, &error)?;
                    candidate.events.clear();
                    parse_failed.insert(ticker);
                } else if candidate.events.len() > previous_count {
                    attributed_tickers.insert(ticker);
                }
            }
        }
        for unsupported in ["unit_splits", "stock_dividends"] {
            let Some(rows) = action_root.get(unsupported).and_then(Value::as_array) else {
                continue;
            };
            let mut seen_unsupported = BTreeSet::new();
            for row in rows {
                if let Some(symbol) = row.get("symbol").and_then(Value::as_str)
                    && let Some(ticker) = resolve_batch_symbol(symbol, candidates, &by_canonical)
                    && seen_unsupported.insert(ticker.clone())
                {
                    add_gap(
                        &mut collector.gaps,
                        Some(&ticker),
                        Dataset::Splits,
                        "unsupported_share_change_action",
                        format!(
                            "Alpaca returned {unsupported}; this event is not converted to a stock split ratio"
                        ),
                    )?;
                }
            }
        }
        for ticker in attributed_tickers {
            collector.attribute_batch_subject(&payload, &ticker)?;
        }
        match next_page_token_from_body(&body) {
            Ok(None) => return Ok((true, received_pages)),
            Ok(Some(next)) if next.len() <= MAX_PAGE_TOKEN_BYTES => page_token = Some(next),
            Ok(Some(_)) | Err(_) => {
                let error = Error::Source(
                    "Alpaca corporate-action page token is invalid or exceeds its bound".into(),
                );
                collector.parse_gap(&request, &error)?;
                return Ok((false, received_pages));
            }
        }
    }
    Ok((false, received_pages))
}

fn next_page_token_from_body(body: &Value) -> Result<Option<String>> {
    match body.get("next_page_token") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(token))
            if !token.is_empty()
                && token.len() <= MAX_PAGE_TOKEN_BYTES
                && !token.chars().any(char::is_control) =>
        {
            Ok(Some(token.clone()))
        }
        Some(Value::String(token)) if token.is_empty() => Ok(None),
        Some(_) => Err(Error::Source(
            "Alpaca page token has an invalid shape".into(),
        )),
    }
}

#[cfg(test)]
fn parse_symbol_market_data(
    ticker: &str,
    bar_query: &BarQuery,
    bar_pages: &[Page<'_>],
    split_pages: &[Page<'_>],
    split_start: &str,
    as_of: &str,
    gaps: &mut Vec<Gap>,
) -> Result<ParsedMarketData> {
    validate_date(as_of)?;
    validate_date(split_start)?;
    if ticker.is_empty()
        || !bar_query.symbols.iter().any(|symbol| symbol == ticker)
        || bar_query.end.as_str() > as_of
        || split_start > as_of
    {
        return Err(Error::Invalid("invalid Alpaca security/date scope".into()));
    }
    let (price, price_date) = parse_close(ticker, bar_query, bar_pages, as_of, gaps)?;
    let splits = parse_known_splits(ticker, split_pages, split_start, as_of, gaps)?;
    let split_coverage = SplitHistoryCoverage {
        from_date: Some(split_start.into()),
        through_date: as_of.into(),
        complete: false,
        source: split_pages
            .first()
            .map(|page| page.payload.reference.source.clone())
            .unwrap_or_else(|| "alpaca:corporate_actions".into()),
        limitation: Some("Alpaca exposes split events and pagination but does not document a complete historical-coverage guarantee; no event absence is inferred".into()),
    };
    add_gap(
        gaps,
        Some(ticker),
        Dataset::Splits,
        "split_history_coverage_unverified",
        format!(
            "Alpaca known split events queried from {split_start} through {as_of}; historical completeness is undocumented, so split-dependent calculations remain unavailable"
        ),
    )?;
    Ok(ParsedMarketData {
        price,
        price_date,
        splits,
        split_coverage,
    })
}

#[cfg(test)]
fn parse_close(
    ticker: &str,
    query: &BarQuery,
    pages: &[Page<'_>],
    as_of: &str,
    gaps: &mut Vec<Gap>,
) -> Result<(Observation, Option<String>)> {
    validate_bar_query(query, as_of)?;
    let complete = pagination_complete(pages)?;
    let mut candidates = CloseCandidates::default();
    if complete {
        for page in pages {
            parse_close_page(ticker, query, page.payload, as_of, &mut candidates, gaps)?;
        }
    }
    finish_close(ticker, query, &candidates, complete, gaps)
}

#[derive(Default)]
pub(super) struct CloseCandidates {
    closes: BTreeMap<String, (Decimal, String, String, String, String)>,
    latest_invalid_close: Option<String>,
    counted_bars: usize,
}

fn validate_bar_query(query: &BarQuery, as_of: &str) -> Result<()> {
    if query.feed != Feed::Sip
        || query.adjustment != Adjustment::Raw
        || query.currency != "USD"
        || query.end.as_str() > as_of
        || query.as_of.as_str() != as_of
    {
        return Err(Error::Invalid(
            "Alpaca close must use SIP, raw adjustment, USD and a nonfuture end date".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn parse_close_page(
    ticker: &str,
    query: &BarQuery,
    payload: &RawPayload,
    as_of: &str,
    candidates: &mut CloseCandidates,
    gaps: &mut Vec<Gap>,
) -> Result<()> {
    validate_bar_query(query, as_of)?;
    if payload.reference.dataset != Dataset::Prices
        || !source_matches(&payload.reference.source, "alpaca:historical_sip")
    {
        return Err(Error::Source(
            "Alpaca bar page has a non-price dataset".into(),
        ));
    }
    let body = response_json(payload)?;
    let bars = match body.get("bars") {
        Some(Value::Object(bars)) => bars,
        Some(Value::Null) => return Ok(()),
        _ => {
            return Err(Error::Source(
                "Alpaca bars response lacks bars object".into(),
            ));
        }
    };
    let matched = bars.get(ticker).map(|rows| (ticker, rows)).or_else(|| {
        let target_key = canonical_symbol_key(ticker);
        bars.iter()
            .find(|(key, _)| canonical_symbol_key(key) == target_key)
            .map(|(key, rows)| (key.as_str(), rows))
    });
    let Some((returned_symbol, rows)) = matched else {
        return Ok(());
    };
    parse_close_rows(
        ticker,
        returned_symbol,
        query,
        payload,
        rows,
        candidates,
        gaps,
    )
}

fn parse_close_rows(
    ticker: &str,
    returned_symbol: &str,
    query: &BarQuery,
    payload: &RawPayload,
    rows: &Value,
    candidates: &mut CloseCandidates,
    gaps: &mut Vec<Gap>,
) -> Result<()> {
    let rows = rows
        .as_array()
        .ok_or_else(|| Error::Source("Alpaca bars for symbol are not an array".into()))?;
    candidates.counted_bars = candidates
        .counted_bars
        .checked_add(rows.len())
        .ok_or_else(|| Error::Limit("Alpaca bar count overflow".into()))?;
    if candidates.counted_bars > MAX_BARS_PER_SYMBOL {
        return Err(Error::Limit("Alpaca bars per symbol".into()));
    }
    let as_of = query.as_of.as_str();
    for (index, row) in rows.iter().enumerate() {
        let timestamp = row
            .get("t")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::Source("Alpaca bar timestamp missing".into()))?;
        let parsed_ts = OffsetDateTime::parse(timestamp, &Rfc3339)
            .map_err(|_| Error::Source("Alpaca bar timestamp is not RFC3339".into()))?;
        let utc_date = parsed_ts.to_offset(time::UtcOffset::UTC).date().to_string();
        let date = utc_date.as_str();
        validate_date(date)?;
        if date < query.start.as_str() || date > query.end.as_str() || date > as_of {
            continue;
        }
        let close = decimal(row.get("c"))
            .ok_or_else(|| Error::Source("Alpaca close is absent or not decimal".into()))?;
        if close <= Decimal::ZERO {
            add_gap(
                gaps,
                Some(ticker),
                Dataset::Prices,
                "invalid_market_close",
                format!("Alpaca daily close for {date} is not positive"),
            )?;
            if candidates
                .latest_invalid_close
                .as_deref()
                .is_none_or(|prior| prior < date)
            {
                candidates.latest_invalid_close = Some(date.into());
            }
            continue;
        }
        let location = format!("/bars/{returned_symbol}/{index}/c");
        if let Some((prior, _, _, _, _)) = candidates.closes.insert(
            date.into(),
            (
                close,
                location,
                payload.reference.hash.clone(),
                payload.reference.source.clone(),
                payload.reference.retrieved_at.clone(),
            ),
        ) && prior != close
        {
            return Err(Error::Source(
                "conflicting Alpaca closes for duplicate symbol/date".into(),
            ));
        }
    }
    Ok(())
}

pub(super) fn finish_close(
    ticker: &str,
    query: &BarQuery,
    candidates: &CloseCandidates,
    complete: bool,
    gaps: &mut Vec<Gap>,
) -> Result<(Observation, Option<String>)> {
    if !complete {
        add_gap(
            gaps,
            Some(ticker),
            Dataset::Prices,
            "market_data_pages_incomplete",
            "Alpaca bar pagination is incomplete; latest close cannot be established",
        )?;
        return Ok((
            Observation::Missing {
                reason: "incomplete Alpaca daily bar pagination".into(),
            },
            None,
        ));
    }
    let latest_valid = candidates.closes.iter().next_back();
    if candidates
        .latest_invalid_close
        .as_deref()
        .is_some_and(|invalid| latest_valid.is_none_or(|(valid, _)| invalid >= valid.as_str()))
    {
        return Ok((
            Observation::Missing {
                reason: "latest Alpaca close was invalid".into(),
            },
            None,
        ));
    }
    let Some((date, (amount, location, payload_hash, source, retrieved_at))) = latest_valid else {
        add_gap(
            gaps,
            Some(ticker),
            Dataset::Prices,
            "price_unavailable",
            format!(
                "Alpaca returned no {ticker} SIP daily close between {} and {}",
                query.start, query.end
            ),
        )?;
        return Ok((
            Observation::Missing {
                reason: "no supported Alpaca daily close in requested window".into(),
            },
            None,
        ));
    };
    Ok((
        Observation::Value {
            amount: *amount,
            provenance: Provenance {
                payload_hash: payload_hash.clone(),
                source: source.clone(),
                location: location.clone(),
                fiscal_period: Some(date.clone()),
                unit: "USD_per_share".into(),
                retrieved_at: retrieved_at.clone(),
                transformations: vec![
                    "Alpaca historical 1Day SIP bar".into(),
                    "adjustment=raw; no split or dividend adjustment".into(),
                    "currency=USD requested".into(),
                    format!("asof={}", query.as_of),
                ],
            },
        },
        Some(date.clone()),
    ))
}

#[cfg(test)]
fn parse_known_splits(
    ticker: &str,
    pages: &[Page<'_>],
    split_start: &str,
    as_of: &str,
    gaps: &mut Vec<Gap>,
) -> Result<Vec<Split>> {
    let complete = pagination_complete(pages)?;
    if !complete {
        add_gap(
            gaps,
            Some(ticker),
            Dataset::Splits,
            "market_data_pages_incomplete",
            "Alpaca corporate-action pagination is incomplete; returned split events are a partial known-event list",
        )?;
    }
    let allowed_symbols = [ticker.to_owned()].into_iter().collect();
    let mut candidates = SplitCandidates::default();
    for page in pages {
        parse_split_page(
            ticker,
            &allowed_symbols,
            page.payload,
            split_start,
            as_of,
            &mut candidates,
            gaps,
        )?;
    }
    finish_splits(ticker, &candidates, complete, gaps)
}

#[derive(Default)]
pub(super) struct SplitCandidates {
    events: BTreeMap<String, Split>,
    counted: usize,
}

struct SplitRowRef<'a> {
    kind: &'a str,
    index: usize,
    row: &'a Value,
    payload: &'a RawPayload,
    start: &'a str,
    end: &'a str,
}

fn parse_split_row(
    ticker: &str,
    item: &SplitRowRef<'_>,
    candidates: &mut SplitCandidates,
    gaps: &mut Vec<Gap>,
) -> Result<()> {
    let date = item
        .row
        .get("ex_date")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::Source("Alpaca split ex_date missing".into()))?;
    validate_date(date)?;
    if date < item.start || date > item.end {
        return Ok(());
    }
    candidates.counted = candidates
        .counted
        .checked_add(1)
        .ok_or_else(|| Error::Limit("Alpaca split count overflow".into()))?;
    if candidates.counted > MAX_ACTIONS_PER_SYMBOL {
        return Err(Error::Limit("Alpaca split action count".into()));
    }
    let numerator = ratio_observation(
        item.row.get("new_rate"),
        item.payload,
        ticker,
        date,
        &format!("/corporate_actions/{}/{}/new_rate", item.kind, item.index),
        gaps,
    )?;
    let denominator = ratio_observation(
        item.row.get("old_rate"),
        item.payload,
        ticker,
        date,
        &format!("/corporate_actions/{}/{}/old_rate", item.kind, item.index),
        gaps,
    )?;
    let split = Split {
        date: date.into(),
        numerator,
        denominator,
    };
    match candidates.events.get(date) {
        Some(existing)
            if same_ratio(&existing.numerator, &split.numerator)
                && same_ratio(&existing.denominator, &split.denominator) =>
        {
            Ok(())
        }
        Some(_) => Err(Error::Source(format!(
            "conflicting duplicate Alpaca split event ex-date {date} for symbol {ticker}"
        ))),
        None => {
            candidates.events.insert(date.into(), split);
            Ok(())
        }
    }
}

#[cfg(test)]
pub(super) fn parse_split_page(
    ticker: &str,
    allowed_symbols: &std::collections::BTreeSet<String>,
    payload: &RawPayload,
    split_start: &str,
    as_of: &str,
    candidates: &mut SplitCandidates,
    gaps: &mut Vec<Gap>,
) -> Result<()> {
    if payload.reference.dataset != Dataset::Splits
        || !source_matches(&payload.reference.source, "alpaca:corporate_actions")
    {
        return Err(Error::Source(
            "Alpaca split page has a non-split dataset".into(),
        ));
    }
    let body = response_json(payload)?;
    let action_root = body
        .get("corporate_actions")
        .and_then(Value::as_object)
        .ok_or_else(|| Error::Source("Alpaca response lacks corporate_actions object".into()))?;
    let ticker_key = canonical_symbol_key(ticker);
    let allowed_keys: BTreeSet<String> = allowed_symbols
        .iter()
        .map(|symbol| canonical_symbol_key(symbol))
        .collect();
    for kind in ["forward_splits", "reverse_splits"] {
        let Some(rows) = action_root.get(kind).and_then(Value::as_array) else {
            continue;
        };
        for (index, row) in rows.iter().enumerate() {
            let Some(symbol) = row.get("symbol").and_then(Value::as_str) else {
                add_gap(
                    gaps,
                    Some(ticker),
                    Dataset::Splits,
                    "market_action_identity_mismatch",
                    "Alpaca split event is missing its requested security identity",
                )?;
                continue;
            };
            let symbol_key = canonical_symbol_key(symbol);
            if !allowed_keys.contains(&symbol_key) {
                add_gap(
                    gaps,
                    Some(ticker),
                    Dataset::Splits,
                    "market_action_identity_mismatch",
                    "Alpaca split event symbol is outside the requested security batch",
                )?;
                continue;
            }
            if symbol_key != ticker_key {
                continue;
            }
            let item = SplitRowRef {
                kind,
                index,
                row,
                payload,
                start: split_start,
                end: as_of,
            };
            parse_split_row(ticker, &item, candidates, gaps)?;
        }
    }
    for unsupported in ["unit_splits", "stock_dividends"] {
        if action_root
            .get(unsupported)
            .and_then(Value::as_array)
            .is_some_and(|rows| {
                rows.iter().any(|row| {
                    row.get("symbol")
                        .and_then(Value::as_str)
                        .is_some_and(|symbol| {
                            let symbol_key = canonical_symbol_key(symbol);
                            allowed_keys.contains(&symbol_key) && symbol_key == ticker_key
                        })
                })
            })
        {
            add_gap(
                gaps,
                Some(ticker),
                Dataset::Splits,
                "unsupported_share_change_action",
                format!(
                    "Alpaca returned {unsupported}; this event is not converted to a stock split ratio"
                ),
            )?;
        }
    }
    Ok(())
}

pub(super) fn finish_splits(
    ticker: &str,
    candidates: &SplitCandidates,
    complete: bool,
    gaps: &mut Vec<Gap>,
) -> Result<Vec<Split>> {
    if !complete {
        add_gap(
            gaps,
            Some(ticker),
            Dataset::Splits,
            "market_data_pages_incomplete",
            "Alpaca corporate-action pagination is incomplete; returned split events are a partial known-event list",
        )?;
    }
    Ok(candidates.events.values().cloned().collect())
}

fn same_ratio(left: &Observation, right: &Observation) -> bool {
    match (left.amount(), right.amount()) {
        (Some(left), Some(right)) => left == right,
        (None, None) => left == right,
        _ => false,
    }
}

fn ratio_observation(
    value: Option<&Value>,
    payload: &RawPayload,
    ticker: &str,
    date: &str,
    location: &str,
    gaps: &mut Vec<Gap>,
) -> Result<Observation> {
    let Some(amount) = decimal(value) else {
        add_gap(
            gaps,
            Some(ticker),
            Dataset::Splits,
            "invalid_split_ratio",
            format!("Alpaca split {date} ratio value missing or invalid at {location}"),
        )?;
        return Ok(Observation::Missing {
            reason: "Alpaca split ratio unavailable".into(),
        });
    };
    if amount <= Decimal::ZERO {
        add_gap(
            gaps,
            Some(ticker),
            Dataset::Splits,
            "invalid_split_ratio",
            format!("Alpaca split {date} ratio must be positive at {location}"),
        )?;
        return Ok(Observation::Missing {
            reason: "Alpaca split ratio is not positive".into(),
        });
    }
    Ok(Observation::Value {
        amount,
        provenance: Provenance {
            payload_hash: payload.reference.hash.clone(),
            source: payload.reference.source.clone(),
            location: location.into(),
            fiscal_period: Some(date.into()),
            unit: "ratio".into(),
            retrieved_at: payload.reference.retrieved_at.clone(),
            transformations: vec!["Alpaca split new_rate/old_rate preserved as share ratio".into()],
        },
    })
}

fn decimal(value: Option<&Value>) -> Option<Decimal> {
    let text = match value? {
        Value::Number(number) => number.to_string(),
        Value::String(text) => text.clone(),
        _ => return None,
    };
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return None;
    }
    Decimal::from_str_exact(trimmed).ok().or_else(|| {
        trimmed
            .contains(['e', 'E'])
            .then(|| Decimal::from_scientific(trimmed).ok())
            .flatten()
    })
}

#[cfg(test)]
fn pagination_complete(pages: &[Page<'_>]) -> Result<bool> {
    if pages.is_empty()
        || pages.len() > MAX_PAGES
        || pages
            .first()
            .is_none_or(|page| page.request_token.is_some())
    {
        return Ok(false);
    }
    for (index, page) in pages.iter().enumerate() {
        if page
            .request_token
            .is_some_and(|token| token.len() > MAX_PAGE_TOKEN_BYTES)
        {
            return Ok(false);
        }
        let body = response_json(page.payload)?;
        let next = body
            .get("next_page_token")
            .and_then(Value::as_str)
            .filter(|token| !token.is_empty());
        let Some(next) = next else {
            return Ok(index == pages.len().saturating_sub(1));
        };
        if next.len() > MAX_PAGE_TOKEN_BYTES {
            return Ok(false);
        }
        let expected = pages.get(index.saturating_add(1));
        if expected.is_none_or(|following| following.request_token != Some(next)) {
            return Ok(false);
        }
        if pages
            .iter()
            .take(index.saturating_add(1))
            .any(|earlier| earlier.request_token == Some(next))
        {
            return Ok(false);
        }
    }
    Ok(false)
}

fn response_json(payload: &RawPayload) -> Result<Value> {
    if !source_matches(&payload.reference.source, "alpaca:historical_sip")
        && !source_matches(&payload.reference.source, "alpaca:corporate_actions")
    {
        return Err(Error::Source(
            "payload is not an Alpaca market-data response".into(),
        ));
    }
    let body: Value = serde_json::from_slice(&payload.bytes)
        .map_err(|_| Error::Source("invalid Alpaca JSON response".into()))?;
    if body.get("message").is_some() || body.get("error").is_some() {
        return Err(Error::Source(
            "Alpaca error object in captured payload".into(),
        ));
    }
    Ok(body)
}

fn source_matches(actual: &str, expected: &str) -> bool {
    actual == expected
        || actual
            .strip_prefix("synthetic:")
            .is_some_and(|source| source == expected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;

    fn payload(source: &str, dataset: Dataset, body: Value) -> Result<RawPayload> {
        RawPayload::new(
            source,
            dataset,
            None,
            "2026-12-05T00:00:00Z",
            serde_json::to_vec(&body)?,
        )
    }

    fn query() -> Result<BarQuery> {
        BarQuery::new(
            vec!["ABC".into()],
            "2026-11-01",
            "2026-12-04",
            "2026-12-04",
            10,
        )
    }

    fn bar_page() -> Result<RawPayload> {
        payload(
            "alpaca:historical_sip",
            Dataset::Prices,
            json!({"bars":{"ABC":[
                {"t":"2026-12-03T05:00:00Z","c":12.34},
                {"t":"2026-12-04T05:00:00Z","c":13.50}
            ]},"next_page_token":null}),
        )
    }

    fn split_page() -> Result<RawPayload> {
        payload(
            "alpaca:corporate_actions",
            Dataset::Splits,
            json!({"corporate_actions":{
                "forward_splits":[{"symbol":"ABC","ex_date":"2025-06-10","new_rate":4.0,"old_rate":1.0}],
                "reverse_splits":[],"unit_splits":[],"stock_dividends":[]
            },"next_page_token":null}),
        )
    }

    #[test]
    fn fixture_acquisition_retains_batched_raw_payloads_and_named_split_gap() -> Result<()> {
        let temp = tempdir()?;
        let bars_first = json!({
            "bars": {
                "ABC": [{"t":"2026-12-03T05:00:00Z","c":13.25}],
                "XYZ": [{"t":"2026-12-03T05:00:00Z","c":21.0}]
            },
            "next_page_token": "bars-next"
        });
        let bars_second = json!({
            "bars": {
                "ABC": [{"t":"2026-12-04T05:00:00Z","c":13.5}],
                "XYZ": [{"t":"2026-12-04T05:00:00Z","c":22.0}]
            },
            "next_page_token": null
        });
        let splits_first = json!({
            "corporate_actions": {
                "forward_splits": [
                    {"symbol":"ABC","ex_date":"2024-06-10","new_rate":2,"old_rate":1},
                    {"symbol":"XYZ","ex_date":"2024-07-10","new_rate":3,"old_rate":1}
                ],
                "reverse_splits": [], "unit_splits": [], "stock_dividends": []
            },
            "next_page_token": "splits-next"
        });
        let splits_second = json!({
            "corporate_actions": {
                "forward_splits": [],
                "reverse_splits": [
                    {"symbol":"ABC","ex_date":"2025-06-10","new_rate":1,"old_rate":4},
                    {"symbol":"XYZ","ex_date":"2025-07-10","new_rate":1,"old_rate":2}
                ],
                "unit_splits": [], "stock_dividends": []
            },
            "next_page_token": null
        });
        std::fs::write(
            temp.path().join("bars-first.json"),
            serde_json::to_vec(&bars_first)?,
        )?;
        std::fs::write(
            temp.path().join("bars-second.json"),
            serde_json::to_vec(&bars_second)?,
        )?;
        std::fs::write(
            temp.path().join("splits-first.json"),
            serde_json::to_vec(&splits_first)?,
        )?;
        std::fs::write(
            temp.path().join("splits-second.json"),
            serde_json::to_vec(&splits_second)?,
        )?;
        let manifest = json!({
            "synthetic": true,
            "description": "Synthetic Alpaca transport fixture",
            "payloads": [
                {"source":"alpaca","dataset":"prices","subject":null,"path":"bars-first.json","retrieved_at":"2026-12-05T00:00:00Z","status":200,"endpoint":"v2/stocks/bars"},
                {"source":"alpaca","dataset":"prices","subject":null,"path":"bars-second.json","retrieved_at":"2026-12-05T00:00:00Z","status":200,"endpoint":"v2/stocks/bars","page_token":"bars-next"},
                {"source":"alpaca","dataset":"splits","subject":null,"path":"splits-first.json","retrieved_at":"2026-12-05T00:00:00Z","status":200,"endpoint":"v1/corporate-actions"},
                {"source":"alpaca","dataset":"splits","subject":null,"path":"splits-second.json","retrieved_at":"2026-12-05T00:00:00Z","status":200,"endpoint":"v1/corporate-actions","page_token":"splits-next"}
            ]
        });
        std::fs::write(
            temp.path().join("manifest.json"),
            serde_json::to_vec(&manifest)?,
        )?;
        let mut provider = Provider::fixture(temp.path())?;
        let store = crate::store::Store::open(&temp.path().join("store"))?;
        let mut stage = store.begin_stage()?;
        let mut collector = Collector::new(3, Some(&mut stage));
        let parsed = acquire_free_market_data(
            &mut provider,
            &mut collector,
            &["ABC".into(), "XYZ".into()],
            "2026-11-01",
            "2014-01-01",
            "2026-12-05",
        )?;
        let result = parsed
            .get("ABC")
            .ok_or_else(|| Error::Integrity("fixture ticker result missing".into()))?;
        assert_eq!(
            result.price.amount(),
            Some(Decimal::new(135, 1)),
            "gaps: {:?}; attempts: {:?}",
            collector.gaps,
            collector.attempts
        );
        let Observation::Value { provenance, .. } = &result.price else {
            return Err(Error::Integrity(
                "fixture close should retain provenance".into(),
            ));
        };
        assert!(
            provenance
                .transformations
                .iter()
                .any(|value| value == "asof=2026-12-05")
        );
        assert_eq!(result.price_date.as_deref(), Some("2026-12-04"));
        assert_eq!(result.splits.len(), 2);
        let xyz = parsed
            .get("XYZ")
            .ok_or_else(|| Error::Integrity("fixture class result missing".into()))?;
        assert_eq!(xyz.price.amount(), Some(Decimal::from(22)));
        assert_eq!(xyz.price_date.as_deref(), Some("2026-12-04"));
        assert_eq!(xyz.splits.len(), 2);
        assert!(!result.split_coverage.complete);
        assert_eq!(
            collector
                .references
                .iter()
                .filter(|reference| reference.subject.is_none())
                .count(),
            4
        );
        for (ticker, market) in [("ABC", result), ("XYZ", xyz)] {
            let priced = std::iter::once((&market.price, Dataset::Prices));
            let split_ratios = market.splits.iter().flat_map(|split| {
                [
                    (&split.numerator, Dataset::Splits),
                    (&split.denominator, Dataset::Splits),
                ]
            });
            for (observation, dataset) in priced.chain(split_ratios) {
                let Observation::Value { provenance, .. } = observation else {
                    return Err(Error::Integrity("fixture observation missing".into()));
                };
                assert!(
                    collector.references.iter().any(|reference| {
                        reference.hash == provenance.payload_hash
                            && reference.dataset == dataset
                            && reference.subject.as_deref() == Some(ticker)
                            && reference.retrieved_at == provenance.retrieved_at
                    }),
                    "missing attribution for {ticker} at {}",
                    provenance.location
                );
            }
        }
        assert_eq!(collector.references.len(), 12);
        assert!(collector.attempts.iter().all(|attempt| {
            attempt.source.starts_with("synthetic:alpaca:")
                && attempt.state == crate::model::AttemptState::Success
        }));
        assert!(collector.gaps.iter().any(|gap| {
            gap.subject.as_deref() == Some("ABC") && gap.code == "split_history_coverage_unverified"
        }));
        assert!(collector.gaps.iter().any(|gap| {
            gap.subject.as_deref() == Some("XYZ") && gap.code == "split_history_coverage_unverified"
        }));
        Ok(())
    }

    #[test]
    fn request_parameters_pin_the_supported_data_basis() -> Result<()> {
        let query = query()?;
        for (page_token, expected_token) in [(None, None), (Some("cursor"), Some("cursor"))] {
            let params = query.params(page_token);
            for expected in [
                ("timeframe", "1Day"),
                ("adjustment", "raw"),
                ("feed", "sip"),
                ("currency", "USD"),
                ("asof", "2026-12-04"),
            ] {
                assert!(
                    params
                        .iter()
                        .any(|(key, value)| *key == expected.0 && value == expected.1)
                );
            }
            assert_eq!(
                params
                    .iter()
                    .find(|(key, _)| *key == "page_token")
                    .map(|(_, value)| value.as_str()),
                expected_token
            );
        }
        let split = split_params("ABC", "2016-01-01", "2026-12-04", None)?;
        assert!(
            split
                .iter()
                .any(|(key, value)| *key == "data_quality" && value == "all")
        );
        assert!(
            split
                .iter()
                .any(|(key, value)| *key == "region" && value == "us")
        );
        Ok(())
    }

    #[test]
    fn historical_identity_date_must_not_precede_requested_bar_end() -> Result<()> {
        assert!(
            BarQuery::new(
                vec!["ABC".into()],
                "2026-11-01",
                "2026-12-04",
                "2026-12-03",
                10,
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn raw_close_is_kept_while_unverified_split_coverage_is_gapped() -> Result<()> {
        let bars = bar_page()?;
        let splits = split_page()?;
        let mut gaps = Vec::new();
        let parsed = parse_symbol_market_data(
            "ABC",
            &query()?,
            &[Page {
                request_token: None,
                payload: &bars,
            }],
            &[Page {
                request_token: None,
                payload: &splits,
            }],
            "2016-01-01",
            "2026-12-04",
            &mut gaps,
        )?;
        assert_eq!(parsed.price.amount(), Some(Decimal::new(135, 1)));
        assert_eq!(parsed.price_date.as_deref(), Some("2026-12-04"));
        let split = parsed
            .splits
            .first()
            .ok_or_else(|| Error::Invalid("fixture split missing".into()))?;
        assert_eq!(split.numerator.amount(), Some(Decimal::from(4)));
        assert!(!parsed.split_coverage.complete);
        assert!(
            gaps.iter()
                .any(|gap| gap.code == "split_history_coverage_unverified")
        );
        match &parsed.price {
            Observation::Value { provenance, .. } => assert_eq!(provenance.unit, "USD_per_share"),
            Observation::Missing { .. } | Observation::NotApplicable { .. } => {
                return Err(Error::Invalid("fixture close was not retained".into()));
            }
        }
        Ok(())
    }

    #[test]
    fn incomplete_pages_and_missing_bars_remain_explicit_gaps() -> Result<()> {
        let bars = payload(
            "alpaca:historical_sip",
            Dataset::Prices,
            json!({"bars":{},"next_page_token":null}),
        )?;
        let split_first = payload(
            "alpaca:corporate_actions",
            Dataset::Splits,
            json!({"corporate_actions":{"forward_splits":[],"reverse_splits":[]},"next_page_token":"next"}),
        )?;
        let mut gaps = Vec::new();
        let parsed = parse_symbol_market_data(
            "ABC",
            &query()?,
            &[Page {
                request_token: None,
                payload: &bars,
            }],
            &[Page {
                request_token: None,
                payload: &split_first,
            }],
            "2016-01-01",
            "2026-12-04",
            &mut gaps,
        )?;
        assert!(parsed.price.amount().is_none());
        assert!(!parsed.split_coverage.complete);
        assert!(
            gaps.iter()
                .any(|gap| gap.code == "market_data_pages_incomplete")
        );
        assert!(gaps.iter().any(|gap| gap.code == "price_unavailable"));
        Ok(())
    }

    #[test]
    fn rejects_wrong_ticker_nonpositive_close_and_invalid_split_ratio() -> Result<()> {
        let bars = payload(
            "alpaca:historical_sip",
            Dataset::Prices,
            json!({"bars":{"OTHER":[{"t":"2026-12-04T05:00:00Z","c":5.0}],"ABC":[{"t":"2026-12-03T05:00:00Z","c":12.0},{"t":"2026-12-04T05:00:00Z","c":0.0}]},"next_page_token":null}),
        )?;
        let split = payload(
            "alpaca:corporate_actions",
            Dataset::Splits,
            json!({"corporate_actions":{"forward_splits":[{"symbol":"ABC","ex_date":"2025-06-10","new_rate":0.0,"old_rate":1.0}],"reverse_splits":[],"unit_splits":[],"stock_dividends":[]},"next_page_token":null}),
        )?;
        let mut gaps = Vec::new();
        let parsed = parse_symbol_market_data(
            "ABC",
            &query()?,
            &[Page {
                request_token: None,
                payload: &bars,
            }],
            &[Page {
                request_token: None,
                payload: &split,
            }],
            "2016-01-01",
            "2026-12-04",
            &mut gaps,
        )?;
        assert!(parsed.price.amount().is_none());
        let event = parsed
            .splits
            .first()
            .ok_or_else(|| Error::Invalid("fixture event missing".into()))?;
        assert!(event.numerator.amount().is_none());
        assert!(gaps.iter().any(|gap| gap.code == "invalid_market_close"));
        assert!(gaps.iter().any(|gap| gap.code == "invalid_split_ratio"));
        Ok(())
    }

    #[test]
    fn unsupported_query_currency_and_pre_2016_history_are_rejected() -> Result<()> {
        assert!(
            BarQuery::new(
                vec!["ABC".into()],
                "2015-12-31",
                "2016-01-02",
                "2016-01-02",
                100,
            )
            .is_err()
        );
        let mut query = query()?;
        query.currency = "CAD".into();
        let bars = bar_page()?;
        let splits = split_page()?;
        let mut gaps = Vec::new();
        assert!(
            parse_symbol_market_data(
                "ABC",
                &query,
                &[Page {
                    request_token: None,
                    payload: &bars
                }],
                &[Page {
                    request_token: None,
                    payload: &splits
                }],
                "2016-01-01",
                "2026-12-04",
                &mut gaps,
            )
            .is_err()
        );
        Ok(())
    }

    fn run_split_rows(rows: Vec<Value>) -> (Result<()>, SplitCandidates) {
        let mut candidates = SplitCandidates::default();
        let mut gaps = Vec::new();
        let allowed: BTreeSet<String> = ["ABC".to_owned()].into_iter().collect();
        let result = payload(
            "alpaca:corporate_actions",
            Dataset::Splits,
            json!({"corporate_actions":{
                "forward_splits":rows,
                "reverse_splits":[],"unit_splits":[],"stock_dividends":[]
            },"next_page_token":null}),
        )
        .and_then(|page| {
            parse_split_page(
                "ABC",
                &allowed,
                &page,
                "2014-12-01",
                "2026-12-10",
                &mut candidates,
                &mut gaps,
            )
        });
        (result, candidates)
    }

    #[test]
    fn identical_duplicate_split_rows_collapse_even_when_the_ratio_is_invalid() {
        let valid = json!({"symbol":"ABC","ex_date":"2025-06-10","new_rate":4.0,"old_rate":1.0});
        let invalid =
            json!({"symbol":"ABC","ex_date":"2025-07-10","new_rate":"bad","old_rate":1.0});
        let (result, candidates) =
            run_split_rows(vec![valid.clone(), valid, invalid.clone(), invalid]);
        assert!(result.is_ok());
        assert_eq!(candidates.events.len(), 2);
    }

    #[test]
    fn conflicting_duplicate_split_rows_fail_and_name_the_symbol() {
        let (result, _) = run_split_rows(vec![
            json!({"symbol":"ABC","ex_date":"2025-06-10","new_rate":4.0,"old_rate":1.0}),
            json!({"symbol":"ABC","ex_date":"2025-06-10","new_rate":2.0,"old_rate":1.0}),
        ]);
        assert!(matches!(result, Err(Error::Source(ref detail)) if detail.contains("ABC")));
    }

    #[test]
    fn out_of_window_split_rows_do_not_consume_the_per_symbol_cap() {
        let mut rows = Vec::new();
        for _ in 0..=MAX_ACTIONS_PER_SYMBOL {
            rows.push(json!({"symbol":"ABC","ex_date":"2001-01-02","new_rate":2.0,"old_rate":1.0}));
        }
        rows.push(json!({"symbol":"ABC","ex_date":"2025-06-10","new_rate":4.0,"old_rate":1.0}));
        let (result, candidates) = run_split_rows(rows);
        assert!(result.is_ok());
        assert_eq!(candidates.events.len(), 1);
    }
}
