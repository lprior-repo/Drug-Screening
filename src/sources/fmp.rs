//! FMP stable wire normalization, without economic or investment calculations.
//!
//! Endpoint documentation verified 2026-12-03:
//! <https://site.financialmodelingprep.com/developer/docs/stable/sp-500>,
//! <https://site.financialmodelingprep.com/developer/docs/stable/income-statement>,
//! <https://site.financialmodelingprep.com/developer/docs/stable/balance-sheet-statement>,
//! <https://site.financialmodelingprep.com/developer/docs>,
//! <https://site.financialmodelingprep.com/developer/docs/stable/historical-price-eod-non-split-adjusted>,
//! <https://site.financialmodelingprep.com/developer/docs/stable/splits-company>.

use std::collections::{BTreeMap, BTreeSet};

use rust_decimal::Decimal;
use serde_json::Value;

use crate::error::{Error, Result};
use crate::model::{
    AnnualRecord, Dataset, Gap, MAX_SECURITIES, MAX_YEARS, Observation, Provenance, RawPayload,
    Split, validate_date,
};

use super::parse::{self, NumericContext, add_gap};

pub(super) const INCOME_FIELDS: &[&str] = &[
    "revenue",
    "operatingIncome",
    "netIncome",
    "weightedAverageShsOutDil",
    "interestExpense",
];
pub(super) const BALANCE_FIELDS: &[&str] = &[
    "cashAndCashEquivalents",
    "shortTermInvestments",
    "totalDebt",
    "capitalLeaseObligations",
    "preferredStock",
    "minorityInterest",
    "totalStockholdersEquity",
    "goodwill",
    "intangibleAssets",
    "totalCurrentAssets",
    "totalLiabilities",
];
pub(super) const CASH_FLOW_FIELDS: &[&str] = &[
    "depreciationAndAmortization",
    "capitalExpenditure",
    "acquisitionsNet",
    "stockBasedCompensation",
];
const MAX_PRICE_ROWS: usize = 5_000;
const MAX_SPLITS: usize = 1_000;

#[derive(Clone)]
pub(super) struct Member {
    pub ticker: String,
    pub name: String,
    pub cik: Option<String>,
    pub cik_provenance: Option<Provenance>,
    pub cik_conflict: bool,
    pub sector: Option<String>,
}

pub(super) struct Profile {
    pub name: String,
    pub cik: Option<String>,
    pub sector: Option<String>,
    pub industry: Option<String>,
    pub exchange: Option<String>,
    pub currency: Option<String>,
}

pub(super) struct Holdings {
    pub members: Vec<Member>,
    pub effective_date: Option<String>,
}

pub(super) fn constituents(payload: &RawPayload) -> Result<Vec<Member>> {
    let value = parse::json(payload)?;
    let rows = parse::rows(&value, MAX_SECURITIES)?;
    if rows.is_empty() {
        return Err(Error::Source(
            "constituents endpoint returned an empty universe".into(),
        ));
    }
    let mut seen = BTreeSet::new();
    let mut members = Vec::new();
    members
        .try_reserve(rows.len())
        .map_err(|_| Error::Limit("constituent allocation".into()))?;
    for row in rows {
        let ticker = parse::ticker(&parse::required_string(row, "symbol")?)?;
        if !seen.insert(ticker.clone()) {
            return Err(Error::Source("duplicate constituent ticker".into()));
        }
        members.push(Member {
            ticker,
            name: parse::required_string(row, "name")?,
            cik: parse::cik(row.get("cik")),
            cik_provenance: None,
            cik_conflict: false,
            sector: parse::string(row, "sector"),
        });
    }
    members.sort_by(|left, right| left.ticker.cmp(&right.ticker));
    Ok(members)
}

/// Accepts a deliberately narrow holdings interchange CSV: ticker/name and an
/// optional as_of column. Sponsor-specific preambles and cash lines require an
/// explicit conversion; they are never silently skipped.
pub(super) fn holdings(payload: &RawPayload) -> Result<Holdings> {
    let bytes = payload
        .bytes
        .strip_prefix(&[0xEF, 0xBB, 0xBF])
        .unwrap_or(payload.bytes.as_slice());
    let mut reader = csv::ReaderBuilder::new()
        .trim(csv::Trim::All)
        .from_reader(bytes);
    let headers = reader.headers()?.clone();
    if headers.len() > 64 {
        return Err(Error::Limit("holdings column count".into()));
    }
    let ticker_column = headers
        .iter()
        .position(|header| {
            header.eq_ignore_ascii_case("ticker") || header.eq_ignore_ascii_case("symbol")
        })
        .ok_or_else(|| Error::Source("holdings CSV requires ticker or symbol header".into()))?;
    let name_column = headers
        .iter()
        .position(|header| header.eq_ignore_ascii_case("name"));
    let date_column = headers
        .iter()
        .position(|header| header.eq_ignore_ascii_case("as_of"));
    let mut members = Vec::new();
    let mut dates = BTreeSet::new();
    let mut seen = BTreeSet::new();
    let mut missing_row_date = false;
    for (index, row) in reader
        .records()
        .take(MAX_SECURITIES.saturating_add(1))
        .enumerate()
    {
        if index >= MAX_SECURITIES {
            return Err(Error::Limit("holdings row count".into()));
        }
        let row = row?;
        let ticker = parse::ticker(
            row.get(ticker_column)
                .ok_or_else(|| Error::Source("holdings ticker cell absent".into()))?,
        )?;
        if !seen.insert(ticker.clone()) {
            return Err(Error::Source("duplicate holdings ticker".into()));
        }
        let name = name_column
            .and_then(|column| row.get(column))
            .filter(|text| !text.is_empty() && text.len() <= parse::MAX_TEXT)
            .map_or_else(|| ticker.clone(), str::to_owned);
        if let Some(column) = date_column {
            if let Some(date) = row.get(column).filter(|date| !date.is_empty()) {
                validate_date(date)?;
                dates.insert(date.to_owned());
                if dates.len() > 1 {
                    return Err(Error::Source(
                        "holdings contain inconsistent effective dates".into(),
                    ));
                }
            } else {
                missing_row_date = true;
            }
        }
        members
            .try_reserve(1)
            .map_err(|_| Error::Limit("holdings allocation".into()))?;
        members.push(Member {
            ticker,
            name,
            cik: None,
            cik_provenance: None,
            cik_conflict: false,
            sector: None,
        });
    }
    if members.is_empty() || dates.len() > 1 {
        return Err(Error::Source(
            "holdings empty or effective dates conflict".into(),
        ));
    }
    members.sort_by(|left, right| left.ticker.cmp(&right.ticker));
    Ok(Holdings {
        members,
        effective_date: if missing_row_date {
            None
        } else {
            dates.into_iter().next()
        },
    })
}

pub(super) fn profile(payload: &RawPayload, ticker: &str) -> Result<Profile> {
    let value = parse::json(payload)?;
    let rows = parse::rows(&value, 10)?;
    if rows.len() != 1 {
        return Err(Error::Source(
            "profile must contain exactly one security".into(),
        ));
    }
    let row = rows
        .first()
        .ok_or_else(|| Error::Source("profile empty".into()))?;
    ensure_symbol(row, ticker)?;
    let currency = parse::string(row, "currency").filter(|currency| valid_currency(currency));
    Ok(Profile {
        name: parse::required_string(row, "companyName")?,
        cik: parse::cik(row.get("cik")),
        sector: parse::string(row, "sector"),
        industry: parse::string(row, "industry"),
        exchange: parse::string(row, "exchangeShortName")
            .or_else(|| parse::string(row, "exchange")),
        currency,
    })
}

pub(super) fn statement(
    payload: &RawPayload,
    subject: &str,
    ticker: &str,
    as_of: &str,
    gaps: &mut Vec<Gap>,
) -> Result<Vec<AnnualRecord>> {
    let value = parse::json(payload)?;
    let rows = parse::rows(&value, MAX_YEARS)?;
    let keys = keys(&payload.reference.dataset)?;
    let mut annuals = Vec::new();
    let mut years = BTreeSet::new();
    let mut period_ends = BTreeSet::new();
    annuals
        .try_reserve(rows.len())
        .map_err(|_| Error::Limit("annual allocation".into()))?;
    for (index, row) in rows.iter().enumerate() {
        ensure_symbol(row, ticker)?;
        if let Some(expected_cik) = subject.strip_prefix("cik:")
            && parse::cik(row.get("cik")).as_deref() != Some(expected_cik)
        {
            return Err(Error::Source(
                "annual statement CIK missing or conflicting with issuer identity".into(),
            ));
        }
        let period_end = parse::date(row, "date")?;
        if !period_ends.insert(period_end.clone()) {
            return Err(Error::Source("duplicate annual fiscal-period end".into()));
        }
        if period_end.as_str() > as_of {
            add_gap(
                gaps,
                Some(subject),
                payload.reference.dataset.clone(),
                "future_period_excluded",
                format!("annual period {period_end} is after as_of"),
            )?;
            continue;
        }
        let period = parse::required_string(row, "period")?;
        if !matches!(period.as_str(), "FY" | "annual") {
            return Err(Error::Source(
                "annual endpoint returned a nonannual period".into(),
            ));
        }
        let fiscal_year = parse::fiscal_year(row)?;
        if !years.insert(fiscal_year) {
            return Err(Error::Source(
                "duplicate fiscal year in annual endpoint".into(),
            ));
        }
        let currency = parse::required_string(row, "reportedCurrency")?;
        if !valid_currency(&currency) {
            return Err(Error::Source("invalid reportedCurrency".into()));
        }
        let location = format!("/{index}");
        let context = NumericContext {
            reference: &payload.reference,
            subject,
            period: &period_end,
            location: &location,
            unit: &currency,
        };
        let fields = parse::fields(row, keys, &context, gaps)?;
        annuals.push(AnnualRecord {
            fiscal_year,
            period_end,
            currency,
            fields,
        });
    }
    if annuals.is_empty() {
        add_gap(
            gaps,
            Some(subject),
            payload.reference.dataset.clone(),
            "empty_dataset",
            "no usable annual records returned",
        )?;
    }
    annuals.sort_by_key(|annual| annual.fiscal_year);
    for (earlier, later) in annuals.iter().zip(annuals.iter().skip(1)) {
        if earlier.period_end >= later.period_end {
            return Err(Error::Source(
                "annual fiscal years and period-end order conflict".into(),
            ));
        }
    }
    Ok(annuals)
}

pub(super) fn keys(dataset: &Dataset) -> Result<&'static [&'static str]> {
    match dataset {
        Dataset::Income => Ok(INCOME_FIELDS),
        Dataset::Balance => Ok(BALANCE_FIELDS),
        Dataset::CashFlow => Ok(CASH_FLOW_FIELDS),
        _ => Err(Error::Invalid("dataset is not an annual statement".into())),
    }
}

pub(super) fn merge_annuals(
    target: &mut BTreeMap<i32, AnnualRecord>,
    incoming: Vec<AnnualRecord>,
    subject: &str,
    dataset: &Dataset,
    gaps: &mut Vec<Gap>,
) -> Result<()> {
    if incoming.len() > MAX_YEARS {
        return Err(Error::Limit("incoming annual count".into()));
    }
    for annual in incoming {
        if let Some(existing) = target.get_mut(&annual.fiscal_year) {
            if existing.period_end != annual.period_end || existing.currency != annual.currency {
                add_gap(
                    gaps,
                    Some(subject),
                    dataset.clone(),
                    "conflicting_annual_period",
                    format!(
                        "{} dates or currencies differ across statements; conflicting fields withheld",
                        annual.fiscal_year
                    ),
                )?;
                continue;
            }
            for (key, observation) in annual.fields {
                if existing.fields.insert(key, observation).is_some() {
                    return Err(Error::Integrity(
                        "annual mapping overlaps another statement".into(),
                    ));
                }
            }
        } else {
            if target.len() >= MAX_YEARS {
                return Err(Error::Limit("combined annual count".into()));
            }
            if target.insert(annual.fiscal_year, annual).is_some() {
                return Err(Error::Integrity("annual insertion conflict".into()));
            }
        }
    }
    Ok(())
}

pub(super) fn fill_missing_years(
    annuals: &mut BTreeMap<i32, AnnualRecord>,
    subject: &str,
    gaps: &mut Vec<Gap>,
) -> Result<()> {
    for annual in annuals.values_mut() {
        for dataset in [Dataset::Income, Dataset::Balance, Dataset::CashFlow] {
            for key in keys(&dataset)? {
                if !annual.fields.contains_key(*key) {
                    let reason = format!(
                        "{} {key}: annual statement data unavailable",
                        annual.period_end
                    );
                    add_gap(
                        gaps,
                        Some(subject),
                        dataset.clone(),
                        "missing_dataset_year",
                        &reason,
                    )?;
                    if annual
                        .fields
                        .insert((*key).into(), Observation::Missing { reason })
                        .is_some()
                    {
                        return Err(Error::Integrity("missing annual field collision".into()));
                    }
                }
            }
        }
    }
    Ok(())
}

pub(super) fn price(
    payload: &RawPayload,
    ticker: &str,
    currency: Option<&str>,
    as_of: &str,
    gaps: &mut Vec<Gap>,
) -> Result<(Observation, Option<String>)> {
    validate_date(as_of)?;
    let value = parse::json(payload)?;
    let rows = parse::rows(&value, MAX_PRICE_ROWS)?;
    let mut latest: Option<(usize, &Value, String)> = None;
    let mut dates = BTreeSet::new();
    for (index, row) in rows.iter().enumerate() {
        ensure_symbol(row, ticker)?;
        let date = parse::date(row, "date")?;
        if !dates.insert(date.clone()) {
            return Err(Error::Source("duplicate closing-price date".into()));
        }
        if date.as_str() <= as_of
            && latest
                .as_ref()
                .is_none_or(|(_, _, previous)| date > *previous)
        {
            latest = Some((index, row, date));
        }
    }
    let Some((index, row, date)) = latest else {
        add_gap(
            gaps,
            Some(ticker),
            Dataset::Prices,
            "missing_price",
            "no closing price on or before as_of",
        )?;
        return Ok((
            Observation::Missing {
                reason: "closing price unavailable".into(),
            },
            None,
        ));
    };
    let unit = currency.map_or_else(
        || "currency_unknown_per_share".into(),
        |code| format!("{code}_per_share"),
    );
    let location = format!("/{index}");
    let context = NumericContext {
        reference: &payload.reference,
        subject: ticker,
        period: &date,
        location: &location,
        unit: &unit,
    };
    // Despite the field name, FMP's non-split-adjusted endpoint specifies
    // adjClose. The /full endpoint uses close and has a different split basis.
    let mut price = parse::number(row.get("adjClose"), "adjClose", &context, gaps)?;
    if price.amount().is_some_and(|amount| amount <= Decimal::ZERO) {
        add_gap(
            gaps,
            Some(ticker),
            Dataset::Prices,
            "invalid_field",
            "non-positive closing price withheld",
        )?;
        price = Observation::Missing {
            reason: "non-positive closing price".into(),
        };
    }
    let price_date = price.amount().map(|_| date);
    Ok((price, price_date))
}

pub(super) fn splits(
    payload: &RawPayload,
    ticker: &str,
    as_of: &str,
    gaps: &mut Vec<Gap>,
) -> Result<Vec<Split>> {
    validate_date(as_of)?;
    let value = parse::json(payload)?;
    let rows = parse::rows(&value, MAX_SPLITS)?;
    let mut by_date: BTreeMap<String, Split> = BTreeMap::new();
    for (index, row) in rows.iter().enumerate() {
        ensure_symbol(row, ticker)?;
        let date = parse::date(row, "date")?;
        if date.as_str() > as_of {
            continue;
        }
        let location = format!("/{index}");
        let context = NumericContext {
            reference: &payload.reference,
            subject: ticker,
            period: &date,
            location: &location,
            unit: "ratio",
        };
        let numerator = positive_split(row.get("numerator"), "numerator", &context, gaps)?;
        let denominator = positive_split(row.get("denominator"), "denominator", &context, gaps)?;
        if let Some(existing) = by_date.get(&date) {
            if existing.numerator.amount().is_some()
                && existing.numerator.amount() == numerator.amount()
                && existing.denominator.amount().is_some()
                && existing.denominator.amount() == denominator.amount()
            {
                continue;
            }
            return Err(Error::Source("duplicate split date".into()));
        }
        by_date.insert(
            date.clone(),
            Split {
                date,
                numerator,
                denominator,
            },
        );
    }
    Ok(by_date.into_values().collect())
}

fn positive_split(
    value: Option<&Value>,
    key: &str,
    context: &NumericContext<'_>,
    gaps: &mut Vec<Gap>,
) -> Result<Observation> {
    let observation = parse::number(value, key, context, gaps)?;
    if observation
        .amount()
        .is_some_and(|amount| amount <= Decimal::ZERO)
    {
        add_gap(
            gaps,
            Some(context.subject),
            Dataset::Splits,
            "invalid_field",
            format!("{} split {key} must be positive", context.period),
        )?;
        Ok(Observation::Missing {
            reason: format!("split {key} is not positive"),
        })
    } else {
        Ok(observation)
    }
}

fn ensure_symbol(value: &Value, ticker: &str) -> Result<()> {
    let returned = parse::required_string(value, "symbol")?;
    if !super::market_evidence::matching_symbol(ticker, &returned) {
        return Err(Error::Source(
            "provider symbol does not match requested security".into(),
        ));
    }
    Ok(())
}

fn valid_currency(value: &str) -> bool {
    value.len() == 3 && value.bytes().all(|byte| byte.is_ascii_uppercase())
}
