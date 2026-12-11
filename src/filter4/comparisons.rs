//! Objective anchors and contemporaneous alternatives.

use std::collections::BTreeMap;

use rust_decimal::Decimal;

use crate::{
    model::{Snapshot, SnapshotMode},
    policy::Policy,
};

use super::{
    Alternatives, F4Status, Gate, MarketContext, QualityReview, SecurityResult, VerifiedSecurity,
    Work, add, decision, div, fmt, median, mul, pct, review::parse_date, sub,
};

pub(super) fn anchors(
    item: &mut Work<'_>,
    snapshot: &Snapshot,
    policy: &Policy,
    market: &MarketContext,
    evidence: &VerifiedSecurity,
) {
    let r = &mut item.result;
    let a = &mut r.anchors;
    let p = &policy.filter4;
    let earnings_yield = r.metrics.normalized_earnings_yield;
    let qualified = market.defensive == Some(false)
        && evidence
            .quality
            .as_ref()
            .is_some_and(|item| item.value == QualityReview::BothStrong)
        && r.metrics
            .normalized_fcf_yield
            .is_some_and(|y| y >= p.quality_min_fcf_yield)
        && matches!(r.fcf_gate, Gate::Pass(_));
    let pe_limit = if qualified {
        p.pe_quality_max
    } else {
        p.pe_max
    };
    a.normalized_pe = r
        .market_cap
        .zip(item.real_net_income_avg.filter(|avg| *avg > Decimal::ZERO))
        .and_then(|(cap, avg)| div(cap, avg));
    a.pe_limit_applied = Some(pe_limit);
    a.pe_passes = earnings_yield.map(|yield_now| {
        a.normalized_pe.is_some_and(|pe| pe <= pe_limit) && yield_now > Decimal::ZERO
    });
    a.fcf_yield_hurdle = market.fcf_yield_hurdle;
    a.fcf_yield_passes = Some(matches!(r.fcf_gate, Gate::Pass(_)));
    a.earnings_yield_spread = earnings_yield
        .zip(market.ig_yield.map(pct))
        .and_then(|(earnings, ig)| sub(earnings, ig));
    a.earnings_yield_passes = a
        .earnings_yield_spread
        .map(|spread| spread >= policy.valuation.required_ig_spread);
    a.net_payout_positive = r
        .metrics
        .net_payout_yield
        .map(|yield_now| yield_now > Decimal::ZERO);
    a.net_payout_sustainable = item.net_payout_sustainable;
    a.pb_ranking_enabled = super::determinism::pb_ranking_enabled_for_sic(
        super::determinism::SicCode::parse(item.issuer.industry.as_deref()),
        &item.group,
    );
    if let Some(latest) = item.years.last() {
        let pb = r
            .market_cap
            .zip(latest.equity.filter(|equity| *equity > Decimal::ZERO))
            .and_then(|(cap, equity)| div(cap, equity));
        let tangible = latest.tangible_equity().filter(|x| *x > Decimal::ZERO);
        a.price_to_tangible_book = r
            .market_cap
            .zip(tangible)
            .and_then(|(cap, equity)| div(cap, equity));
        a.return_on_tangible_equity = item
            .real_net_income_avg
            .zip(tangible)
            .and_then(|(income, equity)| div(income, equity));
        let goodwill_plus_intangibles = latest
            .goodwill
            .zip(latest.intangibles)
            .and_then(|(goodwill, identifiable)| add(goodwill, identifiable));
        let intangibles = goodwill_plus_intangibles
            .zip(latest.total_assets.filter(|assets| *assets > Decimal::ZERO))
            .and_then(|(intangibles, assets)| div(intangibles, assets));
        let buybacks = latest
            .buybacks
            .zip(r.market_cap)
            .and_then(|(buybacks, cap)| div(buybacks, cap));
        let exemption_input = super::determinism::PePbExemptionInput {
            buybacks: latest.buybacks,
            fcf: latest.fcf(),
            buybacks_over_market_cap: buybacks,
            goodwill_plus_intangibles,
            total_assets: latest.total_assets,
        };
        let exemption_thresholds = super::determinism::ExemptionThresholds {
            heavy_buyback_fcf_fraction: p.heavy_buyback_fcf_fraction,
            heavy_buyback_yield: p.heavy_buyback_yield,
            intangible_heavy_fraction: p.intangible_heavy_fraction,
        };
        a.pe_times_pb_exemption =
            super::determinism::pe_times_pb_auto_exemption(&exemption_input, &exemption_thresholds)
                .or_else(|| {
                    if intangibles.is_some_and(|ratio| ratio >= p.intangible_heavy_fraction) {
                        Some("demonstrated intangible-heavy balance sheet".into())
                    } else {
                        None
                    }
                });
        a.pe_times_pb_applicable = a.pe_times_pb_exemption.is_none()
            && intangibles.is_some()
            && buybacks.is_some()
            && pb.is_some();
        a.pe_times_pb = a.normalized_pe.zip(pb).and_then(|(pe, pb)| mul(pe, pb));
        a.pe_times_pb_passes = a
            .pe_times_pb
            .filter(|_| a.pe_times_pb_applicable)
            .map(|multiple| multiple <= policy.valuation.pe_book_anchor);
    }
    // Offered monthly bars and diluted annual averages cannot establish
    // historical fiscal-end enterprise value. Accept independently sourced
    // period-aligned input using the same exchange-close convention.
    let (history, history_source) = match evidence.ev_ebit_history.as_ref() {
        Some(verified) => {
            let values = verified
                .value
                .iter()
                .filter(|row| {
                    item.years
                        .iter()
                        .any(|year| year.period_end == row.period_end)
                })
                .filter_map(super::HistoricalEvEbit::multiple)
                .collect();
            (values, Some(verified.reference.clone()))
        }
        None if snapshot.mode == SnapshotMode::Fixture => {
            (own_ev_range(item, &snapshot.as_of), None)
        }
        None => (Vec::new(), None),
    };
    let a = &mut item.result.anchors;
    a.ev_to_ebit_own_source = history_source;
    a.ev_to_ebit_own_years = history.len();
    if history.len() >= p.epv_min_years {
        a.ev_to_ebit_own_median = median(&history);
        a.ev_to_ebit_own_min = history.iter().min().copied();
        a.ev_to_ebit_own_max = history.iter().max().copied();
    }
}

fn own_ev_range(item: &Work<'_>, as_of: &str) -> Vec<Decimal> {
    let Some(history) = item
        .security
        .price_history
        .as_ref()
        .filter(|history| history.complete)
    else {
        return Vec::new();
    };
    item.years
        .iter()
        .filter_map(|year| {
            let day = parse_date(&year.period_end)?;
            if year.share_basis_date != year.period_end {
                return None;
            }
            // Allow standard calendar month-ends and 52/53-week fiscal calendars
            // whose period end falls within 5 days of a month-end.
            let month = if day
                .checked_add(time::Duration::days(6))
                .is_some_and(|later| later.month() != day.month())
            {
                year.period_end.get(..7)?.to_owned()
            } else if day.day() <= 5 {
                let prior = day.checked_sub(time::Duration::days(i64::from(day.day())))?;
                format!("{:04}-{:02}", prior.year(), u8::from(prior.month()))
            } else {
                return None;
            };
            if month.as_str() >= as_of.get(..7)? {
                return None;
            }
            let close = history
                .raw_monthly
                .iter()
                .find(|bar| bar.month == month)?
                .close;
            let market_cap = mul(close, year.shares?)?;
            let ev = add(market_cap, year.net_claims()?)?;
            div(
                ev,
                year.operating_income.filter(|ebit| *ebit > Decimal::ZERO)?,
            )
            .filter(|multiple| *multiple > Decimal::ZERO)
        })
        .collect()
}

pub(super) fn needs_anchor_review(r: &SecurityResult) -> bool {
    let a = &r.anchors;
    let ev_history = a
        .ev_to_ebit
        .zip(a.ev_to_ebit_own_max)
        .is_some_and(|(current, max)| current <= max);
    let ev_peers = a
        .ev_to_ebit
        .zip(a.ev_to_ebit_peer_median)
        .is_some_and(|(current, peers)| a.ev_to_ebit_peers >= 3 && current <= peers);
    a.pe_passes != Some(true)
        || a.earnings_yield_passes != Some(true)
        || !ev_history
        || !ev_peers
        || a.net_payout_sustainable != Some(true)
        || (a.pe_times_pb_exemption.is_none() && a.pe_times_pb_passes != Some(true))
        || a.price_to_tangible_book
            .is_none_or(|multiple| multiple > Decimal::ONE)
}

pub(super) fn peer_ev_ebit(work: &mut [Work<'_>]) {
    let mut by_industry: BTreeMap<&str, Vec<(&str, Decimal)>> = BTreeMap::new();
    for item in work.iter_mut().filter(|item| item.blocking_data.is_empty()) {
        item.result.anchors.ev_to_ebit = item
            .result
            .enterprise_value
            .filter(|ev| *ev > Decimal::ZERO)
            .zip(
                item.years
                    .last()
                    .and_then(|y| y.operating_income)
                    .filter(|x| *x > Decimal::ZERO),
            )
            .and_then(|(ev, ebit)| div(ev, ebit));
        if item.representative
            && let Some((industry, value)) = item
                .issuer
                .industry
                .as_deref()
                .zip(item.result.anchors.ev_to_ebit)
        {
            by_industry
                .entry(industry)
                .or_default()
                .push((&item.issuer.id, value));
        }
    }
    let by_industry: BTreeMap<_, _> = by_industry
        .into_iter()
        .map(|(industry, values)| (industry, Cohort::new(values)))
        .collect();
    for item in work.iter_mut() {
        if let Some(peers) = item
            .issuer
            .industry
            .as_deref()
            .and_then(|industry| by_industry.get(industry))
        {
            let (median, count) = peers.median_excluding(&item.issuer.id);
            item.result.anchors.ev_to_ebit_peers = count;
            item.result.anchors.ev_to_ebit_peer_median = (count >= 3).then_some(median).flatten();
        }
    }
}

/// Sorted values and an issuer-to-position index allow a leave-one-out
/// comparison without rescanning or resorting the cohort for each security.
struct Cohort<'a> {
    values: Vec<Decimal>,
    positions: BTreeMap<&'a str, usize>,
}

impl<'a> Cohort<'a> {
    fn new(mut values: Vec<(&'a str, Decimal)>) -> Self {
        values.sort_unstable_by_key(|(id, value)| (*value, *id));
        let positions = values
            .iter()
            .enumerate()
            .map(|(position, (id, _))| (*id, position))
            .collect();
        let values = values.into_iter().map(|(_, value)| value).collect();
        Self { values, positions }
    }

    fn median_excluding(&self, excluded: &str) -> (Option<Decimal>, usize) {
        let omitted = self.positions.get(excluded).copied();
        let count = self
            .values
            .len()
            .saturating_sub(usize::from(omitted.is_some()));
        if count == 0 {
            return (None, 0);
        }
        let at = |position: usize| {
            let offset = usize::from(omitted.is_some_and(|omitted| omitted <= position));
            self.values.get(position.checked_add(offset)?).copied()
        };
        let mid = count / 2;
        let value = if count % 2 == 0 {
            mid.checked_sub(1)
                .and_then(at)
                .zip(at(mid))
                .and_then(|(lower, upper)| add(lower, upper).and_then(|sum| div(sum, Decimal::TWO)))
        } else {
            at(mid)
        };
        (value, count)
    }
}

pub(super) fn compare_alternatives(
    work: &mut [Work<'_>],
    market: &MarketContext,
    evidence: &BTreeMap<String, VerifiedSecurity>,
    reviews: &mut Vec<super::ReviewItem>,
) {
    let ig = market.ig_yield.map(pct);
    let bills = market.tbill_3m.map(pct);
    // Pass 1: resolve alternatives approvals so declined/incomplete issuers do not contaminate the comparables cohort.
    let mut review_indices: Vec<(usize, usize)> = Vec::new();
    for (idx, item) in work.iter_mut().enumerate() {
        if item.result.valuation.intrinsic_value_per_share.is_none()
            || item.result.status != F4Status::Pass
        {
            continue;
        }
        let review = evidence.get(&item.result.ticker);
        let yield_now = cash_yield(item, review);
        if ig.is_none() || bills.is_none() || yield_now.is_none() {
            decision::hold(
                &mut item.result,
                reviews,
                "alternatives_data",
                "Compare with current comparable cash, investment-grade bond and 3-month Treasury investment yields.",
            );
        } else {
            decision::approved_or_hold(
                &mut item.result,
                reviews,
                "alternatives",
                review.and_then(|review| review.alternatives.as_ref()),
                "Assess the yield spreads and business risk against available bonds, Treasury bills and other valuation-qualified issuers.",
            );
        }
        if item.result.status == F4Status::ReviewRequired
            && let Some(review_idx) = reviews.len().checked_sub(1)
        {
            review_indices.push((idx, review_idx));
        }
    }
    // Pass 2: build comparables strictly from issuers whose final status remains Pass.
    let mut issuer_yields = BTreeMap::new();
    for item in work
        .iter()
        .filter(|item| item.result.status == F4Status::Pass)
    {
        if let Some(value) = cash_yield(item, evidence.get(&item.result.ticker)) {
            issuer_yields
                .entry(item.issuer.id.as_str())
                .or_insert(value);
        }
    }
    let comparables = Cohort::new(issuer_yields.into_iter().collect());
    for item in work.iter_mut() {
        if item.result.valuation.intrinsic_value_per_share.is_none() {
            continue;
        }
        let yield_now = cash_yield(item, evidence.get(&item.result.ticker));
        let (median, count) = comparables.median_excluding(&item.issuer.id);
        item.result.alternatives = Alternatives {
            fcf_spread_over_ig: yield_now.zip(ig).and_then(|(y, i)| sub(y, i)),
            fcf_spread_over_tbill: yield_now.zip(bills).and_then(|(y, t)| sub(y, t)),
            fcf_spread_over_median_passer: yield_now.zip(median).and_then(|(y, m)| sub(y, m)),
            comparable_issuers: count,
        };
    }
    for (work_idx, review_idx) in review_indices {
        if let (Some(item), Some(review)) = (work.get(work_idx), reviews.get_mut(review_idx)) {
            let a = &item.result.alternatives;
            review.evidence.extend([
                ("ig_spread".into(), fmt(a.fcf_spread_over_ig)),
                ("tbill_spread".into(), fmt(a.fcf_spread_over_tbill)),
                ("equity_spread".into(), fmt(a.fcf_spread_over_median_passer)),
                (
                    "other_qualified_issuers".into(),
                    a.comparable_issuers.to_string(),
                ),
            ]);
        }
    }
}

fn cash_yield(item: &Work<'_>, evidence: Option<&VerifiedSecurity>) -> Option<Decimal> {
    if item.group == "standard" {
        item.result.metrics.normalized_fcf_yield
    } else {
        evidence?
            .financial_valuation
            .as_ref()
            .map(|item| item.value.comparable_cash_yield)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cohort_median_excludes_all_rows_belonging_to_the_candidate() {
        let cohort = Cohort::new(vec![
            ("A", Decimal::from(8)),
            ("B", Decimal::from(5)),
            ("C", Decimal::from(3)),
        ]);
        assert_eq!(cohort.median_excluding("A"), (Some(Decimal::from(4)), 2));
        assert_eq!(cohort.median_excluding("B"), (Some(Decimal::new(55, 1)), 2));
        assert_eq!(cohort.median_excluding("D"), (Some(Decimal::from(5)), 3));
        let alone = Cohort::new(vec![("A", Decimal::from(8))]);
        assert_eq!(alone.median_excluding("A"), (None, 0));
    }
}
