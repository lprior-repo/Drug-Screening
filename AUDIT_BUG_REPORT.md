# Stock-Screenings TLA+ State Machine Audit & Bug Report

- **Target Repository**: `https://github.com/lprior-repo/Stock-Screenings` (`main` @ `15b2b22`)
- **Scope**: 72 Rust source files (59,113 LOC), SQLite-backed persistence (`rusqlite 0.41`)
- **Formal Verification**: 16 TLA+ state machines (32 TLC runs: 16 buggy counterexample models + 16 verified fixed explicit state machines)

## TLC Verification Matrix (All 16 Fixed State Machines)

| # | TLA+ Model | TLC Status | States Generated / Distinct |
|---|---|---|---|
| 1 | `DurableRequestControl` | 0 errors, 0 deadlocks | 4235 / 1127 |
| 2 | `F4Publication` | 0 errors, 0 deadlocks | 39 / 23 |
| 3 | `DecisionWorkflow` | 0 errors, 0 deadlocks | 52 / 36 |
| 4 | `Filter4GatesAndTiming` | 0 errors, 0 deadlocks | 53247 / 11263 |
| 5 | `ParallelWorkerPool` | 0 errors, 0 deadlocks | 36 / 24 |
| 6 | `RosterLifecycle` | 0 errors, 0 deadlocks | 361 / 81 |
| 7 | `SqliteSnapshotStore` | 0 errors, 0 deadlocks | 13 / 8 |
| 8 | `SqliteVersionedArchive` | 0 errors, 0 deadlocks | 17 / 10 |
| 9 | `CollectorAndRetry` | 0 errors, 0 deadlocks | 20 / 14 |
| 10 | `CardPackIngestAndRevision` | 0 errors, 0 deadlocks | 10 / 8 |
| 11 | `Filter4ValuationAndCohort` | 0 errors, 0 deadlocks | 162 / 108 |
| 12 | `SupplementAtomicApply` | 0 errors, 0 deadlocks | 14 / 10 |
| 13 | `MarketCaptureAndReconcile` | 0 errors, 0 deadlocks | 12 / 8 |
| 14 | `QualificationGate` | 0 errors, 0 deadlocks | 12 / 8 |
| 15 | `SecReconciliation` | 0 errors, 0 deadlocks | 48 / 32 |
| 16 | `RosterResumeAndDedup` | 0 errors, 0 deadlocks | 12 / 9 |

## Complete Bug Catalog (`BUG-01` – `BUG-33`)

### Batch 1 (`BUG-01` – `BUG-17`)
- **BUG-01** (`src/sources/transport.rs:757–777, 880–882`): Cross-process reservation lease leaked 120s on early return from `pacing.reserve()`.
- **BUG-02** (`src/market_evidence_store.rs:1572–1579`): `clear_cooldown` drops in-memory `active_reservations` without clearing SQLite `reservation_until`/`reservation_token`.
- **BUG-03** (`src/sources/transport.rs:757–778`, `src/market_evidence_store.rs:1594–1676`): Lease-expiry split-brain due to missing pre-HTTP lease fencing.
- **BUG-04** (`src/f4_publication.rs:164–177`): Non-atomic `ENOENT` window during legacy directory migration.
- **BUG-05** (`src/decision.rs:549–553`, `src/workflow/engine.rs:158–184`): Verified hard-stop `Rejected` masked as `DataIncomplete` by pending/failed reconciliation.
- **BUG-06** (`src/workflow/engine.rs:569`, `src/decision.rs:519–524`): Hardcoded `owner_filters: vec![]` + vacuous `.any()` bypasses `owner_decision_incomplete`.
- **BUG-07** (`src/workflow/engine.rs:107–109, 466–471`): `ctx.light_answer_hash` leaks from regular group into audit group.
- **BUG-08** (`src/filter4/decision.rs:349–376`): `Gate::Missing` masks later `Gate::Fail` as `DataIncomplete`; earlier `Gate::Review` leaks orphaned blocking `ReviewItem`s.
- **BUG-09** (`src/sources/parallel.rs:35–48, 72`): `workers == 0` or `provider.worker() == None` silently drops all jobs and returns `Ok(vec![])`.
- **BUG-10** (`src/sources/transport.rs:886–899`): `register_cooldown` unconditionally overwrites `self.cooldowns` (non-monotonic; overwrites permanent `None` cooldown).
- **BUG-11** (`src/sources/request_pacing.rs:55–89`, `src/market_evidence_store.rs:1594–1645`): Non-FIFO thundering-herd starvation (512 cap) and unbounded `loop` in `reserve_request`.
- **BUG-12** (`src/sources/price_history.rs:104–149`): `PriceHistory.complete` ignores failed `PriceWindow::Daily(_)` fetches and records no gap.
- **BUG-13** (`src/sources/parallel.rs:49–64`): Failing `collect()` mutates caller's `Collector` non-deterministically with partial in-flight evidence.
- **BUG-14** (`src/filter4/timing.rs:42–51, 67–71`): Prior `WatchTrend` from `TimingState::Unverified` pollutes `previous`, latching `stabilization_required`.
- **BUG-15** (`src/f4_publication.rs:89–98, 115–121`): Leaked partial `gen-*` directories on failure + dangling symlink breaks `Publication::lock()`.
- **BUG-16** (`src/sources/collect.rs:67–158`): `max_attempts > 3` burns 3 live HTTP calls before failing with `Error::Invalid`.
- **BUG-17** (`src/market_evidence_store.rs:1746–1763`): `roster_status_from_states(&[])` vacuously returns `RosterStatus::Complete`.

### Batch 2 (`BUG-18` – `BUG-29`)
- **BUG-18** (`src/calendar.rs:8`, `src/qualification.rs:192`): Broken `include_str!` paths (`../data-sources/xnys-sessions.txt`, `../docs/FRAMEWORK.txt`) after commits `6ca0828` and `a76de53`.
- **BUG-19** (`src/store.rs:2579–2627, 836`): Non-atomic SQLite v3 migration commits `PRAGMA user_version = 3` before `ensure_projection_migration` backfills projections, breaking concurrent/post-crash `open_read_only::verify_manifest`.
- **BUG-20** (`src/store.rs:50–136, 2579–2591`, `src/archive.rs:26–38, 103–105`): `PRAGMA foreign_keys = ON` is never enabled on SQLite connections, and `current_artifacts` lacks a foreign key to `artifacts`.
- **BUG-21** (`src/archive.rs:381–423, 426–446`): `select_current` and `select_current_version` omit the `if self.read_only` guard; `Archive::current()` runs two non-transactional queries instead of a single JOIN.
- **BUG-22** (`src/sources/collect.rs:253–272, 401–438`): `Collector::merge()` partially mutates `self` on mid-batch error (orphan payloads without `FetchAttempt`), omits `MAX_GAPS`, ignores staged payloads in `other`, and staged mode loses `payload(idx1)` after a 2nd fetch.
- **BUG-23** (`src/supplement.rs:54–108`): `supplement::apply` mutates `issuer.annuals` in place before validating later facts or staging the payload.
- **BUG-24** (`src/workflow/cards.rs:1105–1109, 934–948`): `cards::coverage()` filters `key.ends_with("/research/light")`, always reporting `0` light tokens for current-engine runs.
- **BUG-25** (`src/workflow/cards.rs:1055–1064, 266–269`): `cards::explain()` filters all `stage == "deep"` answers by `security_ticker`, silently dropping `Deep12`, `Deep3`, `Deep5`, and `Deep6`.
- **BUG-26** (`src/decision.rs:1354–1443`): `require_revised_filter4` demotes `ReadyForDecision -> DeepReview` without recomputing `run.coverage` or `run.near_misses`.
- **BUG-27** (`src/filter4/valuation.rs:166–177`): `standard_value` pairs `intrinsic_value_per_share = None` with a positive valuation lens label when winning candidate value `<= 0`.
- **BUG-28** (`src/filter4/comparisons.rs:291–350`): `compare_alternatives` builds `comparables` cohort before resolving `alternatives` review, leaving declined (`AnchorFailed`) and incomplete (`ReviewRequired`) issuers inside `comparables`.
- **BUG-29** (`src/sources/market_capture.rs:649–669, 1237–1261`, `src/qualification.rs:434–480, 516–540`): First HTTP `429` misclassified as `Failed`/`Error` instead of `Throttled`; `ParseFailed` unreachable; wrong close date still yields `ProviderState::Success`; `qualification.rs` drops `ExtractionFailure` entries when `Ok(pack)` fails `group_source_evidence_acceptable`.

### Batch 3 (`BUG-30` – `BUG-33`)
- **BUG-30** (`src/sources/reconcile.rs:210–219, 237–238, 303–320, 421–422`): `sum_concepts` for `totalDebt` returns `None` if *any* of the 3 debt XBRL concepts is absent, discards conflict reasons (`filing_reason = None`), and legacy `fact_value` early-returns `(None, false)` on any row missing `"val"`.
- **BUG-31** (`src/sources/free.rs:188–191`): Concurrent `capture_live_inputs` evaluates `macro_data`'s `collector.merge` even after `prices`'s `merge` fails; combined with `BUG-22`, partial collector mutations break `record_staged_failure`'s attribution graph validation.
- **BUG-32** (`src/main.rs:789, 816–883, 918`): Duplicate ticker in a market-evidence roster gets `RosterRowState::Blocked` on row 2 when row 1 fails with `Err` (`RosterRowState::Failed`), resume only seeds `Captured` rows into `receipt_by_symbol`, and all-non-equity rosters reject `--request-budget 0`.
- **BUG-33** (`src/sources/filing_cache.rs:59–70`): `FilingCache::index` keys only by `receipt.source` (URL) while `find()` filters by `(dataset, subject)`, silently clobbering entries when the same filing URL is referenced under multiple datasets or co-registrant/successor subjects.
