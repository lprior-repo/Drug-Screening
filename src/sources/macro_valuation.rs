//! Macro valuation feeds and deterministic defensive-market / hurdle-rate evaluators.
//!
//! Covers Shiller CAPE, S&P 500 earnings yield, and canonical FRED yield/CPI
//! series (`BAMLC0A0CMEY`, `DGS10`, `DTB3`, `DGS3MO`, `CPIAUCSL`). Pure decimal
//! parsing and evaluation with zero floating-point conversion, zero panics, and
//! explicit source-addressed provenance.

use std::collections::BTreeSet;
use std::io::Cursor;

use calamine::{Data, Reader, open_workbook_auto_from_rs};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::{Date, Weekday, format_description};

use crate::error::{Error, Result};
use crate::model::{
    Dataset, DatedObservation, Gap, MacroSeries, Observation, Provenance, RawPayload, validate_date,
};
use crate::policy::Filter4Policy;

use super::parse::{self, add_gap};
use super::transport::{Request, Service};

pub const SERIES_IG_YIELD: &str = "BAMLC0A0CMEY";
pub const SERIES_TREASURY_10Y: &str = "DGS10";
pub const SERIES_TBILL_3M: &str = "DTB3";
pub const SERIES_TBILL_3M_CMT: &str = "DGS3MO";
pub const SERIES_CPI: &str = "CPIAUCSL";
pub const SERIES_SHILLER_CAPE: &str = "SHILLER_CAPE";
pub const SERIES_SP500_EARNINGS_YIELD: &str = "SP500_EARNINGS_YIELD";
pub const DEFAULT_SHILLER_XLS_ENDPOINT: &str = "blobby/go/e5e77e0b-59d1-44d9-ab25-4763ac982e53/downloads/0d0587e6-7cac-4f90-aca1-314aab25f4ae/ie_data.xls";

const MAX_OBSERVATIONS: usize = 20_000;
const MAX_COLUMNS: usize = 64;
const MAX_DECIMAL_LEN: usize = 128;

/// Explicit three-valued outcome of Filter 4's defensive-market evaluation.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DefensiveMarketStatus {
    Defensive,
    NonDefensive,
    Indeterminate,
}

/// Canonical FRED 3-month Treasury bill series identifier.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TbillSeries {
    Dtb3,
    Dgs3Mo,
}

impl TbillSeries {
    /// Returns the canonical FRED series identifier string (`"DTB3"` or `"DGS3MO"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dtb3 => SERIES_TBILL_3M,
            Self::Dgs3Mo => SERIES_TBILL_3M_CMT,
        }
    }
}

/// Cohesive 3-month T-bill yield observation paired with its source series.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct TbillObservation {
    pub series: TbillSeries,
    pub yield_pct: Decimal,
}

/// Cohesive dated valuation ratio pairing an exact decimal value with its ISO observation date.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct DatedRatio {
    pub value: Decimal,
    pub date: String,
}

/// Deterministic macro valuation & defensive-market trigger summary.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct MacroValuationSummary {
    pub ig_yield_pct: Option<Decimal>,
    pub treasury_10y_pct: Option<Decimal>,
    pub tbill_3m: Option<TbillObservation>,
    pub cape: Option<DatedRatio>,
    pub sp500_earnings_yield: Option<DatedRatio>,
    pub fcf_yield_hurdle: Option<Decimal>,
    pub defensive_market: DefensiveMarketStatus,
    pub defensive_reasons: Vec<String>,
}

struct CellContext<'a> {
    payload: &'a RawPayload,
    date: &'a str,
    location: &'a str,
}

struct EarningsYieldInputs<'a> {
    ey: Option<&'a str>,
    ey_pct: Option<&'a str>,
    pe: Option<&'a str>,
    earnings: Option<&'a str>,
    price: Option<&'a str>,
}

struct EyCsvColumns {
    date: usize,
    ey: Option<usize>,
    ey_pct: Option<usize>,
    pe: Option<usize>,
    price: Option<usize>,
    earnings: Option<usize>,
}

struct BundleColumns {
    date: usize,
    price: usize,
    earnings: usize,
    cape: usize,
}

/// Request builder for Shiller CAPE dataset via `Service::Shiller`.
pub(super) fn shiller_cape_request(endpoint: &str) -> Request {
    Request {
        dataset: Dataset::ShillerCape,
        subject: Some(SERIES_SHILLER_CAPE.into()),
        service: Service::Shiller,
        endpoint: endpoint.into(),
        query: Vec::new(),
    }
}

/// Request builder for S&P 500 earnings yield dataset via `Service::Shiller`.
pub(super) fn sp500_earnings_yield_request(endpoint: &str) -> Request {
    Request {
        dataset: Dataset::Sp500EarningsYield,
        subject: Some(SERIES_SP500_EARNINGS_YIELD.into()),
        service: Service::Shiller,
        endpoint: endpoint.into(),
        query: Vec::new(),
    }
}

/// Canonical FRED series required for Filter 4 hurdle, CPI, and yield-curve checks.
pub fn required_fred_series() -> [&'static str; 5] {
    [
        SERIES_IG_YIELD,
        SERIES_TREASURY_10Y,
        SERIES_TBILL_3M,
        SERIES_TBILL_3M_CMT,
        SERIES_CPI,
    ]
}

/// Parses Shiller CAPE from CSV (`date,cape` or `date,sp500_price,earnings,cape`).
/// Supports ISO `YYYY-MM-DD` and Shiller's `YYYY.MM` dates (`.1` = Oct, `.01` = Jan, leap-aware Feb).
pub fn parse_shiller_cape_csv(
    payload: &RawPayload,
    as_of: &str,
    gaps: &mut Vec<Gap>,
) -> Result<MacroSeries> {
    validate_date(as_of)?;
    let (headers, reader) = open_csv(payload, "Shiller CAPE")?;
    let date_col = require_header(
        &headers,
        &["date", "observation_date"],
        "Shiller CAPE",
        "date",
    )?;
    let cape_col = require_header(&headers, &["cape", "shiller_cape"], "Shiller CAPE", "cape")?;
    let mut observations = Vec::new();
    for_each_csv_row(
        as_of,
        "Shiller CAPE",
        reader,
        date_col,
        |row, date, location| {
            let ctx = CellContext {
                payload,
                date,
                location,
            };
            let value = parse_cape_cell(row.get(cape_col), &ctx, gaps)?;
            push_observation(&mut observations, date.to_owned(), value, "Shiller CAPE")
        },
    )?;
    finish_series(
        SERIES_SHILLER_CAPE,
        observations,
        payload,
        gaps,
        "Shiller CAPE",
    )
}

/// Parses Shiller CAPE from a JSON array or `{"observations": [...]}`.
pub fn parse_shiller_cape_json(
    payload: &RawPayload,
    as_of: &str,
    gaps: &mut Vec<Gap>,
) -> Result<MacroSeries> {
    validate_date(as_of)?;
    let value = parse::json(payload)?;
    let rows = extract_json_rows(&value, payload, SERIES_SHILLER_CAPE, gaps)?;
    let mut observations = reserve_observations(rows.len(), "Shiller CAPE")?;
    for_each_json_row(rows, as_of, "Shiller CAPE", |row, date, location| {
        let raw_cape = row
            .get("cape")
            .or_else(|| row.get("shiller_cape"))
            .or_else(|| row.get("value"));
        let text = json_scalar_text(raw_cape)?;
        let ctx = CellContext {
            payload,
            date,
            location,
        };
        let obs = parse_cape_cell(text.as_deref(), &ctx, gaps)?;
        push_observation(&mut observations, date.to_owned(), obs, "Shiller CAPE")
    })?;
    finish_series(
        SERIES_SHILLER_CAPE,
        observations,
        payload,
        gaps,
        "Shiller CAPE",
    )
}

/// Parses S&P 500 earnings yield from CSV (`earnings_yield`, `earnings_yield_pct`,
/// `pe` / `sp500_pe`, or `earnings` + `price` / `sp500_price`).
pub fn parse_sp500_earnings_yield_csv(
    payload: &RawPayload,
    as_of: &str,
    gaps: &mut Vec<Gap>,
) -> Result<MacroSeries> {
    validate_date(as_of)?;
    let (headers, reader) = open_csv(payload, "S&P 500 earnings yield")?;
    let cols = resolve_ey_csv_columns(&headers)?;
    let mut observations = Vec::new();
    for_each_csv_row(
        as_of,
        "S&P 500 earnings yield",
        reader,
        cols.date,
        |row, date, location| {
            let inputs = EarningsYieldInputs {
                ey: cols.ey.and_then(|c| row.get(c)),
                ey_pct: cols.ey_pct.and_then(|c| row.get(c)),
                pe: cols.pe.and_then(|c| row.get(c)),
                earnings: cols.earnings.and_then(|c| row.get(c)),
                price: cols.price.and_then(|c| row.get(c)),
            };
            let ctx = CellContext {
                payload,
                date,
                location,
            };
            let obs = resolve_earnings_yield_texts(&inputs, &ctx, gaps)?;
            push_observation(
                &mut observations,
                date.to_owned(),
                obs,
                "S&P 500 earnings yield",
            )
        },
    )?;
    finish_series(
        SERIES_SP500_EARNINGS_YIELD,
        observations,
        payload,
        gaps,
        "S&P 500 earnings yield",
    )
}

/// Parses S&P 500 earnings yield from a JSON array or `{"observations": [...]}`.
pub fn parse_sp500_earnings_yield_json(
    payload: &RawPayload,
    as_of: &str,
    gaps: &mut Vec<Gap>,
) -> Result<MacroSeries> {
    validate_date(as_of)?;
    let value = parse::json(payload)?;
    let rows = extract_json_rows(&value, payload, SERIES_SP500_EARNINGS_YIELD, gaps)?;
    let mut observations = reserve_observations(rows.len(), "S&P 500 earnings yield")?;
    for_each_json_row(
        rows,
        as_of,
        "S&P 500 earnings yield",
        |row, date, location| {
            let ctx = CellContext {
                payload,
                date,
                location,
            };
            let obs = parse_ey_json_row(row, &ctx, gaps)?;
            push_observation(
                &mut observations,
                date.to_owned(),
                obs,
                "S&P 500 earnings yield",
            )
        },
    )?;
    finish_series(
        SERIES_SP500_EARNINGS_YIELD,
        observations,
        payload,
        gaps,
        "S&P 500 earnings yield",
    )
}

/// Convenience parser for a combined Shiller CSV (`date,price,earnings,cape`),
/// returning `(SHILLER_CAPE, SP500_EARNINGS_YIELD)` with explicit provenance.
pub fn parse_shiller_bundle_csv(
    payload: &RawPayload,
    as_of: &str,
    gaps: &mut Vec<Gap>,
) -> Result<(MacroSeries, MacroSeries)> {
    validate_date(as_of)?;
    let (headers, reader) = open_csv(payload, "Shiller bundle")?;
    let cols = resolve_bundle_columns(&headers)?;
    let mut cape_obs = Vec::new();
    let mut ey_obs = Vec::new();
    for_each_csv_row(
        as_of,
        "Shiller bundle",
        reader,
        cols.date,
        |row, date, location| {
            let ctx = CellContext {
                payload,
                date,
                location,
            };
            let cape = parse_cape_cell(row.get(cols.cape), &ctx, gaps)?;
            let ey = derive_earnings_over_price(
                row.get(cols.earnings),
                row.get(cols.price),
                &ctx,
                gaps,
            )?;
            push_observation(&mut cape_obs, date.to_owned(), cape, "Shiller CAPE")?;
            push_observation(&mut ey_obs, date.to_owned(), ey, "S&P 500 earnings yield")
        },
    )?;
    let cape_series = finish_series_dataset(
        SERIES_SHILLER_CAPE,
        cape_obs,
        Dataset::ShillerCape,
        gaps,
        "Shiller CAPE",
    )?;
    let ey_series = finish_series_dataset(
        SERIES_SP500_EARNINGS_YIELD,
        ey_obs,
        Dataset::Sp500EarningsYield,
        gaps,
        "S&P 500 earnings yield",
    )?;
    Ok((cape_series, ey_series))
}

/// Parses Yale's official Shiller Excel workbook (`ie_data.xls` / `.xlsx`),
/// reading the `"Data"` worksheet (`Date`, `P`, `E`, `CAPE` columns) into
/// `(SHILLER_CAPE, SP500_EARNINGS_YIELD)` with exact decimal conversion.
pub fn parse_shiller_ie_data_xls(
    payload: &RawPayload,
    as_of: &str,
    gaps: &mut Vec<Gap>,
) -> Result<(MacroSeries, MacroSeries)> {
    validate_date(as_of)?;
    let range = open_shiller_sheet(&payload.bytes)?;
    let (header_row, cols) = locate_shiller_xls_columns(&range)?;
    let mut cape_obs = Vec::new();
    let mut ey_obs = Vec::new();
    let mut seen = BTreeSet::new();
    for (row_offset, row) in range
        .rows()
        .enumerate()
        .skip(header_row.saturating_add(1))
        .take(MAX_OBSERVATIONS)
    {
        let Some(date_cell) = row.get(cols.date) else {
            continue;
        };
        if matches!(date_cell, Data::Empty) {
            continue;
        }
        let row_label = row_offset.saturating_add(1);
        let Some(date_raw) = xls_date_text(date_cell) else {
            add_gap(
                gaps,
                Some(SERIES_SHILLER_CAPE),
                Dataset::ShillerCape,
                "unparseable_row_date",
                format!("Data!row:{row_label}: date cell is not a Shiller YYYY.MM value"),
            )?;
            continue;
        };
        let Ok(date) = normalize_shiller_date(&date_raw) else {
            // Footnote/label text below the table is not data; digit-leading
            // cells are malformed observations and must surface as gaps.
            if date_raw.starts_with(|c: char| c.is_ascii_digit()) {
                add_gap(
                    gaps,
                    Some(SERIES_SHILLER_CAPE),
                    Dataset::ShillerCape,
                    "unparseable_row_date",
                    format!("Data!row:{row_label}: invalid Shiller date {date_raw}"),
                )?;
            }
            continue;
        };
        if date.as_str() > as_of {
            continue;
        }
        if !seen.insert(date.clone()) {
            return Err(Error::Source(format!(
                "duplicate Shiller XLS date {date} at row {}",
                row_offset.saturating_add(1)
            )));
        }
        let location = format!("Data!row:{}", row_offset.saturating_add(1));
        let ctx = CellContext {
            payload,
            date: &date,
            location: &location,
        };
        let cape_text = row.get(cols.cape).and_then(xls_value_text);
        let earnings_text = row.get(cols.earnings).and_then(xls_value_text);
        let price_text = row.get(cols.price).and_then(xls_value_text);
        let cape = parse_cape_cell(cape_text.as_deref(), &ctx, gaps)?;
        let ey = derive_earnings_over_price(
            earnings_text.as_deref(),
            price_text.as_deref(),
            &ctx,
            gaps,
        )?;
        push_observation(&mut cape_obs, date.clone(), cape, "Shiller CAPE")?;
        push_observation(&mut ey_obs, date, ey, "S&P 500 earnings yield")?;
    }
    let cape_series = finish_series_dataset(
        SERIES_SHILLER_CAPE,
        cape_obs,
        Dataset::ShillerCape,
        gaps,
        "Shiller CAPE",
    )?;
    let ey_series = finish_series_dataset(
        SERIES_SP500_EARNINGS_YIELD,
        ey_obs,
        Dataset::Sp500EarningsYield,
        gaps,
        "S&P 500 earnings yield",
    )?;
    Ok((cape_series, ey_series))
}

fn open_shiller_sheet(bytes: &[u8]) -> Result<calamine::Range<Data>> {
    let mut workbook = open_workbook_auto_from_rs(Cursor::new(bytes))
        .map_err(|_| Error::Source("Shiller workbook is not a valid XLS/XLSX file".into()))?;
    let sheets = workbook.sheet_names().to_vec();
    let sheet_name = sheets
        .iter()
        .find(|name| name.eq_ignore_ascii_case("Data"))
        .or_else(|| sheets.first())
        .cloned()
        .ok_or_else(|| Error::Source("Shiller workbook has no worksheets".into()))?;
    let range = workbook
        .worksheet_range(&sheet_name)
        .map_err(|_| Error::Source("Shiller workbook worksheet is unreadable".into()))?;
    if range.height() > MAX_OBSERVATIONS || range.width() > 128 {
        return Err(Error::Limit("Shiller workbook dimensions".into()));
    }
    Ok(range)
}

fn locate_shiller_xls_columns(range: &calamine::Range<Data>) -> Result<(usize, BundleColumns)> {
    for (row_idx, row) in range.rows().enumerate().take(20) {
        let headers: Vec<String> = row
            .iter()
            .map(|cell| {
                xls_value_text(cell)
                    .map(|text| text.trim().to_ascii_lowercase())
                    .unwrap_or_default()
            })
            .collect();
        let date = headers
            .iter()
            .position(|h| h == "date" || h == "observation_date");
        let price = headers
            .iter()
            .position(|h| h == "p" || h == "price" || h == "sp500_price");
        let earnings = headers.iter().position(|h| h == "e" || h == "earnings");
        let cape = headers
            .iter()
            .position(|h| h == "cape" || h == "shiller_cape" || h.starts_with("cape"));
        if let (Some(date), Some(price), Some(earnings), Some(cape)) = (date, price, earnings, cape)
        {
            return Ok((
                row_idx,
                BundleColumns {
                    date,
                    price,
                    earnings,
                    cape,
                },
            ));
        }
    }
    Err(Error::Source(
        "Shiller workbook Data sheet missing Date/P/E/CAPE header row".into(),
    ))
}

fn xls_date_text(cell: &Data) -> Option<String> {
    match cell {
        Data::Float(value) => {
            if !value.is_finite() {
                return None;
            }
            let dec = Decimal::try_from(*value).ok()?;
            let rounded = dec.round_dp(2);
            // Allow IEEE-754 binary-float noise (~1e-12) around `YYYY.MM`
            // while rejecting genuinely non-hundredth values such as `2026.104`.
            let delta = dec.checked_sub(rounded)?.abs();
            if delta > Decimal::new(1, 4) {
                return None;
            }
            Some(format!("{rounded:.2}"))
        }
        Data::Int(value) => Some(value.to_string()),
        Data::DateTimeIso(text) | Data::String(text) => {
            let trimmed = text.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        Data::DateTime(excel_dt) => excel_dt
            .as_f64()
            .is_finite()
            .then(|| excel_serial_to_iso_date(excel_dt.as_f64()))
            .flatten(),
        _ => None,
    }
}

fn excel_serial_to_iso_date(serial: f64) -> Option<String> {
    if !(1.0..=2_958_465.0).contains(&serial) {
        return None;
    }
    let whole_days = i64::try_from(Decimal::try_from(serial).ok()?.floor()).ok()?;
    // Excel 1900 epoch (adjusting for Excel's fictional 1900-02-29 leap day).
    let adjusted = if whole_days >= 60 {
        whole_days.checked_sub(2)?
    } else {
        whole_days.checked_sub(1)?
    };
    let epoch = Date::from_calendar_date(1900, time::Month::January, 1).ok()?;
    let date = epoch.checked_add(time::Duration::days(adjusted))?;
    let format = format_description::parse_borrowed::<2>("[year]-[month]-[day]").ok()?;
    date.format(&format).ok()
}

fn xls_value_text(cell: &Data) -> Option<String> {
    match cell {
        Data::Float(value) => Decimal::try_from(*value)
            .ok()
            .map(|d| d.normalize().to_string()),
        Data::Int(value) => Some(value.to_string()),
        Data::String(text) => {
            let trimmed = text.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        _ => None,
    }
}

/// Evaluates Filter 4 macro triggers, hurdle rate, and defensive-market lock
/// from canonical `MacroSeries` inputs on or before `as_of`.
pub fn evaluate_macro_triggers(
    macro_series: &[MacroSeries],
    as_of: &str,
    policy: &Filter4Policy,
    max_yield_age_trading_days: u32,
    max_cape_age_calendar_days: i64,
) -> Result<MacroValuationSummary> {
    validate_trigger_inputs(as_of, policy, max_cape_age_calendar_days)?;
    let ig_yield_pct = latest_fresh_yield(
        macro_series,
        SERIES_IG_YIELD,
        as_of,
        max_yield_age_trading_days,
    )?;
    let treasury_10y_pct = latest_fresh_yield(
        macro_series,
        SERIES_TREASURY_10Y,
        as_of,
        max_yield_age_trading_days,
    )?;
    let tbill_3m = resolve_tbill_observation(macro_series, as_of, max_yield_age_trading_days)?;
    let cape = latest_fresh_ratio(
        macro_series,
        SERIES_SHILLER_CAPE,
        as_of,
        max_cape_age_calendar_days,
    )?;
    let sp500_earnings_yield = latest_fresh_ratio(
        macro_series,
        SERIES_SP500_EARNINGS_YIELD,
        as_of,
        max_cape_age_calendar_days,
    )?;
    let fcf_yield_hurdle = compute_fcf_yield_hurdle(ig_yield_pct, policy)?;
    let dgs10_decimal = treasury_10y_pct
        .map(|y10| percent_to_decimal(y10, "10Y yield"))
        .transpose()?;
    let (defensive_market, defensive_reasons) = classify_defensive_market(
        cape.as_ref(),
        sp500_earnings_yield.as_ref(),
        dgs10_decimal,
        policy,
    );
    Ok(MacroValuationSummary {
        ig_yield_pct,
        treasury_10y_pct,
        tbill_3m,
        cape,
        sp500_earnings_yield,
        fcf_yield_hurdle,
        defensive_market,
        defensive_reasons,
    })
}

fn validate_trigger_inputs(
    as_of: &str,
    policy: &Filter4Policy,
    max_cape_age_calendar_days: i64,
) -> Result<()> {
    validate_date(as_of)?;
    policy.validate()?;
    if max_cape_age_calendar_days < 0 {
        return Err(Error::Invalid(
            "max_cape_age_calendar_days must be non-negative".into(),
        ));
    }
    Ok(())
}

fn resolve_tbill_observation(
    macro_series: &[MacroSeries],
    as_of: &str,
    max_trading_days: u32,
) -> Result<Option<TbillObservation>> {
    // Same precedence as `filter4::market_context`: the constant-maturity
    // `DGS3MO` series wins over the discount-basis `DTB3` series.
    if let Some(yield_pct) =
        latest_fresh_yield(macro_series, SERIES_TBILL_3M_CMT, as_of, max_trading_days)?
    {
        return Ok(Some(TbillObservation {
            series: TbillSeries::Dgs3Mo,
            yield_pct,
        }));
    }
    if let Some(yield_pct) =
        latest_fresh_yield(macro_series, SERIES_TBILL_3M, as_of, max_trading_days)?
    {
        return Ok(Some(TbillObservation {
            series: TbillSeries::Dtb3,
            yield_pct,
        }));
    }
    Ok(None)
}

fn percent_to_decimal(pct: Decimal, label: &str) -> Result<Decimal> {
    pct.checked_div(Decimal::from(100_i32))
        .ok_or_else(|| Error::Invalid(format!("{label} decimal overflow")))
}

pub(crate) fn compute_fcf_yield_hurdle(
    ig_yield_pct: Option<Decimal>,
    policy: &Filter4Policy,
) -> Result<Option<Decimal>> {
    ig_yield_pct
        .map(|ig_pct| {
            let ig_dec = percent_to_decimal(ig_pct, "IG yield")?;
            for (scale_dp, scale_factor) in [
                (4_u32, 10_000_i64),
                (5_u32, 100_000_i64),
                (6_u32, 1_000_000_i64),
            ] {
                let scale = Decimal::from(scale_factor);
                if let (Some(ig_s), Some(sp_s), Some(min_s)) = (
                    ig_dec.checked_mul(scale),
                    policy.fcf_spread_over_ig.checked_mul(scale),
                    policy.min_fcf_yield.checked_mul(scale),
                ) && ig_s.fract().is_zero()
                    && sp_s.fract().is_zero()
                    && min_s.fract().is_zero()
                    && let (Ok(ig_b), Ok(sp_b), Ok(min_b)) = (
                        i64::try_from(ig_s),
                        i64::try_from(sp_s),
                        i64::try_from(min_s),
                    )
                    && (0..=crate::kernel::MAX_HURDLE_INPUT_BPS).contains(&ig_b)
                    && (0..=crate::kernel::MAX_HURDLE_INPUT_BPS).contains(&sp_b)
                    && (0..=crate::kernel::MAX_HURDLE_INPUT_BPS).contains(&min_b)
                {
                    let out = crate::kernel::hurdle_rate_bps(ig_b, sp_b, min_b);
                    return Ok(Decimal::new(out, scale_dp));
                }
            }
            let spread = ig_dec
                .checked_add(policy.fcf_spread_over_ig)
                .ok_or_else(|| Error::Invalid("FCF yield hurdle overflow".into()))?;
            Ok(spread.max(policy.min_fcf_yield))
        })
        .transpose()
}

fn classify_defensive_market(
    cape: Option<&DatedRatio>,
    sp500_ey: Option<&DatedRatio>,
    dgs10_decimal: Option<Decimal>,
    policy: &Filter4Policy,
) -> (DefensiveMarketStatus, Vec<String>) {
    let mut reasons = Vec::new();
    let cape_val = cape.map(|ratio| ratio.value);
    let ey_val = sp500_ey.map(|ratio| ratio.value);
    let cape_triggered = cape_val.map(|c| c > policy.defensive_cape);
    let ey_triggered = ey_val.zip(dgs10_decimal).map(|(ey, dgs10)| ey < dgs10);
    if let (Some(c), Some(true)) = (cape_val, cape_triggered) {
        reasons.push(format!(
            "Shiller CAPE {c} exceeds defensive threshold {}",
            policy.defensive_cape
        ));
    }
    if let (Some(ey), Some(dgs10), Some(true)) = (ey_val, dgs10_decimal, ey_triggered) {
        reasons.push(format!(
            "S&P 500 earnings yield {ey} is below 10-year Treasury yield {dgs10}"
        ));
    }
    let encode = |opt: Option<bool>| match opt {
        None => crate::kernel::TRI_ABSENT,
        Some(false) => crate::kernel::TRI_FALSE,
        Some(true) => crate::kernel::TRI_TRUE,
    };
    let status = match crate::kernel::defensive_market_state(
        encode(cape_triggered),
        encode(ey_triggered),
    ) {
        crate::kernel::MARKET_DEFENSIVE => DefensiveMarketStatus::Defensive,
        crate::kernel::MARKET_NON_DEFENSIVE => {
            if let (Some(c), Some(ey), Some(dgs10)) = (cape_val, ey_val, dgs10_decimal) {
                reasons.push(format!(
                    "Non-defensive market: Shiller CAPE {c} <= {} and S&P 500 earnings yield {ey} >= 10-year Treasury {dgs10}",
                    policy.defensive_cape
                ));
            }
            DefensiveMarketStatus::NonDefensive
        }
        _ => {
            append_indeterminate_reasons(&mut reasons, cape_val, ey_val, dgs10_decimal);
            DefensiveMarketStatus::Indeterminate
        }
    };
    (status, reasons)
}

fn append_indeterminate_reasons(
    reasons: &mut Vec<String>,
    cape: Option<Decimal>,
    ey: Option<Decimal>,
    dgs10_decimal: Option<Decimal>,
) {
    if cape.is_none() {
        reasons.push("SHILLER_CAPE missing or stale".into());
    }
    if ey.is_none() {
        reasons.push("SP500_EARNINGS_YIELD missing or stale".into());
    }
    if dgs10_decimal.is_none() {
        reasons.push("DGS10 missing or stale".into());
    }
}

fn open_csv<'a>(
    payload: &'a RawPayload,
    label: &str,
) -> Result<(csv::StringRecord, csv::Reader<&'a [u8]>)> {
    let bytes = payload
        .bytes
        .strip_prefix(&[0xEF, 0xBB, 0xBF])
        .unwrap_or(payload.bytes.as_slice());
    let mut reader = csv::ReaderBuilder::new()
        .trim(csv::Trim::All)
        .flexible(false)
        .from_reader(bytes);
    let headers = reader.headers()?.clone();
    if headers.len() > MAX_COLUMNS {
        return Err(Error::Limit(format!("{label} CSV column count")));
    }
    Ok((headers, reader))
}

fn resolve_ey_csv_columns(headers: &csv::StringRecord) -> Result<EyCsvColumns> {
    let date = require_header(
        headers,
        &["date", "observation_date"],
        "S&P 500 earnings yield",
        "date",
    )?;
    let cols = EyCsvColumns {
        date,
        ey: find_header(headers, &["earnings_yield"]),
        ey_pct: find_header(headers, &["earnings_yield_pct"]),
        pe: find_header(headers, &["sp500_pe", "pe"]),
        price: find_header(headers, &["sp500_price", "price", "p"]),
        earnings: find_header(headers, &["earnings", "e"]),
    };
    if cols.ey.is_none()
        && cols.ey_pct.is_none()
        && cols.pe.is_none()
        && (cols.price.is_none() || cols.earnings.is_none())
    {
        return Err(Error::Source(
            "S&P 500 earnings yield CSV requires earnings_yield, earnings_yield_pct, pe, or price+earnings".into(),
        ));
    }
    Ok(cols)
}

fn resolve_bundle_columns(headers: &csv::StringRecord) -> Result<BundleColumns> {
    Ok(BundleColumns {
        date: require_header(
            headers,
            &["date", "observation_date"],
            "Shiller bundle",
            "date",
        )?,
        price: require_header(
            headers,
            &["price", "sp500_price", "p"],
            "Shiller bundle",
            "price",
        )?,
        earnings: require_header(headers, &["earnings", "e"], "Shiller bundle", "earnings")?,
        cape: require_header(headers, &["cape", "shiller_cape"], "Shiller bundle", "cape")?,
    })
}

fn parse_ey_json_row(
    row: &Value,
    ctx: &CellContext<'_>,
    gaps: &mut Vec<Gap>,
) -> Result<Observation> {
    let has_explicit = row.get("earnings_yield_pct").is_some()
        || row.get("sp500_pe").is_some()
        || row.get("pe").is_some()
        || (row.get("earnings").is_some()
            && (row.get("sp500_price").is_some() || row.get("price").is_some()));
    let ey_val = row
        .get("earnings_yield")
        .or_else(|| (!has_explicit).then(|| row.get("value")).flatten());
    let ey_text = json_scalar_text(ey_val)?;
    let ey_pct_text = json_scalar_text(row.get("earnings_yield_pct"))?;
    let pe_text = json_scalar_text(row.get("sp500_pe").or_else(|| row.get("pe")))?;
    let earnings_text = json_scalar_text(row.get("earnings"))?;
    let price_text = json_scalar_text(row.get("sp500_price").or_else(|| row.get("price")))?;
    let inputs = EarningsYieldInputs {
        ey: ey_text.as_deref(),
        ey_pct: ey_pct_text.as_deref(),
        pe: pe_text.as_deref(),
        earnings: earnings_text.as_deref(),
        price: price_text.as_deref(),
    };
    resolve_earnings_yield_texts(&inputs, ctx, gaps)
}

fn reserve_observations(capacity: usize, label: &str) -> Result<Vec<DatedObservation>> {
    if capacity > MAX_OBSERVATIONS {
        return Err(Error::Limit(format!("{label} observation count")));
    }
    let mut observations = Vec::new();
    observations
        .try_reserve(capacity)
        .map_err(|_| Error::Limit(format!("{label} observation allocation")))?;
    Ok(observations)
}

fn push_observation(
    observations: &mut Vec<DatedObservation>,
    date: String,
    value: Observation,
    label: &str,
) -> Result<()> {
    if observations.len() >= MAX_OBSERVATIONS {
        return Err(Error::Limit(format!("{label} observation count")));
    }
    observations
        .try_reserve(1)
        .map_err(|_| Error::Limit(format!("{label} observation allocation")))?;
    observations.push(DatedObservation { date, value });
    Ok(())
}

fn for_each_csv_row<F>(
    as_of: &str,
    label: &str,
    mut reader: csv::Reader<&[u8]>,
    date_col: usize,
    mut handle_row: F,
) -> Result<()>
where
    F: FnMut(&csv::StringRecord, &str, &str) -> Result<()>,
{
    let mut dates = BTreeSet::new();
    for (index, row) in reader
        .records()
        .take(MAX_OBSERVATIONS.saturating_add(1))
        .enumerate()
    {
        if index >= MAX_OBSERVATIONS {
            return Err(Error::Limit(format!("{label} CSV row count")));
        }
        let row = row?;
        if row.len() > MAX_COLUMNS {
            return Err(Error::Limit(format!("{label} CSV row column count")));
        }
        let raw_date = row
            .get(date_col)
            .ok_or_else(|| Error::Source(format!("{label} CSV date cell absent")))?;
        let date = normalize_shiller_date(raw_date)?;
        if date.as_str() > as_of {
            continue;
        }
        if !dates.insert(date.clone()) {
            return Err(Error::Source(format!("duplicate {label} observation date")));
        }
        handle_row(&row, &date, &format!("/rows/{index}"))?;
    }
    Ok(())
}

fn for_each_json_row<F>(rows: &[Value], as_of: &str, label: &str, mut handle_row: F) -> Result<()>
where
    F: FnMut(&Value, &str, &str) -> Result<()>,
{
    let mut dates = BTreeSet::new();
    for (index, row) in rows.iter().enumerate() {
        let raw_date = json_scalar_text(row.get("date"))?
            .ok_or_else(|| Error::Source("missing or invalid date".into()))?;
        let date = normalize_shiller_date(&raw_date)?;
        if date.as_str() > as_of {
            continue;
        }
        if !dates.insert(date.clone()) {
            return Err(Error::Source(format!("duplicate {label} observation date")));
        }
        handle_row(row, &date, &format!("/rows/{index}"))?;
    }
    Ok(())
}

fn finish_series(
    series_id: &str,
    observations: Vec<DatedObservation>,
    payload: &RawPayload,
    gaps: &mut Vec<Gap>,
    label: &str,
) -> Result<MacroSeries> {
    finish_series_dataset(
        series_id,
        observations,
        payload.reference.dataset.clone(),
        gaps,
        label,
    )
}

fn finish_series_dataset(
    series_id: &str,
    mut observations: Vec<DatedObservation>,
    dataset: Dataset,
    gaps: &mut Vec<Gap>,
    label: &str,
) -> Result<MacroSeries> {
    observations.sort_by(|left, right| left.date.cmp(&right.date));
    if observations.is_empty() {
        add_gap(
            gaps,
            Some(series_id),
            dataset,
            "empty_dataset",
            format!("no {label} observations on or before as_of"),
        )?;
    }
    Ok(MacroSeries {
        series_id: series_id.into(),
        observations,
    })
}

fn latest_fresh_yield(
    macro_series: &[MacroSeries],
    series_id: &str,
    as_of: &str,
    max_trading_days: u32,
) -> Result<Option<Decimal>> {
    let Some((date, amount)) = latest_series_observation(macro_series, series_id, as_of, "percent")
    else {
        return Ok(None);
    };
    Ok((trading_day_age(date, as_of)? <= max_trading_days).then_some(amount))
}

fn latest_fresh_ratio(
    macro_series: &[MacroSeries],
    series_id: &str,
    as_of: &str,
    max_calendar_days: i64,
) -> Result<Option<DatedRatio>> {
    let Some((date, value)) = latest_series_observation(macro_series, series_id, as_of, "ratio")
    else {
        return Ok(None);
    };
    let age = calendar_age_days(date, as_of)?;
    if age >= 0 && age <= max_calendar_days {
        Ok(Some(DatedRatio {
            value,
            date: date.to_owned(),
        }))
    } else {
        Ok(None)
    }
}

fn latest_series_observation<'a>(
    macro_series: &'a [MacroSeries],
    series_id: &str,
    as_of: &str,
    expected_unit: &str,
) -> Option<(&'a str, Decimal)> {
    macro_series
        .iter()
        .filter(|series| series.series_id == series_id)
        .flat_map(|series| series.observations.iter())
        .filter(|item| item.date.as_str() <= as_of)
        .filter_map(|item| match &item.value {
            Observation::Value { amount, provenance } if provenance.unit == expected_unit => {
                Some((item.date.as_str(), *amount))
            }
            _ => None,
        })
        .max_by_key(|(date, _)| *date)
}

fn parse_iso_date(value: &str, label: &str) -> Result<Date> {
    let format = format_description::parse_borrowed::<2>("[year]-[month]-[day]")
        .map_err(|error| Error::Invalid(error.to_string()))?;
    Date::parse(value, &format)
        .map_err(|_| Error::Invalid(format!("invalid {label} date: {value}")))
}

fn count_trailing_weekdays(start: Date, rem_days: i64) -> Result<i64> {
    let mut extra = 0_i64;
    let mut cursor = start;
    for _day in 0..rem_days {
        cursor = cursor
            .next_day()
            .ok_or_else(|| Error::Invalid("date calendar overflow".into()))?;
        if matches!(
            cursor.weekday(),
            Weekday::Monday
                | Weekday::Tuesday
                | Weekday::Wednesday
                | Weekday::Thursday
                | Weekday::Friday
        ) {
            extra = extra
                .checked_add(1)
                .ok_or_else(|| Error::Invalid("trading day count overflow".into()))?;
        }
    }
    Ok(extra)
}

fn trading_day_age(date: &str, as_of: &str) -> Result<u32> {
    let first = parse_iso_date(date, "observation")?;
    let second = parse_iso_date(as_of, "as_of")?;
    if first > second {
        return Err(Error::Invalid(
            "observation date cannot be after as_of".into(),
        ));
    }
    let total_days = i64::from(second.to_julian_day())
        .checked_sub(i64::from(first.to_julian_day()))
        .ok_or_else(|| Error::Invalid("trading day difference overflow".into()))?;
    let full_weeks = total_days
        .checked_div(7)
        .ok_or_else(|| Error::Invalid("trading day week division".into()))?;
    let rem_days = total_days
        .checked_rem(7)
        .ok_or_else(|| Error::Invalid("trading day week remainder".into()))?;
    let base_weekdays = full_weeks
        .checked_mul(5)
        .ok_or_else(|| Error::Invalid("trading day count overflow".into()))?;
    let extra_weekdays = count_trailing_weekdays(first, rem_days)?;
    let weekdays = base_weekdays
        .checked_add(extra_weekdays)
        .ok_or_else(|| Error::Invalid("trading day count overflow".into()))?;
    u32::try_from(weekdays).map_err(|_| Error::Limit("trading day age overflow".into()))
}

fn calendar_age_days(earlier: &str, later: &str) -> Result<i64> {
    let first = parse_iso_date(earlier, "observation")?;
    let second = parse_iso_date(later, "as_of")?;
    i64::from(second.to_julian_day())
        .checked_sub(i64::from(first.to_julian_day()))
        .ok_or_else(|| Error::Invalid("calendar day difference overflow".into()))
}

fn find_header(headers: &csv::StringRecord, candidates: &[&str]) -> Option<usize> {
    headers
        .iter()
        .position(|h| candidates.iter().any(|c| h.trim().eq_ignore_ascii_case(c)))
}

fn require_header(
    headers: &csv::StringRecord,
    candidates: &[&str],
    label: &str,
    field_name: &str,
) -> Result<usize> {
    find_header(headers, candidates)
        .ok_or_else(|| Error::Source(format!("{label} CSV requires {field_name} column")))
}

fn extract_json_rows<'a>(
    value: &'a Value,
    payload: &RawPayload,
    series_id: &str,
    gaps: &mut Vec<Gap>,
) -> Result<&'a [Value]> {
    if value.is_array() {
        return parse::rows(value, MAX_OBSERVATIONS);
    }
    let observations = value
        .get("observations")
        .ok_or_else(|| Error::Source(format!("{series_id} JSON requires array or observations")))?;
    let rows = parse::rows(observations, MAX_OBSERVATIONS)?;
    if let Some(count) = value.get("count").and_then(Value::as_u64) {
        let returned = u64::try_from(rows.len())
            .map_err(|_| Error::Limit("macro JSON observation count".into()))?;
        if count > returned {
            add_gap(
                gaps,
                Some(series_id),
                payload.reference.dataset.clone(),
                "series_truncated",
                "provider reported more observations than this bounded response; no pagination implemented",
            )?;
        }
    }
    Ok(rows)
}

fn parse_shiller_month(month_str: &str, trimmed: &str) -> Result<u8> {
    if month_str.is_empty() || !month_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Error::Source(format!("invalid Shiller month: {trimmed}")));
    }
    if month_str == "1" {
        return Ok(10);
    }
    if month_str.len() == 2 {
        return month_str
            .parse()
            .map_err(|_| Error::Source(format!("invalid Shiller month: {trimmed}")));
    }
    Err(Error::Source(format!("invalid Shiller month: {trimmed}")))
}

fn month_end_day(year: i32, month: u8) -> Result<u8> {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => Ok(31),
        4 | 6 | 9 | 11 => Ok(30),
        2 => {
            let leap = year.checked_rem(4) == Some(0)
                && (year.checked_rem(100) != Some(0) || year.checked_rem(400) == Some(0));
            Ok(if leap { 29 } else { 28 })
        }
        _ => Err(Error::Source(format!("invalid month number: {month}"))),
    }
}

/// Normalizes `YYYY-MM-DD` or Shiller's `YYYY.MM` (`.1` = Oct, `.01` = Jan)
/// to `YYYY-MM-DD` at month-end (leap-aware for February).
fn normalize_shiller_date(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(Error::Source("empty date in Shiller row".into()));
    }
    if trimmed.contains('-') {
        validate_date(trimmed)?;
        return Ok(trimmed.to_owned());
    }
    let (year_str, month_str) = trimmed
        .split_once('.')
        .ok_or_else(|| Error::Source(format!("invalid Shiller date: {trimmed}")))?;
    if year_str.len() != 4 || !year_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Error::Source(format!("invalid Shiller year: {trimmed}")));
    }
    let year: i32 = year_str
        .parse()
        .map_err(|_| Error::Source(format!("invalid Shiller year: {trimmed}")))?;
    if !(1800..=2100).contains(&year) {
        return Err(Error::Source(format!(
            "Shiller year outside supported range: {trimmed}"
        )));
    }
    let month = parse_shiller_month(month_str, trimmed)?;
    let day = month_end_day(year, month)?;
    let formatted = format!("{year:04}-{month:02}-{day:02}");
    validate_date(&formatted)?;
    Ok(formatted)
}

fn is_missing_marker(text: &str) -> bool {
    let t = text.trim();
    t.is_empty()
        || t == "."
        || t.eq_ignore_ascii_case("na")
        || t.eq_ignore_ascii_case("n/a")
        || t.eq_ignore_ascii_case("null")
}

fn parse_decimal_text(text: &str) -> Result<Decimal> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_DECIMAL_LEN {
        return Err(Error::Source("numeric field exceeds length limit".into()));
    }
    Decimal::from_str_exact(trimmed)
        .ok()
        .or_else(|| {
            trimmed
                .contains(['e', 'E'])
                .then(|| Decimal::from_scientific(trimmed).ok())
                .flatten()
        })
        .ok_or_else(|| Error::Source(format!("decimal cannot be represented exactly: {trimmed}")))
}

fn json_scalar_text(value: Option<&Value>) -> Result<Option<String>> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => Ok(Some(number.to_string())),
        Some(Value::String(text)) => {
            if text.len() > parse::MAX_TEXT || text.chars().any(char::is_control) {
                return Err(Error::Source("invalid string scalar in macro JSON".into()));
            }
            Ok(Some(text.clone()))
        }
        Some(_) => Err(Error::Source(
            "expected numeric or string JSON scalar".into(),
        )),
    }
}

fn build_provenance(ctx: &CellContext<'_>, unit: &str, transformation: &str) -> Provenance {
    Provenance {
        payload_hash: ctx.payload.reference.hash.clone(),
        source: ctx.payload.reference.source.clone(),
        location: ctx.location.into(),
        fiscal_period: Some(ctx.date.into()),
        unit: unit.into(),
        retrieved_at: ctx.payload.reference.retrieved_at.clone(),
        transformations: vec![transformation.into()],
    }
}

fn record_missing_gap(
    ctx: &CellContext<'_>,
    subject: &str,
    key: &str,
    cause: &str,
    gaps: &mut Vec<Gap>,
) -> Result<Observation> {
    let reason = format!("{} {key}: {cause}", ctx.date);
    let dataset = match subject {
        SERIES_SP500_EARNINGS_YIELD => Dataset::Sp500EarningsYield,
        SERIES_SHILLER_CAPE => Dataset::ShillerCape,
        _ => ctx.payload.reference.dataset.clone(),
    };
    add_gap(gaps, Some(subject), dataset, "missing_field", &reason)?;
    Ok(Observation::Missing { reason })
}

fn parse_cape_cell(
    raw: Option<&str>,
    ctx: &CellContext<'_>,
    gaps: &mut Vec<Gap>,
) -> Result<Observation> {
    let Some(text) = raw else {
        return record_missing_gap(ctx, SERIES_SHILLER_CAPE, "cape", "absent", gaps);
    };
    if is_missing_marker(text) {
        return record_missing_gap(
            ctx,
            SERIES_SHILLER_CAPE,
            "cape",
            "provider missing marker",
            gaps,
        );
    }
    let amount = parse_decimal_text(text)?;
    if amount <= Decimal::ZERO || amount > Decimal::from(200_i32) {
        return Err(Error::Source(format!(
            "Shiller CAPE out of bounds (0, 200] at {}: {amount}",
            ctx.date
        )));
    }
    Ok(Observation::Value {
        amount,
        provenance: build_provenance(
            ctx,
            "ratio",
            "exact decimal parse; no arithmetic or rounding",
        ),
    })
}

fn validate_earnings_yield_bounds(amount: Decimal, date: &str) -> Result<()> {
    if amount < Decimal::from(-1_i32) || amount > Decimal::ONE {
        return Err(Error::Source(format!(
            "S&P 500 earnings yield out of bounds [-1, 1] at {date}: {amount}"
        )));
    }
    Ok(())
}

fn build_earnings_yield_obs(
    amount: Decimal,
    ctx: &CellContext<'_>,
    transformation: &str,
) -> Result<Observation> {
    validate_earnings_yield_bounds(amount, ctx.date)?;
    Ok(Observation::Value {
        amount,
        provenance: build_provenance(ctx, "ratio", transformation),
    })
}

fn parse_ey_from_pct(text: &str, ctx: &CellContext<'_>) -> Result<Observation> {
    let pct = parse_decimal_text(text)?;
    let amount = pct
        .checked_div(Decimal::from(100_i32))
        .ok_or_else(|| Error::Source("earnings_yield_pct division overflow".into()))?;
    build_earnings_yield_obs(amount, ctx, "earnings_yield_pct / 100")
}

fn parse_ey_from_pe(text: &str, ctx: &CellContext<'_>) -> Result<Observation> {
    let pe = parse_decimal_text(text)?;
    if pe <= Decimal::ZERO {
        return Err(Error::Source(format!(
            "S&P 500 P/E must be positive to derive earnings yield at {}: {pe}",
            ctx.date
        )));
    }
    let amount = Decimal::ONE
        .checked_div(pe)
        .ok_or_else(|| Error::Source("1 / sp500_pe division overflow".into()))?;
    build_earnings_yield_obs(amount, ctx, "1 / sp500_pe")
}

fn resolve_earnings_yield_texts(
    inputs: &EarningsYieldInputs<'_>,
    ctx: &CellContext<'_>,
    gaps: &mut Vec<Gap>,
) -> Result<Observation> {
    if let Some(text) = inputs.ey.filter(|t| !is_missing_marker(t)) {
        let amount = parse_decimal_text(text)?;
        return build_earnings_yield_obs(
            amount,
            ctx,
            "exact decimal parse; no arithmetic or rounding",
        );
    }
    if let Some(text) = inputs.ey_pct.filter(|t| !is_missing_marker(t)) {
        return parse_ey_from_pct(text, ctx);
    }
    if let Some(text) = inputs.pe.filter(|t| !is_missing_marker(t)) {
        return parse_ey_from_pe(text, ctx);
    }
    if inputs.earnings.is_some() && inputs.price.is_some() {
        return derive_earnings_over_price(inputs.earnings, inputs.price, ctx, gaps);
    }
    record_missing_gap(
        ctx,
        SERIES_SP500_EARNINGS_YIELD,
        "earnings_yield",
        "provider missing marker",
        gaps,
    )
}

fn derive_earnings_over_price(
    earnings_raw: Option<&str>,
    price_raw: Option<&str>,
    ctx: &CellContext<'_>,
    gaps: &mut Vec<Gap>,
) -> Result<Observation> {
    let Some(e_text) = earnings_raw.filter(|t| !is_missing_marker(t)) else {
        return record_missing_gap(
            ctx,
            SERIES_SP500_EARNINGS_YIELD,
            "earnings",
            "provider missing marker",
            gaps,
        );
    };
    let Some(p_text) = price_raw.filter(|t| !is_missing_marker(t)) else {
        return record_missing_gap(
            ctx,
            SERIES_SP500_EARNINGS_YIELD,
            "price",
            "provider missing marker",
            gaps,
        );
    };
    let earnings = parse_decimal_text(e_text)?;
    let price = parse_decimal_text(p_text)?;
    if price <= Decimal::ZERO {
        return Err(Error::Source(format!(
            "S&P 500 price must be positive to derive earnings yield at {}: {price}",
            ctx.date
        )));
    }
    let amount = earnings
        .checked_div(price)
        .ok_or_else(|| Error::Source("earnings / sp500_price division overflow".into()))?;
    build_earnings_yield_obs(amount, ctx, "earnings / sp500_price")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(dataset: Dataset, source: &str, bytes: &[u8]) -> Result<RawPayload> {
        RawPayload::new(
            source,
            dataset,
            None,
            "2026-12-10T00:00:00Z",
            bytes.to_vec(),
        )
    }

    fn series_of(series_id: &str, date: &str, amount: Decimal, unit: &str) -> MacroSeries {
        MacroSeries {
            series_id: series_id.into(),
            observations: vec![DatedObservation {
                date: date.into(),
                value: Observation::Value {
                    amount,
                    provenance: Provenance {
                        payload_hash: "0".repeat(64),
                        source: "synthetic".into(),
                        location: "/rows/0".into(),
                        fiscal_period: Some(date.into()),
                        unit: unit.into(),
                        retrieved_at: "2026-12-10T00:00:00Z".into(),
                        transformations: vec![format!("series:{series_id}")],
                    },
                },
            }],
        }
    }

    #[test]
    fn shiller_yyyy_mm_dates_convert_to_month_end_with_leap_and_october_handling() -> Result<()> {
        assert_eq!(normalize_shiller_date("2026.11")?, "2026-11-30");
        assert_eq!(normalize_shiller_date("2026.01")?, "2026-01-31");
        assert_eq!(normalize_shiller_date("2026.02")?, "2026-02-28");
        assert_eq!(normalize_shiller_date("2024.02")?, "2024-02-29");
        assert_eq!(normalize_shiller_date("1900.02")?, "1900-02-28");
        assert_eq!(normalize_shiller_date("2000.02")?, "2000-02-29");
        assert_eq!(normalize_shiller_date("2026.1")?, "2026-10-31");
        assert_eq!(normalize_shiller_date("2026-11-30")?, "2026-11-30");
        assert!(normalize_shiller_date("2026.2").is_err());
        assert!(normalize_shiller_date("2026.13").is_err());
        assert!(normalize_shiller_date("2026.00").is_err());
        assert!(normalize_shiller_date("").is_err());
        Ok(())
    }

    #[test]
    fn parses_shiller_cape_csv_with_classic_dates_filtering_and_validation() -> Result<()> {
        let csv_data = b"date,cape\n2024.02,33.5\n2026.01,35.1\n2026.1,36.2\n2026.12,37.0\n";
        let payload = raw(Dataset::ShillerCape, "shiller", csv_data)?;
        let mut gaps = Vec::new();
        let series = parse_shiller_cape_csv(&payload, "2026-11-30", &mut gaps)?;
        assert_eq!(series.series_id, SERIES_SHILLER_CAPE);
        assert_eq!(series.observations.len(), 3);
        assert!(gaps.is_empty());

        let first = series
            .observations
            .first()
            .ok_or_else(|| Error::Invalid("missing first CAPE".into()))?;
        assert_eq!(first.date, "2024-02-29");
        assert_eq!(first.value.amount(), Some(Decimal::new(335, 1)));
        match &first.value {
            Observation::Value { provenance, .. } => {
                assert_eq!(provenance.unit, "ratio");
                assert_eq!(provenance.location, "/rows/0");
                assert_eq!(provenance.fiscal_period.as_deref(), Some("2024-02-29"));
            }
            _ => return Err(Error::Invalid("expected Observation::Value".into())),
        }

        let third = series
            .observations
            .get(2)
            .ok_or_else(|| Error::Invalid("missing third CAPE".into()))?;
        assert_eq!(third.date, "2026-10-31");
        assert_eq!(third.value.amount(), Some(Decimal::new(362, 1)));

        let dup = raw(
            Dataset::ShillerCape,
            "shiller",
            b"date,cape\n2026.1,31.0\n2026-10-31,32.0\n",
        )?;
        assert!(parse_shiller_cape_csv(&dup, "2026-12-10", &mut gaps).is_err());
        let oob = raw(
            Dataset::ShillerCape,
            "shiller",
            b"date,cape\n2026-11-30,200.01\n",
        )?;
        assert!(parse_shiller_cape_csv(&oob, "2026-12-10", &mut gaps).is_err());
        let zero = raw(
            Dataset::ShillerCape,
            "shiller",
            b"date,cape\n2026-11-30,0\n",
        )?;
        assert!(parse_shiller_cape_csv(&zero, "2026-12-10", &mut gaps).is_err());
        Ok(())
    }

    #[test]
    fn parses_shiller_cape_json_array_and_observations_object() -> Result<()> {
        let json_obj = br#"{"observations":[{"date":"2026-10-31","cape":"34.2"},{"date":"2026-12-31","cape":"35.0"}]}"#;
        let payload = raw(Dataset::ShillerCape, "shiller", json_obj)?;
        let mut gaps = Vec::new();
        let series = parse_shiller_cape_json(&payload, "2026-12-10", &mut gaps)?;
        assert_eq!(series.series_id, SERIES_SHILLER_CAPE);
        assert_eq!(series.observations.len(), 1);
        let obs = series
            .observations
            .first()
            .ok_or_else(|| Error::Invalid("missing CAPE JSON".into()))?;
        assert_eq!(obs.date, "2026-10-31");
        assert_eq!(obs.value.amount(), Some(Decimal::new(342, 1)));

        let arr_payload = raw(
            Dataset::ShillerCape,
            "shiller",
            br#"[{"date":"2026.1","cape":28.5}]"#,
        )?;
        let arr_series = parse_shiller_cape_json(&arr_payload, "2026-12-10", &mut gaps)?;
        let arr_obs = arr_series
            .observations
            .first()
            .ok_or_else(|| Error::Invalid("missing CAPE array".into()))?;
        assert_eq!(arr_obs.date, "2026-10-31");
        assert_eq!(arr_obs.value.amount(), Some(Decimal::new(285, 1)));
        Ok(())
    }

    #[test]
    fn parses_sp500_earnings_yield_direct_pct_and_inverse_pe() -> Result<()> {
        let payload = raw(
            Dataset::Sp500EarningsYield,
            "shiller",
            b"date,earnings_yield\n2026-11-30,0.042\n2026-10-31,-0.05\n",
        )?;
        let mut gaps = Vec::new();
        let series = parse_sp500_earnings_yield_csv(&payload, "2026-12-10", &mut gaps)?;
        assert_eq!(series.series_id, SERIES_SP500_EARNINGS_YIELD);
        assert_eq!(series.observations.len(), 2);
        let second = series
            .observations
            .get(1)
            .ok_or_else(|| Error::Invalid("missing E/P".into()))?;
        assert_eq!(second.date, "2026-11-30");
        assert_eq!(second.value.amount(), Some(Decimal::new(42, 3)));

        let pct_payload = raw(
            Dataset::Sp500EarningsYield,
            "shiller",
            b"date,earnings_yield_pct\n2026-11-30,4.2\n",
        )?;
        let pct_series = parse_sp500_earnings_yield_csv(&pct_payload, "2026-12-10", &mut gaps)?;
        assert_eq!(
            pct_series
                .observations
                .first()
                .and_then(|o| o.value.amount()),
            Some(Decimal::new(42, 3))
        );

        let pe_payload = raw(
            Dataset::Sp500EarningsYield,
            "shiller",
            br#"{"observations":[{"date":"2026-11-30","pe":"25"}]}"#,
        )?;
        let pe_series = parse_sp500_earnings_yield_json(&pe_payload, "2026-12-10", &mut gaps)?;
        let pe_obs = pe_series
            .observations
            .first()
            .ok_or_else(|| Error::Invalid("missing PE-derived E/P".into()))?;
        assert_eq!(pe_obs.value.amount(), Some(Decimal::new(4, 2)));
        match &pe_obs.value {
            Observation::Value { provenance, .. } => {
                assert_eq!(provenance.unit, "ratio");
                assert!(
                    provenance
                        .transformations
                        .iter()
                        .any(|t| t == "1 / sp500_pe")
                );
            }
            _ => return Err(Error::Invalid("expected Observation::Value".into())),
        }

        let bad_payload = raw(
            Dataset::Sp500EarningsYield,
            "shiller",
            b"date,earnings_yield\n2026-11-30,1.01\n",
        )?;
        assert!(parse_sp500_earnings_yield_csv(&bad_payload, "2026-12-10", &mut gaps).is_err());
        Ok(())
    }

    #[test]
    fn parses_shiller_bundle_csv_into_cape_and_earnings_yield() -> Result<()> {
        let payload = raw(
            Dataset::ShillerCape,
            "shiller",
            b"date,price,earnings,cape\n2026.11,5000,250,34.5\n",
        )?;
        let mut gaps = Vec::new();
        let (cape, ey) = parse_shiller_bundle_csv(&payload, "2026-12-10", &mut gaps)?;
        assert_eq!(cape.series_id, SERIES_SHILLER_CAPE);
        assert_eq!(ey.series_id, SERIES_SP500_EARNINGS_YIELD);
        assert_eq!(
            cape.observations.first().and_then(|o| o.value.amount()),
            Some(Decimal::new(345, 1))
        );
        assert_eq!(
            ey.observations.first().and_then(|o| o.value.amount()),
            Some(Decimal::new(5, 2))
        );
        Ok(())
    }

    #[test]
    fn request_builders_and_required_fred_series_match_conventions() -> Result<()> {
        let cape_req = shiller_cape_request("ie_data.csv");
        assert_eq!(cape_req.dataset, Dataset::ShillerCape);
        assert!(cape_req.service == Service::Shiller);
        assert_eq!(cape_req.endpoint, "ie_data.csv");

        let ey_req = sp500_earnings_yield_request("sp500_ep.csv");
        assert_eq!(ey_req.dataset, Dataset::Sp500EarningsYield);
        assert!(ey_req.service == Service::Shiller);
        assert_eq!(ey_req.endpoint, "sp500_ep.csv");

        assert_eq!(
            required_fred_series(),
            ["BAMLC0A0CMEY", "DGS10", "DTB3", "DGS3MO", "CPIAUCSL"]
        );
        Ok(())
    }

    #[test]
    fn evaluate_macro_triggers_handles_defensive_locks_hurdle_tbill_fallback_and_staleness()
    -> Result<()> {
        let policy = Filter4Policy::default();
        let as_of = "2026-12-10";

        // 1. Defensive lock via CAPE > 30 even when S&P E/P >= DGS10, plus IG hurdle > 6%.
        let cape_lock = vec![
            series_of(
                SERIES_IG_YIELD,
                "2026-12-09",
                Decimal::new(525, 2),
                "percent",
            ),
            series_of(
                SERIES_TREASURY_10Y,
                "2026-12-09",
                Decimal::new(420, 2),
                "percent",
            ),
            series_of(
                SERIES_TBILL_3M,
                "2026-12-09",
                Decimal::new(450, 2),
                "percent",
            ),
            series_of(
                SERIES_SHILLER_CAPE,
                "2026-11-30",
                Decimal::new(340, 1),
                "ratio",
            ),
            series_of(
                SERIES_SP500_EARNINGS_YIELD,
                "2026-11-30",
                Decimal::new(48, 3),
                "ratio",
            ),
        ];
        let summary = evaluate_macro_triggers(&cape_lock, as_of, &policy, 5, 45)?;
        assert_eq!(summary.defensive_market, DefensiveMarketStatus::Defensive);
        assert_eq!(summary.fcf_yield_hurdle, Some(Decimal::new(675, 4)));
        assert_eq!(
            summary.tbill_3m,
            Some(TbillObservation {
                series: TbillSeries::Dtb3,
                yield_pct: Decimal::new(450, 2),
            })
        );
        assert_eq!(
            summary.tbill_3m.map(|t| t.series.as_str()),
            Some(SERIES_TBILL_3M)
        );
        assert_eq!(
            summary.cape,
            Some(DatedRatio {
                value: Decimal::new(340, 1),
                date: "2026-11-30".into(),
            })
        );
        assert_eq!(
            summary.sp500_earnings_yield,
            Some(DatedRatio {
                value: Decimal::new(48, 3),
                date: "2026-11-30".into(),
            })
        );
        assert!(summary.defensive_reasons.iter().any(|r| r.contains("CAPE")));

        // 2. Defensive lock via S&P E/P < DGS10 / 100, DGS3MO fallback when DTB3 is stale, and 6% floor.
        let ep_lock = vec![
            series_of(
                SERIES_IG_YIELD,
                "2026-12-09",
                Decimal::new(400, 2),
                "percent",
            ),
            series_of(
                SERIES_TREASURY_10Y,
                "2026-12-09",
                Decimal::new(450, 2),
                "percent",
            ),
            series_of(
                SERIES_TBILL_3M,
                "2026-11-02",
                Decimal::new(410, 2),
                "percent",
            ),
            series_of(
                SERIES_TBILL_3M_CMT,
                "2026-12-09",
                Decimal::new(430, 2),
                "percent",
            ),
            series_of(
                SERIES_SHILLER_CAPE,
                "2026-11-30",
                Decimal::new(250, 1),
                "ratio",
            ),
            series_of(
                SERIES_SP500_EARNINGS_YIELD,
                "2026-11-30",
                Decimal::new(40, 3),
                "ratio",
            ),
        ];
        let ep_summary = evaluate_macro_triggers(&ep_lock, as_of, &policy, 5, 45)?;
        assert_eq!(
            ep_summary.defensive_market,
            DefensiveMarketStatus::Defensive
        );
        assert_eq!(ep_summary.fcf_yield_hurdle, Some(Decimal::new(6, 2)));
        assert_eq!(
            ep_summary.tbill_3m,
            Some(TbillObservation {
                series: TbillSeries::Dgs3Mo,
                yield_pct: Decimal::new(430, 2),
            })
        );
        assert_eq!(
            ep_summary.tbill_3m.map(|t| t.series.as_str()),
            Some(SERIES_TBILL_3M_CMT)
        );

        // 3. Non-defensive when both CAPE <= 30 and S&P E/P >= DGS10 / 100.
        let clear = vec![
            series_of(
                SERIES_TREASURY_10Y,
                "2026-12-09",
                Decimal::new(400, 2),
                "percent",
            ),
            series_of(
                SERIES_SHILLER_CAPE,
                "2026-11-30",
                Decimal::new(300, 1),
                "ratio",
            ),
            series_of(
                SERIES_SP500_EARNINGS_YIELD,
                "2026-11-30",
                Decimal::new(40, 3),
                "ratio",
            ),
        ];
        assert_eq!(
            evaluate_macro_triggers(&clear, as_of, &policy, 5, 45)?.defensive_market,
            DefensiveMarketStatus::NonDefensive
        );

        // 4. Staleness: expired yields & CAPE return None and Indeterminate status.
        let stale = evaluate_macro_triggers(&clear, as_of, &policy, 0, 5)?;
        assert_eq!(stale.treasury_10y_pct, None);
        assert_eq!(stale.cape, None);
        assert_eq!(stale.sp500_earnings_yield, None);
        assert_eq!(stale.defensive_market, DefensiveMarketStatus::Indeterminate);
        assert!(
            stale
                .defensive_reasons
                .iter()
                .any(|r| r.contains("SHILLER_CAPE"))
        );
        Ok(())
    }

    #[test]
    fn csv_column_count_limit_rejects_excess_headers() -> Result<()> {
        let mut header = String::from("date,cape");
        let mut row = String::from("2026-11-30,30.0");
        for idx in 0..63 {
            header.push_str(&format!(",extra_{idx}"));
            row.push_str(",1");
        }
        let csv_bytes = format!("{header}\n{row}\n").into_bytes();
        let payload = raw(Dataset::ShillerCape, "shiller", &csv_bytes)?;
        let mut gaps = Vec::new();
        let err = parse_shiller_cape_csv(&payload, "2026-12-10", &mut gaps);
        assert!(matches!(err, Err(Error::Limit(_))));
        Ok(())
    }

    #[test]
    fn trading_day_age_computes_deterministic_weekdays_across_calendar_ranges() -> Result<()> {
        assert_eq!(trading_day_age("2026-12-10", "2026-12-10")?, 0);
        assert_eq!(trading_day_age("2026-12-09", "2026-12-10")?, 1);
        assert_eq!(trading_day_age("2026-12-04", "2026-12-07")?, 1);
        assert_eq!(trading_day_age("1985-05-01", "1985-05-03")?, 2);
        assert!(trading_day_age("2026-12-11", "2026-12-10").is_err());
        Ok(())
    }

    #[test]
    fn missing_markers_emit_missing_observations_and_gaps() -> Result<()> {
        let payload = raw(
            Dataset::ShillerCape,
            "shiller",
            b"date,price,earnings,cape\n2026.11,5000,NA,.\n",
        )?;
        let mut gaps = Vec::new();
        let (cape, ey) = parse_shiller_bundle_csv(&payload, "2026-12-10", &mut gaps)?;
        assert_eq!(gaps.len(), 2);
        assert!(matches!(
            cape.observations.first().map(|o| &o.value),
            Some(Observation::Missing { .. })
        ));
        assert!(matches!(
            ey.observations.first().map(|o| &o.value),
            Some(Observation::Missing { .. })
        ));
        Ok(())
    }

    #[test]
    fn tbill_series_and_summary_serde_roundtrip_preserve_values() -> Result<()> {
        assert_eq!(TbillSeries::Dtb3.as_str(), SERIES_TBILL_3M);
        assert_eq!(TbillSeries::Dgs3Mo.as_str(), SERIES_TBILL_3M_CMT);
        let summary = MacroValuationSummary {
            ig_yield_pct: Some(Decimal::new(500, 2)),
            treasury_10y_pct: Some(Decimal::new(410, 2)),
            tbill_3m: Some(TbillObservation {
                series: TbillSeries::Dtb3,
                yield_pct: Decimal::new(445, 2),
            }),
            cape: Some(DatedRatio {
                value: Decimal::new(295, 1),
                date: "2026-11-30".into(),
            }),
            sp500_earnings_yield: Some(DatedRatio {
                value: Decimal::new(45, 3),
                date: "2026-11-30".into(),
            }),
            fcf_yield_hurdle: Some(Decimal::new(65, 3)),
            defensive_market: DefensiveMarketStatus::NonDefensive,
            defensive_reasons: vec!["ok".into()],
        };
        let encoded = serde_json::to_string(&summary)?;
        let decoded: MacroValuationSummary = serde_json::from_str(&encoded)?;
        assert_eq!(decoded, summary);
        Ok(())
    }

    #[test]
    fn parse_shiller_ie_data_xls_rejects_invalid_workbook_and_formats_dates() -> Result<()> {
        let bad = raw(
            Dataset::ShillerCape,
            "ie_data.xls",
            b"not an excel workbook",
        )?;
        let mut gaps = Vec::new();
        assert!(matches!(
            parse_shiller_ie_data_xls(&bad, "2026-12-10", &mut gaps),
            Err(Error::Source(_))
        ));
        assert_eq!(
            xls_date_text(&calamine::Data::Float(2026.01)).as_deref(),
            Some("2026.01")
        );
        assert_eq!(
            xls_date_text(&calamine::Data::Float(2026.1)).as_deref(),
            Some("2026.10")
        );
        assert_eq!(
            xls_date_text(&calamine::Data::String(" 2025.12 ".into())).as_deref(),
            Some("2025.12")
        );
        Ok(())
    }
}

#[cfg(test)]
mod proptests {
    use proptest::prelude::*;
    use rust_decimal::Decimal;

    use super::{
        DefensiveMarketStatus, SERIES_IG_YIELD, SERIES_SHILLER_CAPE, SERIES_SP500_EARNINGS_YIELD,
        SERIES_TREASURY_10Y, evaluate_macro_triggers,
    };
    use crate::{
        model::{DatedObservation, MacroSeries, Observation, Provenance},
        policy::Filter4Policy,
    };

    fn test_series(id: &str, date: &str, value: Decimal, unit: &str) -> MacroSeries {
        MacroSeries {
            series_id: id.into(),
            observations: vec![DatedObservation {
                date: date.into(),
                value: Observation::Value {
                    amount: value,
                    provenance: Provenance {
                        source: "proptest".into(),
                        location: id.into(),
                        retrieved_at: "2026-12-09T00:00:00Z".into(),
                        payload_hash: "0".repeat(64),
                        fiscal_period: None,
                        unit: unit.into(),
                        transformations: Vec::new(),
                    },
                },
            }],
        }
    }

    proptest! {
        #[test]
        fn macro_triggers_cover_custom_policies_sub_bps_indeterminate_and_tbill_precedence(
            ig_micro in proptest::option::of(0_i64..=250_000_i64),
            dgs10_bps in proptest::option::of(0_i64..=2_500_i64),
            dgs3mo_bps in proptest::option::of(1_i64..=2_500_i64),
            dtb3_bps in proptest::option::of(1_i64..=2_500_i64),
            cape_x10 in proptest::option::of(50_i64..=600_i64),
            ey_bps in proptest::option::of(50_i64..=2_000_i64),
            spread_bps in 50_i64..=400_i64,
            min_hurdle_bps in 300_i64..=1_200_i64,
            cape_stale in any::<bool>(),
        ) {
            let mut policy = Filter4Policy::default();
            policy.fcf_spread_over_ig = Decimal::new(spread_bps, 4);
            policy.min_fcf_yield = Decimal::new(min_hurdle_bps, 4);
            let mut series = Vec::new();
            if let Some(ig) = ig_micro {
                series.push(test_series(SERIES_IG_YIELD, "2026-12-08", Decimal::new(ig, 4), "percent"));
            }
            if let Some(y10) = dgs10_bps {
                series.push(test_series(SERIES_TREASURY_10Y, "2026-12-08", Decimal::new(y10, 2), "percent"));
            }
            if let Some(y3m) = dgs3mo_bps {
                series.push(test_series(super::SERIES_TBILL_3M_CMT, "2026-12-08", Decimal::new(y3m, 2), "percent"));
            }
            if let Some(tb3) = dtb3_bps {
                series.push(test_series(super::SERIES_TBILL_3M, "2026-12-08", Decimal::new(tb3, 2), "percent"));
            }
            let cape_date = if cape_stale { "2025-01-31" } else { "2026-11-30" };
            if let Some(c) = cape_x10 {
                series.push(test_series(SERIES_SHILLER_CAPE, cape_date, Decimal::new(c, 1), "ratio"));
            }
            if let Some(ey) = ey_bps {
                series.push(test_series(SERIES_SP500_EARNINGS_YIELD, "2026-11-30", Decimal::new(ey, 4), "ratio"));
            }
            let summary = evaluate_macro_triggers(&series, "2026-12-09", &policy, 10, 90);
            prop_assert!(summary.is_ok());
            if let Ok(summary) = summary {
                match ig_micro {
                    None => prop_assert_eq!(summary.fcf_yield_hurdle, None),
                    Some(ig) => {
                        let expected = (Decimal::new(ig, 6) + policy.fcf_spread_over_ig)
                            .max(policy.min_fcf_yield);
                        prop_assert_eq!(summary.fcf_yield_hurdle, Some(expected));
                    }
                }
                match (dgs3mo_bps, dtb3_bps) {
                    (Some(y3m), _) => {
                        prop_assert_eq!(summary.tbill_3m.map(|t| t.series), Some(super::TbillSeries::Dgs3Mo));
                        prop_assert_eq!(summary.tbill_3m.map(|t| t.yield_pct), Some(Decimal::new(y3m, 2)));
                    }
                    (None, Some(tb3)) => {
                        prop_assert_eq!(summary.tbill_3m.map(|t| t.series), Some(super::TbillSeries::Dtb3));
                        prop_assert_eq!(summary.tbill_3m.map(|t| t.yield_pct), Some(Decimal::new(tb3, 2)));
                    }
                    (None, None) => prop_assert_eq!(summary.tbill_3m, None),
                }
                let cape_eff = if cape_stale { None } else { cape_x10 };
                let cape_def = cape_eff.map(|c| Decimal::new(c, 1) > policy.defensive_cape);
                let ey_def = ey_bps
                    .zip(dgs10_bps)
                    .map(|(ey, y10)| Decimal::new(ey, 4) < Decimal::new(y10, 4));
                let expected_status = match (cape_def, ey_def) {
                    (Some(true), _) | (_, Some(true)) => DefensiveMarketStatus::Defensive,
                    (Some(false), Some(false)) => DefensiveMarketStatus::NonDefensive,
                    _ => DefensiveMarketStatus::Indeterminate,
                };
                prop_assert_eq!(summary.defensive_market, expected_status);
            }
        }
    }
}
