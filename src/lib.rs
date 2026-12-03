#![forbid(unsafe_code)]
#![deny(unused_must_use)]

pub mod error;
pub mod model;
pub mod policy;
pub mod report;
pub mod sources;
pub mod store;

pub const ENGINE_VERSION: &str = env!("CARGO_PKG_VERSION");
