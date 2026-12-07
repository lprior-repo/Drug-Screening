//! Deterministic parsing for captured EODHD EOD and split replies.
//!
//! `close` is kept separate from `adjusted_close`; only the former is raw
//! per-share price evidence. EODHD split strings are new-shares/old-shares.
//! An `.US` request identifies the US market; this response shape itself does
//! not echo currency, so that basis remains explicitly request-derived.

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
    SplitCoverageClaim, SplitEvidenceStatus, UnavailableReason, error_reason, exact_decimal,
    exact_decimal_text, matching_symbol, maybe_text, normalize_symbol, raw_price, requested_scope,
    validate_row_date,
};

#[derive(Clone)]
struct CloseRow {
    value: Decimal,
    index: usize,
    currency: Option<String>,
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
    let request_symbol = normalize_symbol(requested_symbol)?;
    let base_symbol = request_symbol
        .strip_suffix(".US")
        .unwrap_or(&request_symbol);
    let requested_symbol = normalize_symbol(base_symbol)?;
    let price = match parse_response(price_payload)? {
        Response::Unavailable(reason) => PriceEvidence::Unavailable(reason),
        Response::Json(value) => {
            if let Some(reason) = error_reason(&value) {
                PriceEvidence::Unavailable(reason)
            } else {
                parse_closes(
                    price_payload,
                    &value,
                    &request_symbol,
                    requested_as_of,
                    request_symbol.ends_with(".US"),
                    requested_adjustment,
                )?
            }
        }
    };
    let (split_events, split_status, split_coverage) = match split_payload {
        Some(payload) => parse_split_rows(payload, &request_symbol, requested_as_of, split_start)?,
        None => (
            Vec::new(),
            SplitEvidenceStatus::Unavailable(UnavailableReason::SplitPayloadUnavailable),
            coverage(split_start, requested_as_of),
        ),
    };
    Ok(ProviderMarketObservation {
        provider: ProviderName::Eodhd,
        requested_symbol,
        provider_request_symbol: Some(request_symbol),
        provider_symbol: None,
        exchange: None,
        mic_code: None,
        exchange_timezone: None,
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
    let request_symbol = normalize_symbol(symbol)?;
    let base_symbol = request_symbol
        .strip_suffix(".US")
        .unwrap_or(&request_symbol);
    let requested_symbol = normalize_symbol(base_symbol)?;
    let (split_events, status, coverage) =
        parse_split_rows(payload, &request_symbol, as_of, split_start)?;
    Ok(ParsedProviderSplits {
        provider: ProviderName::Eodhd,
        requested_symbol,
        provider_request_symbol: Some(request_symbol),
        requested_as_of: as_of.into(),
        split_events,
        status,
        coverage,
    })
}

enum Response {
    Json(Value),
    Unavailable(UnavailableReason),
}

fn parse_response(payload: &RawPayload) -> Result<Response> {
    match serde_json::from_slice::<Value>(&payload.bytes) {
        Ok(value) => Ok(Response::Json(value)),
        Err(_) => {
            let body = std::str::from_utf8(&payload.bytes).map_err(|_| {
                Error::Source("EODHD response is neither JSON nor UTF-8 error text".into())
            })?;
            let normalized = body.trim().to_ascii_lowercase();
            let reason =
                if normalized.contains("payment required") || normalized.contains("pay per call") {
                    UnavailableReason::PaidEntitlementRequired
                } else if normalized.contains("forbidden")
                    || normalized.contains("api key")
                    || normalized.contains("credential")
                {
                    UnavailableReason::CredentialsRequired
                } else {
                    return Err(Error::Source(
                        "EODHD response is invalid JSON; body retained".into(),
                    ));
                };
            Ok(Response::Unavailable(reason))
        }
    }
}

fn parse_closes(
    payload: &RawPayload,
    value: &Value,
    requested_symbol: &str,
    as_of: &str,
    is_us_suffix: bool,
    adjustment: RequestedAdjustment,
) -> Result<PriceEvidence> {
    let Some(payload_subject) = payload.reference.subject.as_deref() else {
        return Ok(PriceEvidence::Unavailable(
            UnavailableReason::MissingProviderMetadata,
        ));
    };
    if !matching_symbol(requested_symbol, payload_subject) {
        return Ok(PriceEvidence::Unavailable(
            UnavailableReason::SymbolMismatch,
        ));
    }
    let rows = value
        .as_array()
        .ok_or_else(|| Error::Source("EODHD EOD response must be a JSON array".into()))?;
    if rows.len() > MAX_MARKET_ROWS {
        return Err(Error::Limit("EODHD EOD row limit".into()));
    }
    let mut closes = BTreeMap::<String, CloseRow>::new();
    let mut conflicts = BTreeSet::new();
    let mut invalid = BTreeSet::new();
    for (index, row) in rows.iter().enumerate() {
        if let Some(symbol) = maybe_text(row.get("symbol"))
            && !matching_symbol(requested_symbol, &symbol)
        {
            return Ok(PriceEvidence::Unavailable(
                UnavailableReason::SymbolMismatch,
            ));
        }
        let date = validate_row_date(row.get("date"))?;
        if date.as_str() > as_of {
            continue;
        }
        let Some(close) = exact_decimal(row.get("close")) else {
            invalid.insert(date);
            continue;
        };
        if close <= Decimal::ZERO {
            invalid.insert(date);
            continue;
        }
        let currency = maybe_text(row.get("currency")).map(|value| value.to_ascii_uppercase());
        if let Some(previous) = closes.get(&date) {
            if previous.value != close || previous.currency != currency {
                conflicts.insert(date.clone());
            }
        } else {
            closes.insert(
                date,
                CloseRow {
                    value: close,
                    index,
                    currency,
                },
            );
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
    let currency = row
        .currency
        .clone()
        .or_else(|| is_us_suffix.then(|| "USD".into()));
    let currency_basis = if row.currency.is_some() {
        CurrencyBasis::ProviderReported
    } else if is_us_suffix {
        CurrencyBasis::ExplicitUsMarketSuffix
    } else {
        CurrencyBasis::Unknown
    };
    let adjustment_basis = if adjustment == RequestedAdjustment::Raw {
        AdjustmentBasis::RawProviderField
    } else {
        AdjustmentBasis::AdjustedRequested
    };
    let mut evidence = raw_price(
        payload,
        as_of.into(),
        row.value,
        currency,
        currency_basis,
        adjustment_basis,
        format!("/{}/close", row.index),
    );
    if adjustment != RequestedAdjustment::Raw {
        evidence.raw_usd_close_usable = false;
        evidence.withheld_reason = Some(UnavailableReason::UnsupportedAdjustment);
    }
    Ok(PriceEvidence::Observed(evidence))
}

fn parse_split_rows(
    payload: &RawPayload,
    requested_symbol: &str,
    as_of: &str,
    split_start: Option<&str>,
) -> Result<(Vec<RatioDate>, SplitEvidenceStatus, SplitCoverageClaim)> {
    let coverage = coverage(split_start, as_of);
    let Some(payload_subject) = payload.reference.subject.as_deref() else {
        return Ok((
            Vec::new(),
            SplitEvidenceStatus::Unavailable(UnavailableReason::MissingProviderMetadata),
            coverage,
        ));
    };
    if !matching_symbol(requested_symbol, payload_subject) {
        return Ok((
            Vec::new(),
            SplitEvidenceStatus::Unavailable(UnavailableReason::SymbolMismatch),
            coverage,
        ));
    }
    let value = match parse_response(payload)? {
        Response::Unavailable(reason) => {
            return Ok((
                Vec::new(),
                SplitEvidenceStatus::Unavailable(reason),
                coverage,
            ));
        }
        Response::Json(value) => value,
    };
    if let Some(reason) = error_reason(&value) {
        return Ok((
            Vec::new(),
            SplitEvidenceStatus::Unavailable(reason),
            coverage,
        ));
    }
    let rows = value
        .as_array()
        .ok_or_else(|| Error::Source("EODHD split response must be a JSON array".into()))?;
    if rows.len() > MAX_MARKET_ROWS {
        return Err(Error::Limit("EODHD split row limit".into()));
    }
    let mut events = BTreeMap::<String, RatioDate>::new();
    let mut conflicts = BTreeSet::new();
    let mut invalid = false;
    for (index, row) in rows.iter().enumerate() {
        if let Some(symbol) = maybe_text(row.get("symbol"))
            && !matching_symbol(requested_symbol, &symbol)
        {
            return Ok((
                Vec::new(),
                SplitEvidenceStatus::Unavailable(UnavailableReason::SymbolMismatch),
                coverage,
            ));
        }
        let date = validate_row_date(row.get("date"))?;
        if date.as_str() > as_of || split_start.is_some_and(|start| date.as_str() < start) {
            continue;
        }
        let Some(split) = maybe_text(row.get("split")) else {
            invalid = true;
            continue;
        };
        let Some((numerator_text, denominator_text)) = split.split_once('/') else {
            invalid = true;
            continue;
        };
        if denominator_text.contains('/') {
            invalid = true;
            continue;
        }
        let (Some(numerator), Some(denominator)) = (
            exact_decimal_text(numerator_text),
            exact_decimal_text(denominator_text),
        ) else {
            invalid = true;
            continue;
        };
        if numerator <= Decimal::ZERO || denominator <= Decimal::ZERO {
            invalid = true;
            continue;
        }
        let Some(share_multiplier) = numerator.checked_div(denominator) else {
            invalid = true;
            continue;
        };
        let event = RatioDate {
            date: date.clone(),
            numerator,
            denominator,
            share_multiplier,
            response_hash: payload.reference.hash.clone(),
            response_source: payload.reference.source.clone(),
            retrieved_at: payload.reference.retrieved_at.clone(),
            numerator_pointer: format!("/{index}/split"),
            denominator_pointer: format!("/{index}/split"),
        };
        if let Some(previous) = events.get(&date) {
            if previous.numerator != event.numerator || previous.denominator != event.denominator {
                conflicts.insert(date.clone());
            }
        } else {
            events.insert(date, event);
        }
    }
    for date in &conflicts {
        events.remove(date);
    }
    let status = if !conflicts.is_empty() {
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

fn coverage(split_start: Option<&str>, as_of: &str) -> SplitCoverageClaim {
    SplitCoverageClaim {
        requested_from: split_start.map(str::to_owned),
        requested_through: as_of.into(),
        complete: false,
        reason: "EODHD split rows do not establish complete historical coverage; no event absence is inferred".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Dataset, RawPayload};

    fn payload(source: &str, subject: &str, body: &str) -> RawPayload {
        RawPayload::new(
            source,
            Dataset::Prices,
            Some(subject.into()),
            "2026-12-07T00:00:00Z",
            body.as_bytes().to_vec(),
        )
        .expect("valid local fixture")
    }

    const PRICES: &str = r#"[{"date":"2020-08-28","open":504.05,"high":505.77,"low":498.31,"close":499.23,"adjusted_close":120.8638,"volume":187629916},{"date":"2020-08-31","open":127.58,"high":131,"low":126,"close":129.04,"adjusted_close":124.9626,"volume":225702688}]"#;
    const SPLITS: &str = r#"[{"date":"2014-06-09","split":"7.000000/1.000000"},{"date":"2020-08-31","split":"4.000000/1.000000"}]"#;

    #[test]
    fn archived_aapl_control_uses_raw_close_and_exact_split_fields() {
        let price = payload("eodhd:eod", "AAPL", PRICES);
        let split = payload("eodhd:splits", "AAPL", SPLITS);
        let parsed = parse_market_data(
            &price,
            Some(&split),
            "AAPL.US",
            "2020-08-31",
            RequestedAdjustment::Raw,
            Some("2014-01-01"),
        )
        .expect("parse archived control");
        assert_eq!(parsed.requested_symbol, "AAPL");
        assert_eq!(parsed.provider_symbol, None);
        assert_eq!(parsed.provider_request_symbol.as_deref(), Some("AAPL.US"));
        let PriceEvidence::Observed(observed) = parsed.price else {
            panic!("expected raw close");
        };
        assert_eq!(observed.close.to_string(), "129.04");
        assert_eq!(observed.date, "2020-08-31");
        assert_eq!(observed.currency.as_deref(), Some("USD"));
        assert_eq!(
            observed.currency_basis,
            CurrencyBasis::ExplicitUsMarketSuffix
        );
        assert_eq!(observed.adjustment, AdjustmentBasis::RawProviderField);
        assert!(observed.raw_usd_close_usable);
        assert_eq!(observed.json_pointer, "/1/close");
        assert_eq!(parsed.split_events.len(), 2);
        let event = parsed.split_events[1].clone();
        assert_eq!(event.date, "2020-08-31");
        assert_eq!(event.numerator, Decimal::from(4));
        assert_eq!(event.denominator, Decimal::ONE);
        assert_eq!(event.share_multiplier, Decimal::from(4));
        assert_eq!(event.numerator_pointer, "/1/split");
        assert!(!parsed.split_coverage.complete);
        let split_only = parse_splits(&split, "AAPL.US", "2020-08-31", Some("2014-01-01"))
            .expect("independent split parse");
        assert_eq!(split_only.split_events.len(), 2);
        assert!(!split_only.coverage.complete);
    }

    #[test]
    fn preserves_raw_pre_split_close_separately_from_adjusted_close() {
        let price = payload("eodhd:eod", "AAPL", PRICES);
        let parsed = parse_market_data(
            &price,
            None,
            "AAPL.US",
            "2020-08-28",
            RequestedAdjustment::Raw,
            None,
        )
        .expect("parse raw close");
        let PriceEvidence::Observed(observed) = parsed.price else {
            panic!("expected raw close");
        };
        assert_eq!(observed.close.to_string(), "499.23");
        assert_eq!(observed.json_pointer, "/0/close");
        assert_ne!(observed.close.to_string(), "120.8638");
    }

    #[test]
    fn maps_eodhd_demo_or_restricted_body_to_typed_unavailable() {
        let restricted = payload(
            "eodhd:eod",
            "AAPL",
            "Forbidden. Please contact support@eodhistoricaldata.com",
        );
        let parsed = parse_market_data(
            &restricted,
            None,
            "AAPL.US",
            "2020-08-31",
            RequestedAdjustment::Raw,
            None,
        )
        .expect("provider restriction is typed");
        assert_eq!(
            parsed.price,
            PriceEvidence::Unavailable(UnavailableReason::CredentialsRequired)
        );
    }

    #[test]
    fn latest_invalid_or_conflicting_close_is_not_replaced_by_stale_price() {
        for (body, expected) in [
            (
                r#"[{"date":"2020-08-28","close":499.23},{"date":"2020-08-31","close":0}]"#,
                UnavailableReason::InvalidLatestClose,
            ),
            (
                r#"[{"date":"2020-08-28","close":499.23},{"date":"2020-08-31","close":129.04},{"date":"2020-08-31","close":129.05}]"#,
                UnavailableReason::ConflictingPriceRows,
            ),
        ] {
            let price = payload("eodhd:eod", "AAPL", body);
            let parsed = parse_market_data(
                &price,
                None,
                "AAPL.US",
                "2020-08-31",
                RequestedAdjustment::Raw,
                None,
            )
            .expect("unavailable close is typed");
            assert_eq!(parsed.price, PriceEvidence::Unavailable(expected));
        }
    }

    #[test]
    fn requires_exact_requested_date_and_binds_currency_to_selected_row() {
        let price = payload("eodhd:eod", "AAPL", PRICES);
        let weekend = parse_price(&price, "AAPL.US", "2020-08-30", RequestedAdjustment::Raw)
            .expect("prior close is not exact as-of evidence");
        assert_eq!(
            weekend.price,
            PriceEvidence::Unavailable(UnavailableReason::NoExactPriceForAsOf)
        );

        let inconsistent_currency = payload(
            "eodhd:eod",
            "AAPL",
            r#"[{"date":"2020-08-28","close":499.23,"currency":"USD"},{"date":"2020-08-31","close":129.04,"currency":"CAD"}]"#,
        );
        let selected = parse_price(
            &inconsistent_currency,
            "AAPL.US",
            "2020-08-31",
            RequestedAdjustment::Raw,
        )
        .expect("latest row currency retained");
        let PriceEvidence::Observed(price) = selected.price else {
            panic!("raw numeric price should be retained");
        };
        assert_eq!(price.currency.as_deref(), Some("CAD"));
        assert!(!price.raw_usd_close_usable);
        assert_eq!(
            price.withheld_reason,
            Some(UnavailableReason::UnsupportedCurrency)
        );
    }

    #[test]
    fn exact_duplicate_prices_and_splits_are_idempotent() {
        let price = payload(
            "eodhd:eod",
            "AAPL",
            r#"[{"date":"2020-08-31","close":129.04},{"date":"2020-08-31","close":129.040}]"#,
        );
        let split = payload(
            "eodhd:splits",
            "AAPL",
            r#"[{"date":"2020-08-31","split":"4/1"},{"date":"2020-08-31","split":"4.0/1.0"}]"#,
        );
        let parsed = parse_market_data(
            &price,
            Some(&split),
            "AAPL.US",
            "2020-08-31",
            RequestedAdjustment::Raw,
            None,
        )
        .expect("identical duplicates deduplicate");
        assert!(matches!(parsed.price, PriceEvidence::Observed(_)));
        assert_eq!(parsed.split_events.len(), 1);
        assert_eq!(parsed.split_status, SplitEvidenceStatus::EventsObserved);
    }

    #[test]
    fn conflicting_split_rows_are_withheld_and_empty_is_not_no_splits() {
        let conflict = payload(
            "eodhd:splits",
            "AAPL",
            r#"[{"date":"2020-08-31","split":"4/1"},{"date":"2020-08-31","split":"3/1"}]"#,
        );
        let (events, status, coverage) = parse_split_rows(&conflict, "AAPL.US", "2020-08-31", None)
            .expect("split conflict status");
        assert!(events.is_empty());
        assert_eq!(status, SplitEvidenceStatus::ConflictingRows);
        assert!(!coverage.complete);

        let empty = payload("eodhd:splits", "AAPL", "[]");
        let (events, status, coverage) =
            parse_split_rows(&empty, "AAPL.US", "2020-08-31", None).expect("empty split history");
        assert!(events.is_empty());
        assert_eq!(status, SplitEvidenceStatus::NoEventsObservedCoverageUnknown);
        assert!(!coverage.complete);
    }

    #[test]
    fn invalid_dates_ratios_and_paid_error_bodies_are_handled_without_float_conversion() {
        let invalid_date = payload(
            "eodhd:eod",
            "AAPL",
            r#"[{"date":"2020-02-31","close":123}]"#,
        );
        assert!(
            parse_market_data(
                &invalid_date,
                None,
                "AAPL.US",
                "2020-08-31",
                RequestedAdjustment::Raw,
                None
            )
            .is_err()
        );

        let invalid_split = payload(
            "eodhd:splits",
            "AAPL",
            r#"[{"date":"2020-08-31","split":"4/0"}]"#,
        );
        let (events, status, _) =
            parse_split_rows(&invalid_split, "AAPL.US", "2020-08-31", None).expect("bad ratio");
        assert!(events.is_empty());
        assert_eq!(
            status,
            SplitEvidenceStatus::Unavailable(UnavailableReason::InvalidSplitRow)
        );

        let paid = payload(
            "eodhd:eod",
            "AAPL",
            r#"{"code":403,"message":"Payment required: send an API key"}"#,
        );
        let parsed = parse_market_data(
            &paid,
            None,
            "AAPL.US",
            "2020-08-31",
            RequestedAdjustment::Raw,
            None,
        )
        .expect("paid entitlement reason");
        assert_eq!(
            parsed.price,
            PriceEvidence::Unavailable(UnavailableReason::PaidEntitlementRequired)
        );
    }
}
