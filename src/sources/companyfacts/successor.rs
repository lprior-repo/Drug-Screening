//! Narrow historical issuer bridge for the documented ExxonMobil reorganization.

use rust_decimal::Decimal;
use serde_json::Value;

use crate::{
    error::{Error, Result},
    model::{Dataset, Issuer, RawPayload, SecCurrentBalance, SecFactState, sha256},
    sources::{parse, sec},
};

use super::{
    CompanyFactsAnnualMappings, CompanyFactsMappingGap, balance_html::rendered_text, current,
    documents, map_companyfacts_annual_with_documents,
};

pub const XOM_SUCCESSOR_CIK: &str = "0002115436";
pub const XOM_PREDECESSOR_CIK: &str = "0000034088";
pub const XOM_SUCCESSION_DATE: &str = "2026-07-01";
pub const XOM_SUCCESSOR_QUARTER_PATH: &str =
    "sec/Archives/edgar/data/2115436/000211543626000020/xom-20260930.htm";

const SUCCESSOR_ACCESSION: &str = "0002115436-26-000020";
const SUCCESSOR_PERIOD_END: &str = "2026-09-30";
const PREDECESSOR_CUTOFF: &str = "2026-06-30";

pub struct XomPredecessorEvidence<'a> {
    pub successor_company_facts: &'a RawPayload,
    pub successor_documents: &'a [RawPayload],
    pub predecessor_company_facts: &'a RawPayload,
    pub predecessor_submissions: &'a RawPayload,
    pub predecessor_documents: &'a [RawPayload],
}

/// Append the proven predecessor filing index and return audited history for
/// the successor. Annual source hashes and accessions continue to identify the
/// predecessor. All current observations still come from the successor.
pub fn map_xom_successor_history(
    issuer: &mut Issuer,
    evidence: &XomPredecessorEvidence<'_>,
    as_of: &str,
) -> Result<Option<CompanyFactsAnnualMappings>> {
    crate::model::validate_date(as_of)?;
    if issuer.cik.as_deref() != Some(XOM_SUCCESSOR_CIK)
        || issuer.id != format!("cik:{XOM_SUCCESSOR_CIK}")
        || as_of < SUCCESSOR_PERIOD_END
    {
        return Ok(None);
    }
    let successor_documents = documents::filing_documents(
        XOM_SUCCESSOR_CIK,
        &issuer.id,
        &issuer.filings,
        evidence.successor_documents,
        as_of,
    )?;
    let Some(proof) = successor_documents
        .get(SUCCESSOR_ACCESSION)
        .filter(|document| {
            evidence.successor_documents.iter().any(|candidate| {
                candidate.reference.hash == document.hash
                    && candidate.reference.source == XOM_SUCCESSOR_QUARTER_PATH
            }) && proves_continuity(&rendered_text(document.html))
        })
    else {
        return Ok(None);
    };
    valid_receipt(
        evidence.successor_company_facts,
        Dataset::SecCompanyFacts,
        XOM_SUCCESSOR_CIK,
        "sec/api/xbrl/companyfacts/CIK0002115436.json",
    )?;
    valid_receipt(
        evidence.predecessor_company_facts,
        Dataset::SecCompanyFacts,
        XOM_PREDECESSOR_CIK,
        "sec/api/xbrl/companyfacts/CIK0000034088.json",
    )?;
    valid_receipt(
        evidence.predecessor_submissions,
        Dataset::SecSubmissions,
        XOM_PREDECESSOR_CIK,
        "sec/submissions/CIK0000034088.json",
    )?;
    let Some(balance) = successor_balance(
        issuer,
        evidence.successor_company_facts,
        &successor_documents,
        as_of,
    )?
    else {
        return Ok(None);
    };
    let predecessor = sec::index(
        evidence.predecessor_submissions,
        XOM_PREDECESSOR_CIK,
        PREDECESSOR_CUTOFF,
        "2014-01-01",
    )?;
    let predecessor_filings: Vec<_> = predecessor
        .filings
        .into_iter()
        .filter(|filing| {
            (super::is_annual_form(&filing.form) || filing.non_reliance)
                && filing
                    .report_date
                    .as_deref()
                    .is_none_or(|date| date < XOM_SUCCESSION_DATE)
        })
        .collect();
    let mut mapped = map_companyfacts_annual_with_documents(
        evidence.predecessor_company_facts,
        XOM_PREDECESSOR_CIK,
        &predecessor_filings,
        evidence.predecessor_documents,
        PREDECESSOR_CUTOFF,
    )?;
    let predecessor_unresolved_non_reliance = mapped.gaps.iter().any(|gap| {
        gap.period_end == "2025-12-31"
            && gap.code == "sec_companyfacts_non_reliance_scope_unresolved"
    });
    let successor_unresolved_non_reliance = issuer.filings.iter().any(|notice| {
        notice.non_reliance
            && notice.filing_date.as_str() >= XOM_SUCCESSION_DATE
            && notice.filing_date.as_str() <= as_of
            && !documents::resolved_notice(
                &successor_documents,
                &issuer.filings,
                notice,
                "2025-12-31",
            )
    });
    let Some(latest) = mapped.sec_annuals.last_mut() else {
        return Ok(None);
    };
    if latest.period_end != "2025-12-31"
        || latest.currency != "USD"
        || predecessor_unresolved_non_reliance
        || successor_unresolved_non_reliance
        || !latest
            .fields
            .values()
            .any(|field| field.state == SecFactState::Value)
    {
        return Ok(None);
    }
    latest.current_balance = Some(balance);
    let evidence_text = format!(
        "audited annual of predecessor CIK {XOM_PREDECESSOR_CIK}; successor CIK {XOM_SUCCESSOR_CIK} confirms unchanged consolidated reporting basis and one-for-one shares in 10-Q Note 1, accession {SUCCESSOR_ACCESSION}, archived filing payload {}",
        proof.hash
    );
    for record in &mut mapped.sec_annuals {
        for field in record
            .fields
            .values_mut()
            .filter(|field| field.state == SecFactState::Value)
        {
            field.transformations.push(evidence_text.clone());
        }
    }
    mapped.gaps.push(CompanyFactsMappingGap {
        period_end: XOM_SUCCESSION_DATE.into(),
        field: "__issuer_history__".into(),
        code: "sec_companyfacts_verified_predecessor".into(),
        reason: evidence_text,
    });
    issuer.filings.extend(predecessor_filings);
    issuer.filings.sort();
    issuer.filings.dedup();
    Ok(Some(mapped))
}

fn valid_receipt(payload: &RawPayload, dataset: Dataset, cik: &str, source: &str) -> Result<()> {
    let subject = format!("cik:{cik}");
    if payload.reference.subject.as_deref() != Some(subject.as_str())
        || payload.reference.dataset != dataset
        || payload.reference.source != source
        || sha256(&payload.bytes) != payload.reference.hash
    {
        return Err(Error::Integrity(
            "issuer history evidence receipt does not bind to its original SEC CIK and source"
                .into(),
        ));
    }
    Ok(())
}

fn successor_balance(
    issuer: &Issuer,
    payload: &RawPayload,
    docs: &std::collections::BTreeMap<String, documents::FilingDocument<'_>>,
    as_of: &str,
) -> Result<Option<SecCurrentBalance>> {
    let json: Value = serde_json::from_slice(&payload.bytes)?;
    if parse::cik(json.get("cik")).as_deref() != Some(XOM_SUCCESSOR_CIK) {
        return Err(Error::Integrity(
            "successor Company Facts payload contains a different SEC issuer".into(),
        ));
    }
    let Some(gaap) = json.pointer("/facts/us-gaap").and_then(Value::as_object) else {
        return Ok(None);
    };
    let balance = current::current_balance(
        gaap,
        json.pointer("/facts/dei").and_then(Value::as_object),
        &issuer.filings,
        docs,
        XOM_SUCCESSOR_CIK,
        as_of,
    );
    Ok(balance.filter(|balance| {
        balance.accession == SUCCESSOR_ACCESSION
            && balance.period_end == SUCCESSOR_PERIOD_END
            && balance.currency == "USD"
            && balance.shares_as_of.is_some()
            && balance
                .fields
                .get("commonStockSharesOutstanding")
                .is_some_and(|share| {
                    share.state == SecFactState::Value
                        && share.unit == "shares"
                        && share.amount.is_some_and(|amount| amount > Decimal::ZERO)
                })
    }))
}

/// Match only the attested transaction, one-for-one exchange, and explicit
/// accounting continuity. A ticker match or succession language alone is
/// insufficient.
fn proves_continuity(text: &str) -> bool {
    text.match_indices("basis of financial statement preparation").take(16).any(|(index, _)| {
        let Some(tail) = text.get(index..) else { return false };
        let note: String = tail.chars().take(3_000).collect();
        [
            "on july 1, 2026, exxon mobil corporation",
            "exxonmobil holdings corporation",
            "automatically exchanged for one share of emhc common stock",
            "became the successor registrant",
            "rule 12g-3(a)",
            "did not change the corporation's consolidated business, operations, assets, liabilities, or financial reporting basis",
        ].into_iter().all(|clause| note.contains(clause))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_successor_must_preserve_accounting_and_the_common_share_claim() {
        let attestation = "basis of financial statement preparation on july 1, 2026, exxon mobil corporation completed the transaction with exxonmobil holdings corporation. each share was automatically exchanged for one share of emhc common stock and it became the successor registrant pursuant to rule 12g-3(a). the transaction did not change the corporation's consolidated business, operations, assets, liabilities, or financial reporting basis.";
        assert!(proves_continuity(attestation));
        assert!(!proves_continuity(
            &attestation.replace("one share", "two shares")
        ));
        assert!(!proves_continuity(
            &attestation.replace("did not change", "changed")
        ));
        assert!(!proves_continuity(
            &attestation.replace("july 1, 2026", "july 1, 2027")
        ));
    }
}
