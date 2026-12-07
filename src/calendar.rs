//! XNYS regular trading sessions; the list and its version travel with the binary.
use crate::{
    error::{Error, Result},
    model::validate_date,
};
use std::sync::OnceLock;

const SESSIONS: &str = include_str!("../data-sources/xnys-sessions.txt");

fn sessions() -> &'static [&'static str] {
    static INDEX: OnceLock<Vec<&'static str>> = OnceLock::new();
    INDEX.get_or_init(|| SESSIONS.lines().collect())
}

/// The latest XNYS session strictly before `date` (the last completed
/// trading day when `date` is today).
pub fn last_session_before(date: &str) -> Result<String> {
    validate_date(date)?;
    if date <= "1990-01-02" || date > "2035-12-31" {
        return Err(Error::Invalid(
            "date outside exchange calendar range".into(),
        ));
    }
    let days = sessions();
    let index = days.partition_point(|day| *day < date);
    index
        .checked_sub(1)
        .and_then(|position| days.get(position))
        .map(|day| (*day).to_owned())
        .ok_or_else(|| Error::Invalid("no earlier exchange session".into()))
}

/// Count market sessions strictly after the closing price through the run date.
pub fn price_age(price_date: &str, as_of: &str) -> Result<u32> {
    validate_date(price_date)?;
    validate_date(as_of)?;
    if price_date > as_of || price_date < "1990-01-01" || as_of > "2035-12-31" {
        return Err(Error::Invalid(
            "price or run date outside exchange calendar range".into(),
        ));
    }
    static INDEX: OnceLock<Vec<&'static str>> = OnceLock::new();
    let days = INDEX.get_or_init(|| SESSIONS.lines().collect());
    let price = days
        .binary_search(&price_date)
        .map_err(|_| Error::Invalid("closing price date is not an exchange session".into()))?;
    let after = days.partition_point(|day| *day <= as_of);
    u32::try_from(after.saturating_sub(price.saturating_add(1)))
        .map_err(|_| Error::Limit("calendar days".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_session_skips_weekends_and_holidays() -> Result<()> {
        // Saturday 2026-12-12 -> Friday 2026-12-11.
        assert_eq!(last_session_before("2026-12-12")?, "2026-12-11");
        // Monday 2026-12-14 -> Friday 2026-12-11.
        assert_eq!(last_session_before("2026-12-14")?, "2026-12-11");
        // Saturday 2026-12-26 -> Thursday 2026-12-24 (Christmas closed).
        assert_eq!(last_session_before("2026-12-26")?, "2026-12-24");
        Ok(())
    }
}
