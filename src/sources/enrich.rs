use std::collections::BTreeMap;

use rust_decimal::Decimal;

use crate::error::{Error, Result};
use crate::model::{Dataset, Issuer, MacroSeries};
use crate::policy::Policy;

use super::collect::Collector;
use super::companyfacts;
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
        let _ = sec_sources(
            &mut work.issuer,
            options,
            policy.quality.restatement_years,
            provider,
            collector,
        )?;
    }
    for work in &mut entities.securities {
        security(work, options, provider, collector)?;
    }
    Ok(())
}

/// Free route: capture SEC filing indexes first, then map the exact Company
/// Facts response against indexed annual accessions. SEC-derived values stay in
/// their own model field and are never used as an independent reconciliation.
pub(super) fn free_entities(
    options: &RefreshOptions,
    policy: &Policy,
    provider: &mut Provider,
    collector: &mut Collector,
    entities: &mut Entities,
) -> Result<()> {
    let annual_filing_years = u32::try_from(policy.data.target_annual_years)
        .map_err(|_| Error::Limit("annual filing history range".into()))?
        .saturating_add(2)
        .max(policy.quality.restatement_years);
    for work in entities.issuers.values_mut() {
        let facts_index = sec_sources(
            &mut work.issuer,
            options,
            annual_filing_years,
            provider,
            collector,
        )?;
        if let Some(index) = facts_index {
            let cik = work
                .issuer
                .cik
                .as_deref()
                .ok_or_else(|| Error::Integrity("facts payload without issuer CIK".into()))?;
            let result = companyfacts::map_companyfacts_annual(
                collector.payload(index)?,
                cik,
                &work.issuer.filings,
                &options.as_of,
            );
            match result {
                Ok(mapped) => {
                    work.issuer.sec_annuals = mapped.sec_annuals;
                    for mapping_gap in mapped.gaps {
                        let detail = format!(
                            "{} field {}: {}",
                            mapping_gap.period_end, mapping_gap.field, mapping_gap.reason,
                        );
                        add_gap(
                            &mut collector.gaps,
                            Some(&work.issuer.id),
                            Dataset::SecCompanyFacts,
                            &mapping_gap.code,
                            detail,
                        )?;
                    }
                    add_gap(
                        &mut collector.gaps,
                        Some(&work.issuer.id),
                        Dataset::SecCompanyFacts,
                        "sec_financials_not_independently_reconciled",
                        "SEC-derived annual facts are the sole financial source in free mode; comparison against the same SEC payload is not an independent check",
                    )?;
                    let usable_years = work
                        .issuer
                        .sec_annuals
                        .iter()
                        .filter(|record| {
                            record.as_annual_record().is_some_and(|annual| {
                                ["revenue", "operatingIncome", "netIncome"]
                                    .iter()
                                    .all(|field| {
                                        annual
                                            .fields
                                            .get(*field)
                                            .and_then(crate::model::Observation::amount)
                                            .is_some()
                                    })
                            })
                        })
                        .count();
                    if usable_years < policy.data.minimum_annual_years {
                        add_gap(
                            &mut collector.gaps,
                            Some(&work.issuer.id),
                            Dataset::SecCompanyFacts,
                            "sec_insufficient_annual_history",
                            format!(
                                "{usable_years} SEC annual periods have revenue, operating income and net income; minimum {} required",
                                policy.data.minimum_annual_years
                            ),
                        )?;
                    } else if usable_years < policy.data.target_annual_years {
                        add_gap(
                            &mut collector.gaps,
                            Some(&work.issuer.id),
                            Dataset::SecCompanyFacts,
                            "sec_partial_annual_history",
                            format!(
                                "{usable_years} SEC annual periods have the required income fields; target {} not met",
                                policy.data.target_annual_years
                            ),
                        )?;
                    }
                }
                Err(error) => {
                    let request = Request {
                        dataset: Dataset::SecCompanyFacts,
                        subject: Some(work.issuer.id.clone()),
                        service: Service::Sec,
                        endpoint: format!("api/xbrl/companyfacts/CIK{cik}.json"),
                        query: Vec::new(),
                    };
                    collector.parse_gap(&request, &error)?;
                }
            }
        }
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
            let parsed = {
                let (payload, gaps) = collector.payload_and_gaps(index)?;
                fmp::statement(payload, &issuer.id, ticker, as_of, gaps)
            };
            match parsed {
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
    if has_positive_field(issuer, "capitalLeaseObligations")
        && has_positive_field(issuer, "totalDebt")
    {
        add_gap(
            &mut collector.gaps,
            Some(&issuer.id),
            Dataset::Balance,
            "finance_lease_scope_unverified",
            "reported capitalLeaseObligations is available, but its overlap with totalDebt is not stated by the feed",
        )?;
    }
    if has_positive_field(issuer, "preferredStock") {
        add_gap(
            &mut collector.gaps,
            Some(&issuer.id),
            Dataset::Balance,
            "preferred_equity_scope_unverified",
            "reported preferredStock is available; redemption/liquidation preferences are not extracted",
        )?;
    }
    if has_positive_field(issuer, "goodwill") {
        add_gap(
            &mut collector.gaps,
            Some(&issuer.id),
            Dataset::Income,
            "goodwill_impairment_data_unavailable",
            "separate goodwill impairment amount is absent from the mapped feed fields",
        )?;
    }
    let sector_group = issuer
        .industry
        .as_ref()
        .and_then(|industry| policy.sector_groups.get(industry));
    if sector_group.is_some_and(|group| group == "equity_reit") {
        add_gap(
            &mut collector.gaps,
            Some(&issuer.id),
            Dataset::CashFlow,
            "reit_ffo_inputs_unavailable",
            "dedicated FFO and property-sale gain inputs are absent; REIT value remains unavailable rather than inferred from net income",
        )?;
    }
    Ok(())
}

fn has_positive_field(issuer: &Issuer, key: &str) -> bool {
    issuer.annuals.iter().any(|annual| {
        annual
            .fields
            .get(key)
            .and_then(crate::model::Observation::amount)
            .is_some_and(|amount| amount > Decimal::ZERO)
    })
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
        let parsed = {
            let (payload, gaps) = collector.payload_and_gaps(index)?;
            fmp::price(
                payload,
                ticker,
                work.currency.as_deref(),
                &options.as_of,
                gaps,
            )
        };
        match parsed {
            Ok((price, date)) => {
                work.security.price = price;
                work.security.price_date = date;
            }
            Err(error) => collector.parse_gap(&request, &error)?,
        }
    }
    let request = fmp_request(Dataset::Splits, ticker, "splits");
    if let Some(index) = collector.fetch(provider, &request)? {
        let parsed = {
            let (payload, gaps) = collector.payload_and_gaps(index)?;
            fmp::splits(payload, ticker, &options.as_of, gaps)
        };
        match parsed {
            Ok(splits) => work.security.splits = splits,
            Err(error) => collector.parse_gap(&request, &error)?,
        }
    }
    Ok(())
}

fn sec_sources(
    issuer: &mut Issuer,
    options: &RefreshOptions,
    history_years: u32,
    provider: &mut Provider,
    collector: &mut Collector,
) -> Result<Option<usize>> {
    let Some(cik) = &issuer.cik else {
        for dataset in [
            Dataset::SecSubmissions,
            Dataset::SecSubmissionHistory,
            Dataset::SecCompanyFacts,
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
        issuer.filing_history_complete = Some(false);
        add_gap(
            &mut collector.gaps,
            Some(&issuer.id),
            Dataset::SecSubmissions,
            "sec_filing_history_incomplete",
            "verified CIK is required to establish the five-year filing history; stored answers cannot be assumed current",
        )?;
        return Ok(None);
    };
    let history_days = i64::from(history_years)
        .checked_mul(366)
        .ok_or_else(|| Error::Limit("SEC filing-history range".into()))?;
    let history_start = offset_date(&options.as_of, history_days)?;
    let request = Request {
        dataset: Dataset::SecSubmissions,
        subject: Some(issuer.id.clone()),
        service: Service::Sec,
        endpoint: format!("submissions/CIK{cik}.json"),
        query: Vec::new(),
    };
    let facts_request = Request {
        dataset: Dataset::SecCompanyFacts,
        subject: Some(issuer.id.clone()),
        service: Service::Sec,
        endpoint: format!("api/xbrl/companyfacts/CIK{cik}.json"),
        query: Vec::new(),
    };
    let facts_index = collector.fetch(provider, &facts_request)?;
    if let Some(index) = facts_index {
        let parsed = sec::validate_companyfacts(collector.payload(index)?, cik);
        if let Err(error) = parsed {
            collector.parse_gap(&facts_request, &error)?;
        }
    }
    let mut documents = match collector.fetch(provider, &request)? {
        Some(index) => {
            let parsed = sec::index(
                collector.payload(index)?,
                cik,
                &options.as_of,
                &history_start,
            );
            match parsed {
                Ok(documents) => Some(documents),
                Err(error) => {
                    collector.parse_gap(&request, &error)?;
                    None
                }
            }
        }
        None => None,
    };
    let mut filing_history_complete = documents
        .as_ref()
        .is_some_and(|documents| documents.history_complete);
    if let Some(documents) = &mut documents {
        for file in documents.history_files.clone() {
            let history_request = sec::history_request(&file, &issuer.id);
            match collector.fetch(provider, &history_request)? {
                Some(index) => {
                    let parsed = sec::history(
                        collector.payload(index)?,
                        cik,
                        &options.as_of,
                        &history_start,
                    );
                    match parsed {
                        Ok(history) => sec::merge(documents, history),
                        Err(error) => {
                            filing_history_complete = false;
                            collector.parse_gap(&history_request, &error)?;
                        }
                    }
                }
                None => filing_history_complete = false,
            }
        }
        filing_history_complete &= documents.history_complete;
        if let Some(detail) = &documents.annual_selection_issue {
            add_gap(
                &mut collector.gaps,
                Some(&issuer.id),
                Dataset::SecSubmissions,
                "annual_filing_period_unresolved",
                detail,
            )?;
        }
    }
    issuer.filing_history_complete = Some(filing_history_complete);
    if !filing_history_complete {
        add_gap(
            &mut collector.gaps,
            Some(&issuer.id),
            Dataset::SecSubmissions,
            "sec_filing_history_incomplete",
            format!(
                "SEC submissions do not establish continuous coverage from {history_start} through as_of; stale stored answers cannot be reused"
            ),
        )?;
    }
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
    if let Some(documents) = &documents {
        for amendment in &documents.annual_amendments {
            sec_document(
                issuer,
                cik,
                Dataset::AnnualReportAmendment,
                Some(amendment),
                options.sec_text,
                provider,
                collector,
            )?;
        }
        if documents.annual_selection_issue.is_some()
            && documents.filings.iter().any(|filing| filing.amended_annual)
        {
            let request = Request {
                dataset: Dataset::AnnualReportAmendment,
                subject: Some(issuer.id.clone()),
                service: Service::Sec,
                endpoint: "unresolved-annual-amendment-context".into(),
                query: Vec::new(),
            };
            collector.not_requested(
                &request,
                provider.synthetic(),
                "annual_amendment_context_unresolved",
                "annual amendment bodies were not assigned to a unique latest-period original",
            )?;
        }
    }
    if let Some(documents) = documents {
        issuer.filings = documents.filings;
    }
    Ok(facts_index)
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
        return collector.not_requested(&placeholder, provider.synthetic(), "sec_document_unavailable", "no matching annual/proxy document located in the captured recent and historical submissions");
    };
    let request = sec::request(document, dataset.clone(), &issuer.id, cik)?;
    if let Some(index) = collector.fetch(provider, &request)?
        && collector.payload(index)?.bytes.is_empty()
    {
        add_gap(
            &mut collector.gaps,
            Some(&issuer.id),
            dataset.clone(),
            "empty_source_document",
            "SEC primary-document response is empty",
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
            let result = {
                let (payload, gaps) = collector.payload_and_gaps(index)?;
                fred::series(payload, id, &options.as_of, gaps)
            };
            match result {
                Ok(observations) => parsed = observations,
                Err(error) => collector.parse_gap(&request, &error)?,
            }
        }
        series.push(parsed);
    }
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
