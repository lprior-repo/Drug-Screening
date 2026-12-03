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

## Live qualification on December 3, 2026

The screener captured State Street’s December 2 SPY holdings on December 3. The sponsor workbook had 504 distinct positions. All rows, including the U.S. dollar cash position (`-`) and the Hologic contra position (`2602335D`), were retained. Both credential bindings were present. SEC submissions, an annual report, a proxy and both FRED series returned HTTP 200 in the preflight. FMP returned HTTP 200 for a one-year statement request, HTTP 402 for the constituent list and an 11-year statement request, and later HTTP 429 for profiles.

The first refresh was stopped after FMP throttled profile collection. The completed refresh used the SEC ticker directory to identify issuers while the FMP cooldown was active. Its `membership_complete` flag is **false**. These figures describe the dated sponsor holdings. Full-index membership remains unverified. [State Street SPY workbook](https://www.ssga.com/library-content/products/fund-data/etfs/us/holdings-daily-us-en-spy.xlsx) · [SEC ticker directory](https://www.sec.gov/files/company_tickers.json)

| Measured check | Result |
| --- | --- |
| Sponsor positions / distinct SEC issuers | 504 positions, 499 distinct verified CIKs |
| SEC annual report downloaded | 494/504 positions |
| SEC proxy downloaded | 490/504 positions |
| All required filing groups extracted | **200/504 (39.7%)** against a 95% target |
| Filing groups extracted | 1,718/2,520 (68.2%) |
| Run status | 504 data_incomplete |
| Seeded rejection audit | 0 eligible entries |
| Overall live filing qualification | **false** |

The completed snapshot had zero closing prices and zero issuers with seven years of annual statements. FMP returned 15 HTTP 429 responses during this refresh. The cooldown recorded the skipped requests across constituents, profiles, statements, prices and splits. Both FRED series were captured, with one missing monthly CPI observation and nine missing yield observations. EDGAR returned 499 Company Facts and 499 submissions payloads. Five submissions exceeded the 5,000-row parser limit, and 52 issuer records lacked verified five-year filing histories. The full snapshot retains 5,127 named acquisition gaps.

A position passes extraction when the screener assembles every filing-backed group with the required annual or proxy excerpts. The per-position file lists document receipt, each group outcome, screen status and acquisition gap codes. [Filing coverage by holding](../evidence/live-2026-12-02/filing-coverage.csv)

Two invocations of `run` on the same snapshot produced the same run ID. With the network namespace isolated using `unshare -Urn`, `replay --run` reproduced the exported result byte for byte. `coverage`, `audit` and `qualify` ran in the same isolated mode. Zero human-attested field checks and zero Claude usage receipts were supplied. The raw payloads and run store stayed on the acquisition machine. The SEC contact was used only for EDGAR requests.

| Reproduction record | SHA-256 |
| --- | --- |
| Sponsor workbook | `af15c6611b717f68547129a760c21454a2c5d61b1cb30906d8cc01cf65453a9c` |
| Normalized `ticker,name,as_of` CSV | `676787b42910b6a3bb98af0285f76778057183583d7e493e8ec3f93e1ba439a4` |
| Live acquisition binary | `b451e09a926b63e1f0c826af1e15f0007f37e5ac887a1bcffc412a1d299795cd` |
| Final release used for screen, replay and qualification | `183de910b45e6c9eda0eab6830e4c7edf81588da8a234b10a36a3ac9ed0ae01f` |
| Snapshot | `e49014ce480d74f8b0b2a7838631f5f95be30fbac4041aca2a793a370699ceab` |
| Run | `97e4c88ae166b9cce2e03c1d1e3639e783a482299dfe4bf205c4d83f2630f4a5` |
| Export and replay | `ad103b5ed6eb0f729ceb1b690a674402c171ea680e8d5d2b3d0f55ebe328805d` |

Luna implemented the qualification fixes. Sol independently reviewed them and passed the Linux acceptance harness on the final release. The pinned toolchain passed formatting, all-target checks, strict library/binary Clippy and all 91 Rust tests. The capture and final release used the same fully dated holdings and provider cooldown behavior.

### Evidence still needed

| Check | Evidence to supply |
| --- | --- |
| Ten independent filing reconciliations | A human reviewer reads the exact annual filing for each of ten distinct issuers and records revenue, operating income, net income, diluted weighted-average shares, debt and cash. Record units, period end, accession, SEC document URL, attester and the matching stored SEC Company Facts payload hash. Run `qualify --references FILE` on that snapshot to compare all 60 values. |
| Issuer selection | Cover one bank, insurer, equity REIT, cyclical, recent spinoff, serial acquirer, negative-equity company, dual-class issuer, non-calendar-year issuer and plain industrial. Keep the reasons for these classifications with the private references. |
| Ten Claude light cards | Complete ten external sessions with real filing packs. Retain the original input/output token receipts, ingest the answers and check the run’s recorded usage against the receipts. |
| Rejection audit | Once there are research-backed rejections, run the seeded audit, have the independent sessions answer the blind deep packs, ingest their answers and rerun. Evaluate disagreements before tuning thresholds. |
| Owner judgment | The owner supplies company-specific answers, including circle of competence and variant perception, and the run-level cycle assessment. A finalist also needs the owner’s recorded decision. |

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
