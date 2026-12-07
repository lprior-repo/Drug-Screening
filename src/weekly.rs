//! Weekly Filter 4 report: a deterministic Markdown summary of one F4 run,
//! the change since the previous week, and the review items with any AI
//! answers attached. Answers are annotations only; they never change a status.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::{
    error::{Error, Result},
    filter4::{F4Run, F4Status, Gate, SecurityResult},
};

pub const ANSWERS_SCHEMA_VERSION: u32 = 1;
const MAX_ANSWER_WORDS: usize = 120;
const MAX_ANSWERS: usize = 5_000;
const WATCHLIST_ROWS: usize = 25;
const TRAP_ROWS: usize = 15;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// The evidence answers the question.
    Resolved,
    /// The evidence points against the company on this question.
    Concern,
    /// The AI could not settle it; the owner needs to look.
    Unsure,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    High,
    Medium,
    Low,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ReviewAnswer {
    pub id: String,
    pub verdict: Verdict,
    pub confidence: Confidence,
    pub answer: String,
    #[serde(default)]
    pub sources: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ReviewAnswers {
    pub schema_version: u32,
    /// SHA-256 of the f4.json these answers were written against.
    pub f4_sha256: String,
    pub answers: Vec<ReviewAnswer>,
}

/// Check an answers file against the run it claims to answer.
pub fn validate_answers(run: &F4Run, f4_sha256: &str, answers: &ReviewAnswers) -> Result<()> {
    if answers.schema_version != ANSWERS_SCHEMA_VERSION {
        return Err(Error::Invalid("unsupported review answers schema".into()));
    }
    if answers.f4_sha256 != f4_sha256 {
        return Err(Error::Invalid(
            "review answers were written for a different f4.json".into(),
        ));
    }
    if answers.answers.len() > MAX_ANSWERS {
        return Err(Error::Limit("review answer count".into()));
    }
    let known: BTreeSet<&str> = run
        .review_items
        .iter()
        .map(|item| item.id.as_str())
        .collect();
    let mut seen = BTreeSet::new();
    for answer in &answers.answers {
        if !known.contains(answer.id.as_str()) {
            return Err(Error::Invalid(format!(
                "answer {} does not match a review item",
                answer.id
            )));
        }
        if !seen.insert(answer.id.as_str()) {
            return Err(Error::Invalid(format!("duplicate answer {}", answer.id)));
        }
        let words = answer.answer.split_whitespace().count();
        if words == 0 || words > MAX_ANSWER_WORDS {
            return Err(Error::Invalid(format!(
                "answer {} must be 1–{MAX_ANSWER_WORDS} words",
                answer.id
            )));
        }
        if answer.verdict != Verdict::Unsure && answer.sources.is_empty() {
            return Err(Error::Invalid(format!(
                "answer {} needs at least one source unless its verdict is unsure",
                answer.id
            )));
        }
        if answer.sources.len() > 10 || answer.sources.iter().any(|s| s.len() > 500) {
            return Err(Error::Limit(format!("sources for {}", answer.id)));
        }
    }
    Ok(())
}

fn money(value: Option<Decimal>) -> String {
    value.map_or_else(|| "–".into(), |v| format!("{:.2}", v.round_dp(2)))
}

fn percent(value: Option<Decimal>) -> String {
    value
        .and_then(|v| v.checked_mul(Decimal::ONE_HUNDRED))
        .map_or_else(|| "–".into(), |v| format!("{:.1}%", v.round_dp(1)))
}

fn plain(value: Option<Decimal>, places: u32) -> String {
    value.map_or_else(|| "–".into(), |v| v.round_dp(places).to_string())
}

fn dated(value: Option<Decimal>, date: Option<&str>) -> String {
    match (value, date) {
        (Some(v), Some(d)) => format!("{}% ({d})", v.round_dp(2)),
        (Some(v), None) => format!("{}%", v.round_dp(2)),
        _ => "missing (set FRED_API_KEY)".into(),
    }
}

fn cell(text: &str) -> String {
    text.replace('|', "/").replace(['\n', '\r'], " ")
}

/// Distance above trigger as a fraction (0.10 = price is 10% above trigger).
fn above_trigger(item: &SecurityResult) -> Option<Decimal> {
    let price = item.price?;
    let trigger = item
        .valuation
        .trigger_price
        .filter(|t| *t > Decimal::ZERO)?;
    price.checked_div(trigger)?.checked_sub(Decimal::ONE)
}

fn failed_gates(item: &SecurityResult) -> String {
    let gates = [
        ("cash profitability", &item.gates.cash_profitability),
        ("cash conversion", &item.gates.cash_conversion),
        ("accruals", &item.gates.accruals),
        ("dilution", &item.gates.dilution),
        ("asset growth", &item.gates.asset_growth),
    ];
    gates
        .iter()
        .filter(|(_, gate)| matches!(gate, Gate::Fail(_)))
        .map(|(name, _)| *name)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Render the weekly report. `previous` is last week's run, if any.
pub fn render(
    run: &F4Run,
    previous: Option<&F4Run>,
    answers: Option<&ReviewAnswers>,
) -> Result<String> {
    let mut out = String::new();
    let m = &run.market;
    let w = |out: &mut String, text: String| -> Result<()> {
        out.write_str(&text)
            .map_err(|_| Error::Invalid("report formatting".into()))
    };
    w(
        &mut out,
        format!("# Weekly value screen — {}\n\n", run.as_of),
    )?;
    w(
        &mut out,
        format!(
            "Snapshot `{}` · policy `{}` · engine {}\n\n",
            run.snapshot_id.get(..12).unwrap_or(&run.snapshot_id),
            run.policy_hash.get(..12).unwrap_or(&run.policy_hash),
            run.engine_version
        ),
    )?;

    w(&mut out, "## Bottom line\n\n".into())?;
    let passes: Vec<&SecurityResult> = run
        .securities
        .iter()
        .filter(|item| item.status == F4Status::Pass)
        .collect();
    let blocking = run.review_items.iter().filter(|item| item.blocking).count();
    if let Some(cash) = &run.cash_recommendation {
        w(&mut out, format!("{cash}\n\n"))?;
    } else {
        w(
            &mut out,
            format!(
                "{} {} Filter 4 at today's price. Each still needs Filters 5 and 7 (and Filters 1–3 cards) before any purchase.\n\n",
                passes.len(),
                if passes.len() == 1 {
                    "company passes"
                } else {
                    "companies pass"
                }
            ),
        )?;
    }
    w(
        &mut out,
        format!(
            "{blocking} open question{} block a result; {} more are context for the AI pass.\n\n",
            if blocking == 1 { "" } else { "s" },
            run.review_items.len().saturating_sub(blocking)
        ),
    )?;

    w(
        &mut out,
        "## Market\n\n| Measure | Value |\n|---|---|\n".into(),
    )?;
    let defensive = match m.defensive {
        Some(true) => "**defensive** — no quality-premium exceptions",
        Some(false) => "normal",
        None => "unknown (missing inputs)",
    };
    for (label, value) in [
        (
            "Investment-grade yield",
            dated(m.ig_yield, m.ig_yield_date.as_deref()),
        ),
        (
            "10-year Treasury",
            dated(m.treasury_10y, m.treasury_10y_date.as_deref()),
        ),
        (
            "3-month T-bill",
            dated(m.tbill_3m, m.tbill_3m_date.as_deref()),
        ),
        (
            "CAPE used",
            format!(
                "{} ({})",
                plain(m.cape_used, 1),
                if m.owner_cape.is_some() {
                    m.owner_cape_source.as_deref().unwrap_or("owner")
                } else {
                    "computed from the screened companies"
                }
            ),
        ),
        (
            "CAPE computed from screened companies",
            format!(
                "{} over {} companies",
                plain(m.universe_cape, 1),
                m.universe_cape_issuers
            ),
        ),
        (
            "Index earnings yield (screened companies)",
            percent(m.universe_earnings_yield),
        ),
        ("Market stance", defensive.into()),
        ("FCF-yield hurdle", percent(m.fcf_yield_hurdle)),
    ] {
        w(&mut out, format!("| {label} | {} |\n", cell(&value)))?;
    }
    w(&mut out, "\n".into())?;

    if !passes.is_empty() {
        w(
            &mut out,
            "## Passes Filter 4\n\n| Ticker | Company | Price | Trigger | Value | Price/value | FCF yield | Value basis |\n|---|---|---:|---:|---:|---:|---:|---|\n".into(),
        )?;
        for item in &passes {
            w(
                &mut out,
                format!(
                    "| {} | {} | {} | {} | {} | {} | {} | {} |\n",
                    item.ticker,
                    cell(&item.name),
                    money(item.price),
                    money(item.valuation.trigger_price),
                    money(item.valuation.intrinsic_value_per_share),
                    plain(item.valuation.price_to_value, 2),
                    percent(item.metrics.normalized_fcf_yield),
                    cell(&item.valuation.lens)
                ),
            )?;
        }
        w(&mut out, "\n".into())?;
    }

    let mut watch: Vec<&SecurityResult> = run
        .securities
        .iter()
        .filter(|item| matches!(item.status, F4Status::WatchPrice | F4Status::WatchTrend))
        .collect();
    watch.sort_by(|a, b| {
        above_trigger(a)
            .cmp(&above_trigger(b))
            .then_with(|| a.ticker.cmp(&b.ticker))
    });
    if !watch.is_empty() {
        w(
            &mut out,
            format!(
                "## Watchlist ({} total, nearest to trigger first)\n\n| Ticker | Company | Price | Trigger | Above trigger | FCF yield | 12-month change | Why waiting |\n|---|---|---:|---:|---:|---:|---:|---|\n",
                watch.len()
            ),
        )?;
        for item in watch.iter().take(WATCHLIST_ROWS) {
            let why = if item.status == F4Status::WatchTrend {
                "price passes; trend in weakest fifth"
            } else {
                "price above trigger"
            };
            w(
                &mut out,
                format!(
                    "| {} | {} | {} | {} | {} | {} | {} | {} |\n",
                    item.ticker,
                    cell(&item.name),
                    money(item.price),
                    money(item.valuation.trigger_price),
                    percent(above_trigger(item)),
                    percent(item.metrics.normalized_fcf_yield),
                    percent(item.trend.twelve_month_return),
                    why
                ),
            )?;
        }
        w(&mut out, "\n".into())?;
    }

    // Review items, blocking first, grouped by ticker.
    if !run.review_items.is_empty() {
        let answered: BTreeMap<&str, &ReviewAnswer> = answers
            .map(|set| {
                set.answers
                    .iter()
                    .map(|answer| (answer.id.as_str(), answer))
                    .collect()
            })
            .unwrap_or_default();
        w(&mut out, "## Questions the code cannot settle\n\n".into())?;
        w(&mut out, "Blocking questions hold a company's result until you decide. AI answers below are notes for you; they never change a status.\n\n".into())?;
        let mut items: Vec<_> = run.review_items.iter().collect();
        items.sort_by(|a, b| b.blocking.cmp(&a.blocking).then_with(|| a.id.cmp(&b.id)));
        for item in items {
            w(
                &mut out,
                format!(
                    "- **{}** `{}`{} — {}\n",
                    item.ticker,
                    item.code,
                    if item.blocking { " (blocking)" } else { "" },
                    cell(&item.question)
                ),
            )?;
            if let Some(answer) = answered.get(item.id.as_str()) {
                w(
                    &mut out,
                    format!(
                        "  - AI ({:?}, {:?} confidence): {}{}\n",
                        answer.verdict,
                        answer.confidence,
                        cell(&answer.answer),
                        if answer.sources.is_empty() {
                            String::new()
                        } else {
                            format!(" Sources: {}", cell(&answer.sources.join("; ")))
                        }
                    ),
                )?;
            } else {
                w(&mut out, "  - AI: not answered yet\n".into())?;
            }
        }
        w(&mut out, "\n".into())?;
    }

    if let Some(previous) = previous {
        let before: BTreeMap<&str, F4Status> = previous
            .securities
            .iter()
            .map(|item| (item.ticker.as_str(), item.status))
            .collect();
        let mut changes = Vec::new();
        for item in &run.securities {
            match before.get(item.ticker.as_str()) {
                Some(old) if *old != item.status => changes.push(format!(
                    "- {}: {} → {}",
                    item.ticker,
                    old.label(),
                    item.status.label()
                )),
                None => changes.push(format!("- {}: new → {}", item.ticker, item.status.label())),
                _ => {}
            }
        }
        let current: BTreeSet<&str> = run.securities.iter().map(|i| i.ticker.as_str()).collect();
        for ticker in before.keys() {
            if !current.contains(ticker) {
                changes.push(format!("- {ticker}: left the screened universe"));
            }
        }
        w(&mut out, format!("## Changes since {}\n\n", previous.as_of))?;
        if changes.is_empty() {
            w(&mut out, "No status changed.\n\n".into())?;
        } else {
            w(&mut out, format!("{}\n\n", changes.join("\n")))?;
        }
    }

    let mut traps: Vec<&SecurityResult> = run
        .securities
        .iter()
        .filter(|item| item.status == F4Status::ValueTrap)
        .collect();
    traps.sort_by(|a, b| {
        a.ranking
            .position
            .cmp(&b.ranking.position)
            .then_with(|| a.ticker.cmp(&b.ticker))
    });
    if !traps.is_empty() {
        w(
            &mut out,
            format!(
                "## Cheap but failing a value-trap gate ({})\n\n| Ticker | Value rank | FCF yield | Failed |\n|---|---:|---:|---|\n",
                traps.len()
            ),
        )?;
        for item in traps.iter().take(TRAP_ROWS) {
            w(
                &mut out,
                format!(
                    "| {} | {} | {} | {} |\n",
                    item.ticker,
                    item.ranking
                        .position
                        .map_or_else(|| "–".into(), |p| p.to_string()),
                    percent(item.metrics.normalized_fcf_yield),
                    failed_gates(item)
                ),
            )?;
        }
        w(&mut out, "\n".into())?;
    }

    w(
        &mut out,
        "## Coverage\n\n| Status | Companies |\n|---|---:|\n".into(),
    )?;
    for (status, count) in &run.status_counts {
        w(&mut out, format!("| {status} | {count} |\n"))?;
    }
    let mut missing: BTreeMap<String, usize> = BTreeMap::new();
    for item in run
        .securities
        .iter()
        .filter(|item| item.status == F4Status::DataIncomplete)
    {
        for reason in &item.reasons {
            let entry = missing.entry(reason.clone()).or_insert(0);
            *entry = entry.saturating_add(1);
        }
    }
    if !missing.is_empty() {
        let mut ranked: Vec<_> = missing.into_iter().collect();
        ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        w(
            &mut out,
            "\nMost common reasons data is incomplete:\n\n".into(),
        )?;
        for (reason, count) in ranked.into_iter().take(8) {
            w(&mut out, format!("- {count} × {}\n", cell(&reason)))?;
        }
    }
    Ok(out)
}
