use std::collections::BTreeMap;

use rust_decimal::Decimal;

use crate::error::{Error, Result};
use crate::model::{Dataset, Issuer, MacroSeries, RawPayload};
use crate::policy::Policy;

use super::collect::Collector;
use super::companyfacts;
use super::entities::{Entities, IssuerWork, SecurityWork};
use super::parallel;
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
    const WORKERS: usize = 8;
    parallel::collect(
        provider,
        collector,
        WORKERS,
        policy.data.max_attempts,
        entities.issuers.values_mut(),
        |work, provider, collector| {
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
            Ok(())
        },
    )
    .map(|_| ())?;
    parallel::collect(
        provider,
        collector,
        WORKERS,
        policy.data.max_attempts,
        entities.securities.iter_mut(),
        |work, provider, collector| security(work, options, provider, collector),
    )
    .map(|_| ())
}

/// Free route: capture SEC filing indexes first, then map the exact Company
/// Facts response against indexed annual accessions. SEC-derived values stay in
/// their own model field and are never used as an independent reconciliation.
pub(super) fn free_entities(
    options: &RefreshOptions,
    policy: &Policy,
    provider: &mut Provider,
    collector: &mut Collector,
    issuers: &mut BTreeMap<String, IssuerWork>,
) -> Result<()> {
    const WORKERS: usize = 8;
    let history_years = u32::try_from(policy.data.target_annual_years)
        .map_err(|_| Error::Limit("annual filing history range".into()))?
        .saturating_add(2)
        .max(policy.quality.restatement_years);
    parallel::collect(
        provider,
        collector,
        WORKERS,
        policy.data.max_attempts,
        issuers.values_mut().map(|work| &mut work.issuer),
        |issuer, provider, collector| {
            free_issuer(issuer, options, policy, history_years, provider, collector)
        },
    )
    .map(|_| ())
}

fn free_issuer(
    issuer: &mut Issuer,
    options: &RefreshOptions,
    policy: &Policy,
    annual_filing_years: u32,
    provider: &mut Provider,
    collector: &mut Collector,
) -> Result<()> {
    let (facts_payload, mut documents) =
        sec_sources(issuer, options, annual_filing_years, provider, collector)?;
    if options.sec_text == SecTextMode::Fetch
        && let Some(quarter) = fetch_current_quarter(issuer, &options.as_of, provider, collector)?
    {
        documents.push(quarter);
    }
    if let Some(payload) = facts_payload {
        let cik = issuer
            .cik
            .as_deref()
            .ok_or_else(|| Error::Integrity("facts payload without issuer CIK".into()))?;
        let result = companyfacts::map_companyfacts_annual_with_documents(
            &payload,
            cik,
            &issuer.filings,
            &documents,
            &options.as_of,
        );
        match result {
            Ok(mapped) => {
                issuer.sec_annuals = mapped.sec_annuals;
                let mut critical_gaps: BTreeMap<String, (usize, String)> = BTreeMap::new();
                for mapping_gap in mapped.gaps {
                    if !is_critical_mapping_gap(&mapping_gap.code) {
                        continue;
                    }
                    let entry = critical_gaps.entry(mapping_gap.code).or_insert_with(|| {
                        (
                            0_usize,
                            format!(
                                "{} field {}: {}",
                                mapping_gap.period_end, mapping_gap.field, mapping_gap.reason,
                            ),
                        )
                    });
                    entry.0 = entry.0.saturating_add(1);
                }
                for (code, (count, first_detail)) in critical_gaps {
                    let detail = if count > 1 {
                        format!(
                            "{first_detail} (+{} additional occurrences)",
                            count.saturating_sub(1)
                        )
                    } else {
                        first_detail
                    };
                    add_gap(
                        &mut collector.gaps,
                        Some(&issuer.id),
                        Dataset::SecCompanyFacts,
                        &code,
                        detail,
                    )?;
                }
                add_gap(
                    &mut collector.gaps,
                    Some(&issuer.id),
                    Dataset::SecCompanyFacts,
                    "sec_financials_not_independently_reconciled",
                    "SEC-derived annual facts are the sole financial source in free mode; comparison against the same SEC payload is not an independent check",
                )?;
                let usable_years = issuer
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
                        Some(&issuer.id),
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
                        Some(&issuer.id),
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
                    subject: Some(issuer.id.clone()),
                    service: Service::Sec,
                    endpoint: format!("api/xbrl/companyfacts/CIK{cik}.json"),
                    query: Vec::new(),
                };
                collector.parse_gap(&request, &error)?;
            }
        }
    }
    Ok(())
}

fn is_critical_mapping_gap(code: &str) -> bool {
    matches!(
        code,
        "sec_companyfacts_annual_filing_ambiguous"
            | "sec_companyfacts_non_reliance_scope_unresolved"
            | "sec_companyfacts_fiscal_year_ambiguous"
            | "sec_companyfacts_fiscal_year_missing"
            | "sec_companyfacts_amendment_scope_unavailable"
            | "sec_companyfacts_fact_ambiguous"
            | "sec_companyfacts_fact_invalid"
    )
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
) -> Result<(Option<RawPayload>, Vec<RawPayload>)> {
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
        return Ok((None, Vec::new()));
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
    let facts_payload = if let Some(index) = facts_index {
        let payload = collector.payload(index)?.clone();
        let parsed = sec::validate_companyfacts(&payload, cik);
        if let Err(error) = parsed {
            collector.parse_gap(&facts_request, &error)?;
        }
        Some(payload)
    } else {
        None
    };
    let mut documents = match collector.fetch(provider, &request)? {
        Some(index) => {
            let parsed = sec::index(
                collector.payload(index)?,
                cik,
                &options.as_of,
                &history_start,
            );
            match parsed {
                Ok(documents) => {
                    if issuer.industry.is_none() {
                        issuer.industry = sec::sic_industry(collector.payload(index)?);
                    }
                    Some(documents)
                }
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
    let mut filing_payloads = Vec::new();
    for dataset in [Dataset::AnnualReport, Dataset::Proxy] {
        let document = documents.as_ref().and_then(|documents| {
            if dataset == Dataset::AnnualReport {
                documents.annual.as_ref()
            } else {
                documents.proxy.as_ref()
            }
        });
        let captured = sec_document(
            issuer,
            cik,
            dataset.clone(),
            document,
            options.sec_text,
            provider,
            collector,
        )?;
        if dataset == Dataset::AnnualReport
            && let Some(payload) = captured
        {
            filing_payloads.push(payload);
        }
    }
    if let Some(documents) = &documents {
        for amendment in &documents.annual_amendments {
            if let Some(payload) = sec_document(
                issuer,
                cik,
                Dataset::AnnualReportAmendment,
                Some(amendment),
                options.sec_text,
                provider,
                collector,
            )? {
                filing_payloads.push(payload);
            }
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
    Ok((facts_payload, filing_payloads))
}

pub(super) fn fetch_current_quarter(
    issuer: &Issuer,
    as_of: &str,
    provider: &mut Provider,
    collector: &mut Collector,
) -> Result<Option<RawPayload>> {
    let Some(cik) = issuer.cik.as_deref() else {
        return Ok(None);
    };
    let Some(quarter) = current_quarter(issuer, as_of) else {
        return Ok(None);
    };
    sec_document(
        issuer,
        cik,
        Dataset::QuarterlyReport,
        Some(&sec::Document::from(quarter)),
        SecTextMode::Fetch,
        provider,
        collector,
    )
}

fn current_quarter<'a>(
    issuer: &'a Issuer,
    as_of: &str,
) -> Option<&'a crate::model::FilingEvidence> {
    let mut eligible = issuer.filings.iter().filter_map(|filing| {
        let end = filing.report_date.as_deref()?;
        (end <= filing.filing_date.as_str()
            && filing.filing_date.as_str() <= as_of
            && matches!(
                filing.form.as_str(),
                "10-Q" | "10-Q/A" | "10-K" | "10-K/A" | "20-F" | "20-F/A" | "40-F" | "40-F/A"
            ))
        .then_some(((end, filing.filing_date.as_str()), filing))
    });
    let (key, latest) = eligible.clone().max_by_key(|(key, _)| *key)?;
    (matches!(latest.form.as_str(), "10-Q" | "10-Q/A")
        && !eligible.any(|(other, filing)| other == key && filing.accession != latest.accession))
    .then_some(latest)
}

pub(super) fn current_quarter_request(issuer: &Issuer, as_of: &str) -> Result<Option<Request>> {
    issuer
        .cik
        .as_deref()
        .zip(current_quarter(issuer, as_of))
        .map(|(cik, filing)| {
            sec::request(
                &sec::Document::from(filing),
                Dataset::QuarterlyReport,
                &issuer.id,
                cik,
            )
        })
        .transpose()
}

pub(super) fn annual_history_requests(
    issuer: &Issuer,
    as_of: &str,
    periods: usize,
) -> Result<Vec<Request>> {
    let Some(cik) = issuer.cik.as_deref() else {
        return Ok(Vec::new());
    };
    let mut by_period: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for filing in issuer.filings.iter().filter(|filing| {
        filing.filing_date.as_str() <= as_of
            && (cik != super::XOM_SUCCESSOR_CIK
                || filing.filing_date.as_str() >= super::XOM_SUCCESSION_DATE)
            && matches!(
                filing.form.as_str(),
                "10-K" | "10-K/A" | "20-F" | "20-F/A" | "40-F" | "40-F/A"
            )
    }) {
        if let Some(period) = filing.report_date.as_deref()
            && period <= filing.filing_date.as_str()
        {
            by_period.entry(period).or_default().push(filing);
        }
    }
    let mut requests = Vec::new();
    for (_, filings) in by_period.into_iter().rev().take(periods) {
        for (amendment, dataset) in [
            (false, Dataset::AnnualReport),
            (true, Dataset::AnnualReportAmendment),
        ] {
            let selected = filings
                .iter()
                .copied()
                .filter(|filing| filing.form.ends_with("/A") == amendment)
                .max_by(|left, right| {
                    (&left.filing_date, &left.accession)
                        .cmp(&(&right.filing_date, &right.accession))
                });
            if let Some(filing) = selected {
                requests.push(sec::request(
                    &sec::Document::from(filing),
                    dataset,
                    &issuer.id,
                    cik,
                )?);
            }
        }
    }
    Ok(requests)
}

fn sec_document(
    issuer: &Issuer,
    cik: &str,
    dataset: Dataset,
    document: Option<&sec::Document>,
    mode: SecTextMode,
    provider: &mut Provider,
    collector: &mut Collector,
) -> Result<Option<RawPayload>> {
    let placeholder = Request {
        dataset: dataset.clone(),
        subject: Some(issuer.id.clone()),
        service: Service::Sec,
        endpoint: "primary-document".into(),
        query: Vec::new(),
    };
    if mode == SecTextMode::IndexOnly {
        collector.not_requested(
            &placeholder,
            provider.synthetic(),
            "sec_text_not_requested",
            "annual/proxy raw document collection disabled; index-only mode",
        )?;
        return Ok(None);
    }
    let Some(document) = document else {
        collector.not_requested(&placeholder, provider.synthetic(), "sec_document_unavailable", "no matching annual/proxy document located in the captured recent and historical submissions")?;
        return Ok(None);
    };
    let request = sec::request(document, dataset.clone(), &issuer.id, cik)?;
    let Some(index) = collector.fetch(provider, &request)? else {
        return Ok(None);
    };
    let payload = collector.payload(index)?;
    if payload.bytes.is_empty() {
        add_gap(
            &mut collector.gaps,
            Some(&issuer.id),
            dataset.clone(),
            "empty_source_document",
            "SEC primary-document response is empty",
        )?;
        return Ok(None);
    }
    Ok((dataset != Dataset::Proxy).then(|| payload.clone()))
}

pub(super) fn macro_series(
    options: &RefreshOptions,
    policy: &Policy,
    provider: &mut Provider,
    collector: &mut Collector,
) -> Result<Vec<MacroSeries>> {
    macro_series_for(
        options,
        policy.data.max_attempts,
        provider,
        collector,
        &[
            (Dataset::IgYield, "BAMLC0A0CMEY", 1_100_i64),
            (Dataset::Cpi, policy.data.cpi_series.as_str(), 5_200_i64),
        ],
    )
}

/// Free-route macro set: the normal series plus the 10-year Treasury and the
/// 3-month T-bill (`DGS3MO` and `DTB3` fallback) used by the Filter 4
/// defensive-market and cash checks.
pub(super) fn free_macro_series(
    options: &RefreshOptions,
    policy: &Policy,
    provider: &mut Provider,
    collector: &mut Collector,
) -> Result<Vec<MacroSeries>> {
    let requested = [
        (Dataset::IgYield, "BAMLC0A0CMEY", 1_100_i64),
        (Dataset::Cpi, policy.data.cpi_series.as_str(), 5_200_i64),
        (Dataset::TreasuryYield, "DGS10", 400_i64),
        (Dataset::TreasuryYield, "DGS3MO", 400_i64),
        (Dataset::TreasuryYield, "DTB3", 400_i64),
    ];
    macro_series_for(
        options,
        policy.data.max_attempts,
        provider,
        collector,
        &requested,
    )
}

fn macro_series_for(
    options: &RefreshOptions,
    max_attempts: u32,
    provider: &mut Provider,
    collector: &mut Collector,
    requested: &[(Dataset, &str, i64)],
) -> Result<Vec<MacroSeries>> {
    parallel::collect(
        provider,
        collector,
        requested.len(),
        max_attempts,
        requested.iter().cloned(),
        |series, provider, collector| fetch_macro_series(options, provider, collector, series),
    )
}

fn fetch_macro_series(
    options: &RefreshOptions,
    provider: &mut Provider,
    collector: &mut Collector,
    (dataset, id, days): (Dataset, &str, i64),
) -> Result<MacroSeries> {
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
    Ok(parsed)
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

#[cfg(test)]
mod staged_sec_tests {
    use std::{fs, path::Path};

    use serde_json::json;

    use crate::{model::Issuer, policy, store::Store};

    use super::*;
    use crate::sources::{SecTextMode, collect::Collector, transport::Provider};

    #[test]
    fn companyfacts_payload_survives_later_staged_submission_shard_fetch() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let fixture_root = temporary.path().join("fixture");
        fs::create_dir_all(&fixture_root)?;
        let cik = "0000320193";
        let facts = br#"{"cik":320193,"facts":{}}"#;
        let submissions = json!({
            "cik": 320193,
            "filings": {
                "recent": {
                    "form": [],
                    "accessionNumber": [],
                    "filingDate": [],
                    "primaryDocument": []
                },
                "files": [{
                    "name": "CIK0000320193-submissions-001.json",
                    "filingFrom": "2010-01-01",
                    "filingTo": "2026-12-02"
                }]
            }
        });
        let history = json!({
            "cik": 320193,
            "filings": {
                "recent": {
                    "form": [],
                    "accessionNumber": [],
                    "filingDate": [],
                    "primaryDocument": []
                }
            }
        });
        fs::write(fixture_root.join("companyfacts.json"), facts)?;
        fs::write(
            fixture_root.join("submissions.json"),
            serde_json::to_vec(&submissions)?,
        )?;
        fs::write(
            fixture_root.join("history.json"),
            serde_json::to_vec(&history)?,
        )?;
        let manifest = json!({
            "synthetic": true,
            "description": "synthetic staged SEC Company Facts payload lifetime regression",
            "payloads": [
                {
                    "source": "sec",
                    "dataset": "sec_company_facts",
                    "subject": format!("cik:{cik}"),
                    "path": "companyfacts.json",
                    "retrieved_at": "2026-12-03T00:00:00Z",
                    "status": 200,
                    "endpoint": format!("api/xbrl/companyfacts/CIK{cik}.json")
                },
                {
                    "source": "sec",
                    "dataset": "sec_submissions",
                    "subject": format!("cik:{cik}"),
                    "path": "submissions.json",
                    "retrieved_at": "2026-12-03T00:00:01Z",
                    "status": 200,
                    "endpoint": format!("submissions/CIK{cik}.json")
                },
                {
                    "source": "sec",
                    "dataset": "sec_submission_history",
                    "subject": format!("cik:{cik}"),
                    "path": "history.json",
                    "retrieved_at": "2026-12-03T00:00:02Z",
                    "status": 200,
                    "endpoint": format!("submissions/CIK{cik}-submissions-001.json")
                }
            ]
        });
        fs::write(
            fixture_root.join("manifest.json"),
            serde_json::to_vec(&manifest)?,
        )?;

        let policy_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("policy.toml");
        let (policy, _) = policy::load(&policy_path)?;
        let options = RefreshOptions {
            as_of: "2026-12-02".into(),
            captured_at: "2026-12-03T00:00:00Z".into(),
            fixture: Some(fixture_root.clone()),
            etf_holdings: None,
            sec_text: SecTextMode::IndexOnly,
        };
        let store = Store::open(&temporary.path().join("store"))?;
        let mut stage = store.begin_stage()?;
        let mut collector = Collector::new(policy.data.max_attempts, Some(&mut stage));
        let mut provider = Provider::fixture(&fixture_root)?;
        let mut issuer = Issuer {
            id: format!("cik:{cik}"),
            cik: Some(cik.into()),
            cik_provenance: None,
            name: "Apple Inc.".into(),
            sector: None,
            industry: None,
            annuals: Vec::new(),
            sec_annuals: Vec::new(),
            filings: Vec::new(),
            filing_history_complete: None,
        };
        let (facts_payload, documents) =
            sec_sources(&mut issuer, &options, 12, &mut provider, &mut collector)?;
        assert!(documents.is_empty());
        let facts_payload = facts_payload.ok_or_else(|| {
            Error::Source("fixture Company Facts payload was not captured".into())
        })?;

        assert_eq!(facts_payload.reference.hash, crate::model::sha256(facts));
        assert_eq!(facts_payload.reference.dataset, Dataset::SecCompanyFacts);
        assert_eq!(facts_payload.bytes, facts);
        assert_eq!(collector.references.len(), 3);
        assert_eq!(
            collector.references[2].dataset,
            Dataset::SecSubmissionHistory
        );
        assert!(collector.payload(0).is_err());
        assert_eq!(stage.payload_refs()?.len(), 3);
        assert!(
            stage
                .payload_refs()?
                .iter()
                .any(|reference| reference.hash == facts_payload.reference.hash)
        );
        Ok(())
    }
}
#[test]
fn quarterly_request_respects_filing_vintage_and_newer_annuals() -> Result<()> {
    use crate::model::FilingEvidence;

    let filing = |form: &str, accession: &str, period: &str, date: &str| FilingEvidence {
        form: form.into(),
        accession: accession.into(),
        filing_date: date.into(),
        report_date: Some(period.into()),
        primary_document: "statement.htm".into(),
        items: None,
        amended_annual: false,
        non_reliance: false,
    };
    let issuer = Issuer {
        id: "cik:0000123456".into(),
        cik: Some("0000123456".into()),
        cik_provenance: None,
        name: "Quarterly fixture".into(),
        sector: None,
        industry: None,
        annuals: Vec::new(),
        sec_annuals: Vec::new(),
        filings: vec![
            filing("10-Q", "0000123456-26-000001", "2026-09-30", "2026-11-01"),
            filing("10-K", "0000123456-27-000001", "2026-12-31", "2027-02-01"),
        ],
        filing_history_complete: None,
    };
    assert!(current_quarter_request(&issuer, "2026-10-31")?.is_none());
    let request = current_quarter_request(&issuer, "2026-12-07")?
        .ok_or_else(|| Error::Integrity("eligible quarterly filing disappeared".into()))?;
    assert_eq!(request.dataset, Dataset::QuarterlyReport);
    assert_eq!(
        request.source(false),
        "sec/Archives/edgar/data/123456/000012345626000001/statement.htm"
    );
    assert!(current_quarter_request(&issuer, "2027-02-02")?.is_none());
    Ok(())
}
