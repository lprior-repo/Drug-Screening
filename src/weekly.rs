//! Weekly Filter 4 report: a deterministic Markdown summary of one F4 run,
//! the change since the previous week, and the review items with any AI
//! answers attached. Answers are annotations only; they never change a status.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::{
    error::{Error, Result},
    filter4::{F4Run, F4Status, Gate, SecurityResult, TimingState},
};

pub const ANSWERS_SCHEMA_VERSION: u32 = 1;
const MAX_ANSWER_WORDS: usize = 120;
const MAX_ANSWER_BYTES: usize = 2_000;
const MAX_ANSWERS: usize = 50_000;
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
        if answer.answer.len() > MAX_ANSWER_BYTES || answer.answer.chars().any(char::is_control) {
            return Err(Error::Limit(format!("answer text for {}", answer.id)));
        }
        if answer.verdict != Verdict::Unsure && answer.sources.is_empty() {
            return Err(Error::Invalid(format!(
                "answer {} needs at least one source unless its verdict is unsure",
                answer.id
            )));
        }
        if answer.sources.len() > 10
            || answer
                .sources
                .iter()
                .any(|s| s.trim().is_empty() || s.len() > 500 || s.chars().any(char::is_control))
        {
            return Err(Error::Limit(format!("sources for {}", answer.id)));
        }
    }
    Ok(())
}

fn money(value: Option<Decimal>) -> String {
    value.map_or_else(|| "–".into(), |v| format!("{:.2}", v.round_dp(2)))
}

fn percent(value: Option<Decimal>) -> String {
    match value {
        None => "–".into(),
        Some(v) => match v.checked_mul(Decimal::ONE_HUNDRED) {
            Some(pct) => format!("{:.1}%", pct.round_dp(1)),
            None => "overflow".into(),
        },
    }
}

fn plain(value: Option<Decimal>, places: u32) -> String {
    value.map_or_else(|| "–".into(), |v| v.round_dp(places).to_string())
}

fn dated(value: Option<Decimal>, date: Option<&str>) -> String {
    match (value, date) {
        (Some(v), Some(d)) => format!("{}% ({d})", v.round_dp(2)),
        (Some(v), None) => format!("{}%", v.round_dp(2)),
        (None, Some(date)) => format!("stale (latest {date})"),
        (None, None) => "missing".into(),
    }
}

fn label<'a>(value: Option<&'a str>, absent: &'a str) -> &'a str {
    match value {
        Some(value) => value,
        None => absent,
    }
}

fn cell(text: &str) -> String {
    text.chars()
        .filter_map(|c| match c {
            '|' => Some('/'),
            '\n' | '\r' => Some(' '),
            c if c.is_ascii_control() => None,
            c => Some(c),
        })
        .collect()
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

fn outcome(pass: Option<bool>) -> &'static str {
    match pass {
        Some(true) => "passes",
        Some(false) => "fails",
        None => "unverified",
    }
}

fn timing(item: &SecurityResult) -> &'static str {
    match item.trend.state {
        Some(TimingState::Confirmed) => "confirmed",
        Some(TimingState::Weak) => "weak trend",
        Some(TimingState::WaitForStabilization) => {
            "waiting for stabilization at a lower entry price"
        }
        Some(TimingState::Unverified) | None => "unverified",
    }
}

fn candidate_evidence(item: &SecurityResult, blockers: &[&str]) -> String {
    let anchor = &item.anchors;
    let alternatives = &item.alternatives;
    let mut facts = vec![
        format!(
            "P/E {} (limit {}, {}), bond spread {} ({}), EV/EBIT {} (own range {}–{}, {} fiscal closes, peer median {}, {} peers)",
            plain(anchor.normalized_pe, 2),
            plain(anchor.pe_limit_applied, 2),
            outcome(anchor.pe_passes),
            percent(anchor.earnings_yield_spread),
            outcome(anchor.earnings_yield_passes),
            plain(anchor.ev_to_ebit, 2),
            plain(anchor.ev_to_ebit_own_min, 2),
            plain(anchor.ev_to_ebit_own_max, 2),
            anchor.ev_to_ebit_own_years,
            plain(anchor.ev_to_ebit_peer_median, 2),
            anchor.ev_to_ebit_peers,
        ),
        format!(
            "FCF yield spreads over IG {}, 3-month Treasury {}, other qualifying issuers {} ({} comparisons)",
            percent(alternatives.fcf_spread_over_ig),
            percent(alternatives.fcf_spread_over_tbill),
            percent(alternatives.fcf_spread_over_median_passer),
            alternatives.comparable_issuers,
        ),
        format!(
            "Discount after 25% value shock {}, stressed value {}, stressed trigger {}, timing {}",
            percent(item.valuation.stress_discount),
            money(item.valuation.stressed_intrinsic_value_per_share),
            money(item.valuation.stress_trigger_price),
            timing(item),
        ),
    ];
    facts.extend(item.reasons.iter().chain(&item.caveats).cloned());
    if !blockers.is_empty() {
        facts.push(format!("Open blockers ({})", blockers.join(", ")));
    }
    cell(&facts.join(". "))
}

fn render_factor_coverage(out: &mut String, run: &F4Run) -> Result<()> {
    let factors = [
        "Normalized free-cash-flow yield",
        "Operating cash-flow yield",
        "EBITDA / enterprise value",
        "Normalized earnings yield",
        "Net payout yield",
        "Book / price (diagnostic)",
    ];
    let mut covered: [BTreeSet<&str>; 6] = std::array::from_fn(|_| BTreeSet::new());
    let mut complete = BTreeSet::new();
    let mut standard = BTreeSet::new();
    for item in run
        .securities
        .iter()
        .filter(|item| item.sector_group == "standard")
    {
        standard.insert(&item.issuer_id);
        let metrics = &item.metrics;
        let values = [
            metrics.normalized_fcf_yield,
            metrics.operating_cash_flow_yield,
            metrics.ebitda_to_ev,
            metrics.normalized_earnings_yield,
            metrics.net_payout_yield,
            metrics.book_to_price,
        ];
        for (value, issuers) in values.iter().zip(&mut covered) {
            if value.is_some() {
                issuers.insert(&item.issuer_id);
            }
        }
        if values.iter().take(5).all(Option::is_some) {
            complete.insert(&item.issuer_id);
        }
    }
    writeln!(
        out,
        "\n| Factor coverage | Standard issuers ({} total) |\n|---|---:|",
        standard.len()
    )
    .map_err(|_| Error::Invalid("report formatting".into()))?;
    for (factor, issuers) in factors.iter().zip(covered) {
        writeln!(out, "| {factor} | {} |", issuers.len())
            .map_err(|_| Error::Invalid("report formatting".into()))?;
    }
    writeln!(out, "| All five ranking factors | {} |", complete.len())
        .map_err(|_| Error::Invalid("report formatting".into()))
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
    let mut blockers: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for item in run.review_items.iter().filter(|item| item.blocking) {
        blockers.entry(&item.ticker).or_default().push(&item.code);
    }
    let passes: Vec<&SecurityResult> = run
        .securities
        .iter()
        .filter(|item| {
            item.status == F4Status::Pass && !blockers.contains_key(item.ticker.as_str())
        })
        .collect();
    let blocking = run.review_items.iter().filter(|item| item.blocking).count();
    let issuers = run
        .securities
        .iter()
        .map(|item| &item.issuer_id)
        .collect::<BTreeSet<_>>();
    let ranked = run
        .securities
        .iter()
        .fold(0, |count, item| count.max(item.ranking.ranked));
    w(
        &mut out,
        format!(
            "{} listings across {} issuers. {ranked} issuers ranked.\n\n",
            run.securities.len(),
            issuers.len()
        ),
    )?;
    if let Some(source) = &run.roster_source {
        let status = if run.roster_membership_complete == Some(true) {
            "membership verified"
        } else {
            "membership provisional"
        };
        w(&mut out, format!("Roster {} ({status}).\n\n", cell(source)))?;
    }
    if let Some(cash) = run
        .cash_recommendation
        .as_deref()
        .filter(|_| passes.is_empty())
    {
        w(&mut out, format!("{cash}\n\n"))?;
    } else if passes.is_empty() {
        w(
            &mut out,
            "No verified Filter 4 passes. See coverage and open evidence below.\n\n".into(),
        )?;
    } else {
        w(
            &mut out,
            format!(
                "{} {} Filter 4 at the recorded close. Before a purchase, verify all seven filters and record the owner decision.\n\n",
                passes.len(),
                if passes.len() == 1 {
                    "company passes"
                } else {
                    "companies pass"
                }
            ),
        )?;
    }
    if let Some(minimum) = run
        .minimum_ranked_issuers
        .filter(|minimum| ranked < *minimum)
    {
        w(
            &mut out,
            format!(
                "The cheapest-third test requires at least {minimum} comparable issuers. Any positions in the smaller cohort are for research.\n\n"
            ),
        )?;
    }
    w(
        &mut out,
        format!(
            "{blocking} open question{} block a result. {} more are research notes.\n\n",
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
            "Investment-grade effective yield (BAMLC0A0CMEY)",
            dated(m.ig_yield, m.ig_yield_date.as_deref()),
        ),
        (
            "10-year Treasury",
            dated(m.treasury_10y, m.treasury_10y_date.as_deref()),
        ),
        (
            "3-month Treasury",
            format!(
                "{} ({})",
                dated(m.tbill_3m, m.tbill_3m_date.as_deref()),
                label(m.tbill_series.as_deref(), "yield basis unverified"),
            ),
        ),
        (
            "CAPE used",
            format!(
                "{} ({})",
                plain(m.cape_used, 1),
                label(m.owner_cape_source.as_deref(), "source unverified")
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
            "Screened-universe earnings yield (diagnostic)",
            percent(m.universe_earnings_yield),
        ),
        (
            "Verified S&P 500 earnings yield",
            format!(
                "{} ({})",
                percent(m.verified_sp500_earnings_yield),
                label(
                    m.verified_sp500_earnings_yield_source.as_deref(),
                    "source missing"
                ),
            ),
        ),
        (
            "Market stance",
            format!("{} ({})", defensive, m.defensive_reason),
        ),
        ("FCF-yield hurdle", percent(m.fcf_yield_hurdle)),
    ] {
        w(&mut out, format!("| {label} | {} |\n", cell(&value)))?;
    }
    if !m.cpi_bridged_months.is_empty() {
        let months = m.cpi_bridged_months.join(", ");
        w(
            &mut out,
            format!(
                "| CPI months bridged | {} (no index published; each rebuilt as the mean of its neighbours) |\n",
                cell(&months)
            ),
        )?;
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
                    cell(&item.ticker),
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
        for item in &passes {
            w(
                &mut out,
                format!("- **{}** {}\n", item.ticker, candidate_evidence(item, &[])),
            )?;
        }
        w(&mut out, "\n".into())?;
    }

    let mut watch: Vec<(&SecurityResult, Decimal)> = run
        .securities
        .iter()
        .filter_map(|item| {
            if matches!(item.status, F4Status::WatchPrice | F4Status::WatchTrend) {
                above_trigger(item).map(|distance| (item, distance))
            } else {
                None
            }
        })
        .collect();
    watch.sort_by(|(a, dist_a), (b, dist_b)| {
        dist_a
            .abs()
            .cmp(&dist_b.abs())
            .then_with(|| a.ticker.cmp(&b.ticker))
    });
    if !watch.is_empty() {
        w(
            &mut out,
            format!(
                "## Watchlist ({} with entry thresholds)\n\n| Ticker | Company | Price | Trigger | Distance to trigger | FCF yield | 12-month change | Status | Timing |\n|---|---|---:|---:|---:|---:|---:|---|---|\n",
                watch.len()
            ),
        )?;
        for &(item, distance) in watch.iter().take(WATCHLIST_ROWS) {
            w(
                &mut out,
                format!(
                    "| {} | {} | {} | {} | {} | {} | {} | {} | {} |\n",
                    cell(&item.ticker),
                    cell(&item.name),
                    money(item.price),
                    money(item.valuation.trigger_price),
                    percent(Some(distance)),
                    percent(item.metrics.normalized_fcf_yield),
                    percent(item.trend.twelve_month_return),
                    item.status.label(),
                    timing(item)
                ),
            )?;
        }
        if let Some(omitted) = watch.len().checked_sub(WATCHLIST_ROWS).filter(|n| *n > 0) {
            w(
                &mut out,
                format!("\n_... and {omitted} more watchlist entries (see f4.json)._\n"),
            )?;
        }
        w(&mut out, "\n".into())?;
        for &(item, _) in watch.iter().take(WATCHLIST_ROWS) {
            let open = blockers
                .get(item.ticker.as_str())
                .map_or(&[][..], Vec::as_slice);
            w(
                &mut out,
                format!("- **{}** {}\n", item.ticker, candidate_evidence(item, open)),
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

    if let Some(previous) = previous.filter(|previous| {
        previous.as_of < run.as_of
            && previous.schema_version == run.schema_version
            && previous.engine_version == run.engine_version
            && previous.policy_hash == run.policy_hash
    }) {
        let identity = |item: &SecurityResult| (item.ticker.clone(), item.issuer_id.clone());
        let prev_blockers: BTreeSet<&str> = previous
            .review_items
            .iter()
            .filter(|item| item.blocking)
            .map(|item| item.ticker.as_str())
            .collect();
        let effective_status = |item: &SecurityResult, blocked: bool| {
            if item.status == F4Status::Pass && blocked {
                F4Status::ReviewRequired
            } else {
                item.status
            }
        };
        let before: BTreeMap<_, F4Status> = previous
            .securities
            .iter()
            .map(|item| {
                (
                    identity(item),
                    effective_status(item, prev_blockers.contains(item.ticker.as_str())),
                )
            })
            .collect();
        let mut changes = Vec::new();
        for item in &run.securities {
            let current_status =
                effective_status(item, blockers.contains_key(item.ticker.as_str()));
            match before.get(&identity(item)) {
                Some(old) if *old != current_status => changes.push(format!(
                    "- {}: {} → {}",
                    item.ticker,
                    old.label(),
                    current_status.label()
                )),
                None => changes.push(format!(
                    "- {}: new → {}",
                    item.ticker,
                    current_status.label()
                )),
                _ => {}
            }
        }
        let current: BTreeSet<_> = run.securities.iter().map(identity).collect();
        for (ticker, issuer_id) in before.keys() {
            if !current.contains(&(ticker.clone(), issuer_id.clone())) {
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
            .unwrap_or(usize::MAX)
            .cmp(&b.ranking.position.unwrap_or(usize::MAX))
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
                    cell(&item.ticker),
                    item.ranking
                        .position
                        .map_or_else(|| "–".into(), |p| p.to_string()),
                    percent(item.metrics.normalized_fcf_yield),
                    failed_gates(item)
                ),
            )?;
        }
        if let Some(omitted) = traps.len().checked_sub(TRAP_ROWS).filter(|n| *n > 0) {
            w(
                &mut out,
                format!("\n_... and {omitted} more value-trap entries (see f4.json)._\n"),
            )?;
        }
        w(&mut out, "\n".into())?;
    }

    w(
        &mut out,
        "## Coverage\n\n| Status | Listings |\n|---|---:|\n".into(),
    )?;
    let mut counts = BTreeMap::<_, usize>::new();
    for item in &run.securities {
        let status = if item.status == F4Status::Pass && blockers.contains_key(item.ticker.as_str())
        {
            F4Status::ReviewRequired
        } else {
            item.status
        };
        let count = counts.entry(status.label()).or_default();
        *count = count.saturating_add(1);
    }
    for (status, count) in counts {
        w(&mut out, format!("| {status} | {count} |\n"))?;
    }
    render_factor_coverage(&mut out, run)?;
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
