use rust_decimal::Decimal;

use super::{
    Year, annual_share_scale_conflicts, checked_power, definitive_accruals_failure,
    definitive_cash_profitability_failure, latest_consecutive, optimistic_fcf_ceiling,
    sustainable_payout, tied_position,
};

#[test]
fn annual_windows_hold_on_gaps_but_accept_53_week_periods() {
    let annual = |date: &str| Year {
        period_end: date.into(),
        ..Year::default()
    };
    let history = [
        annual("2022-12-31"),
        annual("2024-12-28"),
        annual("2026-01-03"),
    ];
    assert!(latest_consecutive(&history, 2).is_some());
    assert!(latest_consecutive(&history, 3).is_none());
}

#[test]
fn sec_share_count_scale_disagreement_is_quarantined() {
    let mut annual = Year {
        net_income: Some(Decimal::from(8_563_000_000_u64)),
        diluted_eps: Some(Decimal::new(1195, 2)),
        shares: Some(Decimal::new(7164, 1)),
        ..Year::default()
    };
    assert!(annual_share_scale_conflicts(&annual));
    annual.shares = Some(Decimal::from(716_400_000_u64));
    assert!(!annual_share_scale_conflicts(&annual));
}

#[test]
fn equal_cohort_values_share_the_same_position_at_a_cutoff() {
    let cohort = [
        ("A", Decimal::TWO),
        ("B", Decimal::ONE),
        ("C", Decimal::ONE),
        ("D", Decimal::ZERO),
    ];
    assert_eq!(tied_position(&cohort, Decimal::TWO), 1);
    assert_eq!(tied_position(&cohort, Decimal::ONE), 3);
    assert_eq!(tied_position(&cohort, Decimal::ZERO), 4);
}

#[test]
fn cash_profitability_proof_gives_missing_peers_the_most_favorable_positions() {
    let known = [
        ("A", Decimal::TWO),
        ("B", Decimal::ONE),
        ("C", Decimal::ONE),
        ("D", Decimal::ZERO),
    ];
    let rank = |value| (tied_position(&known, value), known.len());
    let half = Decimal::new(5, 1);
    // Tied position 3 fails among four observed issuers, but is the exact
    // passing boundary among six, even if the two missing issuers score worse.
    assert!(definitive_cash_profitability_failure(rank(Decimal::ONE), 6, 4, half).is_none());
    assert!(definitive_cash_profitability_failure(rank(Decimal::ZERO), 6, 4, half).is_some());
    assert!(definitive_cash_profitability_failure(rank(Decimal::ZERO), 6, 5, half).is_none());
}

#[test]
fn accruals_proof_shifts_the_subject_below_all_missing_peers() {
    let known = [
        ("A", Decimal::from(4)),
        ("B", Decimal::TWO),
        ("C", Decimal::TWO),
        ("D", Decimal::ONE),
        ("E", Decimal::ZERO),
    ];
    let rank = |value| (tied_position(&known, value), known.len());
    let third = Decimal::new(333_333, 6);
    // Rank 2 is inside the worst third of six, and rank 3 inside the worst
    // third of seven. Three missing peers push this observation to rank 4.
    assert!(definitive_accruals_failure(rank(Decimal::from(4)), 6, 4, third).is_some());
    assert!(definitive_accruals_failure(rank(Decimal::from(4)), 7, 4, third).is_some());
    assert!(definitive_accruals_failure(rank(Decimal::from(4)), 8, 4, third).is_none());
    assert!(definitive_accruals_failure(rank(Decimal::TWO), 6, 4, third).is_none());
}

#[test]
fn a_positive_latest_payout_does_not_establish_cash_coverage() {
    let annual = |date: &str| Year {
        period_end: date.into(),
        operating_cash_flow: Some(Decimal::from(100)),
        capex: Some(Decimal::from(20)),
        dividends: Some(Decimal::from(60)),
        buybacks: Some(Decimal::from(20)),
        issuance: Some(Decimal::from(10)),
        ..Year::default()
    };
    let mut history = [
        annual("2023-12-31"),
        annual("2024-12-31"),
        annual("2025-12-31"),
    ];
    assert_eq!(sustainable_payout(&history), Some(true));
    history[0].operating_cash_flow = Some(Decimal::from(50));
    assert_eq!(sustainable_payout(&history), Some(false));
    history[0].operating_cash_flow = None;
    assert_eq!(sustainable_payout(&history), None);
}

#[test]
fn compound_dilution_threshold_uses_elapsed_time() {
    let observed = checked_power(Decimal::new(107, 2), 365);
    assert!(observed > checked_power(Decimal::new(102, 2), 1095));
    assert!(observed < checked_power(Decimal::new(102, 2), 1461));
}

#[test]
fn an_fcf_ceiling_keeps_known_spending_and_requires_every_cash_flow() {
    let mut years = [
        Year {
            operating_cash_flow: Some(Decimal::from(100)),
            capex: Some(Decimal::from(20)),
            ..Year::default()
        },
        Year {
            operating_cash_flow: Some(Decimal::from(100)),
            ..Year::default()
        },
    ];
    assert_eq!(
        optimistic_fcf_ceiling(&years, false),
        Some(Decimal::from(90))
    );
    years[1].operating_cash_flow = None;
    assert!(optimistic_fcf_ceiling(&years, false).is_none());
    assert!(optimistic_fcf_ceiling(&years, true).is_none());
}
