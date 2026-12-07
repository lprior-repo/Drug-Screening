//! Monthly Alpaca bars for the Filter 4 trend and EV/EBIT-history checks.
//!
//! Two series are requested per symbol from 2016 (the first year Alpaca's free
//! Basic plan documents): raw closes, which match the share counts reported in
//! each year's own annual filing, and split-adjusted closes, which make the
//! 12-month price change comparable across splits. Every response page is
//! archived by the collector before parsing; an incomplete page sequence is
//! kept and marked `complete: false` rather than discarded.

use std::collections::{BTreeMap, BTreeSet};

use rust_decimal::Decimal;
use serde_json::Value;

use crate::{
    error::{Error, Result},
    model::{Dataset, MonthlyClose, PriceHistory, validate_date},
};

use super::{
    collect::Collector,
    parse::add_gap,
    transport::{Provider, Request, Service},
};

const HISTORY_START: &str = "2016-01-01";
const SYMBOLS_PER_QUERY: usize = 100;
const PAGE_LIMIT: usize = 10_000;
const MAX_PAGES: usize = 12;
const MAX_TOKEN_BYTES: usize = 512;
const MAX_MONTHS_PER_SYMBOL: usize = 400;
const MAX_TICKERS: usize = 1_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Adjustment {
    Raw,
    Split,
}

impl Adjustment {
    fn param(self) -> &'static str {
        match self {
            Self::Raw => "raw",
            Self::Split => "split",
        }
    }
}

#[derive(Default)]
struct SeriesWork {
    months: BTreeMap<String, Decimal>,
    hashes: BTreeSet<String>,
    failed: bool,
}

/// Fetch monthly raw and split-adjusted closes for each ticker. Tickers with
/// no returned bars get no history and a named gap.
pub(super) fn acquire_monthly_history(
    provider: &mut Provider,
    collector: &mut Collector,
    tickers: &[String],
    as_of: &str,
) -> Result<BTreeMap<String, PriceHistory>> {
    validate_date(as_of)?;
    if tickers.len() > MAX_TICKERS {
        return Err(Error::Limit("monthly price history ticker count".into()));
    }
    let tickers: Vec<String> = tickers
        .iter()
        .filter(|ticker| valid_symbol(ticker))
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut raw = BTreeMap::<String, SeriesWork>::new();
    let mut adjusted = BTreeMap::<String, SeriesWork>::new();
    let mut provider_available = true;
    for chunk in tickers.chunks(SYMBOLS_PER_QUERY) {
        for (adjustment, target) in [
            (Adjustment::Raw, &mut raw),
            (Adjustment::Split, &mut adjusted),
        ] {
            for ticker in chunk {
                target.entry(ticker.clone()).or_default();
            }
            let outcome = if provider_available {
                fetch_pages(provider, collector, chunk, as_of, adjustment, target)?
            } else {
                PageOutcome::Refused
            };
            if outcome == PageOutcome::Refused {
                // Missing keys, throttling or a failed request: the collector
                // has recorded why once; repeating it would only duplicate it.
                provider_available = false;
            }
            if outcome != PageOutcome::Complete {
                for ticker in chunk {
                    if let Some(work) = target.get_mut(ticker) {
                        work.failed = true;
                    }
                }
            }
        }
    }
    let mut result = BTreeMap::new();
    for ticker in tickers {
        let raw_work = raw.remove(&ticker).unwrap_or_default();
        let adjusted_work = adjusted.remove(&ticker).unwrap_or_default();
        if raw_work.months.is_empty() && adjusted_work.months.is_empty() {
            add_gap(
                &mut collector.gaps,
                Some(&ticker),
                Dataset::Prices,
                "monthly_price_history_unavailable",
                "no Alpaca monthly bars were returned; the 12-month trend and EV/EBIT history are unavailable",
            )?;
            continue;
        }
        let complete = !raw_work.failed && !adjusted_work.failed;
        if !complete {
            add_gap(
                &mut collector.gaps,
                Some(&ticker),
                Dataset::Prices,
                "monthly_price_history_incomplete",
                "one or more Alpaca monthly bar pages did not arrive or parse; partial history is retained and marked incomplete",
            )?;
        }
        let mut hashes: Vec<String> = raw_work
            .hashes
            .union(&adjusted_work.hashes)
            .cloned()
            .collect();
        hashes.sort();
        result.insert(
            ticker,
            PriceHistory {
                source: if provider.synthetic() {
                    "synthetic:alpaca:historical_sip:1Month".into()
                } else {
                    "alpaca:historical_sip:1Month".into()
                },
                payload_hashes: hashes,
                complete,
                raw_monthly: into_closes(raw_work.months),
                split_adjusted_monthly: into_closes(adjusted_work.months),
            },
        );
    }
    Ok(result)
}

fn into_closes(months: BTreeMap<String, Decimal>) -> Vec<MonthlyClose> {
    months
        .into_iter()
        .map(|(month, close)| MonthlyClose { month, close })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PageOutcome {
    Complete,
    Partial,
    /// The provider did not deliver a response (no keys, throttled, failed).
    Refused,
}

fn fetch_pages(
    provider: &mut Provider,
    collector: &mut Collector,
    symbols: &[String],
    as_of: &str,
    adjustment: Adjustment,
    target: &mut BTreeMap<String, SeriesWork>,
) -> Result<PageOutcome> {
    let mut token: Option<String> = None;
    let mut seen = BTreeSet::new();
    for _ in 0..MAX_PAGES {
        let mut query = vec![
            ("symbols", symbols.join(",")),
            ("timeframe", "1Month".to_owned()),
            ("start", HISTORY_START.to_owned()),
            ("end", as_of.to_owned()),
            ("adjustment", adjustment.param().to_owned()),
            ("feed", "sip".to_owned()),
            ("currency", "USD".to_owned()),
            ("limit", PAGE_LIMIT.to_string()),
        ];
        if let Some(value) = &token {
            query.push(("page_token", value.clone()));
        }
        // A distinct subject per series and batch keeps each attempt record
        // unique and separate from the daily-close request.
        let first = symbols.first().map_or("none", String::as_str);
        let request = Request {
            dataset: Dataset::Prices,
            subject: Some(format!("monthly_history:{}:{first}", adjustment.param())),
            service: Service::Alpaca,
            endpoint: "v2/stocks/bars".into(),
            query,
        };
        let Some(index) = collector.fetch(provider, &request)? else {
            return Ok(PageOutcome::Refused);
        };
        let payload = collector.payload(index)?.clone();
        let body: Value = match serde_json::from_slice(&payload.bytes) {
            Ok(body) => body,
            Err(_) => {
                collector.parse_gap(&request, &Error::Source("invalid Alpaca JSON".into()))?;
                return Ok(PageOutcome::Partial);
            }
        };
        if let Err(error) = parse_page(&body, symbols, as_of, &payload.reference.hash, target) {
            collector.parse_gap(&request, &error)?;
            return Ok(PageOutcome::Partial);
        }
        match body.get("next_page_token") {
            None | Some(Value::Null) => return Ok(PageOutcome::Complete),
            Some(Value::String(next))
                if !next.is_empty()
                    && next.len() <= MAX_TOKEN_BYTES
                    && seen.insert(next.clone()) =>
            {
                token = Some(next.clone());
            }
            Some(Value::String(next)) if next.is_empty() => return Ok(PageOutcome::Complete),
            Some(_) => return Ok(PageOutcome::Partial),
        }
    }
    Ok(PageOutcome::Partial)
}

fn parse_page(
    body: &Value,
    symbols: &[String],
    as_of: &str,
    hash: &str,
    target: &mut BTreeMap<String, SeriesWork>,
) -> Result<()> {
    if body.get("message").is_some() || body.get("error").is_some() {
        return Err(Error::Source("Alpaca error object in monthly bars".into()));
    }
    let bars = match body.get("bars") {
        Some(Value::Object(bars)) => bars,
        Some(Value::Null) | None => return Ok(()),
        Some(_) => return Err(Error::Source("Alpaca bars field is not an object".into())),
    };
    for (symbol, rows) in bars {
        if !symbols.iter().any(|requested| requested == symbol) {
            return Err(Error::Source(
                "Alpaca returned an unrequested symbol".into(),
            ));
        }
        let rows = rows
            .as_array()
            .ok_or_else(|| Error::Source("Alpaca bars for symbol are not an array".into()))?;
        let work = target
            .get_mut(symbol)
            .ok_or_else(|| Error::Integrity("monthly history work missing".into()))?;
        for row in rows {
            let timestamp = row
                .get("t")
                .and_then(Value::as_str)
                .ok_or_else(|| Error::Source("Alpaca bar timestamp missing".into()))?;
            let date = timestamp
                .split_once('T')
                .map(|(date, _)| date)
                .ok_or_else(|| Error::Source("Alpaca bar timestamp is not RFC3339".into()))?;
            validate_date(date)?;
            if date > as_of {
                continue;
            }
            let month = date
                .get(..7)
                .ok_or_else(|| Error::Source("Alpaca bar date too short".into()))?
                .to_owned();
            let close = row
                .get("c")
                .and_then(|value| Decimal::from_str_exact(&value.to_string()).ok())
                .ok_or_else(|| Error::Source("Alpaca close is absent or not decimal".into()))?;
            if close <= Decimal::ZERO {
                continue;
            }
            if let Some(prior) = work.months.insert(month, close)
                && prior != close
            {
                return Err(Error::Source(
                    "conflicting Alpaca monthly closes for one symbol and month".into(),
                ));
            }
            if work.months.len() > MAX_MONTHS_PER_SYMBOL {
                return Err(Error::Limit("monthly closes per symbol".into()));
            }
        }
        work.hashes.insert(hash.to_owned());
    }
    Ok(())
}

fn valid_symbol(symbol: &str) -> bool {
    !symbol.is_empty()
        && symbol.len() <= 20
        && symbol.bytes().all(|byte| {
            byte.is_ascii_uppercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'-')
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn page_parses_months_and_ignores_future_bars() -> Result<()> {
        let mut target = BTreeMap::new();
        target.insert("ABC".to_owned(), SeriesWork::default());
        let body = json!({"bars": {"ABC": [
            {"t": "2025-11-01T04:00:00Z", "c": 10.5},
            {"t": "2025-12-01T05:00:00Z", "c": 11},
            {"t": "2026-01-01T05:00:00Z", "c": 12}
        ]}, "next_page_token": null});
        parse_page(&body, &["ABC".into()], "2025-12-31", "hash", &mut target)?;
        let work = target
            .get("ABC")
            .ok_or_else(|| Error::Integrity("missing".into()))?;
        assert_eq!(work.months.len(), 2);
        assert_eq!(work.months.get("2025-12"), Some(&Decimal::from(11)));
        Ok(())
    }

    #[test]
    fn unrequested_symbol_is_rejected() {
        let mut target = BTreeMap::new();
        target.insert("ABC".to_owned(), SeriesWork::default());
        let body = json!({"bars": {"XYZ": [{"t": "2025-11-01T04:00:00Z", "c": 1}]}});
        assert!(parse_page(&body, &["ABC".into()], "2025-12-31", "h", &mut target).is_err());
    }
}
