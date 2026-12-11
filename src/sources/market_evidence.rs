//! Normalized, provider-neutral market evidence parsed from captured source payloads.
//!
//! This layer preserves the observed close and event data. It does not claim that
//! an empty split response proves that no split occurred, or that a response's
//! lookback is complete.

use rust_decimal::Decimal;
use serde_json::Value;
use std::borrow::Cow;

use crate::{
    error::{Error, Result},
    model::{RawPayload, validate_date},
};

pub(super) const MAX_MARKET_ROWS: usize = 5_000;

pub(super) fn normalize_symbol(symbol: &str) -> Result<String> {
    let symbol = symbol.trim().to_ascii_uppercase();
    if symbol.is_empty()
        || symbol.len() > 24
        || !symbol.bytes().all(|byte| {
            byte.is_ascii_uppercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'-')
        })
    {
        return Err(Error::Invalid("invalid market-data ticker".into()));
    }
    Ok(symbol)
}

pub(super) fn requested_scope(as_of: &str, split_start: Option<&str>) -> Result<()> {
    validate_date(as_of)?;
    if let Some(start) = split_start {
        validate_date(start)?;
        if start > as_of {
            return Err(Error::Invalid(
                "split request starts after requested as-of date".into(),
            ));
        }
    }
    Ok(())
}

pub(super) fn json(payload: &RawPayload) -> Result<Value> {
    serde_json::from_slice(&payload.bytes)
        .map_err(|_| Error::Source("captured market response is not valid JSON".into()))
}

pub(super) fn exact_decimal(value: Option<&Value>) -> Option<Decimal> {
    let text = match value? {
        Value::String(value) => Cow::Borrowed(value.as_str()),
        Value::Number(value) => Cow::Owned(value.to_string()),
        _ => return None,
    };
    exact_decimal_text(&text)
}

pub(super) fn exact_decimal_text(value: &str) -> Option<Decimal> {
    let value = value.trim();
    if value.is_empty() || value.len() > 64 {
        return None;
    }
    Decimal::from_str_exact(value).ok().or_else(|| {
        value
            .contains(['e', 'E'])
            .then(|| Decimal::from_scientific(value).ok())
            .flatten()
    })
}

pub(super) fn maybe_text(value: Option<&Value>) -> Option<String> {
    let text = value?.as_str()?.trim();
    (!text.is_empty() && text.len() <= 128 && !text.chars().any(char::is_control))
        .then(|| text.to_owned())
}

pub(super) fn error_reason(value: &Value) -> Option<UnavailableReason> {
    let status_error = value
        .get("status")
        .and_then(Value::as_str)
        .is_some_and(|status| status.eq_ignore_ascii_case("error"));
    let eodhd_forbidden = value
        .as_str()
        .is_some_and(|text| text.to_ascii_lowercase().contains("forbidden"));
    let error_object = value.get("code").is_some() && value.get("message").is_some();
    if !status_error && !eodhd_forbidden && !error_object {
        return None;
    }
    let code = value.get("code").and_then(Value::as_u64);
    let message = value
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| value.as_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    Some(if code == Some(429) || message.contains("rate limit") {
        UnavailableReason::RateLimited
    } else if message.contains("demo") && message.contains("api key") {
        UnavailableReason::DemoCredentialRestricted
    } else if message.contains("payment required")
        || message.contains("subscription")
        || message.contains("paid")
    {
        UnavailableReason::PaidEntitlementRequired
    } else if code == Some(401)
        || code == Some(403)
        || message.contains("api key")
        || message.contains("credential")
    {
        UnavailableReason::CredentialsRequired
    } else {
        UnavailableReason::ProviderError
    })
}

pub(super) fn validate_row_date(value: Option<&Value>) -> Result<String> {
    let date =
        maybe_text(value).ok_or_else(|| Error::Source("market row has no valid date".into()))?;
    validate_date(&date)?;
    Ok(date)
}

pub(super) fn ratio_is_consistent(
    numerator: Decimal,
    denominator: Decimal,
    reported_price_ratio: Decimal,
) -> bool {
    if numerator <= Decimal::ZERO
        || denominator <= Decimal::ZERO
        || reported_price_ratio <= Decimal::ZERO
    {
        return false;
    }
    let Some(share_multiplier) = numerator.checked_div(denominator) else {
        return false;
    };
    let Some(product) = share_multiplier.checked_mul(reported_price_ratio) else {
        return false;
    };
    let tolerance = Decimal::new(1, 4);
    let Some(negative_tolerance) = Decimal::ZERO.checked_sub(tolerance) else {
        return false;
    };
    product
        .checked_sub(Decimal::ONE)
        .is_some_and(|difference| difference >= negative_tolerance && difference <= tolerance)
}

pub(super) fn matching_symbol(requested: &str, returned: &str) -> bool {
    let normalized = |value: &str| {
        let trimmed = value.trim().to_ascii_uppercase();
        trimmed
            .strip_suffix(".US")
            .unwrap_or(&trimmed)
            .replace(['/', '-', ' '], ".")
    };
    normalized(requested) == normalized(returned)
}

pub(super) fn raw_price(
    payload: &RawPayload,
    date: String,
    close: Decimal,
    currency: Option<String>,
    currency_basis: CurrencyBasis,
    adjustment: AdjustmentBasis,
    json_pointer: String,
) -> RawPriceEvidence {
    let withheld_reason = if currency.as_deref() != Some("USD") {
        Some(UnavailableReason::UnsupportedCurrency)
    } else if !matches!(
        adjustment,
        AdjustmentBasis::RawRequested | AdjustmentBasis::RawProviderField
    ) {
        Some(UnavailableReason::UnsupportedAdjustment)
    } else {
        None
    };
    RawPriceEvidence {
        date,
        close,
        currency,
        currency_basis,
        adjustment,
        raw_usd_close_usable: withheld_reason.is_none(),
        withheld_reason,
        response_hash: payload.reference.hash.clone(),
        response_source: payload.reference.source.clone(),
        retrieved_at: payload.reference.retrieved_at.clone(),
        json_pointer,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // Parsers also support adjusted-response validation in offline audits.
pub(super) enum RequestedAdjustment {
    Raw,
    Adjusted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProviderName {
    TwelveData,
    Eodhd,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum UnavailableReason {
    CredentialsRequired,
    DemoCredentialRestricted,
    PaidEntitlementRequired,
    RateLimited,
    ProviderError,
    NoExactPriceForAsOf,
    InvalidLatestClose,
    InvalidSplitRow,
    SplitPayloadUnavailable,
    UnsupportedInstrument,
    ConflictingPriceRows,
    UnsupportedAdjustment,
    UnsupportedCurrency,
    UnsupportedInterval,
    SymbolMismatch,
    MissingProviderMetadata,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CurrencyBasis {
    ProviderReported,
    ExplicitUsMarketSuffix,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AdjustmentBasis {
    RawRequested,
    RawProviderField,
    AdjustedRequested,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RawPriceEvidence {
    pub date: String,
    pub close: Decimal,
    pub currency: Option<String>,
    pub currency_basis: CurrencyBasis,
    pub adjustment: AdjustmentBasis,
    /// Point-close currency/basis quality only; not screen valuation eligibility.
    pub raw_usd_close_usable: bool,
    pub withheld_reason: Option<UnavailableReason>,
    pub response_hash: String,
    pub response_source: String,
    pub retrieved_at: String,
    pub json_pointer: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PriceEvidence {
    Observed(RawPriceEvidence),
    Unavailable(UnavailableReason),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RatioDate {
    pub date: String,
    /// Share-count ratio, new shares over old shares (not the inverse price
    /// adjustment ratio).
    pub numerator: Decimal,
    pub denominator: Decimal,
    pub share_multiplier: Decimal,
    pub response_hash: String,
    pub response_source: String,
    pub retrieved_at: String,
    pub numerator_pointer: String,
    pub denominator_pointer: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SplitEvidenceStatus {
    EventsObserved,
    NoEventsObservedCoverageUnknown,
    Unavailable(UnavailableReason),
    ConflictingRows,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SplitCoverageClaim {
    pub requested_from: Option<String>,
    pub requested_through: String,
    /// These source responses do not establish complete split history.
    pub complete: bool,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ProviderMarketObservation {
    pub provider: ProviderName,
    pub requested_symbol: String,
    /// Symbol parameter sent to the provider, when provider-specific suffixes
    /// such as `.US` are required. This is not the same as echoed metadata.
    pub provider_request_symbol: Option<String>,
    pub provider_symbol: Option<String>,
    pub exchange: Option<String>,
    pub mic_code: Option<String>,
    pub exchange_timezone: Option<String>,
    pub requested_as_of: String,
    pub requested_adjustment: RequestedAdjustment,
    pub price: PriceEvidence,
    pub split_events: Vec<RatioDate>,
    pub split_status: SplitEvidenceStatus,
    pub split_coverage: SplitCoverageClaim,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ParsedProviderPrice {
    pub provider: ProviderName,
    pub requested_symbol: String,
    pub provider_request_symbol: Option<String>,
    pub provider_symbol: Option<String>,
    pub exchange: Option<String>,
    pub mic_code: Option<String>,
    pub exchange_timezone: Option<String>,
    pub requested_as_of: String,
    pub requested_adjustment: RequestedAdjustment,
    pub price: PriceEvidence,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ParsedProviderSplits {
    pub provider: ProviderName,
    pub requested_symbol: String,
    pub provider_request_symbol: Option<String>,
    pub requested_as_of: String,
    pub split_events: Vec<RatioDate>,
    pub status: SplitEvidenceStatus,
    pub coverage: SplitCoverageClaim,
}
