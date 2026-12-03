use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    #[error("I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("SQLite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("policy TOML: {0}")]
    Toml(#[from] toml::de::Error),
    #[error("CSV: {0}")]
    Csv(#[from] csv::Error),
    #[error("invalid input: {0}")]
    Invalid(String),
    #[error("integrity failure: {0}")]
    Integrity(String),
    #[error("resource limit: {0}")]
    Limit(String),
    #[error("source unavailable: {0}")]
    Source(String),
    #[error("refresh blocked: {reason}")]
    RefreshBlocked {
        reason: String,
        evidence: Box<crate::model::FailedRefresh>,
    },
    #[error("not found: {0}")]
    NotFound(String),
}

pub type Result<T> = std::result::Result<T, Error>;
