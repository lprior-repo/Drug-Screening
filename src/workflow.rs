//! Offline command wiring. Frozen input references are resolved again on replay.
mod cards;
mod engine;

use super::{Action, Command, ExportFormat, Part, Target, emit, write_export};
use screener::{
    ENGINE_VERSION,
    archive::{Archive, ArtifactKind, ArtifactRef},
    decision::{self, RunResult},
    error::{Error, Result},
    model::{self, Dataset, Issuer, Snapshot},
    policy::Policy,
    research::{AnswerFile, EvidencePack, QuestionRegistry},
    store::Store,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::Read,
    path::Path,
};

const LEGACY_ENGINE_VERSION: &str = "0.2.0";
const PREVIOUS_ENGINE_VERSION: &str = "0.2.1";
const VERSION_022_ENGINE_VERSION: &str = "0.2.2";
const VERSION_023_ENGINE_VERSION: &str = "0.2.3";
const VERSION_024_ENGINE_VERSION: &str = "0.2.4";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ReplayEngine {
    Legacy,
    Previous,
    Version022,
    Version023,
    Current,
}

fn replay_engine(version: &str) -> Result<ReplayEngine> {
    match version {
        LEGACY_ENGINE_VERSION => Ok(ReplayEngine::Legacy),
        PREVIOUS_ENGINE_VERSION => Ok(ReplayEngine::Previous),
        VERSION_022_ENGINE_VERSION => Ok(ReplayEngine::Version022),
        VERSION_023_ENGINE_VERSION => Ok(ReplayEngine::Version023),
        VERSION_024_ENGINE_VERSION => Ok(ReplayEngine::Current),
        ENGINE_VERSION => Ok(ReplayEngine::Current),
        _ => Err(Error::Invalid(format!(
            "run requires binary version {version}"
        ))),
    }
}

#[derive(Serialize, Deserialize)]
struct Frozen {
    engine: String,
    snapshot: String,
    policy: String,
    registry: String,
    cycle_note: Option<String>,
    cycle_answers: BTreeMap<String, String>,
    answers: Vec<ArtifactRef>,
    owners: Vec<ArtifactRef>,
    extraction: Vec<ArtifactRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    filter4: Option<FrozenFilter4>,
}

#[derive(Serialize, Deserialize)]
struct FrozenFilter4 {
    context: Option<screener::filter4::F4Context>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prior: Option<ArtifactRef>,
}
#[derive(Serialize, Deserialize)]
struct Saved {
    inputs: Frozen,
    result: RunResult,
}
#[derive(Serialize, Deserialize)]
struct RegisteredPack {
    snapshot: String,
    stamp: String,
    part: Part,
    audit: bool,
    pack: EvidencePack,
}
#[derive(Serialize, Deserialize)]
struct Accepted {
    registered: ArtifactRef,
    answer: AnswerFile,
}
#[derive(Serialize, Deserialize)]
struct OwnerEntry {
    issuer: String,
    question: String,
    answer: String,
}

fn text_file(path: &Path, max: u64) -> Result<String> {
    let mut out = Vec::new();
    File::open(path)?
        .take(max.saturating_add(1))
        .read_to_end(&mut out)?;
    if u64::try_from(out.len()).map_err(|_| Error::Limit("input length".into()))? > max {
        return Err(Error::Limit(format!("file exceeds {max} bytes")));
    }
    String::from_utf8(out).map_err(|_| Error::Invalid("expected a UTF-8 input file".into()))
}

fn owner_text(value: &str) -> Result<()> {
    if value.trim().is_empty()
        || value.len() > 4000
        || value.chars().any(char::is_control)
        || value.split_whitespace().count() > screener::research::MAX_ANSWER_WORDS
    {
        return Err(Error::Invalid(format!(
            "owner text must be one nonempty line of at most {} words and 4000 bytes",
            screener::research::MAX_ANSWER_WORDS
        )));
    }
    Ok(())
}

fn issuer<'a>(data: &'a Snapshot, ticker: &str) -> Result<&'a Issuer> {
    let sec = data
        .securities
        .iter()
        .find(|s| s.ticker == ticker)
        .ok_or_else(|| Error::NotFound(format!("security {ticker}")))?;
    data.issuers
        .iter()
        .find(|i| i.id == sec.issuer_id)
        .ok_or_else(|| Error::Integrity("missing issuer".into()))
}
type SuccessfulAttempts<'a> = BTreeMap<Dataset, BTreeMap<&'a str, Vec<(&'a str, &'a str)>>>;
type AmendmentAttempts<'a> = BTreeMap<&'a str, Vec<&'a model::FetchAttempt>>;

struct SnapshotIndex<'a> {
    securities_by_ticker: BTreeMap<&'a str, &'a model::Security>,
    issuers_by_id: BTreeMap<&'a str, &'a Issuer>,
    payloads_by_key: BTreeMap<Dataset, BTreeMap<&'a str, Vec<&'a model::PayloadRef>>>,
    successful_attempts: SuccessfulAttempts<'a>,
    amendment_attempts: AmendmentAttempts<'a>,
    blocking_gaps: BTreeMap<Dataset, BTreeSet<&'a str>>,
    unresolved_annual_gaps: BTreeMap<&'a str, Vec<&'a model::Gap>>,
}

impl<'a> SnapshotIndex<'a> {
    fn new(data: &'a Snapshot) -> Self {
        let mut securities_by_ticker = BTreeMap::new();
        for security in &data.securities {
            securities_by_ticker
                .entry(security.ticker.as_str())
                .or_insert(security);
        }
        let mut issuers_by_id = BTreeMap::new();
        for issuer in &data.issuers {
            issuers_by_id.entry(issuer.id.as_str()).or_insert(issuer);
        }
        let mut payloads_by_key: BTreeMap<Dataset, BTreeMap<&'a str, Vec<&'a model::PayloadRef>>> =
            BTreeMap::new();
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
        let mut successful_attempts = SuccessfulAttempts::new();
        let mut amendment_attempts = AmendmentAttempts::new();
        for attempt in &data.attempts {
            if let Some(subject) = attempt.subject.as_deref() {
                if attempt.state == model::AttemptState::Success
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
                    amendment_attempts.entry(subject).or_default().push(attempt);
                }
            }
        }
        let mut blocking_gaps: BTreeMap<Dataset, BTreeSet<&'a str>> = BTreeMap::new();
        let mut unresolved_annual_gaps: BTreeMap<&'a str, Vec<&'a model::Gap>> = BTreeMap::new();
        for gap in &data.gaps {
            if let Some(subject) = gap.subject.as_deref() {
                if matches!(
                    gap.code.as_str(),
                    "parse_error" | "issuer_identity_conflict" | "entitlement_or_provider_error"
                ) {
                    blocking_gaps
                        .entry(gap.dataset.clone())
                        .or_default()
                        .insert(subject);
                }
                if gap.dataset == Dataset::SecSubmissions
                    && gap.code == "annual_filing_period_unresolved"
                {
                    unresolved_annual_gaps.entry(subject).or_default().push(gap);
                }
            }
        }
        Self {
            securities_by_ticker,
            issuers_by_id,
            payloads_by_key,
            successful_attempts,
            amendment_attempts,
            blocking_gaps,
            unresolved_annual_gaps,
        }
    }

    fn issuer(&self, ticker: &str) -> Result<&'a Issuer> {
        let sec = self
            .securities_by_ticker
            .get(ticker)
            .copied()
            .ok_or_else(|| Error::NotFound(format!("security {ticker}")))?;
        self.issuers_by_id
            .get(sec.issuer_id.as_str())
            .copied()
            .ok_or_else(|| Error::Integrity("missing issuer".into()))
    }

    fn attachment(&self, dataset: &Dataset, issuer_id: &str) -> Option<&'a model::PayloadRef> {
        if self
            .blocking_gaps
            .get(dataset)
            .is_some_and(|subjects| subjects.contains(issuer_id))
        {
            return None;
        }
        let valid_attempts = self
            .successful_attempts
            .get(dataset)
            .and_then(|by_subject| by_subject.get(issuer_id))?;
        self.payloads_by_key
            .get(dataset)
            .and_then(|by_subject| by_subject.get(issuer_id))?
            .iter()
            .copied()
            .filter(|payload| {
                valid_attempts.iter().any(|(attempt_hash, attempt_source)| {
                    *attempt_hash == payload.hash.as_str()
                        && *attempt_source == payload.source.as_str()
                })
            })
            .max_by(|left, right| left.retrieved_at.cmp(&right.retrieved_at))
    }

    fn filing(&self, data: &Snapshot, issuer: &Issuer) -> Result<String> {
        let docs: Vec<_> = [Dataset::AnnualReport, Dataset::Proxy]
            .iter()
            .filter_map(|d| self.attachment(d, &issuer.id))
            .map(|r| (&r.dataset, &r.hash))
            .collect();
        let events: Vec<_> = issuer
            .filings
            .iter()
            .filter(|f| {
                f.amended_annual
                    || f.non_reliance
                    || matches!(f.form.as_str(), "10-K" | "20-F" | "40-F" | "DEF 14A")
            })
            .collect();
        let incomplete_boundary = (issuer.filing_history_complete == Some(false))
            .then_some((&data.as_of, &data.captured_at));
        let amendment_attempts: Vec<_> = self
            .amendment_attempts
            .get(issuer.id.as_str())
            .map(|attempts| {
                attempts
                    .iter()
                    .map(|attempt| (&attempt.source, &attempt.state, &attempt.payload_hash))
                    .collect()
            })
            .unwrap_or_default();
        let unresolved_annual: Vec<_> = self
            .unresolved_annual_gaps
            .get(issuer.id.as_str())
            .map(|gaps| gaps.iter().map(|gap| (&gap.code, &gap.detail)).collect())
            .unwrap_or_default();
        let bytes = if amendment_attempts.is_empty() && unresolved_annual.is_empty() {
            serde_json::to_vec(&(&issuer.id, docs, events, incomplete_boundary))?
        } else {
            serde_json::to_vec(&(
                "filing-stamp-with-annual-context-v1",
                &issuer.id,
                docs,
                events,
                amendment_attempts,
                unresolved_annual,
                incomplete_boundary,
            ))?
        };
        Ok(model::sha256(&bytes))
    }
}

fn attachment<'a>(
    data: &'a Snapshot,
    dataset: &Dataset,
    issuer: &str,
) -> Option<&'a model::PayloadRef> {
    if data.gaps.iter().any(|g| {
        g.subject.as_deref() == Some(issuer)
            && &g.dataset == dataset
            && matches!(
                g.code.as_str(),
                "parse_error" | "issuer_identity_conflict" | "entitlement_or_provider_error"
            )
    }) {
        return None;
    }
    data.payloads
        .iter()
        .filter(|p| {
            &p.dataset == dataset
                && p.subject.as_deref() == Some(issuer)
                && data.attempts.iter().any(|a| {
                    &a.dataset == dataset
                        && a.subject.as_deref() == Some(issuer)
                        && a.state == model::AttemptState::Success
                        && a.source == p.source
                        && a.payload_hash.as_deref() == Some(p.hash.as_str())
                })
        })
        .max_by(|left, right| left.retrieved_at.cmp(&right.retrieved_at))
}

fn successful_attachments<'a>(
    data: &'a Snapshot,
    dataset: &Dataset,
    issuer: &str,
) -> Vec<&'a model::PayloadRef> {
    let mut attachments: Vec<&model::PayloadRef> = data
        .attempts
        .iter()
        .filter(|attempt| {
            &attempt.dataset == dataset
                && attempt.subject.as_deref() == Some(issuer)
                && attempt.state == model::AttemptState::Success
        })
        .filter_map(|attempt| {
            let hash = attempt.payload_hash.as_deref()?;
            data.payloads.iter().find(|payload| {
                &payload.dataset == dataset
                    && payload.subject.as_deref() == Some(issuer)
                    && payload.source == attempt.source
                    && payload.hash == hash
            })
        })
        .collect();
    attachments
        .sort_by(|left, right| (&left.source, &left.hash).cmp(&(&right.source, &right.hash)));
    attachments.dedup_by(|left, right| left.source == right.source && left.hash == right.hash);
    attachments
}

fn filing(data: &Snapshot, issuer: &Issuer) -> Result<String> {
    let docs: Vec<_> = [Dataset::AnnualReport, Dataset::Proxy]
        .iter()
        .filter_map(|d| attachment(data, d, &issuer.id))
        .map(|r| (&r.dataset, &r.hash))
        .collect();
    let events: Vec<_> = issuer
        .filings
        .iter()
        .filter(|f| {
            f.amended_annual
                || f.non_reliance
                || matches!(f.form.as_str(), "10-K" | "20-F" | "40-F" | "DEF 14A")
        })
        .collect();
    let incomplete_boundary =
        (issuer.filing_history_complete == Some(false)).then_some((&data.as_of, &data.captured_at));
    let amendment_attempts: Vec<_> = data
        .attempts
        .iter()
        .filter(|attempt| {
            attempt.dataset == Dataset::AnnualReportAmendment
                && attempt.subject.as_deref() == Some(issuer.id.as_str())
        })
        .map(|attempt| (&attempt.source, &attempt.state, &attempt.payload_hash))
        .collect();
    let unresolved_annual: Vec<_> = data
        .gaps
        .iter()
        .filter(|gap| {
            gap.subject.as_deref() == Some(issuer.id.as_str())
                && gap.dataset == Dataset::SecSubmissions
                && gap.code == "annual_filing_period_unresolved"
        })
        .map(|gap| (&gap.code, &gap.detail))
        .collect();
    let bytes = if amendment_attempts.is_empty() && unresolved_annual.is_empty() {
        serde_json::to_vec(&(&issuer.id, docs, events, incomplete_boundary))?
    } else {
        serde_json::to_vec(&(
            "filing-stamp-with-annual-context-v1",
            &issuer.id,
            docs,
            events,
            amendment_attempts,
            unresolved_annual,
            incomplete_boundary,
        ))?
    };
    Ok(model::sha256(&bytes))
}

fn get_run(a: &Archive, id: &str) -> Result<Saved> {
    let record: Saved = serde_json::from_slice(&a.get_by_hash(id)?)?;
    replay_engine(&record.inputs.engine)?;
    Ok(record)
}

#[cfg(test)]
mod amendment_stamp_tests {
    use super::filing;
    use screener::model::{
        AttemptState, Dataset, FetchAttempt, Gap, Issuer, Snapshot, SnapshotMode, Universe,
    };

    fn snapshot(attempts: Vec<FetchAttempt>, gaps: Vec<Gap>) -> (Snapshot, Issuer) {
        let issuer = Issuer {
            id: "issuer-1".into(),
            cik: Some("0000000001".into()),
            cik_provenance: None,
            name: "Example issuer".into(),
            sector: None,
            industry: None,
            annuals: Vec::new(),
            sec_annuals: Vec::new(),
            filings: Vec::new(),
            filing_history_complete: None,
        };
        let data = Snapshot {
            schema_version: 1,
            producer_version: "test".into(),
            as_of: "2026-12-03".into(),
            captured_at: "2026-12-03T12:00:00Z".into(),
            mode: SnapshotMode::Fixture,
            policy_hash: "a".repeat(64),
            financial_basis: None,
            derived_from_snapshot: None,
            universe: Universe {
                source: "synthetic".into(),
                membership_complete: false,
                cross_check: "synthetic".into(),
                etf_only: Vec::new(),
                feed_only: Vec::new(),
                sponsor_position_count: None,
                non_equity_positions: Vec::new(),
            },
            issuers: vec![issuer.clone()],
            securities: Vec::new(),
            macro_series: Vec::new(),
            payloads: Vec::new(),
            attempts,
            gaps,
        };
        (data, issuer)
    }

    #[test]
    fn failed_managed_amendment_attempt_changes_filing_stamp() {
        let (legacy, issuer) = snapshot(Vec::new(), Vec::new());
        let legacy_stamp = filing(&legacy, &issuer);
        assert!(legacy_stamp.is_ok());
        let Some(legacy_stamp) = legacy_stamp.ok() else {
            return;
        };
        let attempt = FetchAttempt {
            source: "sec/Archives/edgar/data/1/000000000126000001/amendment.htm".into(),
            dataset: Dataset::AnnualReportAmendment,
            subject: Some("issuer-1".into()),
            state: AttemptState::Failed,
            payload_hash: None,
            detail: "synthetic missing amendment".into(),
        };
        let (managed, issuer) = snapshot(vec![attempt], Vec::new());
        let managed_stamp = filing(&managed, &issuer);
        assert!(managed_stamp.is_ok());
        if let Ok(managed_stamp) = managed_stamp {
            assert_ne!(managed_stamp, legacy_stamp);
        }
        let (unresolved, issuer) = snapshot(
            Vec::new(),
            vec![Gap {
                subject: Some("issuer-1".into()),
                dataset: Dataset::SecSubmissions,
                code: "annual_filing_period_unresolved".into(),
                detail: "duplicate original".into(),
            }],
        );
        let unresolved_stamp = filing(&unresolved, &issuer);
        assert!(unresolved_stamp.is_ok());
        if let Ok(unresolved_stamp) = unresolved_stamp {
            assert_ne!(unresolved_stamp, legacy_stamp);
        }
    }
}

#[cfg(test)]
mod replay_engine_tests {
    use super::{ReplayEngine, replay_engine};
    use screener::ENGINE_VERSION;

    #[test]
    fn frozen_versions_keep_their_numeric_and_decision_routes() {
        assert_eq!(replay_engine("0.2.0").ok(), Some(ReplayEngine::Legacy));
        assert_eq!(replay_engine("0.2.1").ok(), Some(ReplayEngine::Previous));
        assert_eq!(replay_engine("0.2.2").ok(), Some(ReplayEngine::Version022));
        assert_eq!(replay_engine("0.2.3").ok(), Some(ReplayEngine::Version023));
        assert_eq!(replay_engine("0.2.4").ok(), Some(ReplayEngine::Current));
        assert_eq!(
            replay_engine(ENGINE_VERSION).ok(),
            Some(ReplayEngine::Current)
        );
        assert!(replay_engine("0.1.9").is_err());
    }
}

struct RunOptions<'a> {
    id: &'a str,
    policy_path: Option<&'a Path>,
    registry_path: &'a Path,
    framework: Option<&'a Path>,
    note: Option<String>,
    cycle_path: Option<&'a Path>,
    f4_context: Option<&'a Path>,
}
fn freeze(root: &Path, store: &Store, options: RunOptions<'_>) -> Result<()> {
    let RunOptions {
        id,
        policy_path,
        registry_path,
        framework,
        note,
        cycle_path,
        f4_context,
    } = options;
    let snap = store.verify(id)?;
    let policy = match policy_path {
        Some(p) => text_file(p, 256 * 1024)?,
        None => String::from_utf8(store.payload_bytes(&snap.policy_hash)?)
            .map_err(|_| Error::Integrity("policy must be UTF-8".into()))?,
    };
    let registry = text_file(registry_path, 1024 * 1024)?;
    let f4_context = f4_context
        .map(|path| -> Result<screener::filter4::F4Context> {
            Ok(serde_json::from_slice(&super::read_bounded(path)?)?)
        })
        .transpose()?;
    let run_revised_filter4 = f4_context.is_some() || snap.mode == model::SnapshotMode::Live;
    let reg = if let Some(path) = framework {
        QuestionRegistry::from_toml_with_framework(&registry, &text_file(path, 1024 * 1024)?)?
    } else {
        QuestionRegistry::load(registry_path)?
    };
    let cycle_answers: BTreeMap<String, String> = match cycle_path {
        Some(path) => serde_json::from_str(&text_file(path, 256 * 1024)?)?,
        None => BTreeMap::new(),
    };
    for (id, text) in &cycle_answers {
        if !reg
            .questions
            .iter()
            .any(|q| q.id == *id && q.run_level && q.answer_required)
        {
            return Err(Error::Invalid(format!("unknown run-level question {id}")));
        }
        owner_text(text)?;
    }
    if let Some(value) = &note {
        owner_text(value)?;
    }
    let mut archive = Archive::open(root)?;
    let filter4 = if run_revised_filter4 {
        let policy_hash = model::sha256(policy.as_bytes());
        let prior = super::previous_week(&root.join("weekly"), &snap.as_of, &policy_hash)?
            .map(|prior| {
                if store.verify_manifest(&prior.snapshot_id)?.as_of != prior.as_of {
                    return Err(Error::Integrity(
                        "prior Filter 4 date differs from its archived snapshot".into(),
                    ));
                }
                archive.put(
                    ArtifactKind::Note,
                    &format!("f4/prior/{}", prior.snapshot_id),
                    Some(&prior.snapshot_id),
                    &serde_json::to_vec(&prior)?,
                )
            })
            .transpose()?;
        Some(FrozenFilter4 {
            context: f4_context,
            prior,
        })
    } else {
        None
    };
    let mut answers = Vec::new();
    let mut owners = Vec::new();
    let registry_hash = reg.canonical_hash()?;
    let index = SnapshotIndex::new(&snap);
    for iss in &snap.issuers {
        let stamp = index.filing(&snap, iss)?;
        answers.extend(
            archive.current_prefix(ArtifactKind::Answer, &format!("{registry_hash}/{stamp}/"))?,
        );
        owners.extend(archive.current_prefix(ArtifactKind::Note, &format!("owner/{stamp}/"))?);
    }
    let extraction = archive.current_prefix(
        ArtifactKind::Note,
        &format!("extraction/{id}/{registry_hash}/"),
    )?;
    let inputs = Frozen {
        engine: ENGINE_VERSION.into(),
        snapshot: id.into(),
        policy,
        registry,
        cycle_note: note,
        cycle_answers,
        answers,
        owners,
        extraction,
        filter4,
    };
    let result = engine::compute(store, &archive, &snap, &inputs)?;
    let previous = archive.current(ArtifactKind::Run, "reports")?;
    let saved = Saved { inputs, result };
    let bytes = serde_json::to_vec(&saved)?;
    let receipt = archive.put_and_select(ArtifactKind::Run, "reports", Some(id), &bytes)?;
    let changes = match previous {
        Some(reference) => {
            Some(decision::diff(&get_run(&archive, &reference.hash)?.result, &saved.result).len())
        }
        None => None,
    };
    emit(&format!(
        "Run {}\n{}\nStatus changes since previous run: {}\n",
        receipt.hash,
        decision::summary(&saved.result)?,
        changes.map_or_else(|| "first run".into(), |n| n.to_string())
    ))
}

fn limited_rows<T: Serialize>(rows: &[T]) -> Result<()> {
    let shown: Vec<_> = rows
        .iter()
        .take(20)
        .map(serde_json::to_string)
        .collect::<std::result::Result<_, _>>()?;
    emit(&format!(
        "{} entries (showing {})\n{}\n",
        rows.len(),
        shown.len(),
        shown.join("\n")
    ))
}

pub(super) fn execute(root: &Path, store: &Store, cmd: Command) -> Result<()> {
    match cmd {
        Command::Run {
            snapshot,
            policy,
            registry,
            framework,
            cycle_note,
            cycle_answers,
            f4_context,
        } => freeze(
            root,
            store,
            RunOptions {
                id: &snapshot,
                policy_path: policy.as_deref(),
                registry_path: &registry,
                framework: framework.as_deref(),
                note: cycle_note,
                cycle_path: cycle_answers.as_deref(),
                f4_context: f4_context.as_deref(),
            },
        ),
        Command::Pack {
            run,
            ticker,
            part,
            audit,
            output,
            web_evidence,
        } => cards::pack(
            root,
            store,
            cards::PackRequest {
                id: &run,
                ticker: &ticker,
                part,
                audit,
                output: &output,
                web: web_evidence.as_deref(),
            },
        ),
        Command::Ingest { run, input } => cards::ingest(root, store, &run, &input),
        Command::Qualify {
            snapshot,
            registry,
            references,
            output,
        } => {
            let data = store.verify(&snapshot)?;
            let reg = QuestionRegistry::load(&registry)?;
            let result =
                screener::qualification::qualify(store, &data, &reg, references.as_deref())?;
            write_export(&output, &serde_json::to_vec_pretty(&result)?)?;
            emit(&format!(
                "Snapshot {snapshot} | {} members | extraction {}/{} | live qualification {}\n",
                result.universe_members,
                result.extraction_passed,
                result.extraction_attempts,
                result.live_filing_qualification_passed
            ))
        }
        Command::Owner {
            snapshot,
            ticker,
            question,
            answer,
            registry,
        } => {
            owner_text(&answer)?;
            owner_text(&question)?;
            let reg = QuestionRegistry::load(&registry)?;
            if !reg
                .questions
                .iter()
                .any(|q| q.id == question && q.owner && q.answer_required && !q.run_level)
            {
                return Err(Error::Invalid(format!(
                    "{question} is not a registered company-specific owner question"
                )));
            }
            let data = store.verify(&snapshot)?;
            let iss = issuer(&data, &ticker)?;
            let stamp = filing(&data, iss)?;
            let entry = OwnerEntry {
                issuer: iss.id.clone(),
                question: question.clone(),
                answer,
            };
            let key = format!("owner/{stamp}/{question}");
            let receipt = Archive::open(root)?.put_and_select(
                ArtifactKind::Note,
                &key,
                Some(&stamp),
                &serde_json::to_vec(&entry)?,
            )?;
            emit(&format!(
                "Owner evidence {} version {}\n",
                receipt.hash, receipt.version
            ))
        }
        Command::Decision {
            run,
            ticker,
            action,
            reason,
        } => log_decision(root, &run, &ticker, action, &reason),
        other => inspect(root, store, other),
    }
}

fn log_decision(root: &Path, run: &str, ticker: &str, action: Action, reason: &str) -> Result<()> {
    owner_text(reason)?;
    let mut archive = Archive::open(root)?;
    let saved = get_run(&archive, run)?;
    let company = saved
        .result
        .companies
        .iter()
        .find(|c| c.ticker == ticker)
        .ok_or_else(|| Error::NotFound(ticker.into()))?;
    if company.status != decision::Status::ReadyForDecision {
        return Err(Error::Invalid(
            "owner decision requires a ready security".into(),
        ));
    }
    if matches!(action, Action::Accept) {
        if saved.result.mode == model::SnapshotMode::Live && saved.inputs.filter4.is_none() {
            return Err(Error::Invalid(
                "freeze a new run with revised Filter 4 evidence before accepting a live security"
                    .into(),
            ));
        }
        let registry = QuestionRegistry::from_frozen_toml(&saved.inputs.registry)?;
        if registry.questions.iter().any(|q| {
            q.answer_required && q.run_level && !saved.inputs.cycle_answers.contains_key(&q.id)
        }) {
            return Err(Error::Invalid(
                "complete the run-level framework questions before accepting".into(),
            ));
        }
        let owners = engine::owners(&archive, &saved.inputs.owners)?;
        if registry.questions.iter().any(|q| {
            q.filter == 7
                && q.answer_required
                && q.owner
                && !q.run_level
                && !owners.contains_key(&(company.issuer_id.clone(), q.id.clone()))
        }) {
            return Err(Error::Invalid(
                "record your company-specific Filter 7 answers before accepting".into(),
            ));
        }
    }
    let bytes = serde_json::to_vec(
        &serde_json::json!({"run":run,"ticker":ticker,"action":action,"reason":reason}),
    )?;
    let r = archive.put_and_select(
        ArtifactKind::Decision,
        &format!("{run}/{ticker}"),
        Some(run),
        &bytes,
    )?;
    emit(&format!("Decision {} version {}\n", r.hash, r.version))
}

fn inspect(root: &Path, store: &Store, cmd: Command) -> Result<()> {
    let a = Archive::open_read_only(root)?;
    match cmd {
        Command::Replay {
            target: Target { run: Some(run), .. },
            output,
        } => {
            let saved = get_run(&a, &run)?;
            let snap = store.verify(&saved.inputs.snapshot)?;
            let result = match replay_engine(&saved.inputs.engine)? {
                ReplayEngine::Legacy => engine::compute_legacy(store, &a, &snap, &saved.inputs)?,
                ReplayEngine::Previous => {
                    engine::compute_previous(store, &a, &snap, &saved.inputs)?
                }
                ReplayEngine::Version022 => engine::compute_0_2_2(store, &a, &snap, &saved.inputs)?,
                ReplayEngine::Version023 => engine::compute_0_2_3(store, &a, &snap, &saved.inputs)?,
                ReplayEngine::Current => engine::compute(store, &a, &snap, &saved.inputs)?,
            };
            let out = decision::export_json(&result)?;
            if out != decision::export_json(&saved.result)? {
                return Err(Error::Integrity(
                    "recomputed results differ from saved run".into(),
                ));
            }
            write_export(&output, &out)?;
            emit(&format!(
                "Verified offline replay {run}\nResult SHA-256: {}\n",
                model::sha256(&out)
            ))
        }
        Command::Export {
            target: Target { run: Some(run), .. },
            output,
            format,
        } => {
            let s = get_run(&a, &run)?;
            let bytes = match format {
                ExportFormat::Json => decision::export_json(&s.result)?,
                ExportFormat::Csv => decision::export_csv(&s.result)?,
            };
            write_export(&output, &bytes)?;
            emit(&format!(
                "Exported {} securities\n",
                s.result.companies.len()
            ))
        }
        Command::Explain {
            target: Target { run: Some(run), .. },
            ticker,
            full,
        } => cards::explain(&a, &run, &ticker, full.as_deref()),
        Command::Coverage {
            target: Target { run: Some(run), .. },
        } => cards::coverage(&a, &run),
        Command::Queue { run } => {
            let s = get_run(&a, &run)?;
            let queue = decision::coverage_queue(&s.result);
            let mut seen = std::collections::BTreeSet::new();
            let rows: Vec<_> = queue
                .iter()
                .filter(|x| seen.insert(&x.issuer_id))
                .map(|x| (&x.ticker, &x.issuer_id, &x.status, &x.trigger))
                .collect();
            limited_rows(&rows)
        }
        Command::Context { run } => {
            let saved = get_run(&a, &run)?;
            let reg = QuestionRegistry::from_frozen_toml(&saved.inputs.registry)?;
            let rows: Vec<_> = reg
                .questions
                .iter()
                .filter(|q| q.run_level && q.answer_required)
                .map(|q| (&q.id, &q.text, saved.inputs.cycle_answers.get(&q.id)))
                .collect();
            limited_rows(&rows)
        }
        Command::Audit { run } => limited_rows(&get_run(&a, &run)?.result.audit),
        Command::NearMiss { run } => limited_rows(&get_run(&a, &run)?.result.near_misses),
        Command::Diff { from, to } => limited_rows(&decision::diff(
            &get_run(&a, &from)?.result,
            &get_run(&a, &to)?.result,
        )),
        _ => Err(Error::Invalid("specify exactly one snapshot or run".into())),
    }
}
