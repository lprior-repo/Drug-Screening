//! Entry timing uses comparable completed monthly returns and persists review holds.

use std::collections::BTreeMap;

use rust_decimal::Decimal;

use crate::{
    model::{Security, Snapshot, SnapshotMode},
    policy::Policy,
};

use super::{
    F4Run, F4Status, TimingState, TrendReview, VerifiedSecurity, Work, ceil_count, div,
    month_index, review::parse_date, sub,
};

pub(super) fn trend_ranks(
    work: &mut [Work<'_>],
    policy: &Policy,
    snapshot: &Snapshot,
    evidence: &BTreeMap<String, VerifiedSecurity>,
    prior: Option<&F4Run>,
) {
    let mut representative_returns: Vec<Decimal> = Vec::new();
    for item in work.iter_mut() {
        let value = item
            .result
            .price
            .and_then(|_| verified_return(item.security, snapshot));
        item.result.trend.twelve_month_return = value;
        if item.representative
            && crate::sources::us_universe::is_investable_for_ranking(
                item.result.market_cap,
                policy.filter4.min_investable_market_cap,
            )
            && let Some(value) = value
        {
            representative_returns.push(value);
        }
    }
    representative_returns.sort_unstable();
    let weakest = ceil_count(
        representative_returns.len(),
        policy.filter4.trend_bottom_fraction,
    );
    let previous: BTreeMap<(&str, &str), TimingState> = prior
        .into_iter()
        .flat_map(|run| run.securities.iter())
        .filter(|r| r.trend.stabilization_required || r.status == F4Status::WatchTrend)
        .filter_map(|r| {
            r.trend
                .state
                .filter(|state| {
                    matches!(state, TimingState::Weak | TimingState::WaitForStabilization)
                })
                .map(|state| ((r.issuer_id.as_str(), r.ticker.as_str()), state))
        })
        .collect();
    for item in work {
        let result = &mut item.result;
        let value = result.trend.twelve_month_return;
        let prior_state = previous
            .get(&(result.issuer_id.as_str(), result.ticker.as_str()))
            .copied();
        let review = evidence
            .get(&result.ticker)
            .and_then(|item| item.trend.as_ref())
            .map(|item| item.value);
        result.trend.bottom_fifth = value.and_then(|value| {
            (representative_returns.len() >= policy.filter4.min_universe_for_ranking)
                .then(|| below_cutoff(&representative_returns, value, weakest))
                .flatten()
        });
        let state = timing_state(result.trend.bottom_fifth, prior_state, review);
        result.trend.state = Some(state);
        result.trend.stabilization_required = state == TimingState::WaitForStabilization
            || (state == TimingState::Weak
                && (result.status == F4Status::Pass || prior_state.is_some()));
        if result.status == F4Status::Pass && state != TimingState::Confirmed {
            result.status = F4Status::WatchTrend;
            result.reasons.push(match state {
                TimingState::Weak => "The completed-month 12-month return is in the weakest fifth. Recheck monthly for stabilization.",
                TimingState::Unverified => "The comparable 12-month return or the market ranking is unverified.",
                TimingState::WaitForStabilization => "Entry waits for documented trend stabilization with the price still within the trigger.",
                TimingState::Confirmed => continue,
            }.into());
        }
    }
}

fn timing_state(
    bottom: Option<bool>,
    previous: Option<TimingState>,
    verdict: Option<TrendReview>,
) -> TimingState {
    match bottom {
        None if matches!(
            previous,
            Some(TimingState::Weak | TimingState::WaitForStabilization)
        ) =>
        {
            TimingState::WaitForStabilization
        }
        None => TimingState::Unverified,
        Some(true) => TimingState::Weak,
        Some(false) if verdict == Some(TrendReview::Waiting) => TimingState::WaitForStabilization,
        Some(false)
            if matches!(
                previous,
                Some(TimingState::Weak | TimingState::WaitForStabilization)
            ) && verdict != Some(TrendReview::Stabilized) =>
        {
            TimingState::WaitForStabilization
        }
        Some(false) => TimingState::Confirmed,
    }
}

fn below_cutoff(sorted: &[Decimal], value: Decimal, weakest: usize) -> Option<bool> {
    let lower = sorted.partition_point(|peer| *peer < value);
    let through = sorted.partition_point(|peer| *peer <= value);
    // Treat a tie that straddles the cutoff as unresolved instead of ordering
    // equal returns by ticker or calling the entire tied group weak.
    if lower < weakest && through > weakest {
        None
    } else {
        Some(lower < weakest)
    }
}

fn verified_return(security: &Security, snapshot: &Snapshot) -> Option<Decimal> {
    if snapshot.mode == SnapshotMode::Fixture {
        return completed_month_return(security, &snapshot.as_of);
    }
    verified_daily_return(security, &snapshot.as_of)
}

fn verified_daily_return(security: &Security, as_of: &str) -> Option<Decimal> {
    let history = security
        .price_history
        .as_ref()
        .filter(|history| history.complete)?;
    let price_date = security.price_date.as_deref()?;
    let quote = parse_date(price_date)?;
    let prior_year = quote.year().checked_sub(1)?;
    let anniversary = time::Date::from_calendar_date(prior_year, quote.month(), quote.day())
        .or_else(|_| {
            time::Date::from_calendar_date(prior_year, quote.month(), quote.day().saturating_sub(1))
        })
        .ok()?
        .to_string();
    let adjust_now = history
        .daily_endpoints
        .iter()
        .find(|bar| bar.date == price_date)?;
    let adjust_then = history
        .daily_endpoints
        .iter()
        .filter(|bar| {
            bar.date <= anniversary
                && crate::calendar::price_age(&bar.date, &anniversary).is_ok_and(|age| age == 0)
        })
        .max_by_key(|bar| &bar.date)?;
    if adjust_now.split_adjusted_close <= Decimal::ZERO
        || adjust_then.split_adjusted_close <= Decimal::ZERO
        || !history.payload_hashes.contains(&adjust_now.payload_hash)
        || !history.payload_hashes.contains(&adjust_then.payload_hash)
    {
        return None;
    }
    super::verified_split_factor(security, &adjust_then.date, price_date, as_of, false).ok()?;
    sub(
        div(
            adjust_now.split_adjusted_close,
            adjust_then.split_adjusted_close,
        )?,
        Decimal::ONE,
    )
}

fn completed_month_return(security: &Security, as_of: &str) -> Option<Decimal> {
    let history = security
        .price_history
        .as_ref()
        .filter(|history| history.complete)?;
    let as_of = month_index(as_of)?;
    let latest = as_of.checked_sub(1)?;
    let prior = latest.checked_sub(12)?;
    let close = |month| {
        history
            .split_adjusted_monthly
            .iter()
            .find(|bar| month_index(&bar.month) == Some(month))
            .map(|bar| bar.close)
            .filter(|close| *close > Decimal::ZERO)
    };
    sub(div(close(latest)?, close(prior)?)?, Decimal::ONE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daily_trend_uses_the_prior_anniversary_session_and_corroborated_split_basis() {
        use crate::model::{
            DailyPriceAnchor, MonthlyClose, Observation, PriceHistory, Provenance,
            SplitHistoryCoverage,
        };
        let current = "2026-12-07";
        // The prior anniversary is a Sunday. Friday's completed session applies,
        // and the adjusted close on the following Monday cannot leak in.
        let prior = "2025-12-05";
        let source = "synthetic adjusted prices";
        let anchor = |date: &str, amount| DailyPriceAnchor {
            date: date.into(),
            split_adjusted_close: Decimal::from(amount),
            payload_hash: "test".into(),
        };
        let raw = MonthlyClose {
            month: "2025-11".into(),
            close: Decimal::from(100),
        };
        let mut security = Security {
            ticker: "ABC".into(),
            issuer_id: "abc".into(),
            exchange: None,
            price: Observation::Value {
                amount: Decimal::from(120),
                provenance: Provenance {
                    payload_hash: "test".into(),
                    source: source.into(),
                    location: "raw close".into(),
                    fiscal_period: None,
                    unit: "USD_per_share".into(),
                    retrieved_at: "2026-12-08T00:00:00Z".into(),
                    transformations: Vec::new(),
                },
            },
            price_date: Some(current.into()),
            splits: Vec::new(),
            share_basis: None,
            share_basis_override: None,
            split_history_coverage: Some(SplitHistoryCoverage {
                from_date: Some("2017-01-01".into()),
                through_date: current.into(),
                complete: false,
                source: source.into(),
                limitation: Some("coverage is uncertified".into()),
            }),
            price_history: Some(PriceHistory {
                source: source.into(),
                payload_hashes: vec!["test".into()],
                complete: true,
                raw_monthly: vec![raw.clone()],
                split_adjusted_monthly: vec![raw],
                daily_endpoints: vec![
                    anchor(prior, 100),
                    anchor("2025-12-08", 90),
                    anchor(current, 120),
                ],
            }),
        };
        assert_eq!(
            verified_daily_return(&security, current),
            Some(Decimal::new(2, 1))
        );
        if let Some(history) = &mut security.price_history {
            history.daily_endpoints.retain(|item| item.date != prior);
        }
        assert_eq!(verified_daily_return(&security, current), None);
    }

    #[test]
    fn cutoffs_do_not_discriminate_between_tied_returns() {
        let sorted = [Decimal::ZERO, Decimal::ONE, Decimal::ONE, Decimal::TWO];
        assert_eq!(below_cutoff(&sorted, Decimal::ZERO, 2), Some(true));
        assert_eq!(below_cutoff(&sorted, Decimal::ONE, 2), None);
        assert_eq!(below_cutoff(&sorted, Decimal::TWO, 2), Some(false));
    }

    #[test]
    fn verified_peer_recovery_alone_does_not_release_the_prior_hold() {
        assert_eq!(
            timing_state(Some(false), Some(TimingState::Weak), None),
            TimingState::WaitForStabilization
        );
        assert_eq!(
            timing_state(
                Some(false),
                Some(TimingState::Weak),
                Some(TrendReview::Stabilized)
            ),
            TimingState::Confirmed
        );
        assert_eq!(
            timing_state(None, Some(TimingState::Weak), Some(TrendReview::Stabilized)),
            TimingState::WaitForStabilization
        );
    }
}
