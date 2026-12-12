//! `screener f4-dossier`: fetch the latest 10-K/10-Q for Stage 1 survivors and
//! write one deterministic evidence dossier per ticker.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use screener::{
    dossier::{
        build::{assemble, build_filing, render_json},
        claims::{ClaimsReport, ClaimsStatus, propose_claims},
        select::select_filings,
        types::{DOSSIER_SCHEMA_VERSION, Dossier},
    },
    error::{Error, Result},
    funnel::Stage2FilingTarget,
    model, policy,
    sources::SecDocumentFetcher,
};
use serde::Serialize;

pub(super) struct DossierRequest<'a> {
    pub plan: &'a Path,
    pub f4: &'a Path,
    pub sector_group: &'a str,
    pub tickers: &'a [String],
    pub limit: usize,
    pub force: bool,
    pub policy_path: &'a Path,
    pub output_dir: &'a Path,
}

#[derive(Serialize)]
struct IndexRow {
    ticker: String,
    issuer_id: String,
    status: &'static str,
    detail: String,
    filings: usize,
}

pub(super) fn run(req: &DossierRequest<'_>) -> Result<()> {
    let (policy, _) = policy::load(req.policy_path)?;
    let plan: Vec<Stage2FilingTarget> = serde_json::from_slice(&super::read_bounded(req.plan)?)?;
    let f4 = super::read_f4(req.f4)?;
    let groups: BTreeMap<&str, &str> = f4
        .securities
        .iter()
        .map(|security| (security.issuer_id.as_str(), security.sector_group.as_str()))
        .collect();
    let wanted: BTreeSet<String> = req
        .tickers
        .iter()
        .map(|ticker| ticker.to_ascii_uppercase())
        .collect();
    let mut targets: Vec<(String, &Stage2FilingTarget)> = plan
        .iter()
        .filter(|target| groups.get(target.issuer_id.as_str()).copied() == Some(req.sector_group))
        .filter_map(|target| {
            let ticker = target.tickers.iter().min()?.to_ascii_uppercase();
            (wanted.is_empty() || wanted.contains(&ticker)).then_some((ticker, target))
        })
        .collect();
    targets.sort_by(|left, right| left.0.cmp(&right.0));
    targets.truncate(req.limit);
    std::fs::create_dir_all(req.output_dir)?;
    let mut fetcher = SecDocumentFetcher::live(&policy);
    let mut index = Vec::new();
    for (ticker, target) in &targets {
        let path = req.output_dir.join(format!("{ticker}.dossier.json"));
        if path.exists() && !req.force {
            index.push(row(ticker, target, "skipped_existing", String::new(), 0));
            continue;
        }
        match build_one(&mut fetcher, ticker, target, &f4.as_of) {
            Ok((bytes, filings)) => {
                super::write_atomic(&path, &bytes)?;
                index.push(row(ticker, target, "ok", String::new(), filings));
            }
            Err(error) => index.push(row(ticker, target, "error", error.to_string(), 0)),
        }
    }
    super::write_atomic(
        &req.output_dir.join("dossier-index.json"),
        &serde_json::to_vec_pretty(&index)?,
    )?;
    let count = |status: &str| index.iter().filter(|row| row.status == status).count();
    super::emit(&format!(
        "Dossiers: {} written, {} skipped, {} failed of {} survivor(s) in sector group {}.\n",
        count("ok"),
        count("skipped_existing"),
        count("error"),
        index.len(),
        req.sector_group,
    ))
}

fn row(
    ticker: &str,
    target: &Stage2FilingTarget,
    status: &'static str,
    detail: String,
    filings: usize,
) -> IndexRow {
    IndexRow {
        ticker: ticker.into(),
        issuer_id: target.issuer_id.clone(),
        status,
        detail,
        filings,
    }
}

fn build_one(
    fetcher: &mut SecDocumentFetcher,
    ticker: &str,
    target: &Stage2FilingTarget,
    as_of: &str,
) -> Result<(Vec<u8>, usize)> {
    model::validate_date(as_of)?;
    let submissions = fetcher.submissions(&target.cik)?;
    let selected = select_filings(&submissions, &target.cik, as_of)?;
    if selected.is_empty() {
        return Err(Error::Source(
            "no 10-K or 10-Q in the recent filings window".into(),
        ));
    }
    let mut filings = Vec::new();
    for meta in selected {
        let bytes = fetcher.document(
            &target.cik,
            &meta.accession,
            &meta.primary_document,
            meta.form == "10-Q",
        )?;
        filings.push(build_filing(meta, &bytes, &target.cik));
    }
    let count = filings.len();
    let dossier = assemble(ticker, &target.cik, &target.issuer_id, filings);
    Ok((render_json(&dossier)?, count))
}

/// `screener f4-claims`: derive reviewer-facing `current_claims` proposals from
/// every dossier in a directory.
pub(super) fn run_claims(dossier_dir: &Path, f4: &Path, output_dir: &Path) -> Result<()> {
    let as_of = super::read_f4(f4)?.as_of;
    let as_of = as_of.as_str();
    let mut paths: Vec<_> = std::fs::read_dir(dossier_dir)?
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(".dossier.json"))
        })
        .collect();
    paths.sort();
    let mut proposals = Vec::new();
    for path in &paths {
        let dossier: Dossier = serde_json::from_slice(&super::read_bounded(path)?)?;
        if dossier.schema_version != DOSSIER_SCHEMA_VERSION {
            return Err(Error::Invalid(format!(
                "{} has dossier schema {}, expected {DOSSIER_SCHEMA_VERSION}; rerun f4-dossier with --force",
                path.display(),
                dossier.schema_version
            )));
        }
        proposals.push(propose_claims(&dossier, as_of));
    }
    std::fs::create_dir_all(output_dir)?;
    let report = ClaimsReport {
        kind: "unreviewed_machine_candidates_not_loadable_as_f4_context",
        as_of,
        candidates: &proposals,
    };
    super::write_atomic(
        &output_dir.join("claims-candidates.json"),
        &serde_json::to_vec_pretty(&report)?,
    )?;
    let ready = proposals
        .iter()
        .filter(|proposal| proposal.status == ClaimsStatus::Complete)
        .count();
    super::emit(&format!(
        "Claims candidates (unreviewed, not loadable as context): {ready} complete, {} need review of {} dossier(s).\n",
        proposals.len().saturating_sub(ready),
        proposals.len(),
    ))
}
