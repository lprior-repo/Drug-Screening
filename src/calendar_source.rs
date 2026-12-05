//! Rust-only regeneration of the pinned XNYS session artifact.
use crate::error::{Error, Result};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use time::{Date, Weekday};

const CLOSED_WEEKDAYS: &str = include_str!("../data-sources/xnys-closed-weekdays.txt");
pub const PINNED_XNYS_SHA256: &str =
    "f1bbab29eae7342dc8502d320a8f3d7a8e7567d33b4828ab348fecf64f886945";
pub const PINNED_XNYS_SESSION_COUNT: usize = 11_577;

/// Rebuild the exact committed session file from its sorted weekday-closure data.
pub fn generate_xnys_sessions() -> Result<String> {
    let date_format = time::format_description::parse_borrowed::<2>("[year]-[month]-[day]")
        .map_err(|error| Error::Invalid(format!("calendar date format: {error}")))?;
    let start = Date::parse("1990-01-01", &date_format)
        .map_err(|error| Error::Invalid(format!("calendar start date: {error}")))?;
    let end = Date::parse("2035-12-31", &date_format)
        .map_err(|error| Error::Invalid(format!("calendar end date: {error}")))?;
    let mut closures = BTreeSet::new();
    let mut previous = None;
    for text in CLOSED_WEEKDAYS.lines() {
        let date = Date::parse(text, &date_format)
            .map_err(|error| Error::Invalid(format!("invalid closure date {text}: {error}")))?;
        if previous.is_some_and(|prior| prior >= date) {
            return Err(Error::Integrity(format!(
                "closure dates are not strictly increasing at {text}"
            )));
        }
        if date < start || date > end || !is_weekday(date.weekday()) {
            return Err(Error::Integrity(format!(
                "closure date is outside range or not a weekday: {text}"
            )));
        }
        if !closures.insert(date) {
            return Err(Error::Integrity(format!("duplicate closure date: {text}")));
        }
        previous = Some(date);
    }

    let mut output = String::with_capacity(PINNED_XNYS_SESSION_COUNT.saturating_mul(11));
    let mut date = start;
    loop {
        if is_weekday(date.weekday()) && !closures.contains(&date) {
            output.push_str(&date.to_string());
            output.push('\n');
        }
        if date == end {
            break;
        }
        date = date
            .next_day()
            .ok_or_else(|| Error::Integrity("calendar ended before configured range".into()))?;
    }
    if output.lines().count() != PINNED_XNYS_SESSION_COUNT {
        return Err(Error::Integrity(format!(
            "generated session count is {}, expected {PINNED_XNYS_SESSION_COUNT}",
            output.lines().count()
        )));
    }
    let digest = format!("{:x}", Sha256::digest(output.as_bytes()));
    if digest != PINNED_XNYS_SHA256 {
        return Err(Error::Integrity(format!(
            "generated SHA-256 {digest} does not match pinned {PINNED_XNYS_SHA256}"
        )));
    }
    Ok(output)
}

fn is_weekday(day: Weekday) -> bool {
    matches!(
        day,
        Weekday::Monday
            | Weekday::Tuesday
            | Weekday::Wednesday
            | Weekday::Thursday
            | Weekday::Friday
    )
}
