//! Two-stage deterministic funnel over the equity universe.
//!
//! Stage 1 evaluates the full snapshot using Filter 4's deterministic math
//! (Steps 0–3: cash composite, FCF yield floor, value-trap gates, investability
//! floor, and circle-of-competence exclusions) to cut the universe down to
//! non-rejected candidate issuers.
//!
//! Stage 2 restricts expensive SEC filing downloads (`10-K`, `10-K/A`,
//! `DEF 14A`, `10-Q`) and human/AI `ReviewItem` packets strictly to Stage 1
//! survivors while preserving full-universe `MarketContext` and ranking
//! cutoffs.

use std::collections::{BTreeMap, BTreeSet};

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::{
    error::{Error, Result},
    filter4::{
        F4Context, F4Run, F4Status, Gate, MarketContext, OwnerInputs, ReviewItem, SecurityResult,
        evaluate_weekly,
    },
    model::{Issuer, MarketCapTier, Snapshot},
    policy::Policy,
};

pub const FUNNEL_SCHEMA_VERSION: u32 = 1;
pub const STAGE2_FILING_FORMS: [&str; 4] = ["10-K", "10-K/A", "DEF 14A", "10-Q"];

/// Shared immutable inputs for Stage 1 and Stage 2 funnel execution.
#[derive(Clone, Copy)]
pub struct StageInputs<'a> {
    pub snapshot: &'a Snapshot,
    pub snapshot_id: &'a str,
    pub policy: &'a Policy,
    pub policy_hash: &'a str,
    pub owner: &'a OwnerInputs,
    pub context: Option<&'a F4Context>,
    pub prior: Option<&'a F4Run>,
}

/// Policy governing how Stage 1 treats `F4Status::DataIncomplete` issuers.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DataIncompletePolicy {
    /// Reject `DataIncomplete` issuers with `Stage1RejectionCode::DataIncomplete`.
    #[default]
    Reject,
    /// Retain `DataIncomplete` issuers for Stage 2 filing enrichment.
    RetainForStage2,
}

/// Options controlling Stage 1 deterministic survivor filtering.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Stage1Options {
    pub data_incomplete: DataIncompletePolicy,
}

/// Verified market-capitalization measurement paired with its tier classification.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct MarketCapSnapshot {
    pub amount: Decimal,
    pub tier: MarketCapTier,
}

impl MarketCapSnapshot {
    pub fn new(amount: Decimal) -> Self {
        Self {
            amount,
            tier: MarketCapTier::from_market_cap(amount),
        }
    }
}

/// Closed set of deterministic Stage 1 issuer rejection codes.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Stage1RejectionCode {
    Excluded,
    BelowInvestableMarketCap,
    FcfYieldBelowHurdle,
    ValueTrap,
    OutsideCheapestThird,
    AnchorFailed,
    DataIncomplete,
}

impl Stage1RejectionCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Excluded => "excluded",
            Self::BelowInvestableMarketCap => "below_investable_market_cap",
            Self::FcfYieldBelowHurdle => "fcf_yield_below_hurdle",
            Self::ValueTrap => "value_trap",
            Self::OutsideCheapestThird => "outside_cheapest_third",
            Self::AnchorFailed => "anchor_failed",
            Self::DataIncomplete => "data_incomplete",
        }
    }
}

/// An issuer that survived Stage 1 deterministic screening.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Stage1Survivor {
    pub issuer_id: String,
    pub cik: Option<String>,
    pub tickers: Vec<String>,
    pub name: String,
    pub sector_group: String,
    pub status: F4Status,
    pub market_cap: Option<MarketCapSnapshot>,
    pub reasons: Vec<String>,
}

/// An issuer deterministically rejected by Stage 1 screening.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Stage1Rejection {
    pub issuer_id: String,
    pub cik: Option<String>,
    pub ticker: String,
    pub status: F4Status,
    pub rejection_code: Stage1RejectionCode,
    pub reasons: Vec<String>,
}

/// Issuer-level funnel counts and rejection breakdowns for Stage 1.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Stage1Telemetry {
    pub total_issuers: usize,
    pub total_securities: usize,
    pub investable_excluded_count: usize,
    pub survivor_count: usize,
    pub rejected_count: usize,
    pub status_counts: BTreeMap<String, usize>,
    pub rejection_code_counts: BTreeMap<String, usize>,
}

/// Full deterministic output of the Stage 1 funnel.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Stage1FunnelResult {
    pub schema_version: u32,
    pub snapshot_id: String,
    pub as_of: String,
    pub policy_hash: String,
    pub market: MarketContext,
    pub telemetry: Stage1Telemetry,
    pub survivors: Vec<Stage1Survivor>,
    pub rejections: Vec<Stage1Rejection>,
}

/// Full SEC filing download target emitted strictly for a Stage 1 survivor.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Stage2FilingTarget {
    pub issuer_id: String,
    pub cik: String,
    pub tickers: Vec<String>,
    pub forms_to_fetch: Vec<String>,
}

/// Stage 2 survivor-only forensic and review gate output.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Stage2Gate {
    pub schema_version: u32,
    pub snapshot_id: String,
    pub as_of: String,
    pub policy_hash: String,
    pub survivor_issuers: BTreeSet<String>,
    pub survivor_tickers: BTreeSet<String>,
    pub filing_targets: Vec<Stage2FilingTarget>,
    pub run: F4Run,
}

impl Stage2Gate {
    /// Build a Stage 2 gate from a Stage 1 result and a full-universe `F4Run`.
    pub fn from_run(stage1: &Stage1FunnelResult, full_run: F4Run) -> Result<Self> {
        if stage1.snapshot_id != full_run.snapshot_id || stage1.policy_hash != full_run.policy_hash
        {
            return Err(Error::Integrity(
                "Stage 2 gate requires Stage 1 and Filter 4 runs from the same snapshot and policy"
                    .into(),
            ));
        }
        Ok(Self::from_validated_run(stage1, full_run))
    }

    fn from_validated_run(stage1: &Stage1FunnelResult, full_run: F4Run) -> Self {
        let survivor_issuers = survivor_issuer_ids(stage1);
        let survivor_tickers = survivor_tickers(stage1);
        let filing_targets = plan_stage2_filings(stage1);
        let snapshot_id = full_run.snapshot_id.clone();
        let as_of = full_run.as_of.clone();
        let run = filter_stage2_run(stage1, full_run);
        Self {
            schema_version: FUNNEL_SCHEMA_VERSION,
            snapshot_id,
            as_of,
            policy_hash: stage1.policy_hash.clone(),
            survivor_issuers,
            survivor_tickers,
            filing_targets,
            run,
        }
    }

    pub fn is_survivor_issuer(&self, issuer_id: &str) -> bool {
        self.survivor_issuers.contains(issuer_id)
    }

    pub fn is_survivor_ticker(&self, ticker: &str) -> bool {
        self.survivor_tickers.contains(ticker)
    }
}

struct Stage1Lookup<'a> {
    issuers_by_id: BTreeMap<&'a str, &'a Issuer>,
    exclusions_by_issuer: BTreeMap<&'a str, &'a str>,
    min_investable_market_cap: Option<Decimal>,
}

struct Stage1Accumulator {
    survivors: Vec<Stage1Survivor>,
    rejections: Vec<Stage1Rejection>,
    investable_excluded_count: usize,
    status_counts: BTreeMap<String, usize>,
    rejection_code_counts: BTreeMap<String, usize>,
}

impl Stage1Accumulator {
    fn with_capacity(issuer_count: usize) -> Result<Self> {
        let mut survivors = Vec::new();
        survivors
            .try_reserve(issuer_count)
            .map_err(|_| Error::Limit("stage1 survivors capacity".into()))?;
        let mut rejections = Vec::new();
        rejections
            .try_reserve(issuer_count)
            .map_err(|_| Error::Limit("stage1 rejections capacity".into()))?;
        Ok(Self {
            survivors,
            rejections,
            investable_excluded_count: 0_usize,
            status_counts: BTreeMap::new(),
            rejection_code_counts: BTreeMap::new(),
        })
    }

    fn record_rejection(&mut self, rejection: Stage1Rejection) {
        increment_count(
            &mut self.rejection_code_counts,
            rejection.rejection_code.as_str(),
        );
        self.rejections.push(rejection);
    }
}

struct IssuerContext<'a> {
    issuer_id: &'a str,
    cik: Option<String>,
    market_cap: Option<Decimal>,
    primary: &'a SecurityResult,
}

/// Run Stage 1 deterministic screening with default options (excluding `DataIncomplete`).
pub fn run_stage1(inputs: &StageInputs<'_>) -> Result<Stage1FunnelResult> {
    run_stage1_with_options(inputs, Stage1Options::default())
}

/// Run Stage 1 deterministic screening over the full snapshot with explicit options.
pub fn run_stage1_with_options(
    inputs: &StageInputs<'_>,
    options: Stage1Options,
) -> Result<Stage1FunnelResult> {
    let run = evaluate_weekly(
        inputs.snapshot,
        inputs.snapshot_id,
        inputs.policy,
        inputs.policy_hash,
        inputs.owner,
        inputs.context,
        inputs.prior,
    )?;
    run_stage1_from_run(inputs.snapshot, inputs.policy, &run, options)
}

/// Build a Stage 1 funnel result from a precomputed full-universe `F4Run`
/// without evaluating the universe a second time.
pub fn run_stage1_from_run(
    snapshot: &Snapshot,
    policy: &Policy,
    run: &F4Run,
    options: Stage1Options,
) -> Result<Stage1FunnelResult> {
    let lookup = build_stage1_lookup(snapshot, policy);
    let by_issuer = group_securities_by_issuer(&run.securities)?;
    let mut acc = Stage1Accumulator::with_capacity(by_issuer.len())?;

    for (issuer_id, mut securities) in by_issuer {
        classify_and_record_issuer(&lookup, options, issuer_id, &mut securities, &mut acc)?;
    }

    let telemetry = build_stage1_telemetry(run.securities.len(), &acc);
    Ok(Stage1FunnelResult {
        schema_version: FUNNEL_SCHEMA_VERSION,
        snapshot_id: run.snapshot_id.clone(),
        as_of: run.as_of.clone(),
        policy_hash: run.policy_hash.clone(),
        market: run.market.clone(),
        telemetry,
        survivors: acc.survivors,
        rejections: acc.rejections,
    })
}

fn build_stage1_lookup<'a>(snapshot: &'a Snapshot, policy: &'a Policy) -> Stage1Lookup<'a> {
    let issuers_by_id = snapshot
        .issuers
        .iter()
        .map(|issuer| (issuer.id.as_str(), issuer))
        .collect();
    let exclusions_by_issuer = policy
        .circle_of_competence
        .iter()
        .map(|exclusion| (exclusion.issuer_id.as_str(), exclusion.reason.as_str()))
        .collect();
    Stage1Lookup {
        issuers_by_id,
        exclusions_by_issuer,
        min_investable_market_cap: policy.filter4.min_investable_market_cap,
    }
}

fn group_securities_by_issuer(
    securities: &[SecurityResult],
) -> Result<BTreeMap<&str, Vec<&SecurityResult>>> {
    let mut by_issuer: BTreeMap<&str, Vec<&SecurityResult>> = BTreeMap::new();
    for security in securities {
        by_issuer
            .entry(security.issuer_id.as_str())
            .or_default()
            .push(security);
    }
    if by_issuer.len() > crate::model::MAX_ISSUERS {
        return Err(Error::Limit("stage1 issuer count".into()));
    }
    Ok(by_issuer)
}

fn classify_and_record_issuer(
    lookup: &Stage1Lookup<'_>,
    options: Stage1Options,
    issuer_id: &str,
    securities: &mut [&SecurityResult],
    acc: &mut Stage1Accumulator,
) -> Result<()> {
    securities.sort_by(|left, right| {
        left.status
            .cmp(&right.status)
            .then_with(|| left.ticker.cmp(&right.ticker))
    });
    let Some(primary) = securities.first().copied() else {
        return Ok(());
    };
    increment_count(&mut acc.status_counts, primary.status.label());

    let ctx = IssuerContext {
        issuer_id,
        cik: lookup
            .issuers_by_id
            .get(issuer_id)
            .and_then(|issuer| issuer.cik.clone()),
        market_cap: securities.iter().find_map(|security| security.market_cap),
        primary,
    };
    classify_issuer_outcome(lookup, options, &ctx, securities, acc)
}

fn classify_issuer_outcome(
    lookup: &Stage1Lookup<'_>,
    options: Stage1Options,
    ctx: &IssuerContext<'_>,
    securities: &[&SecurityResult],
    acc: &mut Stage1Accumulator,
) -> Result<()> {
    if let Some(exclusion_reason) = lookup.exclusions_by_issuer.get(ctx.issuer_id) {
        let lead = format!("circle of competence exclusion: {exclusion_reason}");
        acc.record_rejection(build_prefixed_rejection(
            ctx,
            Stage1RejectionCode::Excluded,
            lead,
        )?);
        return Ok(());
    }

    if let Some(floor) = lookup.min_investable_market_cap
        && let Some(cap) = ctx.market_cap
        && !crate::sources::us_universe::is_investable_for_ranking(Some(cap), Some(floor))
    {
        acc.investable_excluded_count = acc.investable_excluded_count.saturating_add(1);
        let lead = format!(
            "verified market capitalization {cap} is below min_investable_market_cap {floor}"
        );
        acc.record_rejection(build_prefixed_rejection(
            ctx,
            Stage1RejectionCode::BelowInvestableMarketCap,
            lead,
        )?);
        return Ok(());
    }

    if is_stage1_survivor(ctx.primary.status, options) {
        acc.survivors
            .push(build_survivor(ctx, securities, options)?);
        return Ok(());
    }

    let code = rejection_code_for(ctx.primary).ok_or_else(|| {
        Error::Integrity(format!(
            "non-survivor status {} has no Stage 1 rejection code",
            ctx.primary.status.label()
        ))
    })?;
    acc.record_rejection(Stage1Rejection {
        issuer_id: ctx.issuer_id.to_owned(),
        cik: ctx.cik.clone(),
        ticker: ctx.primary.ticker.clone(),
        status: ctx.primary.status,
        rejection_code: code,
        reasons: ctx.primary.reasons.clone(),
    });
    Ok(())
}

fn build_prefixed_rejection(
    ctx: &IssuerContext<'_>,
    rejection_code: Stage1RejectionCode,
    lead_reason: String,
) -> Result<Stage1Rejection> {
    let mut reasons = Vec::new();
    reasons
        .try_reserve(1_usize.saturating_add(ctx.primary.reasons.len()))
        .map_err(|_| Error::Limit("stage1 rejection reasons capacity".into()))?;
    reasons.push(lead_reason);
    append_unique_reasons(&mut reasons, &ctx.primary.reasons)?;
    Ok(Stage1Rejection {
        issuer_id: ctx.issuer_id.to_owned(),
        cik: ctx.cik.clone(),
        ticker: ctx.primary.ticker.clone(),
        status: ctx.primary.status,
        rejection_code,
        reasons,
    })
}

fn build_survivor(
    ctx: &IssuerContext<'_>,
    securities: &[&SecurityResult],
    options: Stage1Options,
) -> Result<Stage1Survivor> {
    let tickers = collect_unique_tickers(securities, options)?;
    let mut reasons = Vec::new();
    for security in securities {
        if is_stage1_survivor(security.status, options) {
            append_unique_reasons(&mut reasons, &security.reasons)?;
        }
    }
    Ok(Stage1Survivor {
        issuer_id: ctx.issuer_id.to_owned(),
        cik: ctx.cik.clone(),
        tickers,
        name: ctx.primary.name.clone(),
        sector_group: ctx.primary.sector_group.clone(),
        status: ctx.primary.status,
        market_cap: ctx.market_cap.map(MarketCapSnapshot::new),
        reasons,
    })
}

fn collect_unique_tickers(
    securities: &[&SecurityResult],
    options: Stage1Options,
) -> Result<Vec<String>> {
    let mut tickers = Vec::new();
    tickers
        .try_reserve(securities.len())
        .map_err(|_| Error::Limit("stage1 tickers capacity".into()))?;
    for security in securities {
        if is_stage1_survivor(security.status, options) {
            tickers.push(security.ticker.clone());
        }
    }
    tickers.sort();
    tickers.dedup();
    Ok(tickers)
}

fn build_stage1_telemetry(total_securities: usize, acc: &Stage1Accumulator) -> Stage1Telemetry {
    Stage1Telemetry {
        total_issuers: acc.survivors.len().saturating_add(acc.rejections.len()),
        total_securities,
        investable_excluded_count: acc.investable_excluded_count,
        survivor_count: acc.survivors.len(),
        rejected_count: acc.rejections.len(),
        status_counts: acc.status_counts.clone(),
        rejection_code_counts: acc.rejection_code_counts.clone(),
    }
}

/// Return the set of surviving `issuer_id`s from Stage 1.
pub fn survivor_issuer_ids(stage1: &Stage1FunnelResult) -> BTreeSet<String> {
    stage1
        .survivors
        .iter()
        .map(|survivor| survivor.issuer_id.clone())
        .collect()
}

/// Return the set of surviving tickers across all Stage 1 surviving issuers.
pub fn survivor_tickers(stage1: &Stage1FunnelResult) -> BTreeSet<String> {
    stage1
        .survivors
        .iter()
        .flat_map(|survivor| survivor.tickers.iter().cloned())
        .collect()
}

/// Plan Stage 2 full SEC filing downloads strictly for Stage 1 survivors with a
/// valid 10-digit non-zero CIK. Rejected issuers never receive download targets.
pub fn plan_stage2_filings(stage1: &Stage1FunnelResult) -> Vec<Stage2FilingTarget> {
    let forms: Vec<String> = STAGE2_FILING_FORMS
        .iter()
        .map(|form| (*form).to_owned())
        .collect();
    let mut targets = Vec::new();
    if targets.try_reserve(stage1.survivors.len()).is_err() {
        return targets;
    }
    for survivor in &stage1.survivors {
        let Some(cik) = valid_10_digit_cik(survivor.cik.as_deref()) else {
            continue;
        };
        let mut tickers = survivor.tickers.clone();
        tickers.sort();
        tickers.dedup();
        targets.push(Stage2FilingTarget {
            issuer_id: survivor.issuer_id.clone(),
            cik,
            tickers,
            forms_to_fetch: forms.clone(),
        });
    }
    targets.sort_by(|left, right| {
        left.issuer_id
            .cmp(&right.issuer_id)
            .then_with(|| left.cik.cmp(&right.cik))
    });
    targets
}

/// Restrict `ReviewItem` packets strictly to Stage 1 survivor tickers.
pub fn filter_review_items_for_survivors(
    stage1: &Stage1FunnelResult,
    run: &F4Run,
) -> Vec<ReviewItem> {
    let tickers = survivor_tickers(stage1);
    run.review_items
        .iter()
        .filter(|item| tickers.contains(&item.ticker))
        .cloned()
        .collect()
}

/// Produce a survivor-focused Stage 2 `F4Run` preserving full-universe
/// `MarketContext` and ranking cutoffs while restricting securities and
/// `review_items` strictly to Stage 1 survivors and updating `status_counts`.
pub fn filter_stage2_run(stage1: &Stage1FunnelResult, mut full_run: F4Run) -> F4Run {
    let issuers = survivor_issuer_ids(stage1);
    let tickers = survivor_tickers(stage1);
    full_run.securities.retain(|security| {
        issuers.contains(&security.issuer_id) && tickers.contains(&security.ticker)
    });
    full_run
        .review_items
        .retain(|item| tickers.contains(&item.ticker));
    full_run.status_counts =
        full_run
            .securities
            .iter()
            .fold(BTreeMap::new(), |mut counts, item| {
                increment_count(&mut counts, item.status.label());
                counts
            });
    full_run
}

/// Execute Stage 2 evaluation against the full universe (preserving market
/// context, peer medians, and ranking cutoffs) and gate the output strictly to
/// Stage 1 survivors.
pub fn run_stage2_survivor_review(
    inputs: &StageInputs<'_>,
    stage1: &Stage1FunnelResult,
) -> Result<Stage2Gate> {
    let snapshot_matches = inputs.snapshot_id == stage1.snapshot_id
        || inputs.snapshot.derived_from_snapshot.as_deref() == Some(stage1.snapshot_id.as_str());
    if !snapshot_matches || stage1.policy_hash != inputs.policy_hash {
        return Err(Error::Integrity(
            "Stage 2 review requires a Stage 1 funnel result matching the snapshot and policy"
                .into(),
        ));
    }
    let full_run = evaluate_weekly(
        inputs.snapshot,
        inputs.snapshot_id,
        inputs.policy,
        inputs.policy_hash,
        inputs.owner,
        inputs.context,
        inputs.prior,
    )?;
    Ok(Stage2Gate::from_validated_run(stage1, full_run))
}

fn is_stage1_survivor(status: F4Status, options: Stage1Options) -> bool {
    match status {
        F4Status::Pass | F4Status::WatchTrend | F4Status::WatchPrice | F4Status::ReviewRequired => {
            true
        }
        F4Status::DataIncomplete => {
            options.data_incomplete == DataIncompletePolicy::RetainForStage2
        }
        F4Status::AnchorFailed | F4Status::ValueTrap | F4Status::ScreenedOut => false,
    }
}

fn rejection_code_for(security: &SecurityResult) -> Option<Stage1RejectionCode> {
    match security.status {
        F4Status::ScreenedOut => {
            if matches!(security.fcf_gate, Gate::Fail(_)) {
                Some(Stage1RejectionCode::FcfYieldBelowHurdle)
            } else if security
                .reasons
                .iter()
                .any(|reason| reason.contains("value-trap"))
            {
                Some(Stage1RejectionCode::ValueTrap)
            } else {
                Some(Stage1RejectionCode::OutsideCheapestThird)
            }
        }
        F4Status::ValueTrap => Some(Stage1RejectionCode::ValueTrap),
        F4Status::AnchorFailed => Some(Stage1RejectionCode::AnchorFailed),
        F4Status::DataIncomplete => Some(Stage1RejectionCode::DataIncomplete),
        F4Status::Pass | F4Status::WatchTrend | F4Status::WatchPrice | F4Status::ReviewRequired => {
            None
        }
    }
}

fn valid_10_digit_cik(cik: Option<&str>) -> Option<String> {
    let trimmed = cik?.trim();
    if trimmed.len() == 10
        && trimmed.bytes().all(|byte| byte.is_ascii_digit())
        && trimmed.bytes().any(|byte| byte != b'0')
    {
        Some(trimmed.to_owned())
    } else {
        None
    }
}

fn increment_count(counts: &mut BTreeMap<String, usize>, key: &str) {
    let entry = counts.entry(key.to_owned()).or_insert(0_usize);
    *entry = entry.saturating_add(1);
}

fn append_unique_reasons(target: &mut Vec<String>, source: &[String]) -> Result<()> {
    let mut seen: BTreeSet<String> = target.iter().cloned().collect();
    target
        .try_reserve(source.len())
        .map_err(|_| Error::Limit("stage1 reasons capacity".into()))?;
    for reason in source {
        if !seen.contains(reason.as_str()) {
            let entry = reason.clone();
            seen.insert(entry.clone());
            target.push(entry);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        AnnualRecord, DatedObservation, MacroSeries, Observation, Provenance, Security,
        ShareBasisMetadata, ShareCountBasis, SnapshotMode, Universe,
    };
    use crate::policy::Exclusion;

    const AS_OF: &str = "2026-12-11";
    const CAPTURED_AT: &str = "2026-12-11T21:30:00Z";
    const SNAPSHOT_ID: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const POLICY_HASH: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

    fn provenance(unit: &str, fiscal_period: Option<&str>) -> Provenance {
        Provenance {
            payload_hash: SNAPSHOT_ID.into(),
            source: "test-fixture".into(),
            location: "synthetic".into(),
            fiscal_period: fiscal_period.map(str::to_owned),
            unit: unit.into(),
            retrieved_at: CAPTURED_AT.into(),
            transformations: Vec::new(),
        }
    }

    fn val(amount: Decimal, unit: &str, period: Option<&str>) -> Observation {
        Observation::Value {
            amount,
            provenance: provenance(unit, period),
        }
    }

    fn test_policy(min_investable_market_cap: Option<Decimal>) -> Result<Policy> {
        let mut policy: Policy = toml::from_str(include_str!("../policy.toml"))?;
        policy.circle_of_competence.push(Exclusion {
            issuer_id: "EXCL01".into(),
            reason: "tobacco".into(),
        });
        policy.filter4.min_investable_market_cap = min_investable_market_cap;
        Ok(policy)
    }

    struct IssuerFixture<'a> {
        id: &'a str,
        cik: Option<&'a str>,
        tickers: &'a [&'a str],
        shares: i64,
        price: Option<i64>,
        ocf: i64,
        capex: i64,
        net_income: i64,
        operating_income: i64,
        total_assets: i64,
    }

    fn make_annuals(fx: &IssuerFixture<'_>) -> Vec<AnnualRecord> {
        let periods = [
            (2021_i32, "2021-12-31"),
            (2022_i32, "2022-12-31"),
            (2023_i32, "2023-12-31"),
            (2024_i32, "2024-12-31"),
            (2025_i32, "2025-12-31"),
        ];
        let zero = Decimal::ZERO;
        let one_m = Decimal::from(1_000_000_i64);
        let four_m = Decimal::from(4_000_000_i64);
        let five_m = Decimal::from(5_000_000_i64);
        let ten_m = Decimal::from(10_000_000_i64);
        let hundred_m = Decimal::from(100_000_000_i64);
        periods
            .into_iter()
            .map(|(fiscal_year, period_end)| {
                let entries = [
                    ("operatingIncome", Decimal::from(fx.operating_income), "USD"),
                    ("netIncome", Decimal::from(fx.net_income), "USD"),
                    (
                        "weightedAverageShsOutDil",
                        Decimal::from(fx.shares),
                        "shares",
                    ),
                    ("interestPaid", one_m, "USD"),
                    ("cashAndCashEquivalents", ten_m, "USD"),
                    ("shortTermInvestments", zero, "USD"),
                    ("totalDebt", ten_m, "USD"),
                    ("capitalLeaseObligations", zero, "USD"),
                    ("financeLeasesOutsideDebt", zero, "USD"),
                    ("minorityInterest", zero, "USD"),
                    ("preferredStock", zero, "USD"),
                    ("totalStockholdersEquity", hundred_m, "USD"),
                    ("totalAssets", Decimal::from(fx.total_assets), "USD"),
                    ("depreciationAndAmortization", five_m, "USD"),
                    ("capitalExpenditure", Decimal::from(fx.capex), "USD"),
                    ("operatingCashFlow", Decimal::from(fx.ocf), "USD"),
                    ("dividendPayments", four_m, "USD"),
                    ("shareRepurchasePayments", zero, "USD"),
                    ("shareIssuanceProceeds", zero, "USD"),
                    ("stockConsiderationForBusinessAcquisitions", zero, "USD"),
                ];
                AnnualRecord {
                    fiscal_year,
                    period_end: period_end.into(),
                    currency: "USD".into(),
                    fields: entries
                        .into_iter()
                        .map(|(k, amt, unit)| (k.into(), val(amt, unit, Some(period_end))))
                        .collect(),
                }
            })
            .collect()
    }

    fn push_fixture(
        issuers: &mut Vec<Issuer>,
        securities: &mut Vec<Security>,
        fx: &IssuerFixture<'_>,
    ) {
        issuers.push(Issuer {
            id: fx.id.into(),
            cik: fx.cik.map(str::to_owned),
            cik_provenance: None,
            name: format!("{} Corp", fx.id),
            sector: Some("Industrials".into()),
            industry: Some("SIC 3571 Electronic Computers".into()),
            annuals: make_annuals(fx),
            sec_annuals: Vec::new(),
            filings: Vec::new(),
            filing_history_complete: None,
        });
        let multi = fx.tickers.len() > 1;
        let price = fx.price.map(Decimal::from);
        for ticker in fx.tickers {
            let meta = multi.then(|| ShareBasisMetadata {
                reason: "dual class parity".into(),
                price_basis_date: AS_OF.into(),
                share_count_basis: ShareCountBasis::LatestFiscalPeriodEnd,
                class_claim_multiplier: Decimal::ONE,
                economic_equivalence_group: Some("common".into()),
                source_hash: SNAPSHOT_ID.into(),
            });
            securities.push(Security {
                ticker: (*ticker).into(),
                issuer_id: fx.id.into(),
                exchange: Some("XNYS".into()),
                price: match price {
                    Some(amount) => val(amount, "USD_per_share", None),
                    None => Observation::Missing {
                        reason: "missing quote".into(),
                    },
                },
                price_date: price.map(|_| AS_OF.into()),
                splits: Vec::new(),
                split_history_coverage: None,
                share_basis: None,
                share_basis_override: meta,
                price_history: None,
            });
        }
    }

    fn synthetic_universe_snapshot() -> Snapshot {
        let mut issuers = Vec::new();
        let mut securities = Vec::new();

        let singles = [
            // Survivors: SURV01 (Micro), SURV02 (Mid multi-class), SURV03 (bad CIK)
            IssuerFixture {
                id: "SURV01",
                cik: Some("0000000101"),
                tickers: &["S1"],
                shares: 10_000_000,
                price: Some(20),
                ocf: 55_000_000,
                capex: 5_000_000,
                net_income: 40_000_000,
                operating_income: 55_000_000,
                total_assets: 150_000_000,
            },
            IssuerFixture {
                id: "SURV02",
                cik: Some("0000000102"),
                tickers: &["S2B", "S2A"],
                shares: 100_000_000,
                price: Some(25),
                ocf: 650_000_000,
                capex: 50_000_000,
                net_income: 500_000_000,
                operating_income: 650_000_000,
                total_assets: 2_000_000_000,
            },
            IssuerFixture {
                id: "SURV03",
                cik: Some("12345"),
                tickers: &["S3"],
                shares: 10_000_000,
                price: Some(15),
                ocf: 40_000_000,
                capex: 5_000_000,
                net_income: 30_000_000,
                operating_income: 40_000_000,
                total_assets: 120_000_000,
            },
            // Nano-cap below $50M investable floor ($10M market cap)
            IssuerFixture {
                id: "NANO01",
                cik: Some("0000000201"),
                tickers: &["NANO"],
                shares: 1_000_000,
                price: Some(10),
                ocf: 3_000_000,
                capex: 500_000,
                net_income: 2_200_000,
                operating_income: 3_000_000,
                total_assets: 12_000_000,
            },
            // FCF-hurdle failure (2% < 6% hurdle)
            IssuerFixture {
                id: "LOWFCF01",
                cik: Some("0000000501"),
                tickers: &["LFCF"],
                shares: 10_000_000,
                price: Some(100),
                ocf: 25_000_000,
                capex: 5_000_000,
                net_income: 20_000_000,
                operating_income: 25_000_000,
                total_assets: 500_000_000,
            },
            // Circle-of-competence exclusion
            IssuerFixture {
                id: "EXCL01",
                cik: Some("0000000601"),
                tickers: &["EXCL"],
                shares: 10_000_000,
                price: Some(10),
                ocf: 30_000_000,
                capex: 5_000_000,
                net_income: 22_000_000,
                operating_income: 30_000_000,
                total_assets: 120_000_000,
            },
            // Data-incomplete (missing price)
            IssuerFixture {
                id: "INCOMP01",
                cik: Some("0000000701"),
                tickers: &["INC1"],
                shares: 10_000_000,
                price: None,
                ocf: 30_000_000,
                capex: 5_000_000,
                net_income: 22_000_000,
                operating_income: 30_000_000,
                total_assets: 120_000_000,
            },
        ];
        for fx in &singles {
            push_fixture(&mut issuers, &mut securities, fx);
        }

        // Six value traps in cheapest third (15% FCF yield, FCF / NI = 0.5 < 0.8)
        for idx in 1_i64..=6_i64 {
            let id = format!("TRAP{idx:02}");
            let cik = format!("00000003{idx:02}");
            let ticker = format!("TRP{idx}");
            push_fixture(
                &mut issuers,
                &mut securities,
                &IssuerFixture {
                    id: &id,
                    cik: Some(&cik),
                    tickers: &[ticker.as_str()],
                    shares: 10_000_000,
                    price: Some(10),
                    ocf: 20_000_000,
                    capex: 5_000_000,
                    net_income: 30_000_000,
                    operating_income: 35_000_000,
                    total_assets: 150_000_000,
                },
            );
        }

        // Twenty expensive issuers (7% FCF yield >= 6% hurdle, outside cheapest third)
        for idx in 1_i64..=20_i64 {
            let id = format!("EXP{idx:02}");
            let cik = format!("00000004{idx:02}");
            let ticker = format!("EXP{idx}");
            push_fixture(
                &mut issuers,
                &mut securities,
                &IssuerFixture {
                    id: &id,
                    cik: Some(&cik),
                    tickers: &[ticker.as_str()],
                    shares: 10_000_000,
                    price: Some(100),
                    ocf: 75_000_000,
                    capex: 5_000_000,
                    net_income: 75_000_000,
                    operating_income: 90_000_000,
                    total_assets: 1_000_000_000,
                },
            );
        }

        let mut cpi_observations = Vec::new();
        for year in 2020..=2026_i32 {
            for month in 1..=12_u8 {
                cpi_observations.push(DatedObservation {
                    date: format!("{year:04}-{month:02}-01"),
                    value: val(Decimal::from(300), "index_1982_1984_100", None),
                });
            }
        }
        let cpi_series = MacroSeries {
            series_id: "CPIAUCSL".into(),
            observations: cpi_observations,
        };
        let ig_series = MacroSeries {
            series_id: "BAMLC0A0CMEY".into(),
            observations: vec![DatedObservation {
                date: AS_OF.into(),
                value: val(Decimal::new(45, 1), "percent", None),
            }],
        };

        Snapshot {
            schema_version: 1,
            producer_version: "0.2.5".into(),
            as_of: AS_OF.into(),
            captured_at: CAPTURED_AT.into(),
            mode: SnapshotMode::Fixture,
            policy_hash: POLICY_HASH.into(),
            financial_basis: None,
            derived_from_snapshot: None,
            universe: Universe {
                source: "synthetic".into(),
                membership_complete: true,
                cross_check: "synthetic".into(),
                etf_only: Vec::new(),
                feed_only: Vec::new(),
                sponsor_position_count: None,
                non_equity_positions: Vec::new(),
            },
            issuers,
            securities,
            macro_series: vec![cpi_series, ig_series],
            payloads: Vec::new(),
            attempts: Vec::new(),
            gaps: Vec::new(),
        }
    }

    fn stage_inputs<'a>(
        snapshot: &'a Snapshot,
        policy: &'a Policy,
        owner: &'a OwnerInputs,
    ) -> StageInputs<'a> {
        StageInputs {
            snapshot,
            snapshot_id: SNAPSHOT_ID,
            policy,
            policy_hash: POLICY_HASH,
            owner,
            context: None,
            prior: None,
        }
    }

    #[test]
    fn stage1_cuts_universe_and_enforces_investable_floor_and_exclusions() -> Result<()> {
        let snapshot = synthetic_universe_snapshot();
        let policy = test_policy(Some(Decimal::from(50_000_000_i64)))?;
        let owner = OwnerInputs::default();
        let inputs = stage_inputs(&snapshot, &policy, &owner);

        let stage1 = run_stage1(&inputs)?;

        assert_eq!(stage1.schema_version, FUNNEL_SCHEMA_VERSION);
        assert_eq!(stage1.telemetry.total_issuers, 33);
        assert_eq!(stage1.telemetry.total_securities, 34);
        assert_eq!(stage1.telemetry.survivor_count, 3);
        assert_eq!(stage1.telemetry.rejected_count, 30);
        assert_eq!(stage1.telemetry.investable_excluded_count, 1);
        assert_eq!(
            stage1
                .telemetry
                .survivor_count
                .saturating_add(stage1.telemetry.rejected_count),
            stage1.telemetry.total_issuers
        );

        let survivor_ids: Vec<&str> = stage1
            .survivors
            .iter()
            .map(|survivor| survivor.issuer_id.as_str())
            .collect();
        assert_eq!(survivor_ids, vec!["SURV01", "SURV02", "SURV03"]);

        let surv02 = stage1
            .survivors
            .iter()
            .find(|survivor| survivor.issuer_id == "SURV02")
            .ok_or_else(|| Error::NotFound("SURV02 survivor".into()))?;
        assert_eq!(surv02.tickers, vec!["S2A", "S2B"]);
        assert_eq!(
            surv02.market_cap.map(|cap| cap.tier),
            Some(MarketCapTier::Mid)
        );

        let code_for = |issuer_id: &str| -> Option<Stage1RejectionCode> {
            stage1
                .rejections
                .iter()
                .find(|rej| rej.issuer_id == issuer_id)
                .map(|rej| rej.rejection_code)
        };
        assert_eq!(
            code_for("NANO01"),
            Some(Stage1RejectionCode::BelowInvestableMarketCap)
        );
        assert_eq!(code_for("TRAP01"), Some(Stage1RejectionCode::ValueTrap));
        assert_eq!(
            code_for("EXP01"),
            Some(Stage1RejectionCode::OutsideCheapestThird)
        );
        assert_eq!(
            code_for("LOWFCF01"),
            Some(Stage1RejectionCode::FcfYieldBelowHurdle)
        );
        assert_eq!(code_for("EXCL01"), Some(Stage1RejectionCode::Excluded));
        assert_eq!(
            code_for("INCOMP01"),
            Some(Stage1RejectionCode::DataIncomplete)
        );

        let opt_in = run_stage1_with_options(
            &inputs,
            Stage1Options {
                data_incomplete: DataIncompletePolicy::RetainForStage2,
            },
        )?;
        assert_eq!(opt_in.telemetry.survivor_count, 4);
        assert!(
            opt_in
                .survivors
                .iter()
                .any(|survivor| survivor.issuer_id == "INCOMP01")
        );

        Ok(())
    }

    #[test]
    fn stage2_filing_plan_and_review_gate_exclude_all_rejected_issuers() -> Result<()> {
        let snapshot = synthetic_universe_snapshot();
        let policy = test_policy(Some(Decimal::from(50_000_000_i64)))?;
        let owner = OwnerInputs::default();
        let inputs = stage_inputs(&snapshot, &policy, &owner);

        let stage1 = run_stage1(&inputs)?;
        let full_run = evaluate_weekly(
            &snapshot,
            SNAPSHOT_ID,
            &policy,
            POLICY_HASH,
            &owner,
            None,
            None,
        )?;

        // Rejected ValueTrap issuers (TRP1) no longer emit orphan explain_fcf_gap
        // ReviewItems, while circle-of-competence exclusions (EXCL) still emit
        // valuation_review in the full run and NANO is kept out of Step 0 ranking.
        assert!(
            !full_run
                .review_items
                .iter()
                .any(|item| item.ticker == "TRP1")
        );
        assert!(
            full_run
                .review_items
                .iter()
                .any(|item| item.ticker == "EXCL")
        );
        assert!(
            full_run
                .securities
                .iter()
                .any(|sec| sec.ticker == "NANO" && sec.ranking.position.is_none())
        );

        let targets = plan_stage2_filings(&stage1);
        let target_ids: Vec<&str> = targets.iter().map(|t| t.issuer_id.as_str()).collect();
        // SURV03 has invalid non-10-digit CIK ("12345"), and rejected issuers are never targeted.
        assert_eq!(target_ids, vec!["SURV01", "SURV02"]);

        let surv02_target = targets
            .get(1)
            .ok_or_else(|| Error::NotFound("SURV02 target".into()))?;
        assert_eq!(surv02_target.cik, "0000000102");
        assert_eq!(surv02_target.tickers, vec!["S2A", "S2B"]);
        assert_eq!(
            surv02_target.forms_to_fetch,
            vec!["10-K", "10-K/A", "DEF 14A", "10-Q"]
        );

        let survivor_reviews = filter_review_items_for_survivors(&stage1, &full_run);
        let allowed_tickers = survivor_tickers(&stage1);
        assert!(!survivor_reviews.is_empty());
        assert!(
            survivor_reviews
                .iter()
                .all(|item| allowed_tickers.contains(&item.ticker))
        );
        assert!(
            !survivor_reviews
                .iter()
                .any(|item| item.ticker == "TRP1" || item.ticker == "NANO")
        );

        let gate = run_stage2_survivor_review(&inputs, &stage1)?;
        assert_eq!(gate.run.market, full_run.market);
        assert_eq!(gate.run.securities.len(), 4);
        assert!(gate.is_survivor_issuer("SURV01"));
        assert!(gate.is_survivor_ticker("S2A"));
        assert!(!gate.is_survivor_issuer("TRAP01"));
        assert!(!gate.is_survivor_ticker("NANO"));
        let surv01_sec = gate
            .run
            .securities
            .iter()
            .find(|sec| sec.ticker == "S1")
            .ok_or_else(|| Error::NotFound("S1 security".into()))?;
        assert!(surv01_sec.ranking.ranked >= 30);
        assert!(surv01_sec.ranking.cutoff_position > 0);
        assert_eq!(
            gate.run.status_counts.get("review_required").copied(),
            Some(4)
        );
        assert_eq!(gate.run.review_items, survivor_reviews);

        Ok(())
    }

    #[test]
    fn stage2_gate_rejects_mismatched_snapshot_or_policy_hash() -> Result<()> {
        let snapshot = synthetic_universe_snapshot();
        let policy = test_policy(None)?;
        let owner = OwnerInputs::default();
        let inputs = stage_inputs(&snapshot, &policy, &owner);

        let stage1 = run_stage1(&inputs)?;

        let mismatched_inputs = StageInputs {
            snapshot_id: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            ..inputs
        };
        let mismatched = run_stage2_survivor_review(&mismatched_inputs, &stage1);
        assert!(matches!(mismatched, Err(Error::Integrity(_))));

        Ok(())
    }

    #[test]
    fn stage1_funnel_result_serializes_cleanly_and_classifies_statuses() -> Result<()> {
        let snapshot = synthetic_universe_snapshot();
        let policy = test_policy(Some(Decimal::from(50_000_000_i64)))?;
        let owner = OwnerInputs::default();
        let inputs = stage_inputs(&snapshot, &policy, &owner);

        let stage1 = run_stage1(&inputs)?;
        let json = serde_json::to_string(&stage1)?;
        let roundtrip: Stage1FunnelResult = serde_json::from_str(&json)?;
        assert_eq!(roundtrip, stage1);

        assert!(!is_stage1_survivor(
            F4Status::AnchorFailed,
            Stage1Options::default()
        ));
        assert!(is_stage1_survivor(F4Status::Pass, Stage1Options::default()));
        assert!(is_stage1_survivor(
            F4Status::WatchTrend,
            Stage1Options::default()
        ));
        assert!(is_stage1_survivor(
            F4Status::WatchPrice,
            Stage1Options::default()
        ));
        assert!(!is_stage1_survivor(
            F4Status::DataIncomplete,
            Stage1Options::default()
        ));
        assert!(is_stage1_survivor(
            F4Status::DataIncomplete,
            Stage1Options {
                data_incomplete: DataIncompletePolicy::RetainForStage2,
            }
        ));

        let mut reasons = vec!["first".to_owned(), "second".to_owned()];
        append_unique_reasons(
            &mut reasons,
            &["second".to_owned(), "third".to_owned(), "first".to_owned()],
        )?;
        assert_eq!(reasons, vec!["first", "second", "third"]);

        let surv01 = stage1
            .survivors
            .iter()
            .find(|survivor| survivor.issuer_id == "SURV01")
            .ok_or_else(|| Error::NotFound("SURV01 survivor".into()))?;
        assert!(surv01.market_cap.is_some());
        assert_eq!(
            Stage1RejectionCode::BelowInvestableMarketCap.as_str(),
            "below_investable_market_cap"
        );
        assert!(valid_10_digit_cik(Some("0000320193")).is_some());
        assert!(valid_10_digit_cik(Some("0000000000")).is_none());
        assert!(valid_10_digit_cik(Some("320193")).is_none());

        Ok(())
    }

    #[test]
    fn rejection_code_for_returns_none_for_survivor_statuses() -> Result<()> {
        let snapshot = synthetic_universe_snapshot();
        let policy = test_policy(Some(Decimal::from(50_000_000_i64)))?;
        let owner = OwnerInputs::default();
        let full_run = evaluate_weekly(
            &snapshot,
            SNAPSHOT_ID,
            &policy,
            POLICY_HASH,
            &owner,
            None,
            None,
        )?;
        let mut base = full_run
            .securities
            .first()
            .cloned()
            .ok_or_else(|| Error::NotFound("sample security".into()))?;

        for survivor_status in [
            F4Status::Pass,
            F4Status::WatchTrend,
            F4Status::WatchPrice,
            F4Status::ReviewRequired,
        ] {
            base.status = survivor_status;
            assert_eq!(rejection_code_for(&base), None);
        }

        base.status = F4Status::AnchorFailed;
        assert_eq!(
            rejection_code_for(&base),
            Some(Stage1RejectionCode::AnchorFailed)
        );
        base.status = F4Status::ValueTrap;
        assert_eq!(
            rejection_code_for(&base),
            Some(Stage1RejectionCode::ValueTrap)
        );
        base.status = F4Status::DataIncomplete;
        assert_eq!(
            rejection_code_for(&base),
            Some(Stage1RejectionCode::DataIncomplete)
        );

        Ok(())
    }
}
