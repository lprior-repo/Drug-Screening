#![forbid(unsafe_code)]
#![deny(unused_must_use)]
// Clap emits a large stack-frame `Subcommand` adapter for this complete CLI.
#![allow(unknown_lints, clippy::large_unopt_stack_frames)]

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::OpenOptions,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

mod dossier_cmd;
mod f4_publication;
mod supplement;
mod workflow;

use clap::{Args, Parser, Subcommand, ValueEnum};
use f4_publication::{ANSWERS_FILE, F4_FILE, PREVIOUS_FILE, Publication, REPORT_FILE, REVIEW_FILE};
use screener::{
    ENGINE_VERSION,
    error::{Error, Result},
    filter4::{F4Context, F4Run, OwnerInputs},
    market_evidence_store::{
        MarketEvidenceStore, ProviderState, RawEvidence, RosterDefinition, RosterMemberInput,
        RosterRowState,
    },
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
    /// Capture current-quarter SEC filings for a frozen roster without refreshing prices.
    RefreshSecQuarters {
        #[arg(long)]
        snapshot: String,
    },
    /// Capture selected older SEC annual filings without refreshing the roster or prices.
    RefreshSecHistory {
        #[arg(long)]
        snapshot: String,
        #[arg(long, required = true, value_delimiter = ',')]
        ticker: Vec<String>,
        /// Number of distinct recent fiscal periods to inspect per issuer.
        #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u8).range(1..=5))]
        periods: u8,
    },
    /// Capture exact-date closes and dated split evidence from the configured providers.
    /// The receipt is separate from screen snapshots and never feeds a run automatically.
    MarketEvidence {
        #[arg(
            long,
            conflicts_with = "roster_csv",
            required_unless_present = "roster_csv"
        )]
        symbol: Option<String>,
        /// Strict dated CSV with ticker,name,asset_type,as_of columns.
        #[arg(long, conflicts_with = "symbol", required_unless_present = "symbol")]
        roster_csv: Option<PathBuf>,
        #[arg(long = "from")]
        split_from: String,
        #[arg(long)]
        as_of: String,
        #[arg(long)]
        captured_at: Option<String>,
        #[arg(long, default_value = "policy.toml")]
        policy: PathBuf,
        /// Limit network requests to selected providers; omitted means all three.
        #[arg(long, value_enum, action = clap::ArgAction::Append)]
        provider: Vec<MarketProviderArg>,
        /// Permit documented demo credentials only for provider-approved symbols.
        #[arg(long)]
        demo: bool,
        /// Hard cap for provider requests in roster mode; must cover the bounded price/split calls.
        #[arg(long, requires = "roster_csv")]
        request_budget: Option<usize>,
    },
    /// Verify and export a previously archived market-evidence receipt without network access.
    MarketEvidenceReplay {
        #[arg(long)]
        receipt: String,
        /// Treat --receipt as a roster-run ID and verify all member/receipt links.
        #[arg(long)]
        roster: bool,
        #[arg(long)]
        output: Option<PathBuf>,
    },
    /// Compare two immutable market-evidence receipts for value and coverage drift.
    MarketEvidenceCompare {
        #[arg(long)]
        left: String,
        #[arg(long)]
        right: String,
    },
    /// Deliberately clear a persisted provider hold after reviewing its 429 response.
    MarketEvidenceClearCooldown {
        #[arg(long, value_enum)]
        provider: MarketProviderArg,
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
    /// Run the revised Filter 4 over one snapshot. Writes f4.json,
    /// review-items.json and report.md to the output directory.
    F4 {
        #[arg(long)]
        snapshot: String,
        #[arg(long, default_value = "policy.toml")]
        policy: PathBuf,
        #[arg(long)]
        output_dir: PathBuf,
        /// Last week's f4.json, for the "changes since" section.
        #[arg(long)]
        previous: Option<PathBuf>,
        /// Unverified Shiller CAPE input for the diagnostic report.
        #[arg(long)]
        cape: Option<String>,
        #[arg(long, requires = "cape")]
        cape_source: Option<String>,
        /// Dated owner evidence bound to this snapshot and policy hash.
        #[arg(long)]
        context: Option<PathBuf>,
    },
    /// Attach the AI's review answers (review-answers.json) to a weekly report.
    /// Answers are notes only; statuses never change.
    F4Answers {
        /// Weekly directory holding f4.json.
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        answers: PathBuf,
    },
    /// The weekly job: free refresh (SEC, Alpaca, FRED), then Filter 4 and the
    /// report under <store>/weekly/<as-of>/.
    Weekly {
        /// Price and holdings date; defaults to the last trading session before today.
        #[arg(long)]
        as_of: Option<String>,
        #[arg(long)]
        captured_at: Option<String>,
        #[arg(long, default_value = "policy.toml")]
        policy: PathBuf,
        /// Optional local roster CSV (ticker,name,as_of) instead of the SPY workbook.
        #[arg(long)]
        etf_holdings: Option<PathBuf>,
        /// Capture the filing index only (faster; research packs then lack filing text).
        #[arg(long)]
        index_only: bool,
        #[arg(long)]
        cape: Option<String>,
        #[arg(long, requires = "cape")]
        cape_source: Option<String>,
    },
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
        /// Owner evidence for the revised Filter 4, bound to this snapshot and policy.
        #[arg(long)]
        f4_context: Option<PathBuf>,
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
    /// Stage 1 deterministic Filter 4 funnel across a full-US or partitioned snapshot.
    F4Stage1 {
        #[arg(long)]
        snapshot: String,
        #[arg(long, default_value = "policy.toml")]
        policy: PathBuf,
        #[arg(long)]
        output_dir: PathBuf,
        #[arg(long)]
        partitioned: bool,
        #[arg(long)]
        include_data_incomplete: bool,
        #[arg(long)]
        cape: Option<String>,
        #[arg(long, requires = "cape")]
        cape_source: Option<String>,
        #[arg(long)]
        context: Option<PathBuf>,
    },
    /// Stage 2 survivor-only Filter 4 review gated strictly to Stage 1 survivors.
    F4Stage2 {
        #[arg(long)]
        snapshot: String,
        #[arg(long)]
        stage1: PathBuf,
        #[arg(long, default_value = "policy.toml")]
        policy: PathBuf,
        #[arg(long)]
        output_dir: PathBuf,
        #[arg(long)]
        partitioned: bool,
        #[arg(long)]
        cape: Option<String>,
        #[arg(long, requires = "cape")]
        cape_source: Option<String>,
        #[arg(long)]
        context: Option<PathBuf>,
    },
    /// Fetch the latest 10-K/10-Q for Stage 1 survivors and write one evidence dossier per ticker.
    F4Dossier {
        /// `stage2-filing-plan.json` from `f4-stage1`.
        #[arg(long)]
        plan: PathBuf,
        /// Stage 2 `f4.json`; supplies the as-of date and each survivor's sector group.
        #[arg(long)]
        f4: PathBuf,
        /// Sector group to build dossiers for.
        #[arg(long, default_value = "standard")]
        sector_group: String,
        /// Restrict to these tickers (comma separated).
        #[arg(long, value_delimiter = ',')]
        ticker: Vec<String>,
        /// Maximum survivors to process, in ticker order.
        #[arg(long, default_value_t = 1_000)]
        limit: usize,
        /// Rebuild dossiers that already exist.
        #[arg(long)]
        force: bool,
        #[arg(long, default_value = "policy.toml")]
        policy: PathBuf,
        #[arg(long)]
        output_dir: PathBuf,
    },
    /// Propose reviewer `current_claims` evidence from dossiers (never approves anything).
    F4Claims {
        /// Directory of `*.dossier.json` from `f4-dossier`.
        #[arg(long)]
        dossier_dir: PathBuf,
        /// Stage 2 `f4.json`; its as-of date decides which balance sheets are current.
        #[arg(long)]
        f4: PathBuf,
        #[arg(long)]
        output_dir: PathBuf,
    },
    /// Stream SEC bulk companyfacts.zip and/or submissions.zip into normalized SQLite.
    SecBulkIngest {
        #[arg(long)]
        as_of: String,
        #[arg(long)]
        submissions_zip: Option<PathBuf>,
        #[arg(long)]
        companyfacts_zip: Option<PathBuf>,
        #[arg(long)]
        captured_at: Option<String>,
    },
    /// Parse a SEC daily master.idx or xbrl.idx file to identify CIKs changed since a watermark.
    SecDailyDelta {
        #[arg(long)]
        index_file: PathBuf,
        #[arg(long)]
        index_date: String,
        #[arg(long)]
        since: Option<String>,
        #[arg(long)]
        as_of: String,
    },
    /// Publish an existing snapshot into content-addressed per-issuer partitions with a Merkle root.
    PartitionSnapshot {
        #[arg(long)]
        snapshot: String,
    },
    /// Verify a partitioned snapshot's Merkle tree (all partitions or one issuer in O(1)).
    VerifyPartition {
        #[arg(long)]
        snapshot: String,
        #[arg(long)]
        issuer: Option<String>,
    },
    /// Run the live full-US pipeline: discover US operating equities (SEC + Nasdaq Trader),
    /// fetch FRED + Yale Shiller ie_data.xls + Alpaca batch bars, publish to PartitionedStore,
    /// verify the Merkle root, and execute Stage 1 deterministic funnel.
    FullUs {
        /// Trading date (`YYYY-MM-DD`); defaults to the last NYSE session before today.
        #[arg(long)]
        as_of: Option<String>,
        #[arg(long, default_value = "policy.toml")]
        policy: PathBuf,
        /// Optional Shiller workbook/CSV endpoint on img1.wsimg.com (defaults to official ie_data.xls).
        #[arg(long)]
        shiller_endpoint: Option<String>,
        /// Maximum operating tickers to fetch live Alpaca bars for (default 15_000 for full US).
        #[arg(long, default_value_t = 15_000)]
        max_tickers: usize,
        /// Include foreign-private 20-F/40-F ADRs in the discovered universe.
        #[arg(long)]
        include_adrs: bool,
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

#[derive(Clone, Copy, Debug, ValueEnum)]
enum MarketProviderArg {
    Fmp,
    #[value(name = "twelve-data")]
    TwelveData,
    Eodhd,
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
            .map(|_| ())
        }
        Command::F4 {
            snapshot,
            policy,
            output_dir,
            previous,
            cape,
            cape_source,
            context,
        } => {
            let owner = owner_inputs(cape.as_deref(), cape_source)?;
            let previous = match previous {
                Some(path) => Some(read_f4(&path)?),
                None => None,
            };
            let context = context
                .as_deref()
                .map(|path| -> Result<F4Context> {
                    Ok(serde_json::from_slice(&read_bounded(path)?)?)
                })
                .transpose()?;
            run_filter4(
                &cli.store,
                &snapshot,
                &policy,
                &output_dir,
                F4Evidence {
                    previous: previous.as_ref(),
                    owner: &owner,
                    context: context.as_ref(),
                },
            )
        }
        Command::F4Answers { dir, answers } => attach_answers(&dir, &answers),
        Command::Weekly {
            as_of,
            captured_at,
            policy,
            etf_holdings,
            index_only,
            cape,
            cape_source,
        } => {
            let owner = owner_inputs(cape.as_deref(), cape_source)?;
            let as_of = match as_of {
                Some(date) => date,
                None => {
                    let today = current_eastern_date()?;
                    screener::calendar::last_session_before(&today)?
                }
            };
            let options = RefreshOptions {
                as_of: as_of.clone(),
                captured_at: acquisition_time(captured_at)?,
                fixture: None,
                etf_holdings,
                sec_text: if index_only {
                    SecTextMode::IndexOnly
                } else {
                    SecTextMode::Fetch
                },
            };
            policy::load(&policy)?.0.validate_filter4()?;
            let snapshot = refresh(&cli.store, &policy, &options, &[], None, true)?;
            let weekly_root = cli.store.join("weekly");
            let output_dir = weekly_root.join(&as_of);
            run_filter4(
                &cli.store,
                &snapshot,
                &policy,
                &output_dir,
                F4Evidence {
                    previous: None,
                    owner: &owner,
                    context: None,
                },
            )
        }
        Command::DeriveSec {
            snapshot,
            captured_at,
        } => derive_sec_snapshot(&cli.store, &snapshot, &captured_at),
        Command::RefreshSecQuarters { snapshot } => {
            refresh_sec_filings(&cli.store, &snapshot, None)
        }
        Command::RefreshSecHistory {
            snapshot,
            ticker,
            periods,
        } => refresh_sec_filings(&cli.store, &snapshot, Some((&ticker, usize::from(periods)))),
        Command::MarketEvidence {
            symbol,
            roster_csv,
            split_from,
            as_of,
            captured_at,
            policy,
            provider,
            demo,
            request_budget,
        } => market_evidence_capture(MarketEvidenceRequest {
            root: &cli.store,
            symbol: symbol.as_deref(),
            roster_path: roster_csv.as_deref(),
            split_from: &split_from,
            as_of: &as_of,
            captured_at,
            policy_path: &policy,
            provider_args: &provider,
            demo,
            request_budget,
        }),
        Command::MarketEvidenceReplay {
            receipt,
            roster,
            output,
        } => market_evidence_replay(&cli.store, &receipt, roster, output.as_deref()),
        Command::MarketEvidenceCompare { left, right } => {
            market_evidence_compare(&cli.store, &left, &right)
        }
        Command::MarketEvidenceClearCooldown { provider } => {
            clear_market_cooldown(&cli.store, provider)
        }
        Command::F4Stage1 {
            snapshot,
            policy,
            output_dir,
            partitioned,
            include_data_incomplete,
            cape,
            cape_source,
            context,
        } => {
            let owner = owner_inputs(cape.as_deref(), cape_source)?;
            let context = context
                .as_deref()
                .map(|path| -> Result<F4Context> {
                    Ok(serde_json::from_slice(&read_bounded(path)?)?)
                })
                .transpose()?;
            let storage = SnapshotStorage::from_flag(partitioned);
            let data_incomplete = if include_data_incomplete {
                screener::funnel::DataIncompletePolicy::RetainForStage2
            } else {
                screener::funnel::DataIncompletePolicy::Reject
            };
            run_f4_stage1(&Stage1CliRequest {
                root: &cli.store,
                snapshot_id: &snapshot,
                policy_path: &policy,
                output_dir: &output_dir,
                storage,
                data_incomplete,
                owner: &owner,
                context: context.as_ref(),
            })
        }
        Command::F4Stage2 {
            snapshot,
            stage1,
            policy,
            output_dir,
            partitioned,
            cape,
            cape_source,
            context,
        } => {
            let owner = owner_inputs(cape.as_deref(), cape_source)?;
            let context = context
                .as_deref()
                .map(|path| -> Result<F4Context> {
                    Ok(serde_json::from_slice(&read_bounded(path)?)?)
                })
                .transpose()?;
            run_f4_stage2(&Stage2CliRequest {
                root: &cli.store,
                snapshot_id: &snapshot,
                stage1_path: &stage1,
                policy_path: &policy,
                output_dir: &output_dir,
                storage: SnapshotStorage::from_flag(partitioned),
                owner: &owner,
                context: context.as_ref(),
            })
        }
        Command::F4Dossier {
            plan,
            f4,
            sector_group,
            ticker,
            limit,
            force,
            policy,
            output_dir,
        } => dossier_cmd::run(&dossier_cmd::DossierRequest {
            plan: &plan,
            f4: &f4,
            sector_group: &sector_group,
            tickers: &ticker,
            limit,
            force,
            policy_path: &policy,
            output_dir: &output_dir,
        }),
        Command::F4Claims {
            dossier_dir,
            f4,
            output_dir,
        } => dossier_cmd::run_claims(&dossier_dir, &f4, &output_dir),
        Command::SecBulkIngest {
            as_of,
            submissions_zip,
            companyfacts_zip,
            captured_at,
        } => {
            let inputs =
                BulkZipInputs::parse(submissions_zip.as_deref(), companyfacts_zip.as_deref())?;
            run_sec_bulk_ingest(&cli.store, &as_of, inputs, captured_at)
        }
        Command::SecDailyDelta {
            index_file,
            index_date,
            since,
            as_of,
        } => run_sec_daily_delta(&index_file, &index_date, since.as_deref(), &as_of),
        Command::PartitionSnapshot { snapshot } => run_partition_snapshot(&cli.store, &snapshot),
        Command::VerifyPartition { snapshot, issuer } => {
            let scope = match issuer.as_deref() {
                Some(id) => VerifyScope::Issuer(id),
                None => VerifyScope::All,
            };
            run_verify_partition(&cli.store, &snapshot, scope)
        }
        Command::FullUs {
            as_of,
            policy,
            shiller_endpoint,
            max_tickers,
            include_adrs,
        } => run_full_us(
            &cli.store,
            as_of.as_deref(),
            &policy,
            shiller_endpoint.as_deref(),
            max_tickers,
            include_adrs,
        ),
        other => read_command(&cli.store, other),
    }
}

struct MarketEvidenceRequest<'a> {
    root: &'a Path,
    symbol: Option<&'a str>,
    roster_path: Option<&'a Path>,
    split_from: &'a str,
    as_of: &'a str,
    captured_at: Option<String>,
    policy_path: &'a Path,
    provider_args: &'a [MarketProviderArg],
    demo: bool,
    request_budget: Option<usize>,
}

fn market_evidence_capture(request: MarketEvidenceRequest<'_>) -> Result<()> {
    let MarketEvidenceRequest {
        root,
        symbol,
        roster_path,
        split_from,
        as_of,
        captured_at,
        policy_path,
        provider_args,
        demo,
        request_budget,
    } = request;
    model::validate_date(as_of)?;
    model::validate_date(split_from)?;
    if split_from > as_of {
        return Err(Error::Invalid("--from must be on or before --as-of".into()));
    }
    let captured_at = match (roster_path, captured_at) {
        (Some(_), Some(value)) => {
            validate_market_capture_time(&value)?;
            value
        }
        (Some(_), None) => {
            return Err(Error::Invalid(
                "--captured-at is required for resumable roster capture".into(),
            ));
        }
        (None, Some(value)) => {
            validate_market_capture_time(&value)?;
            value
        }
        (None, None) => acquisition_time(None)?,
    };
    if roster_path.is_some() && demo {
        return Err(Error::Invalid(
            "--demo is restricted to explicit single-symbol controls".into(),
        ));
    }
    let providers = selected_market_providers(provider_args)?;
    let (policy, _) = policy::load(policy_path)?;
    let mut archive = MarketEvidenceStore::open(root)?;
    if let Some(symbol) = symbol {
        if roster_path.is_some() || request_budget.is_some() {
            return Err(Error::Invalid(
                "single-symbol capture cannot use roster-only options".into(),
            ));
        }
        let capture = sources::acquire_market_evidence(
            &policy,
            &providers,
            symbol,
            split_from,
            as_of,
            &captured_at,
            demo,
            &mut archive,
        )?;
        let stored = capture.into_stored_capture(&captured_at)?;
        let id = archive.archive_capture(&stored)?;
        let report = archive.verify(&id)?;
        emit(&format!(
            "Market evidence receipt: {id}\nVerified: {} provider(s), {} raw payload(s), {} close row(s), {} split event(s).\n",
            report.provider_count,
            report.payload_count,
            report.price_row_count,
            report.split_row_count
        ))
    } else if let Some(roster_path) = roster_path {
        let request_budget = request_budget
            .ok_or_else(|| Error::Invalid("--request-budget is required in roster mode".into()))?;
        capture_market_roster(MarketRosterCaptureRequest {
            roster_path,
            split_from,
            as_of,
            captured_at: &captured_at,
            policy: &policy,
            providers: &providers,
            request_budget,
            archive: &mut archive,
        })
    } else {
        Err(Error::Invalid(
            "provide exactly one of --symbol or --roster-csv".into(),
        ))
    }
}

fn validate_market_capture_time(value: &str) -> Result<()> {
    model::validate_timestamp(value)?;
    let parsed = parse_rfc3339(value)?;
    if parsed > time::OffsetDateTime::now_utc() {
        return Err(Error::Invalid(
            "--captured-at cannot be in the future for a live market capture".into(),
        ));
    }
    Ok(())
}

fn selected_market_providers(
    requested: &[MarketProviderArg],
) -> Result<Vec<sources::MarketProvider>> {
    let mut selected = BTreeSet::new();
    if requested.is_empty() {
        selected.extend([
            sources::MarketProvider::Fmp,
            sources::MarketProvider::TwelveData,
            sources::MarketProvider::Eodhd,
        ]);
    } else {
        for provider in requested {
            let provider = match provider {
                MarketProviderArg::Fmp => sources::MarketProvider::Fmp,
                MarketProviderArg::TwelveData => sources::MarketProvider::TwelveData,
                MarketProviderArg::Eodhd => sources::MarketProvider::Eodhd,
            };
            if !selected.insert(provider) {
                return Err(Error::Invalid(
                    "the same --provider cannot be selected twice".into(),
                ));
            }
        }
    }
    Ok(selected.into_iter().collect())
}

#[derive(Clone, Debug)]
struct ParsedRosterRow {
    member: RosterMemberInput,
    equity: bool,
    reason: Option<String>,
}

struct MarketRosterCaptureRequest<'a> {
    roster_path: &'a Path,
    split_from: &'a str,
    as_of: &'a str,
    captured_at: &'a str,
    policy: &'a policy::Policy,
    providers: &'a [sources::MarketProvider],
    request_budget: usize,
    archive: &'a mut MarketEvidenceStore,
}

fn capture_market_roster(request: MarketRosterCaptureRequest<'_>) -> Result<()> {
    let MarketRosterCaptureRequest {
        roster_path,
        split_from,
        as_of,
        captured_at,
        policy,
        providers,
        request_budget,
        archive,
    } = request;
    let (roster_bytes, parsed_rows) = read_market_roster(roster_path, as_of)?;
    let members = parsed_rows
        .iter()
        .map(|row| row.member.clone())
        .collect::<Vec<_>>();
    let provider_ids = providers
        .iter()
        .map(|provider| provider.id().to_owned())
        .collect::<Vec<_>>();
    let definition = RosterDefinition {
        from_date: split_from.into(),
        as_of: as_of.into(),
        captured_at: captured_at.into(),
        providers: provider_ids,
        source: RawEvidence {
            source: "local:market-evidence-roster.csv".into(),
            retrieved_at: captured_at.into(),
            bytes: roster_bytes,
        },
        members,
    };
    let roster_id = archive.begin_roster(&definition)?;
    let stored = archive.roster(&roster_id)?;
    let mut receipt_by_symbol =
        BTreeMap::<String, (RosterRowState, Option<String>, Option<String>)>::new();
    for row in &stored.rows {
        if row.state == RosterRowState::Captured
            && let Some(receipt) = row.receipt_id.as_ref()
        {
            receipt_by_symbol.insert(
                row.symbol.clone(),
                (RosterRowState::Captured, Some(receipt.clone()), None),
            );
        }
    }
    let remaining_equities = parsed_rows
        .iter()
        .enumerate()
        .filter(|(ordinal, row)| {
            row.equity
                && !receipt_by_symbol.contains_key(&row.member.symbol)
                && stored.rows.get(*ordinal).is_none_or(|stored_row| {
                    !matches!(
                        stored_row.state,
                        RosterRowState::Captured | RosterRowState::Excluded
                    )
                })
        })
        .map(|(_, row)| row.member.symbol.as_str())
        .collect::<BTreeSet<_>>();
    let maximum_requests = remaining_equities
        .len()
        .checked_mul(providers.len())
        .and_then(|count| count.checked_mul(2))
        .ok_or_else(|| Error::Limit("market roster request estimate overflow".into()))?;
    if request_budget < maximum_requests {
        return Err(Error::Invalid(format!(
            "--request-budget must cover at least {maximum_requests} possible provider requests for this roster"
        )));
    }
    for (ordinal, parsed) in parsed_rows.iter().enumerate() {
        let row_state = stored
            .rows
            .get(ordinal)
            .ok_or_else(|| Error::Integrity("market roster row index missing".into()))?
            .state;
        if matches!(
            row_state,
            RosterRowState::Captured | RosterRowState::Excluded
        ) {
            continue;
        }
        let ordinal =
            u32::try_from(ordinal).map_err(|_| Error::Limit("market roster ordinal".into()))?;
        if !parsed.equity {
            let state = if parsed
                .reason
                .as_deref()
                .is_some_and(|r| r.starts_with("unsupported"))
            {
                RosterRowState::Blocked
            } else {
                RosterRowState::Excluded
            };
            archive.record_roster_row(
                &roster_id,
                ordinal,
                state,
                None,
                parsed.reason.as_deref(),
                captured_at,
            )?;
            continue;
        }
        if let Some((state, existing, reason)) = receipt_by_symbol.get(&parsed.member.symbol) {
            archive.record_roster_row(
                &roster_id,
                ordinal,
                *state,
                existing.as_deref(),
                reason.as_deref(),
                captured_at,
            )?;
            continue;
        }
        let result = sources::acquire_market_evidence(
            policy,
            providers,
            &parsed.member.symbol,
            split_from,
            as_of,
            captured_at,
            false,
            archive,
        );
        match result {
            Ok(capture) => {
                let stored_capture = capture.into_stored_capture(captured_at)?;
                let receipt = archive.archive_capture(&stored_capture)?;
                let has_successful_provider = stored_capture
                    .providers
                    .iter()
                    .any(|provider| provider.state == ProviderState::Success);
                let (state, reason) = if has_successful_provider {
                    (RosterRowState::Captured, None)
                } else {
                    (
                        RosterRowState::Blocked,
                        Some(blocked_market_receipt_reason(&stored_capture)),
                    )
                };
                archive.record_roster_row(
                    &roster_id,
                    ordinal,
                    state,
                    Some(&receipt),
                    reason.as_deref(),
                    captured_at,
                )?;
                receipt_by_symbol
                    .insert(parsed.member.symbol.clone(), (state, Some(receipt), reason));
            }
            Err(error) => {
                let detail = sanitize_market_error(&error.to_string());
                archive.record_roster_row(
                    &roster_id,
                    ordinal,
                    RosterRowState::Failed,
                    None,
                    Some(&detail),
                    captured_at,
                )?;
                receipt_by_symbol.insert(
                    parsed.member.symbol.clone(),
                    (RosterRowState::Failed, None, Some(detail)),
                );
            }
        }
    }
    let status = archive.finalize_roster(&roster_id)?;
    let report = archive.verify_roster(&roster_id)?;
    emit(&format!(
        "Roster evidence ID: {roster_id}\nStatus: {status:?}\nRows: {} expected, {} processed, {} captured, {} excluded, {} failed, {} blocked, {} pending.\n",
        report.expected,
        report.processed,
        report.captured,
        report.excluded,
        report.failed,
        report.blocked,
        report.pending
    ))
}

fn read_market_roster(path: &Path, as_of: &str) -> Result<(Vec<u8>, Vec<ParsedRosterRow>)> {
    const MAX_ROSTER_BYTES: u64 = 2 * 1024 * 1024;
    const MAX_ROSTER_ROWS: usize = 15_000;
    let metadata = std::fs::metadata(path)?;
    if metadata.len() > MAX_ROSTER_BYTES {
        return Err(Error::Limit("market roster exceeds byte limit".into()));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_ROSTER_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).map_err(|_| Error::Limit("roster length".into()))?
        > MAX_ROSTER_BYTES
    {
        return Err(Error::Limit("market roster exceeds byte limit".into()));
    }
    let mut csv = csv::ReaderBuilder::new()
        .flexible(false)
        .trim(csv::Trim::All)
        .from_reader(bytes.as_slice());
    let headers = csv.headers()?.clone();
    let expected = ["ticker", "name", "asset_type", "as_of"];
    if headers.len() != expected.len()
        || expected
            .iter()
            .enumerate()
            .any(|(index, expected)| headers.get(index) != Some(*expected))
    {
        return Err(Error::Invalid(
            "roster CSV requires ordered headers ticker,name,asset_type,as_of".into(),
        ));
    }
    let mut rows = Vec::new();
    for (index, result) in csv.records().enumerate() {
        if index >= MAX_ROSTER_ROWS {
            return Err(Error::Limit("market roster row limit".into()));
        }
        let record = result?;
        let ticker = checked_roster_field(record.get(0), "ticker", true)?;
        let name = checked_roster_field(record.get(1), "name", false)?;
        let kind = checked_roster_field(record.get(2), "asset_type", false)?.to_ascii_lowercase();
        let row_date = checked_roster_field(record.get(3), "as_of", true)?;
        model::validate_date(&row_date)?;
        if row_date != as_of {
            return Err(Error::Invalid(format!(
                "roster row {} date differs from --as-of",
                index.saturating_add(2)
            )));
        }
        let ticker = ticker.to_ascii_uppercase();
        let equity_symbol = ticker.len() <= 24
            && ticker.bytes().all(|byte| {
                byte.is_ascii_uppercase()
                    || byte.is_ascii_digit()
                    || matches!(byte, b'.' | b'-' | b'/')
            });
        let (equity, reason) = match kind.as_str() {
            "equity" if equity_symbol => (true, None),
            "equity" => (false, Some("unsupported equity ticker syntax".into())),
            "cash" | "contra" | "non_equity" => (
                false,
                Some(format!("roster classifies this member as {kind}")),
            ),
            "" | "unknown" => (false, Some("unsupported or unknown asset type".into())),
            _ => (false, Some(format!("unsupported asset type: {kind}"))),
        };
        rows.try_reserve(1)
            .map_err(|_| Error::Limit("market roster row allocation".into()))?;
        rows.push(ParsedRosterRow {
            member: RosterMemberInput {
                symbol: ticker,
                name: (!name.is_empty()).then_some(name),
                classification: (!kind.is_empty()).then_some(kind),
            },
            equity,
            reason,
        });
    }
    if rows.is_empty() {
        return Err(Error::Invalid("market roster contains no rows".into()));
    }
    Ok((bytes, rows))
}

fn checked_roster_field(value: Option<&str>, name: &str, required: bool) -> Result<String> {
    let value = value.unwrap_or_default().trim();
    if value.len() > 256 || value.chars().any(char::is_control) || (required && value.is_empty()) {
        return Err(Error::Invalid(format!("invalid market roster {name}")));
    }
    Ok(value.into())
}

fn sanitize_market_error(value: &str) -> String {
    let value = value
        .chars()
        .filter(|character| !character.is_control())
        .take(240)
        .collect::<String>();
    if value.is_empty() {
        "market capture failed; details suppressed".into()
    } else {
        value
    }
}

fn blocked_market_receipt_reason(
    capture: &screener::market_evidence_store::MarketCapture,
) -> String {
    let summary = capture
        .providers
        .iter()
        .map(|provider| {
            let detail = provider
                .detail
                .as_deref()
                .unwrap_or("provider returned no successful response");
            format!("{} {:?}: {detail}", provider.provider, provider.state)
        })
        .collect::<Vec<_>>()
        .join("; ");
    sanitize_market_error(&format!("no successful provider response; {summary}"))
}

fn market_evidence_replay(
    root: &Path,
    id: &str,
    roster: bool,
    output: Option<&Path>,
) -> Result<()> {
    let archive = MarketEvidenceStore::open_read_only(root)?;
    if roster {
        let report = archive.verify_roster(id)?;
        let stored = archive.roster(id)?;
        let output_value = serde_json::json!({
            "id": id,
            "status": report.status,
            "expected": report.expected,
            "processed": report.processed,
            "captured": report.captured,
            "excluded": report.excluded,
            "failed": report.failed,
            "blocked": report.blocked,
            "pending": report.pending,
            "source_hash": stored.source_hash,
            "rows": stored.rows,
            "network_requests": false,
        });
        let bytes = serde_json::to_vec_pretty(&output_value)?;
        if let Some(path) = output {
            write_export(path, &bytes)?;
        } else {
            emit(
                std::str::from_utf8(&bytes)
                    .map_err(|_| Error::Invalid("roster replay UTF-8".into()))?,
            )?;
        }
    } else {
        let report = archive.verify(id)?;
        if let Some(path) = output {
            archive.export_by_id(id, path)?;
        } else {
            emit(&format!(
                "Verified market receipt {id}: {} providers, {} payloads, {} close observations, {} provider split observations; no network request.\n",
                report.provider_count,
                report.payload_count,
                report.price_row_count,
                report.split_row_count
            ))?;
        }
    }
    Ok(())
}

fn market_evidence_compare(root: &Path, left: &str, right: &str) -> Result<()> {
    let archive = MarketEvidenceStore::open_read_only(root)?;
    let comparison = archive.compare(left, right)?;
    emit(&format!("{}\n", serde_json::to_string_pretty(&comparison)?))
}

fn clear_market_cooldown(root: &Path, selected: MarketProviderArg) -> Result<()> {
    let provider = match selected {
        MarketProviderArg::Fmp => sources::MarketProvider::Fmp,
        MarketProviderArg::TwelveData => sources::MarketProvider::TwelveData,
        MarketProviderArg::Eodhd => sources::MarketProvider::Eodhd,
    };
    let mut archive = MarketEvidenceStore::open(root)?;
    archive.clear_cooldown(provider)?;
    emit(&format!(
        "Cleared persistent {} request cooldown in the local market-evidence store.\n",
        provider.id()
    ))
}

fn refresh_sec_filings(
    root: &Path,
    parent_id: &str,
    history: Option<(&[String], usize)>,
) -> Result<()> {
    let mut store = Store::open(root)?;
    let mut snapshot = store.verify_manifest(parent_id)?;
    if snapshot.mode != model::SnapshotMode::Live
        || snapshot.financial_basis != Some(model::FinancialBasis::SecCompanyFacts)
    {
        return Err(Error::Invalid(
            "filing supplement requires a live SEC snapshot".into(),
        ));
    }
    let bytes = store.payload_bytes(&snapshot.policy_hash)?;
    let policy_text = std::str::from_utf8(&bytes)
        .map_err(|_| Error::Integrity("captured policy is not UTF-8".into()))?;
    let policy: policy::Policy = toml::from_str(policy_text)?;
    policy.validate_filter4()?;
    let start = snapshot.payloads.len();
    snapshot.captured_at = acquisition_time(None)?;
    let mut stage = store.begin_stage()?;
    if let Some((tickers, periods)) = history {
        sources::capture_sec_history(&mut snapshot, &policy, &mut stage, tickers, periods)?;
    } else {
        sources::capture_sec_quarters(&mut snapshot, &policy, &mut stage)?;
    }
    let added = snapshot.payloads.len().saturating_sub(start);
    let id = store.publish_sec_filing_supplement(parent_id, snapshot, &stage)?;
    emit(&format!(
        "SEC filing supplement {id} | parent {parent_id} | new filing receipts {added}\n"
    ))
}

fn derive_sec_snapshot(root: &Path, parent_id: &str, captured_at: &str) -> Result<()> {
    model::validate_timestamp(captured_at)?;
    let mut store = Store::open(root)?;
    let mut snapshot = store.verify_manifest(parent_id)?;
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
    let successful = snapshot
        .attempts
        .iter()
        .filter_map(|attempt| {
            (attempt.state == AttemptState::Success).then_some((
                attempt.subject.as_deref()?,
                &attempt.dataset,
                attempt.source.as_str(),
                attempt.payload_hash.as_deref()?,
            ))
        })
        .collect::<BTreeSet<_>>();
    let mut payloads = BTreeMap::<_, Vec<_>>::new();
    for payload in &snapshot.payloads {
        if let Some(subject) = payload.subject.as_deref()
            && matches!(
                payload.dataset,
                Dataset::SecSubmissions
                    | Dataset::SecCompanyFacts
                    | Dataset::AnnualReport
                    | Dataset::AnnualReportAmendment
                    | Dataset::QuarterlyReport
            )
        {
            payloads.entry(subject).or_default().push(payload);
        }
    }
    let predecessor_subject = format!("cik:{}", sources::XOM_PREDECESSOR_CIK);
    let predecessor = payloads
        .get(predecessor_subject.as_str())
        .map_or(&[][..], Vec::as_slice);
    let predecessor_receipt = |dataset: Dataset| {
        let mut matches = predecessor.iter().copied().filter(|reference| {
            reference.dataset == dataset
                && successful.contains(&(
                    predecessor_subject.as_str(),
                    &reference.dataset,
                    reference.source.as_str(),
                    reference.hash.as_str(),
                ))
        });
        let receipt = matches.next()?;
        matches.next().is_none().then_some(receipt)
    };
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
        let issuer_payloads = payloads
            .get(issuer.id.as_str())
            .map_or(&[][..], Vec::as_slice);
        let candidates: Vec<_> = issuer_payloads
            .iter()
            .filter(|payload| {
                payload.dataset == Dataset::SecCompanyFacts
                    && successful.contains(&(
                        issuer.id.as_str(),
                        &payload.dataset,
                        payload.source.as_str(),
                        payload.hash.as_str(),
                    ))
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
        let payload = archived_payload(&store, reference)?;
        for submissions in issuer_payloads
            .iter()
            .filter(|reference| reference.dataset == Dataset::SecSubmissions)
        {
            // Historical submissions pages share this dataset. The primary
            // issuer response is the one that contains the recent 10-Q list.
            if submissions.source.ends_with(&format!("CIK{cik:0>10}.json"))
                && successful.contains(&(
                    issuer.id.as_str(),
                    &submissions.dataset,
                    submissions.source.as_str(),
                    submissions.hash.as_str(),
                ))
            {
                issuer
                    .filings
                    .extend(sources::companyfacts_quarterly_filings(
                        &archived_payload(&store, submissions)?,
                        cik,
                        &snapshot.as_of,
                    )?);
            }
        }
        issuer.filings.sort();
        issuer.filings.dedup();
        let documents = issuer_payloads.iter().filter(|reference| {
            matches!(
                reference.dataset,
                Dataset::AnnualReport | Dataset::AnnualReportAmendment | Dataset::QuarterlyReport
            ) && successful.contains(&(
                issuer.id.as_str(),
                &reference.dataset,
                reference.source.as_str(),
                reference.hash.as_str(),
            ))
        });
        let documents = documents
            .map(|reference| archived_payload(&store, reference))
            .collect::<Result<Vec<_>>>()?;
        let predecessor_mapping = if cik == sources::XOM_SUCCESSOR_CIK
            && let Some(facts) = predecessor_receipt(Dataset::SecCompanyFacts)
            && let Some(submissions) = predecessor_receipt(Dataset::SecSubmissions)
        {
            let predecessor_documents = predecessor
                .iter()
                .copied()
                .filter(|reference| {
                    matches!(
                        reference.dataset,
                        Dataset::AnnualReport
                            | Dataset::AnnualReportAmendment
                            | Dataset::QuarterlyReport
                    ) && successful.contains(&(
                        predecessor_subject.as_str(),
                        &reference.dataset,
                        reference.source.as_str(),
                        reference.hash.as_str(),
                    ))
                })
                .map(|reference| archived_payload(&store, reference))
                .collect::<Result<Vec<_>>>()?;
            sources::map_xom_successor_history(
                issuer,
                &sources::XomPredecessorEvidence {
                    successor_company_facts: &payload,
                    successor_documents: &documents,
                    predecessor_company_facts: &archived_payload(&store, facts)?,
                    predecessor_submissions: &archived_payload(&store, submissions)?,
                    predecessor_documents: &predecessor_documents,
                },
                &snapshot.as_of,
            )?
        } else {
            None
        };
        let mapped = match predecessor_mapping.map_or_else(
            || {
                sources::map_companyfacts_annual_with_documents(
                    &payload,
                    issuer.cik.as_deref().ok_or_else(|| {
                        Error::Integrity("SEC issuer CIK changed during derivation".into())
                    })?,
                    &issuer.filings,
                    &documents,
                    &snapshot.as_of,
                )
            },
            Ok,
        ) {
            Ok(mapped) => mapped,
            Err(Error::Integrity(reason)) => return Err(Error::Integrity(reason)),
            Err(
                error @ (Error::Limit(_) | Error::Invalid(_) | Error::Source(_) | Error::Json(_)),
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
        sources::record_mapping_gaps(&mut mapping_gaps, &issuer.id, &mapped.gaps)?;
    }
    snapshot.gaps.retain(|gap| {
        !(gap.dataset == Dataset::SecCompanyFacts
            && (gap.code.starts_with("sec_companyfacts_")
                || gap.code.starts_with("sec_fact_")
                || gap.code == "sec_identity_missing"))
            && !(gap.dataset == Dataset::Income && gap.code == "independent_feed_not_captured")
    });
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

fn archived_payload(store: &Store, reference: &model::PayloadRef) -> Result<RawPayload> {
    let raw = RawPayload::new(
        &reference.source,
        reference.dataset.clone(),
        reference.subject.clone(),
        &reference.retrieved_at,
        store.payload_bytes(&reference.hash)?,
    )?;
    if &raw.reference != reference {
        return Err(Error::Integrity(
            "archived SEC payload differs from its receipt".into(),
        ));
    }
    Ok(raw)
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
        } => emit(&report::summary(
            &snapshot,
            &store.verify_manifest(&snapshot)?,
        )?),
        Command::Explain {
            target:
                Target {
                    snapshot: Some(snapshot),
                    ..
                },
            ticker,
            full,
        } => {
            let data = store.verify_manifest(&snapshot)?;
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
            let data = store.verify_manifest(&snapshot)?;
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
) -> Result<String> {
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
            emit(&report::summary(&id, &store.verify_manifest(&id)?)?)?;
            Ok(id)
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

const MAX_F4_BYTES: u64 = 256 * 1024 * 1024;

fn owner_inputs(cape: Option<&str>, source: Option<String>) -> Result<OwnerInputs> {
    let cape = match cape {
        Some(text) => {
            let value = rust_decimal::Decimal::from_str_exact(text.trim())
                .map_err(|_| Error::Invalid("--cape must be a decimal number".into()))?;
            if value <= rust_decimal::Decimal::ZERO || value > rust_decimal::Decimal::from(200) {
                return Err(Error::Invalid("--cape must be between 0 and 200".into()));
            }
            Some(value)
        }
        None => None,
    };
    Ok(OwnerInputs {
        cape,
        cape_source: source,
    })
}

fn read_bounded(path: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_F4_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_F4_BYTES {
        return Err(Error::Limit(format!("{} is too large", path.display())));
    }
    Ok(bytes)
}

fn read_f4(path: &Path) -> Result<F4Run> {
    Ok(serde_json::from_slice(&read_bounded(path)?)?)
}

fn read_optional_f4_file(path: &Path) -> Result<Option<Vec<u8>>> {
    match read_bounded(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(Error::Io(error)) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// The most recent earlier weekly directory (named YYYY-MM-DD) with an f4.json.
fn previous_week(weekly_root: &Path, as_of: &str, policy_hash: &str) -> Result<Option<F4Run>> {
    let entries = match std::fs::read_dir(weekly_root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut dates = Vec::new();
    for (index, entry) in entries.enumerate() {
        if index >= 10_000 {
            return Err(Error::Limit("weekly report directory count".into()));
        }
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if model::validate_date(&name).is_ok() && name.as_str() < as_of {
            dates.push(name);
        }
    }
    dates.sort_unstable();
    for date in dates.into_iter().rev() {
        let path = weekly_root.join(&date).join(F4_FILE);
        match read_f4(&path) {
            Ok(previous) if comparable_filter4(&previous, as_of, policy_hash) => {
                if previous.as_of != date {
                    return Err(Error::Integrity(
                        "prior Filter 4 date differs from its weekly directory".into(),
                    ));
                }
                return Ok(Some(previous));
            }
            Ok(_) => {}
            Err(Error::Io(error)) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(None)
}

fn report_json(value: &impl serde::Serialize) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    Ok(bytes)
}

struct F4Evidence<'a> {
    previous: Option<&'a F4Run>,
    owner: &'a OwnerInputs,
    context: Option<&'a F4Context>,
}

fn comparable_filter4(previous: &F4Run, as_of: &str, policy_hash: &str) -> bool {
    previous.as_of.as_str() < as_of
        && previous.policy_hash == policy_hash
        && previous.schema_version == screener::filter4::F4_SCHEMA_VERSION
        && previous.engine_version == ENGINE_VERSION
}

#[derive(Clone, Copy)]
enum SnapshotStorage {
    Monolithic,
    Partitioned,
}

impl SnapshotStorage {
    fn from_flag(partitioned: bool) -> Self {
        if partitioned {
            Self::Partitioned
        } else {
            Self::Monolithic
        }
    }

    fn load_full_snapshot(self, root: &Path, snapshot_id: &str) -> Result<model::Snapshot> {
        match self {
            Self::Partitioned => {
                let pstore =
                    screener::partitioned_store::PartitionedStore::open(&root.join("partitioned"))?;
                pstore.materialize_snapshot(snapshot_id)
            }
            Self::Monolithic => {
                let store = Store::open_read_only(root)?;
                store.verify_manifest(snapshot_id)
            }
        }
    }
}

enum BulkZipInputs<'a> {
    Submissions(&'a Path),
    CompanyFacts(&'a Path),
    Both {
        submissions: &'a Path,
        companyfacts: &'a Path,
    },
}

impl<'a> BulkZipInputs<'a> {
    fn parse(submissions: Option<&'a Path>, companyfacts: Option<&'a Path>) -> Result<Self> {
        match (submissions, companyfacts) {
            (Some(submissions), Some(companyfacts)) => Ok(Self::Both {
                submissions,
                companyfacts,
            }),
            (Some(submissions), None) => Ok(Self::Submissions(submissions)),
            (None, Some(companyfacts)) => Ok(Self::CompanyFacts(companyfacts)),
            (None, None) => Err(Error::Invalid(
                "provide at least one of --submissions-zip or --companyfacts-zip".into(),
            )),
        }
    }
}

enum VerifyScope<'a> {
    All,
    Issuer(&'a str),
}

struct Stage1CliRequest<'a> {
    root: &'a Path,
    snapshot_id: &'a str,
    policy_path: &'a Path,
    output_dir: &'a Path,
    storage: SnapshotStorage,
    data_incomplete: screener::funnel::DataIncompletePolicy,
    owner: &'a OwnerInputs,
    context: Option<&'a F4Context>,
}

struct Stage2CliRequest<'a> {
    root: &'a Path,
    snapshot_id: &'a str,
    stage1_path: &'a Path,
    policy_path: &'a Path,
    output_dir: &'a Path,
    storage: SnapshotStorage,
    owner: &'a OwnerInputs,
    context: Option<&'a F4Context>,
}

fn run_f4_stage1(req: &Stage1CliRequest<'_>) -> Result<()> {
    let (policy, policy_bytes) = policy::load(req.policy_path)?;
    let policy_hash = model::sha256(&policy_bytes);
    let snapshot = req.storage.load_full_snapshot(req.root, req.snapshot_id)?;
    let inputs = screener::funnel::StageInputs {
        snapshot: &snapshot,
        snapshot_id: req.snapshot_id,
        policy: &policy,
        policy_hash: &policy_hash,
        owner: req.owner,
        context: req.context,
        prior: None,
    };
    let options = screener::funnel::Stage1Options {
        data_incomplete: req.data_incomplete,
    };
    let result = screener::funnel::run_stage1_with_options(&inputs, options)?;
    let plan = screener::funnel::plan_stage2_filings(&result);
    std::fs::create_dir_all(req.output_dir)?;
    write_atomic(&req.output_dir.join("stage1.json"), &report_json(&result)?)?;
    write_atomic(
        &req.output_dir.join("stage2-filing-plan.json"),
        &report_json(&plan)?,
    )?;
    emit(&format!(
        "Stage 1 funnel complete: {} survivor(s), {} rejected (of {} issuer(s)); {} Stage 2 filing target(s).\n",
        result.telemetry.survivor_count,
        result.telemetry.rejected_count,
        result.telemetry.total_issuers,
        plan.len(),
    ))
}

fn run_f4_stage2(req: &Stage2CliRequest<'_>) -> Result<()> {
    let (policy, policy_bytes) = policy::load(req.policy_path)?;
    let policy_hash = model::sha256(&policy_bytes);
    let stage1: screener::funnel::Stage1FunnelResult =
        serde_json::from_slice(&read_bounded(req.stage1_path)?)?;
    // Full-universe snapshot preserves exact Step 0 percentile ranks & cutoffs;
    // Stage2Gate then restricts output securities & ReviewItems strictly to survivors.
    let snapshot = req.storage.load_full_snapshot(req.root, req.snapshot_id)?;
    let inputs = screener::funnel::StageInputs {
        snapshot: &snapshot,
        snapshot_id: req.snapshot_id,
        policy: &policy,
        policy_hash: &policy_hash,
        owner: req.owner,
        context: req.context,
        prior: None,
    };
    let run = screener::funnel::run_stage2_survivor_review(&inputs, &stage1)?.run;
    let f4_bytes = report_json(&run)?;
    let review_bytes = report_json(&run.review_items)?;
    let report = screener::weekly::render(&run, None, None)?;
    let publication = Publication::lock(req.output_dir)?;
    let bundle = [
        (F4_FILE, f4_bytes.as_slice()),
        (REVIEW_FILE, review_bytes.as_slice()),
        (REPORT_FILE, report.as_bytes()),
    ];
    publication.publish(&bundle)?;
    emit(&format!(
        "Stage 2 survivor review published: {} survivor security(ies), {} review item(s).\n",
        run.securities.len(),
        run.review_items.len(),
    ))
}

fn run_sec_bulk_ingest(
    root: &Path,
    as_of: &str,
    inputs: BulkZipInputs<'_>,
    captured_at: Option<String>,
) -> Result<()> {
    model::validate_date(as_of)?;
    let updated_at = acquisition_time(captured_at)?;
    let mut bulk = screener::sources::sec_bulk::SecBulkStore::open(&root.join("sec_bulk.sqlite3"))?;
    let (sub_path, cf_path) = match inputs {
        BulkZipInputs::Submissions(p) => (Some(p), None),
        BulkZipInputs::CompanyFacts(p) => (None, Some(p)),
        BulkZipInputs::Both {
            submissions,
            companyfacts,
        } => (Some(submissions), Some(companyfacts)),
    };
    if let Some(path) = sub_path {
        let stats =
            bulk.ingest_submissions_zip(path, as_of, &updated_at, "local:submissions.zip")?;
        emit(&format!(
            "Submissions bulk ingest: {} issuer(s), {} filing(s), {} skipped.\n",
            stats.issuers_processed, stats.filings_upserted, stats.skipped_entries
        ))?;
    }
    if let Some(path) = cf_path {
        let stats = bulk.ingest_companyfacts_zip(path, &updated_at, "local:companyfacts.zip")?;
        emit(&format!(
            "CompanyFacts bulk ingest: {} issuer(s), {} fact(s), {} skipped.\n",
            stats.issuers_processed, stats.facts_upserted, stats.skipped_entries
        ))?;
    }
    Ok(())
}

fn run_sec_daily_delta(
    index_file: &Path,
    index_date: &str,
    since: Option<&str>,
    as_of: &str,
) -> Result<()> {
    let bytes = read_bounded(index_file)?;
    let delta = screener::sources::sec_bulk::parse_daily_index(&bytes, index_date, since, as_of)?;
    let json = String::from_utf8(report_json(&delta)?)
        .map_err(|_| Error::Invalid("daily delta JSON was not valid UTF-8".into()))?;
    emit(&json)
}

fn run_partition_snapshot(root: &Path, snapshot_id: &str) -> Result<()> {
    let store = Store::open_read_only(root)?;
    let snapshot = store.verify_manifest(snapshot_id)?;
    let mut pstore =
        screener::partitioned_store::PartitionedStore::open(&root.join("partitioned"))?;
    let partitioned_id = pstore.publish_snapshot(&snapshot)?;
    let report = pstore.verify_all(&partitioned_id)?;
    emit(&format!(
        "Partitioned snapshot: {partitioned_id}\nMerkle root: {}\nIssuers: {}, Verified market objects: {}\n",
        report.merkle_root, report.issuer_count, report.verified_market_objects
    ))
}

fn run_verify_partition(root: &Path, snapshot_id: &str, scope: VerifyScope<'_>) -> Result<()> {
    let pstore = screener::partitioned_store::PartitionedStore::open(&root.join("partitioned"))?;
    match scope {
        VerifyScope::Issuer(issuer_id) => {
            let (issuer_part, market_part) = pstore.load_issuer_bundle(snapshot_id, issuer_id)?;
            emit(&format!(
                "Verified issuer partition {}: {} ({} security listing(s)).\n",
                issuer_part.issuer.id,
                issuer_part.issuer.name,
                market_part.securities.len()
            ))
        }
        VerifyScope::All => {
            let report = pstore.verify_all(snapshot_id)?;
            emit(&format!(
                "Verified partitioned snapshot {}: merkle_root={}, {} issuer(s), {} verified market object(s).\n",
                snapshot_id,
                report.merkle_root,
                report.issuer_count,
                report.verified_market_objects
            ))
        }
    }
}

fn run_filter4(
    root: &Path,
    snapshot_id: &str,
    policy_path: &Path,
    output_dir: &Path,
    evidence: F4Evidence<'_>,
) -> Result<()> {
    let (policy, policy_bytes) = policy::load(policy_path)?;
    let store = Store::open_read_only(root)?;
    let snapshot = store.verify_manifest(snapshot_id)?;
    let policy_hash = model::sha256(&policy_bytes);
    let automatic = if let Some(explicit_previous) = evidence.previous {
        if !comparable_filter4(explicit_previous, &snapshot.as_of, &policy_hash) {
            return Err(Error::Invalid(
                "--previous Filter 4 report is not comparable to this snapshot (date or policy mismatch)".into(),
            ));
        }
        None
    } else {
        previous_week(&root.join("weekly"), &snapshot.as_of, &policy_hash)?
    };
    let previous = evidence.previous.or(automatic.as_ref());
    if let Some(previous) = previous {
        let captured = store.verify_manifest(&previous.snapshot_id)?;
        if captured.as_of != previous.as_of {
            return Err(Error::Integrity(
                "prior Filter 4 report date differs from its archived snapshot".into(),
            ));
        }
    }
    let run = screener::filter4::evaluate_weekly(
        &snapshot,
        snapshot_id,
        &policy,
        &policy_hash,
        evidence.owner,
        evidence.context,
        previous,
    )?;
    let f4_bytes = report_json(&run)?;
    let review_bytes = report_json(&run.review_items)?;
    let previous_bytes = previous.map(report_json).transpose()?;
    let publication = Publication::lock(output_dir)?;
    let visible = publication.visible();
    let selected = read_optional_f4_file(&visible.join(F4_FILE))?;
    let mut answers = None;
    let mut saved_answers = None;
    if let Some(selected) = selected {
        let selected_run: F4Run = serde_json::from_slice(&selected)?;
        if selected_run.as_of == run.as_of && selected_run.snapshot_id != run.snapshot_id {
            let earlier = store.verify_manifest(&selected_run.snapshot_id)?;
            if parse_rfc3339(&earlier.captured_at)? > parse_rfc3339(&snapshot.captured_at)? {
                return Err(Error::Invalid(
                    "choose a separate report directory to replay an older capture for the same date"
                        .into(),
                ));
            }
        }
        if selected == f4_bytes {
            saved_answers = read_optional_f4_file(&visible.join(ANSWERS_FILE))?;
            if let Some(bytes) = saved_answers.as_deref() {
                let attached = serde_json::from_slice(bytes)?;
                screener::weekly::validate_answers(&run, &model::sha256(&f4_bytes), &attached)?;
                answers = Some(attached);
            }
        }
    }
    let report = screener::weekly::render(&run, previous, answers.as_ref())?;
    let mut bundle: Vec<(&str, &[u8])> = vec![
        (F4_FILE, &f4_bytes),
        (REVIEW_FILE, &review_bytes),
        (REPORT_FILE, report.as_bytes()),
    ];
    if let Some(bytes) = previous_bytes.as_deref() {
        bundle.push((PREVIOUS_FILE, bytes));
    }
    if let Some(bytes) = saved_answers.as_deref() {
        bundle.push((ANSWERS_FILE, bytes));
    }
    publication.publish(&bundle)?;
    let mut summary = format!(
        "Filter 4 run for {} written to {}\nf4.json SHA-256: {}\n",
        run.as_of,
        output_dir.display(),
        model::sha256(&f4_bytes)
    );
    for (status, count) in &run.status_counts {
        summary.push_str(&format!("  {status}: {count}\n"));
    }
    summary.push_str(&format!(
        "Review items: {} ({} blocking)\n",
        run.review_items.len(),
        run.review_items.iter().filter(|item| item.blocking).count()
    ));
    if let Some(cash) = &run.cash_recommendation {
        summary.push_str(cash);
        summary.push('\n');
    }
    emit(&summary)
}

fn attach_answers(dir: &Path, answers_path: &Path) -> Result<()> {
    let answers: screener::weekly::ReviewAnswers =
        serde_json::from_slice(&read_bounded(answers_path)?)?;
    let publication = Publication::lock(dir)?;
    let visible = publication.visible();
    let f4_bytes = read_bounded(&visible.join(F4_FILE))?;
    let run: F4Run = serde_json::from_slice(&f4_bytes)?;
    screener::weekly::validate_answers(&run, &model::sha256(&f4_bytes), &answers)?;
    let previous_bytes = read_optional_f4_file(&visible.join(PREVIOUS_FILE))?;
    let previous = previous_bytes
        .as_deref()
        .map(serde_json::from_slice::<F4Run>)
        .transpose()?;
    let report = screener::weekly::render(&run, previous.as_ref(), Some(&answers))?;
    let answer_bytes = report_json(&answers)?;
    let review_bytes = report_json(&run.review_items)?;
    let mut bundle: Vec<(&str, &[u8])> = vec![
        (F4_FILE, &f4_bytes),
        (REVIEW_FILE, &review_bytes),
        (REPORT_FILE, report.as_bytes()),
        (ANSWERS_FILE, &answer_bytes),
    ];
    if let Some(bytes) = previous_bytes.as_deref() {
        bundle.push((PREVIOUS_FILE, bytes));
    }
    publication.publish(&bundle)?;
    emit(&format!(
        "Attached {} answers; report updated at {}\n",
        answers.answers.len(),
        dir.join(REPORT_FILE).display()
    ))
}

fn run_full_us(
    root: &Path,
    as_of: Option<&str>,
    policy_path: &Path,
    shiller_endpoint: Option<&str>,
    max_tickers: usize,
    include_adrs: bool,
) -> Result<()> {
    let resolved_as_of = match as_of {
        Some(value) => {
            model::validate_date(value)?;
            value.to_owned()
        }
        None => {
            let today = current_eastern_date()?;
            screener::calendar::last_session_before(&today)?
        }
    };
    let captured_at = acquisition_time(None)?;
    let (policy, policy_bytes) = policy::load(policy_path)?;
    policy.validate_filter4()?;
    let policy_hash = model::sha256(&policy_bytes);
    let mut universe_filter = sources::us_universe::UsUniverseFilterConfig::default();
    if include_adrs || policy.filter4.include_foreign_private_issuers {
        universe_filter.foreign_issuers = sources::us_universe::ForeignIssuerPolicy::Include;
    }
    let endpoint =
        shiller_endpoint.unwrap_or(sources::macro_valuation::DEFAULT_SHILLER_XLS_ENDPOINT);
    let sec_bulk_path = root.join("sec_bulk.sqlite3");
    let config = sources::FullUsLiveConfig {
        as_of: &resolved_as_of,
        captured_at: &captured_at,
        policy_hash: &policy_hash,
        shiller_endpoint: endpoint,
        max_tickers,
        universe_filter,
        sec_bulk_db: sec_bulk_path.exists().then_some(sec_bulk_path.as_path()),
    };
    let mut store = Store::open(root)?;
    let mut stage = store.begin_stage()?;
    let mut output = sources::acquire_full_us_live_staged(&config, &policy, Some(&mut stage))?;
    let policy_raw = RawPayload::new(
        "local:policy.toml",
        Dataset::Policy,
        None,
        &captured_at,
        policy_bytes,
    )?;
    output
        .snapshot
        .payloads
        .push(stage.put_payload(&policy_raw)?);
    output.snapshot.attempts.push(policy_attempt(&policy_hash));
    let mut partitioned =
        screener::partitioned_store::PartitionedStore::open(&root.join("partitioned"))?;
    let snapshot_id = partitioned.publish_snapshot(&output.snapshot)?;
    let manifest = partitioned.load_manifest(&snapshot_id)?;
    let owner_inputs = screener::filter4::OwnerInputs::default();
    let stage1 = screener::funnel::run_stage1(&screener::funnel::StageInputs {
        snapshot: &output.snapshot,
        snapshot_id: &snapshot_id,
        policy: &policy,
        policy_hash: &policy_hash,
        owner: &owner_inputs,
        context: None,
        prior: None,
    })?;
    let archived_payload_refs = output.snapshot.payloads.len();
    let archive_snapshot_id = store.publish_staged(output.snapshot, &stage)?;
    let mut incomplete_reasons = std::collections::BTreeMap::<String, usize>::new();
    for rejection in &stage1.rejections {
        if rejection.rejection_code == screener::funnel::Stage1RejectionCode::DataIncomplete {
            for reason in &rejection.reasons {
                let key: String = reason.chars().take(140).collect();
                let slot = incomplete_reasons.entry(key).or_insert(0);
                *slot = slot.saturating_add(1);
            }
        }
    }
    let report = serde_json::json!({
        "as_of": resolved_as_of,
        "archive_snapshot_id": archive_snapshot_id,
        "snapshot_id": snapshot_id,
        "merkle_root": manifest.merkle_root,
        "verified_issuer_objects": manifest.leaves.len(),
        "verified_market_objects": manifest.leaves.len(),
        "archived_payload_refs": archived_payload_refs,
        "discovered_operating_equities": output.discovery.listings.len(),
        "excluded_non_operating": output.discovery.excluded.len(),
        "post_enrichment_excluded": output.post_enrichment_excluded,
        "cik_groups": output.discovery.groups.len(),
        "requested_alpaca_tickers": output.requested_tickers,
        "priced_alpaca_tickers": output.priced_tickers,
        "macro_summary": output.macro_summary,
        "stage1_issuers": stage1.telemetry.total_issuers,
        "stage1_securities": stage1.telemetry.total_securities,
        "stage1_survivors": stage1.survivors.len(),
        "stage1_status_counts": stage1.telemetry.status_counts,
        "stage1_rejection_counts": stage1.telemetry.rejection_code_counts,
        "stage1_data_incomplete_reasons": incomplete_reasons,
    });
    emit(&format!("{}\n", serde_json::to_string_pretty(&report)?))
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

fn current_eastern_date() -> Result<String> {
    eastern_date_for(time::OffsetDateTime::now_utc())
}

fn eastern_date_for(now_utc: time::OffsetDateTime) -> Result<String> {
    let year = now_utc.year();
    let dst_start_date = nth_sunday_of_month(year, time::Month::March, 2)?;
    let dst_end_date = nth_sunday_of_month(year, time::Month::November, 1)?;
    let dst_start_time =
        time::Time::from_hms(7, 0, 0).map_err(|error| Error::Invalid(error.to_string()))?;
    let dst_end_time =
        time::Time::from_hms(6, 0, 0).map_err(|error| Error::Invalid(error.to_string()))?;
    let dst_start_utc = time::PrimitiveDateTime::new(dst_start_date, dst_start_time).assume_utc();
    let dst_end_utc = time::PrimitiveDateTime::new(dst_end_date, dst_end_time).assume_utc();
    let offset_hours: i8 = if now_utc >= dst_start_utc && now_utc < dst_end_utc {
        -4
    } else {
        -5
    };
    let offset = time::UtcOffset::from_hms(offset_hours, 0, 0)
        .map_err(|error| Error::Invalid(error.to_string()))?;
    let format = time::format_description::parse_borrowed::<2>("[year]-[month]-[day]")
        .map_err(|error| Error::Invalid(error.to_string()))?;
    now_utc
        .to_offset(offset)
        .date()
        .format(&format)
        .map_err(|error| Error::Invalid(error.to_string()))
}

fn nth_sunday_of_month(year: i32, month: time::Month, nth: u8) -> Result<time::Date> {
    let first = time::Date::from_calendar_date(year, month, 1)
        .map_err(|error| Error::Invalid(error.to_string()))?;
    let days_to_sunday: u8 = match first.weekday() {
        time::Weekday::Sunday => 0,
        time::Weekday::Monday => 6,
        time::Weekday::Tuesday => 5,
        time::Weekday::Wednesday => 4,
        time::Weekday::Thursday => 3,
        time::Weekday::Friday => 2,
        time::Weekday::Saturday => 1,
    };
    let base: u8 = match nth {
        1 => 1,
        2 => 8,
        _ => return Err(Error::Invalid("unsupported Sunday ordinal".into())),
    };
    let day = base.saturating_add(days_to_sunday);
    time::Date::from_calendar_date(year, month, day)
        .map_err(|error| Error::Invalid(error.to_string()))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| Error::Invalid("atomic output path requires a file name".into()))?;
    let temp_path = path.with_file_name(format!(".{file_name}.tmp.{}", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&temp_path)?;
    if let Err(error) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        drop(file);
        if let Err(cleanup_error) = std::fs::remove_file(&temp_path) {
            return Err(Error::Invalid(format!(
                "could not finish {} ({error}) or remove temporary file ({cleanup_error})",
                path.display()
            )));
        }
        return Err(Error::Io(error));
    }
    drop(file);
    if let Err(error) = std::fs::rename(&temp_path, path) {
        if let Err(cleanup_error) = std::fs::remove_file(&temp_path) {
            return Err(Error::Invalid(format!(
                "could not publish {} ({error}) or remove temporary file ({cleanup_error})",
                path.display()
            )));
        }
        return Err(Error::Io(error));
    }
    Ok(())
}

fn write_export(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    if let Err(error) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        drop(file);
        if let Err(cleanup_error) = std::fs::remove_file(path) {
            return Err(Error::Invalid(format!(
                "could not finish export {} ({error}) or remove partial output ({cleanup_error})",
                path.display()
            )));
        }
        return Err(Error::Io(error));
    }
    Ok(())
}

#[cfg(test)]
mod market_evidence_cli_tests {
    use super::*;

    #[test]
    fn market_capture_time_rejects_future_but_allows_fixed_past_timestamp() {
        assert!(validate_market_capture_time("2999-01-01T00:00:00Z").is_err());
        assert!(validate_market_capture_time("2000-01-01T00:00:00Z").is_ok());
    }

    #[test]
    fn dated_roster_marks_cash_and_contra_without_quote_requests() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let path = directory.path().join("members.csv");
        std::fs::write(
            &path,
            "ticker,name,asset_type,as_of\nAAPL,Apple Inc,equity,2026-12-07\n-,US Dollar,cash,2026-12-07\n2602335D,Example Contra,contra,2026-12-07\n",
        )
        .expect("write roster");
        let (raw, rows) = read_market_roster(&path, "2026-12-07").expect("read dated roster");
        assert!(!raw.is_empty());
        assert_eq!(rows.len(), 3);
        assert!(rows.first().is_some_and(|row| row.equity));
        assert!(rows.get(1).is_some_and(|row| {
            !row.equity
                && row
                    .reason
                    .as_deref()
                    .is_some_and(|reason| reason.contains("cash"))
        }));
        assert!(rows.get(2).is_some_and(|row| {
            !row.equity
                && row
                    .reason
                    .as_deref()
                    .is_some_and(|reason| reason.contains("contra"))
        }));
    }

    #[test]
    fn roster_rejects_mixed_dates_and_bad_headers() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let path = directory.path().join("members.csv");
        std::fs::write(
            &path,
            "ticker,name,asset_type,as_of\nAAPL,Apple Inc,equity,2026-12-06\n",
        )
        .expect("write roster");
        assert!(read_market_roster(&path, "2026-12-07").is_err());
        std::fs::write(&path, "ticker,name\nAAPL,Apple Inc\n").expect("write bad roster");
        assert!(read_market_roster(&path, "2026-12-07").is_err());
    }
}
