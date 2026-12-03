#![forbid(unsafe_code)]
#![deny(unused_must_use)]

use std::{
    fs::OpenOptions,
    io::{self, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

use clap::{Parser, Subcommand, ValueEnum};
use screener::{
    error::{Error, Result},
    model::{self, AttemptState, Dataset, FetchAttempt, RawPayload},
    policy, report,
    sources::{self, RefreshOptions, SecTextMode},
    store::Store,
};

#[derive(Debug, Parser)]
#[command(
    version,
    about = "Seven-filter screener — snapshot slice (no investment calculations yet)"
)]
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
    },
    /// Inspect source coverage. Calculation and research qualification start in later slices.
    Coverage {
        #[arg(long)]
        snapshot: String,
    },
    /// Inspect one listed share class; --full writes a complete structured record.
    Explain {
        #[arg(long)]
        snapshot: String,
        #[arg(long)]
        ticker: String,
        #[arg(long)]
        full: Option<PathBuf>,
    },
    /// Verify stored bytes and write the canonical snapshot with no network request.
    Replay {
        #[arg(long)]
        snapshot: String,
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
        #[arg(long)]
        snapshot: String,
        #[arg(long)]
        output: PathBuf,
        #[arg(long, value_enum, default_value_t = ExportFormat::Json)]
        format: ExportFormat,
    },
    /// List up to twenty published snapshots.
    Snapshots,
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
            sec_text,
        } => {
            let captured_at = acquisition_time(captured_at)?;
            let options = RefreshOptions {
                as_of,
                captured_at,
                fixture,
                etf_holdings,
                sec_text: if sec_text {
                    SecTextMode::Fetch
                } else {
                    SecTextMode::IndexOnly
                },
            };
            refresh(&cli.store, &policy, &options)
        }
        other => read_command(&cli.store, other),
    }
}

fn read_command(root: &Path, command: Command) -> Result<()> {
    let store = Store::open_read_only(root)?;
    match command {
        Command::Coverage { snapshot } => {
            emit(&report::summary(&snapshot, &store.verify(&snapshot)?)?)
        }
        Command::Explain {
            snapshot,
            ticker,
            full,
        } => {
            let data = store.verify(&snapshot)?;
            if let Some(path) = full {
                write_export(&path, &report::explanation_json(&snapshot, &data, &ticker)?)?;
            }
            emit(&report::explain(&snapshot, &data, &ticker)?)
        }
        Command::Replay { snapshot, output } => {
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
            snapshot,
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
        Command::Refresh { .. } => Err(Error::Invalid(
            "refresh requires the acquisition path".into(),
        )),
    }
}

fn refresh(root: &Path, policy_path: &Path, options: &RefreshOptions) -> Result<()> {
    model::validate_date(&options.as_of)?;
    model::validate_timestamp(&options.captured_at)?;
    let (policy, bytes) = policy::load(policy_path)?;
    let hash = model::sha256(&bytes);
    let raw = RawPayload::new(
        "local:policy.toml",
        Dataset::Policy,
        None,
        &options.captured_at,
        bytes,
    )?;
    let attempt = policy_attempt(&hash);
    match sources::refresh(options, &policy, &hash) {
        Ok(mut draft) => {
            draft.snapshot.payloads.push(raw.reference.clone());
            draft.payloads.push(raw);
            draft.snapshot.attempts.push(attempt);
            let mut store = Store::open(root)?;
            let id = store.publish(draft)?;
            emit(&report::summary(&id, &store.verify(&id)?)?)
        }
        Err(Error::RefreshBlocked {
            reason,
            mut evidence,
        }) => {
            evidence.payloads.push(raw);
            evidence.attempts.push(attempt);
            let id = Store::open(root)?.record_failure(*evidence)?;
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
