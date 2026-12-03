use std::collections::BTreeMap;

use crate::error::{Error, Result};
use crate::model::{Dataset, Issuer, MacroSeries};
use crate::policy::Policy;

use super::collect::Collector;
use super::entities::{Entities, SecurityWork};
use super::parse::add_gap;
use super::transport::{Provider, Request, Service};
use super::{RefreshOptions, SecTextMode, fmp, fmp_request, fred, sec};

pub(super) fn entities(
    options: &RefreshOptions,
    policy: &Policy,
    provider: &mut Provider,
    collector: &mut Collector,
    entities: &mut Entities,
) -> Result<()> {
    for work in entities.issuers.values_mut() {
        annuals(
            &mut work.issuer,
            &work.representative,
            &options.as_of,
            policy,
            provider,
            collector,
        )?;
        sec_sources(&work.issuer, options, provider, collector)?;
    }
    for work in &mut entities.securities {
        security(work, options, provider, collector)?;
    }
    Ok(())
}

fn annuals(
    issuer: &mut Issuer,
    ticker: &str,
    as_of: &str,
    policy: &Policy,
    provider: &mut Provider,
    collector: &mut Collector,
) -> Result<()> {
    let mut merged = BTreeMap::new();
    let endpoints = [
        (Dataset::Income, "income-statement"),
        (Dataset::Balance, "balance-sheet-statement"),
        (Dataset::CashFlow, "cash-flow-statement"),
    ];
    for (dataset, endpoint) in endpoints {
        let mut request = fmp_request(dataset.clone(), ticker, endpoint);
        request.query.push(("period", "annual".into()));
        request.query.push((
            "limit",
            policy.data.requested_annual_years.max(11).to_string(),
        ));
        if let Some(index) = collector.fetch(provider, &request)? {
            let payload = collector
                .payloads
                .get(index)
                .ok_or_else(|| Error::Integrity("statement payload index absent".into()))?;
            match fmp::statement(payload, &issuer.id, ticker, as_of, &mut collector.gaps) {
                Ok(records) => fmp::merge_annuals(
                    &mut merged,
                    records,
                    &issuer.id,
                    &dataset,
                    &mut collector.gaps,
                )?,
                Err(error) => collector.parse_gap(&request, &error)?,
            }
        }
    }
    fmp::fill_missing_years(&mut merged, &issuer.id, &mut collector.gaps)?;
    issuer.annuals = merged.into_values().collect();
    history(issuer, policy, collector)?;
    for (dataset, code, detail) in [
        (
            Dataset::Balance,
            "finance_lease_scope_unverified",
            "capitalLeaseObligations is retained when supplied; finance-only lease scope and overlap with totalDebt require filing reconciliation",
        ),
        (
            Dataset::Balance,
            "preferred_equity_scope_unverified",
            "preferredStock is retained when supplied; redemption/liquidation preferences are not extracted",
        ),
        (
            Dataset::Income,
            "goodwill_impairment_not_implemented",
            "separate goodwill impairment amounts are not mapped from source filings",
        ),
        (
            Dataset::CashFlow,
            "funds_from_operations_not_implemented",
            "REIT funds from operations and maintenance allowance inputs are not collected by a dedicated adapter",
        ),
        (
            Dataset::Income,
            "share_basis_unverified",
            "diluted shares are as reported by the provider; split basis and economic share-class allocation are not reconciled",
        ),
    ] {
        add_gap(&mut collector.gaps, Some(&issuer.id), dataset, code, detail)?;
    }
    Ok(())
}

fn history(issuer: &Issuer, policy: &Policy, collector: &mut Collector) -> Result<()> {
    let reported_count = issuer
        .annuals
        .iter()
        .filter(|annual| {
            ["revenue", "operatingIncome", "netIncome"]
                .iter()
                .all(|key| {
                    annual
                        .fields
                        .get(*key)
                        .and_then(crate::model::Observation::amount)
                        .is_some()
                })
        })
        .count();
    let count = if comparable_dates(issuer, collector)? {
        reported_count
    } else {
        0
    };
    if count < policy.data.minimum_annual_years {
        add_gap(
            &mut collector.gaps,
            Some(&issuer.id),
            Dataset::Income,
            "insufficient_history",
            format!(
                "{count} years with revenue, operating income and net income; minimum {} required",
                policy.data.minimum_annual_years
            ),
        )?;
    } else if count < policy.data.target_annual_years {
        add_gap(
            &mut collector.gaps,
            Some(&issuer.id),
            Dataset::Income,
            "partial_normalization_history",
            format!(
                "{count} usable annual records; target {} not met",
                policy.data.target_annual_years
            ),
        )?;
    }
    if count <= 10 {
        add_gap(
            &mut collector.gaps,
            Some(&issuer.id),
            Dataset::Income,
            "missing_ten_year_growth_endpoint",
            "true ten-year growth requires eleven comparable annual endpoints; none is synthesized",
        )?;
    }
    Ok(())
}

fn comparable_dates(issuer: &Issuer, collector: &mut Collector) -> Result<bool> {
    let mut comparable = true;
    for (earlier, later) in issuer.annuals.iter().zip(issuer.annuals.iter().skip(1)) {
        if earlier.fiscal_year.checked_add(1) != Some(later.fiscal_year) {
            add_gap(
                &mut collector.gaps,
                Some(&issuer.id),
                Dataset::Income,
                "nonconsecutive_annual_history",
                "fiscal-year gaps prevent assuming a contiguous normalization or growth window",
            )?;
            comparable = false;
        }
        let format = time::format_description::parse_borrowed::<2>("[year]-[month]-[day]")
            .map_err(|_| Error::Invalid("history date format".into()))?;
        let start = time::Date::parse(&earlier.period_end, &format)
            .map_err(|_| Error::Invalid("annual period date".into()))?;
        let end = time::Date::parse(&later.period_end, &format)
            .map_err(|_| Error::Invalid("annual period date".into()))?;
        let elapsed = end
            .to_julian_day()
            .checked_sub(start.to_julian_day())
            .ok_or_else(|| Error::Invalid("annual period difference".into()))?;
        // A broad plausibility check, not fiscal normalization: 52/53-week and
        // calendar years fit. Stub years and unexplained long/short intervals do
        // not establish a comparable annual history merely from fiscalYear labels.
        if !(350..=380).contains(&elapsed) {
            add_gap(
                &mut collector.gaps,
                Some(&issuer.id),
                Dataset::Income,
                "annual_duration_unverified",
                "annual endpoint spacing is outside 350–380 days; stub/irregular periods require later comparability analysis",
            )?;
            comparable = false;
        }
    }
    if let Some(first) = issuer.annuals.first()
        && issuer
            .annuals
            .iter()
            .any(|annual| annual.currency != first.currency)
    {
        add_gap(
            &mut collector.gaps,
            Some(&issuer.id),
            Dataset::Income,
            "reporting_currency_changed",
            "reporting currencies differ across fiscal years; no comparability or conversion assumed",
        )?;
        comparable = false;
    }
    Ok(comparable)
}

fn security(
    work: &mut SecurityWork,
    options: &RefreshOptions,
    provider: &mut Provider,
    collector: &mut Collector,
) -> Result<()> {
    let ticker = &work.security.ticker;
    let mut request = fmp_request(
        Dataset::Prices,
        ticker,
        "historical-price-eod/non-split-adjusted",
    );
    request
        .query
        .push(("from", offset_date(&options.as_of, 30)?));
    request.query.push(("to", options.as_of.clone()));
    if let Some(index) = collector.fetch(provider, &request)? {
        let payload = collector
            .payloads
            .get(index)
            .ok_or_else(|| Error::Integrity("price payload index absent".into()))?;
        match fmp::price(
            payload,
            ticker,
            work.currency.as_deref(),
            &options.as_of,
            &mut collector.gaps,
        ) {
            Ok((price, date)) => {
                work.security.price = price;
                work.security.price_date = date;
            }
            Err(error) => collector.parse_gap(&request, &error)?,
        }
    }
    let request = fmp_request(Dataset::Splits, ticker, "splits");
    if let Some(index) = collector.fetch(provider, &request)? {
        let payload = collector
            .payloads
            .get(index)
            .ok_or_else(|| Error::Integrity("split payload index absent".into()))?;
        match fmp::splits(payload, ticker, &options.as_of, &mut collector.gaps) {
            Ok(splits) => work.security.splits = splits,
            Err(error) => collector.parse_gap(&request, &error)?,
        }
    }
    add_gap(
        &mut collector.gaps,
        Some(ticker),
        Dataset::Prices,
        "trading_day_freshness_not_implemented",
        "closing date retained; exchange holiday calendar and five-trading-day freshness check belong to the deterministic screen",
    )?;
    Ok(())
}

fn sec_sources(
    issuer: &Issuer,
    options: &RefreshOptions,
    provider: &mut Provider,
    collector: &mut Collector,
) -> Result<()> {
    let Some(cik) = &issuer.cik else {
        for dataset in [
            Dataset::SecSubmissions,
            Dataset::AnnualReport,
            Dataset::Proxy,
        ] {
            let request = Request {
                dataset,
                subject: Some(issuer.id.clone()),
                service: Service::Sec,
                endpoint: "unresolved-issuer".into(),
                query: Vec::new(),
            };
            collector.not_requested(
                &request,
                provider.synthetic(),
                "sec_identity_unavailable",
                "SEC acquisition requires a verified CIK",
            )?;
        }
        return Ok(());
    };
    let request = Request {
        dataset: Dataset::SecSubmissions,
        subject: Some(issuer.id.clone()),
        service: Service::Sec,
        endpoint: format!("submissions/CIK{cik}.json"),
        query: Vec::new(),
    };
    let documents = match collector.fetch(provider, &request)? {
        Some(index) => {
            let payload = collector
                .payloads
                .get(index)
                .ok_or_else(|| Error::Integrity("SEC payload index absent".into()))?;
            match sec::index(
                payload,
                &issuer.id,
                cik,
                &options.as_of,
                &mut collector.gaps,
            ) {
                Ok(documents) => Some(documents),
                Err(error) => {
                    collector.parse_gap(&request, &error)?;
                    None
                }
            }
        }
        None => None,
    };
    for dataset in [Dataset::AnnualReport, Dataset::Proxy] {
        let document = documents.as_ref().and_then(|documents| {
            if dataset == Dataset::AnnualReport {
                documents.annual.as_ref()
            } else {
                documents.proxy.as_ref()
            }
        });
        sec_document(
            issuer,
            cik,
            dataset,
            document,
            options.sec_text,
            provider,
            collector,
        )?;
    }
    Ok(())
}

fn sec_document(
    issuer: &Issuer,
    cik: &str,
    dataset: Dataset,
    document: Option<&sec::Document>,
    mode: SecTextMode,
    provider: &mut Provider,
    collector: &mut Collector,
) -> Result<()> {
    let placeholder = Request {
        dataset: dataset.clone(),
        subject: Some(issuer.id.clone()),
        service: Service::Sec,
        endpoint: "primary-document".into(),
        query: Vec::new(),
    };
    if mode == SecTextMode::IndexOnly {
        return collector.not_requested(
            &placeholder,
            provider.synthetic(),
            "sec_text_not_requested",
            "annual/proxy raw document collection disabled; index-only mode",
        );
    }
    let Some(document) = document else {
        return collector.not_requested(&placeholder, provider.synthetic(), "sec_document_unavailable", "no matching annual/proxy document located in usable recent submissions; historical search not implemented");
    };
    let request = sec::request(document, dataset.clone(), &issuer.id, cik)?;
    if let Some(index) = collector.fetch(provider, &request)? {
        if collector.payload(index)?.bytes.is_empty() {
            add_gap(
                &mut collector.gaps,
                Some(&issuer.id),
                dataset.clone(),
                "empty_source_document",
                "SEC primary-document response is empty",
            )?;
        }
        add_gap(
            &mut collector.gaps,
            Some(&issuer.id),
            dataset,
            "section_extraction_not_implemented",
            "raw annual/proxy document bytes retained; no section extraction, quote verification, or AI pack is claimed",
        )?;
    }
    Ok(())
}

pub(super) fn macro_series(
    options: &RefreshOptions,
    policy: &Policy,
    provider: &mut Provider,
    collector: &mut Collector,
) -> Result<Vec<MacroSeries>> {
    let mut series = Vec::new();
    for (dataset, id, days) in [
        (Dataset::IgYield, "BAMLC0A0CMEY", 1_100_i64),
        (Dataset::Cpi, policy.data.cpi_series.as_str(), 5_200_i64),
    ] {
        let request = Request {
            dataset: dataset.clone(),
            subject: Some(id.into()),
            service: Service::Fred,
            endpoint: "fred/series/observations".into(),
            query: vec![
                ("series_id", id.into()),
                ("file_type", "json".into()),
                ("observation_start", offset_date(&options.as_of, days)?),
                ("observation_end", options.as_of.clone()),
                ("limit", fred::MAX_OBSERVATIONS.to_string()),
                ("sort_order", "asc".into()),
                ("units", "lin".into()),
            ],
        };
        let mut parsed = MacroSeries {
            series_id: id.into(),
            observations: Vec::new(),
        };
        if let Some(index) = collector.fetch(provider, &request)? {
            let payload = collector
                .payloads
                .get(index)
                .ok_or_else(|| Error::Integrity("FRED payload index absent".into()))?;
            match fred::series(payload, id, &options.as_of, &mut collector.gaps) {
                Ok(observations) => parsed = observations,
                Err(error) => collector.parse_gap(&request, &error)?,
            }
        }
        series.push(parsed);
    }
    add_gap(
        &mut collector.gaps,
        Some("CPIAUCSL"),
        Dataset::Cpi,
        "cpi_annualization_not_implemented",
        "monthly seasonally adjusted CPI index stored as reported; annualization and reference-period mapping are not implemented",
    )?;
    add_gap(
        &mut collector.gaps,
        Some("BAMLC0A0CMEY"),
        Dataset::IgYield,
        "yield_history_limited",
        "provider series documents a three-year history limit from April 2026; no backtest coverage is claimed",
    )?;
    Ok(series)
}

fn offset_date(as_of: &str, days: i64) -> Result<String> {
    let format = time::format_description::parse_borrowed::<2>("[year]-[month]-[day]")
        .map_err(|_| Error::Invalid("date format".into()))?;
    let date =
        time::Date::parse(as_of, &format).map_err(|_| Error::Invalid("as_of date".into()))?;
    let start = date
        .checked_sub(time::Duration::days(days))
        .ok_or_else(|| Error::Invalid("source date range underflow".into()))?;
    start
        .format(&format)
        .map_err(|_| Error::Invalid("source date formatting".into()))
}
