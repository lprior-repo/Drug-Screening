use std::collections::{BTreeMap, BTreeSet};

use crate::error::{Error, Result};
use crate::model::{Dataset, MAX_SECURITIES, Universe};

use super::RefreshOptions;
use super::collect::Collector;
use super::fmp::{self, Holdings, Member};
use super::parse::add_gap;
use super::transport::{Provider, Request, Service};

pub(super) struct Membership {
    pub universe: Universe,
    pub members: Vec<Member>,
}

pub(super) fn collect(
    options: &RefreshOptions,
    provider: &mut Provider,
    collector: &mut Collector,
) -> Result<Membership> {
    let feed_request = Request {
        dataset: Dataset::Constituents,
        subject: None,
        service: Service::Fmp,
        endpoint: "sp500-constituent".into(),
        query: Vec::new(),
    };
    let feed = match collector.fetch(provider, &feed_request)? {
        Some(index) => match fmp::constituents(collector.payload(index)?) {
            Ok(members) => Some(members),
            Err(error) => {
                collector.parse_gap(&feed_request, &error)?;
                None
            }
        },
        None => None,
    };
    let holdings = collect_holdings(options, provider, collector)?;
    let feed_set: BTreeSet<String> = feed.as_ref().map_or_else(BTreeSet::new, |members| {
        members.iter().map(|member| member.ticker.clone()).collect()
    });
    let etf_set: BTreeSet<String> = holdings.as_ref().map_or_else(BTreeSet::new, |holdings| {
        holdings
            .members
            .iter()
            .map(|member| member.ticker.clone())
            .collect()
    });
    let etf_only: Vec<String> = etf_set.difference(&feed_set).cloned().collect();
    let feed_only: Vec<String> = feed_set.difference(&etf_set).cloned().collect();
    let matched =
        feed.is_some() && holdings.is_some() && etf_only.is_empty() && feed_only.is_empty();
    let dated = holdings
        .as_ref()
        .and_then(|holdings| holdings.effective_date.as_deref())
        == Some(options.as_of.as_str());
    // Require at least 500 feed securities here; acquire() applies the
    // authoritative distinct-issuer check after identity reconciliation.
    let membership_complete = matched && dated && !provider.synthetic() && feed_set.len() >= 500;
    let cross_check = cross_check(
        collector,
        provider.synthetic(),
        matched,
        dated,
        feed.is_some(),
        holdings.is_some(),
    )?;
    let source = if feed.is_some() {
        feed_request.source(provider.synthetic())
    } else {
        "local ETF fallback; feed membership unavailable".into()
    };
    let members = merge_members(feed, holdings)?;
    if members.is_empty() {
        return Err(Error::Source("no usable constituent universe or ETF fallback; refresh cannot publish an empty snapshot".into()));
    }
    if !provider.synthetic() && feed_set.len() < 500 {
        add_gap(
            &mut collector.gaps,
            None,
            Dataset::Constituents,
            "universe_size_sanity_check",
            "fewer than 500 feed securities; full S&P 500 membership has not been established",
        )?;
    }
    Ok(Membership {
        universe: Universe {
            source,
            membership_complete,
            cross_check,
            etf_only,
            feed_only,
            sponsor_position_count: None,
            non_equity_positions: Vec::new(),
        },
        members,
    })
}

fn collect_holdings(
    options: &RefreshOptions,
    provider: &mut Provider,
    collector: &mut Collector,
) -> Result<Option<Holdings>> {
    let request = Request {
        dataset: Dataset::EtfHoldings,
        subject: None,
        service: Service::LocalEtf,
        endpoint: "holdings.csv".into(),
        query: Vec::new(),
    };
    let index = if let Some(path) = &options.etf_holdings {
        collector.local(&request, path, &options.captured_at, provider.synthetic())?
    } else if provider.fixture_has(&Dataset::EtfHoldings) {
        collector.fetch(provider, &request)?
    } else {
        collector.not_requested(
            &request,
            provider.synthetic(),
            "missing_membership_cross_check",
            "no ETF holdings CSV supplied; index membership is unverified",
        )?;
        None
    };
    match index {
        Some(index) => match fmp::holdings(collector.payload(index)?) {
            Ok(holdings) => Ok(Some(holdings)),
            Err(error) => {
                collector.parse_gap(&request, &error)?;
                Ok(None)
            }
        },
        None => Ok(None),
    }
}

fn cross_check(
    collector: &mut Collector,
    synthetic: bool,
    matched: bool,
    dated: bool,
    has_feed: bool,
    has_holdings: bool,
) -> Result<String> {
    if synthetic {
        add_gap(
            &mut collector.gaps,
            None,
            Dataset::Constituents,
            "synthetic_fixture",
            "synthetic data validates parsers only; paid entitlement and live whole-index coverage are untested",
        )?;
    }
    if has_feed && has_holdings && !matched {
        add_gap(
            &mut collector.gaps,
            None,
            Dataset::Constituents,
            "membership_mismatch",
            "feed and supplied ETF ticker sets differ; union retained, discrepancies listed",
        )?;
    }
    if has_holdings && !dated {
        add_gap(
            &mut collector.gaps,
            None,
            Dataset::EtfHoldings,
            "holdings_effective_date_unverified",
            "holdings CSV lacks a single as_of date equal to the requested date; current membership is unverified",
        )?;
    }
    if !has_feed {
        add_gap(
            &mut collector.gaps,
            None,
            Dataset::Constituents,
            "feed_membership_unavailable",
            "feed constituents unavailable; ETF fallback cannot establish independently validated index membership",
        )?;
    }
    let description = match (has_feed, has_holdings, matched, dated) {
        (true, true, true, true) => "feed and supplied dated ETF ticker sets match",
        (true, true, true, false) => "ticker sets match; holdings effective date unverified",
        (true, true, false, _) => "ticker-set mismatch; union preserved",
        (false, true, _, _) => "ETF fallback only; feed cross-check unavailable",
        (_, false, _, _) => "no usable ETF cross-check",
    };
    Ok(if synthetic {
        format!("synthetic: {description}")
    } else {
        description.into()
    })
}

fn merge_members(feed: Option<Vec<Member>>, holdings: Option<Holdings>) -> Result<Vec<Member>> {
    let mut members = BTreeMap::new();
    if let Some(feed) = feed {
        for member in feed {
            if members.insert(member.ticker.clone(), member).is_some() {
                return Err(Error::Integrity(
                    "duplicate feed member after validation".into(),
                ));
            }
        }
    }
    if let Some(holdings) = holdings {
        for member in holdings.members {
            if !members.contains_key(&member.ticker) {
                if members.len() >= MAX_SECURITIES {
                    return Err(Error::Limit("combined universe member count".into()));
                }
                if members.insert(member.ticker.clone(), member).is_some() {
                    return Err(Error::Integrity(
                        "duplicate ETF member after validation".into(),
                    ));
                }
            }
        }
    }
    Ok(members.into_values().collect())
}
