//! Pure, zero-dependency deterministic financial & decision kernels.
//!
//! Every function in this module is called directly by `screener` production
//! modules (`model`, `sources::us_universe`, `sources::macro_valuation`,
//! `filter4::determinism`, `filter4::decision`) and is simultaneously verified by:
//! - **Verus** (`verus --no-cheating --crate-type=lib src/kernel.rs`)
//! - **Flux RS** (`flux --crate-type=lib src/kernel.rs`, 0 trusted)
//! - **Kani** (`cargo kani -j 1`, bounded symbolic model checking on `#[cfg(kani)]`)
//! - **Proptest** (inline `#[cfg(test)] mod proptests` across production modules)
//!
//! Zero `unsafe`, zero `assume`/`admit`/`external_body`, zero `#[trusted]`.

#![forbid(unsafe_code)]

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

pub const TIER_NANO: u8 = 0;
pub const TIER_MICRO: u8 = 1;
pub const TIER_SMALL: u8 = 2;
pub const TIER_MID: u8 = 3;
pub const TIER_LARGE: u8 = 4;
pub const TIER_MEGA: u8 = 5;

pub const TRI_ABSENT: u8 = 0;
pub const TRI_FALSE: u8 = 1;
pub const TRI_TRUE: u8 = 2;

pub const MARKET_INDETERMINATE: u8 = 0;
pub const MARKET_NON_DEFENSIVE: u8 = 1;
pub const MARKET_DEFENSIVE: u8 = 2;

pub const STRESS_INSUFFICIENT: u8 = 0;
pub const STRESS_FAILED: u8 = 1;
pub const STRESS_PASSED: u8 = 2;

pub const GATE_PASS: u8 = 0;
pub const GATE_REVIEW_REQUIRED: u8 = 1;
pub const GATE_DATA_INCOMPLETE: u8 = 2;
pub const GATE_VALUE_TRAP: u8 = 3;

pub const MAX_BOUNDED_SCALED_PRICE: i64 = 1_000_000_000_000_000;
pub const MAX_HURDLE_INPUT_BPS: i64 = 1_000_000;

/// Returns `true` iff SEC SIC code enables Filter 4 P/B ranking:
/// financials/REITs (`6000..=6799`), utilities (`4900..=4999`),
/// or transportation (`4000..=4799`).
#[cfg_attr(
    verus_keep_ghost,
    verus_spec(out =>
        ensures
            out == ((6000 <= sic && sic <= 6799)
                 || (4900 <= sic && sic <= 4999)
                 || (4000 <= sic && sic <= 4799)),
    )
)]
#[cfg_attr(
    flux,
    flux::sig(fn(sic: u32) -> bool[(6000 <= sic && sic <= 6799) || (4900 <= sic && sic <= 4999) || (4000 <= sic && sic <= 4799)])
)]
pub const fn pb_ranking_enabled_for_sic_code(sic: u32) -> bool {
    (sic >= 6000 && sic <= 6799) || (sic >= 4900 && sic <= 4999) || (sic >= 4000 && sic <= 4799)
}

/// Classifies a USD market capitalization (whole USD) into a canonical tier code
/// (`0 = Nano < $50M`, `1 = Micro [$50M, $300M)`, `2 = Small [$300M, $2B)`,
/// `3 = Mid [$2B, $10B)`, `4 = Large [$10B, $200B)`, `5 = Mega >= $200B`).
#[cfg_attr(
    verus_keep_ghost,
    verus_spec(out =>
        ensures
            out <= 5,
            (market_cap_usd >= 200_000_000_000) <==> (out == 5),
            (10_000_000_000 <= market_cap_usd && market_cap_usd < 200_000_000_000) <==> (out == 4),
            (2_000_000_000 <= market_cap_usd && market_cap_usd < 10_000_000_000) <==> (out == 3),
            (300_000_000 <= market_cap_usd && market_cap_usd < 2_000_000_000) <==> (out == 2),
            (50_000_000 <= market_cap_usd && market_cap_usd < 300_000_000) <==> (out == 1),
            (market_cap_usd < 50_000_000) <==> (out == 0),
    )
)]
#[cfg_attr(
    flux,
    flux::sig(fn(market_cap_usd: i64) -> u8{v: v <= 5
        && (market_cap_usd >= 200_000_000_000 => v == 5)
        && ((10_000_000_000 <= market_cap_usd && market_cap_usd < 200_000_000_000) => v == 4)
        && ((2_000_000_000 <= market_cap_usd && market_cap_usd < 10_000_000_000) => v == 3)
        && ((300_000_000 <= market_cap_usd && market_cap_usd < 2_000_000_000) => v == 2)
        && ((50_000_000 <= market_cap_usd && market_cap_usd < 300_000_000) => v == 1)
        && (market_cap_usd < 50_000_000 => v == 0)})
)]
pub const fn classify_market_cap_tier_usd(market_cap_usd: i64) -> u8 {
    if market_cap_usd >= 200_000_000_000 {
        5
    } else if market_cap_usd >= 10_000_000_000 {
        4
    } else if market_cap_usd >= 2_000_000_000 {
        3
    } else if market_cap_usd >= 300_000_000 {
        2
    } else if market_cap_usd >= 50_000_000 {
        1
    } else {
        0
    }
}

/// Checks whether a positive USD market cap meets an optional investable floor
/// (`min_floor_usd <= 0` means no floor beyond positivity).
#[cfg_attr(
    verus_keep_ghost,
    verus_spec(out =>
        ensures
            out == (market_cap_usd > 0 && (min_floor_usd <= 0 || market_cap_usd >= min_floor_usd)),
    )
)]
#[cfg_attr(
    flux,
    flux::sig(fn(market_cap_usd: i64, min_floor_usd: i64) -> bool[market_cap_usd > 0 && (min_floor_usd <= 0 || market_cap_usd >= min_floor_usd)])
)]
pub const fn meets_investable_floor_usd(market_cap_usd: i64, min_floor_usd: i64) -> bool {
    if market_cap_usd <= 0 {
        false
    } else if min_floor_usd <= 0 {
        true
    } else {
        market_cap_usd >= min_floor_usd
    }
}

/// Computes Filter 4's FCF yield hurdle rate in basis points:
/// `max(min_hurdle_bps, ig_yield_bps + spread_bps)`, overflow-free on bounded inputs.
#[cfg_attr(
    verus_keep_ghost,
    verus_spec(out =>
        requires
            0 <= ig_yield_bps && ig_yield_bps <= 1_000_000,
            0 <= spread_bps && spread_bps <= 1_000_000,
            0 <= min_hurdle_bps && min_hurdle_bps <= 1_000_000,
        ensures
            out >= min_hurdle_bps,
            out >= ig_yield_bps + spread_bps,
            out == min_hurdle_bps || out == ig_yield_bps + spread_bps,
    )
)]
#[cfg_attr(
    flux,
    flux::sig(fn(ig_yield_bps: i64{0 <= ig_yield_bps && ig_yield_bps <= 1_000_000},
                 spread_bps: i64{0 <= spread_bps && spread_bps <= 1_000_000},
                 min_hurdle_bps: i64{0 <= min_hurdle_bps && min_hurdle_bps <= 1_000_000})
              -> i64{v: v >= min_hurdle_bps && v >= ig_yield_bps + spread_bps})
)]
#[allow(clippy::arithmetic_side_effects)] // Overflow-freedom proved by Verus (--no-cheating), Flux RS, and Kani
pub const fn hurdle_rate_bps(ig_yield_bps: i64, spread_bps: i64, min_hurdle_bps: i64) -> i64 {
    let ig = if ig_yield_bps < 0 { 0 } else { ig_yield_bps };
    let spread = if spread_bps < 0 { 0 } else { spread_bps };
    let floor = if min_hurdle_bps < 0 {
        0
    } else {
        min_hurdle_bps
    };
    #[cfg(any(verus_keep_ghost, flux))]
    let spread_total = ig + spread;
    #[cfg(not(any(verus_keep_ghost, flux)))]
    let spread_total = ig.saturating_add(spread);
    if spread_total >= floor {
        spread_total
    } else {
        floor
    }
}

/// Three-valued Filter 4 Step 2 defensive-market lattice:
/// inputs are `0 = Absent`, `1 = False`, `2 = True`.
/// Either trigger `True` forces `MARKET_DEFENSIVE (2)`; both `False` gives
/// `MARKET_NON_DEFENSIVE (1)`; otherwise `MARKET_INDETERMINATE (0)`.
#[cfg_attr(
    verus_keep_ghost,
    verus_spec(out =>
        requires
            cape_state <= 2,
            ey_state <= 2,
        ensures
            out <= 2,
            (cape_state == 2 || ey_state == 2) <==> (out == 2),
            (cape_state == 1 && ey_state == 1) <==> (out == 1),
            (out == 0) <==> (!(cape_state == 2 || ey_state == 2) && !(cape_state == 1 && ey_state == 1)),
    )
)]
#[cfg_attr(
    flux,
    flux::sig(fn(cape_state: u8{cape_state <= 2}, ey_state: u8{ey_state <= 2})
              -> u8{v: v <= 2
                    && ((cape_state == 2 || ey_state == 2) => v == 2)
                    && ((cape_state == 1 && ey_state == 1) => v == 1)
                    && ((!(cape_state == 2 || ey_state == 2) && !(cape_state == 1 && ey_state == 1)) => v == 0)})
)]
pub const fn defensive_market_state(cape_state: u8, ey_state: u8) -> u8 {
    if cape_state == 2 || ey_state == 2 {
        2
    } else if cape_state == 1 && ey_state == 1 {
        1
    } else {
        0
    }
}

/// Exact integer 25% margin-of-safety price check (`price <= 0.75 * intrinsic`,
/// i.e. `4 * price <= 3 * intrinsic`) with zero floating-point rounding or overflow.
#[cfg_attr(
    verus_keep_ghost,
    verus_spec(out =>
        requires
            0 <= price_scaled && price_scaled <= 1_000_000_000_000_000,
            0 <= intrinsic_scaled && intrinsic_scaled <= 1_000_000_000_000_000,
        ensures
            out == (intrinsic_scaled > 0 && 4 * price_scaled <= 3 * intrinsic_scaled),
    )
)]
#[cfg_attr(
    flux,
    flux::sig(fn(price_scaled: i64{0 <= price_scaled && price_scaled <= 1_000_000_000_000_000},
                 intrinsic_scaled: i64{0 <= intrinsic_scaled && intrinsic_scaled <= 1_000_000_000_000_000})
              -> bool[intrinsic_scaled > 0 && 4 * price_scaled <= 3 * intrinsic_scaled])
)]
#[allow(clippy::arithmetic_side_effects)] // Overflow-freedom proved by Verus (--no-cheating), Flux RS, and Kani
pub const fn stress_test_price_margin_ok(price_scaled: i64, intrinsic_scaled: i64) -> bool {
    if price_scaled < 0 || intrinsic_scaled <= 0 {
        return false;
    }
    #[cfg(any(verus_keep_ghost, flux))]
    {
        price_scaled * 4 <= intrinsic_scaled * 3
    }
    #[cfg(not(any(verus_keep_ghost, flux)))]
    {
        match (price_scaled.checked_mul(4), intrinsic_scaled.checked_mul(3)) {
            (Some(lhs), Some(rhs)) => lhs <= rhs,
            (None, Some(_)) => false,
            (Some(_), None) => true,
            (None, None) => {
                let q = intrinsic_scaled / 4;
                let r = intrinsic_scaled % 4;
                price_scaled <= q * 3 + (r * 3) / 4
            }
        }
    }
}

/// Combines price-vs-0.75*IV and stressed-EPV-yield outcomes (`0=Absent, 1=Failed, 2=Passed`):
/// Either `Passed` -> `STRESS_PASSED (2)`, else either `Failed` -> `STRESS_FAILED (1)`,
/// else `STRESS_INSUFFICIENT (0)`.
#[cfg_attr(
    verus_keep_ghost,
    verus_spec(out =>
        requires
            price_state <= 2,
            epv_state <= 2,
        ensures
            out <= 2,
            (price_state == 2 || epv_state == 2) <==> (out == 2),
            (price_state == 0 && epv_state == 0) <==> (out == 0),
    )
)]
#[cfg_attr(
    flux,
    flux::sig(fn(price_state: u8{price_state <= 2}, epv_state: u8{epv_state <= 2})
              -> u8{v: v <= 2
                    && ((price_state == 2 || epv_state == 2) => v == 2)
                    && ((!(price_state == 2 || epv_state == 2) && (price_state == 1 || epv_state == 1)) => v == 1)
                    && ((price_state == 0 && epv_state == 0) => v == 0)})
)]
pub const fn combine_stress_test_outcomes(price_state: u8, epv_state: u8) -> u8 {
    if price_state == 2 || epv_state == 2 {
        2
    } else if price_state == 1 || epv_state == 1 {
        1
    } else {
        0
    }
}

/// Floors Greenwald's maintenance CapEx estimate against positive depreciation.
#[cfg_attr(
    verus_keep_ghost,
    verus_spec(out =>
        requires
            greenwald_scaled >= 0,
            depreciation_scaled >= 0,
        ensures
            out >= greenwald_scaled,
            out >= depreciation_scaled,
            out == greenwald_scaled || out == depreciation_scaled,
    )
)]
#[cfg_attr(
    flux,
    flux::sig(fn(greenwald_scaled: i64{greenwald_scaled >= 0},
                 depreciation_scaled: i64{depreciation_scaled >= 0})
              -> i64{v: v >= greenwald_scaled && v >= depreciation_scaled})
)]
pub const fn maintenance_capex_floor_scaled(
    greenwald_scaled: i64,
    depreciation_scaled: i64,
) -> i64 {
    if greenwald_scaled >= depreciation_scaled {
        greenwald_scaled
    } else {
        depreciation_scaled
    }
}

/// Filter 4 three-pass gate precedence (BUG-08):
/// `Fail -> GATE_VALUE_TRAP (3)` > `Missing -> GATE_DATA_INCOMPLETE (2)` >
/// `Review -> GATE_REVIEW_REQUIRED (1)` > `GATE_PASS (0)`.
#[cfg_attr(
    verus_keep_ghost,
    verus_spec(out =>
        ensures
            out <= 3,
            has_fail ==> (out == 3),
            (!has_fail && has_missing) ==> (out == 2),
            (!has_fail && !has_missing && has_review) ==> (out == 1),
            (!has_fail && !has_missing && !has_review) ==> (out == 0),
    )
)]
#[cfg_attr(
    flux,
    flux::sig(fn(has_fail: bool, has_missing: bool, has_review: bool)
              -> u8{v: v <= 3
                    && (has_fail => v == 3)
                    && ((!has_fail && has_missing) => v == 2)
                    && ((!has_fail && !has_missing && has_review) => v == 1)
                    && ((!has_fail && !has_missing && !has_review) => v == 0)})
)]
pub const fn resolve_filter4_gate_status(
    has_fail: bool,
    has_missing: bool,
    has_review: bool,
) -> u8 {
    if has_fail {
        3
    } else if has_missing {
        2
    } else if has_review {
        1
    } else {
        0
    }
}

#[cfg(verus_keep_ghost)]
verus! {
    /// Deductive Verus proof: market-cap tier classification is monotonic across all i64 values.
    proof fn lemma_market_cap_tier_monotonic(a: i64, b: i64)
        requires a <= b,
    {
        let ta: u8 = if a >= 200_000_000_000 { 5 }
            else if a >= 10_000_000_000 { 4 }
            else if a >= 2_000_000_000 { 3 }
            else if a >= 300_000_000 { 2 }
            else if a >= 50_000_000 { 1 }
            else { 0 };
        let tb: u8 = if b >= 200_000_000_000 { 5 }
            else if b >= 10_000_000_000 { 4 }
            else if b >= 2_000_000_000 { 3 }
            else if b >= 300_000_000 { 2 }
            else if b >= 50_000_000 { 1 }
            else { 0 };
        assert(ta <= tb);
    }

    /// Deductive Verus proof: lower price or higher intrinsic value preserves stress-test pass.
    proof fn lemma_stress_test_price_monotonic(p1: i64, p2: i64, iv1: i64, iv2: i64)
        requires
            0 <= p2 && p2 <= p1 && p1 <= 1_000_000_000_000_000,
            0 < iv1 && iv1 <= iv2 && iv2 <= 1_000_000_000_000_000,
            4 * p1 <= 3 * iv1,
        ensures
            4 * p2 <= 3 * iv2,
    {
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    #[kani::proof]
    fn verify_sic_pb_ranking_exact_ranges() {
        let sic: u32 = kani::any();
        let enabled = pb_ranking_enabled_for_sic_code(sic);
        let expected = (6000..=6799).contains(&sic)
            || (4900..=4999).contains(&sic)
            || (4000..=4799).contains(&sic);
        assert_eq!(enabled, expected);
        kani::cover!(enabled);
        kani::cover!(!enabled);
        kani::cover!(sic == 4800 && !enabled);
    }

    #[kani::proof]
    fn verify_market_cap_tier_monotonic_and_bounded() {
        let a: i64 = kani::any();
        let b: i64 = kani::any();
        kani::assume(a <= b);
        let ta = classify_market_cap_tier_usd(a);
        let tb = classify_market_cap_tier_usd(b);
        assert!(ta <= TIER_MEGA);
        assert!(tb <= TIER_MEGA);
        assert!(ta <= tb);
        // Exact dollar thresholds: pins every tier boundary, not just monotonicity.
        assert_eq!(classify_market_cap_tier_usd(200_000_000_000), TIER_MEGA);
        assert_eq!(classify_market_cap_tier_usd(199_999_999_999), TIER_LARGE);
        assert_eq!(classify_market_cap_tier_usd(10_000_000_000), TIER_LARGE);
        assert_eq!(classify_market_cap_tier_usd(9_999_999_999), TIER_MID);
        assert_eq!(classify_market_cap_tier_usd(2_000_000_000), TIER_MID);
        assert_eq!(classify_market_cap_tier_usd(1_999_999_999), TIER_SMALL);
        assert_eq!(classify_market_cap_tier_usd(300_000_000), TIER_SMALL);
        assert_eq!(classify_market_cap_tier_usd(299_999_999), TIER_MICRO);
        assert_eq!(classify_market_cap_tier_usd(50_000_000), TIER_MICRO);
        assert_eq!(classify_market_cap_tier_usd(49_999_999), TIER_NANO);
        if a >= 200_000_000_000 {
            assert_eq!(ta, TIER_MEGA);
        }
        if b < 50_000_000 {
            assert_eq!(tb, TIER_NANO);
        }
        kani::cover!(ta == TIER_NANO && tb == TIER_MEGA);
        kani::cover!(ta == TIER_MICRO && tb == TIER_SMALL);
    }

    #[kani::proof]
    fn verify_investable_floor_contract() {
        let cap: i64 = kani::any();
        let floor: i64 = kani::any();
        let ok = meets_investable_floor_usd(cap, floor);
        if cap <= 0 {
            assert!(!ok);
        } else if floor <= 0 {
            assert!(ok);
        } else {
            assert_eq!(ok, cap >= floor);
        }
        kani::cover!(ok && floor > 0);
        kani::cover!(!ok && cap > 0 && floor > 0);
    }

    #[kani::proof]
    fn verify_hurdle_rate_bps_floor_and_no_overflow() {
        let ig: i64 = kani::any();
        let spread: i64 = kani::any();
        let min_h: i64 = kani::any();
        kani::assume((0..=MAX_HURDLE_INPUT_BPS).contains(&ig));
        kani::assume((0..=MAX_HURDLE_INPUT_BPS).contains(&spread));
        kani::assume((0..=MAX_HURDLE_INPUT_BPS).contains(&min_h));
        let out = hurdle_rate_bps(ig, spread, min_h);
        assert!(out >= min_h);
        assert!(out >= ig + spread);
        assert!(out == min_h || out == ig + spread);
        kani::cover!(out == min_h && min_h > ig + spread);
        kani::cover!(out == ig + spread && ig + spread > min_h);
    }

    #[kani::proof]
    fn verify_defensive_market_three_valued_lattice() {
        let cape: u8 = kani::any();
        let ey: u8 = kani::any();
        kani::assume(cape <= TRI_TRUE && ey <= TRI_TRUE);
        let status = defensive_market_state(cape, ey);
        assert!(status <= MARKET_DEFENSIVE);
        if cape == TRI_TRUE || ey == TRI_TRUE {
            assert_eq!(status, MARKET_DEFENSIVE);
        } else if cape == TRI_FALSE && ey == TRI_FALSE {
            assert_eq!(status, MARKET_NON_DEFENSIVE);
        } else {
            assert_eq!(status, MARKET_INDETERMINATE);
        }
        kani::cover!(status == MARKET_DEFENSIVE && cape == TRI_ABSENT);
        kani::cover!(status == MARKET_NON_DEFENSIVE);
        kani::cover!(status == MARKET_INDETERMINATE);
    }

    #[kani::proof]
    fn verify_stress_test_25pct_margin_and_monotonicity() {
        let p1: i64 = kani::any();
        let p2: i64 = kani::any();
        let iv: i64 = kani::any();
        kani::assume((0..=MAX_BOUNDED_SCALED_PRICE).contains(&p1));
        kani::assume((0..=MAX_BOUNDED_SCALED_PRICE).contains(&p2));
        kani::assume((0..=MAX_BOUNDED_SCALED_PRICE).contains(&iv));
        kani::assume(p2 <= p1);
        let pass1 = stress_test_price_margin_ok(p1, iv);
        let pass2 = stress_test_price_margin_ok(p2, iv);
        // Exact functional spec: `4 * p <= 3 * iv` with `iv > 0` (no overflow in bounds).
        assert_eq!(pass1, iv > 0 && 4 * p1 <= 3 * iv);
        assert_eq!(pass2, iv > 0 && 4 * p2 <= 3 * iv);
        if pass1 {
            assert!(pass2);
        }
        if iv == 0 {
            assert!(!pass1);
        }
        kani::cover!(pass1);
        kani::cover!(!pass1 && pass2);
        kani::cover!(!pass2 && iv > 0);
    }

    #[kani::proof]
    fn verify_maintenance_capex_floor_and_gate_precedence() {
        let g: i64 = kani::any();
        let d: i64 = kani::any();
        kani::assume(g >= 0 && d >= 0);
        let est = maintenance_capex_floor_scaled(g, d);
        assert!(est >= g && est >= d);
        assert!(est == g || est == d);
        kani::cover!(est == d && d > g);
        kani::cover!(est == g && g > d);

        let has_fail: bool = kani::any();
        let has_missing: bool = kani::any();
        let has_review: bool = kani::any();
        let gate = resolve_filter4_gate_status(has_fail, has_missing, has_review);
        if has_fail {
            assert_eq!(gate, GATE_VALUE_TRAP);
        } else if has_missing {
            assert_eq!(gate, GATE_DATA_INCOMPLETE);
        } else if has_review {
            assert_eq!(gate, GATE_REVIEW_REQUIRED);
        } else {
            assert_eq!(gate, GATE_PASS);
        }
        kani::cover!(has_fail && has_missing && has_review && gate == GATE_VALUE_TRAP);
    }

    #[kani::proof]
    fn verify_combine_stress_test_outcomes_lattice() {
        let price_state: u8 = kani::any();
        let epv_state: u8 = kani::any();
        kani::assume(price_state <= TRI_TRUE && epv_state <= TRI_TRUE);
        let out = combine_stress_test_outcomes(price_state, epv_state);
        assert!(out <= STRESS_PASSED);
        if price_state == TRI_TRUE || epv_state == TRI_TRUE {
            assert_eq!(out, STRESS_PASSED);
        } else if price_state == TRI_FALSE || epv_state == TRI_FALSE {
            assert_eq!(out, STRESS_FAILED);
        } else {
            assert_eq!(out, STRESS_INSUFFICIENT);
        }
        kani::cover!(out == STRESS_PASSED && price_state == TRI_ABSENT);
        kani::cover!(out == STRESS_FAILED && epv_state == TRI_ABSENT);
        kani::cover!(out == STRESS_INSUFFICIENT);
    }
}
