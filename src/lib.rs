#![forbid(unsafe_code)]
#![deny(unused_must_use)]

pub mod archive;
pub mod calendar;
pub mod calendar_source;
pub mod decision;
pub mod dossier;
pub mod error;
pub mod filter4;
pub mod funnel;
pub mod kernel;
pub mod market_evidence_store;
pub mod model;
pub mod numeric;
pub mod partitioned_store;
pub mod policy;
pub mod qualification;
pub mod reference_worksheet;
pub mod report;
pub mod research;
pub mod research_annual;
pub mod sources;
pub mod store;
pub mod weekly;

pub const ENGINE_VERSION: &str = env!("CARGO_PKG_VERSION");
