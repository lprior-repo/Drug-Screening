# Stock-Screenings TLA+ State Machine Audit & Bug Report

- **Target Repository**: `https://github.com/lprior-repo/Stock-Screenings` (`main` @ `15b2b22`)
- **Scope**: 72 Rust source files, SQLite-backed persistence (`rusqlite 0.41`)
- **Formal Verification**: 16 TLA+ state machines (32 SANY + TLC checks: 16 buggy counterexample models + 16 verified fixed explicit state machines; all 16 fixed specs check `TypeOK`, `SPECIFICATION Spec`, safety invariants, and deadlock freedom)
- **Rust Verification**: `cargo clippy --lib --bins -- -D warnings` (0 warnings) and `cargo test` (391 passed, 0 failed)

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

Status legend:
- **Fixed**: Implemented in Rust on this branch and verified by `cargo clippy` + `cargo test`.
- **Reclassified / Adjusted**: Verified against existing integration/unit tests; adjusted to preserve intentional domain contracts.
- **Tracked (TLA+ design-modeled)**: Modeled in `tla/fixed/` as target design; deferred for a dedicated follow-up Rust refactor.

### Batch 1 (`BUG-01` – `BUG-17`)
- **BUG-01** [**Fixed**] (`src/sources/transport.rs`): Cross-process reservation lease leaked 120s on early return or error from `pacing.reserve()`. Fixed by releasing `durable_control` reservation on `Ok(Some(_))` and `Err(_)`.
- **BUG-02** [**Fixed**] (`src/market_evidence_store.rs`): `clear_cooldown` dropped in-memory `active_reservations` without clearing SQLite `reservation_until`/`reservation_token`. Fixed by clearing both columns in SQLite.
- **BUG-03** [**Tracked**] (`src/sources/transport.rs`, `src/market_evidence_store.rs`): Pre-HTTP lease fencing on lease expiry during long pacing wait. Modeled in `DurableRequestControl.tla`; deferred to follow-up refactor.
- **BUG-04** [**Tracked**] (`src/f4_publication.rs:164–177`): Non-atomic `ENOENT` window during legacy directory migration (`rename` to `.legacy` then `rename` alias). Modeled in `F4Publication.tla`; deferred (requires platform-specific `renameat2(RENAME_EXCHANGE)` or copy-in-place).
- **BUG-05** [**Reclassified**] (`src/decision.rs:549–553`): Initial audit flagged `DataIncomplete` masking `Rejected` on reconciliation failure, but `tests/decision.rs:233–260` (`current_decision_keeps_all_simultaneous_blockers`) establishes that `DataIncomplete` intentionally takes precedence when financial data is unreconciled while surfacing hard-stop failures in `reasons`. Preserved domain contract and aligned `DecisionWorkflow.tla`.
- **BUG-06** [**Tracked**] (`src/workflow/engine.rs:570`, `src/decision.rs:519–524`): Hardcoded `owner_filters: vec![]` + vacuous `.any()` bypasses `owner_decision_incomplete`. Modeled in `DecisionWorkflow.tla`; deferred to owner-filter wiring PR.
- **BUG-07** [**Fixed / Adjusted**] (`src/workflow/engine.rs:467–472`): `ctx.light_answer_hash` was never updated if the audit group submitted its own `Part::Light`, while blind deep audits (`tests/acceptance.rs:776–792`) intentionally inherit the regular `light_answer_hash`. Fixed to update `ctx.light_answer_hash` whenever the current group contains a `Part::Light` while preserving fallback inheritance for blind deep audits.
- **BUG-08** [**Fixed**] (`src/filter4/decision.rs:349–384`): Three-pass gate precedence (`Fail`/declined `Review` -> `ValueTrap` > `Missing` -> `DataIncomplete` > `Review` holds), eliminating orphan blocking `ReviewItem`s.
- **BUG-09** [**Fixed**] (`src/sources/parallel.rs:27–39`): Reject `workers == 0` and zero live `provider.worker()` instances with `Error::Invalid` instead of silently dropping all jobs.
- **BUG-10** [**Fixed**] (`src/sources/transport.rs:911–918`): Monotonic `register_cooldown` merge never shortens an existing deadline or downgrades an indefinite (`None`) cooldown.
- **BUG-11** [**Tracked**] (`src/sources/request_pacing.rs`, `src/market_evidence_store.rs`): Non-FIFO thundering-herd pacing retry (512 cap) and unbounded wait loop in `reserve_request`. Modeled in `DurableRequestControl.tla`; deferred to pacing refactor.
- **BUG-12** [**Tracked**] (`src/sources/price_history.rs:104–149`): `PriceHistory.complete` ignores failed `PriceWindow::Daily(_)` fetches. Deferred to follow-up PR.
- **BUG-13** [**Fixed**] (`src/sources/parallel.rs:58–83`): Buffer worker evidence until all workers succeed before merging into caller's `Collector` in deterministic job order.
- **BUG-14** [**Fixed**] (`src/filter4/timing.rs:49`): Exclude `TimingState::Unverified` from prior trend latch (`Weak | WaitForStabilization` only).
- **BUG-15** [**Fixed**] (`src/f4_publication.rs:113–129`): Remove partial `gen-*` generation directories if writing, syncing, or selecting fails during `publish()`.
- **BUG-16** [**Fixed**] (`src/sources/collect.rs:65–67`): Validate `max_attempts` in `1..=3` upfront before issuing any HTTP requests.
- **BUG-17** [**Fixed**] (`src/market_evidence_store.rs:1747–1749`): `roster_status_from_states(&[])` now returns `RosterStatus::Incomplete` instead of vacuously returning `Complete`.

### Batch 2 (`BUG-18` – `BUG-29`)
- **BUG-18** [**Fixed**] (`data-sources/xnys-sessions.txt`, `data-sources/xnys-closed-weekdays.txt`, `docs/FRAMEWORK.txt`, `fixtures/synthetic/`, `evidence/replay-a.json`): Restored compile-time `include_str!` assets and integration test fixtures deleted in commits `3d7c9db`, `6ca0828`, `a76de53`, and `4768d33` so `cargo check` and all 391 tests pass cleanly.
- **BUG-19** [**Fixed**] (`src/store.rs:135, 2589–2636, 2891–2935`): Removed premature `PRAGMA user_version = 3` from `SCHEMA`; wrapped full projection backfill + `store_migrations(3)` + `PRAGMA user_version = 3` inside a single atomic `Immediate` transaction.
- **BUG-20** [**Fixed**] (`src/store.rs:2580`, `src/archive.rs:37, 104`): Enabled `PRAGMA foreign_keys = ON` on writer connections and added composite `FOREIGN KEY(kind, artifact_key, version)` on `current_artifacts` referencing `artifacts`.
- **BUG-21** [**Fixed**] (`src/archive.rs:385–450`): Added `if self.read_only` guards to `select_current` and `select_current_version`, and replaced the two-query `Archive::current()` with a single `JOIN`.
- **BUG-22** [**Fixed / Adjusted**] (`src/sources/collect.rs:256–319`): Added upfront `MAX_GAPS`, `MAX_PAYLOADS`, `max_bytes`, disk-staged worker rejection, and `try_reserve` checks to `Collector::merge()`. Note: staged mode retaining only `self.current` in memory (`collector.payload(0).is_err()` after a 2nd fetch) is an intentional memory-bound invariant enforced by `src/sources/enrich.rs:1030`, so `CollectorAndRetry.tla` was aligned accordingly.
- **BUG-23** [**Fixed**] (`src/supplement.rs:53, 84, 108–109`): Atomic clone-and-swap on `staged_annuals` in `supplement::apply` so `issuer.annuals` is only mutated after all facts validate and `stage.put_payload` succeeds.
- **BUG-24** [**Fixed**] (`src/workflow/cards.rs:1107–1110`): `cards::coverage()` inspects `RegisteredPack.part == Part::Light && !registered.audit` instead of suffix-matching `/research/light`.
- **BUG-25** [**Fixed**] (`src/workflow/cards.rs:1056`): Narrowed `cards::explain()` `security_ticker` filter to `r.part == Part::Deep4` so `Deep12`, `Deep3`, `Deep5`, and `Deep6` answers are preserved.
- **BUG-26** [**Fixed**] (`src/decision.rs:1444–1445`): Recompute `run.coverage` and `run.near_misses` after `require_revised_filter4` demotes runs.
- **BUG-27** [**Fixed**] (`src/filter4/valuation.rs:167–176`): Require strictly positive intrinsic value (`> Decimal::ZERO`) before assigning a positive valuation lens label.
- **BUG-28** [**Fixed**] (`src/filter4/comparisons.rs:291–363`): Two-pass `compare_alternatives` resolves alternatives holds before constructing the `comparables` cohort strictly from `F4Status::Pass` issuers, using safe checked indexing/arithmetic.
- **BUG-29** [**Fixed**] (`src/sources/market_capture.rs:576–605, 663–666, 786–986`, `src/qualification.rs:443–469`): Classify `rate_limited` as `MarketRequestStatus::Throttled`, propagate provider parse failures to `MarketRequestStatus::ParseFailed` (yielding `ProviderState::Error`), enforce `exact_price_row(..., as_of)` for `TwelveData`, and emit a single `annual_report` `ExtractionFailure` when `Ok(pack)` fails `group_source_evidence_acceptable`.

### Batch 3 (`BUG-30` – `BUG-33`)
- **BUG-30** [**Fixed**] (`src/sources/reconcile.rs:237–238, 303–327, 428–430`): `sum_concepts` sums available debt concepts instead of returning `None` if any concept is absent, preserves conflict/overflow reasons, and legacy `fact_value` skips rows lacking `"val"` instead of aborting early.
- **BUG-31** [**Fixed**] (`src/sources/free.rs:188–192`): Short-circuit on `collector.merge(price_evidence)?` before attempting `collector.merge(macro_evidence)?`.
- **BUG-32** [**Fixed**] (`src/main.rs:789, 816–827, 865, 921–937`): Allow `--request-budget 0` when `maximum_requests == 0` (all-non-equity rosters) and record `RosterRowState::Failed` in `receipt_by_symbol` so duplicate tickers receive consistent states.
- **BUG-33** [**Fixed**] (`src/sources/filing_cache.rs:15, 31, 60–90, 138`): Key `FilingCache` by composite `(source, dataset, subject)` so shared filing URLs across datasets or subjects never clobber each other.
