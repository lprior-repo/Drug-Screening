use std::collections::{BTreeMap, BTreeSet};

use crate::error::{Error, Result};
use crate::model::{Dataset, MAX_SECURITIES, Universe};

use super::RefreshOptions;
use super::collect::Collector;
use super::fmp::{self, Holdings, Member};
use super::parse::add_gap;
use super::transport::{Provider, Request, Service};
use super::us_universe::canonical_ticker;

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
        members
            .iter()
            .map(|member| canonical_ticker(&member.ticker))
            .collect()
    });
    let etf_set: BTreeSet<String> = holdings.as_ref().map_or_else(BTreeSet::new, |holdings| {
        holdings
            .members
            .iter()
            .map(|member| canonical_ticker(&member.ticker))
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

/// Build a provisional roster from the dated official sponsor workbook or an
/// explicit dated local CSV override. Neither input certifies index membership.
pub(super) fn collect_free(
    options: &RefreshOptions,
    provider: &mut Provider,
    collector: &mut Collector,
) -> Result<Membership> {
    let request = Request {
        dataset: Dataset::EtfHoldings,
        subject: None,
        service: Service::Sponsor,
        endpoint: "library-content/products/fund-data/etfs/us/holdings-daily-us-en-spy.xlsx".into(),
        query: Vec::new(),
    };
    let index = if let Some(path) = &options.etf_holdings {
        let local_request = Request {
            dataset: Dataset::EtfHoldings,
            subject: None,
            service: Service::LocalEtf,
            endpoint: "holdings.csv".into(),
            query: Vec::new(),
        };
        collector.local(
            &local_request,
            path,
            &options.captured_at,
            provider.synthetic(),
        )?
    } else {
        collector.fetch(provider, &request)?
    }
    .ok_or_else(|| Error::Source("dated sponsor holdings input unavailable".into()))?;
    let (members, effective_date, non_equity_positions, source_rows, provenance_source) = if options
        .etf_holdings
        .is_some()
    {
        let local_request = Request {
            dataset: Dataset::EtfHoldings,
            subject: None,
            service: Service::LocalEtf,
            endpoint: "holdings.csv".into(),
            query: Vec::new(),
        };
        match fmp::holdings(collector.payload(index)?) {
            Ok(holdings) => {
                let source_rows = holdings.members.len();
                let mut members = Vec::new();
                let mut non_equity_positions = Vec::new();
                for (row_index, member) in holdings.members.into_iter().enumerate() {
                    if member.ticker == "-"
                        || member.ticker == "USD"
                        || member.ticker.eq_ignore_ascii_case("CASH")
                        || member.name.to_ascii_uppercase().contains("CONTRA")
                    {
                        non_equity_positions.push(super::sponsor::SponsorNonEquityPosition {
                                row_id: row_index.saturating_add(1).to_string(),
                                identifier: member.ticker,
                                name: member.name,
                                reason: "cash or contra position; retained in sponsor denominator but not issuer equity".into(),
                            });
                    } else {
                        members.push(member);
                    }
                }
                (
                    members,
                    holdings.effective_date,
                    non_equity_positions,
                    source_rows,
                    local_request.source(provider.synthetic()),
                )
            }
            Err(error) => {
                collector.parse_gap(&local_request, &error)?;
                return Err(Error::Source("dated holdings fixture rejected".into()));
            }
        }
    } else {
        match super::sponsor::parse_spy_workbook(&collector.payload(index)?.bytes) {
            Ok(roster) => (
                roster.members,
                Some(roster.effective_date),
                roster.non_equity_positions,
                roster.source_rows,
                request.source(provider.synthetic()),
            ),
            Err(error) => {
                collector.parse_gap(&request, &error)?;
                return Err(Error::Source("official SPY workbook rejected".into()));
            }
        }
    };
    if effective_date.as_deref() != Some(options.as_of.as_str()) {
        add_gap(
            &mut collector.gaps,
            None,
            Dataset::EtfHoldings,
            "holdings_effective_date_unverified",
            "sponsor roster must carry one as_of date equal to the requested snapshot date",
        )?;
        return Err(Error::Source(
            "sponsor holdings roster is not dated for the requested snapshot date".into(),
        ));
    }
    if members.is_empty() {
        add_gap(
            &mut collector.gaps,
            None,
            Dataset::EtfHoldings,
            "sponsor_roster_no_equity_positions",
            "dated sponsor roster contains only cash/contra rows and cannot produce an equity universe",
        )?;
        return Err(Error::Source(
            "dated sponsor roster has no eligible equity positions".into(),
        ));
    }
    add_gap(
        &mut collector.gaps,
        None,
        Dataset::Constituents,
        "membership_provisional",
        "membership comes from dated sponsor holdings without an independent index feed; it is not certified as complete",
    )?;
    if !non_equity_positions.is_empty() {
        add_gap(
            &mut collector.gaps,
            None,
            Dataset::EtfHoldings,
            "sponsor_non_security_rows_retained",
            format!(
                "{} of {source_rows} dated sponsor positions are non-equity cash/contra rows; each is listed in the snapshot universe and retained in the raw workbook payload",
                non_equity_positions.len()
            ),
        )?;
    }
    Ok(Membership {
        universe: Universe {
            source: provenance_source,
            membership_complete: false,
            cross_check: format!(
                "dated sponsor roster only; {source_rows} total positions including {} retained non-equity rows; no independent index membership cross-check; provisional",
                non_equity_positions.len()
            ),
            sponsor_position_count: Some(source_rows),
            non_equity_positions: non_equity_positions
                .into_iter()
                .map(|position| crate::model::ExcludedSponsorPosition {
                    row_id: position.row_id,
                    ticker: (!position.identifier.starts_with("row:"))
                        .then_some(position.identifier),
                    name: position.name,
                    reason: position.reason,
                })
                .collect(),
            etf_only: Vec::new(),
            feed_only: Vec::new(),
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
            let key = canonical_ticker(&member.ticker);
            if members.insert(key, member).is_some() {
                return Err(Error::Integrity(
                    "duplicate feed member after validation".into(),
                ));
            }
        }
    }
    if let Some(holdings) = holdings {
        for member in holdings.members {
            let key = canonical_ticker(&member.ticker);
            if !members.contains_key(&key) {
                if members.len() >= MAX_SECURITIES {
                    return Err(Error::Limit("combined universe member count".into()));
                }
                if members.insert(key, member).is_some() {
                    return Err(Error::Integrity(
                        "duplicate ETF member after validation".into(),
                    ));
                }
            }
        }
    }
    Ok(members.into_values().collect())
}
