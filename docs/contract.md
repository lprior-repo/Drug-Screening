# Contract — S1: acquire → validate → publish → replay

> Historical slice-one design supplied with the starting archive. See the current [operator guide](../README.md) and [delivery plan](SLICES.md).

## Goal

Produce a usable Rust snapshot command path with no AI/model dependency. Preserve every member that the membership inputs identify, retain exact evidence and gaps, publish atomically, and replay verified bytes offline.

## Input authority

`BUILD_SPEC.md` is the supplied implementation contract. Its default policy choices are authorized by the Open items table. The uploaded rust-contract main and its four templates guide this domain model. Holzmann references used: `references/nasa-jpl-standards.md`, `references/runtime-performance-architecture.md`, `references/latency-throughput-playbook.md`, `references/zero-cost-abstractions.md`.

## Accepted scope

Provider/fixture ingestion; issuer/security model; provenance; immutable snapshots; SQLite publication index; explicit gaps; bounded inspection/export/replay. Live-account entitlement and whole-index coverage require an actual account and verified membership inputs. This slice does not claim milestone 1's live acceptance before that check.

## Explicitly pending

Deterministic valuation/status/ranking (S2); registry/cards/ingest (S3); deep gates and final decision workflow (S4); audit/reconciliation (S5); whole-index reconciliation/extraction qualification (S6). No investment rule is approximated to fill a missing slice.

## Contract handoff

Domain artifacts specify states and hazards, not verifier artifacts or final proof obligations. `go-skill/references/proof-schemas.md` was referenced by the uploaded skill but not supplied with its first attachment set. Exact `proof-seed/v1` and traceability serialization remain pending that canonical schema. Never claim formal proof completion or invent its field layout.
