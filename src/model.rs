use std::collections::BTreeMap;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{Error, Result};

pub const SCHEMA_VERSION: u32 = 1;
pub const MAX_SECURITIES: usize = 15_000;
pub const MAX_ISSUERS: usize = 15_000;
pub const MAX_YEARS: usize = 40;
pub const MAX_PAYLOAD_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_SNAPSHOT_PAYLOAD_BYTES: u64 = 16 * 1024 * 1024 * 1024;
pub const MAX_MANIFEST_BYTES: u64 = 512 * 1024 * 1024;
pub const MAX_PAYLOADS: usize = 120_000;
pub const MAX_GAPS: usize = 2_000_000;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Dataset {
    Policy,
    Constituents,
    EtfHoldings,
    Profile,
    Income,
    Balance,
    CashFlow,
    Prices,
    Splits,
    IgYield,
    Cpi,
    /// US Treasury constant-maturity and bill yields from FRED (DGS10, DTB3).
    TreasuryYield,
    SecSubmissions,
    SecTickerMap,
    SecCompanyFacts,
    SecSubmissionHistory,
    ShareBasisMetadata,
    AnnualReport,
    AnnualReportAmendment,
    Proxy,
    QuarterlyReport,
    SecTickerExchangeMap,
    NasdaqListed,
    OtherListed,
    SecBulkCompanyFacts,
    SecBulkSubmissions,
    SecDailyIndex,
    GroupedDailyPrices,
    ShillerCape,
    Sp500EarningsYield,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum UniverseScope {
    Sp500,
    FullUs,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum MarketCapTier {
    Mega,
    Large,
    Mid,
    Small,
    Micro,
    Nano,
}

impl MarketCapTier {
    /// Deterministic market-cap tier classification in USD (delegated to the
    /// Verus + Flux + Kani verified `crate::kernel::classify_market_cap_tier_usd`):
    /// Mega >= $200B, Large >= $10B, Mid >= $2B, Small >= $300M, Micro >= $50M, Nano < $50M.
    pub fn from_market_cap(market_cap: Decimal) -> Self {
        let whole_usd = match i64::try_from(market_cap.floor()) {
            Ok(val) => val,
            Err(_) if market_cap.is_sign_positive() => i64::MAX,
            Err(_) => i64::MIN,
        };
        match crate::kernel::classify_market_cap_tier_usd(whole_usd) {
            crate::kernel::TIER_MEGA => Self::Mega,
            crate::kernel::TIER_LARGE => Self::Large,
            crate::kernel::TIER_MID => Self::Mid,
            crate::kernel::TIER_SMALL => Self::Small,
            crate::kernel::TIER_MICRO => Self::Micro,
            _ => Self::Nano,
        }
    }

    pub fn is_small_or_mid(self) -> bool {
        matches!(self, Self::Mid | Self::Small | Self::Micro | Self::Nano)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum SecFilerType {
    Domestic10K,
    Foreign20F,
    Canadian40F,
    Unknown,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotMode {
    Fixture,
    Live,
}

/// Selects the issuer-level annual history used by the current screen.
/// Provider-normalized records remain the default for all historical snapshots;
/// free SEC-derived records are used only when a snapshot declares that basis.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FinancialBasis {
    SecCompanyFacts,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SecFactState {
    Value,
    Missing,
    Conflict,
}

/// Queryable SEC Company Facts value plus the exact source rows used (or the
/// reason no unambiguous value was selected).
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct SecFactValue {
    pub state: SecFactState,
    pub amount: Option<Decimal>,
    pub unit: String,
    pub concepts: Vec<String>,
    pub locations: Vec<String>,
    pub start_date: Option<String>,
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transformations: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct SecAnnualRecord {
    pub fiscal_year: Option<i32>,
    pub period_end: String,
    pub currency: String,
    pub accession: String,
    pub form: String,
    pub filing_date: String,
    pub report_date: String,
    pub payload_hash: String,
    pub source: String,
    pub retrieved_at: String,
    pub fields: BTreeMap<String, SecFactValue>,
    /// One adjacent-year share-count pair as reported in this same filing.
    /// This is kept separate from per-period canonical annuals because the
    /// prior-year value may be retrospectively restated in this filing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub same_accession_share_periods: Vec<SecSharePeriod>,
    /// Latest coherent filing-date balance and independently dated share cover.
    /// Both refer to the same issuer Company Facts payload as this annual.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_balance: Option<SecCurrentBalance>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct SecCurrentBalance {
    pub period_end: String,
    pub currency: String,
    pub filing_date: String,
    pub accession: String,
    pub form: String,
    pub fields: BTreeMap<String, SecFactValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shares_as_of: Option<String>,
    /// Exact-accession issuer cover counts, preserving separate legal classes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cover_classes: Vec<SecClassShares>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cover_classes_complete: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub same_economic_claim: Option<SecClassEconomicParity>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct SecClassShares {
    pub member: String,
    pub shares: Decimal,
    pub shares_as_of: String,
    pub precision: Option<String>,
    pub is_common: bool,
    pub ticker: Option<String>,
    pub title: Option<String>,
    pub locations: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct SecClassEconomicParity {
    pub members: Vec<String>,
    pub statement: String,
    pub location: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct SecSharePeriod {
    pub fiscal_year: i32,
    pub period_end: String,
    pub fact: SecFactValue,
}

impl SecAnnualRecord {
    /// Projects the separately stored SEC observations into the screen's
    /// numeric input shape without mutating provider-normalized annuals.
    pub fn as_annual_record(&self) -> Option<AnnualRecord> {
        let fiscal_year = self.fiscal_year?;
        let fields = self
            .fields
            .iter()
            .map(|(field, fact)| {
                let observation = match (&fact.state, fact.amount) {
                    (SecFactState::Value, Some(amount)) => Observation::Value {
                        amount,
                        provenance: Provenance {
                            payload_hash: self.payload_hash.clone(),
                            source: self.source.clone(),
                            location: fact.locations.join(";"),
                            fiscal_period: Some(self.period_end.clone()),
                            unit: fact.unit.clone(),
                            retrieved_at: self.retrieved_at.clone(),
                            transformations: {
                                let mut transformations = fact.transformations.clone();
                                transformations.push(format!(
                                    "SEC Company Facts accession {} ({})",
                                    self.accession, self.form
                                ));
                                transformations
                            },
                        },
                    },
                    (_, _) => Observation::Missing {
                        reason: fact
                            .reason
                            .clone()
                            .unwrap_or_else(|| "SEC fact is unavailable or ambiguous".into()),
                    },
                };
                (field.clone(), observation)
            })
            .collect();
        Some(AnnualRecord {
            fiscal_year,
            period_end: self.period_end.clone(),
            currency: self.currency.clone(),
            fields,
        })
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct PayloadRef {
    pub hash: String,
    pub source: String,
    pub dataset: Dataset,
    pub subject: Option<String>,
    pub retrieved_at: String,
    pub bytes: u64,
}

#[derive(Clone, Debug)]
pub struct RawPayload {
    pub reference: PayloadRef,
    pub bytes: Vec<u8>,
}

impl RawPayload {
    pub fn new(
        source: &str,
        dataset: Dataset,
        subject: Option<String>,
        retrieved_at: &str,
        bytes: Vec<u8>,
    ) -> Result<Self> {
        let size = u64::try_from(bytes.len()).map_err(|_| Error::Limit("payload length".into()))?;
        if size > MAX_PAYLOAD_BYTES {
            return Err(Error::Limit("payload exceeds 64 MiB".into()));
        }
        let reference = PayloadRef {
            hash: sha256(&bytes),
            source: source.into(),
            dataset,
            subject,
            retrieved_at: retrieved_at.into(),
            bytes: size,
        };
        Ok(Self { reference, bytes })
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Provenance {
    pub payload_hash: String,
    pub source: String,
    pub location: String,
    pub fiscal_period: Option<String>,
    pub unit: String,
    pub retrieved_at: String,
    pub transformations: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Observation {
    Value {
        amount: Decimal,
        provenance: Provenance,
    },
    Missing {
        reason: String,
    },
    NotApplicable {
        reason: String,
    },
}

impl Observation {
    pub fn amount(&self) -> Option<Decimal> {
        match self {
            Self::Value { amount, .. } => Some(*amount),
            Self::Missing { .. } | Self::NotApplicable { .. } => None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct AnnualRecord {
    pub fiscal_year: i32,
    pub period_end: String,
    pub currency: String,
    pub fields: BTreeMap<String, Observation>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Issuer {
    pub id: String,
    pub cik: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cik_provenance: Option<Provenance>,
    pub name: String,
    pub sector: Option<String>,
    pub industry: Option<String>,
    pub annuals: Vec<AnnualRecord>,
    /// SEC-derived annual facts, kept separate from independent provider data.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sec_annuals: Vec<SecAnnualRecord>,
    /// Normalized recent SEC filing-index rows. Raw submissions JSON remains
    /// separately content-addressed for complete provenance and re-parsing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filings: Vec<FilingEvidence>,
    /// Whether captured SEC history spans the policy stale-answer lookback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filing_history_complete: Option<bool>,
}

impl Issuer {
    /// The live valuation model has no annual FX normalization; USD quotes are
    /// comparable only when every supplied annual record is explicitly USD.
    /// An empty history carries no conflicting currency evidence; it also
    /// supplies no valuation against which a quote can be compared.
    pub fn has_supported_usd_annual_currency(&self) -> bool {
        if self.annuals.is_empty() && !self.sec_annuals.is_empty() {
            self.sec_annuals
                .iter()
                .all(|annual| annual.currency == "USD")
        } else {
            self.annuals.iter().all(|annual| annual.currency == "USD")
        }
    }

    /// Parses the 4-digit SEC SIC code from `industry` when formatted as `"SIC dddd ..."`.
    pub fn sic_code(&self) -> Option<u32> {
        let rest = self.industry.as_deref()?.trim().strip_prefix("SIC ")?;
        let digits = rest.get(..4)?;
        if digits.bytes().all(|byte| byte.is_ascii_digit()) {
            digits.parse().ok()
        } else {
            None
        }
    }

    /// Deterministically infers SEC filer regime from the latest indexed annual filing.
    pub fn filer_type(&self) -> SecFilerType {
        self.filings
            .iter()
            .filter_map(|filing| {
                let filer_type = match filing.form.as_str() {
                    "10-K" | "10-K/A" => SecFilerType::Domestic10K,
                    "20-F" | "20-F/A" => SecFilerType::Foreign20F,
                    "40-F" | "40-F/A" => SecFilerType::Canadian40F,
                    _ => return None,
                };
                Some((
                    filing.filing_date.as_str(),
                    filing.accession.as_str(),
                    filer_type,
                ))
            })
            .max_by(|a, b| a.0.cmp(b.0).then_with(|| a.1.cmp(b.1)))
            .map_or(SecFilerType::Unknown, |(_, _, filer_type)| filer_type)
    }

    pub fn price_comparison_gap(&self, security: &Security) -> Option<&'static str> {
        if security
            .split_history_coverage
            .as_ref()
            .is_some_and(|coverage| !coverage.complete)
            && security.price.amount().is_some()
        {
            Some("share basis unavailable because split-history coverage is unverified")
        } else if !self.has_supported_usd_annual_currency() && security.price.amount().is_some() {
            Some("price comparison unavailable because annual valuation currency is not USD")
        } else if self.has_supported_usd_annual_currency()
            && security.price.amount().is_some()
            && security.price_unit() != Some("USD_per_share")
        {
            Some("quote currency is unknown or mismatched; USD per share is required for valuation")
        } else if security
            .price
            .amount()
            .is_some_and(|amount| amount <= Decimal::ZERO)
        {
            Some("positive current price unavailable")
        } else {
            None
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct FilingEvidence {
    pub form: String,
    pub accession: String,
    pub filing_date: String,
    pub report_date: Option<String>,
    pub primary_document: String,
    pub items: Option<String>,
    pub amended_annual: bool,
    pub non_reliance: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Split {
    pub date: String,
    pub numerator: Observation,
    pub denominator: Observation,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Security {
    pub ticker: String,
    pub issuer_id: String,
    pub exchange: Option<String>,
    pub price: Observation,
    pub price_date: Option<String>,
    pub splits: Vec<Split>,
    /// Provider-reported split history coverage. `Some(false)` retains the
    /// observed price/split rows but blocks comparisons that need verified
    /// split-adjusted share basis. `None` preserves historical semantics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split_history_coverage: Option<SplitHistoryCoverage>,
    pub share_basis: Option<String>,
    /// Explicit owner supplied price/share basis for this listed class.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share_basis_override: Option<ShareBasisMetadata>,
    /// Monthly closes used by Filter 4 for the 12-month trend and the
    /// company's own EV/EBIT history. Absent on historical snapshots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price_history: Option<PriceHistory>,
}

/// One monthly bar close. `month` is `YYYY-MM`; the close is the last close of
/// that month according to the provider. Historical snapshots can contain
/// an unverified partial month, which should not be used as a dated close.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct MonthlyClose {
    pub month: String,
    pub close: Decimal,
}

/// Provider-published SIP daily close adjusted for splits only.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct DailyPriceAnchor {
    pub date: String,
    pub split_adjusted_close: Decimal,
    pub payload_hash: String,
}

/// Raw and split-adjusted monthly closes from one provider, with the hashes of
/// every response page they came from.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct PriceHistory {
    pub source: String,
    pub payload_hashes: Vec<String>,
    /// True only when every requested page arrived and parsed.
    pub complete: bool,
    pub raw_monthly: Vec<MonthlyClose>,
    pub split_adjusted_monthly: Vec<MonthlyClose>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub daily_endpoints: Vec<DailyPriceAnchor>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct SplitHistoryCoverage {
    pub from_date: Option<String>,
    pub through_date: String,
    pub complete: bool,
    pub source: String,
    pub limitation: Option<String>,
}

impl Security {
    /// A quote can be compared with the screener's USD valuation only when its
    /// source explicitly identifies the amount as USD per share.
    pub fn usd_price_per_share(&self) -> Option<Decimal> {
        if self
            .split_history_coverage
            .as_ref()
            .is_some_and(|coverage| !coverage.complete)
        {
            return None;
        }
        match &self.price {
            Observation::Value { amount, provenance }
                if provenance.unit == "USD_per_share" && *amount > Decimal::ZERO =>
            {
                Some(*amount)
            }
            Observation::Value { .. }
            | Observation::Missing { .. }
            | Observation::NotApplicable { .. } => None,
        }
    }

    pub fn price_unit(&self) -> Option<&str> {
        match &self.price {
            Observation::Value { provenance, .. } => Some(provenance.unit.as_str()),
            Observation::Missing { .. } | Observation::NotApplicable { .. } => None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "basis", content = "date", rename_all = "snake_case")]
pub enum ShareCountBasis {
    LatestFiscalPeriodEnd,
    Date(String),
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ShareBasisMetadata {
    pub reason: String,
    pub price_basis_date: String,
    pub share_count_basis: ShareCountBasis,
    pub class_claim_multiplier: Decimal,
    pub economic_equivalence_group: Option<String>,
    pub source_hash: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct DatedObservation {
    pub date: String,
    pub value: Observation,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct MacroSeries {
    pub series_id: String,
    pub observations: Vec<DatedObservation>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct Gap {
    pub subject: Option<String>,
    pub dataset: Dataset,
    pub code: String,
    pub detail: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AttemptState {
    Success,
    Failed,
    NotConfigured,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct FetchAttempt {
    pub source: String,
    pub dataset: Dataset,
    pub subject: Option<String>,
    pub state: AttemptState,
    pub payload_hash: Option<String>,
    pub detail: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Universe {
    pub source: String,
    pub membership_complete: bool,
    pub cross_check: String,
    pub etf_only: Vec<String>,
    pub feed_only: Vec<String>,
    /// Count of dated sponsor workbook rows before cash/contra exclusions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sponsor_position_count: Option<usize>,
    /// Non-equity sponsor rows retained for denominator and auditability.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub non_equity_positions: Vec<ExcludedSponsorPosition>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ExcludedSponsorPosition {
    pub row_id: String,
    pub ticker: Option<String>,
    pub name: String,
    pub reason: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Snapshot {
    pub schema_version: u32,
    pub producer_version: String,
    pub as_of: String,
    pub captured_at: String,
    pub mode: SnapshotMode,
    pub policy_hash: String,
    /// Absent on historical and provider-normalized snapshots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub financial_basis: Option<FinancialBasis>,
    /// Parent manifest when this snapshot is a deterministic local derivation
    /// that reuses the parent's content-addressed raw payloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub derived_from_snapshot: Option<String>,
    pub universe: Universe,
    pub issuers: Vec<Issuer>,
    pub securities: Vec<Security>,
    pub macro_series: Vec<MacroSeries>,
    pub payloads: Vec<PayloadRef>,
    pub attempts: Vec<FetchAttempt>,
    pub gaps: Vec<Gap>,
}

#[derive(Clone, Debug)]
pub struct SnapshotDraft {
    pub snapshot: Snapshot,
    pub payloads: Vec<RawPayload>,
}

/// Forensic evidence for an acquisition that never became a usable universe.
/// This is not a snapshot and cannot be submitted for snapshot publication.
#[derive(Clone, Debug)]
pub struct FailedRefresh {
    pub as_of: String,
    pub captured_at: String,
    pub policy_hash: String,
    pub reason: String,
    pub payloads: Vec<RawPayload>,
    pub attempts: Vec<FetchAttempt>,
    pub gaps: Vec<Gap>,
}

pub fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub fn canonical_bytes(snapshot: &Snapshot) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(snapshot)?)
}

pub fn validate_date(value: &str) -> Result<()> {
    static FORMAT: std::sync::OnceLock<
        std::result::Result<Vec<time::format_description::BorrowedFormatItem<'static>>, String>,
    > = std::sync::OnceLock::new();
    let format = FORMAT
        .get_or_init(|| {
            time::format_description::parse_borrowed::<2>("[year]-[month]-[day]")
                .map_err(|error| error.to_string())
        })
        .as_ref()
        .map_err(|error| Error::Invalid(error.clone()))?;
    time::Date::parse(value, format)
        .map_err(|_| Error::Invalid(format!("invalid date: {value}")))?;
    Ok(())
}

pub fn validate_timestamp(value: &str) -> Result<()> {
    time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339)
        .map_err(|_| Error::Invalid(format!("invalid timestamp: {value}")))?;
    Ok(())
}

pub fn validate_hash(value: &str) -> Result<()> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(Error::Invalid(
            "expected a lowercase SHA-256 identifier".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod proptests {
    use proptest::prelude::*;
    use rust_decimal::Decimal;

    use super::MarketCapTier;
    use crate::kernel;

    fn tier_rank(tier: MarketCapTier) -> u8 {
        match tier {
            MarketCapTier::Nano => kernel::TIER_NANO,
            MarketCapTier::Micro => kernel::TIER_MICRO,
            MarketCapTier::Small => kernel::TIER_SMALL,
            MarketCapTier::Mid => kernel::TIER_MID,
            MarketCapTier::Large => kernel::TIER_LARGE,
            MarketCapTier::Mega => kernel::TIER_MEGA,
        }
    }

    proptest! {
        #[test]
        fn market_cap_tier_matches_exact_usd_thresholds_with_fractional_flooring(
            a_cents in -100_000_000_000_i64..=30_000_000_000_000_i64,
            b_cents in -100_000_000_000_i64..=30_000_000_000_000_i64,
        ) {
            let (lo_c, hi_c) = if a_cents <= b_cents { (a_cents, b_cents) } else { (b_cents, a_cents) };
            let lo = Decimal::new(lo_c, 2);
            let hi = Decimal::new(hi_c, 2);
            let tier_lo = MarketCapTier::from_market_cap(lo);
            let tier_hi = MarketCapTier::from_market_cap(hi);
            prop_assert!(tier_rank(tier_lo) <= tier_rank(tier_hi));

            let expected = |d: Decimal| {
                if d >= Decimal::from(200_000_000_000_i64) {
                    MarketCapTier::Mega
                } else if d >= Decimal::from(10_000_000_000_i64) {
                    MarketCapTier::Large
                } else if d >= Decimal::from(2_000_000_000_i64) {
                    MarketCapTier::Mid
                } else if d >= Decimal::from(300_000_000_i64) {
                    MarketCapTier::Small
                } else if d >= Decimal::from(50_000_000_i64) {
                    MarketCapTier::Micro
                } else {
                    MarketCapTier::Nano
                }
            };
            prop_assert_eq!(tier_lo, expected(lo));
            prop_assert_eq!(tier_hi, expected(hi));
        }

        #[test]
        fn market_cap_tier_handles_exact_boundary_fractions_and_extremes(
            sub_cent in 1_i64..=99_i64,
        ) {
            let thresholds = [
                (50_000_000_i64, MarketCapTier::Nano, MarketCapTier::Micro),
                (300_000_000_i64, MarketCapTier::Micro, MarketCapTier::Small),
                (2_000_000_000_i64, MarketCapTier::Small, MarketCapTier::Mid),
                (10_000_000_000_i64, MarketCapTier::Mid, MarketCapTier::Large),
                (200_000_000_000_i64, MarketCapTier::Large, MarketCapTier::Mega),
            ];
            for (bound, below, at_or_above) in thresholds {
                let frac = Decimal::new(sub_cent, 2);
                let just_below = Decimal::from(bound).checked_sub(frac);
                let just_above = Decimal::from(bound).checked_add(frac);
                prop_assert!(just_below.is_some() && just_above.is_some());
                if let (Some(b), Some(a)) = (just_below, just_above) {
                    prop_assert_eq!(MarketCapTier::from_market_cap(b), below);
                    prop_assert_eq!(MarketCapTier::from_market_cap(Decimal::from(bound)), at_or_above);
                    prop_assert_eq!(MarketCapTier::from_market_cap(a), at_or_above);
                }
            }
            prop_assert_eq!(MarketCapTier::from_market_cap(Decimal::MAX), MarketCapTier::Mega);
            prop_assert_eq!(MarketCapTier::from_market_cap(Decimal::MIN), MarketCapTier::Nano);
        }
    }
}
