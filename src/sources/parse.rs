//! Pure parsers at the untrusted source boundary. No floating point conversion.

use std::collections::BTreeMap;

use rust_decimal::Decimal;
use serde_json::Value;

use crate::error::{Error, Result};
use crate::model::{
    Dataset, Gap, MAX_GAPS, Observation, PayloadRef, Provenance, RawPayload, validate_date,
};

pub(super) const MAX_TEXT: usize = 512;

pub(super) fn add_gap(
    gaps: &mut Vec<Gap>,
    subject: Option<&str>,
    dataset: Dataset,
    code: &str,
    detail: impl Into<String>,
) -> Result<()> {
    if gaps.len() >= MAX_GAPS {
        return Err(Error::Limit("source gap count".into()));
    }
    gaps.try_reserve(1)
        .map_err(|_| Error::Limit("gap allocation".into()))?;
    gaps.push(Gap {
        subject: subject.map(str::to_owned),
        dataset,
        code: code.into(),
        detail: detail.into(),
    });
    Ok(())
}

pub(super) fn json(payload: &RawPayload) -> Result<Value> {
    let value: Value = serde_json::from_slice(&payload.bytes)
        .map_err(|_| Error::Source("invalid JSON; received bytes retained".into()))?;
    if value.get("Error Message").is_some()
        || value.get("error").is_some()
        || value.get("error_message").is_some()
    {
        return Err(Error::Source(
            "provider error object; entitlement or request failure; received bytes retained".into(),
        ));
    }
    Ok(value)
}

pub(super) fn rows(value: &Value, max: usize) -> Result<&[Value]> {
    let rows = value
        .as_array()
        .ok_or_else(|| Error::Source("expected provider JSON array".into()))?;
    if rows.len() > max {
        return Err(Error::Limit(format!("provider array exceeds {max} rows")));
    }
    Ok(rows)
}

pub(super) fn string(value: &Value, key: &str) -> Option<String> {
    let text = value.get(key)?.as_str()?.trim();
    if text.is_empty() || text.len() > MAX_TEXT || text.chars().any(char::is_control) {
        None
    } else {
        Some(text.to_owned())
    }
}

pub(super) fn required_string(value: &Value, key: &str) -> Result<String> {
    string(value, key).ok_or_else(|| Error::Source(format!("missing or invalid {key}")))
}

pub(super) fn ticker(value: &str) -> Result<String> {
    if value.is_empty()
        || value.len() > 20
        || !value.bytes().all(|byte| {
            byte.is_ascii_uppercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'-')
        })
    {
        return Err(Error::Invalid(
            "ticker must be 1–20 uppercase ASCII letters, digits, dot or hyphen".into(),
        ));
    }
    Ok(value.into())
}

pub(super) fn cik(value: Option<&Value>) -> Option<String> {
    let value = value?;
    let text = match value {
        Value::String(text) => text.trim().to_owned(),
        Value::Number(number) => number.to_string(),
        _ => return None,
    };
    if text.is_empty() || text.len() > 10 || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    match text.parse::<u64>() {
        Ok(number) if number > 0 => Some(format!("{number:010}")),
        Ok(_) | Err(_) => None,
    }
}

pub(super) fn date(value: &Value, key: &str) -> Result<String> {
    let date = required_string(value, key)?;
    validate_date(&date)?;
    Ok(date)
}

pub(super) struct NumericContext<'a> {
    pub reference: &'a PayloadRef,
    pub subject: &'a str,
    pub period: &'a str,
    pub location: &'a str,
    pub unit: &'a str,
}

pub(super) fn number(
    value: Option<&Value>,
    key: &str,
    context: &NumericContext<'_>,
    gaps: &mut Vec<Gap>,
) -> Result<Observation> {
    let Some(value) = value else {
        return missing_number(key, context, "missing_field", "absent", gaps);
    };
    let text = match value {
        Value::Null => return missing_number(key, context, "missing_field", "null", gaps),
        Value::Number(number) => number.to_string(),
        Value::String(text) if text.trim() == "." || text.trim().is_empty() => {
            return missing_number(
                key,
                context,
                "missing_field",
                "provider missing marker",
                gaps,
            );
        }
        Value::String(text) if text.len() <= 128 => text.clone(),
        _ => return missing_number(key, context, "invalid_field", "not a decimal", gaps),
    };
    let trimmed = text.trim();
    let parsed = Decimal::from_str_exact(trimmed).ok().or_else(|| {
        trimmed
            .contains(['e', 'E'])
            .then(|| Decimal::from_scientific(trimmed).ok())
            .flatten()
    });
    match parsed {
        Some(amount) => Ok(Observation::Value {
            amount,
            provenance: provenance(context, key),
        }),
        None => missing_number(
            key,
            context,
            "invalid_field",
            "decimal cannot be represented exactly",
            gaps,
        ),
    }
}

fn provenance(context: &NumericContext<'_>, key: &str) -> Provenance {
    Provenance {
        payload_hash: context.reference.hash.clone(),
        source: context.reference.source.clone(),
        location: format!("{}/{key}", context.location),
        fiscal_period: Some(context.period.into()),
        unit: context.unit.into(),
        retrieved_at: context.reference.retrieved_at.clone(),
        transformations: vec!["exact decimal parse; no arithmetic or rounding".into()],
    }
}

fn missing_number(
    key: &str,
    context: &NumericContext<'_>,
    code: &str,
    cause: &str,
    gaps: &mut Vec<Gap>,
) -> Result<Observation> {
    let reason = format!("{} {key}: {cause}", context.period);
    add_gap(
        gaps,
        Some(context.subject),
        context.reference.dataset.clone(),
        code,
        &reason,
    )?;
    Ok(Observation::Missing { reason })
}

pub(super) fn fields(
    value: &Value,
    keys: &[&str],
    context: &NumericContext<'_>,
    gaps: &mut Vec<Gap>,
) -> Result<BTreeMap<String, Observation>> {
    if keys.len() > 64 {
        return Err(Error::Limit("numeric field list".into()));
    }
    let mut result = BTreeMap::new();
    for key in keys {
        let unit = if *key == "weightedAverageShsOutDil" {
            "shares"
        } else {
            context.unit
        };
        let field_context = NumericContext { unit, ..*context };
        let observation = number(value.get(key), key, &field_context, gaps)?;
        if result.insert((*key).into(), observation).is_some() {
            return Err(Error::Integrity("duplicate source field mapping".into()));
        }
    }
    Ok(result)
}

pub(super) fn fiscal_year(value: &Value) -> Result<i32> {
    let raw = value
        .get("fiscalYear")
        .or_else(|| value.get("calendarYear"))
        .ok_or_else(|| Error::Source("missing fiscalYear".into()))?;
    let text = match raw {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        _ => return Err(Error::Source("invalid fiscalYear".into())),
    };
    let year = text
        .parse::<i32>()
        .map_err(|_| Error::Source("invalid fiscalYear".into()))?;
    if !(1900..=9999).contains(&year) {
        return Err(Error::Source("fiscalYear outside supported range".into()));
    }
    Ok(year)
}
