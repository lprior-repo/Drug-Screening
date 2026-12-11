//! Offline operational qualification for source extraction and hand-reference coverage.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs::File,
    io::Read,
    path::Path,
};

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::{
    error::{Error, Result},
    model::{
        AttemptState, Dataset, FilingEvidence, Observation, Snapshot, SnapshotMode,
        canonical_bytes, sha256, validate_date, validate_hash,
    },
    policy::Policy,
    research::{
        AnnualReportAmendmentEvidence, EvidencePack, EvidenceSection, MAX_EXCERPT_BYTES,
        PackAssemblyInput, QuestionRegistry, extract_source_sections_for_engine,
        source_excerpt_budget,
    },
    sources::{
        ReconciliationStatus, proxy_filing_for_source, reconcile_companyfacts_for_accession_period,
    },
    store::Store,
};

const MAX_REFERENCE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_REFERENCE_ENTRIES: usize = 10;
const MAX_REFERENCE_CHECKS: usize = 60;
const DEEP_EXCERPT_BYTES: usize = 24_000;
const MIN_QUALIFIED_ISSUERS: usize = 500;
const ROLES: [&str; 10] = [
    "bank",
    "insurer",
    "equity_reit",
    "cyclical",
    "recent_spinoff",
    "serial_acquirer",
    "negative_equity",
    "dual_class",
    "non_calendar_fiscal_year",
    "plain_industrial",
];
const REFERENCE_FIELDS: [&str; 6] = [
    "revenue",
    "operatingIncome",
    "netIncome",
    "weightedAverageShsOutDil",
    "totalDebt",
    "cashAndCashEquivalents",
];

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ExtractionGroup {
    pub stage: String,
    pub filters: Vec<u8>,
    pub attempts: usize,
    pub passed: usize,
    pub failed: usize,
    pub required_sources: Vec<String>,
    pub excerpt_cap_bytes: usize,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ExtractionFailure {
    pub ticker: String,
    pub issuer_id: String,
    pub stage: String,
    pub filters: Vec<u8>,
    pub source: String,
    pub optional_source: bool,
    pub code: String,
    pub detail: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct SourceCoverage {
    pub source: String,
    pub optional: bool,
    pub required: usize,
    pub extracted: usize,
    pub failures: usize,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ReferenceFinding {
    pub field: String,
    pub period_end: String,
    pub expected: Decimal,
    pub filing: Option<Decimal>,
    pub feed: Option<Decimal>,
    pub passed: bool,
    pub detail: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ReferenceEntryResult {
    pub role: String,
    pub ticker: String,
    pub issuer_id: String,
    pub accession: String,
    pub source_url: String,
    pub source_payload_hash: String,
    pub period_end: String,
    pub attested_by: String,
    pub findings: Vec<ReferenceFinding>,
    pub passed: bool,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ExtractionOutcome {
    pub ticker: String,
    pub issuer_id: String,
    pub stage: String,
    pub filters: Vec<u8>,
    pub required_sources: Vec<String>,
    pub extracted_sources: Vec<String>,
    pub section_count: usize,
    pub passed: bool,
    pub gaps: Vec<String>,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct QualificationReport {
    pub scope: String,
    pub snapshot_id: String,
    pub policy_hash: String,
    pub registry_hash: String,
    pub registry_authoritative: bool,
    pub mode: SnapshotMode,
    pub universe_members: usize,
    pub issuers: usize,
    pub membership_complete: bool,
    pub extraction_attempts: usize,
    pub extraction_passed: usize,
    pub extraction_failed: usize,
    pub extraction_rate: Option<Decimal>,
    pub members_attempted: usize,
    pub members_with_all_groups_extracted: usize,
    pub member_extraction_rate: Option<Decimal>,
    pub target_rate: Decimal,
    pub reference_tolerance: Decimal,
    pub excerpt_cap_bytes: usize,
    pub groups: Vec<ExtractionGroup>,
    pub sources: Vec<SourceCoverage>,
    pub filing_sources_complete: bool,
    pub failures: Vec<ExtractionFailure>,
    pub outcomes: Vec<ExtractionOutcome>,
    pub reference_entries: Vec<ReferenceEntryResult>,
    pub reference_set_hash: Option<String>,
    pub reference_roles_complete: bool,
    pub live_filing_qualification_passed: bool,
    pub limitations: Vec<String>,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ReferenceSet {
    pub version: u32,
    pub entries: Vec<ReferenceAttestation>,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ReferenceAttestation {
    pub role: String,
    pub ticker: String,
    pub issuer_id: String,
    pub accession: String,
    pub source_url: String,
    pub source_payload_hash: String,
    pub period_end: String,
    pub attested_by: String,
    pub checks: Vec<ReferenceCheck>,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ReferenceCheck {
    pub field: String,
    pub expected: Decimal,
    pub unit: String,
}

pub fn qualify(
    store: &Store,
    data: &Snapshot,
    registry: &QuestionRegistry,
    references: Option<&Path>,
) -> Result<QualificationReport> {
    registry.validate()?;
    let snapshot_id = sha256(&canonical_bytes(data)?);
    let policy = load_snapshot_policy(store, data)?;
    let reference_tolerance = policy.data.reconciliation_tolerance;
    let registry_hash = registry.canonical_hash()?;
    let shipped_registry = QuestionRegistry::from_toml_with_framework(
        include_str!("../questions.toml"),
        include_str!("../docs/FRAMEWORK.txt"),
    )?;
    let registry_authoritative = registry_hash == shipped_registry.canonical_hash()?;
    let index = SnapshotIndex::new(data);
    let mut doc_cache: HashMap<&str, CachedIssuerDocs> = HashMap::new();
    let mut groups = Vec::new();
    let mut failures = Vec::new();
    let mut outcomes = Vec::new();
    let mut source_counts: BTreeMap<String, (usize, usize, usize)> = BTreeMap::new();
    for (stage, filters) in extraction_groups(registry) {
        let required = required_document_sources(registry, &stage, &filters);
        let document_sources: Vec<&str> = required
            .iter()
            .map(String::as_str)
            .filter(|source| *source == "annual_report" || *source == "proxy")
            .collect();
        if required.is_empty() {
            continue;
        }
        let excerpt_cap_bytes = if stage == "light" {
            policy.research.light_pack_token_cap / 3
        } else {
            DEEP_EXCERPT_BYTES
        };
        if excerpt_cap_bytes == 0 || excerpt_cap_bytes > MAX_EXCERPT_BYTES {
            return Err(Error::Limit(
                "qualification excerpt cap outside bounds".into(),
            ));
        }
        let mut group = ExtractionGroup {
            stage: stage.clone(),
            filters: filters.clone(),
            attempts: 0,
            passed: 0,
            failed: 0,
            required_sources: required.clone(),
            excerpt_cap_bytes,
        };
        if document_sources.is_empty() {
            for security in &data.securities {
                let Some(issuer) = index
                    .issuers_by_id
                    .get(security.issuer_id.as_str())
                    .copied()
                else {
                    return Err(Error::Integrity(format!(
                        "security {} has no issuer",
                        security.ticker
                    )));
                };
                for source in &required {
                    let counts = source_counts.entry(source.clone()).or_insert((0, 0, 0));
                    counts.0 = counts.0.saturating_add(1);
                    counts.2 = counts.2.saturating_add(1);
                }
                failures.push(ExtractionFailure {
                    ticker: security.ticker.clone(),
                    issuer_id: issuer.id.clone(),
                    stage: stage.clone(),
                    filters: filters.clone(),
                    source: "web".into(),
                    optional_source: true,
                    code: "web_source_not_supplied".into(),
                    detail: "web evidence is outside the offline snapshot qualification input"
                        .into(),
                });
                outcomes.push(ExtractionOutcome {
                    ticker: security.ticker.clone(),
                    issuer_id: issuer.id.clone(),
                    stage: stage.clone(),
                    filters: filters.clone(),
                    required_sources: required.clone(),
                    extracted_sources: Vec::new(),
                    section_count: 0,
                    passed: true,
                    gaps: vec!["filing extraction not required for this group".into()],
                });
            }
            groups.push(group);
            continue;
        }
        for security in &data.securities {
            let Some(issuer) = index
                .issuers_by_id
                .get(security.issuer_id.as_str())
                .copied()
            else {
                return Err(Error::Integrity(format!(
                    "security {} has no issuer",
                    security.ticker
                )));
            };
            group.attempts = group.attempts.saturating_add(1);
            if !doc_cache.contains_key(issuer.id.as_str()) {
                let docs = load_documents(store, data, issuer, &index)?;
                doc_cache.insert(
                    issuer.id.as_str(),
                    CachedIssuerDocs {
                        docs,
                        amendments: None,
                    },
                );
            }
            let Some(cached) = doc_cache.get_mut(issuer.id.as_str()) else {
                return Err(Error::Integrity(format!(
                    "cached documents unavailable for {}",
                    issuer.id
                )));
            };
            let docs = &cached.docs;
            let filing = docs.annual.as_ref().and_then(|doc| {
                annual_filing_for_source(&doc.source, &issuer.filings, issuer.cik.as_deref())
            });
            let proxy = docs.proxy.as_ref().and_then(|doc| {
                proxy_filing_for_source(&doc.source, issuer.cik.as_deref(), &issuer.filings)
                    .map(|filing| (doc, filing))
            });
            let proxy_filing = proxy.map(|(_, filing)| filing);
            let filing_id = filing
                .map(|f| f.accession.as_str())
                .or_else(|| proxy_filing.map(|f| f.accession.as_str()))
                .unwrap_or(issuer.id.as_str());
            let fallback_hash = sha256(issuer.id.as_bytes());
            let annual_hash = docs
                .annual
                .as_ref()
                .map(|doc| doc.hash.as_str())
                .unwrap_or(fallback_hash.as_str());
            let requires_annual = document_sources.contains(&"annual_report");
            let needs_proxy = document_sources.contains(&"proxy");
            let mut amendment_failure = None;
            let amendments = if requires_annual {
                match filing {
                    Some(filing) => {
                        if cached.amendments.is_none() {
                            match load_annual_amendments(
                                store,
                                data,
                                issuer,
                                filing,
                                docs.annual.as_ref().map(|doc| doc.source.as_str()),
                                &index,
                            ) {
                                Ok(amendments) => cached.amendments = Some(Ok(amendments)),
                                Err(Error::Integrity(detail)) => {
                                    return Err(Error::Integrity(detail));
                                }
                                Err(error) => cached.amendments = Some(Err(error.to_string())),
                            }
                        }
                        match cached.amendments.as_ref() {
                            Some(Ok(amendments)) => amendments.clone(),
                            Some(Err(detail)) => {
                                amendment_failure = Some(detail.clone());
                                Vec::new()
                            }
                            None => Vec::new(),
                        }
                    }
                    None => Vec::new(),
                }
            } else {
                Vec::new()
            };
            let amendment_source_count = if requires_annual { amendments.len() } else { 0 };
            let result = if requires_annual && filing.is_none() {
                Err(Error::NotFound(
                    "annual report payload has no indexed filing accession".into(),
                ))
            } else if let Some(detail) = amendment_failure.as_ref() {
                Err(Error::NotFound(detail.clone()))
            } else {
                EvidencePack::assemble_with_amendments(
                    registry,
                    PackAssemblyInput {
                        subject_id: security.ticker.clone(),
                        stage: stage.clone(),
                        group_filters: filters.clone(),
                        filing_id: filing_id.into(),
                        filing_hash: annual_hash.into(),
                        proxy_id: proxy_filing
                            .map(|f| format!("{}/{}", f.accession, f.primary_document)),
                        annual_report_html: docs.annual.as_ref().map(|doc| doc.bytes.clone()),
                        proxy_html: proxy.map(|(doc, _)| doc.bytes.clone()),
                        web_evidence: Vec::new(),
                        computed_facts: BTreeMap::new(),
                        owner_inputs: BTreeMap::new(),
                        raised_flags: Vec::new(),
                        max_excerpt_bytes: excerpt_cap_bytes,
                        current_extraction: true,
                    },
                    amendments,
                )
            };
            let (extracted_sources, source_failures, section_count) = if result.is_err() {
                let source_budget = source_excerpt_budget(
                    excerpt_cap_bytes,
                    requires_annual,
                    needs_proxy,
                    false,
                    amendment_source_count,
                )?;
                let source_results = [
                    (
                        "annual_report",
                        requires_annual,
                        docs.annual.as_ref().map(|doc| doc.bytes.as_slice()),
                        filing.is_some(),
                    ),
                    (
                        "proxy",
                        needs_proxy,
                        docs.proxy.as_ref().map(|doc| doc.bytes.as_slice()),
                        proxy_filing.is_some(),
                    ),
                ];
                let mut extracted_sources = Vec::new();
                let mut source_failures: Vec<(String, Error)> = Vec::new();
                let mut section_count = 0usize;
                for (source, required_source, bytes, indexed) in source_results {
                    if !required_source {
                        continue;
                    }
                    let extraction = diagnose_source_extraction(
                        source,
                        bytes,
                        indexed,
                        (source == "annual_report").then_some(annual_hash),
                        &stage,
                        &filters,
                        source_budget,
                    );
                    match extraction {
                        Ok(sections) => {
                            if source == "annual_report"
                                && !crate::research::current_annual_source_acceptable(
                                    &stage,
                                    &filters,
                                    &sections.iter().collect::<Vec<_>>(),
                                )
                            {
                                source_failures.push((
                                    source.to_string(),
                                    Error::NotFound(
                                        "annual excerpt does not satisfy this group's source evidence contract".into(),
                                    ),
                                ));
                            } else {
                                extracted_sources.push(source.to_string());
                                section_count = section_count.saturating_add(sections.len());
                            }
                        }
                        Err(error) => source_failures.push((source.to_string(), error)),
                    }
                }
                if let Some(detail) = amendment_failure.as_ref() {
                    if let Some((_, error)) = source_failures
                        .iter_mut()
                        .find(|(source, _)| source == "annual_report")
                    {
                        *error = Error::NotFound(format!(
                            "{error}; amendment context unresolved: {detail}"
                        ));
                    } else {
                        source_failures.push((
                            "annual_report".into(),
                            Error::NotFound(format!("amendment context unresolved: {detail}")),
                        ));
                    }
                    extracted_sources.retain(|source| source != "annual_report");
                }
                (extracted_sources, source_failures, section_count)
            } else if let Ok(pack) = &result {
                let mut extracted_sources: Vec<String> = document_sources
                    .iter()
                    .filter(|source| {
                        pack.sections
                            .iter()
                            .any(|section| section.source == **source)
                    })
                    .map(|source| (*source).to_string())
                    .collect();
                let has_base_annual = pack
                    .sections
                    .iter()
                    .any(|section| section.source == "annual_report");
                let amendment_unresolved = pack.extraction_gaps.iter().any(|gap| {
                    gap.starts_with("annual_report_amendment_chronology_ambiguous:")
                        || (!has_base_annual
                            && gap
                                .starts_with("annual_report_amendment_without_requested_section:"))
                });
                let acceptable = crate::research::group_source_evidence_acceptable(pack);
                if amendment_unresolved || !acceptable {
                    extracted_sources.retain(|source| source != "annual_report");
                }
                let mut source_failures = Vec::new();
                if amendment_unresolved {
                    source_failures.push((
                        "annual_report".to_string(),
                        Error::NotFound(
                            "annual amendment excerpt is absent or amendment chronology is unresolved".into(),
                        ),
                    ));
                } else if !acceptable {
                    source_failures.push((
                        "annual_report".to_string(),
                        Error::NotFound(
                            "annual excerpt does not satisfy this group's source evidence contract"
                                .into(),
                        ),
                    ));
                }
                (extracted_sources, source_failures, pack.sections.len())
            } else {
                (Vec::new(), Vec::new(), 0)
            };
            let is_success = result.as_ref().is_ok_and(|pack| {
                let has_base_annual = pack
                    .sections
                    .iter()
                    .any(|section| section.source == "annual_report");
                crate::research::group_source_evidence_acceptable(pack)
                    && pack.extraction_gaps.iter().all(|gap| {
                        !gap.starts_with("annual_report_amendment_chronology_ambiguous:")
                            && (has_base_annual
                                || !gap.starts_with(
                                    "annual_report_amendment_without_requested_section:",
                                ))
                    })
                    && document_sources.iter().all(|source| {
                        pack.source_refs
                            .iter()
                            .any(|reference| reference.kind == **source)
                            && pack
                                .sections
                                .iter()
                                .any(|section| section.source == **source)
                    })
            });
            if is_success {
                group.passed = group.passed.saturating_add(1);
            } else {
                group.failed = group.failed.saturating_add(1);
            }
            let gaps = match &result {
                Ok(pack) => pack.extraction_gaps.clone(),
                Err(error) if !source_failures.is_empty() => source_failures
                    .iter()
                    .map(|(source, error)| format!("{source} extraction failed: {error}"))
                    .collect(),
                Err(error) => vec![error.to_string()],
            };
            outcomes.push(ExtractionOutcome {
                ticker: security.ticker.clone(),
                issuer_id: issuer.id.clone(),
                stage: stage.clone(),
                filters: filters.clone(),
                required_sources: required.clone(),
                extracted_sources: extracted_sources.clone(),
                section_count,
                passed: is_success,
                gaps: gaps.clone(),
            });
            for source in &required {
                let counts = source_counts.entry(source.clone()).or_insert((0, 0, 0));
                counts.0 = counts.0.saturating_add(1);
                if source == "web" {
                    counts.2 = counts.2.saturating_add(1);
                } else if extracted_sources.iter().any(|found| found == source) {
                    counts.1 = counts.1.saturating_add(1);
                } else {
                    counts.2 = counts.2.saturating_add(1);
                }
            }
            if !source_failures.is_empty() {
                for (source, error) in source_failures {
                    failures.push(ExtractionFailure {
                        ticker: security.ticker.clone(),
                        issuer_id: issuer.id.clone(),
                        stage: stage.clone(),
                        filters: filters.clone(),
                        source,
                        optional_source: false,
                        code: failure_code(&error),
                        detail: error.to_string(),
                    });
                }
            } else if let Err(error) = &result {
                failures.push(ExtractionFailure {
                    ticker: security.ticker.clone(),
                    issuer_id: issuer.id.clone(),
                    stage: stage.clone(),
                    filters: filters.clone(),
                    source: "pack".into(),
                    optional_source: false,
                    code: failure_code(error),
                    detail: error.to_string(),
                });
            }
            if required.iter().any(|source| source == "web") {
                failures.push(ExtractionFailure {
                    ticker: security.ticker.clone(),
                    issuer_id: issuer.id.clone(),
                    stage: stage.clone(),
                    filters: filters.clone(),
                    source: "web".into(),
                    optional_source: true,
                    code: "web_source_not_supplied".into(),
                    detail: "web evidence not supplied".into(),
                });
            }
        }
        groups.push(group);
    }
    let attempts = groups
        .iter()
        .fold(0usize, |total, group| total.saturating_add(group.attempts));
    let passed = groups
        .iter()
        .fold(0usize, |total, group| total.saturating_add(group.passed));
    let failed = groups
        .iter()
        .fold(0usize, |total, group| total.saturating_add(group.failed));
    let rate = if attempts == 0 {
        None
    } else {
        Decimal::from(passed).checked_div(Decimal::from(attempts))
    };
    let sources: Vec<SourceCoverage> = source_counts
        .into_iter()
        .map(|(source, (required, extracted, failures))| SourceCoverage {
            optional: source == "web",
            source,
            required,
            extracted,
            failures,
        })
        .collect();
    let filing_sources_complete = sources
        .iter()
        .filter(|source| !source.optional)
        .all(|source| source.failures == 0);
    let filing_group_count = groups.iter().filter(|group| group.attempts > 0).count();
    let members_attempted = if filing_group_count == 0 {
        0
    } else {
        data.securities.len()
    };
    let mut member_results: BTreeMap<&str, (usize, bool)> = BTreeMap::new();
    for outcome in &outcomes {
        if !outcome
            .required_sources
            .iter()
            .any(|source| source == "annual_report" || source == "proxy")
        {
            continue;
        }
        let entry = member_results
            .entry(outcome.ticker.as_str())
            .or_insert((0, true));
        entry.0 = entry.0.saturating_add(1);
        entry.1 &= outcome.passed;
    }
    let members_with_all_groups_extracted = member_results
        .values()
        .filter(|(count, passed)| *count == filing_group_count && *passed)
        .count();
    let member_extraction_rate = if members_attempted == 0 {
        None
    } else {
        Decimal::from(members_with_all_groups_extracted)
            .checked_div(Decimal::from(members_attempted))
    };
    let (reference_entries, reference_set_hash) = match references {
        Some(path) => check_references(store, data, path, reference_tolerance, &index)?,
        None => (Vec::new(), None),
    };
    let reference_roles_complete =
        reference_set_hash.is_some() && roles_complete(&reference_entries);
    let membership_complete = qualification_membership_complete(data);
    let live_filing_qualification_passed = data.mode == SnapshotMode::Live
        && membership_complete
        && !data.securities.is_empty()
        && attempts > 0
        && member_extraction_rate.is_some_and(|value| value >= extraction_target())
        && registry_authoritative
        && reference_roles_complete
        && reference_entries.iter().all(|entry| entry.passed);
    let mut limitations = Vec::new();
    if data.mode == SnapshotMode::Fixture {
        limitations.push(
            "synthetic fixture evidence; cannot qualify live extraction or entitlement".into(),
        );
    }
    if !membership_complete {
        limitations.push("constituent membership is not fully cross-checked".into());
    }
    if attempts == 0 {
        limitations.push("registry has no filing-backed extraction groups".into());
    }
    if !member_extraction_rate.is_some_and(|value| value >= extraction_target()) {
        limitations.push(
            "per-member filing section extraction rate is below 95% or has no denominator".into(),
        );
    }
    if !reference_roles_complete {
        limitations.push(
            "ten independently attested awkward-company references are absent or incomplete".into(),
        );
    }
    if !registry_authoritative {
        limitations.push(
            "registry differs from the authoritative registry shipped with this binary".into(),
        );
    }
    if reference_entries.iter().any(|entry| !entry.passed) {
        limitations.push("one or more independently attested reference checks failed".into());
    }
    Ok(QualificationReport {
        scope: "filing extraction and independent source references only; research-session completion is not assessed".into(),
        snapshot_id,
        policy_hash: data.policy_hash.clone(),
        registry_hash,
        registry_authoritative,
        mode: data.mode.clone(),
        universe_members: data.securities.len(),
        issuers: data.issuers.len(),
        membership_complete,
        extraction_attempts: attempts,
        extraction_passed: passed,
        extraction_failed: failed,
        extraction_rate: rate,
        members_attempted,
        members_with_all_groups_extracted,
        member_extraction_rate,
        target_rate: extraction_target(),
        reference_tolerance,
        excerpt_cap_bytes: MAX_EXCERPT_BYTES,
        groups,
        sources,
        filing_sources_complete,
        failures,
        outcomes,
        reference_entries,
        reference_set_hash,
        reference_roles_complete,
        live_filing_qualification_passed,
        limitations,
    })
}

fn qualification_membership_complete(data: &Snapshot) -> bool {
    if !data.universe.membership_complete {
        return false;
    }
    let verified_issuers: BTreeSet<&str> = data
        .issuers
        .iter()
        .filter_map(|issuer| {
            let cik = issuer
                .cik
                .as_deref()?
                .parse::<u64>()
                .ok()
                .filter(|value| *value > 0)?;
            let issuer_cik = issuer
                .id
                .strip_prefix("cik:")?
                .parse::<u64>()
                .ok()
                .filter(|value| *value > 0)?;
            (cik == issuer_cik).then_some(issuer.id.as_str())
        })
        .collect();
    let security_issuers = data
        .securities
        .iter()
        .map(|security| security.issuer_id.as_str())
        .filter(|issuer_id| verified_issuers.contains(issuer_id));
    distinct_qualified_issuer_count(security_issuers) >= MIN_QUALIFIED_ISSUERS
}

fn distinct_qualified_issuer_count<'a>(issuer_ids: impl Iterator<Item = &'a str>) -> usize {
    issuer_ids
        .filter(|issuer_id| issuer_id.starts_with("cik:"))
        .collect::<BTreeSet<_>>()
        .len()
}

#[cfg(test)]
mod membership_qualification_tests {
    use super::{MIN_QUALIFIED_ISSUERS, distinct_qualified_issuer_count};

    #[test]
    fn membership_floor_counts_distinct_resolved_issuers() {
        let full_index: Vec<String> = (1..=500)
            .map(|number| format!("cik:{number:010}"))
            .collect();
        assert_eq!(
            distinct_qualified_issuer_count(full_index.iter().map(String::as_str)),
            MIN_QUALIFIED_ISSUERS
        );
        let partial_index: Vec<String> = (1..=499)
            .map(|number| format!("cik:{number:010}"))
            .collect();
        assert!(
            distinct_qualified_issuer_count(partial_index.iter().map(String::as_str))
                < MIN_QUALIFIED_ISSUERS
        );
        let duplicate_class = ["cik:0000000001", "cik:0000000001"];
        assert_eq!(
            distinct_qualified_issuer_count(duplicate_class.into_iter()),
            1
        );
    }
}

type SuccessfulAttempts<'a> = BTreeMap<Dataset, HashMap<&'a str, Vec<(&'a str, &'a str)>>>;

struct SnapshotIndex<'a> {
    issuers_by_id: HashMap<&'a str, &'a crate::model::Issuer>,
    successful_attempts: SuccessfulAttempts<'a>,
    payloads_by_key: BTreeMap<Dataset, HashMap<&'a str, Vec<&'a crate::model::PayloadRef>>>,
    unresolved_annual_period: HashSet<&'a str>,
    amendment_attempt_sources: HashMap<&'a str, Vec<&'a str>>,
}

impl<'a> SnapshotIndex<'a> {
    fn new(data: &'a Snapshot) -> Self {
        let mut issuers_by_id = HashMap::with_capacity(data.issuers.len());
        for issuer in &data.issuers {
            issuers_by_id.entry(issuer.id.as_str()).or_insert(issuer);
        }
        let mut successful_attempts = SuccessfulAttempts::new();
        let mut amendment_attempt_sources: HashMap<&'a str, Vec<&'a str>> = HashMap::new();
        for attempt in &data.attempts {
            if let Some(subject) = attempt.subject.as_deref() {
                if attempt.state == AttemptState::Success
                    && let Some(hash) = attempt.payload_hash.as_deref()
                {
                    successful_attempts
                        .entry(attempt.dataset.clone())
                        .or_default()
                        .entry(subject)
                        .or_default()
                        .push((hash, attempt.source.as_str()));
                }
                if attempt.dataset == Dataset::AnnualReportAmendment {
                    amendment_attempt_sources
                        .entry(subject)
                        .or_default()
                        .push(attempt.source.as_str());
                }
            }
        }
        let mut payloads_by_key: BTreeMap<
            Dataset,
            HashMap<&'a str, Vec<&'a crate::model::PayloadRef>>,
        > = BTreeMap::new();
        for payload in &data.payloads {
            if let Some(subject) = payload.subject.as_deref() {
                payloads_by_key
                    .entry(payload.dataset.clone())
                    .or_default()
                    .entry(subject)
                    .or_default()
                    .push(payload);
            }
        }
        let mut unresolved_annual_period = HashSet::new();
        for gap in &data.gaps {
            if gap.dataset == Dataset::SecSubmissions
                && gap.code == "annual_filing_period_unresolved"
                && let Some(subject) = gap.subject.as_deref()
            {
                unresolved_annual_period.insert(subject);
            }
        }
        Self {
            issuers_by_id,
            successful_attempts,
            payloads_by_key,
            unresolved_annual_period,
            amendment_attempt_sources,
        }
    }

    fn successful_attribution(
        &self,
        dataset: &Dataset,
        subject: &str,
        hash: &str,
        source: &str,
    ) -> bool {
        self.successful_attempts
            .get(dataset)
            .and_then(|by_subject| by_subject.get(subject))
            .is_some_and(|entries| {
                entries.iter().any(|(attempt_hash, attempt_source)| {
                    *attempt_hash == hash && *attempt_source == source
                })
            })
    }

    fn payloads(&self, dataset: &Dataset, subject: &str) -> &[&'a crate::model::PayloadRef] {
        self.payloads_by_key
            .get(dataset)
            .and_then(|by_subject| by_subject.get(subject))
            .map_or(&[], Vec::as_slice)
    }
}

struct CachedIssuerDocs {
    docs: Documents,
    amendments: Option<std::result::Result<Vec<AnnualReportAmendmentEvidence>, String>>,
}

#[derive(Clone)]
struct Document {
    hash: String,
    bytes: Vec<u8>,
    source: String,
}
#[derive(Default)]
struct Documents {
    annual: Option<Document>,
    proxy: Option<Document>,
}
fn load_documents(
    store: &Store,
    data: &Snapshot,
    issuer: &crate::model::Issuer,
    index: &SnapshotIndex<'_>,
) -> Result<Documents> {
    let mut docs = Documents::default();
    let latest_annual_period = issuer
        .filings
        .iter()
        .filter(|filing| {
            !filing.amended_annual
                && annual_form_base(&filing.form).is_some()
                && filing.filing_date <= data.as_of
        })
        .filter_map(|filing| filing.report_date.as_deref())
        .max();
    for dataset in [Dataset::AnnualReport, Dataset::Proxy] {
        let reference = index
            .payloads(&dataset, &issuer.id)
            .iter()
            .copied()
            .filter(|payload| {
                index.successful_attribution(
                    &payload.dataset,
                    &issuer.id,
                    &payload.hash,
                    &payload.source,
                ) && (dataset != Dataset::AnnualReport
                    || annual_filing_for_source(
                        &payload.source,
                        &issuer.filings,
                        issuer.cik.as_deref(),
                    )
                    .is_some_and(|filing| {
                        !filing.amended_annual
                            && latest_annual_period.is_some()
                            && filing.report_date.as_deref() == latest_annual_period
                    }))
            })
            .max_by(|a, b| a.retrieved_at.cmp(&b.retrieved_at));
        if let Some(reference) = reference {
            let bytes = store.payload_bytes(&reference.hash)?;
            let doc = Document {
                hash: reference.hash.clone(),
                bytes,
                source: reference.source.clone(),
            };
            if dataset == Dataset::AnnualReport {
                docs.annual = Some(doc);
            } else {
                docs.proxy = Some(doc);
            }
        }
    }
    Ok(docs)
}

fn load_annual_amendments(
    store: &Store,
    data: &Snapshot,
    issuer: &crate::model::Issuer,
    original: &FilingEvidence,
    selected_source: Option<&str>,
    index: &SnapshotIndex<'_>,
) -> Result<Vec<AnnualReportAmendmentEvidence>> {
    if index.unresolved_annual_period.contains(issuer.id.as_str()) {
        return Err(Error::NotFound(
            "latest indexed annual period is unresolved; no annual source can be advanced".into(),
        ));
    }
    let Some(cik) = issuer.cik.as_deref() else {
        return Err(Error::NotFound(
            "verified CIK is required to bind annual amendment documents".into(),
        ));
    };
    let Some(selected_source) = selected_source else {
        return Err(Error::NotFound(
            "selected original annual body is absent".into(),
        ));
    };
    let selected_payloads: Vec<_> = index
        .payloads(&Dataset::AnnualReport, &issuer.id)
        .iter()
        .copied()
        .filter(|payload| {
            payload.source == selected_source
                && index.successful_attribution(
                    &Dataset::AnnualReport,
                    &issuer.id,
                    &payload.hash,
                    &payload.source,
                )
        })
        .collect();
    if selected_payloads.len() != 1 {
        return Err(Error::Integrity(
            "selected original annual body is not uniquely attributed".into(),
        ));
    }
    if !archive_source_matches(selected_source, cik, original) {
        return Err(Error::Integrity(
            "selected annual body does not match its indexed CIK, accession and document".into(),
        ));
    }
    if original.amended_annual {
        return Err(Error::Integrity(
            "managed annual source selected an amendment as its original".into(),
        ));
    }
    let Some(period) = original.report_date.as_deref() else {
        return Err(Error::NotFound(
            "annual amendment period cannot be paired without reportDate".into(),
        ));
    };
    let Some(base_form) = annual_form_base(&original.form) else {
        return Err(Error::Integrity(
            "selected annual body has a nonannual form".into(),
        ));
    };
    let unindexed_attempt = index
        .amendment_attempt_sources
        .get(issuer.id.as_str())
        .is_some_and(|sources| {
            sources.iter().any(|attempt_source| {
                !issuer.filings.iter().any(|filing| {
                    filing.amended_annual
                        && filing.filing_date <= data.as_of
                        && archive_source_matches(attempt_source, cik, filing)
                })
            })
        });
    if unindexed_attempt {
        return Err(Error::Integrity(format!(
            "annual amendment attempt for {} has no indexed amendment source",
            issuer.id
        )));
    }
    let mut applicable: Vec<&FilingEvidence> = issuer
        .filings
        .iter()
        .filter(|filing| {
            filing.amended_annual
                && filing.filing_date <= data.as_of
                && annual_form_base(&filing.form) == Some(base_form)
                && filing.report_date.as_deref() == Some(period)
        })
        .collect();
    applicable.sort_by(|left, right| {
        (&left.filing_date, &left.accession).cmp(&(&right.filing_date, &right.accession))
    });
    if applicable.len() > 4 {
        return Err(Error::Limit(
            "same-period annual amendments exceed the qualification bound".into(),
        ));
    }
    let chronology_ambiguous = applicable.windows(2).any(|pair| {
        pair.first()
            .zip(pair.get(1))
            .is_some_and(|(left, right)| left.filing_date == right.filing_date)
    });
    let mut amendments = Vec::new();
    let amendment_payloads = index.payloads(&Dataset::AnnualReportAmendment, &issuer.id);
    for filing in applicable {
        let matches: Vec<_> = amendment_payloads
            .iter()
            .copied()
            .filter(|payload| {
                index.successful_attribution(
                    &Dataset::AnnualReportAmendment,
                    &issuer.id,
                    &payload.hash,
                    &payload.source,
                ) && archive_source_matches(&payload.source, cik, filing)
            })
            .collect();
        if matches.len() != 1 {
            return Err(Error::NotFound(format!(
                "indexed annual amendment {} body is missing or not uniquely attributed",
                filing.accession
            )));
        }
        let Some(payload) = matches.first().copied() else {
            return Err(Error::Integrity(
                "annual amendment payload binding disappeared".into(),
            ));
        };
        amendments.push(AnnualReportAmendmentEvidence {
            reference: format!(
                "{}/{} ({} filed {}; report period {})",
                filing.accession, filing.primary_document, filing.form, filing.filing_date, period
            ),
            filing_date: filing.filing_date.clone(),
            hash: payload.hash.clone(),
            html: store.payload_bytes(&payload.hash)?,
            chronology_ambiguous,
        });
    }
    Ok(amendments)
}

fn annual_filing_for_source<'a>(
    source: &str,
    filings: &'a [FilingEvidence],
    cik: Option<&str>,
) -> Option<&'a FilingEvidence> {
    let cik = cik?;
    filings.iter().find(|filing| {
        annual_form_base(&filing.form).is_some() && archive_source_matches(source, cik, filing)
    })
}

fn annual_form_base(form: &str) -> Option<&str> {
    match form {
        "10-K" | "10-K/A" => Some("10-K"),
        "20-F" | "20-F/A" => Some("20-F"),
        "40-F" | "40-F/A" => Some("40-F"),
        _ => None,
    }
}

fn archive_source_matches(source: &str, cik: &str, filing: &FilingEvidence) -> bool {
    let cik_path = cik.trim_start_matches('0');
    let accession = filing.accession.replace('-', "");
    if cik_path.is_empty() {
        return false;
    }
    let components: Vec<&str> = source.split('/').collect();
    components.windows(4).any(|window| {
        window.first() == Some(&"data")
            && window.get(1) == Some(&cik_path)
            && window.get(2) == Some(&accession.as_str())
            && window.get(3) == Some(&filing.primary_document.as_str())
    })
}

fn extraction_groups(registry: &QuestionRegistry) -> Vec<(String, Vec<u8>)> {
    let mut groups = Vec::new();
    let light: BTreeSet<u8> = registry
        .stage_questions("light")
        .into_iter()
        .filter(|question| question.answer_required)
        .map(|question| question.filter)
        .collect();
    if !light.is_empty() {
        groups.push(("light".into(), light.into_iter().collect()));
    }
    for filters in [vec![1, 2], vec![3], vec![5], vec![6]] {
        if filters.iter().any(|filter| {
            registry
                .stage_questions("deep")
                .iter()
                .any(|question| question.answer_required && question.filter == *filter)
        }) {
            groups.push(("deep".into(), filters));
        }
    }
    groups
}
fn required_document_sources(
    registry: &QuestionRegistry,
    stage: &str,
    filters: &[u8],
) -> Vec<String> {
    let scope: BTreeSet<u8> = filters.iter().copied().collect();
    let mut sources: BTreeSet<String> = registry
        .stage_questions(stage)
        .into_iter()
        .filter(|q| q.answer_required && scope.contains(&q.filter))
        .filter(|q| ["annual_report", "proxy", "web"].contains(&q.source.as_str()))
        .map(|q| q.source.clone())
        .collect();
    let ordered = ["annual_report", "proxy", "web"];
    ordered
        .iter()
        .filter(|source| sources.remove(**source))
        .map(|source| (*source).to_string())
        .collect()
}
fn extraction_target() -> Decimal {
    Decimal::from(95)
        .checked_div(Decimal::from(100))
        .unwrap_or(Decimal::ONE)
}
fn load_snapshot_policy(store: &Store, data: &Snapshot) -> Result<Policy> {
    let reference = data
        .payloads
        .iter()
        .find(|payload| {
            payload.dataset == Dataset::Policy
                && payload.subject.is_none()
                && payload.hash == data.policy_hash
        })
        .ok_or_else(|| Error::Integrity("snapshot policy payload is missing".into()))?;
    let bytes = store.payload_bytes(&reference.hash)?;
    if sha256(&bytes) != data.policy_hash {
        return Err(Error::Integrity("snapshot policy hash mismatch".into()));
    }
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| Error::Invalid("snapshot policy must be UTF-8".into()))?;
    let policy: Policy = toml::from_str(text)?;
    policy.validate()?;
    Ok(policy)
}
fn is_annual_filing(filing: &FilingEvidence) -> bool {
    matches!(
        filing.form.as_str(),
        "10-K" | "20-F" | "40-F" | "10-K/A" | "20-F/A" | "40-F/A"
    )
}
fn failure_code(error: &Error) -> String {
    match error {
        Error::NotFound(_) => "source_or_section_missing",
        Error::Integrity(_) => "source_hash_mismatch",
        Error::Limit(_) => "extraction_limit",
        Error::Invalid(_) => "invalid_source_or_pack",
        _ => "extraction_error",
    }
    .into()
}

fn diagnose_source_extraction(
    source: &str,
    bytes: Option<&[u8]>,
    indexed: bool,
    expected_hash: Option<&str>,
    stage: &str,
    filters: &[u8],
    budget: usize,
) -> Result<Vec<EvidenceSection>> {
    if !indexed {
        return Err(Error::NotFound(format!(
            "{source} payload has no indexed filing accession"
        )));
    }
    let bytes =
        bytes.ok_or_else(|| Error::NotFound(format!("{source} payload missing for pack scope")))?;
    if expected_hash.is_some_and(|expected| sha256(bytes) != expected) {
        return Err(Error::Integrity(format!(
            "{source} report hash does not match pack filing hash"
        )));
    }
    let html = std::str::from_utf8(bytes)
        .map_err(|_| Error::Invalid(format!("{source} text is not UTF-8")))?;
    let scope = filters.iter().copied().collect::<BTreeSet<_>>();
    extract_source_sections_for_engine(stage, &scope, source, html, budget, true)
}

fn check_references(
    store: &Store,
    data: &Snapshot,
    path: &Path,
    tolerance: Decimal,
    index: &SnapshotIndex<'_>,
) -> Result<(Vec<ReferenceEntryResult>, Option<String>)> {
    let bytes = read_reference_file(path)?;
    let reference_set_hash = sha256(&bytes);
    let set: ReferenceSet = serde_json::from_slice(&bytes)?;
    validate_reference_set(&set)?;
    let mut results = Vec::new();
    for entry in &set.entries {
        let mut result = ReferenceEntryResult {
            role: entry.role.clone(),
            ticker: entry.ticker.clone(),
            issuer_id: entry.issuer_id.clone(),
            accession: entry.accession.clone(),
            source_url: entry.source_url.clone(),
            source_payload_hash: entry.source_payload_hash.clone(),
            period_end: entry.period_end.clone(),
            attested_by: entry.attested_by.clone(),
            findings: Vec::new(),
            passed: true,
        };
        let Some(security) = data.securities.iter().find(|security| {
            security.ticker == entry.ticker && security.issuer_id == entry.issuer_id
        }) else {
            result.passed = false;
            result
                .findings
                .push(reference_failure(entry, "security is absent from snapshot"));
            results.push(result);
            continue;
        };
        let _ = security;
        let Some(issuer) = index.issuers_by_id.get(entry.issuer_id.as_str()).copied() else {
            result.passed = false;
            result
                .findings
                .push(reference_failure(entry, "issuer is absent from snapshot"));
            results.push(result);
            continue;
        };
        let indexed_filing = issuer.filings.iter().find(|filing| {
            is_annual_filing(filing)
                && filing.accession == entry.accession
                && filing.report_date.as_deref() == Some(entry.period_end.as_str())
        });
        let Some(indexed_filing) = indexed_filing else {
            result.passed = false;
            result.findings.push(reference_failure(
                entry,
                "cited accession is not an indexed annual report for the attested period",
            ));
            results.push(result);
            continue;
        };
        if !source_url_matches_indexed_primary(
            &entry.source_url,
            issuer.cik.as_deref(),
            &entry.accession,
            &indexed_filing.primary_document,
        ) {
            result.passed = false;
            result.findings.push(reference_failure(
                entry,
                "source URL does not match issuer CIK and indexed accession",
            ));
            results.push(result);
            continue;
        }
        let source = index
            .payloads(&Dataset::SecCompanyFacts, &entry.issuer_id)
            .iter()
            .copied()
            .find(|payload| {
                payload.hash == entry.source_payload_hash
                    && index.successful_attribution(
                        &Dataset::SecCompanyFacts,
                        &entry.issuer_id,
                        &payload.hash,
                        &payload.source,
                    )
            });
        let Some(source) = source else {
            result.passed = false;
            result.findings.push(reference_failure(
                entry,
                "attested SEC companyfacts payload is absent from this snapshot",
            ));
            results.push(result);
            continue;
        };
        let payload = store.payload_bytes(&source.hash)?;
        let reconciliation = reconcile_companyfacts_for_accession_period(
            issuer,
            &payload,
            &data.as_of,
            tolerance,
            &entry.accession,
            &entry.period_end,
        )?;
        let annual = issuer
            .annuals
            .iter()
            .find(|record| record.period_end == entry.period_end);
        let mut findings = Vec::new();
        for check in &entry.checks {
            let feed = annual
                .and_then(|record| record.fields.get(&check.field))
                .and_then(Observation::amount);
            let finding = reconciliation
                .findings
                .iter()
                .find(|finding| finding.field == check.field);
            let reconciliation_mismatch = finding.is_some_and(|finding| {
                matches!(&finding.status, ReconciliationStatus::Mismatch { .. })
            });
            let filing = match finding.map(|finding| &finding.status) {
                Some(
                    ReconciliationStatus::Checked { filing, .. }
                    | ReconciliationStatus::Mismatch { filing, .. },
                ) => Some(*filing),
                _ => None,
            };
            let unit_match=annual.and_then(|record|record.fields.get(&check.field)).is_some_and(|observation|matches!(observation,Observation::Value{provenance,..} if provenance.unit==check.unit));
            let period_match =
                reconciliation.period_end.as_deref() == Some(entry.period_end.as_str());
            let passed = reference_amounts_passed(
                reconciliation_mismatch,
                unit_match,
                period_match,
                filing,
                feed,
                check.expected,
                tolerance,
            );
            let detail = if !unit_match {
                "feed unit does not match attested unit"
            } else if !period_match {
                "reconciled filing period does not match reference period"
            } else if reconciliation_mismatch {
                "SEC and feed reconciliation is mismatched"
            } else if filing.is_none() {
                "SEC companyfacts field is missing or not comparable"
            } else if !passed {
                "SEC or feed amount differs from independent reference beyond tolerance"
            } else {
                "SEC and feed amounts match independent reference within tolerance"
            };
            findings.push(ReferenceFinding {
                field: check.field.clone(),
                period_end: entry.period_end.clone(),
                expected: check.expected,
                filing,
                feed,
                passed,
                detail: detail.into(),
            });
        }
        result.passed = findings.iter().all(|finding| finding.passed);
        result.findings = findings;
        results.push(result);
    }
    Ok((results, Some(reference_set_hash)))
}

fn source_url_matches_indexed_primary(
    source_url: &str,
    cik: Option<&str>,
    accession: &str,
    primary_document: &str,
) -> bool {
    let cik_component = cik
        .map(|value| value.trim_start_matches('0'))
        .filter(|value| !value.is_empty())
        .unwrap_or("0");
    let accession_component = accession.replace('-', "");
    let expected = format!(
        "https://www.sec.gov/Archives/edgar/data/{cik_component}/{accession_component}/{primary_document}"
    );
    source_url == expected
}

fn reference_amounts_passed(
    reconciliation_mismatch: bool,
    unit_match: bool,
    period_match: bool,
    filing: Option<Decimal>,
    feed: Option<Decimal>,
    expected: Decimal,
    tolerance: Decimal,
) -> bool {
    !reconciliation_mismatch
        && unit_match
        && period_match
        && close_enough(filing, expected, tolerance)
        && close_enough(feed, expected, tolerance)
}

#[cfg(test)]
mod reference_binding_tests {
    use super::{reference_amounts_passed, source_url_matches_indexed_primary};
    use rust_decimal::Decimal;

    #[test]
    fn reference_url_must_bind_to_exact_primary_document() {
        let canonical =
            "https://www.sec.gov/Archives/edgar/data/1234/000000000125000001/annual.htm";
        assert!(source_url_matches_indexed_primary(
            canonical,
            Some("0000001234"),
            "0000000001-25-000001",
            "annual.htm"
        ));
        for sibling in [
            "https://www.sec.gov/Archives/edgar/data/1234/000000000125000001/exhibit.htm",
            "https://www.sec.gov/Archives/edgar/data/1234/000000000125000001/annual.htm?download=1",
            "https://www.sec.gov/Archives/edgar/data/1234/000000000125000001/annual.htm/extra",
            "https://www.sec.gov/Archives/edgar/data/12345/000000000125000001/annual.htm",
        ] {
            assert!(!source_url_matches_indexed_primary(
                sibling,
                Some("0000001234"),
                "0000000001-25-000001",
                "annual.htm"
            ));
        }
    }

    #[test]
    fn mismatch_cannot_pass_reference_even_when_both_sides_are_near_expected() {
        let expected = Decimal::from(100);
        let tolerance = Decimal::new(1, 2);
        assert!(!reference_amounts_passed(
            true,
            true,
            true,
            Some(Decimal::from(99)),
            Some(Decimal::from(101)),
            expected,
            tolerance,
        ));
        assert!(reference_amounts_passed(
            false,
            true,
            true,
            Some(expected),
            Some(expected),
            expected,
            tolerance,
        ));
    }
}

fn close_enough(observed: Option<Decimal>, expected: Decimal, tolerance: Decimal) -> bool {
    observed.is_some_and(|value| {
        let difference = value.checked_sub(expected).unwrap_or(Decimal::MAX).abs();
        let scale = expected.abs();
        let allowed = if scale == Decimal::ZERO {
            Decimal::ZERO
        } else {
            scale.checked_mul(tolerance).unwrap_or(Decimal::MAX)
        };
        difference <= allowed
    })
}
fn reference_failure(entry: &ReferenceAttestation, detail: &str) -> ReferenceFinding {
    ReferenceFinding {
        field: "reference".into(),
        period_end: entry.period_end.clone(),
        expected: Decimal::ZERO,
        filing: None,
        feed: None,
        passed: false,
        detail: detail.into(),
    }
}
fn read_reference_file(path: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_REFERENCE_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).map_err(|_| Error::Limit("reference file length".into()))?
        > MAX_REFERENCE_BYTES
    {
        return Err(Error::Limit("reference file exceeds 2 MiB".into()));
    }
    Ok(bytes)
}
pub fn validate_reference_set(set: &ReferenceSet) -> Result<()> {
    if set.version != 1 || set.entries.len() != MAX_REFERENCE_ENTRIES {
        return Err(Error::Invalid(
            "reference set must contain exactly ten entries at schema version 1".into(),
        ));
    }
    let roles: BTreeSet<&str> = set
        .entries
        .iter()
        .map(|entry| entry.role.as_str())
        .collect();
    if roles.len() != ROLES.len() || ROLES.iter().any(|role| !roles.contains(role)) {
        return Err(Error::Invalid(
            "reference set does not cover all ten awkward-company roles".into(),
        ));
    }
    let mut tickers = BTreeSet::new();
    let mut issuer_ids = BTreeSet::new();
    let mut check_count = 0usize;
    for entry in &set.entries {
        validate_hash(&entry.source_payload_hash)?;
        validate_date(&entry.period_end)?;
        if entry.ticker.trim().is_empty()
            || entry.issuer_id.trim().is_empty()
            || entry.accession.trim().is_empty()
            || entry.attested_by.trim().is_empty()
            || !entry
                .source_url
                .starts_with("https://www.sec.gov/Archives/edgar/data/")
            || !tickers.insert(entry.ticker.as_str())
            || !issuer_ids.insert(entry.issuer_id.as_str())
            || entry.checks.len() != REFERENCE_FIELDS.len()
        {
            return Err(Error::Invalid("reference entry requires a unique ticker, HTTPS source, accession, attestor, and checks".into()));
        }
        if !entry.source_url.contains(&entry.accession.replace('-', "")) {
            return Err(Error::Invalid(
                "reference URL does not bind to the cited accession".into(),
            ));
        }
        let fields: BTreeSet<&str> = entry
            .checks
            .iter()
            .map(|check| check.field.as_str())
            .collect();
        if fields.len() != REFERENCE_FIELDS.len()
            || REFERENCE_FIELDS.iter().any(|field| !fields.contains(field))
        {
            return Err(Error::Invalid(
                "each reference must include each of the six required fields exactly once".into(),
            ));
        }
        for check in &entry.checks {
            if check.unit.trim().is_empty() {
                return Err(Error::Invalid(
                    "reference check has an unsupported field or missing unit".into(),
                ));
            }
            check_count = check_count.saturating_add(1);
        }
    }
    if check_count > MAX_REFERENCE_CHECKS {
        return Err(Error::Limit("reference checks exceed 60".into()));
    }
    Ok(())
}
fn roles_complete(entries: &[ReferenceEntryResult]) -> bool {
    let roles: BTreeSet<&str> = entries.iter().map(|entry| entry.role.as_str()).collect();
    roles.len() == ROLES.len()
        && ROLES.iter().all(|role| roles.contains(role))
        && entries.len() == ROLES.len()
}

#[cfg(test)]
mod extraction_diagnostic_tests {
    use super::{archive_source_matches, diagnose_source_extraction};
    use crate::error::Error;
    use crate::model::FilingEvidence;

    #[test]
    fn annual_success_does_not_mask_headingless_proxy_failure() {
        let annual = b"<html><h2>Management</h2><p>Annual body evidence.</p></html>";
        let proxy = b"<html><p>Headingless proxy body.</p></html>";
        let annual_result = diagnose_source_extraction(
            "annual_report",
            Some(annual),
            true,
            Some(&crate::model::sha256(annual)),
            "deep",
            &[3],
            4096,
        );
        let proxy_result =
            diagnose_source_extraction("proxy", Some(proxy), true, None, "deep", &[3], 4096);
        assert!(annual_result.is_ok(), "{annual_result:?}");
        assert!(matches!(proxy_result, Err(Error::NotFound(_))));
    }

    #[test]
    fn filter6_proxy_diagnostic_uses_the_same_substantive_gate_as_pack_assembly() {
        let irrelevant = b"<html><h2>Human Capital Management and Compensation Committee</h2><p>The committee reviews named executive officer compensation arrangements and incentive awards.</p></html>";
        let substantive = b"<html><h2>CEO and Senior Leadership Succession Planning</h2><p>The board reviews CEO and senior executive succession plans and develops internal candidates to support leadership transition. The process identifies potential successors and discusses development plans with management throughout the year.</p></html>";
        let rejected =
            diagnose_source_extraction("proxy", Some(irrelevant), true, None, "deep", &[6], 4096);
        let accepted =
            diagnose_source_extraction("proxy", Some(substantive), true, None, "deep", &[6], 4096);
        assert!(matches!(rejected, Err(Error::NotFound(_))));
        assert!(accepted.is_ok());
    }

    #[test]
    fn annual_source_binding_requires_cik_accession_and_primary_document() {
        let filing = FilingEvidence {
            form: "10-K".into(),
            accession: "0000000001-26-000001".into(),
            filing_date: "2026-02-01".into(),
            report_date: Some("2025-12-31".into()),
            primary_document: "annual.htm".into(),
            items: None,
            amended_annual: false,
            non_reliance: false,
        };
        assert!(archive_source_matches(
            "sec/Archives/edgar/data/1/000000000126000001/annual.htm",
            "0000000001",
            &filing
        ));
        assert!(!archive_source_matches(
            "sec/Archives/edgar/data/2/000000000126000001/annual.htm",
            "0000000001",
            &filing
        ));
        assert!(!archive_source_matches(
            "sec/Archives/edgar/data/1/000000000126000002/annual.htm",
            "0000000001",
            &filing
        ));
        assert!(!archive_source_matches(
            "sec/Archives/edgar/data/1/000000000126000001/other.htm",
            "0000000001",
            &filing
        ));
    }
}
