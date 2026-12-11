//! Operator-transcribed financial disclosures whose definitions the feed lacks.
use rust_decimal::Decimal;
use screener::{
    error::{Error, Result},
    model::{AttemptState, Dataset, FetchAttempt, Observation, Provenance, RawPayload, Snapshot},
    store::StagingStore,
};
use serde::Deserialize;
use std::{collections::BTreeSet, fs::File, io::Read, path::Path};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Supplement {
    issuer_id: String,
    facts: Vec<ReportedFact>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReportedFact {
    period_end: String,
    field: String,
    currency: String,
    amount: Decimal,
    report_url: String,
    location: String,
    quote: String,
}

pub(super) fn apply(path: &Path, data: &mut Snapshot, stage: &mut StagingStore) -> Result<()> {
    let mut bytes = Vec::new();
    File::open(path)?.take(2_097_153).read_to_end(&mut bytes)?;
    if bytes.len() > 2_097_152 {
        return Err(Error::Limit("reported facts file exceeds 2 MiB".into()));
    }
    let supplement: Supplement = serde_json::from_slice(&bytes)?;
    if supplement.facts.is_empty() || supplement.facts.len() > 300 {
        return Err(Error::Limit(
            "expected 1 to 300 reported facts per issuer".into(),
        ));
    }
    let issuer = data
        .issuers
        .iter_mut()
        .find(|i| i.id == supplement.issuer_id)
        .ok_or_else(|| Error::Invalid("reported facts refer to an unknown issuer".into()))?;
    let raw = RawPayload::new(
        "local:reported-facts",
        Dataset::Income,
        Some(issuer.id.clone()),
        &data.captured_at,
        bytes,
    )?;
    let mut staged_annuals = issuer.annuals.clone();
    let mut seen = BTreeSet::new();
    for fact in supplement.facts {
        if ![
            "fundsFromOperations",
            "realEstateDepreciationAndAmortization",
            "gainOnSaleOfRealEstate",
            "lossOnSaleOfRealEstate",
            "goodwillImpairment",
            "financeLeasesOutsideDebt",
        ]
        .contains(&fact.field.as_str())
            || !seen.insert((fact.period_end.clone(), fact.field.clone()))
        {
            return Err(Error::Invalid(format!(
                "unsupported or duplicate supplemental field {}",
                fact.field
            )));
        }
        if !fact.report_url.starts_with("https://")
            || fact.report_url.len() > 2048
            || fact.location.trim().is_empty()
            || fact.location.len() > 512
            || fact.quote.trim().is_empty()
            || fact.quote.len() > 2048
        {
            return Err(Error::Invalid(
                "reported fact requires an HTTPS filing URL, location and verbatim source excerpt"
                    .into(),
            ));
        }
        let year = staged_annuals
            .iter_mut()
            .find(|y| y.period_end == fact.period_end && y.currency == fact.currency)
            .ok_or_else(|| {
                Error::Invalid(
                    "reported currency or period does not match collected statements".into(),
                )
            })?;
        if year
            .fields
            .get(&fact.field)
            .and_then(Observation::amount)
            .is_some()
        {
            return Err(Error::Invalid(
                "reported supplement would overwrite a value".into(),
            ));
        }
        year.fields.insert(fact.field.clone(),Observation::Value{amount:fact.amount,provenance:Provenance{
            payload_hash:raw.reference.hash.clone(),source:raw.reference.source.clone(),fiscal_period:Some(fact.period_end),unit:fact.currency,
            retrieved_at:data.captured_at.clone(),location:format!("{} | {}",fact.report_url,fact.location),
            transformations:vec!["Operator-transcribed reported amount in whole currency units; source excerpt retained in local payload".into()],
        }});
    }
    let reference = stage.put_payload(&raw)?;
    issuer.annuals = staged_annuals;
    data.attempts.push(FetchAttempt {
        source: reference.source.clone(),
        dataset: reference.dataset.clone(),
        subject: reference.subject.clone(),
        state: AttemptState::Success,
        payload_hash: Some(reference.hash.clone()),
        detail: "Operator-supplied financial disclosures".into(),
    });
    data.payloads.push(reference);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use screener::model::{AnnualRecord, Issuer, SnapshotMode, Universe};
    use screener::store::Store;
    use std::collections::BTreeMap;

    #[test]
    fn apply_is_atomic_when_later_fact_fails() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::open(dir.path())?;
        let mut stage = store.begin_stage()?;
        let mut snapshot = Snapshot {
            schema_version: screener::model::SCHEMA_VERSION,
            producer_version: screener::ENGINE_VERSION.into(),
            as_of: "2026-12-04".into(),
            captured_at: "2026-12-04T00:00:00Z".into(),
            mode: SnapshotMode::Live,
            policy_hash: "0".repeat(64),
            derived_from_snapshot: None,
            universe: Universe {
                source: "test".into(),
                membership_complete: true,
                cross_check: "none".into(),
                etf_only: Vec::new(),
                feed_only: Vec::new(),
                sponsor_position_count: None,
                non_equity_positions: Vec::new(),
            },
            issuers: vec![Issuer {
                id: "cik:0000000001".into(),
                cik: Some("0000000001".into()),
                cik_provenance: None,
                name: "Test Co".into(),
                sector: None,
                industry: None,
                annuals: vec![AnnualRecord {
                    fiscal_year: 2025,
                    period_end: "2025-12-31".into(),
                    currency: "USD".into(),
                    fields: BTreeMap::new(),
                }],
                sec_annuals: Vec::new(),
                filings: Vec::new(),
                filing_history_complete: None,
            }],
            securities: Vec::new(),
            macro_series: Vec::new(),
            payloads: Vec::new(),
            attempts: Vec::new(),
            gaps: Vec::new(),
            financial_basis: None,
        };
        let supplement_path = dir.path().join("supplement.json");
        std::fs::write(
            &supplement_path,
            r#"{
              "issuer_id": "cik:0000000001",
              "facts": [
                {
                  "period_end": "2025-12-31",
                  "currency": "USD",
                  "field": "goodwillImpairment",
                  "amount": "100",
                  "report_url": "https://example.com/10k",
                  "location": "Note 5",
                  "quote": "Verbatim excerpt"
                },
                {
                  "period_end": "2024-12-31",
                  "currency": "USD",
                  "field": "goodwillImpairment",
                  "amount": "50",
                  "report_url": "https://example.com/10k",
                  "location": "Note 5",
                  "quote": "Verbatim excerpt"
                }
              ]
            }"#,
        )?;
        assert!(apply(&supplement_path, &mut snapshot, &mut stage).is_err());
        assert!(
            snapshot.issuers[0].annuals[0]
                .fields
                .get("goodwillImpairment")
                .is_none()
        );
        assert!(snapshot.payloads.is_empty());
        assert!(snapshot.attempts.is_empty());
        Ok(())
    }
}
