use std::{collections::BTreeMap, fmt::Write};

use rust_decimal::RoundingStrategy;
use serde::Serialize;

use crate::{
    ENGINE_VERSION,
    error::{Error, Result},
    model::{Observation, Snapshot, SnapshotMode},
};

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Coverage {
    pub universe_members: usize,
    pub issuers: usize,
    pub members_with_price: usize,
    pub members_with_at_least_seven_annuals: usize,
    pub members_with_at_least_ten_annuals: usize,
    pub named_gaps: usize,
    pub failed_fetches: usize,
    pub complete_data_members: usize,
    pub light_card_members: usize,
    pub complete_deep_questionnaire_members: usize,
    pub calculation_readiness: &'static str,
}

pub fn coverage(snapshot: &Snapshot) -> Coverage {
    let issuers: BTreeMap<_, _> = snapshot
        .issuers
        .iter()
        .map(|issuer| (issuer.id.as_str(), issuer))
        .collect();
    let history = |years| {
        snapshot
            .securities
            .iter()
            .filter(|security| {
                issuers
                    .get(security.issuer_id.as_str())
                    .is_some_and(|issuer| issuer.annuals.len() >= years)
            })
            .count()
    };
    Coverage {
        universe_members: snapshot.securities.len(),
        issuers: snapshot.issuers.len(),
        members_with_price: snapshot
            .securities
            .iter()
            .filter(|security| security.price.amount().is_some())
            .count(),
        members_with_at_least_seven_annuals: history(7),
        members_with_at_least_ten_annuals: history(10),
        named_gaps: snapshot.gaps.len(),
        failed_fetches: snapshot
            .attempts
            .iter()
            .filter(|attempt| attempt.state == crate::model::AttemptState::Failed)
            .count(),
        complete_data_members: 0,
        light_card_members: 0,
        complete_deep_questionnaire_members: 0,
        calculation_readiness: "not_qualified_in_snapshot_slice",
    }
}

pub fn summary(snapshot_id: &str, snapshot: &Snapshot) -> Result<String> {
    let coverage = coverage(snapshot);
    let mut out = String::new();
    push(&mut out, format_args!("Snapshot {snapshot_id}"))?;
    push(
        &mut out,
        format_args!(
            "Scope: {} | as of {}",
            mode_name(&snapshot.mode),
            snapshot.as_of
        ),
    )?;
    push(
        &mut out,
        format_args!(
            "Securities: {} | issuers: {}",
            coverage.universe_members, coverage.issuers
        ),
    )?;
    push(
        &mut out,
        format_args!(
            "Universe cross-check: {}",
            safe_text(&snapshot.universe.cross_check, 120)
        ),
    )?;
    push(
        &mut out,
        format_args!(
            "Prices present: {} | >=7 annuals: {} | >=10 annuals: {}",
            coverage.members_with_price,
            coverage.members_with_at_least_seven_annuals,
            coverage.members_with_at_least_ten_annuals
        ),
    )?;
    push(
        &mut out,
        format_args!(
            "Data qualified for calculations: 0 (next slice) | light cards: 0 | deep reviews: 0"
        ),
    )?;
    push(
        &mut out,
        format_args!(
            "Raw payload attributions: {} | named gaps: {} | failed fetches: {}",
            snapshot.payloads.len(),
            coverage.named_gaps,
            coverage.failed_fetches
        ),
    )?;
    push(&mut out, format_args!("Policy: {}", snapshot.policy_hash))?;
    push(
        &mut out,
        format_args!("Snapshot evidence only; investment values and statuses are not calculated."),
    )?;
    if !snapshot.gaps.is_empty() {
        push(
            &mut out,
            format_args!("First gaps (use explain or export for the complete record):"),
        )?;
        for gap in snapshot.gaps.iter().take(12) {
            push(
                &mut out,
                format_args!(
                    "  {} | {} | {}",
                    gap.subject.as_deref().map_or("run", |value| value),
                    safe_text(&gap.code, 50),
                    safe_text(&gap.detail, 120)
                ),
            )?;
        }
    }
    Ok(out)
}

pub fn explain(snapshot_id: &str, snapshot: &Snapshot, ticker: &str) -> Result<String> {
    let security = snapshot
        .securities
        .iter()
        .find(|security| security.ticker == ticker)
        .ok_or_else(|| Error::NotFound(format!("security {ticker}")))?;
    let issuer = snapshot
        .issuers
        .iter()
        .find(|issuer| issuer.id == security.issuer_id)
        .ok_or_else(|| Error::Integrity("security has no issuer".into()))?;
    let mut out = String::new();
    push(
        &mut out,
        format_args!("{} — {}", security.ticker, safe_text(&issuer.name, 100)),
    )?;
    push(
        &mut out,
        format_args!("Snapshot {snapshot_id} | {}", mode_name(&snapshot.mode)),
    )?;
    push(
        &mut out,
        format_args!(
            "Issuer {} | CIK {}",
            issuer.id,
            issuer.cik.as_deref().map_or("missing", |value| value)
        ),
    )?;
    push(
        &mut out,
        format_args!(
            "Price: {} | date {}",
            observation_display(&security.price),
            security
                .price_date
                .as_deref()
                .map_or("missing", |value| value)
        ),
    )?;
    push(
        &mut out,
        format_args!(
            "Sector: {} | industry: {}",
            issuer.sector.as_deref().map_or("missing", |value| value),
            issuer.industry.as_deref().map_or("missing", |value| value)
        ),
    )?;
    push(
        &mut out,
        format_args!(
            "Annual observations: {} | split events: {}",
            issuer.annuals.len(),
            security.splits.len()
        ),
    )?;
    push(
        &mut out,
        format_args!(
            "Share basis: {}",
            security
                .share_basis
                .as_deref()
                .map_or("unverified", |value| value)
        ),
    )?;
    if let Some(annual) = issuer
        .annuals
        .iter()
        .max_by_key(|annual| &annual.period_end)
    {
        push(
            &mut out,
            format_args!(
                "Latest fiscal period: {} ({})",
                annual.period_end, annual.currency
            ),
        )?;
        for (field, value) in annual.fields.iter().take(16) {
            push(
                &mut out,
                format_args!("  {field}: {}", observation_display(value)),
            )?;
        }
    }
    push(
        &mut out,
        format_args!("Source gaps (including run-wide gaps):"),
    )?;
    let mut shown = 0usize;
    let mut total = 0usize;
    for gap in &snapshot.gaps {
        if gap
            .subject
            .as_deref()
            .is_none_or(|subject| subject == ticker || subject == issuer.id)
        {
            total = total.saturating_add(1);
            if shown < 36 {
                push(
                    &mut out,
                    format_args!(
                        "  {}: {}",
                        safe_text(&gap.code, 50),
                        safe_text(&gap.detail, 120)
                    ),
                )?;
                shown = shown.saturating_add(1);
            }
        }
    }
    if total > shown {
        push(
            &mut out,
            format_args!(
                "{} more gaps; use --full <path> for the complete record.",
                total.saturating_sub(shown)
            ),
        )?;
    }
    push(
        &mut out,
        format_args!(
            "No value, price trigger, investment status, or research verdict is implied by this snapshot."
        ),
    )?;
    Ok(out)
}

pub fn explanation_json(snapshot_id: &str, snapshot: &Snapshot, ticker: &str) -> Result<Vec<u8>> {
    let security = snapshot
        .securities
        .iter()
        .find(|security| security.ticker == ticker)
        .ok_or_else(|| Error::NotFound(format!("security {ticker}")))?;
    let issuer = snapshot
        .issuers
        .iter()
        .find(|issuer| issuer.id == security.issuer_id)
        .ok_or_else(|| Error::Integrity("security has no issuer".into()))?;
    let gaps: Vec<_> = snapshot
        .gaps
        .iter()
        .filter(|gap| {
            gap.subject
                .as_deref()
                .is_none_or(|subject| subject == ticker || subject == issuer.id)
        })
        .collect();
    Ok(serde_json::to_vec_pretty(&serde_json::json!({
        "engine_version": ENGINE_VERSION, "snapshot_id": snapshot_id, "as_of": snapshot.as_of,
        "mode": snapshot.mode, "security": security, "issuer": issuer, "gaps": gaps,
        "scope": "snapshot evidence only; no investment status"
    }))?)
}

pub fn csv_bytes(snapshot: &Snapshot) -> Result<Vec<u8>> {
    let mut writer = csv::Writer::from_writer(Vec::new());
    writer.write_record([
        "ticker",
        "issuer_id",
        "mode",
        "as_of",
        "price_state",
        "price",
        "price_date",
        "annual_count",
        "scope",
    ])?;
    let issuers: BTreeMap<_, _> = snapshot
        .issuers
        .iter()
        .map(|issuer| (issuer.id.as_str(), issuer))
        .collect();
    for security in &snapshot.securities {
        let (state, value) = match &security.price {
            Observation::Value { amount, .. } => ("value", amount.to_string()),
            Observation::Missing { .. } => ("missing", String::new()),
            Observation::NotApplicable { .. } => ("not_applicable", String::new()),
        };
        let years = issuers
            .get(security.issuer_id.as_str())
            .map_or(0, |issuer| issuer.annuals.len())
            .to_string();
        writer.write_record([
            security.ticker.as_str(),
            security.issuer_id.as_str(),
            mode_name(&snapshot.mode),
            snapshot.as_of.as_str(),
            state,
            value.as_str(),
            security.price_date.as_deref().map_or("", |date| date),
            years.as_str(),
            "snapshot_only",
        ])?;
    }
    writer.flush()?;
    writer
        .into_inner()
        .map_err(|error| Error::Io(error.into_error()))
}

fn observation_display(value: &Observation) -> String {
    match value {
        Observation::Value { amount, provenance } => format!(
            "{} {}",
            amount.round_dp_with_strategy(2, RoundingStrategy::MidpointNearestEven),
            safe_text(&provenance.unit, 30)
        ),
        Observation::Missing { reason } => format!("MISSING ({})", safe_text(reason, 100)),
        Observation::NotApplicable { reason } => format!("N/A ({})", safe_text(reason, 100)),
    }
}

fn mode_name(mode: &SnapshotMode) -> &'static str {
    match mode {
        SnapshotMode::Fixture => "SYNTHETIC FIXTURE",
        SnapshotMode::Live => "LIVE SOURCE CAPTURE",
    }
}

fn safe_text(value: &str, cap: usize) -> String {
    value
        .chars()
        .filter(|character| !character.is_control())
        .take(cap)
        .collect()
}

fn push(out: &mut String, args: std::fmt::Arguments<'_>) -> Result<()> {
    out.write_fmt(args)
        .map_err(|_| Error::Invalid("cannot format report".into()))?;
    out.push('\n');
    Ok(())
}
