//! Dated issuer equity from class counts established by the filing cover.
use std::collections::{BTreeMap, BTreeSet};

use rust_decimal::Decimal;

use crate::model::{SecClassShares, Security, Snapshot, SnapshotMode};

use super::{Work, Year, add, date_days, dated_price, div, mul, sub, verified_split_factor};

#[derive(Default)]
pub(super) struct FiledEquity {
    pub lower_bound: Option<Decimal>,
    pub market_cap: Option<Decimal>,
    pub equivalent_shares: Option<Decimal>,
}

fn ticker_key(ticker: &str) -> String {
    ticker
        .chars()
        .filter(|character| !matches!(character, '.' | '-'))
        .map(|character| character.to_ascii_uppercase())
        .collect()
}

struct ListedClass<'a> {
    class: &'a SecClassShares,
    ticker: &'a str,
    split: Decimal,
    shares: Decimal,
    capitalization: Decimal,
    exact: bool,
}

fn share_floor(shares: Decimal, decimals: &str) -> Option<(Decimal, bool)> {
    if decimals == "INF" {
        return Some((shares, true));
    }
    let places = decimals.parse::<i32>().ok()?;
    if places >= 0 {
        return Some((shares, true));
    }
    let order = u32::try_from(places.checked_neg()?).ok()?;
    let uncertainty = div(Decimal::from(10_u64.checked_pow(order)?), Decimal::TWO)?;
    let acceptable = shares > Decimal::ZERO
        && div(uncertainty, shares).is_some_and(|relative| relative <= Decimal::new(1, 3));
    Some((sub(shares, uncertainty)?.max(Decimal::ZERO), acceptable))
}

pub(super) fn filed_equity(
    snapshot: &Snapshot,
    work: &Work<'_>,
    listings: &[&Security],
    latest: &Year,
    max_age: u32,
) -> FiledEquity {
    if snapshot.mode != SnapshotMode::Live
        || listings
            .iter()
            .any(|listing| listing.share_basis_override.is_some())
    {
        return FiledEquity::default();
    }
    let Some(balance) = latest.current_balance.as_ref() else {
        return FiledEquity::default();
    };
    let Some(quote_date) = work.security.price_date.as_deref() else {
        return FiledEquity::default();
    };
    let newer_period = work.issuer.filings.iter().any(|filing| {
        filing.filing_date.as_str() <= quote_date
            && matches!(
                filing.form.as_str(),
                "10-K" | "10-Q" | "20-F" | "40-F" | "10-K/A" | "10-Q/A" | "20-F/A" | "40-F/A"
            )
            && filing
                .report_date
                .as_deref()
                .is_some_and(|period| period > balance.period_end.as_str() && period <= quote_date)
    });
    if newer_period || balance.filing_date.as_str() > quote_date {
        return FiledEquity::default();
    }

    let mut quotes = BTreeMap::new();
    for listing in listings {
        if quotes
            .insert(ticker_key(&listing.ticker), *listing)
            .is_some()
        {
            return FiledEquity::default();
        }
    }
    let common: Vec<_> = balance
        .cover_classes
        .iter()
        .filter(|class| class.is_common && class.shares > Decimal::ZERO)
        .collect();
    let mut symbols = BTreeSet::new();
    let mut duplicates = BTreeSet::new();
    for class in &common {
        if let Some(symbol) = class.ticker.as_deref().map(ticker_key)
            && !symbols.insert(symbol.clone())
        {
            duplicates.insert(symbol);
        }
    }
    let listed: Vec<_> = common
        .iter()
        .filter_map(|class| {
            let symbol = ticker_key(class.ticker.as_deref()?);
            let security = quotes.get(&symbol).copied()?;
            if duplicates.contains(&symbol)
                || security.price_date.as_deref() != Some(quote_date)
                || class.shares_as_of.as_str() < balance.period_end.as_str()
                || class.shares_as_of > balance.filing_date
                || date_days(&class.shares_as_of, quote_date).is_none_or(|age| age > 135)
            {
                return None;
            }
            let price = dated_price(security, &snapshot.as_of, max_age).ok()?;
            let split = verified_split_factor(
                security,
                &class.shares_as_of,
                quote_date,
                &snapshot.as_of,
                false,
            )
            .ok()?;
            let (minimum_shares, exact) = share_floor(class.shares, class.precision.as_deref()?)?;
            let shares = mul(minimum_shares, split)?;
            (shares > Decimal::ZERO).then_some(())?;
            Some(ListedClass {
                class,
                ticker: &security.ticker,
                split,
                shares,
                capitalization: mul(price, shares)?,
                exact,
            })
        })
        .collect();

    let parity = common.len() == 1
        || balance
            .same_economic_claim
            .as_ref()
            .is_some_and(|evidence| {
                common
                    .iter()
                    .all(|class| evidence.members.contains(&class.member))
            });
    calculate(
        &listed,
        balance.cover_classes_complete,
        common.len(),
        listings.len(),
        &work.security.ticker,
        parity,
    )
}

fn calculate(
    listed: &[ListedClass<'_>],
    complete_cover: bool,
    common_count: usize,
    listing_count: usize,
    ticker: &str,
    parity: bool,
) -> FiledEquity {
    let Some(first) = listed.first() else {
        return FiledEquity::default();
    };
    let joint_basis = complete_cover
        && listed
            .iter()
            .all(|item| item.class.shares_as_of == first.class.shares_as_of);
    let class_sum = joint_basis
        .then(|| {
            listed
                .iter()
                .try_fold(Decimal::ZERO, |sum, item| add(sum, item.capitalization))
        })
        .flatten();
    let lower_bound = class_sum.or_else(|| listed.iter().map(|item| item.capitalization).max());
    let valid_total = common_count == listed.len()
        && listed.len() == listing_count
        && listed.iter().any(|item| item.ticker == ticker)
        && listed.iter().all(|item| item.exact);
    let market_cap = class_sum.filter(|_| valid_total);
    let equivalent_shares = market_cap
        .filter(|_| parity && listed.iter().all(|item| item.split == first.split))
        .and_then(|_| {
            listed
                .iter()
                .try_fold(Decimal::ZERO, |sum, item| add(sum, item.shares))
        });
    FiledEquity {
        lower_bound,
        market_cap,
        equivalent_shares,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounded_cover_counts_supply_only_a_conservative_floor() {
        let shares = Decimal::from(51_300_000);
        // 50,000 / 51,300,000 ~= 0.097% <= 0.1% relative rounding tolerance.
        assert_eq!(
            share_floor(shares, "-5"),
            Some((Decimal::from(51_250_000), true))
        );
        // 500,000 / 51,300,000 ~= 0.975% > 0.1% remains conservative floor only.
        assert_eq!(
            share_floor(shares, "-6"),
            Some((Decimal::from(50_800_000), false))
        );
        assert_eq!(share_floor(shares, "0"), Some((shares, true)));
        assert_eq!(share_floor(shares, "INF"), Some((shares, true)));
        assert!(share_floor(shares, "-60").is_none());
    }

    #[test]
    fn distinct_quoted_classes_support_issuer_cap_without_proving_per_share_parity() {
        let a = SecClassShares {
            member: "test:ClassACommonStockMember".into(),
            shares: Decimal::from(10),
            shares_as_of: "2026-11-01".into(),
            precision: Some("INF".into()),
            is_common: true,
            ticker: Some("AAA".into()),
            title: Some("Class A common stock".into()),
            locations: Vec::new(),
        };
        let mut b = a.clone();
        b.member = "test:ClassBCommonStockMember".into();
        let quotes = |a, b| {
            [
                ListedClass {
                    class: a,
                    ticker: "AAA",
                    split: Decimal::ONE,
                    shares: Decimal::from(10),
                    capitalization: Decimal::from(20),
                    exact: true,
                },
                ListedClass {
                    class: b,
                    ticker: "AAB",
                    split: Decimal::ONE,
                    shares: Decimal::from(10),
                    capitalization: Decimal::from(50),
                    exact: true,
                },
            ]
        };
        let priced = calculate(&quotes(&a, &b), true, 2, 2, "AAA", false);
        assert_eq!(priced.market_cap, Some(Decimal::from(70)));
        assert_eq!(priced.equivalent_shares, None);
        let extra_class = calculate(&quotes(&a, &b), true, 3, 2, "AAA", true);
        assert_eq!(extra_class.lower_bound, Some(Decimal::from(70)));
        assert_eq!(extra_class.market_cap, None);

        let later_a = SecClassShares {
            shares_as_of: "2026-11-03".into(),
            ..a.clone()
        };
        let mixed_dates = calculate(&quotes(&later_a, &b), true, 2, 2, "AAA", true);
        assert_eq!(mixed_dates.lower_bound, Some(Decimal::from(50)));
        assert_eq!(mixed_dates.market_cap, None);
    }
}
