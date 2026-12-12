//! Proposes Filter 4 `current_claims` candidates from a dossier's capital findings.
//! Output is an unreviewed candidate report, never loadable evidence: it has no
//! `Verified` wrapper, an absent tag is listed in `assumed_zero` rather than treated
//! as proof of zero, and the debt/finance-lease overlap is left as a note.
use rust_decimal::Decimal;
use serde::Serialize;

use super::types::{Dossier, DossierFiling, SourcedAmount};
use crate::filter4::CurrentClaims;

const USD: &str = "iso4217:USD";
const ZERO_MARK: &str = ", read as zero";
const MAX_REFERENCE_CHARS: usize = 900;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimsStatus {
    /// Every input resolved from tags or listed in `assumed_zero`; still unreviewed.
    Complete,
    /// Some input is missing, ambiguous, or in a non-USD unit.
    NeedsReview,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ClaimsProposal {
    pub ticker: String,
    pub status: ClaimsStatus,
    pub candidate: Option<CurrentClaims>,
    pub evidence: Option<String>,
    pub notes: Vec<String>,
    /// Fields the filing did not tag at the balance date; the candidate carries 0 there.
    pub assumed_zero: Vec<String>,
}

/// Report wrapper that `F4Context` cannot deserialize (`deny_unknown_fields`, no
/// `snapshot_id`), so candidates are never mistaken for owner evidence.
#[derive(Serialize)]
pub struct ClaimsReport<'a> {
    pub kind: &'static str,
    pub as_of: &'a str,
    pub candidates: &'a [ClaimsProposal],
}

#[must_use]
pub fn propose_claims(dossier: &Dossier, as_of: &str) -> ClaimsProposal {
    let ticker = dossier.ticker.clone();
    let mut skipped = Vec::new();
    let mut first_blocked: Option<ClaimsProposal> = None;
    for filing in balance_sheets_newest_first(dossier) {
        let mut proposal = propose_from(&ticker, filing, as_of);
        if proposal.status == ClaimsStatus::Complete {
            proposal.notes.extend(skipped);
            return proposal;
        }
        skipped.push(format!(
            "newer {} {} unusable: {}",
            filing.meta.form,
            filing.meta.accession,
            proposal.notes.join("; ")
        ));
        first_blocked.get_or_insert(proposal);
    }
    first_blocked.unwrap_or_else(|| {
        review(
            ticker,
            vec!["no filing carries undimensioned balance-sheet facts".into()],
        )
    })
}

fn propose_from(ticker: &str, filing: &DossierFiling, as_of: &str) -> ClaimsProposal {
    let ticker = ticker.to_owned();
    let (Some(findings), Some(period_end)) = (
        filing.capital.as_ref(),
        filing
            .capital
            .as_ref()
            .and_then(|capital| capital.balance_date.clone()),
    ) else {
        return review(ticker, vec!["filing has no balance date".into()]);
    };
    let mut notes = Vec::new();
    let mut blockers = Vec::new();

    let cash = required(&findings.cash, "cash and equivalents", &mut blockers);
    let investments = optional(
        &findings.short_term_investments,
        "short-term investments",
        &mut notes,
        &mut blockers,
    );
    let debt = sum_optional(
        [&findings.debt_current, &findings.debt_noncurrent],
        "debt",
        &mut notes,
        &mut blockers,
    );
    let preferred = optional(
        &findings.preferred_stock,
        "preferred equity",
        &mut notes,
        &mut blockers,
    );
    let minority = optional(
        &findings.noncontrolling_interest,
        "noncontrolling interest",
        &mut notes,
        &mut blockers,
    );
    let leases = finance_leases(findings, &mut notes, &mut blockers);

    if !blockers.is_empty() {
        return review(ticker, blockers);
    }
    let (Some(cash), Some(debt)) = (cash, debt) else {
        return review(ticker, vec!["cash or debt unresolved".into()]);
    };
    if leases > Decimal::ZERO {
        notes.push(
            "confirm reported debt excludes finance-lease liabilities (they are added separately)"
                .into(),
        );
    }
    if filing
        .meta
        .report_date
        .as_deref()
        .is_some_and(|date| date != period_end)
    {
        notes.push(format!(
            "filing report date differs from balance date {period_end}"
        ));
    }
    let reference = reference_text(filing, findings, &period_end);
    let value = CurrentClaims {
        period_end: period_end.clone(),
        filed_at: filing.meta.filing_date.clone(),
        debt,
        finance_leases_outside_debt: leases,
        preferred_equity: preferred,
        minority_interest: minority,
        cash_equivalents: cash,
        short_term_investments: investments,
    };
    if value.net_claims(as_of).is_none() {
        notes.push(format!(
            "balance date {period_end} (filed {}) is not usable as of {as_of}: it must be at most 150 days old and filed by then",
            filing.meta.filing_date
        ));
        return review(ticker, notes);
    }
    ClaimsProposal {
        ticker,
        status: ClaimsStatus::Complete,
        candidate: Some(value),
        evidence: Some(reference),
        assumed_zero: assumed_zero(&notes),
        notes,
    }
}

fn review(ticker: String, notes: Vec<String>) -> ClaimsProposal {
    ClaimsProposal {
        ticker,
        status: ClaimsStatus::NeedsReview,
        candidate: None,
        evidence: None,
        assumed_zero: Vec::new(),
        notes,
    }
}

/// Labels whose absent tag was read as zero, taken from the notes that say so.
fn assumed_zero(notes: &[String]) -> Vec<String> {
    notes
        .iter()
        .filter(|note| note.ends_with(ZERO_MARK))
        .filter_map(|note| note.split(':').next().map(str::to_owned))
        .collect()
}

/// Filings with a balance date, newest balance date first, then newest filing.
fn balance_sheets_newest_first(dossier: &Dossier) -> Vec<&DossierFiling> {
    let mut filings: Vec<(&str, &str, &DossierFiling)> = dossier
        .filings
        .iter()
        .filter_map(|filing| {
            let date = filing.capital.as_ref()?.balance_date.as_deref()?;
            Some((date, filing.meta.filing_date.as_str(), filing))
        })
        .collect();
    filings.sort_by(|left, right| (right.0, right.1).cmp(&(left.0, left.1)));
    filings.into_iter().map(|(_, _, filing)| filing).collect()
}

fn usd_amount(item: &SourcedAmount, label: &str, blockers: &mut Vec<String>) -> Option<Decimal> {
    if item.unit != USD {
        blockers.push(format!("{label} is reported in {}, not USD", item.unit));
        return None;
    }
    if item.amount < Decimal::ZERO {
        blockers.push(format!("{label} is negative ({})", item.concept));
        return None;
    }
    Some(item.amount)
}

fn required(
    item: &Option<SourcedAmount>,
    label: &str,
    blockers: &mut Vec<String>,
) -> Option<Decimal> {
    match item {
        Some(item) => usd_amount(item, label, blockers),
        None => {
            blockers.push(format!("no undimensioned {label} fact at the balance date"));
            None
        }
    }
}

/// An absent tag reads as zero, loudly.
fn optional(
    item: &Option<SourcedAmount>,
    label: &str,
    notes: &mut Vec<String>,
    blockers: &mut Vec<String>,
) -> Decimal {
    match item {
        Some(item) => usd_amount(item, label, blockers).unwrap_or(Decimal::ZERO),
        None => {
            notes.push(format!("{label}: no tag at the balance date{ZERO_MARK}"));
            Decimal::ZERO
        }
    }
}

fn sum_optional(
    items: [&Option<SourcedAmount>; 2],
    label: &str,
    notes: &mut Vec<String>,
    blockers: &mut Vec<String>,
) -> Option<Decimal> {
    if items.iter().all(|item| item.is_none()) {
        notes.push(format!("{label}: no tag at the balance date{ZERO_MARK}"));
        return Some(Decimal::ZERO);
    }
    let mut total = Decimal::ZERO;
    for item in items.into_iter().flatten() {
        let amount = usd_amount(item, label, blockers)?;
        let Some(next) = total.checked_add(amount) else {
            blockers.push(format!("{label} overflows"));
            return None;
        };
        total = next;
    }
    Some(total)
}

fn finance_leases(
    findings: &super::types::CapitalFindings,
    notes: &mut Vec<String>,
    blockers: &mut Vec<String>,
) -> Decimal {
    if let Some(total) = &findings.finance_lease_total {
        return usd_amount(total, "finance leases", blockers).unwrap_or(Decimal::ZERO);
    }
    let parts = [
        &findings.finance_lease_current,
        &findings.finance_lease_noncurrent,
    ];
    if parts.iter().any(|part| part.is_some()) {
        return sum_optional(parts, "finance leases", notes, blockers).unwrap_or(Decimal::ZERO);
    }
    if findings.finance_lease_tags_present {
        blockers.push(
            "finance-lease tags exist only in dimensioned or other contexts; reviewer must read the note"
                .into(),
        );
    } else {
        notes.push(format!(
            "finance leases: no finance-lease tags anywhere in the filing{ZERO_MARK}"
        ));
    }
    Decimal::ZERO
}

fn reference_text(
    filing: &DossierFiling,
    findings: &super::types::CapitalFindings,
    period_end: &str,
) -> String {
    let concepts: Vec<String> = [
        ("cash", &findings.cash),
        ("sti", &findings.short_term_investments),
        ("debt_cur", &findings.debt_current),
        ("debt_nc", &findings.debt_noncurrent),
        ("fl_total", &findings.finance_lease_total),
        ("fl_cur", &findings.finance_lease_current),
        ("fl_nc", &findings.finance_lease_noncurrent),
        ("pref", &findings.preferred_stock),
        ("nci", &findings.noncontrolling_interest),
    ]
    .into_iter()
    .filter_map(|(label, item)| {
        item.as_ref()
            .map(|item| format!("{label}={}", item.concept))
    })
    .collect();
    let text = format!(
        "Unreviewed machine extraction: SEC {} accession {} filed {} balance date {}; {}",
        filing.meta.form,
        filing.meta.accession,
        filing.meta.filing_date,
        period_end,
        concepts.join(", "),
    );
    text.chars().take(MAX_REFERENCE_CHARS).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dossier::types::{CapitalFindings, FilingMeta};

    fn amount(value: i64, concept: &str) -> Option<SourcedAmount> {
        Some(SourcedAmount {
            amount: Decimal::from(value),
            unit: USD.into(),
            concept: concept.into(),
            period_end: "2025-06-30".into(),
            context_id: "c1".into(),
        })
    }

    fn filing(form: &str, filed: &str, capital: CapitalFindings) -> DossierFiling {
        DossierFiling {
            meta: FilingMeta {
                form: form.into(),
                accession: format!("acc-{filed}"),
                filing_date: filed.into(),
                report_date: None,
                primary_document: "d.htm".into(),
                url: "https://example.test/d.htm".into(),
            },
            source_sha256: String::new(),
            byte_len: 0,
            sections: Vec::new(),
            fact_count: 0,
            context_count: 0,
            capital: Some(capital),
            parse_notes: Vec::new(),
        }
    }

    fn capital() -> CapitalFindings {
        CapitalFindings {
            balance_date: Some("2025-06-30".into()),
            cash: amount(1_000, "us-gaap:CashAndCashEquivalentsAtCarryingValue"),
            debt_current: amount(100, "us-gaap:LongTermDebtCurrent"),
            debt_noncurrent: amount(400, "us-gaap:LongTermDebtNoncurrent"),
            ..CapitalFindings::default()
        }
    }

    fn dossier(filings: Vec<DossierFiling>) -> Dossier {
        Dossier {
            schema_version: 1,
            ticker: "T".into(),
            cik: "1".into(),
            issuer_id: "i".into(),
            filings,
        }
    }

    #[test]
    fn newest_balance_sheet_wins_and_debt_is_summed() {
        let mut older = capital();
        older.balance_date = Some("2024-12-31".into());
        older.cash = amount(9, "us-gaap:Cash");
        let proposal = propose_claims(
            &dossier(vec![
                filing("10-K", "2025-02-01", older),
                filing("10-Q", "2025-08-01", capital()),
            ]),
            "2025-09-15",
        );
        assert_eq!(proposal.status, ClaimsStatus::Complete);
        let value = proposal.candidate.expect("ready proposal has a value");
        assert_eq!(value.period_end, "2025-06-30");
        assert_eq!(value.filed_at, "2025-08-01");
        assert_eq!(value.debt, Decimal::from(500));
        assert_eq!(value.cash_equivalents, Decimal::from(1_000));
        assert!(
            proposal
                .notes
                .iter()
                .any(|note| note.contains("read as zero"))
        );
        assert!(
            proposal
                .evidence
                .is_some_and(|text| text.contains("acc-2025-08-01"))
        );
    }

    #[test]
    fn missing_cash_needs_review_instead_of_guessing() {
        let mut findings = capital();
        findings.cash = None;
        let proposal = propose_claims(
            &dossier(vec![filing("10-K", "2025-08-01", findings)]),
            "2025-09-15",
        );
        assert_eq!(proposal.status, ClaimsStatus::NeedsReview);
        assert!(proposal.candidate.is_none());
    }

    #[test]
    fn dimensioned_only_finance_leases_need_review() {
        let mut findings = capital();
        findings.finance_lease_tags_present = true;
        let proposal = propose_claims(
            &dossier(vec![filing("10-K", "2025-08-01", findings)]),
            "2025-09-15",
        );
        assert_eq!(proposal.status, ClaimsStatus::NeedsReview);
        assert!(
            proposal
                .notes
                .iter()
                .any(|note| note.contains("finance-lease tags"))
        );
    }

    #[test]
    fn positive_finance_leases_flag_the_debt_overlap_question() {
        let mut findings = capital();
        findings.finance_lease_current = amount(27, "us-gaap:FinanceLeaseLiabilityCurrent");
        findings.finance_lease_noncurrent = amount(90, "us-gaap:FinanceLeaseLiabilityNoncurrent");
        let proposal = propose_claims(
            &dossier(vec![filing("10-K", "2025-08-01", findings)]),
            "2025-09-15",
        );
        let value = proposal.candidate.expect("ready");
        assert_eq!(value.finance_leases_outside_debt, Decimal::from(117));
        assert!(
            proposal
                .notes
                .iter()
                .any(|note| note.contains("excludes finance-lease"))
        );
    }

    #[test]
    fn incomplete_newest_filing_falls_back_to_a_complete_older_one_with_a_note() {
        let mut newest = capital();
        newest.cash = None;
        newest.balance_date = Some("2025-09-30".into());
        let proposal = propose_claims(
            &dossier(vec![
                filing("10-K", "2025-08-01", capital()),
                filing("10-Q", "2025-11-01", newest),
            ]),
            "2025-11-15",
        );
        assert_eq!(proposal.status, ClaimsStatus::Complete);
        assert_eq!(
            proposal
                .candidate
                .as_ref()
                .map(|value| value.period_end.as_str()),
            Some("2025-06-30")
        );
        assert!(
            proposal
                .notes
                .iter()
                .any(|note| note.contains("newer 10-Q"))
        );
    }

    #[test]
    fn candidate_report_is_not_loadable_as_f4_context() {
        let proposals = vec![propose_claims(
            &dossier(vec![filing("10-K", "2025-08-01", capital())]),
            "2025-09-15",
        )];
        let report = ClaimsReport {
            kind: "unreviewed_machine_candidates_not_loadable_as_f4_context",
            as_of: "2025-09-15",
            candidates: &proposals,
        };
        let json = serde_json::to_value(&report).expect("serializes");
        assert!(serde_json::from_value::<crate::filter4::F4Context>(json).is_err());
        let only_candidates = serde_json::to_value(&proposals).expect("serializes");
        assert!(
            serde_json::from_value::<crate::filter4::Verified<CurrentClaims>>(
                only_candidates.get(0).cloned().unwrap_or_default()
            )
            .is_err()
        );
    }

    #[test]
    fn stale_balance_sheet_is_not_proposed_because_the_evaluator_would_reject_it() {
        let proposal = propose_claims(
            &dossier(vec![filing("10-K", "2025-08-01", capital())]),
            "2026-06-30",
        );
        assert_eq!(proposal.status, ClaimsStatus::NeedsReview);
        assert!(proposal.candidate.is_none());
        assert!(
            proposal
                .notes
                .iter()
                .any(|note| note.contains("not usable as of"))
        );
    }

    #[test]
    fn non_usd_amounts_block_the_proposal() {
        let mut findings = capital();
        if let Some(cash) = findings.cash.as_mut() {
            cash.unit = "iso4217:EUR".into();
        }
        let proposal = propose_claims(
            &dossier(vec![filing("10-K", "2025-08-01", findings)]),
            "2025-09-15",
        );
        assert_eq!(proposal.status, ClaimsStatus::NeedsReview);
    }
}
