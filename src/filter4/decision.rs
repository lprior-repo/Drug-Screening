//! Filter 4 stage ordering: the Step 0 decision controls access to valuation.

use std::collections::HashSet;

use rust_decimal::Decimal;

use crate::{model::Snapshot, policy::Policy};

use super::{
    Approval, CpiTable, F4Status, Gate, MarketContext, ReviewItem, SecurityResult, Verified,
    VerifiedSecurity, Work, cash_conversion_gate, dilution_gate, fmt, mul,
};
use super::{comparisons, trap_evidence, valuation};

pub(super) fn finish(
    item: &mut Work<'_>,
    snapshot: &Snapshot,
    policy: &Policy,
    market: &MarketContext,
    evidence: &VerifiedSecurity,
    cpi_table: &CpiTable,
    reviews: &mut Vec<ReviewItem>,
) {
    if item.result.price.is_none()
        || !item.blocking_data.is_empty()
        || (item.group == "standard"
            && (item.result.shares.is_none() || item.result.annual_years == 0))
    {
        if item.group == "standard" && item.annual_basis_current {
            let lead = standard_lead_anchor(&item.result, market.fcf_yield_hurdle);
            if let Gate::Fail(reason) = &lead {
                item.result.status = F4Status::ScreenedOut;
                item.result.reasons.push(reason.clone());
                item.result.fcf_gate = lead;
                return;
            }
            measure_cash_conversion(item, policy);
            if let Gate::Fail(reason) = &item.result.gates.cash_conversion {
                item.result.status = F4Status::ScreenedOut;
                item.result.reasons.push(format!(
                    "Independent value-trap rejection (cash_conversion) on filed statements: {reason}"
                ));
                return;
            }
            if let Some((code, detail)) = definitive_relative_failure(
                &item.definitive_cash_profitability_failure,
                &item.definitive_accruals_failure,
            ) {
                item.result.status = F4Status::ScreenedOut;
                item.result.reasons.push(format!(
                    "Independent value-trap rejection ({code}) on filed statements: {detail}"
                ));
                return;
            }
        }
        item.result.status = F4Status::DataIncomplete;
        item.result
            .reasons
            .extend(item.blocking_data.iter().cloned());
        if item.result.market_cap.is_some()
            && item.result.shares.is_none()
            && item.blocking_data.is_empty()
        {
            item.result.reasons.push(
                "issuer market capitalization is measured; equivalent common shares for per-share valuation require an economic rights reconciliation".into(),
            );
        }
        return;
    }
    if item.group == "standard" {
        if !precheck(item, policy, market, evidence, reviews) {
            return;
        }
        if let Some(review) = evidence.valuation.as_ref() {
            if !valuation::adjustments_match_periods(&review.value, &item.years) {
                hold(
                    &mut item.result,
                    reviews,
                    "adjustment_periods",
                    "Match every reviewed valuation adjustment to an eligible filed fiscal period.",
                );
                return;
            }
            valuation::standard_value(item, snapshot, policy, evidence, &review.value, cpi_table);
            record_maintenance_capex_assessment(item, policy, reviews);
        } else {
            hold(
                &mut item.result,
                reviews,
                "valuation_review",
                "Verify the cycle adjustments and maintenance capital spending from filings. Cite an explicit review if no adjustments are needed.",
            );
            return;
        }
    } else if !financial_value(item, market, evidence, reviews) {
        return;
    }

    let r = &mut item.result;
    let Some(intrinsic) = r.valuation.intrinsic_value_per_share else {
        r.valuation.trigger_price = None;
        hold(
            r,
            reviews,
            "intrinsic_value",
            "A positive value needs a verified 7–10 year earnings-power cycle and capital bridge, or supported realizable NCAV.",
        );
        return;
    };
    let Some(price) = r.price else {
        return;
    };
    let stress_input = super::determinism::StressTestInput {
        current_price: Some(price),
        intrinsic_value_per_share: Some(intrinsic),
        normalized_cycle_distributable_cash: r.valuation.normalized_cycle_distributable_cash,
        market_cap: r.enterprise_value.filter(|ev| *ev > Decimal::ZERO),
        fcf_yield_hurdle: market.fcf_yield_hurdle,
    };
    r.valuation.stress_test_25pct =
        super::determinism::evaluate_stress_test_25pct(&stress_input).as_option_bool();
    let Some((certainty, risk)) = evidence.certainty.as_ref().zip(evidence.risk.as_ref()) else {
        // Show the quoted valuation ratio for research without inventing an approved trigger.
        r.valuation.price_to_value = super::div(price, intrinsic);
        hold(
            r,
            reviews,
            "certainty_and_risk",
            "Rate Filters 1–3, review Filter 5 adverse developments and decide what purchase-price cap and stressed margin are justified.",
        );
        return;
    };
    let Some(trigger) = valuation::set_margin(
        &mut r.valuation,
        price,
        certainty.value,
        &risk.value,
        policy,
    ) else {
        hold(
            r,
            reviews,
            "margin",
            "Verify the margin and stress inputs. A valid entry trigger could not be calculated.",
        );
        return;
    };
    comparisons::anchors(item, snapshot, policy, market, evidence);
    let r = &mut item.result;
    if policy.filter4.earnings_yield_anchor_blocks {
        match r.anchors.earnings_yield_passes {
            Some(false) => {
                r.status = F4Status::AnchorFailed;
                r.reasons.push(
                    "The policy-required normalized earnings yield spread is below its minimum"
                        .into(),
                );
                return;
            }
            None => {
                hold(
                    r,
                    reviews,
                    "earnings_yield_anchor",
                    "The active policy requires a comparable normalized earnings yield and current IG spread.",
                );
                return;
            }
            Some(true) => {}
        }
    }
    if price > trigger {
        r.status = F4Status::WatchPrice;
        r.reasons
            .push("The current close exceeds the exact margin-of-safety trigger".into());
        watch_research(r, policy, evidence, reviews, price, trigger);
        return;
    }
    review_mispricing_signal(item, policy);
    let r = &mut item.result;
    let mut ready = true;
    if comparisons::needs_anchor_review(r)
        && !approved_or_hold(
            r,
            reviews,
            "anchors",
            evidence.anchors.as_ref(),
            "Resolve outstanding objective anchor findings using normalized earnings, bond yield, own and peer EV/EBIT, payout sustainability and asset coverage, as applicable.",
        )
    {
        ready = false;
    }
    if evidence.mispricing.is_none() {
        ready = false;
        if r.status != F4Status::AnchorFailed {
            hold(
                r,
                reviews,
                "explain_mispricing",
                "Cite specific evidence of temporary earnings depression, macro fear, complexity, neglect or forced selling and explain what may close the discount.",
            );
            if let Some(review) = reviews.last_mut() {
                review
                    .evidence
                    .insert("signals".into(), r.mispricing_signals.join(" | "));
            }
        }
    }
    if ready {
        r.status = F4Status::Pass;
    }
}

fn watch_research(
    r: &mut SecurityResult,
    policy: &Policy,
    evidence: &VerifiedSecurity,
    reviews: &mut Vec<ReviewItem>,
    price: Decimal,
    trigger: Decimal,
) {
    let anchor_needs_review = comparisons::needs_anchor_review(r)
        && evidence
            .anchors
            .as_ref()
            .is_none_or(|review| review.value != Approval::Approved);
    let gaps = [
        (
            anchor_needs_review,
            "anchors",
            "The objective anchors still need an acceptable disposition.",
        ),
        (
            evidence.mispricing.is_none(),
            "explain_mispricing",
            "A verified mispricing case is still needed.",
        ),
        (
            evidence
                .alternatives
                .as_ref()
                .is_none_or(|review| review.value != Approval::Approved),
            "alternatives",
            "The relative capital-allocation decision is still open.",
        ),
    ];
    let near = mul(trigger, policy.margin.research_band).is_some_and(|band| price <= band);
    for (open, code, detail) in gaps {
        if open {
            r.caveats.push(detail.into());
            if near {
                review_item(r, reviews, code, false, detail);
            }
        }
    }
}

fn measure_cash_conversion(item: &mut Work<'_>, policy: &Policy) {
    let (conversion, ratio) = cash_conversion_gate(item, policy);
    let r = &mut item.result;
    r.gates.cash_conversion = conversion;
    r.valuation.fcf_to_net_income = ratio;
}

fn maybe_record_fcf_gap_review(r: &SecurityResult, policy: &Policy, reviews: &mut Vec<ReviewItem>) {
    if matches!(
        r.status,
        F4Status::ScreenedOut | F4Status::ValueTrap | F4Status::DataIncomplete
    ) {
        return;
    }
    let ratio = r.valuation.fcf_to_net_income;
    if ratio.is_some_and(|ratio| ratio < policy.filter4.fcf_to_net_income_min)
        || matches!(r.gates.cash_conversion, Gate::Review(_) | Gate::Fail(_))
    {
        review_item(
            r,
            reviews,
            "explain_fcf_gap",
            false,
            "Reconcile the cash-conversion gap to reported earnings and document whether it is structural.",
        );
        if let Some(review) = reviews.last_mut() {
            review
                .evidence
                .insert("fcf_to_net_income".into(), fmt(ratio));
        }
    }
}

fn precheck(
    item: &mut Work<'_>,
    policy: &Policy,
    market: &MarketContext,
    evidence: &VerifiedSecurity,
    reviews: &mut Vec<ReviewItem>,
) -> bool {
    measure_cash_conversion(item, policy);
    item.result.gates.dilution = dilution_gate(item, policy);
    trap_evidence::resolve(item, policy, evidence);
    let r = &mut item.result;
    r.fcf_gate = standard_lead_anchor(r, market.fcf_yield_hurdle);
    if let Gate::Fail(reason) = &r.fcf_gate {
        r.status = F4Status::ScreenedOut;
        r.reasons.push(reason.clone());
        return false;
    }
    let gates = [
        (
            "cash_profitability",
            r.gates.cash_profitability.clone(),
            None,
        ),
        (
            "cash_conversion",
            r.gates.cash_conversion.clone(),
            evidence.cash_conversion.as_ref(),
        ),
        ("accruals", r.gates.accruals.clone(), None),
        ("dilution", r.gates.dilution.clone(), None),
        ("asset_growth", r.gates.asset_growth.clone(), None),
    ];
    if r.ranking.ranked < policy.filter4.min_universe_for_ranking
        || matches!(r.fcf_gate, Gate::Missing(_))
        || r.ranking.position.is_none()
    {
        let absolute = [
            ("cash_conversion", &r.gates.cash_conversion),
            ("dilution", &r.gates.dilution),
        ];
        let known_failure = absolute
            .into_iter()
            .find_map(|(code, gate)| match gate {
                Gate::Fail(detail) => Some((code, detail.as_str())),
                _ => None,
            })
            .or_else(|| {
                definitive_relative_failure(
                    &item.definitive_cash_profitability_failure,
                    &item.definitive_accruals_failure,
                )
            });
        if let Some((code, detail)) = known_failure {
            r.status = F4Status::ScreenedOut;
            r.reasons.push(format!(
                "Independent value-trap rejection ({code}) before composite eligibility could be established: {detail}"
            ));
            return false;
        }
        r.status = F4Status::DataIncomplete;
        let missing = super::missing_cheapness_factors(&r.metrics);
        r.reasons.push(format!(
            "Step 0 has {} ranked issuers, requires at least {} and a supported rank for this listing; missing factors: {}",
            r.ranking.ranked,
            policy.filter4.min_universe_for_ranking,
            if missing.is_empty() { "none".into() } else { missing.join(", ") }
        ));
        if let Gate::Missing(reason) = &r.fcf_gate {
            r.reasons.push(reason.clone());
        }
        return false;
    }
    if r.ranking
        .position
        .is_some_and(|position| position > r.ranking.cutoff_position)
    {
        r.status = F4Status::ScreenedOut;
        r.reasons
            .push("The complete value composite is outside the cheapest third".into());
        return false;
    }
    let passed = apply_value_trap_gates(r, reviews, &gates);
    maybe_record_fcf_gap_review(r, policy, reviews);
    passed
}

fn apply_value_trap_gates(
    r: &mut SecurityResult,
    reviews: &mut Vec<ReviewItem>,
    gates: &[(&str, Gate, Option<&Verified<Approval>>)],
) -> bool {
    let has_fail = gates.iter().any(|(_, gate, approval)| {
        matches!(gate, Gate::Fail(_))
            || (matches!(gate, Gate::Review(_))
                && approval.is_some_and(|review| review.value == Approval::Declined))
    });
    let has_missing = gates
        .iter()
        .any(|(_, gate, _)| matches!(gate, Gate::Missing(_)));
    let has_review = gates.iter().any(|(_, gate, approval)| {
        matches!(gate, Gate::Review(_))
            && !approval.is_some_and(|review| review.value == Approval::Approved)
    });
    match crate::kernel::resolve_filter4_gate_status(has_fail, has_missing, has_review) {
        crate::kernel::GATE_VALUE_TRAP => {
            for (code, gate, approval) in gates {
                match gate {
                    Gate::Fail(detail) => {
                        r.status = F4Status::ValueTrap;
                        r.reasons.push(detail.clone());
                        return false;
                    }
                    Gate::Review(detail)
                        if approval.is_some_and(|review| review.value == Approval::Declined) =>
                    {
                        r.status = F4Status::ValueTrap;
                        r.reasons.push(format!(
                            "Verified review declined the {code} exception: {detail}"
                        ));
                        return false;
                    }
                    _ => {}
                }
            }
            false
        }
        crate::kernel::GATE_DATA_INCOMPLETE => {
            for (_, gate, _) in gates {
                if let Gate::Missing(detail) = gate {
                    r.status = F4Status::DataIncomplete;
                    r.reasons.push(detail.clone());
                    return false;
                }
            }
            false
        }
        crate::kernel::GATE_REVIEW_REQUIRED => {
            for (code, gate, approval) in gates {
                if let Gate::Review(detail) = gate {
                    let _ = approved_or_hold(r, reviews, code, *approval, detail);
                }
            }
            false
        }
        crate::kernel::GATE_PASS => {
            for (code, gate, approval) in gates {
                if let Gate::Review(detail) = gate {
                    let _ = approved_or_hold(r, reviews, code, *approval, detail);
                }
            }
            true
        }
        _ => false,
    }
}

fn definitive_relative_failure<'a>(
    profitability: &'a Option<String>,
    accruals: &'a Option<String>,
) -> Option<(&'static str, &'a str)> {
    profitability
        .as_deref()
        .map(|detail| ("cash_profitability", detail))
        .or_else(|| accruals.as_deref().map(|detail| ("accruals", detail)))
}

fn financial_value(
    item: &mut Work<'_>,
    market: &MarketContext,
    evidence: &VerifiedSecurity,
    reviews: &mut Vec<ReviewItem>,
) -> bool {
    let r = &mut item.result;
    let Some(data) = evidence.financial_valuation.as_ref() else {
        hold(
            r,
            reviews,
            "financial_company",
            "Document the sector-specific cheapest-third comparison, value-trap checks, normalized distributable earnings and intrinsic value.",
        );
        return false;
    };
    if !data.value.passed_sector_precheck {
        r.status = F4Status::ScreenedOut;
        r.reasons
            .push("The verified sector-specific cheapest-third precheck did not pass".into());
        return false;
    }
    if !data.value.passed_sector_value_traps {
        r.status = F4Status::ValueTrap;
        r.reasons
            .push("The verified sector-specific value-trap review did not pass".into());
        return false;
    }
    r.fcf_gate = lead_anchor(
        Some(data.value.comparable_cash_yield),
        market.fcf_yield_hurdle,
    );
    if !matches!(r.fcf_gate, Gate::Pass(_)) {
        r.status = if r.fcf_gate.is_fail() {
            F4Status::ScreenedOut
        } else {
            F4Status::DataIncomplete
        };
        r.reasons.push(
            "The sector-equivalent sustainable yield must meet the current IG-adjusted hurdle"
                .into(),
        );
        return false;
    }
    r.valuation.intrinsic_value_per_share = Some(data.value.intrinsic_value_per_share);
    r.valuation.lens = "verified sector-specific distributable earnings or asset appraisal".into();
    true
}

fn lead_anchor(yield_now: Option<Decimal>, hurdle: Option<Decimal>) -> Gate {
    match (yield_now, hurdle) {
        (Some(y), Some(h)) if y >= h => {
            Gate::Pass(format!("normalized cash yield {y} meets the {h} hurdle"))
        }
        (Some(y), Some(h)) => {
            Gate::Fail(format!("normalized cash yield {y} is below the {h} hurdle"))
        }
        (None, _) => Gate::Missing("normalized cash yield is missing".into()),
        (_, None) => Gate::Missing("current investment-grade yield is missing".into()),
    }
}

fn standard_lead_anchor(r: &SecurityResult, hurdle: Option<Decimal>) -> Gate {
    let subject_yield = r.metrics.normalized_fcf_yield;
    if subject_yield.is_none()
        && let Some((ceiling, hurdle)) = r.metrics.fcf_yield_upper_bound.zip(hurdle)
        && ceiling < hurdle
    {
        return Gate::Fail(format!(
            "Even the optimistic FCF yield ceiling {ceiling} is below the {hurdle} hurdle"
        ));
    }
    lead_anchor(subject_yield, hurdle)
}

fn review_mispricing_signal(item: &mut Work<'_>, policy: &Policy) {
    if let (Some(latest), Some(average)) = (item.latest_net_income, item.real_net_income_avg)
        && average > Decimal::ZERO
        && mul(average, policy.filter4.depressed_earnings_fraction)
            .is_some_and(|limit| latest < limit)
    {
        item.result.mispricing_signals.push(format!(
            "latest net income {latest} is below the cycle average {average}; investigate the cause"
        ));
    }
    if item.group != "standard" {
        item.result
            .mispricing_signals
            .push(format!("review {} accounting", item.group));
    }
}

fn record_maintenance_capex_assessment(
    item: &mut Work<'_>,
    policy: &Policy,
    reviews: &mut Vec<ReviewItem>,
) {
    let samples: Vec<super::determinism::MaintenanceCapexSample> = item
        .years
        .iter()
        .map(|year| super::determinism::MaintenanceCapexSample {
            period_end: year.period_end.clone(),
            revenue: year.revenue,
            capex: year.capex,
            depreciation: year.depreciation,
        })
        .collect();
    let assessment = super::determinism::estimate_greenwald_maintenance_capex(
        &samples,
        item.result.valuation.fcf_to_net_income,
        policy.filter4.maintenance_capex_divergence_max,
        policy.filter4.fcf_to_net_income_min,
    );
    item.result.valuation.estimated_maintenance_capex = assessment.estimated_maintenance_capex;
    if assessment.diverges_sharply {
        review_item(
            &item.result,
            reviews,
            "maintenance_capex_divergence",
            false,
            "Reported CapEx diverges sharply from the Greenwald 5-year maintenance CapEx estimate (cross-checked against D&A). Separate growth CapEx from maintenance CapEx using the 10-K.",
        );
        if let Some(review) = reviews.last_mut() {
            if let Some(reported) = assessment.reported_capex {
                review
                    .evidence
                    .insert("reported_capex".into(), reported.to_string());
            }
            if let Some(estimated) = assessment.estimated_maintenance_capex {
                review
                    .evidence
                    .insert("estimated_maintenance_capex".into(), estimated.to_string());
            }
            if let Some(depreciation) = assessment.depreciation_floor {
                review
                    .evidence
                    .insert("depreciation".into(), depreciation.to_string());
            }
            if let Some(divergence) = assessment.relative_divergence {
                review
                    .evidence
                    .insert("relative_divergence".into(), divergence.to_string());
            }
        }
    }
}

pub(super) fn enrich_mispricing_pretags(
    work: &mut [Work<'_>],
    snapshot: &Snapshot,
    policy: &Policy,
    reviews: &mut [ReviewItem],
) {
    let mispricing_index: std::collections::BTreeMap<String, usize> = reviews
        .iter()
        .enumerate()
        .filter(|(_, review)| review.code == "explain_mispricing")
        .map(|(index, review)| (review.ticker.clone(), index))
        .collect();
    let etf_only: HashSet<&str> = snapshot
        .universe
        .etf_only
        .iter()
        .map(String::as_str)
        .collect();
    let feed_only: HashSet<&str> = snapshot
        .universe
        .feed_only
        .iter()
        .map(String::as_str)
        .collect();
    for item in work.iter_mut() {
        if matches!(
            item.result.status,
            F4Status::ScreenedOut | F4Status::ValueTrap | F4Status::DataIncomplete
        ) {
            continue;
        }
        let margin_samples: Vec<super::determinism::EbitMarginSample> = item
            .years
            .iter()
            .map(|year| super::determinism::EbitMarginSample {
                period_end: year.period_end.clone(),
                revenue: year.revenue,
                operating_income: year.operating_income,
            })
            .collect();
        let has_discontinued_ops = item.years.last().is_some_and(|latest| {
            latest
                .discontinued_operating_cash_flow
                .is_some_and(|v| !v.is_zero())
                || latest.discontinued_net_income.is_some_and(|v| !v.is_zero())
        });
        let recent_index_drop = etf_only.contains(item.result.ticker.as_str())
            || feed_only.contains(item.result.ticker.as_str());
        let input = super::determinism::MispricingPretagInput {
            margin_samples_chronological: &margin_samples,
            filings: &item.issuer.filings,
            as_of: &snapshot.as_of,
            has_discontinued_ops,
            has_restructuring_charge: false,
            bottom_quintile_12m_trend: item.result.trend.bottom_fifth == Some(true),
            market_cap: item.result.market_cap,
            small_mid_cap_max: policy.filter4.small_mid_cap_max,
            recent_index_drop,
        };
        for pretag in super::determinism::pretag_mispricing_causes(&input) {
            if !item.result.mispricing_tags.contains(&pretag.cause) {
                item.result.mispricing_tags.push(pretag.cause);
            }
            if !item.result.mispricing_signals.contains(&pretag.detail) {
                item.result.mispricing_signals.push(pretag.detail);
            }
        }
        if let Some(&review_idx) = mispricing_index.get(&item.result.ticker)
            && let Some(review) = reviews.get_mut(review_idx)
        {
            review
                .evidence
                .insert("signals".into(), item.result.mispricing_signals.join(" | "));
        }
    }
}

pub(super) fn approved_or_hold(
    result: &mut SecurityResult,
    reviews: &mut Vec<ReviewItem>,
    code: &str,
    approval: Option<&Verified<Approval>>,
    question: &str,
) -> bool {
    match approval.map(|approval| approval.value) {
        Some(Approval::Approved) => true,
        Some(Approval::Declined) => {
            result.status = F4Status::AnchorFailed;
            result
                .reasons
                .push(format!("Verified review declined {code}"));
            false
        }
        None => {
            if result.status != F4Status::AnchorFailed {
                hold(result, reviews, code, question);
            }
            false
        }
    }
}

pub(super) fn hold(
    result: &mut SecurityResult,
    reviews: &mut Vec<ReviewItem>,
    code: &str,
    question: &str,
) {
    result.status = F4Status::ReviewRequired;
    result.reasons.push(question.into());
    review_item(result, reviews, code, true, question);
}

pub(super) fn review_item(
    result: &SecurityResult,
    reviews: &mut Vec<ReviewItem>,
    code: &str,
    blocking: bool,
    question: &str,
) {
    reviews.push(ReviewItem {
        id: format!("{}:{code}", result.ticker),
        ticker: result.ticker.clone(),
        code: code.into(),
        blocking,
        question: question.into(),
        evidence: std::collections::BTreeMap::new(),
    });
}

#[cfg(test)]
mod proptests {
    use proptest::prelude::*;

    use super::{
        Approval, F4Status, Gate, ReviewItem, SecurityResult, Verified, apply_value_trap_gates,
    };
    use crate::filter4::{
        Alternatives, AnchorResults, CheapnessMetrics, Ranking, Trend, Valuation, ValueTrapGates,
    };

    fn make_gate(kind: u8) -> Gate {
        match kind % 4 {
            0 => Gate::Pass("ok".into()),
            1 => Gate::Fail("hard trap".into()),
            2 => Gate::Missing("missing data".into()),
            _ => Gate::Review("needs review".into()),
        }
    }

    fn make_approval(kind: u8) -> Option<Verified<Approval>> {
        match kind % 3 {
            0 => None,
            1 => Some(Verified {
                value: Approval::Approved,
                reference: "ref:ok".into(),
            }),
            _ => Some(Verified {
                value: Approval::Declined,
                reference: "ref:no".into(),
            }),
        }
    }

    fn blank_result() -> SecurityResult {
        SecurityResult {
            ticker: "TST".into(),
            issuer_id: "cik:0000000001".into(),
            name: "Test Corp".into(),
            sector_group: "standard".into(),
            exchange: None,
            status: F4Status::Pass,
            reasons: Vec::new(),
            price: None,
            shares: None,
            market_cap: None,
            market_cap_tier: None,
            market_cap_lower_bound: None,
            enterprise_value: None,
            annual_years: 5,
            latest_fiscal_period: None,
            metrics: CheapnessMetrics::default(),
            ranking: Ranking::default(),
            fcf_gate: Gate::Pass("ok".into()),
            gates: ValueTrapGates {
                cash_profitability: Gate::Pass("ok".into()),
                cash_conversion: Gate::Pass("ok".into()),
                accruals: Gate::Pass("ok".into()),
                dilution: Gate::Pass("ok".into()),
                asset_growth: Gate::Pass("ok".into()),
            },
            valuation: Valuation::default(),
            anchors: AnchorResults::default(),
            alternatives: Alternatives::default(),
            trend: Trend::default(),
            mispricing_signals: Vec::new(),
            mispricing_tags: Vec::new(),
            caveats: Vec::new(),
        }
    }

    proptest! {
        #[test]
        fn apply_value_trap_gates_enforces_precedence_and_no_orphan_reviews(
            g0 in 0_u8..4, a0 in 0_u8..3,
            g1 in 0_u8..4, a1 in 0_u8..3,
            g2 in 0_u8..4, a2 in 0_u8..3,
            g3 in 0_u8..4, a3 in 0_u8..3,
        ) {
            let ap0 = make_approval(a0);
            let ap1 = make_approval(a1);
            let ap2 = make_approval(a2);
            let ap3 = make_approval(a3);
            let gates = [
                ("cash_conversion", make_gate(g0), ap0.as_ref()),
                ("asset_growth", make_gate(g1), ap1.as_ref()),
                ("dilution", make_gate(g2), ap2.as_ref()),
                ("accruals", make_gate(g3), ap3.as_ref()),
            ];
            let has_fail = gates.iter().any(|(_, g, a)| {
                matches!(g, Gate::Fail(_))
                    || (matches!(g, Gate::Review(_)) && a.is_some_and(|v| v.value == Approval::Declined))
            });
            let has_missing = gates.iter().any(|(_, g, _)| matches!(g, Gate::Missing(_)));
            let has_open_review = gates.iter().any(|(_, g, a)| {
                matches!(g, Gate::Review(_)) && !a.is_some_and(|v| v.value == Approval::Approved)
            });

            let mut result = blank_result();
            let mut reviews: Vec<ReviewItem> = Vec::new();
            let passed = apply_value_trap_gates(&mut result, &mut reviews, &gates);

            if has_fail {
                prop_assert!(!passed);
                prop_assert_eq!(result.status, F4Status::ValueTrap);
                prop_assert!(reviews.is_empty());
            } else if has_missing {
                prop_assert!(!passed);
                prop_assert_eq!(result.status, F4Status::DataIncomplete);
                prop_assert!(reviews.is_empty());
            } else if has_open_review {
                prop_assert!(!passed);
                prop_assert_eq!(result.status, F4Status::ReviewRequired);
                prop_assert!(!reviews.is_empty());
            } else {
                prop_assert!(passed);
                prop_assert_eq!(result.status, F4Status::Pass);
                prop_assert!(reviews.is_empty());
            }
        }
    }
}
