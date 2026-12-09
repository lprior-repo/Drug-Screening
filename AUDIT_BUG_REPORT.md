# Stock-Screenings TLA+ State Machine Audit & Bug Report

- **Target Repository**: `https://github.com/lprior-repo/Stock-Screenings`
- **Scope**: All 72 Rust source files, SQLite-backed persistence (`rusqlite 0.41`), TLA+ formal specifications
- **Formal Verification**: 16 TLA+ state machines (32 SANY + TLC checks: 16 buggy counterexample models + 16 verified fixed explicit state machines; all 16 fixed specs check `TypeOK`, `SPECIFICATION Spec`, safety invariants, and deadlock freedom)
- **Rust Verification**: `cargo fmt --check`, `cargo clippy --lib --bins -- -D warnings` (0 warnings), and `cargo test` (full unit + integration + regression suite passing)

## TLC Verification Matrix (All 16 Fixed State Machines)

Command: `TLA_JAR=/path/to/tla2tools.jar ./tla/run_tlc.sh` (runs SANY on all 32 modules, TLC `-workers 2 -cleanup -noGenerateSpecTE` with isolated `-metadir`, deadlock checking enabled).

| # | TLA+ Model | TLC Status | States Generated / Distinct | Depth | Buggy Counterexample Violated |
|---|---|---|---|---|---|
| 1 | `DurableRequestControl` | 0 errors, 0 deadlocks | 4235 / 1127 | 13 | `OwnershipSynced` |
| 2 | `F4Publication` | 0 errors, 0 deadlocks | 39 / 23 | 9 | `ReaderAlwaysSeesValidBundle` |
| 3 | `DecisionWorkflow` | 0 errors, 0 deadlocks | 1744 / 1232 | 4 | `AuditUsesOwnLightHash` |
| 4 | `Filter4GatesAndTiming` | 0 errors, 0 deadlocks | 53247 / 11263 | 4 | `FailDominatesMissing` |
| 5 | `ParallelWorkerPool` | 0 errors, 0 deadlocks | 36 / 24 | 6 | `NonEmptyJobsNeverSilentlyDropped` |
| 6 | `RosterLifecycle` | 0 errors, 0 deadlocks | 322 / 91 | 5 | `EmptyRosterNeverComplete` |
| 7 | `SqliteSnapshotStore` | 0 errors, 0 deadlocks | 13 / 8 | 4 | `ReaderNeverSeesUnmigratedV3` |
| 8 | `SqliteVersionedArchive` | 0 errors, 0 deadlocks | 17 / 10 | 4 | `ReadOnlyGuardEnforced` |
| 9 | `CollectorAndRetry` | 0 errors, 0 deadlocks | 26 / 18 | 4 | `PreFlightAttemptsBound` |
| 10 | `CardPackIngestAndRevision` | 0 errors, 0 deadlocks | 10 / 8 | 4 | `CoverageTracksCurrentLightTokens` |
| 11 | `Filter4ValuationAndCohort` | 0 errors, 0 deadlocks | 162 / 108 | 2 | `ValuationLensValueConsistent` |
| 12 | `SupplementAtomicApply` | 0 errors, 0 deadlocks | 14 / 10 | 3 | `SupplementAllOrNothing` |
| 13 | `MarketCaptureAndReconcile` | 0 errors, 0 deadlocks | 12 / 8 | 2 | `SuccessRequiresValidDate` |
| 14 | `QualificationGate` | 0 errors, 0 deadlocks | 12 / 8 | 2 | `FailedOutcomeRecordedInFailures` |
| 15 | `SecReconciliation` | 0 errors, 0 deadlocks | 48 / 32 | 2 | `ConflictReasonPreserved` |
| 16 | `RosterResumeAndDedup` | 0 errors, 0 deadlocks | 12 / 9 | 3 | `DuplicateSymbolStateConsistent` |

## Complete Bug Catalog (`BUG-01` – `BUG-33`)

All 33 cataloged items are now resolved (32 fixed in Rust + 1 reclassified to preserve a test-verified domain contract):

### Batch 1 (`BUG-01` – `BUG-17`)
- **BUG-01** [**Fixed**] (`src/sources/transport.rs`): Release cross-process `durable_control` lease on early return or error from `pacing.reserve()`.
- **BUG-02** [**Fixed**] (`src/market_evidence_store.rs`): `clear_cooldown` clears both SQLite `reservation_until`/`reservation_token` and in-memory `active_reservations`.
- **BUG-03** [**Fixed**] (`src/sources.rs`, `src/sources/transport.rs`, `src/market_evidence_store.rs`): Added `DurableRequestControl::confirm_request` pre-HTTP lease fence verifying active reservation token, expiry, and cooldown immediately before issuing HTTP requests.
- **BUG-04** [**Fixed**] (`src/f4_publication.rs`, `Cargo.toml`): Uses 100% safe-Rust `rustix::fs::renameat_with(..., RenameFlags::EXCHANGE)` on Linux so legacy directory-to-symlink migration is single-syscall atomic with zero `ENOENT` window, while preserving `#![forbid(unsafe_code)]`.
- **BUG-05** [**Reclassified / Verified**] (`src/decision.rs`): `tests/decision.rs::current_decision_keeps_all_simultaneous_blockers` establishes that `Status::DataIncomplete` intentionally takes precedence when financial data is unreconciled while still surfacing hard-stop failures in `reasons`. Preserved domain contract and aligned `DecisionWorkflow.tla`.
- **BUG-06** [**Fixed**] (`src/workflow/engine.rs`): Populated `owner_filters` for Filter 7 on current-engine runs (version-gated to preserve historical `0.2.0`–`0.2.4` replay), downgrading `Pass` to `Unknown` whenever any required company-specific Filter 7 owner answer is absent or `Unknown`.
- **BUG-07** [**Fixed / Adjusted**] (`src/workflow/engine.rs`): Update `ctx.light_answer_hash` whenever the active group supplies its own `Part::Light` while preserving fallback inheritance for blind deep audits (`tests/acceptance.rs`).
- **BUG-08** [**Fixed**] (`src/filter4/decision.rs`): Three-pass gate precedence (`Fail`/declined `Review` -> `ValueTrap` > `Missing` -> `DataIncomplete` > `Review` holds) with zero orphan blocking `ReviewItem`s.
- **BUG-09** [**Fixed**] (`src/sources/parallel.rs`): Reject `workers == 0` and zero live `provider.worker()` instances with `Error::Invalid`.
- **BUG-10** [**Fixed**] (`src/sources/transport.rs`): Monotonic `register_cooldown` merge never shortens an existing deadline or downgrades an indefinite (`None`) hold.
- **BUG-11** [**Fixed**] (`src/sources/request_pacing.rs`, `src/market_evidence_store.rs`): Replaced polling loop in `RequestPacing::reserve` with a `Condvar` + bounded FIFO `VecDeque` ticket queue (waking immediately on `apply_cooldown`); replaced unbounded `loop` in `MarketEvidenceStore::reserve_request` with bounded attempts, `MAX_SPACING_WAIT`, and SQLite `request_waiters` FIFO ticketing.
- **BUG-12** [**Fixed**] (`src/sources/price_history.rs`): Tracked `daily_failed` across both `PriceWindow::Daily` windows into `PriceHistory.complete`, emitted `parse_gap` on pagination aborts, widened `prior_window` lookback to 21 days, and validated `as_of >= HISTORY_START`.
- **BUG-13** [**Fixed**] (`src/sources/parallel.rs`): Buffer worker evidence until all workers succeed before merging in deterministic job order (and stop buffering once any worker fails).
- **BUG-14** [**Fixed**] (`src/filter4/timing.rs`): Exclude `TimingState::Unverified` from prior trend latch (`Weak | WaitForStabilization` only).
- **BUG-15** [**Fixed**] (`src/f4_publication.rs`): Clean up partial `gen-*` directories on `publish()` failure (never deleting a live target generation), handle dangling symlinks with `symlink_metadata`, and sweep orphaned incomplete `gen-*` dirs on `Publication::lock()`.
- **BUG-16** [**Fixed**] (`src/sources/collect.rs`): Validate `max_attempts` in `1..=3` upfront before any HTTP call.
- **BUG-17** [**Fixed**] (`src/market_evidence_store.rs`): `roster_status_from_states(&[])` returns `RosterStatus::Incomplete`.

### Batch 2 (`BUG-18` – `BUG-29`)
- **BUG-18** [**Fixed**]: Restored compile-time `include_str!` assets (`data-sources/xnys-sessions.txt`, `data-sources/xnys-closed-weekdays.txt`, `docs/FRAMEWORK.txt`) and integration test fixtures (`fixtures/synthetic/`, `evidence/replay-a.json`).
- **BUG-19** [**Fixed**] (`src/store.rs`): Single atomic `Immediate` transaction for projection backfill + `store_migrations(3)` + `PRAGMA user_version = 3`.
- **BUG-20** [**Fixed**] (`src/store.rs`, `src/archive.rs`): Enabled `PRAGMA foreign_keys = ON` on writers and added composite FK on `current_artifacts`.
- **BUG-21** [**Fixed**] (`src/archive.rs`): Added `read_only` guards to `select_current` and `select_current_version`, plus single-JOIN `Archive::current()`.
- **BUG-22** [**Fixed / Adjusted**] (`src/sources/collect.rs`): Unconditional rejection of staged workers in `merge()`, upfront bounds & `try_reserve` checks, rollback on mid-batch error, and `record_payload` pre-reservation (preserving staged mode's intentional RAM-bound invariant per `src/sources/enrich.rs:1030`).
- **BUG-23** [**Fixed**] (`src/supplement.rs`): Atomic clone-and-swap on `staged_annuals` in `supplement::apply`.
- **BUG-24** [**Fixed**] (`src/workflow/cards.rs`): `cards::coverage()` inspects `RegisteredPack.part == Part::Light && !registered.audit`.
- **BUG-25** [**Fixed**] (`src/workflow/cards.rs`): Narrowed `cards::explain()` ticker filter to `r.part == Part::Deep4`.
- **BUG-26** [**Fixed**] (`src/decision.rs`): Recompute `run.coverage` and `run.near_misses` after `require_revised_filter4` demotes runs.
- **BUG-27** [**Fixed**] (`src/filter4/valuation.rs`): Require strictly positive intrinsic value (`> Decimal::ZERO`) before assigning a positive valuation lens.
- **BUG-28** [**Fixed**] (`src/filter4/comparisons.rs`): Two-pass `compare_alternatives` excluding declined/incomplete issuers from `comparables`, using checked arithmetic/indexing.
- **BUG-29** [**Fixed**] (`src/sources/market_capture.rs`, `src/qualification.rs`): Classify `rate_limited`/`provider_throttled` as `Throttled`, propagate parse failures to `MarketRequestStatus::ParseFailed` (`ProviderState::Error`), enforce `exact_price_row` for `TwelveData`, require `MarketPriceStatus::Observed` for `ProviderState::Success` (never splits alone), and avoid duplicate `"annual_report"` failures in `qualification.rs`.

### Batch 3 (`BUG-30` – `BUG-33`)
- **BUG-30** [**Fixed**] (`src/sources/reconcile.rs`): Partial debt concept summing, conflict/overflow reason preservation, and non-aborting legacy `fact_value` when `"val"` is absent.
- **BUG-31** [**Fixed**] (`src/sources/free.rs`): Short-circuit `collector.merge(price_evidence)?` before `collector.merge(macro_evidence)?`.
- **BUG-32** [**Fixed**] (`src/main.rs`): Allow `--request-budget 0` on non-equity rosters, record consistent `Failed` duplicate ticker states, remove $O(N^2)$ per-row full-roster re-verification and dead `attempted_symbols` branch.
- **BUG-33** [**Fixed**] (`src/sources/filing_cache.rs`): Composite `(source, dataset, subject)` key in `FilingCache`.

## Additional Hardening from 6-Agent Full-Codebase Sweep
- **Persistence & Store**: `MarketEvidenceStore` `read_only` guard across all mutating methods + check existing roster before `write_object` + safe `read_regular_object`/`hard_link`/temp cleanup; `Store` `gaps.dedup()` in `record_staged_failure`/`ValidatedFailure::new` and `StagingStore` `MAX_PAYLOADS` attribution cap.
- **Numeric & Filter 4**: Fixed `annual_conflict` reverse date direction (`src/filter4.rs`), `split_adjusted_dilution` preserving `start.period_end` (`src/numeric.rs`), per-window `continuing` scope (`src/filter4.rs`), non-financial NCAV missing-shares classification (`src/numeric.rs`), `latest_yield` skipping trailing `Observation::Missing` (`src/numeric.rs`), and `equivalent_class_basis` positivity check on first listing (`src/numeric.rs`).
- **Workflow, Research, CLI & Weekly**: Raw-text `<script>`/`<style>`/`<textarea>` closing-tag scan (`src/research.rs`), `captured_light_answer_hash` enforcing `can_reuse_pack` + `proxy_sources_match` (`src/workflow/cards.rs`), `derive_sec_snapshot` enforcing `AttemptState::Success` on `SecCompanyFacts` (`src/main.rs`), explicit `--previous` comparability validation (`src/main.rs`), `workflow::owner_text` `MAX_ANSWER_WORDS` enforcement (`src/workflow.rs`), and `weekly.rs` blank/control source rejection + truncation notices.
- **SEC/CompanyFacts & Market Providers**: Non-financial `/A` amendment skipping + resolved Item 4.02 check in `current_balance` (`src/sources/companyfacts/current.rs`), `share_basis.rs` supporting `sec_annuals` and cover-share dates, `documents.rs` iXBRL attribute/nested-tag/context fixes, `payout.rs`/`normalized.rs` multi-fact `cash_statement_rows`, `capital_equity.rs` first-row treasury stock negation, unified class-share symbol normalization (`BRK.B`/`BRK/B`/`BRK-B`), UTC RFC3339 date derivation (`alpaca.rs`, `price_history.rs`), `alpaca.rs` `received_pages == 0` and `"bars": null`, `fmp::price` rejecting `0` close, `twelve_data` ignoring `"ratio": null`, and `enrich.rs` extracting `sic_industry` after CIK validation.
