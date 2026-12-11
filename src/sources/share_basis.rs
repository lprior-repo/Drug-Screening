//! Strict parser for owner supplied price/share-class basis metadata.

use std::collections::{BTreeMap, BTreeSet};

use rust_decimal::Decimal;
use serde::Deserialize;

use crate::error::{Error, Result};
use crate::model::{
    Dataset, Issuer, MAX_SECURITIES, PayloadRef, RawPayload, Security, ShareBasisMetadata,
    ShareCountBasis, Snapshot, validate_date,
};

use super::parse::{self, add_gap};
use super::us_universe::canonical_ticker;

const MAX_REASON_BYTES: usize = 512;
const MAX_GROUP_BYTES: usize = 64;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InputFile {
    schema_version: u32,
    securities: Vec<InputSecurity>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct InputSecurity {
    ticker: String,
    price_basis_date: String,
    diluted_shares_basis_date: String,
    class_claim_multiplier: String,
    economic_equivalence_group: Option<String>,
    reason: String,
}

pub(super) fn parse_file(payload: &RawPayload) -> Result<Vec<InputSecurity>> {
    let input: InputFile = serde_json::from_slice(&payload.bytes).map_err(|_| {
        Error::Invalid("share-basis file must be valid JSON matching schema version 1".into())
    })?;
    if input.schema_version != 1 || input.securities.len() > MAX_SECURITIES {
        return Err(Error::Invalid(
            "share-basis schema version or security count is invalid".into(),
        ));
    }
    let mut seen = BTreeSet::new();
    for entry in &input.securities {
        parse::ticker(&entry.ticker)?;
        validate_date(&entry.price_basis_date)?;
        if entry.diluted_shares_basis_date != "latest_fiscal_period_end" {
            validate_date(&entry.diluted_shares_basis_date)?;
        }
        if !seen.insert(entry.ticker.as_str()) {
            return Err(Error::Invalid(
                "duplicate ticker in share-basis file".into(),
            ));
        }
        let multiplier = Decimal::from_str_exact(&entry.class_claim_multiplier).map_err(|_| {
            Error::Invalid(format!(
                "invalid class_claim_multiplier for {}",
                entry.ticker
            ))
        })?;
        if multiplier <= Decimal::ZERO || multiplier > Decimal::new(1_000_000, 0) {
            return Err(Error::Invalid(format!(
                "class_claim_multiplier outside positive bounded range for {}",
                entry.ticker
            )));
        }
        validate_text(&entry.reason, MAX_REASON_BYTES, "share-basis reason")?;
        if let Some(group) = &entry.economic_equivalence_group {
            validate_group(group)?;
        }
    }
    Ok(input.securities)
}

pub(super) fn apply(
    snapshot: &mut Snapshot,
    entries: &[InputSecurity],
    reference: &PayloadRef,
) -> Result<()> {
    let issuers: BTreeMap<&str, &Issuer> = snapshot
        .issuers
        .iter()
        .map(|issuer| (issuer.id.as_str(), issuer))
        .collect();
    let securities_by_ticker: BTreeMap<String, &Security> = snapshot
        .securities
        .iter()
        .map(|security| (canonical_ticker(&security.ticker), security))
        .collect();
    let mut by_ticker = BTreeMap::new();
    for entry in entries {
        let canon = canonical_ticker(&entry.ticker);
        let security = securities_by_ticker.get(&canon).copied().ok_or_else(|| {
            Error::Invalid(format!(
                "share-basis ticker {} is absent from the captured universe",
                entry.ticker
            ))
        })?;
        let price_date = security.price_date.as_deref().ok_or_else(|| {
            Error::Invalid(format!(
                "{} has no price date for supplied share basis",
                entry.ticker
            ))
        })?;
        if price_date != entry.price_basis_date {
            return Err(Error::Invalid(format!(
                "{} price_basis_date must match captured close date {price_date}",
                entry.ticker
            )));
        }
        let issuer = issuers
            .get(security.issuer_id.as_str())
            .ok_or_else(|| Error::Integrity("share-basis issuer absent".into()))?;
        let basis = if entry.diluted_shares_basis_date == "latest_fiscal_period_end" {
            let has_annual_on_or_before = issuer
                .annuals
                .iter()
                .map(|annual| annual.period_end.as_str())
                .chain(
                    issuer
                        .sec_annuals
                        .iter()
                        .map(|annual| annual.period_end.as_str()),
                )
                .any(|period_end| period_end <= entry.price_basis_date.as_str());
            if !has_annual_on_or_before {
                return Err(Error::Invalid(format!(
                    "{} has no annual period at or before the supplied price basis",
                    entry.ticker
                )));
            }
            ShareCountBasis::LatestFiscalPeriodEnd
        } else {
            let basis_date = entry.diluted_shares_basis_date.as_str();
            let matches_annual = issuer
                .annuals
                .iter()
                .map(|annual| annual.period_end.as_str())
                .chain(
                    issuer
                        .sec_annuals
                        .iter()
                        .map(|annual| annual.period_end.as_str()),
                )
                .any(|period_end| period_end == basis_date);
            let matches_current_balance = issuer
                .sec_annuals
                .iter()
                .filter_map(|annual| annual.current_balance.as_ref())
                .any(|balance| {
                    balance.period_end == basis_date
                        || balance.shares_as_of.as_deref() == Some(basis_date)
                });
            if basis_date > entry.price_basis_date.as_str()
                || (!matches_annual && !matches_current_balance)
            {
                return Err(Error::Invalid(format!(
                    "{} diluted share basis date must match an issuer annual or current-balance share basis date no later than the close",
                    entry.ticker
                )));
            }
            ShareCountBasis::Date(basis_date.into())
        };
        let metadata = ShareBasisMetadata {
            reason: entry.reason.clone(),
            price_basis_date: entry.price_basis_date.clone(),
            share_count_basis: basis,
            class_claim_multiplier: Decimal::from_str_exact(&entry.class_claim_multiplier)
                .map_err(|_| Error::Invalid("class multiplier changed after validation".into()))?,
            economic_equivalence_group: entry.economic_equivalence_group.clone(),
            source_hash: reference.hash.clone(),
        };
        by_ticker.insert(canon, metadata);
    }

    for security in &mut snapshot.securities {
        if let Some(metadata) = by_ticker.remove(&canonical_ticker(&security.ticker)) {
            security.share_basis_override = Some(metadata);
            if let Some(value) = security.share_basis_override.as_ref() {
                let shares_basis = match &value.share_count_basis {
                    ShareCountBasis::LatestFiscalPeriodEnd => "latest fiscal period end".into(),
                    ShareCountBasis::Date(date) => format!("date {date}"),
                };
                security.share_basis = Some(format!(
                    "owner-supplied: price basis {}; diluted-share basis {}; class claim multiplier {}; reason: {}",
                    value.price_basis_date,
                    shares_basis,
                    value.class_claim_multiplier,
                    value.reason
                ));
            }
        }
    }

    let mut classes_by_issuer: BTreeMap<&str, (usize, bool)> = BTreeMap::new();
    for security in &snapshot.securities {
        let entry = classes_by_issuer
            .entry(security.issuer_id.as_str())
            .or_insert((0_usize, true));
        entry.0 = entry.0.saturating_add(1);
        entry.1 &= security.share_basis_override.is_some();
    }
    let mut fully_specified_issuers: BTreeSet<&str> = BTreeSet::new();
    for issuer in &snapshot.issuers {
        let (class_count, all_overridden) = classes_by_issuer
            .get(issuer.id.as_str())
            .copied()
            .unwrap_or((0, false));
        if class_count > 0 && all_overridden {
            fully_specified_issuers.insert(issuer.id.as_str());
        } else if class_count > 1 {
            add_gap(
                &mut snapshot.gaps,
                Some(&issuer.id),
                Dataset::Profile,
                "share_class_allocation_unverified",
                "owner-supplied share-basis metadata does not cover every listed class",
            )?;
        }
    }
    if !fully_specified_issuers.is_empty() {
        snapshot.gaps.retain(|gap| {
            !(gap
                .subject
                .as_deref()
                .is_some_and(|subject| fully_specified_issuers.contains(subject))
                && matches!(
                    gap.code.as_str(),
                    "share_basis_unverified" | "share_class_allocation_unverified"
                ))
        });
    }
    snapshot.payloads.push(reference.clone());
    snapshot.payloads.sort_unstable_by(|left, right| {
        (
            &left.hash,
            &left.source,
            &left.dataset,
            &left.subject,
            &left.retrieved_at,
        )
            .cmp(&(
                &right.hash,
                &right.source,
                &right.dataset,
                &right.subject,
                &right.retrieved_at,
            ))
    });
    snapshot.gaps.sort();
    snapshot.gaps.dedup();
    Ok(())
}

fn validate_text(value: &str, max: usize, name: &str) -> Result<()> {
    if value.is_empty() || value.len() > max || value.chars().any(char::is_control) {
        return Err(Error::Invalid(format!(
            "{name} is empty or outside its size limit"
        )));
    }
    Ok(())
}

fn validate_group(value: &str) -> Result<()> {
    if value.is_empty()
        || value.len() > MAX_GROUP_BYTES
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err(Error::Invalid(
            "economic equivalence group has invalid characters or length".into(),
        ));
    }
    Ok(())
}
