use screener::calendar::price_age;
#[test]
fn holiday_weekend_and_unscheduled_closure() {
    assert_eq!(price_age("2025-07-03", "2025-07-06").ok(), Some(0));
    assert_eq!(price_age("2026-11-25", "2026-12-03").ok(), Some(5));
    assert!(price_age("2025-01-09", "2025-01-10").is_err());
    assert!(price_age("2026-12-03", "2026-12-02").is_err());
}
