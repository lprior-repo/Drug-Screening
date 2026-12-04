# Implementation audit ledger

This ledger maps the pinned product requirements to implementation and test evidence. It tracks software behavior separately from live-data and human-review requirements. The seven-filter definitions remain in `docs/FRAMEWORK.txt`; this ledger does not amend them.

## Requirement and implementation map

| Requirement | Spec | Implementation / evidence | Status |
|---|---|---|---|
| Preserve the investment strategy, evidence roles, and independent human judgment | `BUILD_SPEC.md` 5–37, 21–38; `HANDOFF.md` 9–15 | `docs/FRAMEWORK.txt` is unchanged; answer ingestion and owner-decision paths remain distinct in `src/research.rs`, `src/decision.rs`; `.2.0`, `.2.1`, `.2.2`, and `.2.3` have versioned replay routes in `src/workflow.rs` | Version routes are in progress; verify with historical replays |
| Deterministic acquisition, snapshot provenance, source reconciliation, bounded limits, and replay | `BUILD_SPEC.md` 39–91, 330–356 | `src/archive.rs`, `src/store.rs`, `src/sources/`, `src/workflow.rs`; source, archive, store, and replay tests | Implemented; final offline checks pending |
| Correct financial formulas, missing-data behavior, sector lenses, and dated market context | `BUILD_SPEC.md` 93–179 | `src/numeric.rs`, `src/decision.rs`; numeric, sector, and decision regressions | Numeric fixes cover median-before-bound, reported versus credited CAGR, anchor Missing/NA, and signed earnings yield; final full suite pending |
| Use current computed facts and source-specific question bindings for deep research | `BUILD_SPEC.md` 180–253, 246–252 | `src/workflow/engine.rs`, `src/research.rs`, `src/workflow/cards.rs`, `schemas/research-answer.schema.json`; research and workflow tests | Current implementation update in progress; legacy replay path retained |
| Keep recall, near-miss, seeded-audit, and evidence gaps honest | `BUILD_SPEC.md` 254–275 | `src/decision.rs`; decision regressions for light Filter 3 failures, simultaneous blockers, strict near-miss boundaries, summary labels, and signed earnings-yield median | Current-output corrections implemented locally; acceptance pending |
| Qualification binds an attested reference to the exact filing and requires reconciliation consistency | `BUILD_SPEC.md` 66–91, 357–375 | `src/qualification.rs`; tests require exact indexed primary-document URL and reject per-field `Mismatch` even when both amounts fall within the human-reference tolerance | Implemented locally; focused tests pending |
| Qualification independently sanity-checks universe issuer count | `BUILD_SPEC.md` 39–64, 66–91 | `src/qualification.rs`; historical snapshots must have at least 500 distinct CIK-resolved issuer identities as well as the stored complete flag | Implemented locally; this floor is only a plausibility gate, not proof that the exact roster is complete; focused tests pending |
| Failed supplied facts input is retained as a staged acquisition failure | `BUILD_SPEC.md` 39–64, 66–91 | `src/main.rs` refresh path and `tests/acceptance_cli.py`; failed input now writes a local failure attempt/gap while preserving prior staged receipts, with no snapshot publication | Implemented locally; CLI regression and acceptance pending |
| Keep all seven filter definitions, targets, and evidence standards unchanged | `FRAMEWORK.txt` 14–214; `BUILD_SPEC.md` 21–38, 180–252 | `docs/FRAMEWORK.txt`, `policy.toml`, registry; no framework edits in this work | Preserved |

## Remaining non-code conditions

- The last recorded FMP constituents retry on Dec. 4 returned HTTP 402. No annual-history or prices endpoint was probed that day. This status does not establish the account-level cause; the frozen recovery snapshot has no usable fresh FMP financial feed, so current feed-versus-filing comparison remains blocked.
- Human reference status is 0/10 signed entries. The tracked worksheet is intentionally blank and non-importable until completed; this audit does not supply expected values or attestations.
- The Dec. 3 frozen recovery snapshot measured 402/504 holdings with all required filing groups extracted (79.76% by holding) and 2,366/2,520 groups (93.89% by group). The 95% per-member target was not met. This is filing extraction coverage only, not a validated research-answer rate.
- The external research-session evidence, owner answers, and final independent audit decision remain separate handoff requirements. Software completion cannot manufacture those records.
- Historical qualification and live qualification remain separate. Any new capture or current qualification result must be recorded without replacing earlier snapshots or evidence.

## Verification receipts

This section will be completed with exact commit, toolchain, test, lint, acceptance, and replay results after all isolated worker changes are integrated and the final candidate has been built once. No provider requests are part of this verification.
