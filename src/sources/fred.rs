//! FRED observations as reported, without annualization or vintage inference.
//!
//! Endpoint: <https://api.stlouisfed.org/fred/series/observations>.
//! Schema: <https://fred.stlouisfed.org/docs/api/fred/series_observations.html>.
//! Units: <https://fred.stlouisfed.org/series/BAMLC0A0CMEY> and
//! <https://fred.stlouisfed.org/series/CPIAUCSL> (verified 2026-12-03).

use std::collections::BTreeSet;

use serde_json::Value;

use crate::error::{Error, Result};
use crate::model::{DatedObservation, Gap, MacroSeries, RawPayload, validate_date};

use super::parse::{self, NumericContext, add_gap};

pub(super) const MAX_OBSERVATIONS: usize = 20_000;

pub(super) fn series(
    payload: &RawPayload,
    series_id: &str,
    as_of: &str,
    gaps: &mut Vec<Gap>,
) -> Result<MacroSeries> {
    validate_date(as_of)?;
    let value = parse::json(payload)?;
    let observations = value
        .get("observations")
        .ok_or_else(|| Error::Source("FRED observations absent".into()))?;
    let rows = parse::rows(observations, MAX_OBSERVATIONS)?;
    if let Some(count) = value.get("count").and_then(Value::as_u64) {
        let returned =
            u64::try_from(rows.len()).map_err(|_| Error::Limit("FRED observation count".into()))?;
        if count > returned {
            add_gap(
                gaps,
                Some(series_id),
                payload.reference.dataset.clone(),
                "series_truncated",
                "FRED reported more observations than this bounded response; no pagination implemented",
            )?;
        }
    }
    let unit = match series_id {
        "BAMLC0A0CMEY" | "DGS10" | "DGS3MO" | "DTB3" => "percent",
        "CPIAUCSL" => "index_1982_1984_100",
        _ => return Err(Error::Invalid("unsupported FRED series".into())),
    };
    let mut result = Vec::new();
    let mut dates = BTreeSet::new();
    result
        .try_reserve(rows.len())
        .map_err(|_| Error::Limit("FRED observation allocation".into()))?;
    for (index, row) in rows.iter().enumerate() {
        let date = parse::date(row, "date")?;
        if date.as_str() > as_of {
            continue;
        }
        if !dates.insert(date.clone()) {
            return Err(Error::Source("duplicate FRED observation date".into()));
        }
        let location = format!("/observations/{index}");
        let context = NumericContext {
            reference: &payload.reference,
            subject: series_id,
            period: &date,
            location: &location,
            unit,
        };
        let value = parse::number(row.get("value"), "value", &context, gaps)?;
        result.push(DatedObservation { date, value });
    }
    result.sort_by(|left, right| left.date.cmp(&right.date));
    if result.is_empty() {
        add_gap(
            gaps,
            Some(series_id),
            payload.reference.dataset.clone(),
            "empty_dataset",
            "no FRED observations on or before as_of",
        )?;
    }
    Ok(MacroSeries {
        series_id: series_id.into(),
        observations: result,
    })
}
