# Verification — snapshot slice 1

Date: December 3, 2026. Scope: source acquisition, immutable publication, inspection and offline snapshot replay. This is an implemented and tested development increment. Whole-index financial screening, live-feed qualification, and the complete assurance gate remain pending.

## Executed checks

| Check | Observed outcome | Evidence |
| --- | --- | --- |
| Pinned compiler | rustc 1.102.0-nightly (852931e6d), toolchain nightly-2026-12-02 | evidence/toolchain.txt |
| Formatting | Passed | evidence/fmt.txt |
| All targets / all features compile | Passed | evidence/check.txt |
| Strict source Clippy | Passed, warnings denied and all listed safety lints enabled | evidence/clippy.txt |
| Test compilation | Passed | evidence/test-compile.txt |
| Full test execution | 43 passed, 0 failed, 0 ignored | evidence/tests.txt |
| Documentation build | Passed | evidence/docs.txt |
| Runnable binary build | Passed | evidence/build.txt |
| Dependency audit | 0 vulnerabilities, no warnings, 146 locked packages | evidence/dependency-audit.json |
| Forbidden source / float scan | No matches (rg exit 1); compiler lints are the primary enforcement | evidence/forbidden-source-scan.txt |
| Offline replay | Passed inside a new user/network namespace using unshare -Urn | evidence/replay-a-receipt.txt |
| Replay equality | cmp exited 0; both outputs have the same SHA-256 | evidence/replay-hashes.txt |
| Output limits | Demo summary 22 lines; SHORT explanation 51 lines | evidence/demo-refresh.txt, evidence/explain-short.txt |

The 43 tests are 18 source/parser tests, 18 storage/integrity tests, 5 CLI integration tests and 2 policy tests. This is not a measured coverage percentage.

## Actual replay identity

```text
51d8974a3de46e663c4c0df6eb2ea4c7865d9c22beecf4cdcf9d86f19ee704bb
```

The synthetic fixture produced four securities across three issuers, four prices, 28 raw-payload attributions and 50 named gaps. Three securities have at least ten raw annual observations. Calculation-qualified members, light cards and completed deep questionnaires are all zero in this slice. These counts are fixture evidence, not S&P 500 market results.

The network-isolated command was:

```sh
unshare -Urn target/debug/screener --store data/demo replay \
  --snapshot 51d8974a3de46e663c4c0df6eb2ea4c7865d9c22beecf4cdcf9d86f19ee704bb \
  --output evidence/replay-a.json
```

A second ordinary replay wrote evidence/replay-b.json. Both hashes equal the snapshot ID. Before using a network namespace, an attempted strace fault-injection check was denied by the environment's ptrace restriction; its failure output is retained in evidence/replay-a-stderr.txt. That attempt is not counted as a successful test. The subsequent namespace replay succeeded.

## Reproducible gate commands

```sh
cargo fmt --all -- --check
cargo -Zallow-features=portable_simd,try_blocks check --locked --workspace --all-targets --all-features
cargo -Zallow-features=portable_simd,try_blocks clippy --locked --workspace --lib --bins --examples --all-features -- -D warnings -D unsafe_code -D clippy::unwrap_used -D clippy::expect_used -D clippy::panic -D clippy::panic_in_result_fn -D clippy::todo -D clippy::unimplemented -D clippy::dbg_macro -D clippy::indexing_slicing -D clippy::string_slice -D clippy::get_unwrap -D clippy::arithmetic_side_effects -D clippy::as_conversions -D clippy::let_underscore_must_use -D clippy::await_holding_lock
cargo test --locked --workspace --all-features --no-run
cargo test --locked --workspace --all-features
cargo doc --locked --workspace --all-features --no-deps
cargo build --locked
cargo audit --json
```

The first clean nightly allowlist check exposed a proc-macro2 feature-probe mismatch: the build script's compiler probe had not inherited Cargo's allowlist. The repository build configuration now supplies the same allowlist through rustflags so probes and ordinary compiler invocations use the same restrictions. The final check passes without adding an unstable feature or lint exception. The initial failure is retained in evidence/check-initial-probe-failure.txt.

The initial SQLite dependency audit found [RUSTSEC-2026-0459](https://rustsec.org/advisories/RUSTSEC-2026-0459.html). The lockfile was upgraded to rusqlite 0.41.1 and libsqlite3-sys 0.39.1, then compilation, strict linting, tests and audit were repeated successfully. No advisory was ignored.

## Assurance limits and unavailable gates

The following required broader Holzmann tools were invoked but are not installed: cargo-nextest, cargo-deny, cargo-vet, cargo-geiger, cargo-machete, cargo-hack and cargo-mutants. Exact command errors are in evidence/unavailable-gates.txt. Cargo test supplies the executed test results; it does not substitute for mutation testing, dependency vetting or the other missing obligations. Full Holzmann acceptance is therefore still unqualified.

No formal verifier, crash/power-loss fault-injection campaign, measured allocation budget, latency/throughput benchmark or release provenance/SBOM qualification was performed. No fastest-implementation, performance improvement, formal-proof, or production-readiness claim is made.

Power-of-Ten evidence for modified first-party source: unsafe is forbidden at compile time; panic/unchecked arithmetic/indexing/ignored-result lints pass; collection/payload/retry bounds are explicit; publication uses typed validation/capability boundaries; warnings and formatting gates pass. Dynamic allocation exists in this bounded batch tool; it is not claimed to satisfy a mission-critical zero-allocation-after-initialization interpretation. Dependency internals are outside the first-party unsafe prohibition and are not formally verified.

## Functional qualification still pending

- No FMP Premium account or FRED API key was exercised; live endpoint entitlement and full-index data coverage remain unverified.
- A dated ETF cross-check and financial reconciliation are required before live membership/data qualification.
- The 512 MiB raw-payload aggregate limit can block whole-index annual/proxy HTML capture. Streaming to a staging store is the next source-storage increment.
- Numeric normalization, valuation lenses, sector values, triggers, investment statuses and ranking belong to the next numeric slices.
- The original seven-filter source document is not present here. Question-registry completeness cannot be established from the build spec alone.
- The supplied rust-contract skill references go-skill/references/proof-schemas.md. That canonical schema was not supplied and was not found in the available files. The seven Markdown contract artifacts are present; exact proof-seed/v1 and traceability JSONL artifacts remain pending the schema. No substitute schema or completed proof is claimed.

## Applied references

Holzmann: references/nasa-jpl-standards.md; references/runtime-performance-architecture.md; references/latency-throughput-playbook.md; references/zero-cost-abstractions.md.

Rust Contract: uploaded SKILL.md; domain-model-template.md; type-contract-checklist.md; workflow-hazard-template.md; proof-seed-guide.md.

The code and full verification evidence are included in the source archive.
