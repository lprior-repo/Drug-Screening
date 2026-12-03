# Slice 1 contracts

> Historical slice-one design supplied with the starting archive. See the current [operator guide](../README.md) and [delivery plan](SLICES.md).

The uploaded build specification is authoritative. This delivery implements the snapshot foundation, not investment judgments. No status may imply a passed research filter. All defaults from the spec will be retained in policy.toml; proposed defaults are authorized by its Open items section.

Shared data types are in src/model.rs; root owns them and src/error.rs. Do not edit another lane's files without coordination.

## Source lane: src/sources.rs and src/sources/**, tests/sources.rs, fixtures/**

Public entry points:

```rust
pub struct RefreshOptions {
    pub as_of: String,
    pub captured_at: String,
    pub fixture: Option<std::path::PathBuf>,
    pub etf_holdings: Option<std::path::PathBuf>,
    pub sec_text: SecTextMode,
}
pub enum SecTextMode { Fetch, IndexOnly }
pub fn refresh(options: &RefreshOptions, policy: &crate::policy::Policy, policy_hash: &str) -> crate::error::Result<crate::model::SnapshotDraft>;
```

Fixture refresh reads actual provider-shaped JSON/CSV fixture payloads and applies the same normalization as live. Only this module may use HTTP. Live mode reads FMP_API_KEY and FRED_API_KEY and SEC_USER_AGENT from environment, never prints keys or URLs containing credentials. Missing credentials/entitlements are named gaps; an unavailable/empty universe must not publish a successful empty snapshot. Use blocking ureq, bounded HTTP responses <=32 MiB, <=3 attempts, timeouts, request spacing >=200 ms SEC and configurable bounded feed spacing. Do not implement investment formulas. Preserve payloads even for parse failures if received.

Preserve distinct issuer and security IDs. Missing CIK uses a named provisional issuer identifier and identity gap, never conflates issuers by company name. Statements go on issuers, price/splits on securities. Every observed number is Decimal with payload hash, JSON location, period, unit, retrieval timestamp, transformations. Missing/NotApplicable/Value are distinct. At least 11 annual endpoints requested to support a future true 10-year CAGR; fewer than 7 is insufficient history, 7–9 partial normalization, 10 without the extra endpoint lacks 10-year growth input. Store current reported figures, not historical point-in-time claims.

SEC submissions and annual/proxy source text may be collected when configured. Annual/proxy extraction and AI packs belong to later slices. No API/model calls. Explicitly identify any endpoint not yet implemented; do not infer completeness.

## Store lane: src/store.rs, tests/store.rs

```rust
pub struct Store { /* SQLite + root path */ }
impl Store {
    pub fn open(root: &std::path::Path) -> crate::error::Result<Self>;
    pub fn open_read_only(root: &std::path::Path) -> crate::error::Result<Self>;
    pub fn publish(&mut self, draft: crate::model::SnapshotDraft) -> crate::error::Result<String>;
    pub fn load(&self, snapshot_id: &str) -> crate::error::Result<crate::model::Snapshot>;
    pub fn verify(&self, snapshot_id: &str) -> crate::error::Result<crate::model::Snapshot>;
    pub fn list(&self, limit: usize) -> crate::error::Result<Vec<String>>;
    pub fn record_failure(&mut self, failure: crate::model::FailedRefresh) -> crate::error::Result<String>;
}
```

Canonicalize all order-insensitive collections and validate bounds, IDs, duplicates, references, payload sizes/hashes, numeric provenance before publication. ID = SHA256(canonical manifest). Store raw bytes by content hash, manifest by hash, SQLite publication index. Atomic durable publication: write/sync immutable objects before SQLite transaction commits. Existing content with same hash must match. Crash orphans are permitted but cannot become published snapshots. Reject corrupt snapshot and payload content on verify. Validate IDs before using path components; no path traversal. Concurrent refresh must not overwrite differently attributed files or return incomplete publication. Read-only commands cannot create or modify the store.

## Root lane

Root owns policy, CLI, bounded reports, integration tests, documentation, build verification, and shared contracts. Fixture reports must clearly say synthetic; no full-index or entitlement claim from fixtures. Full S&P live acceptance is pending an actual entitled account and successful constituent cross-check.

## Rust rules

Apply Holzmann main + nasa-jpl-standards, runtime-performance-architecture, latency-throughput-playbook and zero-cost-abstractions references. No first-party unsafe, unwrap/expect/panic/todo/unimplemented/assert in production, unchecked indexing/arithmetic or floats. Tests may assert. All loops have bounded input/static maximum. Do not weaken lints to make code compile. Root installs the pinned toolchain; no need to independently install tools. Sources and store tests are meaningful integrity/adversarial tests, not implementation mirrors.

The user supplied the rust-contract skill and its four templates during the build. The seven domain-contract documents in docs/ apply to this slice. Its additional canonical proof-schemas.md reference remains unavailable after local and file searches, so exact proof-seed and traceability JSONL emission is pending that schema. The original seven-filter framework file is also absent; registry fidelity belongs to a later slice and must not be claimed yet. The investment core is deliberately the next vertical slice.
