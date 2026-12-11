//! Deterministic parsing for captured Twelve Data daily-price and split replies.
//!
//! The caller must explicitly request `adjust=none` for raw daily bars. The
//! response does not echo this request, so raw adjustment is recorded as
//! request-backed rather than provider-attested. Split `ratio` is the inverse
//! price adjustment; `from_factor / to_factor` is the share-count multiplier.
//! We retain exact factors and never derive the split from rounded `ratio`.

use std::collections::{BTreeMap, BTreeSet};

use rust_decimal::Decimal;
use serde_json::Value;

use crate::{
    error::{Error, Result},
    model::RawPayload,
};

use super::market_evidence::{
    AdjustmentBasis, CurrencyBasis, MAX_MARKET_ROWS, ParsedProviderPrice, ParsedProviderSplits,
    PriceEvidence, ProviderMarketObservation, ProviderName, RatioDate, RequestedAdjustment,
    SplitCoverageClaim, SplitEvidenceStatus, UnavailableReason, error_reason, exact_decimal, json,
    matching_symbol, maybe_text, normalize_symbol, raw_price, requested_scope, validate_row_date,
};

#[derive(Clone)]
struct CloseRow {
    value: Decimal,
    index: usize,
}

pub(super) fn parse_market_data(
    price_payload: &RawPayload,
    split_payload: Option<&RawPayload>,
    requested_symbol: &str,
    requested_as_of: &str,
    requested_adjustment: RequestedAdjustment,
    split_start: Option<&str>,
) -> Result<ProviderMarketObservation> {
    requested_scope(requested_as_of, split_start)?;
    let requested_symbol = normalize_symbol(requested_symbol)?;
    let value = json(price_payload)?;
    let meta = value.get("meta");
    let provider_symbol = meta.and_then(|meta| maybe_text(meta.get("symbol")));
    let exchange = meta.and_then(|meta| maybe_text(meta.get("exchange")));
    let mic_code = meta.and_then(|meta| maybe_text(meta.get("mic_code")));
    let exchange_timezone = meta.and_then(|meta| maybe_text(meta.get("exchange_timezone")));
    let price = if let Some(reason) = error_reason(&value) {
        PriceEvidence::Unavailable(reason)
    } else if provider_symbol
        .as_deref()
        .is_none_or(|returned| !matching_symbol(&requested_symbol, returned))
    {
        PriceEvidence::Unavailable(if provider_symbol.is_some() {
            UnavailableReason::SymbolMismatch
        } else {
            UnavailableReason::MissingProviderMetadata
        })
    } else if meta.and_then(|meta| maybe_text(meta.get("type"))).is_none() {
        PriceEvidence::Unavailable(UnavailableReason::MissingProviderMetadata)
    } else if meta
        .and_then(|meta| maybe_text(meta.get("type")))
        .is_some_and(|instrument| !supported_instrument_type(&instrument))
    {
        PriceEvidence::Unavailable(UnavailableReason::UnsupportedInstrument)
    } else if meta
        .and_then(|meta| maybe_text(meta.get("interval")))
        .is_none()
    {
        PriceEvidence::Unavailable(UnavailableReason::MissingProviderMetadata)
    } else if meta
        .and_then(|meta| maybe_text(meta.get("interval")))
        .is_some_and(|interval| !interval.eq_ignore_ascii_case("1day"))
    {
        PriceEvidence::Unavailable(UnavailableReason::UnsupportedInterval)
    } else {
        parse_closes(
            price_payload,
            &value,
            requested_as_of,
            requested_adjustment,
            meta.and_then(|meta| maybe_text(meta.get("currency"))),
        )?
    };
    let (split_events, split_status, split_coverage) = match split_payload {
        Some(payload) => {
            parse_split_rows(payload, &requested_symbol, requested_as_of, split_start)?
        }
        None => (
            Vec::new(),
            SplitEvidenceStatus::Unavailable(UnavailableReason::SplitPayloadUnavailable),
            coverage(split_start, requested_as_of),
        ),
    };

    Ok(ProviderMarketObservation {
        provider: ProviderName::TwelveData,
        requested_symbol,
        provider_request_symbol: None,
        provider_symbol,
        exchange,
        mic_code,
        exchange_timezone,
        requested_as_of: requested_as_of.into(),
        requested_adjustment,
        price,
        split_events,
        split_status,
        split_coverage,
    })
}

pub(super) fn parse_price(
    payload: &RawPayload,
    symbol: &str,
    as_of: &str,
    adjustment: RequestedAdjustment,
) -> Result<ParsedProviderPrice> {
    let parsed = parse_market_data(payload, None, symbol, as_of, adjustment, None)?;
    Ok(ParsedProviderPrice {
        provider: parsed.provider,
        requested_symbol: parsed.requested_symbol,
        provider_request_symbol: parsed.provider_request_symbol,
        provider_symbol: parsed.provider_symbol,
        exchange: parsed.exchange,
        mic_code: parsed.mic_code,
        exchange_timezone: parsed.exchange_timezone,
        requested_as_of: parsed.requested_as_of,
        requested_adjustment: parsed.requested_adjustment,
        price: parsed.price,
    })
}

pub(super) fn parse_splits(
    payload: &RawPayload,
    symbol: &str,
    as_of: &str,
    split_start: Option<&str>,
) -> Result<ParsedProviderSplits> {
    requested_scope(as_of, split_start)?;
    let requested_symbol = normalize_symbol(symbol)?;
    let (split_events, status, coverage) =
        parse_split_rows(payload, &requested_symbol, as_of, split_start)?;
    Ok(ParsedProviderSplits {
        provider: ProviderName::TwelveData,
        requested_symbol,
        provider_request_symbol: None,
        requested_as_of: as_of.into(),
        split_events,
        status,
        coverage,
    })
}

fn parse_closes(
    payload: &RawPayload,
    value: &Value,
    as_of: &str,
    adjustment: RequestedAdjustment,
    currency: Option<String>,
) -> Result<PriceEvidence> {
    let rows = value
        .get("values")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::Source("Twelve Data response has no values array".into()))?;
    if rows.len() > MAX_MARKET_ROWS {
        return Err(Error::Limit("Twelve Data daily-price row limit".into()));
    }
    let mut closes = BTreeMap::<String, CloseRow>::new();
    let mut conflicts = BTreeSet::new();
    let mut invalid = BTreeSet::new();
    for (index, row) in rows.iter().enumerate() {
        let date = validate_row_date(row.get("datetime"))?;
        if date.as_str() > as_of {
            continue;
        }
        let Some(close) = exact_decimal(row.get("close")) else {
            if date.as_str() <= as_of {
                invalid.insert(date);
            }
            continue;
        };
        if close <= Decimal::ZERO {
            if date.as_str() <= as_of {
                invalid.insert(date);
            }
            continue;
        }
        let candidate = CloseRow {
            value: close,
            index,
        };
        if let Some(previous) = closes.get(&date) {
            if previous.value != close {
                conflicts.insert(date.clone());
            }
        } else {
            closes.insert(date, candidate);
        }
    }
    if conflicts.contains(as_of) {
        return Ok(PriceEvidence::Unavailable(
            UnavailableReason::ConflictingPriceRows,
        ));
    }
    if invalid.contains(as_of) {
        return Ok(PriceEvidence::Unavailable(
            UnavailableReason::InvalidLatestClose,
        ));
    }
    let Some(row) = closes.get(as_of) else {
        return Ok(PriceEvidence::Unavailable(
            UnavailableReason::NoExactPriceForAsOf,
        ));
    };
    let currency = currency.map(|currency| currency.to_ascii_uppercase());
    let adjustment_basis = match adjustment {
        RequestedAdjustment::Raw => AdjustmentBasis::RawRequested,
        RequestedAdjustment::Adjusted => AdjustmentBasis::AdjustedRequested,
    };
    let mut evidence = raw_price(
        payload,
        as_of.into(),
        row.value,
        currency,
        CurrencyBasis::ProviderReported,
        adjustment_basis,
        format!("/values/{}/close", row.index),
    );
    if adjustment != RequestedAdjustment::Raw {
        evidence.raw_usd_close_usable = false;
        evidence.withheld_reason = Some(UnavailableReason::UnsupportedAdjustment);
    }
    if evidence.currency.is_none() {
        evidence.raw_usd_close_usable = false;
        evidence.withheld_reason = Some(UnavailableReason::MissingProviderMetadata);
    }
    Ok(PriceEvidence::Observed(evidence))
}

fn parse_split_rows(
    payload: &RawPayload,
    requested_symbol: &str,
    as_of: &str,
    split_start: Option<&str>,
) -> Result<(Vec<RatioDate>, SplitEvidenceStatus, SplitCoverageClaim)> {
    let value = json(payload)?;
    let coverage = coverage(split_start, as_of);
    if let Some(reason) = error_reason(&value) {
        return Ok((
            Vec::new(),
            SplitEvidenceStatus::Unavailable(reason),
            coverage,
        ));
    }
    match value
        .get("meta")
        .and_then(|meta| maybe_text(meta.get("symbol")))
    {
        None => {
            return Ok((
                Vec::new(),
                SplitEvidenceStatus::Unavailable(UnavailableReason::MissingProviderMetadata),
                coverage,
            ));
        }
        Some(returned) if !matching_symbol(requested_symbol, &returned) => {
            return Ok((
                Vec::new(),
                SplitEvidenceStatus::Unavailable(UnavailableReason::SymbolMismatch),
                coverage,
            ));
        }
        Some(_) => {}
    }
    let rows = value
        .get("splits")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::Source("Twelve Data response has no splits array".into()))?;
    if rows.len() > MAX_MARKET_ROWS {
        return Err(Error::Limit("Twelve Data split row limit".into()));
    }
    let mut events = BTreeMap::<String, RatioDate>::new();
    let mut conflicted_dates = BTreeSet::new();
    let mut invalid = false;
    for (index, row) in rows.iter().enumerate() {
        let date = validate_row_date(row.get("date"))?;
        if date.as_str() > as_of || split_start.is_some_and(|start| date.as_str() < start) {
            continue;
        }
        let (Some(from), Some(to)) = (
            exact_decimal(row.get("from_factor")),
            exact_decimal(row.get("to_factor")),
        ) else {
            invalid = true;
            continue;
        };
        if from <= Decimal::ZERO || to <= Decimal::ZERO {
            invalid = true;
            continue;
        }
        if let Some(ratio_value) = row.get("ratio").filter(|value| !value.is_null()) {
            let Some(reported_ratio) = exact_decimal(Some(ratio_value)) else {
                invalid = true;
                continue;
            };
            if !super::market_evidence::ratio_is_consistent(from, to, reported_ratio) {
                invalid = true;
                continue;
            }
        }
        let Some(share_multiplier) = from.checked_div(to) else {
            invalid = true;
            continue;
        };
        let event = RatioDate {
            date: date.clone(),
            numerator: from,
            denominator: to,
            share_multiplier,
            response_hash: payload.reference.hash.clone(),
            response_source: payload.reference.source.clone(),
            retrieved_at: payload.reference.retrieved_at.clone(),
            numerator_pointer: format!("/splits/{index}/from_factor"),
            denominator_pointer: format!("/splits/{index}/to_factor"),
        };
        if let Some(previous) = events.get(&date) {
            if previous.numerator != event.numerator || previous.denominator != event.denominator {
                conflicted_dates.insert(date.clone());
            }
        } else {
            events.insert(date, event);
        }
    }
    for date in &conflicted_dates {
        events.remove(date);
    }
    let status = if !conflicted_dates.is_empty() {
        SplitEvidenceStatus::ConflictingRows
    } else if invalid {
        SplitEvidenceStatus::Unavailable(UnavailableReason::InvalidSplitRow)
    } else if events.is_empty() {
        SplitEvidenceStatus::NoEventsObservedCoverageUnknown
    } else {
        SplitEvidenceStatus::EventsObserved
    };
    Ok((events.into_values().collect(), status, coverage))
}

fn supported_instrument_type(instrument: &str) -> bool {
    instrument.eq_ignore_ascii_case("common stock")
        || instrument.eq_ignore_ascii_case("reit")
        || instrument.eq_ignore_ascii_case("real estate investment trust")
        || instrument.eq_ignore_ascii_case("depositary receipt")
        || instrument.eq_ignore_ascii_case("american depositary receipt")
}

fn coverage(split_start: Option<&str>, as_of: &str) -> SplitCoverageClaim {
    SplitCoverageClaim {
        requested_from: split_start.map(str::to_owned),
        requested_through: as_of.into(),
        complete: false,
        reason: "Twelve Data split response does not establish complete historical coverage; no event absence is inferred".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Dataset, RawPayload};

    fn payload(source: &str, json: &str) -> RawPayload {
        RawPayload::new(
            source,
            Dataset::Prices,
            Some("AAPL".into()),
            "2026-12-07T00:00:00Z",
            json.as_bytes().to_vec(),
        )
        .expect("valid local fixture")
    }

    const RAW: &str = r#"{"meta":{"symbol":"AAPL","interval":"1day","currency":"USD","exchange_timezone":"America/New_York","exchange":"NASDAQ","mic_code":"XNGS","type":"Common Stock"},"values":[{"datetime":"2020-08-31","close":"129.039993"},{"datetime":"2020-08-28","close":"499.23001"}],"status":"ok"}"#;
    const SPLITS: &str = r#"{"meta":{"symbol":"AAPL","currency":"USD"},"splits":[{"date":"2020-08-31","description":"4-for-1 split","ratio":0.25,"from_factor":4,"to_factor":1},{"date":"2014-06-09","description":"7-for-1 split","ratio":0.14286,"from_factor":7,"to_factor":1},{"date":"2020-09-01","description":"future split outside requested as_of","ratio":0.5,"from_factor":2,"to_factor":1}]}"#;

    #[test]
    fn archived_aapl_control_keeps_raw_close_and_exact_share_split() {
        let price = payload("twelvedata:time_series", RAW);
        let splits = payload("twelvedata:splits", SPLITS);
        let parsed = parse_market_data(
            &price,
            Some(&splits),
            "AAPL",
            "2020-08-31",
            RequestedAdjustment::Raw,
            Some("2014-01-01"),
        )
        .expect("parse sample control");
        let PriceEvidence::Observed(observed) = parsed.price else {
            panic!("expected observed close");
        };
        assert_eq!(observed.close.to_string(), "129.039993");
        assert_eq!(observed.date, "2020-08-31");
        assert_eq!(observed.currency.as_deref(), Some("USD"));
        assert!(observed.raw_usd_close_usable);
        assert_eq!(observed.adjustment, AdjustmentBasis::RawRequested);
        assert_eq!(observed.json_pointer, "/values/0/close");
        assert_eq!(parsed.split_events.len(), 2);
        let split = &parsed.split_events[1];
        assert_eq!(split.date, "2020-08-31");
        assert_eq!(split.numerator, Decimal::from(4));
        assert_eq!(split.denominator, Decimal::ONE);
        assert_eq!(split.share_multiplier, Decimal::from(4));
        assert!(!parsed.split_coverage.complete);
        let split_only = parse_splits(&splits, "AAPL", "2020-08-31", Some("2014-01-01"))
            .expect("independent split parse");
        assert_eq!(split_only.split_events.len(), 2);
        assert!(
            split_only
                .split_events
                .iter()
                .any(|event| event.date == "2020-08-31")
        );
        assert!(
            !split_only
                .split_events
                .iter()
                .any(|event| event.date == "2020-09-01")
        );
        assert!(!split_only.coverage.complete);
    }

    #[test]
    fn refuses_adjusted_daily_rows_as_raw_valuation_prices() {
        let adjusted = payload(
            "twelvedata:time_series",
            r#"{"meta":{"symbol":"AAPL","interval":"1day","currency":"USD","type":"Common Stock"},"values":[{"datetime":"2020-08-28","close":"124.80750"}],"status":"ok"}"#,
        );
        let parsed = parse_market_data(
            &adjusted,
            None,
            "AAPL",
            "2020-08-28",
            RequestedAdjustment::Adjusted,
            None,
        )
        .expect("parse adjusted row");
        let PriceEvidence::Observed(price) = parsed.price else {
            panic!("raw value should remain observable");
        };
        assert_eq!(price.close.to_string(), "124.80750");
        assert!(!price.raw_usd_close_usable);
        assert_eq!(
            price.withheld_reason,
            Some(UnavailableReason::UnsupportedAdjustment)
        );
    }

    #[test]
    fn rejects_provider_demo_key_as_typed_unavailable() {
        let restricted = payload(
            "twelvedata:time_series",
            r#"{"code":403,"message":"The 'demo' API key is only used for initial familiarity.","status":"error"}"#,
        );
        let parsed = parse_market_data(
            &restricted,
            None,
            "AAPL",
            "2020-08-31",
            RequestedAdjustment::Raw,
            None,
        )
        .expect("provider error is typed unavailable");
        assert_eq!(
            parsed.price,
            PriceEvidence::Unavailable(UnavailableReason::DemoCredentialRestricted)
        );
        assert_eq!(
            parsed.split_status,
            SplitEvidenceStatus::Unavailable(UnavailableReason::SplitPayloadUnavailable)
        );
    }

    #[test]
    fn exact_duplicate_close_is_idempotent_but_conflicting_duplicate_is_unavailable() {
        let duplicate = payload(
            "twelvedata:time_series",
            r#"{"meta":{"symbol":"AAPL","interval":"1day","currency":"USD","type":"Common Stock"},"values":[{"datetime":"2020-08-31","close":"129.04"},{"datetime":"2020-08-31","close":"129.040"}],"status":"ok"}"#,
        );
        let parsed = parse_market_data(
            &duplicate,
            None,
            "AAPL",
            "2020-08-31",
            RequestedAdjustment::Raw,
            None,
        )
        .expect("deduplicate identical amount");
        assert!(matches!(parsed.price, PriceEvidence::Observed(_)));

        let conflict = payload(
            "twelvedata:time_series",
            r#"{"meta":{"symbol":"AAPL","interval":"1day","currency":"USD","type":"Common Stock"},"values":[{"datetime":"2020-08-31","close":"129.04"},{"datetime":"2020-08-31","close":"129.05"}],"status":"ok"}"#,
        );
        let parsed = parse_market_data(
            &conflict,
            None,
            "AAPL",
            "2020-08-31",
            RequestedAdjustment::Raw,
            None,
        )
        .expect("conflict is typed unavailable");
        assert_eq!(
            parsed.price,
            PriceEvidence::Unavailable(UnavailableReason::ConflictingPriceRows)
        );
    }

    #[test]
    fn invalid_latest_close_does_not_fall_back_to_stale_value() {
        let invalid = payload(
            "twelvedata:time_series",
            r#"{"meta":{"symbol":"AAPL","interval":"1day","currency":"USD","type":"Common Stock"},"values":[{"datetime":"2020-08-28","close":"499.23"},{"datetime":"2020-08-31","close":"0"}],"status":"ok"}"#,
        );
        let parsed = parse_market_data(
            &invalid,
            None,
            "AAPL",
            "2020-08-31",
            RequestedAdjustment::Raw,
            None,
        )
        .expect("invalid latest represented as unavailable");
        assert_eq!(
            parsed.price,
            PriceEvidence::Unavailable(UnavailableReason::InvalidLatestClose)
        );
    }

    #[test]
    fn rejects_mismatched_symbol_and_split_ratio_inconsistency() {
        let wrong_symbol = payload(
            "twelvedata:time_series",
            r#"{"meta":{"symbol":"MSFT","interval":"1day","currency":"USD","type":"Common Stock"},"values":[],"status":"ok"}"#,
        );
        let parsed = parse_market_data(
            &wrong_symbol,
            None,
            "AAPL",
            "2020-08-31",
            RequestedAdjustment::Raw,
            None,
        )
        .expect("symbol mismatch is typed unavailable");
        assert_eq!(
            parsed.price,
            PriceEvidence::Unavailable(UnavailableReason::SymbolMismatch)
        );

        let bad_split = payload(
            "twelvedata:splits",
            r#"{"meta":{"symbol":"AAPL"},"splits":[{"date":"2020-08-31","ratio":0.5,"from_factor":4,"to_factor":1}]}"#,
        );
        let (events, status, _) = parse_split_rows(&bad_split, "AAPL", "2020-08-31", None)
            .expect("inconsistent split ratio withheld");
        assert!(events.is_empty());
        assert_eq!(
            status,
            SplitEvidenceStatus::Unavailable(UnavailableReason::InvalidSplitRow)
        );
    }

    #[test]
    fn bad_dates_are_rejected_and_absent_splits_do_not_mean_no_splits() {
        let bad_date = payload(
            "twelvedata:time_series",
            r#"{"meta":{"symbol":"AAPL","interval":"1day","currency":"USD","type":"Common Stock"},"values":[{"datetime":"2020-02-31","close":"1"}],"status":"ok"}"#,
        );
        assert!(
            parse_market_data(
                &bad_date,
                None,
                "AAPL",
                "2020-08-31",
                RequestedAdjustment::Raw,
                None
            )
            .is_err()
        );

        let no_splits = payload(
            "twelvedata:splits",
            r#"{"meta":{"symbol":"AAPL"},"splits":[]}"#,
        );
        let (events, status, coverage) =
            parse_split_rows(&no_splits, "AAPL", "2020-08-31", None).expect("empty split list");
        assert!(events.is_empty());
        assert_eq!(status, SplitEvidenceStatus::NoEventsObservedCoverageUnknown);
        assert!(!coverage.complete);
    }

    #[test]
    fn missing_symbol_and_nonexact_asof_are_not_silently_filled_from_stale_rows() {
        let missing_symbol = payload(
            "twelvedata:time_series",
            r#"{"meta":{"interval":"1day","currency":"USD","type":"Common Stock"},"values":[{"datetime":"2020-08-31","close":"129.04"}],"status":"ok"}"#,
        );
        let parsed = parse_price(
            &missing_symbol,
            "AAPL",
            "2020-08-31",
            RequestedAdjustment::Raw,
        )
        .expect("missing identity is typed unavailable");
        assert_eq!(
            parsed.price,
            PriceEvidence::Unavailable(UnavailableReason::MissingProviderMetadata)
        );

        let prior_day = payload("twelvedata:time_series", RAW);
        let parsed = parse_price(&prior_day, "AAPL", "2020-08-30", RequestedAdjustment::Raw)
            .expect("prior trading day is not exact as-of evidence");
        assert_eq!(
            parsed.price,
            PriceEvidence::Unavailable(UnavailableReason::NoExactPriceForAsOf)
        );
    }

    #[test]
    fn ratio_consistency_rejects_overflow_and_material_rounded_ratio_mismatch() {
        assert!(!super::super::market_evidence::ratio_is_consistent(
            Decimal::MAX,
            Decimal::new(1, 28),
            Decimal::ONE,
        ));
        assert!(!super::super::market_evidence::ratio_is_consistent(
            Decimal::from(3_000),
            Decimal::ONE,
            Decimal::new(33, 5),
        ));
        assert!(super::super::market_evidence::ratio_is_consistent(
            Decimal::from(7),
            Decimal::ONE,
            Decimal::new(14286, 5),
        ));
    }

    #[test]
    fn invalid_split_rows_are_not_promoted_to_events() {
        let payload = payload(
            "twelvedata:splits",
            r#"{"meta":{"symbol":"AAPL"},"splits":[{"date":"2020-08-31","ratio":0.25,"from_factor":4,"to_factor":0}]}"#,
        );
        let (events, status, _) =
            parse_split_rows(&payload, "AAPL", "2020-08-31", None).expect("invalid ratio is typed");
        assert!(events.is_empty());
        assert_eq!(
            status,
            SplitEvidenceStatus::Unavailable(UnavailableReason::InvalidSplitRow)
        );
    }
}
