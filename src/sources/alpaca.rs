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

use std::{collections::BTreeMap, str::FromStr};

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

const MAX_PAGES: usize = 128;
const MAX_BARS_PER_SYMBOL: usize = 5_000;
const MAX_ACTIONS_PER_SYMBOL: usize = 5_000;
const MAX_PAGE_TOKEN_BYTES: usize = 512;
pub(super) const MAX_SYMBOLS_PER_BAR_QUERY: usize = 100;
pub(super) const BASIC_CALLS_PER_MINUTE: u32 = 200;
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
    pub currency: String,
    pub feed: Feed,
    pub adjustment: Adjustment,
    pub limit: usize,
}

impl BarQuery {
    pub fn new(symbols: Vec<String>, start: &str, end: &str, limit: usize) -> Result<Self> {
        validate_date(start)?;
        validate_date(end)?;
        if start > end || start < DOCUMENTED_BAR_HISTORY_START {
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
            ("adjustment", "raw".into()),
            ("feed", "sip".into()),
            ("currency", "USD".into()),
            ("limit", self.limit.to_string()),
            ("sort", "asc".into()),
        ];
        if let Some(page_token) = page_token.filter(|token| !token.is_empty()) {
            params.push(("page_token", page_token.into()));
        }
        params
    }
}

pub(super) fn split_params(
    ticker: &str,
    start: &str,
    end: &str,
    page_token: Option<&str>,
) -> Result<Vec<(&'static str, String)>> {
    validate_date(start)?;
    validate_date(end)?;
    if start > end
        || ticker.is_empty()
        || ticker.len() > 20
        || !ticker.bytes().all(|byte| {
            byte.is_ascii_uppercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'-')
        })
    {
        return Err(Error::Invalid("invalid Alpaca split query scope".into()));
    }
    let mut params = vec![
        ("symbols", ticker.into()),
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

pub(super) fn parse_symbol_market_data(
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
        source: "alpaca:corporate_actions".into(),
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

fn parse_close(
    ticker: &str,
    query: &BarQuery,
    pages: &[Page<'_>],
    as_of: &str,
    gaps: &mut Vec<Gap>,
) -> Result<(Observation, Option<String>)> {
    if query.feed != Feed::Sip
        || query.adjustment != Adjustment::Raw
        || query.currency != "USD"
        || query.end.as_str() > as_of
    {
        return Err(Error::Invalid(
            "Alpaca close must use SIP, raw adjustment, USD and a nonfuture end date".into(),
        ));
    }
    if !pagination_complete(pages)? {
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
    let mut closes = BTreeMap::<String, (Decimal, String, String, String)>::new();
    let mut counted_bars: usize = 0;
    for page in pages {
        if page.payload.reference.dataset != Dataset::Prices
            || page.payload.reference.source != "alpaca:historical_sip"
        {
            return Err(Error::Source(
                "Alpaca bar page has a non-price dataset".into(),
            ));
        }
        let body = response_json(page.payload)?;
        let bars = body
            .get("bars")
            .and_then(Value::as_object)
            .ok_or_else(|| Error::Source("Alpaca bars response lacks bars object".into()))?;
        let Some(rows) = bars.get(ticker) else {
            continue;
        };
        let rows = rows
            .as_array()
            .ok_or_else(|| Error::Source("Alpaca bars for symbol are not an array".into()))?;
        counted_bars = counted_bars
            .checked_add(rows.len())
            .ok_or_else(|| Error::Limit("Alpaca bar count overflow".into()))?;
        if counted_bars > MAX_BARS_PER_SYMBOL {
            return Err(Error::Limit("Alpaca bars per symbol".into()));
        }
        for (index, row) in rows.iter().enumerate() {
            let timestamp = row
                .get("t")
                .and_then(Value::as_str)
                .ok_or_else(|| Error::Source("Alpaca bar timestamp missing".into()))?;
            OffsetDateTime::parse(timestamp, &Rfc3339)
                .map_err(|_| Error::Source("Alpaca bar timestamp is not RFC3339".into()))?;
            let date = timestamp
                .split_once('T')
                .map(|(date, _)| date)
                .ok_or_else(|| Error::Source("Alpaca bar timestamp is not RFC3339".into()))?;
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
                continue;
            }
            let location = format!("/bars/{ticker}/{index}/c");
            if let Some((prior, _, _, _)) = closes.insert(
                date.into(),
                (
                    close,
                    location,
                    page.payload.reference.hash.clone(),
                    page.payload.reference.retrieved_at.clone(),
                ),
            ) && prior != close
            {
                return Err(Error::Source(
                    "conflicting Alpaca closes for duplicate symbol/date".into(),
                ));
            }
        }
    }
    let Some((date, (amount, location, payload_hash, retrieved_at))) =
        closes.into_iter().next_back()
    else {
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
            amount,
            provenance: Provenance {
                payload_hash,
                source: "alpaca:historical_sip".into(),
                location,
                fiscal_period: Some(date.clone()),
                unit: "USD_per_share".into(),
                retrieved_at,
                transformations: vec![
                    "Alpaca historical 1Day SIP bar".into(),
                    "adjustment=raw; no split or dividend adjustment".into(),
                    "currency=USD requested".into(),
                ],
            },
        },
        Some(date),
    ))
}

fn parse_known_splits(
    ticker: &str,
    pages: &[Page<'_>],
    split_start: &str,
    as_of: &str,
    gaps: &mut Vec<Gap>,
) -> Result<Vec<Split>> {
    if !pagination_complete(pages)? {
        add_gap(
            gaps,
            Some(ticker),
            Dataset::Splits,
            "market_data_pages_incomplete",
            "Alpaca corporate-action pagination is incomplete; returned split events are a partial known-event list",
        )?;
    }
    let mut events = BTreeMap::<String, Split>::new();
    let mut counted: usize = 0;
    for page in pages {
        if page.payload.reference.dataset != Dataset::Splits
            || page.payload.reference.source != "alpaca:corporate_actions"
        {
            return Err(Error::Source(
                "Alpaca split page has a non-split dataset".into(),
            ));
        }
        let body = response_json(page.payload)?;
        let action_root = body
            .get("corporate_actions")
            .and_then(Value::as_object)
            .ok_or_else(|| {
                Error::Source("Alpaca response lacks corporate_actions object".into())
            })?;
        for kind in ["forward_splits", "reverse_splits"] {
            let Some(rows) = action_root.get(kind).and_then(Value::as_array) else {
                continue;
            };
            counted = counted
                .checked_add(rows.len())
                .ok_or_else(|| Error::Limit("Alpaca split count overflow".into()))?;
            if counted > MAX_ACTIONS_PER_SYMBOL {
                return Err(Error::Limit("Alpaca split action count".into()));
            }
            for (index, row) in rows.iter().enumerate() {
                if row.get("symbol").and_then(Value::as_str) != Some(ticker) {
                    add_gap(
                        gaps,
                        Some(ticker),
                        Dataset::Splits,
                        "market_action_identity_mismatch",
                        "Alpaca split event symbol does not match the requested security",
                    )?;
                    continue;
                }
                let date = row
                    .get("ex_date")
                    .and_then(Value::as_str)
                    .ok_or_else(|| Error::Source("Alpaca split ex_date missing".into()))?;
                validate_date(date)?;
                if date < split_start || date > as_of {
                    continue;
                }
                let numerator = ratio_observation(
                    row.get("new_rate"),
                    page.payload,
                    ticker,
                    date,
                    &format!("/corporate_actions/{kind}/{index}/new_rate"),
                    gaps,
                )?;
                let denominator = ratio_observation(
                    row.get("old_rate"),
                    page.payload,
                    ticker,
                    date,
                    &format!("/corporate_actions/{kind}/{index}/old_rate"),
                    gaps,
                )?;
                let split = Split {
                    date: date.into(),
                    numerator,
                    denominator,
                };
                if events.insert(date.into(), split).is_some() {
                    return Err(Error::Source(
                        "duplicate Alpaca split event ex-date for symbol".into(),
                    ));
                }
            }
        }
        for unsupported in ["unit_splits", "stock_dividends"] {
            if action_root
                .get(unsupported)
                .and_then(Value::as_array)
                .is_some_and(|rows| {
                    rows.iter()
                        .any(|row| row.get("symbol").and_then(Value::as_str) == Some(ticker))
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
    }
    Ok(events.into_values().collect())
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
            source: "alpaca:corporate_actions".into(),
            location: location.into(),
            fiscal_period: Some(date.into()),
            unit: "ratio".into(),
            retrieved_at: payload.reference.retrieved_at.clone(),
            transformations: vec!["Alpaca split new_rate/old_rate preserved as share ratio".into()],
        },
    })
}

fn decimal(value: Option<&Value>) -> Option<Decimal> {
    let number = value?.as_number()?;
    Decimal::from_str(&number.to_string()).ok()
}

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
    if payload.reference.source != "alpaca:historical_sip"
        && payload.reference.source != "alpaca:corporate_actions"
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
        BarQuery::new(vec!["ABC".into()], "2026-11-01", "2026-12-04", 10)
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
    fn request_parameters_pin_the_supported_data_basis() -> Result<()> {
        let query = query()?;
        let params = query.params(Some("cursor"));
        for expected in [
            ("timeframe", "1Day"),
            ("adjustment", "raw"),
            ("feed", "sip"),
            ("currency", "USD"),
            ("page_token", "cursor"),
        ] {
            assert!(
                params
                    .iter()
                    .any(|(key, value)| *key == expected.0 && value == expected.1)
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
            json!({"bars":{"OTHER":[{"t":"2026-12-04T05:00:00Z","c":5.0}],"ABC":[{"t":"2026-12-04T05:00:00Z","c":0.0}]},"next_page_token":null}),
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
        assert!(BarQuery::new(vec!["ABC".into()], "2015-12-31", "2016-01-02", 100).is_err());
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
}
