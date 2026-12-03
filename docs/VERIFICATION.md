# Release verification

The release uses Rust package `seven-filter-screener` v0.2.0 and the pinned `nightly-2026-12-02` toolchain. The acceptance harness runs the same command-line executable that an operator uses. Its companies, prices, filing text and research answers are invented. The acquisition transport was also probed separately over HTTPS with an intentionally invalid public placeholder.

## Evidence

| Check | Evidence |
| --- | --- |
| Valuation | Independent decimal oracles gave $23.0137626311 per share without growth and $24.9519812502 with growth. Applying the provisional 0.66 cap gives triggers of $15.1890833365 and $16.4683076251. A $15.25 quote exercises the growth-only path and requires Filter 6. |
| Share basis | A synthetic 2-for-1 split preserves the price-to-value ratio. Separate tests cover class claim multipliers and missing class metadata. |
| Research and owner | The workflow goes from Needs research to Ready using stored verified answers. A fabricated quote becomes Unknown. Owner context gates advancement. The owner decision is recorded. |
| Replay and audit | Linux network isolation covers screening and replay. The saved result remains byte-identical after later answer versions. Blind independent answers expose an intentionally incorrect rejection. A material filing event invalidates stale evidence. |
| Reconciliation | A mismatched SEC value blocks advancement. Supplemental REIT figures retain source, period, currency, location, quoted excerpt and original bytes. Tests exercise historical filing retrieval and accession-bound external reference checks. |
| Framework | The registry validator checks the exact 150 nonblank lines of the owner's supplied framework. Filing and owner answers, advisory text and run-level context retain distinct roles. |
| Live transport | The invalid placeholder produced an HTTP 401 from FMP. The stored failure recorded the status and discarded the body. The fixture check found no placeholder value in the failure record. |
| Credentials | The executable reads provider credentials at acquisition time. The delivered repository and fixture runs require no credentials. |

## Operational qualification still open

The software can generate a full-snapshot filing coverage report and check independently attested references. There is no measured whole-index result in this release. The 95% live filing extraction target, six field checks for each of ten distinct awkward issuers, and actual token receipts for ten external Claude sessions require a live snapshot and independent evidence. A synthetic report produces `live_filing_qualification_passed=false`. The policy defaults have been exercised on fixtures. Tuning from live audit results remains open.

State Street's SPY holdings download was inspected. Its workbook identified December 2, 2026 as the effective date. The FMP and FRED keys were saved to the owner's personal vault. The observed execution environment had neither variable bound during offline verification. A genuine contact user agent is still needed to run SEC acquisition. Use the [session handoff](HANDOFF.md) to continue.

## Tooling and scope

The project forbids unsafe code in its own crates. Transitive dependencies include unsafe code. Cargo Geiger produced a dependency inventory with warnings. Cargo Deny passed its source, ban and advisory checks on the earlier dependency set and returned license-policy failures. The project has no configured license allowlist or Cargo Vet audit store. These checks provide no third-party license or supply-chain certification. The verification scope does not include a full mutation campaign, real-market calibration or a live time-and-memory benchmark.

The Rust implementation review consulted `nasa-jpl-standards.md`, `latency-throughput-playbook.md`, `runtime-performance-architecture.md`, `zero-cost-abstractions.md` and `mechanical-empathy-toolchain.md`. The original slice-one evidence is preserved in `evidence/` and [SLICE_01_VERIFICATION.md](SLICE_01_VERIFICATION.md).

## Commands on the release source

| Command | Result |
| --- | --- |
| `cargo fmt --all -- --check` | Passed |
| `cargo check --locked --all-targets --all-features` | Passed |
| `cargo clippy --locked --lib --bins --all-features -- -D warnings` | Passed |
| `cargo test --locked --all-features` | Passed |
| `cargo nextest run --locked --all-features` | 84 passed, 0 skipped |
| `cargo doc --locked --no-deps` | Passed |
| `cargo hack check --feature-powerset --locked` | Passed |
| `cargo audit` against the downloaded RustSec database | 1,597 advisories checked against 168 locked dependencies. No vulnerability finding. |
| `cargo machete` | Passed |

Sol independently ran the full Python acceptance harness against the optimized Linux release after the transport and audit repairs and accepted the fixture workflow. The reviewed executable SHA-256 was `5e75c3847eca9769b565d9e8d34d5c4b20f1713c9859e07a58fe54803b801bb2`. The test invokes the real binary, verifies published run hashes, and checks an offline qualification report. To repeat it from the project root:

```sh
cargo build --release --locked
python3 -u tests/acceptance_cli.py target/release/screener
```
