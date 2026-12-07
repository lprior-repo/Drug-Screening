#![forbid(unsafe_code)]
#![deny(unused_must_use)]
// Clap emits a large stack-frame `Subcommand` adapter for this complete CLI.
#![allow(clippy::large_unopt_stack_frames)]

use std::{
    fs::OpenOptions,
    io::{self, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

mod supplement;
mod workflow;

use clap::{Args, Parser, Subcommand, ValueEnum};
use screener::{
    ENGINE_VERSION,
    error::{Error, Result},
    model::{self, AttemptState, Dataset, FailedRefresh, FetchAttempt, Gap, RawPayload},
    policy, report,
    sources::{self, RefreshOptions, SecTextMode},
    store::Store,
};

#[derive(Debug, Parser)]
#[command(version, about = "Seven-filter S&P 500 research screener")]
struct Cli {
    #[arg(long, global = true, default_value = "data")]
    store: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Acquire provider data or synthetic fixture data and publish one immutable snapshot.
    Refresh {
        #[arg(long)]
        as_of: String,
        #[arg(long)]
        captured_at: Option<String>,
        #[arg(long, default_value = "policy.toml")]
        policy: PathBuf,
        #[arg(long)]
        fixture: Option<PathBuf>,
        #[arg(long)]
        etf_holdings: Option<PathBuf>,
        #[arg(long)]
        sec_text: bool,
        /// Capture the filing index only. Evidence packs require filing text.
        #[arg(long, conflicts_with = "sec_text")]
        index_only: bool,
        /// Operator-transcribed annual disclosures with filing citations (one file per issuer).
        #[arg(long)]
        reported_facts: Vec<PathBuf>,
        /// Dated share class and split basis metadata for affected issuers.
        #[arg(long)]
        share_basis: Option<PathBuf>,
        /// Acquire SEC Company Facts and the dated sponsor roster without FMP.
        #[arg(long, conflicts_with_all = ["fixture", "reported_facts", "share_basis"])]
        free_sec: bool,
    },
    /// Build a source-separated SEC annual-facts snapshot from an already captured snapshot.
    /// Reuses the parent's content-addressed raw payloads and performs no network access.
    DeriveSec {
        #[arg(long)]
        snapshot: String,
        #[arg(long)]
        captured_at: String,
    },
    /// Show universe, financial data and questionnaire coverage.
    Coverage {
        #[command(flatten)]
        target: Target,
    },
    /// Inspect one listed share class; --full writes a complete structured record.
    Explain {
        #[command(flatten)]
        target: Target,
        #[arg(long)]
        ticker: String,
        #[arg(long)]
        full: Option<PathBuf>,
    },
    /// Verify stored bytes and write the canonical snapshot with no network request.
    Replay {
        #[command(flatten)]
        target: Target,
        #[arg(long)]
        output: PathBuf,
    },
    /// Verify the manifest, all raw payload hashes, and all provenance references.
    Verify {
        #[arg(long)]
        snapshot: String,
    },
    /// Write a complete JSON snapshot or a security inventory CSV.
    Export {
        #[command(flatten)]
        target: Target,
        #[arg(long)]
        output: PathBuf,
        #[arg(long, value_enum, default_value_t = ExportFormat::Json)]
        format: ExportFormat,
    },
    /// List up to twenty published snapshots.
    Snapshots,
    /// Compute every security and freeze all inputs in an immutable run.
    Run {
        #[arg(long)]
        snapshot: String,
        /// Override the policy captured with the snapshot.
        #[arg(long)]
        policy: Option<PathBuf>,
        #[arg(long, default_value = "questions.toml")]
        registry: PathBuf,
        /// Confirm that the question registry covers every bullet of this Markdown framework.
        #[arg(long)]
        framework: Option<PathBuf>,
        /// The owner's cycle assessment for this run.
        #[arg(long)]
        cycle_note: Option<String>,
        /// JSON object of owner responses to run-level framework IDs.
        #[arg(long)]
        cycle_answers: Option<PathBuf>,
    },
    /// Print the next issuers needing research, ordered by distance to trigger.
    Queue {
        #[arg(long)]
        run: String,
    },
    /// Write one bounded evidence pack to a new file.
    Pack {
        #[arg(long)]
        run: String,
        #[arg(long)]
        ticker: String,
        #[arg(long, value_enum, default_value_t = Part::Light)]
        part: Part,
        /// Produce a blind deep pack for a member of the run's audit sample.
        #[arg(long)]
        audit: bool,
        #[arg(long)]
        output: PathBuf,
        /// JSON array of captured web source URLs and quoted text.
        #[arg(long)]
        web_evidence: Option<PathBuf>,
    },
    /// Validate a session answer against its archived pack and store an immutable version.
    Ingest {
        #[arg(long)]
        run: String,
        #[arg(long)]
        input: PathBuf,
    },
    /// List a run's reproducibly selected rejection audits.
    Audit {
        #[arg(long)]
        run: String,
    },
    /// List companies just outside a trigger or advisory threshold.
    NearMiss {
        #[arg(long)]
        run: String,
    },
    /// Compare status changes across two saved runs.
    Diff {
        #[arg(long)]
        from: String,
        #[arg(long)]
        to: String,
    },
    /// Measure extraction on this snapshot and check optional independent reference cases.
    Qualify {
        #[arg(long)]
        snapshot: String,
        #[arg(long, default_value = "questions.toml")]
        registry: PathBuf,
        #[arg(long)]
        references: Option<PathBuf>,
        #[arg(long)]
        output: PathBuf,
    },
    /// Record the owner's evidence for company-specific owner questions.
    Owner {
        #[arg(long)]
        snapshot: String,
        #[arg(long)]
        ticker: String,
        #[arg(long)]
        question: String,
        #[arg(long)]
        answer: String,
        #[arg(long, default_value = "questions.toml")]
        registry: PathBuf,
    },
    /// Print the registered run-level questions and recorded owner answers.
    Context {
        #[arg(long)]
        run: String,
    },
    /// Log a human decision and its reason against a frozen security result.
    Decision {
        #[arg(long)]
        run: String,
        #[arg(long)]
        ticker: String,
        #[arg(long, value_enum)]
        action: Action,
        #[arg(long)]
        reason: String,
    },
}

#[derive(Args, Debug)]
#[group(required = true, multiple = false)]
struct Target {
    /// Inspect raw acquisition records.
    #[arg(long)]
    snapshot: Option<String>,
    /// Inspect screened results and frozen research inputs.
    #[arg(long)]
    run: Option<String>,
}

#[derive(
    Clone,
    Copy,
    Debug,
    ValueEnum,
    serde::Serialize,
    serde::Deserialize,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
)]
#[serde(rename_all = "snake_case")]
enum Part {
    Light,
    Deep12,
    Deep3,
    Deep4,
    Deep5,
    Deep6,
    Deep7,
}
impl Part {
    fn key(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Deep12 => "deep12",
            Self::Deep3 => "deep3",
            Self::Deep4 => "deep4",
            Self::Deep7 => "deep7",
            Self::Deep5 => "deep5",
            Self::Deep6 => "deep6",
        }
    }
    fn filters(self) -> &'static [u8] {
        match self {
            Self::Light => &[],
            Self::Deep12 => &[1, 2],
            Self::Deep3 => &[3],
            Self::Deep4 => &[4],
            Self::Deep7 => &[7],
            Self::Deep5 => &[5],
            Self::Deep6 => &[6],
        }
    }
}
#[derive(Clone, Copy, Debug, ValueEnum, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Defer,
    Decline,
    Accept,
}

#[derive(Clone, Debug, ValueEnum)]
enum ExportFormat {
    Json,
    Csv,
}

fn main() -> ExitCode {
    match execute(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let message: String = error
                .to_string()
                .chars()
                .filter(|character| !character.is_control())
                .take(800)
                .collect();
            if writeln!(io::stderr().lock(), "error: {message}").is_err() {
                return ExitCode::from(2);
            }
            ExitCode::FAILURE
        }
    }
}

fn execute(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Refresh {
            as_of,
            captured_at,
            policy,
            fixture,
            etf_holdings,
            sec_text: _,
            index_only,
            reported_facts,
            share_basis,
            free_sec,
        } => {
            let captured_at = acquisition_time(captured_at)?;
            let options = RefreshOptions {
                as_of,
                captured_at,
                fixture,
                etf_holdings,
                sec_text: if index_only {
                    SecTextMode::IndexOnly
                } else {
                    SecTextMode::Fetch
                },
            };
            refresh(
                &cli.store,
                &policy,
                &options,
                &reported_facts,
                share_basis.as_deref(),
                free_sec,
            )
        }
        Command::DeriveSec {
            snapshot,
            captured_at,
        } => derive_sec_snapshot(&cli.store, &snapshot, &captured_at),
        other => read_command(&cli.store, other),
    }
}

fn derive_sec_snapshot(root: &Path, parent_id: &str, captured_at: &str) -> Result<()> {
    model::validate_timestamp(captured_at)?;
    let mut store = Store::open(root)?;
    let mut snapshot = store.verify_manifest(parent_id)?;
    if snapshot.financial_basis.is_some() {
        return Err(Error::Invalid(
            "source snapshot already declares a financial basis".into(),
        ));
    }
    let parent_time = parse_rfc3339(&snapshot.captured_at)?;
    let derived_time = parse_rfc3339(captured_at)?;
    let latest_input_time = snapshot
        .payloads
        .iter()
        .map(|payload| parse_rfc3339(&payload.retrieved_at))
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .max();
    if derived_time < parent_time || latest_input_time.is_some_and(|time| derived_time < time) {
        return Err(Error::Invalid(
            "derived snapshot capture time cannot precede its parent inputs".into(),
        ));
    }
    snapshot.financial_basis = Some(model::FinancialBasis::SecCompanyFacts);
    snapshot.producer_version = ENGINE_VERSION.into();
    snapshot.captured_at = captured_at.into();
    let payloads = snapshot.payloads.clone();
    let mut mapping_gaps = Vec::new();
    for issuer in &mut snapshot.issuers {
        issuer.sec_annuals.clear();
        if issuer.annuals.is_empty() {
            mapping_gaps.push(Gap {
                subject: Some(issuer.id.clone()),
                dataset: Dataset::Income,
                code: "independent_feed_not_captured".into(),
                detail: "SEC-derived values are not an independent feed-vs-SEC reconciliation"
                    .into(),
            });
        }
        let Some(cik) = issuer.cik.as_deref() else {
            mapping_gaps.push(Gap {
                subject: Some(issuer.id.clone()),
                dataset: Dataset::SecCompanyFacts,
                code: "sec_identity_missing".into(),
                detail: "verified CIK required to map SEC Company Facts".into(),
            });
            continue;
        };
        let candidates: Vec<_> = payloads
            .iter()
            .filter(|payload| {
                payload.dataset == Dataset::SecCompanyFacts
                    && payload.subject.as_deref() == Some(issuer.id.as_str())
            })
            .collect();
        if candidates.len() != 1 {
            mapping_gaps.push(Gap {
                subject: Some(issuer.id.clone()),
                dataset: Dataset::SecCompanyFacts,
                code: "sec_companyfacts_payload_ambiguous_or_missing".into(),
                detail: format!(
                    "expected exactly one captured Company Facts payload, found {}",
                    candidates.len()
                ),
            });
            continue;
        }
        let reference = candidates
            .first()
            .ok_or_else(|| Error::Integrity("Company Facts candidate disappeared".into()))?;
        let bytes = store.payload_bytes(&reference.hash)?;
        let payload = RawPayload::new(
            &reference.source,
            Dataset::SecCompanyFacts,
            reference.subject.clone(),
            &reference.retrieved_at,
            bytes,
        )?;
        if payload.reference.hash != reference.hash {
            return Err(Error::Integrity(
                "re-read Company Facts payload changed hash".into(),
            ));
        }
        let mapped =
            match sources::map_companyfacts_annual(&payload, cik, &issuer.filings, &snapshot.as_of)
            {
                Ok(mapped) => mapped,
                Err(Error::Integrity(reason)) => return Err(Error::Integrity(reason)),
                Err(
                    error @ (Error::Limit(_)
                    | Error::Invalid(_)
                    | Error::Source(_)
                    | Error::Json(_)),
                ) => {
                    let detail = error
                        .to_string()
                        .chars()
                        .filter(|character| !character.is_control())
                        .take(500)
                        .collect::<String>();
                    mapping_gaps.push(Gap {
                        subject: Some(issuer.id.clone()),
                        dataset: Dataset::SecCompanyFacts,
                        code: "sec_companyfacts_mapping_rejected".into(),
                        detail,
                    });
                    continue;
                }
                Err(error) => return Err(error),
            };
        issuer.sec_annuals = mapped.sec_annuals;
        mapping_gaps.extend(mapped.gaps.into_iter().map(|gap| Gap {
            subject: Some(issuer.id.clone()),
            dataset: Dataset::SecCompanyFacts,
            code: gap.code,
            detail: format!("{} {}: {}", gap.period_end, gap.field, gap.reason),
        }));
    }
    snapshot.gaps.extend(mapping_gaps);
    snapshot.gaps.sort();
    snapshot.gaps.dedup();
    let id = store.publish_derived_from(parent_id, snapshot)?;
    let indexed = store.sec_financial_fact_count(&id)?;
    let observations = store.security_observation_count(&id)?;
    let splits = store.security_split_count(&id)?;
    let gaps = store.snapshot_gap_count(&id)?;
    emit(&format!(
        "SEC-derived snapshot {id} | parent {parent_id} | SEC per-security period/field rows {indexed} | security rows {observations} | split events {splits} | indexed gaps {gaps}\n"
    ))
}

fn parse_rfc3339(value: &str) -> Result<time::OffsetDateTime> {
    time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339)
        .map_err(|error| Error::Invalid(format!("invalid RFC 3339 timestamp: {error}")))
}

fn read_command(root: &Path, command: Command) -> Result<()> {
    let store = Store::open_read_only(root)?;
    match command {
        Command::Coverage {
            target:
                Target {
                    snapshot: Some(snapshot),
                    ..
                },
        } => emit(&report::summary(&snapshot, &store.verify(&snapshot)?)?),
        Command::Explain {
            target:
                Target {
                    snapshot: Some(snapshot),
                    ..
                },
            ticker,
            full,
        } => {
            let data = store.verify(&snapshot)?;
            if let Some(path) = full {
                write_export(&path, &report::explanation_json(&snapshot, &data, &ticker)?)?;
            }
            emit(&report::explain(&snapshot, &data, &ticker)?)
        }
        Command::Replay {
            target:
                Target {
                    snapshot: Some(snapshot),
                    ..
                },
            output,
        } => {
            let data = store.verify(&snapshot)?;
            let bytes = model::canonical_bytes(&data)?;
            write_export(&output, &bytes)?;
            emit(&format!(
                "Offline snapshot replay verified: {snapshot}\nResult SHA-256: {}\nOutput: {}\n",
                model::sha256(&bytes),
                output.display()
            ))
        }
        Command::Verify { snapshot } => {
            let data = store.verify(&snapshot)?;
            emit(&format!(
                "Verified {snapshot}\n{} securities, {} raw payload attributions; no network request.\n",
                data.securities.len(),
                data.payloads.len()
            ))
        }
        Command::Export {
            target:
                Target {
                    snapshot: Some(snapshot),
                    ..
                },
            output,
            format,
        } => {
            let data = store.verify(&snapshot)?;
            let bytes = match format {
                ExportFormat::Json => model::canonical_bytes(&data)?,
                ExportFormat::Csv => report::csv_bytes(&data)?,
            };
            write_export(&output, &bytes)?;
            emit(&format!(
                "Exported {} securities to {}\n",
                data.securities.len(),
                output.display()
            ))
        }
        Command::Snapshots => emit(&format!("{}\n", store.list(20)?.join("\n"))),
        other => workflow::execute(root, &store, other),
    }
}

fn refresh(
    root: &Path,
    policy_path: &Path,
    options: &RefreshOptions,
    supplements: &[PathBuf],
    share_basis: Option<&Path>,
    free_sec: bool,
) -> Result<()> {
    model::validate_date(&options.as_of)?;
    model::validate_timestamp(&options.captured_at)?;
    if free_sec && (!supplements.is_empty() || share_basis.is_some() || options.fixture.is_some()) {
        return Err(Error::Invalid(
            "--free-sec does not accept fixture, reported-facts, or share-basis inputs".into(),
        ));
    }
    let (policy, bytes) = policy::load(policy_path)?;
    if supplements.len() > model::MAX_ISSUERS {
        return Err(Error::Limit("too many reported fact files".into()));
    }
    let hash = model::sha256(&bytes);
    let raw = RawPayload::new(
        "local:policy.toml",
        Dataset::Policy,
        None,
        &options.captured_at,
        bytes,
    )?;
    let attempt = policy_attempt(&hash);
    let mut store = Store::open(root)?;
    let mut stage = store.begin_stage()?;
    let acquired = if free_sec {
        sources::free::refresh_free_sec_into(options, &policy, &hash, &mut stage)
    } else {
        sources::refresh_into_with_share_basis(options, &policy, &hash, &mut stage, share_basis)
    };
    match acquired {
        Ok(mut snapshot) => {
            for file in supplements {
                if let Err(error) = supplement::apply(file, &mut snapshot, &mut stage) {
                    let reason = format!("reported facts input rejected: {error}");
                    snapshot.attempts.push(FetchAttempt {
                        source: "local:reported-facts".into(),
                        dataset: Dataset::Income,
                        subject: None,
                        state: AttemptState::Failed,
                        payload_hash: None,
                        detail: reason.clone(),
                    });
                    snapshot.gaps.push(Gap {
                        subject: None,
                        dataset: Dataset::Income,
                        code: "reported_facts_rejected".into(),
                        detail: reason.clone(),
                    });
                    stage.put_payload(&raw)?;
                    snapshot.attempts.push(attempt);
                    let evidence = FailedRefresh {
                        as_of: options.as_of.clone(),
                        captured_at: options.captured_at.clone(),
                        policy_hash: hash.clone(),
                        reason: reason.clone(),
                        payloads: Vec::new(),
                        attempts: snapshot.attempts,
                        gaps: snapshot.gaps,
                    };
                    let id = store.record_staged_failure(evidence, &stage)?;
                    return Err(Error::Source(format!(
                        "{reason}; failed-refresh evidence archived as {id}; no snapshot published"
                    )));
                }
            }
            snapshot.payloads.push(stage.put_payload(&raw)?);
            snapshot.attempts.push(attempt);
            let id = store.publish_staged(snapshot, &stage)?;
            emit(&report::summary(&id, &store.verify(&id)?)?)
        }
        Err(Error::RefreshBlocked {
            reason,
            mut evidence,
        }) => {
            stage.put_payload(&raw)?;
            evidence.attempts.push(attempt);
            let id = store.record_staged_failure(*evidence, &stage)?;
            Err(Error::Source(format!(
                "{reason}; failed-refresh evidence archived as {id}; no snapshot published"
            )))
        }
        Err(error) => Err(error),
    }
}

fn policy_attempt(hash: &str) -> FetchAttempt {
    FetchAttempt {
        source: "local:policy.toml".into(),
        dataset: Dataset::Policy,
        subject: None,
        state: AttemptState::Success,
        payload_hash: Some(hash.into()),
        detail: "Versioned local policy bytes".into(),
    }
}

fn acquisition_time(provided: Option<String>) -> Result<String> {
    match provided {
        Some(value) => Ok(value),
        None => time::OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .map_err(|error| Error::Invalid(error.to_string())),
    }
}

fn emit(value: &str) -> Result<()> {
    let mut stdout = io::stdout().lock();
    stdout.write_all(value.as_bytes())?;
    stdout.flush()?;
    Ok(())
}

fn write_export(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}
