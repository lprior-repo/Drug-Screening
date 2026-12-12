//! Shared data contracts for the per-filing evidence dossier.
//!
//! Every type here is plain data: parsers fill them, the builder assembles them,
//! and `serde_json` renders them deterministically (`BTreeMap`, sorted `Vec`s).
//! QNames are always rendered `prefix:Local` exactly as written in the filing.
use std::collections::BTreeMap;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// Period of an XBRL context. Dates are `YYYY-MM-DD`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum XbrlPeriod {
    Instant { date: String },
    Duration { start: String, end: String },
    Forever,
}

/// One explicit dimension member on a context, e.g. axis `us-gaap:StatementBusinessSegmentsAxis`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct XbrlDimension {
    pub axis: String,
    pub member: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct XbrlContext {
    pub id: String,
    pub entity_scheme: String,
    pub entity_id: String,
    pub period: XbrlPeriod,
    /// Explicit members sorted by `(axis, member)`; empty means undimensioned.
    pub dimensions: Vec<XbrlDimension>,
    /// True when any typed dimension member is present (members themselves are not kept).
    pub has_typed_dimension: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FactKind {
    NonFraction,
    NonNumeric,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IxbrlFact {
    /// `prefix:Local` concept name, e.g. `us-gaap:FinanceLeaseLiability`.
    pub concept: String,
    pub context_ref: String,
    pub unit_ref: Option<String>,
    pub decimals: Option<String>,
    pub kind: FactKind,
    /// Rendered text, whitespace-collapsed, truncated to `MAX_FACT_TEXT_CHARS`.
    pub text: String,
    /// Signed, scaled value for `NonFraction` facts with a parsable value; `None` for nil/unparsable/non-numeric.
    pub amount: Option<Decimal>,
    pub nil: bool,
}

/// Longest retained `IxbrlFact::text` in characters.
pub const MAX_FACT_TEXT_CHARS: usize = 2_000;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IxbrlDocument {
    pub contexts: BTreeMap<String, XbrlContext>,
    /// Unit id -> canonical measure, `iso4217:USD`, `xbrli:shares`, or `iso4217:USD/xbrli:shares`.
    pub units: BTreeMap<String, String>,
    /// Facts in document order.
    pub facts: Vec<IxbrlFact>,
    /// True when a bound (fact count, context count, or element depth) stopped parsing early.
    pub truncated: bool,
}

/// One `Item N.` section of a 10-K or 10-Q.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilingSection {
    /// Upper-case item label: `1`, `1A`, `1B`, `1C`, `2`, `3`, `7`, `7A`, `8`, `9A`, ...
    pub item: String,
    pub title: String,
    /// Plain text, blocks separated by a blank line, truncated to the extractor's per-section cap.
    pub text: String,
    /// Characters in `text` after truncation.
    pub char_count: usize,
    pub truncated: bool,
    /// Lower-case hex SHA-256 of `text`.
    pub sha256: String,
}

/// A reported number tied to the exact fact it came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourcedAmount {
    pub amount: Decimal,
    /// Canonical unit measure, e.g. `iso4217:USD`.
    pub unit: String,
    pub concept: String,
    /// Instant date (`YYYY-MM-DD`) the amount is measured at.
    pub period_end: String,
    pub context_id: String,
}

/// A reported amount that belongs to a dimensional slice, not the filer as a whole.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DimensionedAmount {
    pub amount: Decimal,
    pub concept: String,
    pub context_id: String,
    pub dimensions: Vec<XbrlDimension>,
}

/// Capital-bridge items read from one filing's undimensioned balance-sheet facts
/// at `balance_date`, plus presence flags that scan every context (dimensioned too).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapitalFindings {
    /// Latest instant date of an undimensioned `us-gaap` balance-sheet fact for the filer.
    pub balance_date: Option<String>,
    pub cash: Option<SourcedAmount>,
    /// Cash, cash equivalents and restricted cash (the cash-flow-statement total concept).
    pub cash_with_restricted: Option<SourcedAmount>,
    /// The same total including disposal groups and discontinued operations; never used to derive cash.
    pub cash_with_restricted_incl_disposal: Option<SourcedAmount>,
    pub restricted_cash: Option<SourcedAmount>,
    pub restricted_cash_current: Option<SourcedAmount>,
    pub restricted_cash_noncurrent: Option<SourcedAmount>,
    pub short_term_investments: Option<SourcedAmount>,
    pub debt_current: Option<SourcedAmount>,
    pub debt_noncurrent: Option<SourcedAmount>,
    pub finance_lease_current: Option<SourcedAmount>,
    pub finance_lease_noncurrent: Option<SourcedAmount>,
    pub finance_lease_total: Option<SourcedAmount>,
    pub preferred_stock: Option<SourcedAmount>,
    pub noncontrolling_interest: Option<SourcedAmount>,
    /// Balance-sheet debt total when the filing does not split current and noncurrent debt.
    pub debt_total: Option<SourcedAmount>,
    /// Parent-attributable mezzanine (temporary) equity, which may hold redeemable preferred stock.
    pub temporary_equity: Option<SourcedAmount>,
    /// `FinanceLease*` USD facts at `balance_date` in dimensioned filer contexts (at most 20).
    #[serde(default)]
    pub finance_lease_dimensioned: Vec<DimensionedAmount>,
    /// Other undimensioned USD facts at `balance_date` named `Cash*` or a non-current investment
    /// line (for example bare `us-gaap:Cash`), for the reviewer only; at most 20.
    #[serde(default)]
    pub other_cash_and_investment_facts: Vec<SourcedAmount>,
    /// Any concept whose local name starts with `FinanceLease`, in any context.
    pub finance_lease_tags_present: bool,
    /// Any concept whose local name starts with `OperatingLease`, in any context.
    pub operating_lease_tags_present: bool,
}

/// Identity of one fetched filing document.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilingMeta {
    pub form: String,
    pub accession: String,
    pub filing_date: String,
    pub report_date: Option<String>,
    pub primary_document: String,
    pub url: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DossierFiling {
    pub meta: FilingMeta,
    /// Lower-case hex SHA-256 of the raw document bytes.
    pub source_sha256: String,
    pub byte_len: usize,
    pub sections: Vec<FilingSection>,
    pub fact_count: usize,
    pub context_count: usize,
    pub capital: Option<CapitalFindings>,
    /// Set when sections or iXBRL parsing failed; the other half may still be present.
    pub parse_notes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dossier {
    pub schema_version: u32,
    pub ticker: String,
    pub cik: String,
    pub issuer_id: String,
    /// Sorted by `(form, filing_date, accession)`.
    pub filings: Vec<DossierFiling>,
}

pub const DOSSIER_SCHEMA_VERSION: u32 = 4;
