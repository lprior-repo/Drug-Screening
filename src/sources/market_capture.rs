//! One-symbol, bounded multi-provider market evidence capture.
//!
//! This command path is separate from ordinary refresh. It records each
//! provider independently and never resolves disagreements by choosing one.

use std::collections::BTreeSet;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::{
    error::{Error, Result},
    market_evidence_store::{
        AdjustmentRequest, CloseDateValidation, CoverageState,
        CurrencyBasis as StoredCurrencyBasis, EvidenceConflict, EvidenceGap,
        MarketCapture as StoredMarketCapture, PriceBasis, PriceRow, ProviderCapture, ProviderState,
        RawEvidence, SplitRow,
    },
    model::{
        AttemptState, Dataset, FetchAttempt, Gap, Observation, PayloadRef, RawPayload,
        validate_date, validate_timestamp,
    },
    policy::Policy,
};

use super::{
    DurableRequestControl, MarketProvider,
    collect::Collector,
    eodhd, fmp,
    market_evidence::{
        AdjustmentBasis, CurrencyBasis, PriceEvidence, RatioDate, RequestedAdjustment,
        SplitEvidenceStatus, UnavailableReason,
    },
    transport::{Provider, Request, Service},
    twelve_data,
};

const MAX_CAPTURE_PROVIDERS: usize = 3;
const MAX_SYMBOL_BYTES: usize = 24;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum MarketRequestStatus {
    Captured { payload_hash: String },
    NotConfigured { detail: String },
    NotRequested { reason: String },
    Throttled { detail: String },
    Failed { code: String, detail: String },
    ParseFailed { detail: String },
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)] // Keeps the public tagged JSON shape flat for receipt consumers.
pub enum MarketPriceStatus {
    Observed {
        date: String,
        close: Decimal,
        currency: Option<String>,
        currency_basis: MarketCurrencyBasis,
        adjustment_basis: MarketAdjustmentBasis,
        /// This describes only the quote itself. It is not valuation eligibility.
        raw_usd_close_usable: bool,
        withheld_reason: Option<String>,
        provider_request_symbol: Option<String>,
        provider_symbol: Option<String>,
        exchange: Option<String>,
        mic_code: Option<String>,
        exchange_timezone: Option<String>,
        payload_hash: String,
        source: String,
        retrieved_at: String,
        json_pointer: String,
    },
    Unavailable {
        reason: String,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct MarketSplitEvent {
    pub date: String,
    pub numerator: Option<Decimal>,
    pub denominator: Option<Decimal>,
    pub share_multiplier: Option<Decimal>,
    pub payload_hash: String,
    pub source: String,
    pub retrieved_at: String,
    pub numerator_pointer: String,
    pub denominator_pointer: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct MarketSplitStatus {
    pub state: MarketSplitState,
    pub detail: Option<String>,
    pub requested_from: Option<String>,
    pub requested_through: String,
    /// None of these public API responses establishes complete split history.
    pub complete: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MarketCurrencyBasis {
    ProviderReported,
    ExplicitUsMarketSuffix,
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MarketAdjustmentBasis {
    RawRequested,
    RawProviderField,
    AdjustedRequested,
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MarketSplitState {
    EventsObserved,
    NoEventsObservedCoverageUnknown,
    Unavailable,
    ConflictingRows,
    InvalidRows,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct MarketProviderOutcome {
    pub provider: MarketProvider,
    pub price_request: MarketRequestStatus,
    pub price: MarketPriceStatus,
    pub price_payload: Option<PayloadRef>,
    pub split_request: MarketRequestStatus,
    pub splits: Vec<MarketSplitEvent>,
    pub split_status: MarketSplitStatus,
    pub split_payload: Option<PayloadRef>,
    pub gaps: Vec<EvidenceGap>,
}

#[derive(Clone, Debug)]
pub struct MarketCapture {
    pub symbol: String,
    pub from_date: String,
    pub as_of: String,
    pub captured_at: Option<String>,
    pub outcomes: Vec<MarketProviderOutcome>,
    pub payloads: Vec<RawPayload>,
    pub attempts: Vec<FetchAttempt>,
    pub gaps: Vec<Gap>,
}

impl MarketCapture {
    pub fn not_requested(
        symbol: &str,
        from_date: &str,
        as_of: &str,
        captured_at: &str,
        selection: &[MarketProvider],
        reason: &str,
    ) -> Result<Self> {
        validate_date(from_date)?;
        validate_date(as_of)?;
        validate_timestamp(captured_at)?;
        if from_date > as_of || selection.is_empty() || selection.len() > MAX_CAPTURE_PROVIDERS {
            return Err(Error::Invalid(
                "invalid not-requested market capture bounds".into(),
            ));
        }
        if reason.trim().is_empty() || reason.len() > 512 || reason.chars().any(char::is_control) {
            return Err(Error::Invalid(
                "invalid not-requested market capture reason".into(),
            ));
        }
        let mut seen = BTreeSet::new();
        let mut outcomes = Vec::new();
        for provider in selection {
            if !seen.insert(*provider) {
                return Err(Error::Invalid("duplicate market evidence provider".into()));
            }
            outcomes.push(MarketProviderOutcome {
                provider: *provider,
                price_request: MarketRequestStatus::NotRequested {
                    reason: reason.into(),
                },
                price: MarketPriceStatus::Unavailable {
                    reason: reason.into(),
                },
                price_payload: None,
                split_request: MarketRequestStatus::NotRequested {
                    reason: reason.into(),
                },
                splits: Vec::new(),
                split_status: MarketSplitStatus {
                    state: MarketSplitState::Unavailable,
                    detail: Some(reason.into()),
                    requested_from: Some(from_date.into()),
                    requested_through: as_of.into(),
                    complete: false,
                },
                split_payload: None,
                gaps: vec![EvidenceGap {
                    code: "not_requested".into(),
                    detail: reason.into(),
                }],
            });
        }
        Ok(Self {
            symbol: symbol.into(),
            from_date: from_date.into(),
            as_of: as_of.into(),
            captured_at: Some(captured_at.into()),
            outcomes,
            payloads: Vec::new(),
            attempts: Vec::new(),
            gaps: Vec::new(),
        })
    }

    pub fn into_stored_capture(self, captured_at: &str) -> Result<StoredMarketCapture> {
        let captured_at = self
            .captured_at
            .clone()
            .unwrap_or_else(|| captured_at.to_owned());
        validate_timestamp(&captured_at)?;
        let mut providers = Vec::new();
        providers
            .try_reserve(self.outcomes.len())
            .map_err(|_| Error::Limit("stored market provider allocation".into()))?;
        for outcome in self.outcomes {
            let raw_payloads = [
                outcome.price_payload.as_ref(),
                outcome.split_payload.as_ref(),
            ]
            .into_iter()
            .flatten()
            .filter_map(|reference| {
                self.payloads
                    .iter()
                    .find(|payload| payload.reference == *reference)
            })
            .map(|payload| RawEvidence {
                source: payload.reference.source.clone(),
                retrieved_at: payload.reference.retrieved_at.clone(),
                bytes: payload.bytes.clone(),
            })
            .collect::<Vec<_>>();
            let price_row = match &outcome.price {
                MarketPriceStatus::Observed {
                    date,
                    close,
                    currency,
                    currency_basis,
                    adjustment_basis,
                    raw_usd_close_usable,
                    provider_symbol,
                    exchange,
                    payload_hash,
                    json_pointer,
                    ..
                } => {
                    let (close, adjusted_close) = (Some(*close), None);
                    Some(PriceRow {
                        date: date.clone(),
                        request_symbol: self.symbol.clone(),
                        response_symbol: provider_symbol.clone(),
                        currency: currency.clone(),
                        currency_basis: stored_currency_basis(*currency_basis),
                        exchange: exchange.clone(),
                        basis: market_price_basis(*adjustment_basis),
                        adjustment_request: stored_adjustment_request(*adjustment_basis),
                        adjusted_close_basis: None,
                        volume_basis: PriceBasis::Unknown,
                        raw_usd_close_usable: *raw_usd_close_usable,
                        open: None,
                        high: None,
                        low: None,
                        close,
                        adjusted_close,
                        volume: None,
                        payload_sha256: payload_hash.clone(),
                        location: json_pointer.clone(),
                    })
                }
                MarketPriceStatus::Unavailable { .. } => None,
            };
            let prices = price_row.into_iter().collect::<Vec<_>>();
            let splits = outcome
                .splits
                .iter()
                .filter_map(|row| match (row.numerator, row.denominator) {
                    (Some(numerator), Some(denominator))
                        if numerator > Decimal::ZERO && denominator > Decimal::ZERO =>
                    {
                        Some(SplitRow {
                            date: row.date.clone(),
                            numerator,
                            denominator,
                            payload_sha256: row.payload_hash.clone(),
                            event_location: common_pointer(
                                &row.numerator_pointer,
                                &row.denominator_pointer,
                            ),
                            numerator_location: row.numerator_pointer.clone(),
                            denominator_location: row.denominator_pointer.clone(),
                        })
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            let close_date_validation = if matches!(
                (&outcome.price_request, &outcome.split_request),
                (
                    MarketRequestStatus::NotRequested { .. },
                    MarketRequestStatus::NotRequested { .. }
                )
            ) {
                CloseDateValidation::NotRequested {
                    reason: provider_detail(&outcome)
                        .unwrap_or_else(|| "market-data request was not made".into()),
                }
            } else {
                match &outcome.price {
                    MarketPriceStatus::Observed { date, .. } if date == &self.as_of => {
                        CloseDateValidation::Matched {
                            requested_date: self.as_of.clone(),
                            observed_date: date.clone(),
                        }
                    }
                    MarketPriceStatus::Observed { .. } => CloseDateValidation::Unavailable {
                        requested_date: self.as_of.clone(),
                        reason: "provider close did not match the requested date".into(),
                    },
                    MarketPriceStatus::Unavailable { reason } => CloseDateValidation::Unavailable {
                        requested_date: self.as_of.clone(),
                        reason: reason.clone(),
                    },
                }
            };
            let coverage = stored_coverage(&outcome, &self.from_date, &self.as_of);
            let mut gaps = outcome.gaps.clone();
            if let MarketPriceStatus::Unavailable { reason } = &outcome.price {
                gaps.push(EvidenceGap {
                    code: "price_unavailable".into(),
                    detail: reason.clone(),
                });
            }
            match outcome.split_status.state {
                MarketSplitState::ConflictingRows => gaps.push(EvidenceGap {
                    code: "conflicting_split_rows".into(),
                    detail: outcome
                        .split_status
                        .detail
                        .clone()
                        .unwrap_or_else(|| "conflicting split events withheld".into()),
                }),
                MarketSplitState::InvalidRows => gaps.push(EvidenceGap {
                    code: "invalid_split_rows".into(),
                    detail: outcome
                        .split_status
                        .detail
                        .clone()
                        .unwrap_or_else(|| "invalid split rows withheld".into()),
                }),
                _ => {}
            }
            let state = provider_state(&outcome);
            let detail = provider_detail(&outcome);
            let mut conflicts = Vec::new();
            if matches!(&outcome.price, MarketPriceStatus::Unavailable { reason } if reason.contains("Conflicting"))
            {
                conflicts.push(EvidenceConflict {
                    date: self.as_of.clone(),
                    field: "close".into(),
                    values: Vec::new(),
                    detail: "provider returned conflicting close rows for the requested date"
                        .into(),
                });
            }
            providers.push(ProviderCapture {
                provider: outcome.provider.id().into(),
                state,
                detail,
                close_date_validation,
                coverage,
                payloads: raw_payloads,
                prices,
                splits,
                gaps,
                conflicts,
            });
        }
        let requested_close_date = self.as_of.as_str();
        let observed_prices = providers
            .iter()
            .flat_map(|provider| {
                provider.prices.iter().filter_map(move |row| {
                    (row.date == requested_close_date)
                        .then(|| {
                            row.close
                                .map(|amount| (provider.provider.as_str(), row, amount))
                        })
                        .flatten()
                })
            })
            .collect::<Vec<_>>();
        let observed_values = observed_prices
            .iter()
            .map(|(provider, _, amount)| format!("{provider}: {amount}"))
            .collect::<BTreeSet<_>>();
        let amounts_differ = observed_prices.first().is_some_and(|(_, _, first)| {
            observed_prices.iter().any(|(_, _, amount)| amount != first)
        });
        if amounts_differ {
            let values = observed_values.into_iter().collect::<Vec<_>>();
            let same_display_cent = observed_prices.first().is_some_and(|(_, _, first)| {
                observed_prices
                    .iter()
                    .all(|(_, _, amount)| amount.round_dp(2) == first.round_dp(2))
            });
            let detail = if same_display_cent {
                "providers reported different exact close amounts that round to the same cent; source currency and adjustment bases remain separate, so this is not an economic price comparison".to_owned()
            } else {
                "providers reported different exact close amounts, including a cent-level difference; source currency and adjustment bases remain separate, so this is not an economic price comparison".to_owned()
            };
            for provider in &mut providers {
                if provider
                    .prices
                    .iter()
                    .any(|row| row.date == self.as_of && row.close.is_some())
                {
                    provider.conflicts.push(EvidenceConflict {
                        date: self.as_of.clone(),
                        field: "reported_close".into(),
                        values: values.clone(),
                        detail: detail.clone(),
                    });
                }
            }
        }
        let split_values_by_date = providers
            .iter()
            .flat_map(|provider| {
                provider.splits.iter().map(move |split| {
                    (
                        split.date.clone(),
                        provider.provider.clone(),
                        split.numerator,
                        split.denominator,
                    )
                })
            })
            .fold(
                std::collections::BTreeMap::<String, Vec<(String, Decimal, Decimal)>>::new(),
                |mut grouped, row| {
                    grouped
                        .entry(row.0)
                        .or_default()
                        .push((row.1, row.2, row.3));
                    grouped
                },
            );
        for (date, rows) in split_values_by_date {
            let (ratios_differ, indeterminate) = compare_split_ratios(&rows);
            if ratios_differ || indeterminate {
                let values = rows
                    .iter()
                    .map(|(provider, numerator, denominator)| {
                        format!("{provider}: {numerator}/{denominator}")
                    })
                    .collect::<Vec<_>>();
                for provider in &mut providers {
                    if provider.splits.iter().any(|split| split.date == date) {
                        provider.conflicts.push(EvidenceConflict {
                            date: date.clone(),
                            field: "split_ratio".into(),
                            values: values.clone(),
                            detail: if indeterminate {
                                "split ratios for the same event date could not be compared without overflow; neither ratio is selected".into()
                            } else {
                                "providers reported different split ratios for the same event date; neither ratio is selected".into()
                            },
                        });
                    }
                }
            }
        }
        Ok(StoredMarketCapture {
            symbol: self.symbol,
            from_date: self.from_date,
            as_of: self.as_of,
            captured_at,
            providers,
        })
    }
}

/// Capture one US equity against the explicitly selected providers. Default
/// CLI selection is all three providers. Each provider gets at most one price
/// and one split request, with a durable rate-limit reservation before send.
#[allow(clippy::too_many_arguments)] // The parameters are the explicit CLI request and durable control.
pub fn acquire_market_evidence(
    policy: &Policy,
    selection: &[MarketProvider],
    symbol: &str,
    from_date: &str,
    as_of: &str,
    captured_at: &str,
    allow_demo: bool,
    control: &mut dyn DurableRequestControl,
) -> Result<MarketCapture> {
    validate_date(from_date)?;
    validate_date(as_of)?;
    validate_timestamp(captured_at)?;
    if from_date > as_of || selection.is_empty() || selection.len() > MAX_CAPTURE_PROVIDERS {
        return Err(Error::Invalid(
            "invalid market evidence provider/date bounds".into(),
        ));
    }
    let symbol = validate_market_symbol(symbol)?;
    let selected = selection.iter().copied().collect::<BTreeSet<_>>();
    if selected.len() != selection.len() {
        return Err(Error::Invalid("duplicate market evidence provider".into()));
    }

    let mut provider = Provider::live_market_evidence(policy, selection, allow_demo);
    // The roster request budget counts each provider's price and split
    // request. Do not retry this isolated evidence path: a failed attempt is
    // retained as a gap, which keeps the per-symbol bound exact.
    let mut collector = Collector::new(1, None);
    let mut outcomes = Vec::new();
    outcomes
        .try_reserve(selection.len())
        .map_err(|_| Error::Limit("market provider outcome allocation".into()))?;
    for market_provider in selection {
        outcomes.push(acquire_one_provider(
            *market_provider,
            &symbol,
            from_date,
            as_of,
            &mut provider,
            &mut collector,
            control,
        )?);
    }
    Ok(MarketCapture {
        symbol,
        from_date: from_date.to_owned(),
        as_of: as_of.to_owned(),
        captured_at: Some(captured_at.into()),
        outcomes,
        payloads: collector.payloads,
        attempts: collector.attempts,
        gaps: collector.gaps,
    })
}

fn acquire_one_provider(
    market_provider: MarketProvider,
    symbol: &str,
    from_date: &str,
    as_of: &str,
    provider: &mut Provider,
    collector: &mut Collector,
    control: &mut dyn DurableRequestControl,
) -> Result<MarketProviderOutcome> {
    let first_gap = collector.gaps.len();
    let service = match market_provider {
        MarketProvider::Fmp => Service::Fmp,
        MarketProvider::TwelveData => Service::TwelveData,
        MarketProvider::Eodhd => Service::Eodhd,
    };
    let price_request = request_for(service, Dataset::Prices, symbol, as_of, as_of)?;
    let mut price_fetch = fetch_and_clone(provider, collector, control, &price_request)?;
    let price_status = parse_price_for_provider(
        market_provider,
        price_fetch.payload.as_ref(),
        &mut price_fetch.status,
        symbol,
        from_date,
        as_of,
        collector,
    )?;
    let split_request = request_for(service, Dataset::Splits, symbol, from_date, as_of)?;
    let mut split_fetch = fetch_and_clone(provider, collector, control, &split_request)?;
    let (splits, split_status_row) = parse_splits_for_provider(
        market_provider,
        split_fetch.payload.as_ref(),
        &mut split_fetch.status,
        symbol,
        from_date,
        as_of,
        collector,
    )?;
    Ok(MarketProviderOutcome {
        provider: market_provider,
        price_request: price_fetch.status,
        price: price_status,
        price_payload: price_fetch.payload.map(|payload| payload.reference),
        split_request: split_fetch.status,
        splits,
        split_status: split_status_row,
        split_payload: split_fetch.payload.map(|payload| payload.reference),
        gaps: collector
            .gaps
            .get(first_gap..)
            .ok_or_else(|| Error::Integrity("market provider gap range absent".into()))?
            .iter()
            .map(stored_market_gap)
            .collect(),
    })
}

fn stored_market_gap(gap: &Gap) -> EvidenceGap {
    EvidenceGap {
        code: gap.code.clone(),
        // The evidence-gap index key is `(provider, code, detail)`. Preserve
        // dataset identity so equal price/split failures both survive.
        detail: format!("[{}] {}", market_dataset_name(&gap.dataset), gap.detail),
    }
}

fn market_dataset_name(dataset: &Dataset) -> &'static str {
    match dataset {
        Dataset::Prices => "prices",
        Dataset::Splits => "splits",
        _ => "market",
    }
}

struct FetchResult {
    status: MarketRequestStatus,
    payload: Option<RawPayload>,
}

fn fetch_and_clone(
    provider: &mut Provider,
    collector: &mut Collector,
    control: &mut dyn DurableRequestControl,
    request: &Request,
) -> Result<FetchResult> {
    let first_attempt = collector.attempts.len();
    let index = collector.fetch_controlled(provider, request, control)?;
    let Some(index) = index else {
        let attempt = collector
            .attempts
            .get(first_attempt)
            .ok_or_else(|| Error::Integrity("provider request produced no attempt".into()))?;
        let status = match attempt.state {
            AttemptState::NotConfigured => MarketRequestStatus::NotConfigured {
                detail: attempt.detail.clone(),
            },
            AttemptState::Failed if attempt.detail.contains("cooldown") => {
                MarketRequestStatus::Throttled {
                    detail: attempt.detail.clone(),
                }
            }
            AttemptState::Failed => {
                let gap =
                    collector.gaps.iter().rev().find(|gap| {
                        gap.dataset == request.dataset && gap.subject == request.subject
                    });
                if gap.is_some_and(|gap| {
                    matches!(gap.code.as_str(), "rate_limited" | "provider_throttled")
                }) {
                    MarketRequestStatus::Throttled {
                        detail: attempt.detail.clone(),
                    }
                } else {
                    MarketRequestStatus::Failed {
                        code: gap
                            .map_or("provider_failure", |gap| gap.code.as_str())
                            .into(),
                        detail: attempt.detail.clone(),
                    }
                }
            }
            AttemptState::Success => {
                return Err(Error::Integrity(
                    "provider returned success without payload".into(),
                ));
            }
        };
        return Ok(FetchResult {
            status,
            payload: None,
        });
    };
    let payload = collector.payload(index)?.clone();
    Ok(FetchResult {
        status: MarketRequestStatus::Captured {
            payload_hash: payload.reference.hash.clone(),
        },
        payload: Some(payload),
    })
}

fn wire_symbol(service: Service, symbol: &str) -> String {
    match service {
        Service::TwelveData => symbol.replace(['-', '/'], "."),
        Service::Fmp | Service::Eodhd => symbol.replace(['.', '/'], "-"),
        _ => symbol.to_owned(),
    }
}

fn request_for(
    service: Service,
    dataset: Dataset,
    symbol: &str,
    from_date: &str,
    as_of: &str,
) -> Result<Request> {
    let wire = wire_symbol(service, symbol);
    let (endpoint, query) = match (service, &dataset) {
        (Service::Fmp, Dataset::Prices) => (
            "historical-price-eod/non-split-adjusted".to_owned(),
            vec![
                ("symbol", wire),
                ("from", from_date.to_owned()),
                ("to", as_of.to_owned()),
            ],
        ),
        (Service::Fmp, Dataset::Splits) => (
            "splits".to_owned(),
            vec![
                ("symbol", wire),
                ("from", from_date.to_owned()),
                ("to", as_of.to_owned()),
            ],
        ),
        (Service::TwelveData, Dataset::Prices) => (
            "time_series".to_owned(),
            vec![
                ("symbol", wire),
                ("interval", "1day".into()),
                ("start_date", as_of.to_owned()),
                // Twelve Data treats the upper daily-series bound as
                // exclusive in this response shape. The parser still selects
                // only the requested as-of date from the returned rows.
                ("end_date", next_calendar_day(as_of)?),
                ("adjust", "none".into()),
            ],
        ),
        (Service::TwelveData, Dataset::Splits) => (
            "splits".to_owned(),
            vec![
                ("symbol", wire),
                ("start_date", from_date.to_owned()),
                // Like daily prices, the splits endpoint uses an exclusive
                // upper bound. The parser filters every event after as_of.
                ("end_date", next_calendar_day(as_of)?),
            ],
        ),
        (Service::Eodhd, Dataset::Prices) => (
            format!("eod/{wire}.US"),
            vec![
                ("from", as_of.to_owned()),
                ("to", as_of.to_owned()),
                ("period", "d".into()),
                ("fmt", "json".into()),
            ],
        ),
        (Service::Eodhd, Dataset::Splits) => (
            format!("splits/{wire}.US"),
            vec![
                ("from", from_date.to_owned()),
                ("to", as_of.to_owned()),
                ("fmt", "json".into()),
            ],
        ),
        _ => {
            return Err(Error::Invalid(
                "unsupported market evidence endpoint".into(),
            ));
        }
    };
    Ok(Request {
        dataset,
        subject: Some(symbol.to_owned()),
        service,
        endpoint,
        query,
    })
}

fn next_calendar_day(date: &str) -> Result<String> {
    let format = time::format_description::parse_borrowed::<2>("[year]-[month]-[day]")
        .map_err(|_| Error::Invalid("market date format".into()))?;
    time::Date::parse(date, &format)
        .map_err(|_| Error::Invalid("market date".into()))?
        .next_day()
        .ok_or_else(|| Error::Invalid("market date upper bound overflow".into()))?
        .format(&format)
        .map_err(|_| Error::Invalid("market date formatting".into()))
}

fn parse_price_for_provider(
    provider: MarketProvider,
    payload: Option<&RawPayload>,
    request_status: &mut MarketRequestStatus,
    symbol: &str,
    from_date: &str,
    as_of: &str,
    collector: &mut Collector,
) -> Result<MarketPriceStatus> {
    let Some(payload) = payload else {
        return Ok(MarketPriceStatus::Unavailable {
            reason: "price response was not captured".into(),
        });
    };
    match provider {
        MarketProvider::Fmp => {
            let parsed = fmp::price(payload, symbol, None, as_of, &mut collector.gaps);
            match parsed {
                Ok((observation, date)) => Ok(exact_price_row(
                    fmp_price_row(&observation, date, payload, symbol),
                    as_of,
                )),
                Err(error) => {
                    let detail = error.to_string();
                    *request_status = MarketRequestStatus::ParseFailed {
                        detail: detail.clone(),
                    };
                    collector.parse_gap(
                        &request_for(Service::Fmp, Dataset::Prices, symbol, from_date, as_of)?,
                        &error,
                    )?;
                    Ok(MarketPriceStatus::Unavailable { reason: detail })
                }
            }
        }
        MarketProvider::TwelveData => {
            let parsed = twelve_data::parse_price(payload, symbol, as_of, RequestedAdjustment::Raw);
            match parsed {
                Ok(parsed) => Ok(exact_price_row(price_row(&parsed)?, as_of)),
                Err(error) => {
                    let detail = error.to_string();
                    *request_status = MarketRequestStatus::ParseFailed {
                        detail: detail.clone(),
                    };
                    collector.parse_gap(
                        &request_for(
                            Service::TwelveData,
                            Dataset::Prices,
                            symbol,
                            from_date,
                            as_of,
                        )?,
                        &error,
                    )?;
                    Ok(MarketPriceStatus::Unavailable { reason: detail })
                }
            }
        }
        MarketProvider::Eodhd => {
            let provider_symbol = format!("{symbol}.US");
            let parsed =
                eodhd::parse_price(payload, &provider_symbol, as_of, RequestedAdjustment::Raw);
            match parsed {
                Ok(parsed) => Ok(exact_price_row(price_row(&parsed)?, as_of)),
                Err(error) => {
                    let detail = error.to_string();
                    *request_status = MarketRequestStatus::ParseFailed {
                        detail: detail.clone(),
                    };
                    collector.parse_gap(
                        &request_for(Service::Eodhd, Dataset::Prices, symbol, from_date, as_of)?,
                        &error,
                    )?;
                    Ok(MarketPriceStatus::Unavailable { reason: detail })
                }
            }
        }
    }
}

fn parse_splits_for_provider(
    provider: MarketProvider,
    payload: Option<&RawPayload>,
    request_status: &mut MarketRequestStatus,
    symbol: &str,
    from_date: &str,
    as_of: &str,
    collector: &mut Collector,
) -> Result<(Vec<MarketSplitEvent>, MarketSplitStatus)> {
    let Some(payload) = payload else {
        return Ok((
            Vec::new(),
            MarketSplitStatus {
                state: MarketSplitState::Unavailable,
                detail: Some("split response was not captured".into()),
                requested_from: Some(from_date.into()),
                requested_through: as_of.into(),
                complete: false,
            },
        ));
    };
    match provider {
        MarketProvider::Fmp => {
            let parsed = fmp::splits(payload, symbol, as_of, &mut collector.gaps);
            match parsed {
                Ok(rows) => {
                    let (events, invalid_rows) = fmp_split_rows(rows, from_date, as_of)?;
                    let status = if invalid_rows > 0 {
                        MarketSplitState::InvalidRows
                    } else if events.is_empty() {
                        MarketSplitState::NoEventsObservedCoverageUnknown
                    } else {
                        MarketSplitState::EventsObserved
                    };
                    let detail = if invalid_rows > 0 {
                        format!(
                            "{invalid_rows} FMP split rows had missing or invalid ratio components; response does not establish complete split history"
                        )
                    } else {
                        "FMP response does not establish complete split history".into()
                    };
                    Ok((
                        events,
                        MarketSplitStatus {
                            state: status,
                            detail: Some(detail),
                            requested_from: Some(from_date.into()),
                            requested_through: as_of.into(),
                            complete: false,
                        },
                    ))
                }
                Err(error) => {
                    let detail = error.to_string();
                    *request_status = MarketRequestStatus::ParseFailed {
                        detail: detail.clone(),
                    };
                    collector.parse_gap(
                        &request_for(Service::Fmp, Dataset::Splits, symbol, from_date, as_of)?,
                        &error,
                    )?;
                    Ok((
                        Vec::new(),
                        MarketSplitStatus {
                            state: MarketSplitState::Unavailable,
                            detail: Some(detail),
                            requested_from: Some(from_date.into()),
                            requested_through: as_of.into(),
                            complete: false,
                        },
                    ))
                }
            }
        }
        MarketProvider::TwelveData => {
            let parsed = twelve_data::parse_splits(payload, symbol, as_of, Some(from_date));
            match parsed {
                Ok(parsed) => Ok((
                    ratio_rows(parsed.split_events),
                    split_status(&parsed.status, &parsed.coverage),
                )),
                Err(error) => {
                    let detail = error.to_string();
                    *request_status = MarketRequestStatus::ParseFailed {
                        detail: detail.clone(),
                    };
                    collector.parse_gap(
                        &request_for(
                            Service::TwelveData,
                            Dataset::Splits,
                            symbol,
                            from_date,
                            as_of,
                        )?,
                        &error,
                    )?;
                    Ok((
                        Vec::new(),
                        MarketSplitStatus {
                            state: MarketSplitState::Unavailable,
                            detail: Some(detail),
                            requested_from: Some(from_date.into()),
                            requested_through: as_of.into(),
                            complete: false,
                        },
                    ))
                }
            }
        }
        MarketProvider::Eodhd => {
            let provider_symbol = format!("{symbol}.US");
            let parsed = eodhd::parse_splits(payload, &provider_symbol, as_of, Some(from_date));
            match parsed {
                Ok(parsed) => Ok((
                    ratio_rows(parsed.split_events),
                    split_status(&parsed.status, &parsed.coverage),
                )),
                Err(error) => {
                    let detail = error.to_string();
                    *request_status = MarketRequestStatus::ParseFailed {
                        detail: detail.clone(),
                    };
                    collector.parse_gap(
                        &request_for(Service::Eodhd, Dataset::Splits, symbol, from_date, as_of)?,
                        &error,
                    )?;
                    Ok((
                        Vec::new(),
                        MarketSplitStatus {
                            state: MarketSplitState::Unavailable,
                            detail: Some(detail),
                            requested_from: Some(from_date.into()),
                            requested_through: as_of.into(),
                            complete: false,
                        },
                    ))
                }
            }
        }
    }
}

fn validate_market_symbol(symbol: &str) -> Result<String> {
    let normalized = symbol.trim().to_ascii_uppercase();
    if normalized.is_empty()
        || normalized.len() > MAX_SYMBOL_BYTES
        || !normalized.bytes().all(|byte| {
            byte.is_ascii_uppercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'-')
        })
    {
        return Err(Error::Invalid("invalid US market-data symbol".into()));
    }
    Ok(normalized)
}

fn price_row(parsed: &super::market_evidence::ParsedProviderPrice) -> Result<MarketPriceStatus> {
    match &parsed.price {
        PriceEvidence::Observed(raw) => Ok(MarketPriceStatus::Observed {
            date: raw.date.clone(),
            close: raw.close,
            currency: raw.currency.clone(),
            currency_basis: market_currency_basis(raw.currency_basis),
            adjustment_basis: market_adjustment_basis(raw.adjustment),
            raw_usd_close_usable: raw.raw_usd_close_usable,
            withheld_reason: raw
                .withheld_reason
                .as_ref()
                .map(|reason| format!("{reason:?}")),
            provider_request_symbol: parsed.provider_request_symbol.clone(),
            provider_symbol: parsed.provider_symbol.clone(),
            exchange: parsed.exchange.clone(),
            mic_code: parsed.mic_code.clone(),
            exchange_timezone: parsed.exchange_timezone.clone(),
            payload_hash: raw.response_hash.clone(),
            source: raw.response_source.clone(),
            retrieved_at: raw.retrieved_at.clone(),
            json_pointer: raw.json_pointer.clone(),
        }),
        PriceEvidence::Unavailable(reason) => Ok(MarketPriceStatus::Unavailable {
            reason: format!("{reason:?}"),
        }),
    }
}

fn exact_price_row(row: MarketPriceStatus, as_of: &str) -> MarketPriceStatus {
    match row {
        MarketPriceStatus::Observed { date, .. } if date != as_of => {
            MarketPriceStatus::Unavailable {
                reason: format!("no exact closing price for requested date {as_of}"),
            }
        }
        other => other,
    }
}

fn fmp_price_row(
    observation: &Observation,
    date: Option<String>,
    payload: &RawPayload,
    symbol: &str,
) -> MarketPriceStatus {
    let Some(date) = date else {
        return MarketPriceStatus::Unavailable {
            reason: "FMP returned no close on or before as_of".into(),
        };
    };
    match observation {
        Observation::Value { amount, provenance } if *amount > Decimal::ZERO => {
            MarketPriceStatus::Observed {
                date,
                close: *amount,
                currency: None,
                currency_basis: MarketCurrencyBasis::Unknown,
                adjustment_basis: MarketAdjustmentBasis::RawProviderField,
                raw_usd_close_usable: false,
                withheld_reason: Some("FMP daily response does not report currency".into()),
                provider_request_symbol: Some(symbol.into()),
                provider_symbol: Some(symbol.into()),
                exchange: None,
                mic_code: None,
                exchange_timezone: None,
                payload_hash: payload.reference.hash.clone(),
                source: payload.reference.source.clone(),
                retrieved_at: payload.reference.retrieved_at.clone(),
                json_pointer: provenance.location.clone(),
            }
        }
        Observation::Value { .. } => MarketPriceStatus::Unavailable {
            reason: "FMP close is non-positive".into(),
        },
        Observation::Missing { reason } | Observation::NotApplicable { reason } => {
            MarketPriceStatus::Unavailable {
                reason: reason.clone(),
            }
        }
    }
}

fn ratio_rows(rows: Vec<RatioDate>) -> Vec<MarketSplitEvent> {
    rows.into_iter()
        .map(|row| MarketSplitEvent {
            date: row.date,
            numerator: Some(row.numerator),
            denominator: Some(row.denominator),
            share_multiplier: Some(row.share_multiplier),
            payload_hash: row.response_hash,
            source: row.response_source,
            retrieved_at: row.retrieved_at,
            numerator_pointer: row.numerator_pointer,
            denominator_pointer: row.denominator_pointer,
        })
        .collect()
}

fn split_status(
    status: &SplitEvidenceStatus,
    coverage: &super::market_evidence::SplitCoverageClaim,
) -> MarketSplitStatus {
    MarketSplitStatus {
        state: match status {
            SplitEvidenceStatus::EventsObserved => MarketSplitState::EventsObserved,
            SplitEvidenceStatus::NoEventsObservedCoverageUnknown => {
                MarketSplitState::NoEventsObservedCoverageUnknown
            }
            SplitEvidenceStatus::Unavailable(UnavailableReason::InvalidSplitRow) => {
                MarketSplitState::InvalidRows
            }
            SplitEvidenceStatus::Unavailable(_) => MarketSplitState::Unavailable,
            SplitEvidenceStatus::ConflictingRows => MarketSplitState::ConflictingRows,
        },
        detail: Some(coverage.reason.clone()),
        requested_from: coverage.requested_from.clone(),
        requested_through: coverage.requested_through.clone(),
        complete: false,
    }
}

fn market_currency_basis(basis: CurrencyBasis) -> MarketCurrencyBasis {
    match basis {
        CurrencyBasis::ProviderReported => MarketCurrencyBasis::ProviderReported,
        CurrencyBasis::ExplicitUsMarketSuffix => MarketCurrencyBasis::ExplicitUsMarketSuffix,
        CurrencyBasis::Unknown => MarketCurrencyBasis::Unknown,
    }
}

fn market_adjustment_basis(basis: AdjustmentBasis) -> MarketAdjustmentBasis {
    match basis {
        AdjustmentBasis::RawRequested => MarketAdjustmentBasis::RawRequested,
        AdjustmentBasis::RawProviderField => MarketAdjustmentBasis::RawProviderField,
        AdjustmentBasis::AdjustedRequested => MarketAdjustmentBasis::AdjustedRequested,
    }
}

fn market_price_basis(basis: MarketAdjustmentBasis) -> PriceBasis {
    match basis {
        MarketAdjustmentBasis::RawRequested => PriceBasis::Raw,
        // These provider routes document their selected fields as
        // non-split-adjusted closes. Currency remains a separate check for
        // raw USD usability, especially for FMP which does not report it.
        MarketAdjustmentBasis::RawProviderField => PriceBasis::Raw,
        MarketAdjustmentBasis::AdjustedRequested | MarketAdjustmentBasis::Unknown => {
            PriceBasis::Unknown
        }
    }
}

fn stored_currency_basis(basis: MarketCurrencyBasis) -> StoredCurrencyBasis {
    match basis {
        MarketCurrencyBasis::ProviderReported => StoredCurrencyBasis::ProviderReported,
        MarketCurrencyBasis::ExplicitUsMarketSuffix => StoredCurrencyBasis::ExplicitUsMarketSuffix,
        MarketCurrencyBasis::Unknown => StoredCurrencyBasis::Unknown,
    }
}

fn stored_adjustment_request(basis: MarketAdjustmentBasis) -> AdjustmentRequest {
    match basis {
        MarketAdjustmentBasis::RawRequested => AdjustmentRequest::RawRequested,
        MarketAdjustmentBasis::RawProviderField => AdjustmentRequest::RawProviderField,
        MarketAdjustmentBasis::AdjustedRequested => AdjustmentRequest::AdjustedRequested,
        MarketAdjustmentBasis::Unknown => AdjustmentRequest::Unknown,
    }
}

fn common_pointer(left: &str, right: &str) -> String {
    match (left.rsplit_once('/'), right.rsplit_once('/')) {
        (Some((left_parent, _)), Some((right_parent, _))) if left_parent == right_parent => {
            left_parent.into()
        }
        _ => left.into(),
    }
}

fn compare_split_ratios(rows: &[(String, Decimal, Decimal)]) -> (bool, bool) {
    let Some((_, first_numerator, first_denominator)) = rows.first() else {
        return (false, false);
    };
    rows.iter().fold(
        (false, false),
        |(different, indeterminate), (_, numerator, denominator)| match (
            numerator.checked_mul(*first_denominator),
            first_numerator.checked_mul(*denominator),
        ) {
            (Some(left), Some(right)) => (different || left != right, indeterminate),
            _ => (different, true),
        },
    )
}

fn stored_coverage(outcome: &MarketProviderOutcome, from_date: &str, as_of: &str) -> CoverageState {
    if matches!(
        (&outcome.price_request, &outcome.split_request),
        (
            MarketRequestStatus::NotRequested { .. },
            MarketRequestStatus::NotRequested { .. }
        )
    ) {
        return CoverageState::Unknown {
            reason: "no market request was made for this roster row".into(),
        };
    }
    let reason =
        outcome.split_status.detail.clone().unwrap_or_else(|| {
            "split event history completeness is not attested by provider".into()
        });
    match outcome.split_status.state {
        MarketSplitState::EventsObserved => CoverageState::Partial {
            from_date: Some(from_date.into()),
            through_date: Some(as_of.into()),
            reason,
        },
        MarketSplitState::NoEventsObservedCoverageUnknown => CoverageState::Unknown {
            reason:
                "provider returned no split rows; this does not establish that no split occurred"
                    .into(),
        },
        MarketSplitState::ConflictingRows | MarketSplitState::InvalidRows => {
            CoverageState::Unknown { reason }
        }
        MarketSplitState::Unavailable => CoverageState::Unavailable { reason },
    }
}

fn request_throttled(status: &MarketRequestStatus) -> bool {
    matches!(status, MarketRequestStatus::Throttled { .. })
}

fn request_not_configured(status: &MarketRequestStatus) -> bool {
    matches!(status, MarketRequestStatus::NotConfigured { .. })
}

fn request_failed(status: &MarketRequestStatus) -> bool {
    matches!(
        status,
        MarketRequestStatus::Failed { .. } | MarketRequestStatus::ParseFailed { .. }
    )
}

fn provider_state(outcome: &MarketProviderOutcome) -> ProviderState {
    if request_throttled(&outcome.price_request) || request_throttled(&outcome.split_request) {
        ProviderState::Throttled
    } else if request_failed(&outcome.price_request) || request_failed(&outcome.split_request) {
        ProviderState::Error
    } else if request_not_configured(&outcome.price_request)
        && request_not_configured(&outcome.split_request)
    {
        ProviderState::NotConfigured
    } else if matches!(
        &outcome.price_request,
        MarketRequestStatus::NotRequested { .. }
    ) && matches!(
        &outcome.split_request,
        MarketRequestStatus::NotRequested { .. }
    ) {
        ProviderState::Skipped
    } else if matches!(&outcome.price, MarketPriceStatus::Observed { .. }) {
        ProviderState::Success
    } else {
        ProviderState::Unavailable
    }
}

fn provider_detail(outcome: &MarketProviderOutcome) -> Option<String> {
    let mut details = Vec::new();
    if let MarketPriceStatus::Unavailable { reason } = &outcome.price {
        details.push(format!("price: {reason}"));
    }
    if let Some(reason) = &outcome.split_status.detail
        && outcome.split_status.state != MarketSplitState::EventsObserved
    {
        details.push(format!("splits: {reason}"));
    }
    for status in [&outcome.price_request, &outcome.split_request] {
        match status {
            MarketRequestStatus::NotConfigured { detail }
            | MarketRequestStatus::NotRequested { reason: detail }
            | MarketRequestStatus::Throttled { detail }
            | MarketRequestStatus::ParseFailed { detail } => details.push(detail.clone()),
            MarketRequestStatus::Failed { detail, .. } => details.push(detail.clone()),
            MarketRequestStatus::Captured { .. } => {}
        }
    }
    (!details.is_empty()).then(|| details.join("; "))
}

fn fmp_split_rows(
    rows: Vec<crate::model::Split>,
    from_date: &str,
    as_of: &str,
) -> Result<(Vec<MarketSplitEvent>, usize)> {
    let mut events = Vec::new();
    let mut invalid_rows = 0_usize;
    for row in rows {
        if row.date.as_str() < from_date || row.date.as_str() > as_of {
            continue;
        }
        let (
            Observation::Value {
                amount: numerator,
                provenance: n_provenance,
            },
            Observation::Value {
                amount: denominator,
                provenance: d_provenance,
            },
        ) = (&row.numerator, &row.denominator)
        else {
            invalid_rows = invalid_rows
                .checked_add(1)
                .ok_or_else(|| Error::Limit("invalid split-row count".into()))?;
            continue;
        };
        if *numerator <= Decimal::ZERO || *denominator <= Decimal::ZERO {
            invalid_rows = invalid_rows
                .checked_add(1)
                .ok_or_else(|| Error::Limit("invalid split-row count".into()))?;
            continue;
        }
        let Some(share_multiplier) = numerator.checked_div(*denominator) else {
            invalid_rows = invalid_rows
                .checked_add(1)
                .ok_or_else(|| Error::Limit("invalid split-row count".into()))?;
            continue;
        };
        events.push(MarketSplitEvent {
            date: row.date,
            numerator: Some(*numerator),
            denominator: Some(*denominator),
            share_multiplier: Some(share_multiplier),
            payload_hash: n_provenance.payload_hash.clone(),
            source: n_provenance.source.clone(),
            retrieved_at: n_provenance.retrieved_at.clone(),
            numerator_pointer: n_provenance.location.clone(),
            denominator_pointer: d_provenance.location.clone(),
        });
    }
    Ok((events, invalid_rows))
}

#[cfg(test)]
mod tests {
    use super::{
        MarketAdjustmentBasis, MarketPriceStatus, compare_split_ratios, fmp_price_row,
        market_price_basis, request_for, stored_adjustment_request, stored_market_gap,
        validate_market_symbol,
    };
    use crate::{
        model::{Dataset, Observation, Provenance, RawPayload},
        sources::transport::Service,
    };
    use rust_decimal::Decimal;

    #[test]
    fn query_bounds_are_explicit_and_raw() -> Result<(), Box<dyn std::error::Error>> {
        let td = request_for(
            Service::TwelveData,
            Dataset::Prices,
            "AAPL",
            "2026-12-07",
            "2026-12-07",
        )?;
        assert!(
            td.query
                .iter()
                .any(|(key, value)| *key == "adjust" && value == "none")
        );
        assert!(
            td.query
                .iter()
                .any(|(key, value)| *key == "start_date" && value == "2026-12-07")
        );
        assert!(
            td.query
                .iter()
                .any(|(key, value)| *key == "end_date" && value == "2026-12-08")
        );
        assert!(
            !td.query
                .iter()
                .any(|(key, _)| matches!(*key, "outputsize" | "order"))
        );
        let td_month_boundary = request_for(
            Service::TwelveData,
            Dataset::Prices,
            "AAPL",
            "2020-08-31",
            "2020-08-31",
        )?;
        assert!(
            td_month_boundary
                .query
                .iter()
                .any(|(key, value)| *key == "end_date" && value == "2020-09-01")
        );
        let td_year_boundary = request_for(
            Service::TwelveData,
            Dataset::Prices,
            "AAPL",
            "2026-12-31",
            "2026-12-31",
        )?;
        assert!(
            td_year_boundary
                .query
                .iter()
                .any(|(key, value)| *key == "end_date" && value == "2027-01-01")
        );
        let td_splits = request_for(
            Service::TwelveData,
            Dataset::Splits,
            "AAPL",
            "2014-08-28",
            "2026-12-07",
        )?;
        assert!(
            td_splits
                .query
                .iter()
                .any(|(key, value)| *key == "start_date" && value == "2014-08-28")
        );
        assert!(
            td_splits
                .query
                .iter()
                .any(|(key, value)| *key == "end_date" && value == "2026-12-08")
        );
        let eodhd = request_for(
            Service::Eodhd,
            Dataset::Prices,
            "AAPL",
            "2026-12-07",
            "2026-12-07",
        )?;
        assert_eq!(eodhd.endpoint, "eod/AAPL.US");
        assert!(
            eodhd
                .query
                .iter()
                .any(|(key, value)| *key == "from" && value == "2026-12-07")
        );
        let fmp = request_for(
            Service::Fmp,
            Dataset::Prices,
            "AAPL",
            "2026-12-07",
            "2026-12-07",
        )?;
        assert!(
            fmp.query
                .iter()
                .any(|(key, value)| *key == "from" && value == "2026-12-07")
        );
        Ok(())
    }

    #[test]
    fn same_credential_failure_remains_dataset_qualified() {
        let price = stored_market_gap(&crate::model::Gap {
            subject: Some("O".into()),
            dataset: Dataset::Prices,
            code: "missing_credential".into(),
            detail: "EODHD_API_KEY is missing; no request sent".into(),
        });
        let splits = stored_market_gap(&crate::model::Gap {
            subject: Some("O".into()),
            dataset: Dataset::Splits,
            code: "missing_credential".into(),
            detail: "EODHD_API_KEY is missing; no request sent".into(),
        });
        assert_eq!(price.code, splits.code);
        assert_ne!(price.detail, splits.detail);
        assert!(price.detail.starts_with("[prices]"));
        assert!(splits.detail.starts_with("[splits]"));
    }

    #[test]
    fn ticker_shape_is_bounded_and_normalized() -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(validate_market_symbol(" aapl ")?, "AAPL");
        assert!(validate_market_symbol("AAPL?api_token=secret").is_err());
        Ok(())
    }

    #[test]
    fn non_split_adjusted_provider_field_keeps_price_basis_separate_from_currency() {
        assert_eq!(
            market_price_basis(MarketAdjustmentBasis::RawProviderField),
            crate::market_evidence_store::PriceBasis::Raw
        );
        assert_eq!(
            stored_adjustment_request(MarketAdjustmentBasis::RawProviderField),
            crate::market_evidence_store::AdjustmentRequest::RawProviderField
        );
    }

    #[test]
    fn fmp_non_split_adjusted_close_is_not_usd_eligible_without_currency()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let payload = RawPayload::new(
            "fmp/historical-price-eod/non-split-adjusted",
            Dataset::Prices,
            Some("AAPL".into()),
            "2026-12-07T18:00:00Z",
            b"[]".to_vec(),
        )?;
        let observation = Observation::Value {
            amount: Decimal::new(49924, 2),
            provenance: Provenance {
                payload_hash: payload.reference.hash.clone(),
                source: payload.reference.source.clone(),
                location: "/0/adjClose".into(),
                fiscal_period: None,
                unit: "provider_reported".into(),
                retrieved_at: payload.reference.retrieved_at.clone(),
                transformations: vec![],
            },
        };
        let MarketPriceStatus::Observed {
            currency,
            raw_usd_close_usable,
            adjustment_basis,
            ..
        } = fmp_price_row(&observation, Some("2020-08-28".into()), &payload, "AAPL")
        else {
            return Err(crate::error::Error::Invalid("FMP fixture was not observed".into()).into());
        };
        assert_eq!(currency, None);
        assert!(!raw_usd_close_usable);
        assert_eq!(adjustment_basis, MarketAdjustmentBasis::RawProviderField);
        Ok(())
    }

    #[test]
    fn split_ratio_comparison_never_treats_overflow_as_agreement() {
        let ratios = vec![
            ("fmp".into(), Decimal::new(4, 0), Decimal::ONE),
            ("eodhd".into(), Decimal::new(2, 0), Decimal::ONE),
        ];
        assert_eq!(compare_split_ratios(&ratios), (true, false));

        let max = Decimal::MAX;
        let overflow = vec![
            ("fmp".into(), max, Decimal::ONE),
            ("twelve_data".into(), Decimal::ONE, max),
        ];
        assert_eq!(compare_split_ratios(&overflow), (false, true));
    }

    #[test]
    fn parse_failures_and_splits_without_price_yield_exact_provider_states()
    -> crate::error::Result<()> {
        use super::{
            Collector, MarketProvider, MarketProviderOutcome, MarketRequestStatus,
            MarketSplitEvent, MarketSplitState, MarketSplitStatus, ProviderState,
            parse_price_for_provider, provider_state,
        };
        let mut collector = Collector::new(1, None);
        let bad_payload = RawPayload::new(
            "twelve_data/time_series",
            Dataset::Prices,
            Some("AAPL".into()),
            "2026-12-07T00:00:00Z",
            b"{not valid json".to_vec(),
        )?;
        let mut price_req = MarketRequestStatus::Captured {
            payload_hash: bad_payload.reference.hash.clone(),
        };
        let price = parse_price_for_provider(
            MarketProvider::TwelveData,
            Some(&bad_payload),
            &mut price_req,
            "AAPL",
            "2020-01-01",
            "2026-12-07",
            &mut collector,
        )?;
        assert!(matches!(price, MarketPriceStatus::Unavailable { .. }));
        assert!(matches!(price_req, MarketRequestStatus::ParseFailed { .. }));

        // Stale TwelveData date must be withheld as Unavailable via exact_price_row.
        let stale_payload = RawPayload::new(
            "twelve_data/time_series",
            Dataset::Prices,
            Some("AAPL".into()),
            "2026-12-07T00:00:00Z",
            br#"{"meta":{"symbol":"AAPL","currency":"USD"},"values":[{"datetime":"2026-12-04","close":"150.00"}],"status":"ok"}"#.to_vec(),
        )?;
        let mut stale_req = MarketRequestStatus::Captured {
            payload_hash: stale_payload.reference.hash.clone(),
        };
        let stale_price = parse_price_for_provider(
            MarketProvider::TwelveData,
            Some(&stale_payload),
            &mut stale_req,
            "AAPL",
            "2020-01-01",
            "2026-12-07",
            &mut collector,
        )?;
        assert!(matches!(stale_price, MarketPriceStatus::Unavailable { .. }));

        // Non-empty splits with Unavailable price must NOT yield ProviderState::Success.
        let outcome = MarketProviderOutcome {
            provider: MarketProvider::TwelveData,
            price_request: stale_req,
            price: stale_price,
            price_payload: None,
            split_request: MarketRequestStatus::Captured {
                payload_hash: stale_payload.reference.hash.clone(),
            },
            splits: vec![MarketSplitEvent {
                date: "2020-08-31".into(),
                numerator: Some(Decimal::from(4)),
                denominator: Some(Decimal::ONE),
                share_multiplier: Some(Decimal::from(4)),
                payload_hash: stale_payload.reference.hash.clone(),
                source: "twelve_data/splits".into(),
                retrieved_at: "2026-12-07T00:00:00Z".into(),
                numerator_pointer: "/splits/0/from_factor".into(),
                denominator_pointer: "/splits/0/to_factor".into(),
            }],
            split_status: MarketSplitStatus {
                state: MarketSplitState::EventsObserved,
                detail: None,
                requested_from: Some("2020-01-01".into()),
                requested_through: "2026-12-07".into(),
                complete: true,
            },
            split_payload: None,
            gaps: Vec::new(),
        };
        assert_eq!(provider_state(&outcome), ProviderState::Unavailable);

        // ParseFailed request must yield ProviderState::Error.
        let err_outcome = MarketProviderOutcome {
            price_request: price_req,
            ..outcome
        };
        assert_eq!(provider_state(&err_outcome), ProviderState::Error);
        Ok(())
    }
}
