use screener::{
    calendar::price_age,
    calendar_source::{PINNED_XNYS_SHA256, generate_xnys_sessions},
};
use sha2::Digest;

const CALENDAR: &str = include_str!("../data-sources/xnys-sessions.txt");
#[test]
fn holiday_weekend_and_unscheduled_closure() {
    assert_eq!(price_age("2025-07-03", "2025-07-06").ok(), Some(0));
    assert_eq!(price_age("2026-11-25", "2026-12-03").ok(), Some(5));
    assert!(price_age("2025-01-09", "2025-01-10").is_err());
    assert!(price_age("2026-12-03", "2026-12-02").is_err());
}

#[test]
fn committed_calendar_has_pinned_provenance_and_expected_bounds() {
    let regenerated = generate_xnys_sessions().unwrap_or_default();
    assert_eq!(regenerated, CALENDAR);
    assert!(regenerated.ends_with('\n'));
    assert_eq!(
        format!("{:x}", sha2::Sha256::digest(regenerated.as_bytes())),
        PINNED_XNYS_SHA256
    );
    let days: Vec<&str> = CALENDAR.lines().collect();
    assert_eq!(days.len(), 11_577);
    assert_eq!(days.first(), Some(&"1990-01-02"));
    assert_eq!(days.last(), Some(&"2035-12-31"));
    assert!(days.windows(2).all(|pair| pair[0] < pair[1]));
    for closure in [
        "1994-04-27",
        "2001-09-11",
        "2001-09-12",
        "2001-09-13",
        "2001-09-14",
        "2004-06-11",
        "2007-01-02",
        "2012-10-29",
        "2012-10-30",
        "2018-12-05",
        "2025-01-09",
    ] {
        assert!(
            days.binary_search(&closure).is_err(),
            "{closure} must be closed"
        );
    }
}
