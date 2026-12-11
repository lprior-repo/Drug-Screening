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
    model::{
        DailyPriceAnchor, Dataset, Gap, MonthlyClose, PriceHistory, validate_date,
        validate_timestamp,
    },
};

use super::{
    collect::Collector,
    parallel,
    parse::add_gap,
    transport::{Provider, Request, Service},
};

const HISTORY_START: &str = "2016-01-01";
const SYMBOLS_PER_QUERY: usize = 100;
const PAGE_LIMIT: usize = 10_000;
// Alpaca may return substantially fewer rows than the requested page size.
// Cover the observed ~480-row pages for a full batch of long-lived listings.
const MAX_PAGES: usize = 64;
const MAX_TOKEN_BYTES: usize = 512;
const MAX_MONTHS_PER_SYMBOL: usize = 400;
const MAX_TICKERS: usize = 15_000;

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
    dates: BTreeMap<String, DailyPriceAnchor>,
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
    max_attempts: u32,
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
    let price_end = crate::calendar::last_session_before(as_of)?;
    let [current_window, prior_window] = endpoint_windows(&price_end)?;
    let jobs = tickers.chunks(SYMBOLS_PER_QUERY).flat_map(|chunk| {
        [
            (PriceWindow::Monthly(Adjustment::Raw), chunk),
            (PriceWindow::Monthly(Adjustment::Split), chunk),
            (PriceWindow::Daily(current_window.clone()), chunk),
            (PriceWindow::Daily(prior_window.clone()), chunk),
        ]
    });
    let batches = parallel::collect(
        provider,
        collector,
        8,
        max_attempts,
        jobs,
        |(window, chunk), provider, collector| {
            let mut target = chunk
                .iter()
                .map(|ticker| (ticker.clone(), SeriesWork::default()))
                .collect::<BTreeMap<_, _>>();
            let outcome = fetch_pages(
                provider,
                collector,
                chunk,
                as_of,
                &price_end,
                &window,
                &mut target,
            )?;
            target.values_mut().for_each(|work| {
                if outcome != PageOutcome::Complete {
                    work.failed = true;
                }
                if work.failed {
                    work.dates.clear();
                }
            });
            Ok((window, target))
        },
    )?;
    let mut daily = BTreeMap::<String, BTreeMap<String, DailyPriceAnchor>>::new();
    let mut daily_failed = BTreeMap::<String, bool>::new();
    for (window, batch) in batches {
        match window {
            PriceWindow::Monthly(Adjustment::Raw) => raw.extend(batch),
            PriceWindow::Monthly(Adjustment::Split) => adjusted.extend(batch),
            PriceWindow::Daily(_) => {
                for (ticker, work) in batch {
                    *daily_failed.entry(ticker.clone()).or_default() |= work.failed;
                    daily.entry(ticker).or_default().extend(work.dates);
                }
            }
        }
    }
    let mut result = BTreeMap::new();
    for ticker in tickers {
        let raw_work = raw.remove(&ticker).unwrap_or_default();
        let adjusted_work = adjusted.remove(&ticker).unwrap_or_default();
        let daily_has_failure = daily_failed.remove(&ticker).unwrap_or(false);
        let daily_endpoints: Vec<_> = daily
            .remove(&ticker)
            .into_iter()
            .flat_map(BTreeMap::into_values)
            .collect();
        if raw_work.months.is_empty()
            && adjusted_work.months.is_empty()
            && daily_endpoints.is_empty()
        {
            add_gap(
                &mut collector.gaps,
                Some(&ticker),
                Dataset::Prices,
                "monthly_price_history_unavailable",
                "no Alpaca monthly bars were returned; the 12-month trend and EV/EBIT history are unavailable",
            )?;
            continue;
        }
        let complete = !raw_work.failed && !adjusted_work.failed && !daily_has_failure;
        if !complete {
            add_gap(
                &mut collector.gaps,
                Some(&ticker),
                Dataset::Prices,
                "monthly_price_history_incomplete",
                "one or more Alpaca monthly or daily endpoint bar pages did not arrive or parse; partial history is retained and marked incomplete",
            )?;
        }
        let mut hashes: Vec<String> = raw_work
            .hashes
            .union(&adjusted_work.hashes)
            .cloned()
            .collect();
        hashes.extend(
            daily_endpoints
                .iter()
                .map(|anchor| anchor.payload_hash.clone()),
        );
        hashes.sort();
        hashes.dedup();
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
                daily_endpoints,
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

#[derive(Clone, Debug)]
struct DailyWindow {
    start: String,
    end: String,
}

#[derive(Clone, Debug)]
enum PriceWindow {
    Monthly(Adjustment),
    Daily(DailyWindow),
}

fn endpoint_windows(as_of: &str) -> Result<[DailyWindow; 2]> {
    let format = time::format_description::parse_borrowed::<2>("[year]-[month]-[day]")
        .map_err(|error| Error::Invalid(error.to_string()))?;
    let date =
        time::Date::parse(as_of, &format).map_err(|error| Error::Invalid(error.to_string()))?;
    let last_year = date
        .year()
        .checked_sub(1)
        .ok_or_else(|| Error::Invalid("invalid comparison year".into()))?;
    let year_ago = time::Date::from_calendar_date(last_year, date.month(), date.day())
        .or_else(|_| time::Date::from_calendar_date(last_year, date.month(), 28))
        .map_err(|error| Error::Invalid(error.to_string()))?;
    let window = |end: time::Date, lookback_days: i64| {
        let start = end
            .checked_sub(time::Duration::days(lookback_days))
            .ok_or_else(|| Error::Invalid("daily endpoint window underflow".into()))?;
        Ok::<_, Error>(DailyWindow {
            start: start.to_string(),
            end: end.to_string(),
        })
    };
    Ok([window(date, 14)?, window(year_ago, 21)?])
}

fn fetch_pages(
    provider: &mut Provider,
    collector: &mut Collector,
    symbols: &[String],
    as_of: &str,
    price_end: &str,
    window: &PriceWindow,
    target: &mut BTreeMap<String, SeriesWork>,
) -> Result<PageOutcome> {
    let (timeframe, start, end, adjustment) = match window {
        PriceWindow::Monthly(adjustment) => {
            if as_of < HISTORY_START {
                return Err(Error::Invalid(
                    "as-of date precedes Alpaca history start".into(),
                ));
            }
            ("1Month", HISTORY_START, price_end, *adjustment)
        }
        PriceWindow::Daily(daily) => (
            "1Day",
            daily.start.as_str(),
            daily.end.as_str(),
            Adjustment::Split,
        ),
    };
    let mut token: Option<String> = None;
    let mut seen = BTreeSet::new();
    for _ in 0..MAX_PAGES {
        let mut query = vec![
            ("symbols", symbols.join(",")),
            ("timeframe", timeframe.to_owned()),
            ("start", start.to_owned()),
            ("end", end.to_owned()),
            ("asof", as_of.to_owned()),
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
            subject: Some(match window {
                PriceWindow::Monthly(_) => {
                    format!("monthly_history:{}:{first}", adjustment.param())
                }
                PriceWindow::Daily(daily) => format!("daily_endpoint:split:{}:{first}", daily.end),
            }),
            service: Service::Alpaca,
            endpoint: "v2/stocks/bars".into(),
            query,
        };
        let Some(index) = collector.fetch(provider, &request)? else {
            return Ok(PageOutcome::Refused);
        };
        let (body_result, payload_hash) = {
            let payload = collector.payload(index)?;
            (
                serde_json::from_slice::<Value>(&payload.bytes),
                payload.reference.hash.clone(),
            )
        };
        let body: Value = match body_result {
            Ok(body) => body,
            Err(_) => {
                collector.parse_gap(&request, &Error::Source("invalid Alpaca JSON".into()))?;
                return Ok(PageOutcome::Partial);
            }
        };
        if let Err(error) = parse_page_with_gaps(
            &body,
            symbols,
            as_of,
            &payload_hash,
            window,
            target,
            &mut collector.gaps,
        ) {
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
            Some(_) => {
                collector.parse_gap(
                    &request,
                    &Error::Source("Alpaca bar pagination token invalid or repeated".into()),
                )?;
                return Ok(PageOutcome::Partial);
            }
        }
    }
    let first = symbols.first().map_or("none", String::as_str);
    collector.parse_gap(
        &Request {
            dataset: Dataset::Prices,
            subject: Some(match window {
                PriceWindow::Monthly(_) => {
                    format!("monthly_history:{}:{first}", adjustment.param())
                }
                PriceWindow::Daily(daily) => format!("daily_endpoint:split:{}:{first}", daily.end),
            }),
            service: Service::Alpaca,
            endpoint: "v2/stocks/bars".into(),
            query: vec![
                ("symbols", symbols.join(",")),
                ("timeframe", timeframe.to_owned()),
                ("start", start.to_owned()),
                ("end", end.to_owned()),
            ],
        },
        &Error::Limit("Alpaca bar pagination exceeded page bound".into()),
    )?;
    Ok(PageOutcome::Partial)
}

#[cfg(test)]
fn parse_page(
    body: &Value,
    symbols: &[String],
    as_of: &str,
    hash: &str,
    window: &PriceWindow,
    target: &mut BTreeMap<String, SeriesWork>,
) -> Result<()> {
    let mut gaps = Vec::new();
    parse_page_with_gaps(body, symbols, as_of, hash, window, target, &mut gaps)
}

fn canonical_symbol_key(symbol: &str) -> String {
    symbol.trim().to_ascii_uppercase().replace(['-', '/'], ".")
}

fn parse_bar_decimal(value: Option<&Value>) -> Option<Decimal> {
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

fn resolve_requested_symbol(
    returned: &str,
    symbols: &[String],
    by_canonical: &BTreeMap<String, Vec<String>>,
) -> Option<String> {
    let trimmed = returned.trim().to_ascii_uppercase();
    if symbols.iter().any(|requested| requested == &trimmed) {
        return Some(trimmed);
    }
    let matches = by_canonical.get(&canonical_symbol_key(&trimmed))?;
    if matches.len() == 1 {
        matches.first().cloned()
    } else {
        None
    }
}

fn parse_symbol_bars(
    rows: &Value,
    as_of_month: &str,
    hash: &str,
    window: &PriceWindow,
    work: &mut SeriesWork,
) -> Result<()> {
    let rows = rows
        .as_array()
        .ok_or_else(|| Error::Source("Alpaca bars for symbol are not an array".into()))?;
    for row in rows {
        let timestamp = row
            .get("t")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::Source("Alpaca bar timestamp missing".into()))?;
        validate_timestamp(timestamp)?;
        let parsed_ts =
            time::OffsetDateTime::parse(timestamp, &time::format_description::well_known::Rfc3339)
                .map_err(|_| Error::Source("Alpaca bar timestamp is not RFC3339".into()))?;
        let utc_date = parsed_ts.to_offset(time::UtcOffset::UTC).date().to_string();
        let date = utc_date.as_str();
        validate_date(date)?;
        let month = date
            .get(..7)
            .ok_or_else(|| Error::Source("Alpaca bar date too short".into()))?
            .to_owned();
        let eligible = match window {
            // The monthly timestamp identifies the start of the period,
            // not the final included trade date.
            PriceWindow::Monthly(_) => month.as_str() < as_of_month,
            PriceWindow::Daily(daily) => date >= daily.start.as_str() && date <= daily.end.as_str(),
        };
        if !eligible {
            continue;
        }
        let close = parse_bar_decimal(row.get("c"))
            .ok_or_else(|| Error::Source("Alpaca close is absent or not decimal".into()))?;
        if close <= Decimal::ZERO {
            return Err(Error::Source(format!(
                "Alpaca bar close on {date} is not positive"
            )));
        }
        if let PriceWindow::Daily(_) = window {
            let anchor = DailyPriceAnchor {
                date: date.into(),
                split_adjusted_close: close,
                payload_hash: hash.into(),
            };
            if work
                .dates
                .insert(date.into(), anchor)
                .is_some_and(|prior| prior.split_adjusted_close != close)
            {
                return Err(Error::Source(
                    "conflicting Alpaca daily closes for one symbol and date".into(),
                ));
            }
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
    Ok(())
}

fn parse_page_with_gaps(
    body: &Value,
    symbols: &[String],
    as_of: &str,
    hash: &str,
    window: &PriceWindow,
    target: &mut BTreeMap<String, SeriesWork>,
    gaps: &mut Vec<Gap>,
) -> Result<()> {
    if body.get("message").is_some() || body.get("error").is_some() {
        return Err(Error::Source("Alpaca error object in monthly bars".into()));
    }
    let bars = match body.get("bars") {
        Some(Value::Object(bars)) => bars,
        Some(Value::Null) | None => return Ok(()),
        Some(_) => return Err(Error::Source("Alpaca bars field is not an object".into())),
    };
    let as_of_month = as_of
        .get(..7)
        .ok_or_else(|| Error::Invalid("as-of date has no month".into()))?;
    let mut by_canonical: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for requested in symbols {
        by_canonical
            .entry(canonical_symbol_key(requested))
            .or_default()
            .push(requested.clone());
    }
    for (symbol, rows) in bars {
        let Some(requested_symbol) = resolve_requested_symbol(symbol, symbols, &by_canonical)
        else {
            return Err(Error::Source(
                "Alpaca returned an unrequested symbol".into(),
            ));
        };
        let work = target
            .get_mut(&requested_symbol)
            .ok_or_else(|| Error::Integrity("monthly history work missing".into()))?;
        if let Err(error) = parse_symbol_bars(rows, as_of_month, hash, window, work) {
            work.failed = true;
            work.dates.clear();
            add_gap(
                gaps,
                Some(&requested_symbol),
                Dataset::Prices,
                "invalid_price_history_bar",
                error.to_string(),
            )?;
        }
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
    fn monthly_fetch_follows_more_than_twelve_pages() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let payloads = (1..=13)
            .map(|page| {
                let path = format!("page-{page}.json");
                let month = if page == 13 {
                    "2026-01".into()
                } else {
                    format!("2025-{page:02}")
                };
                let next = (page < 13).then(|| page.to_string());
                let body = json!({
                    "bars": {"ABC": [{"t": format!("{month}-01T05:00:00Z"), "c": page}]},
                    "next_page_token": next
                });
                std::fs::write(fixture.path().join(&path), serde_json::to_vec(&body)?)?;
                let mut entry = json!({
                    "source": "alpaca",
                    "dataset": "prices",
                    "subject": "monthly_history:raw:ABC",
                    "path": path,
                    "retrieved_at": "2026-02-01T00:00:00Z",
                    "status": 200,
                    "endpoint": "v2/stocks/bars"
                });
                if page > 1 {
                    entry["page_token"] = json!((page - 1).to_string());
                }
                Ok::<_, Error>(entry)
            })
            .collect::<Result<Vec<_>>>()?;
        let manifest = json!({
            "synthetic": true, "description": "thirteen synthetic monthly pages", "payloads": payloads
        });
        std::fs::write(
            fixture.path().join("manifest.json"),
            serde_json::to_vec(&manifest)?,
        )?;
        let mut provider = Provider::fixture(fixture.path())?;
        let mut collector = Collector::new(3, None);
        let mut target = BTreeMap::from([("ABC".into(), SeriesWork::default())]);

        let outcome = fetch_pages(
            &mut provider,
            &mut collector,
            &["ABC".into()],
            "2026-02-01",
            "2026-01-30",
            &PriceWindow::Monthly(Adjustment::Raw),
            &mut target,
        )?;

        assert!(outcome == PageOutcome::Complete);
        assert_eq!(collector.references.len(), 13);
        let series = target
            .get("ABC")
            .ok_or_else(|| Error::Integrity("missing ABC history".into()))?;
        assert_eq!(series.months.get("2026-01"), Some(&Decimal::from(13)));
        Ok(())
    }

    #[test]
    fn page_parses_months_and_withholds_current_and_future_bars() -> Result<()> {
        let mut target = BTreeMap::new();
        target.insert("ABC".to_owned(), SeriesWork::default());
        let body = json!({"bars": {"ABC": [
            {"t": "2025-11-01T04:00:00Z", "c": 10.5},
            {"t": "2025-12-01T05:00:00Z", "c": 11},
            {"t": "2026-01-01T05:00:00Z", "c": 12}
        ]}, "next_page_token": null});
        parse_page(
            &body,
            &["ABC".into()],
            "2025-12-07",
            "hash",
            &PriceWindow::Monthly(Adjustment::Raw),
            &mut target,
        )?;
        let work = target
            .get("ABC")
            .ok_or_else(|| Error::Integrity("missing".into()))?;
        assert_eq!(work.months.len(), 1);
        assert_eq!(work.months.get("2025-11"), Some(&Decimal::new(105, 1)));
        assert_eq!(work.months.get("2025-12"), None);
        Ok(())
    }

    #[test]
    fn adjusted_daily_window_keeps_exact_observation_and_payload() -> Result<()> {
        let mut target = BTreeMap::from([("ABC".to_owned(), SeriesWork::default())]);
        let window = PriceWindow::Daily(DailyWindow {
            start: "2026-12-01".into(),
            end: "2026-12-07".into(),
        });
        let body = json!({"bars": {"ABC": [
            {"t":"2026-11-30T05:00:00Z","c":15},
            {"t":"2026-12-07T05:00:00Z","c":25.78},
            {"t":"2026-12-08T05:00:00Z","c":24.99}
        ]}});
        parse_page(
            &body,
            &["ABC".into()],
            "2026-12-07",
            "source-hash",
            &window,
            &mut target,
        )?;
        let anchors = &target
            .get("ABC")
            .ok_or_else(|| Error::Integrity("missing daily endpoint results".into()))?
            .dates;
        assert_eq!(anchors.len(), 1);
        let anchor = anchors
            .get("2026-12-07")
            .ok_or_else(|| Error::Integrity("missing requested daily observation".into()))?;
        assert_eq!(anchor.split_adjusted_close, Decimal::new(2578, 2));
        assert_eq!(anchor.payload_hash, "source-hash");
        Ok(())
    }

    #[test]
    fn unrequested_symbol_is_rejected() {
        let mut target = BTreeMap::new();
        target.insert("ABC".to_owned(), SeriesWork::default());
        let body = json!({"bars": {"XYZ": [{"t": "2025-11-01T04:00:00Z", "c": 1}]}});
        assert!(
            parse_page(
                &body,
                &["ABC".into()],
                "2025-12-31",
                "h",
                &PriceWindow::Monthly(Adjustment::Raw),
                &mut target
            )
            .is_err()
        );
    }
}
