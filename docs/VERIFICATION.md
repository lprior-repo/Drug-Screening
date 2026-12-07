# Release verification

The current release candidate uses Rust package `seven-filter-screener` v0.2.4 and the pinned `nightly-2026-12-02` toolchain. Earlier versioned reports and replay receipts remain historical. The acceptance harness runs the same command-line executable that an operator uses. Its companies, prices, filing text and research answers are invented. The acquisition transport was also probed separately over HTTPS with an intentionally invalid public placeholder.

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
| Initial qualification before extraction repairs | 200/504 positions; 1,718/2,520 groups |
| Historical qualification at that release stage: all five groups extracted | **383/504 (76.0%)** against a 95% target |
| Final filing groups extracted | 2,324/2,520 (92.2%) |
| Run status | 504 data_incomplete |
| Seeded rejection audit | 0 eligible entries |
| Overall live filing qualification | **false** |

The qualification at this earlier capture stage used the same completed snapshot as its initial report. It attributed failures to each filing source independently while keeping a group pass conditional on canonical assembly of all required sources. Per-source extraction was 1,938/2,016 annual-report groups, 1,374/1,512 proxy groups, and 0/504 optional web sources. The remaining document failures were 74 annual source-or-section-missing, four annual extraction-limit, and 138 proxy source-or-section-missing outcomes. Compared with the initial qualification, 608 group outcomes changed from fail to pass and two changed from pass to fail. An independent offline check confirmed that the two reversals contained only encoded-whitespace lines where body text was required; they are no longer counted as extracted sections. The extractor now decodes common SEC HTML entities and can leave a table-of-contents lockout at a relevant heading followed by a prose line, while still skipping fragment-linked TOC entries and rejecting page-number dot leaders as the prose signal.

The completed snapshot had zero closing prices and zero issuers with seven years of annual statements. FMP returned 15 HTTP 429 responses during this refresh. The cooldown recorded the skipped requests across constituents, profiles, statements, prices and splits. Both FRED series were captured, with one missing monthly CPI observation and nine missing yield observations. EDGAR returned 499 Company Facts and 499 submissions payloads. Five submissions exceeded the 5,000-row parser limit, and 52 issuer records lacked verified five-year filing histories. The full snapshot retains 5,127 named acquisition gaps. Full-index membership remains unverified, all 504 companies remain `data_incomplete`, and the seeded rejection audit has no eligible entries. The original private pilot cohort yielded eight usable final-release packs out of ten; AFL and AIZ exceeded the conservative byte ceiling. Two other eligible light packs were generated under the same cap, leaving ten distinct usable private packs total. These are local pack artifacts, not external usage receipts. No external Claude usage receipts or independent filing attestations were supplied.

### Follow-up archived-body extraction candidate

A subsequent parser candidate was qualified against the same immutable snapshot and denominator. It recovered 13 additional deep Filter 6 groups with no pass-to-fail transitions: ACN, AEE, AMAT, DOC, EXPE, J, MSCI, OKE, PCG, PYPL, RDDT, VEEV and VRSN. The result is 2,337/2,520 groups and 396/504 positions with all five groups extracted (78.6%); the 95% goal remains unmet. These are technical excerpt-availability counts, not validated research answers. The added path accepts only bounded standalone styled people-topic headings in Filter 6, with a same-structure prose body; fragment links, tables, unrelated proposal/compensation titles, mixed heading text and unsupported body formats remain excluded. The nested-inline extension is supported by the archived AMAT succession heading; EBAY was not recovered because its adjacent body did not satisfy the existing body check.

The candidate's remaining deep Filter 6 failures are 100 groups. Proxy extraction failed in 94 (14 lack an indexed proxy accession; 80 have a captured proxy but no requested section). Annual extraction failed in 16 (10 lack an indexed annual accession, five have no requested section, and one hits the existing 16 KiB HTML-tag bound); source failures overlap within groups. The other failed group counts remain 23 light, 23 deep Filters 1–2, 15 deep Filter 3 and 22 deep Filter 5, with overlap across stages. The candidate leaves acquisition records, filing registry, excerpt budgets and denominator unchanged.

Separately, the SEC submissions parser bound is raised from 5,000 to 30,000 rows per column for a future refresh. Five already archived submissions payloads contain 11,490 to 26,505 consistent rows; an offline parser check selected an annual and proxy accession from each. This change does not alter the frozen snapshot, its qualification counts, or any captured filing body; the original filing documents were not fetched again.

Candidate per-position outcomes are preserved in [candidate filing coverage](../evidence/live-2026-12-02/filing-coverage-candidate.csv). They supplement, and do not replace, the final reviewed 383/504 artifact above.

### Prospective annual amendment selection

The frozen filing index contains 13 amendment-only annual captures: each captured body is a 10-K/A, and each has an indexed same-CIK, same-form, exact-report-period original that was not captured in that snapshot. AMD (CIK 0000002488) demonstrates why accession and period binding matter: its 10-K and 10-K/A share a filing date, but have distinct accession numbers. The selector now chooses a unique original for the latest `reportDate`, captures matching amendments as separate sources, and keeps amendment-backed research Unknown when an applicable excerpt is missing or ordering is ambiguous. Older-period amendments cannot displace a newer annual original. No fresh acquisition or uncaptured body was added; the frozen snapshot and prior 383/504 and 396/504 evidence artifacts were not replaced by this acquisition-path change.

Regression tests cover same-day original/amendment pairs, a later-filed older-period amendment, missing or duplicate originals, later undated annual filings, an amendment predating its original, separate amendment source references, missing amendment sections, and original-only answers in a managed amended pack. Resolution remains within the ordinary pack/answer workflow: cite an applicable excerpt from the latest ordered amendment when it establishes scope; otherwise preserve Unknown. Legacy snapshots without amendment attempts or annual-period gap records retain their existing stamp path. Failed amendment attempts and unresolved annual-period selection gaps are included in the new managed stamp and cannot reuse an answer from the earlier context.

| Candidate receipt | SHA-256 |
| --- | --- |
| Follow-up release executable | `f749c065fb2f2ded4799d6521bbbd891c5a7a9ea1606418cdc507a1d2c2a2ab9` |
| Qualification JSON (`/workspace/work/qualification/evaluation/qualification-candidate-final.json`) | `366b25933e89f70fc1db0c57dbc26017d89d4f502447952d90887902140b5567` |
| Follow-up per-position CSV | `6441effce4385951a280323daeb1a1e212208c386473f5089b1878536de198a7` |

The follow-up source passed formatting, strict library/binary Clippy and all 99 locked Rust tests. The qualification was repeated under `unshare -Urn`; its JSON output was byte-identical. The earlier 96-test count above belongs to the published 383/504 release and remains its recorded acceptance result.

A position passes extraction when the screener assembles every filing-backed group with the required annual or proxy excerpts. The per-position files list document receipt, each group outcome, screen status and acquisition gap codes. The initial qualification is preserved at [initial filing coverage](../evidence/live-2026-12-02/filing-coverage.csv); the final reviewed extraction is at [final filing coverage](../evidence/live-2026-12-02/filing-coverage-final.csv).

Two invocations of `run` on the same snapshot produced the same run ID. With the network namespace isolated using `unshare -Urn`, `replay --run` reproduced the exported result byte for byte. `coverage`, `audit` and `qualify` ran in the same isolated mode. Zero human-attested field checks and zero Claude usage receipts were supplied. The raw payloads and run store stayed on the acquisition machine. The SEC contact was used only for EDGAR requests.

| Reproduction record | SHA-256 |
| --- | --- |
| Sponsor workbook | `af15c6611b717f68547129a760c21454a2c5d61b1cb30906d8cc01cf65453a9c` |
| Normalized `ticker,name,as_of` CSV | `676787b42910b6a3bb98af0285f76778057183583d7e493e8ec3f93e1ba439a4` |
| Live acquisition binary | `b451e09a926b63e1f0c826af1e15f0007f37e5ac887a1bcffc412a1d299795cd` |
| Initial release used for the first screen and replay | `183de910b45e6c9eda0eab6830e4c7edf81588da8a234b10a36a3ac9ed0ae01f` |
| Final reviewed release used for repeat run, replay and qualification | `c8cbdf671bb823c20dbc2344cab3e06703a01559fa279ca6b636f550467322ba` |
| Snapshot | `e49014ce480d74f8b0b2a7838631f5f95be30fbac4041aca2a793a370699ceab` |
| Run | `97e4c88ae166b9cce2e03c1d1e3639e783a482299dfe4bf205c4d83f2630f4a5` |
| Export and replay | `ad103b5ed6eb0f729ceb1b690a674402c171ea680e8d5d2b3d0f55ebe328805d` |
| Final per-holding coverage CSV | `9902ec2b2164d3799fe6312460034a21b2a7862e9ad34c5eefff6e22c24d8ee7` |

Luna implemented the source attribution, filing accession, and HTML extraction fixes. Sol independently reviewed the final per-holding counts and verified that the two pass-to-fail reversals were heading-plus-encoded-whitespace false positives. The final release repeated `run` and offline `replay` under `unshare -Urn`; replay matched the saved export byte for byte. The pinned toolchain passed formatting, all-target checks, strict library/binary Clippy, and all 96 Rust tests. The capture and final release used the same fully dated holdings and provider cooldown behavior.

### Fresh normal refresh after published acquisition fixes

On December 3 the production release at `9b07f2f98a17a5f38fae176b90be62127874f8d7d91152f1586662ef61e57886` was run again with the same sponsor roster (`as_of=2026-12-02`) into a separate private store. The fresh capture timestamp is `2026-12-03T17:58:00Z`; its snapshot is `f6e03706cdac53277e6d5b4e89ce39a804e04aa97cb12e4eac8cd0364013ff73`. It used the published policy hash `5c6a03d489f31d8f19b8f44518998351564ff34ca4d52975aaab649f23e6c240` and production binary SHA-256 `15674412402eeef578449940b38e8e9168dc5b832c8b940dbf180e33492509df`. The previous frozen snapshot `e49014ce480d74f8b0b2a7838631f5f95be30fbac4041aca2a793a370699ceab` remains unchanged.

This capture measured the SEC large-index and annual-amendment retrieval changes. The previous snapshot had 38 historical SEC submissions chunks and captured 491 annual documents, 487 proxies, and no separately attributed annual-amendment bodies. The fresh snapshot has 156 historical submissions chunks, 496 original annual reports, 13 separately attributed amendments, and 492 proxies. All five previously over-cap submissions were recovered; 118 historical chunks were added for BAC, C, GS, JPM, and MS. These same five issuers account for all 25 additional passing filing groups compared with the final candidate qualification on the frozen December 2 snapshot. For the 13 amendment-only cases, the fresh capture retains a same-issuer, same-base-form original and amendment for the same report period, bound to their exact accessions. This establishes retrievable, attributed documents; it does not decide which amended items apply or validate research answers. The fresh manifest has 2,160 payload attributions, 3,016 failed fetches, and 5,112 named gaps.

| Fresh capture measure | Result |
| --- | --- |
| Sponsor positions / issuers | 504 securities / 501 issuers; same dated sponsor roster |
| Captured SEC filing inputs | 496 annual originals, 13 amendments, 492 proxies, 499 Company Facts payloads |
| SEC submission history | 156 historical chunks, including all five formerly over-cap sources |
| Historical qualification before KIM tag-bound repair | 2,362/2,520 groups (93.73%); 401/504 holdings have all five groups (79.56%) |
| Compared with final candidate on prior snapshot | 25 additional group passes; 0 pass-to-fail changes, all gains in BAC, C, GS, JPM and MS |
| Annual source extraction | 1,958/2,016 (prior candidate 1,938/2,016) |
| Proxy source extraction | 1,402/1,512 (prior candidate 1,387/1,512) |
| Membership and live qualification | `membership_complete=false`; `live_filing_qualification_passed=false` |

The five qualification group counts are light Filters 1–3: 486/504; deep Filters 1–2: 486/504; deep Filter 3: 494/504; deep Filter 5: 487/504; deep Filter 6: 409/504. Optional web evidence was not supplied (0/504). The one-request FMP profile readiness probe returned HTTP 429. No FMP payloads were captured: the requested or cooldown-skipped workload covered 504 profiles, prices and splits, 501 income, balance-sheet and cash-flow statements, and the constituent list. During refresh, 3,003 requests were explicitly skipped during cooldown and 13 actual HTTP 429 replies were recorded (12 income and one constituent request). Consequently the snapshot has no FMP prices or annual statements and no FMP membership cross-check; all 504 securities remain `data_incomplete` with no trigger. FRED and SEC readiness probes returned HTTP 200; the capture contains one CPI and one investment-grade yield series. No same-date feed-versus-sponsor membership discrepancy can be measured while the FMP constituent feed is unavailable. Human filing attestations and paid-feed comparison remain open.

The production CLI created run `1a28f96138ce884062f28fb08a0ccc6a8bc4878f8c5493b370709bafa31fa394` from the fresh snapshot. Network-isolated run replay verified its saved result SHA-256 `9f42bc40bb40ada24c9a4af78658145890942c8242f0fa3376ed9fb36ba4979b`; the raw snapshot replay matched the snapshot ID. Coverage reports 504/504 in the queue, zero complete-data or complete-deep entries, and zero light cards. The audit has zero eligible entries because there are no research-backed rejections. The sanitized per-holding screen export has 504 `data_incomplete` rows with zero available prices and triggers. These summary CSVs contain no provider payloads or credentials:

| Artifact | Rows | SHA-256 |
| --- | ---: | --- |
| [Per-holding screen status](../evidence/live-recovery-2026-12-03/screen-status.csv) | 504 | `4256e62b97d5763ce5fbad74440f3a181a2c130ab1f9fbf2024317cbd25721e5` |
| [Per-holding filing extraction outcomes](../evidence/live-recovery-2026-12-03/filing-qualification.csv) | 2,520 | `d27252e0824aaa8e6d88b48023c08633961ba892a38eebc55a51bcf9e6579cf0` |

### KIM oversized iXBRL metadata repair (historical qualification)

The archived KIM annual report (`0001193125-26-060760`, `kim-20251231.htm`, report period 2025-12-31) is 18,962,785 bytes and retains raw SHA-256 `d59015eb2530b0fdb6cc8ce0c8583e443f7e4b1aaa409491dc06fe1f8826f0be`. Its HTML contained three 21–22 KiB self-closing `ix:relationship` tags inside the hidden `ix:header` → `ix:resources` metadata structure. The existing 16 KiB HTML tag bound correctly rejected these tags, even though they contain reference attributes rather than filing prose.

The extractor now preserves the original path verbatim whenever it succeeds. Only after the original parser returns the exact 16 KiB tag-limit error does a bounded validator consider recovery. It requires a single balanced `ix:header` directly inside the report's sole `display:none` wrapper, one direct `ix:resources` child, and at least one direct, self-closing `ix:relationship` tag from 16–32 KiB. It suppresses that complete hidden wrapper, plus comments in the fallback-only input, before rerunning the unchanged extractor. Malformed, duplicate, oversized, visible, nested, or otherwise ambiguous structures retain the original limit failure. The raw 32 MiB input cap, normalized-text cap, section and pack budgets, registry, terms, and denominator remain unchanged. A comparison to the same frozen filing with the hidden wrapper removed gave identical selected titles, excerpt text and section line ranges.

At the KIM-repair qualification stage on the unchanged recovery snapshot, the result was **2,366/2,520 groups (93.89%)** and **402/504 holdings with all five groups (79.76%)**. Exactly four KIM groups changed from failure to pass: light Filters 1–3 (3 sections), deep Filters 1–2 (7), deep Filter 5 (8), and deep Filter 6 (7; annual and proxy sources). No other group's outcome changed at that stage. Annual extraction was 1,962/2,016; proxy was 1,402/1,512. KIM's prior deep Filter 3 proxy group remained unchanged. This was technical excerpt extraction, not human-validated research. The 95% target was not met at that stage. Among failed deep Filter 6 groups then, annual evidence was missing for five without an indexed annual accession and five with a requested-section/context gap (one original annual lacks a requested section and four captured amendments lack a requested section).

The KIM-stage CLI generated run `1a28f96138ce884062f28fb08a0ccc6a8bc4878f8c5493b370709bafa31fa394` against the same snapshot, under `unshare -Urn`. Run replay verified result SHA-256 `9f42bc40bb40ada24c9a4af78658145890942c8242f0fa3376ed9fb36ba4979b`; snapshot replay returned the unchanged snapshot ID. No acquisition was repeated at that stage. The KIM-stage release executable SHA-256 was `adbef570b7fe91a16967e820bfc9f662d8b8a0bc7a42fdeac916c06420ab78fb`, and its qualification JSON SHA-256 was `5e4be5953a9a4ac4162b1560b59835a63ec6cc8cc74bcca8f73025c5a56be73f`. Those per-holding artifacts are retained as historical evidence.

### Baseline filing-gap diagnosis

The immutable snapshot initially had 102 holdings with at least one failed required filing group: 82 had proxy-source failures only, 12 had annual-source failures only, and eight had failures in both source types. Across the 154 failed groups at that baseline, there were 164 required-source failure incidences. The KIM-stage qualification measured 402/504 holdings and 2,366/2,520 groups; the later current extraction result is recorded below.

The metadata-only [baseline filing-gap causes CSV](../evidence/live-recovery-2026-12-03/filing-gap-causes-baseline.csv) has one row per required source/group failure. For captured objects it records source path, archived-object SHA-256 and byte count; blank source fields mean no corresponding captured object was present. `source_type` names annual original, annual amendment or proxy, and `cause` distinguishes a missing indexed accession from a captured document that yielded no requested section. Counts retain the cash (`-`) and contra (`2602335D`) sponsor rows. The CSV contains no filing excerpts or provider payload values; its SHA-256 is `678fe29c6d929d0cf97e9467c5e7dc60b184ad2b6b3704ab6575dd2875cf169c`. This is a baseline diagnosis, not a candidate requalification.

### December 4 FMP retry

At `2026-12-04T05:42:14Z`, one serial request to the FMP stable constituents endpoint returned HTTP 402. The response had no `Retry-After` header and reported server `Date: Fri, 04 Dec 2026 05:42:14 GMT`. Redirects were disabled; the response body was not read. No annual-history or price endpoint was tested on December 4, and no bulk refresh was started. The entitlement response stops this FMP retry attempt; its status alone does not identify the account or plan cause. No query string, credential, or provider payload was retained in the redacted local receipt.

### December 5 FMP endpoint coverage probe

After the Dec. 4 receipt was checked and its absent `Retry-After` confirmed, one serial request was made for each endpoint needed by the normal production path, using the existing `FMP_API_KEY` binding. The sample was AAPL, the production annual-statement limit was 11, and the EOD window was `2026-11-02` through the frozen roster's `as_of=2026-12-02`. Requests were spaced by at least three seconds. Redirects, retries and parallel requests were disabled. No key, full URL/query, response body, or financial amount was logged. Error bodies were not read.

| Production dataset | HTTP | Sanitized schema/coverage result |
| --- | ---: | --- |
| Profile | 200 | One exact-symbol row; USD currency and sector/industry fields present |
| Annual income statement (`period=annual`, `limit=11`) | 402 | No response body read; annual rows unavailable |
| Annual balance sheet (`period=annual`, `limit=11`) | 402 | No response body read; annual rows unavailable |
| Annual cash flow (`period=annual`, `limit=11`) | 402 | No response body read; annual rows unavailable |
| Historical non-split-adjusted EOD, as of 2026-12-02 | 200 | 22 daily rows from 2026-11-02 through 2026-12-02; latest `adjClose` field present |
| Splits | 200 | Five rows through 2020-08-31; date, numerator and denominator fields present |
| S&P 500 constituents | 402 | No response body read; no constituent data available |

All seven requests returned without a 429; each 402 had no `Retry-After`. No rate-limit or quota limit/remaining/reset headers were recorded; the status receipt retained the server `Date` and response `Content-Type`. The probe ended after the constituents result. No bulk refresh was attempted: this sample could not supply the constituent list or 11-year financial histories needed for a fully populated live screen. Profile, EOD and split access is confirmed only for this AAPL sample. Before paying for an upgrade, obtain provider confirmation that it includes the stable constituents endpoint and at least 11 annual rows for each of the three statement endpoints; the 402 statuses alone do not identify the account-level or plan cause. No additional FMP calls were made.

The redacted private status receipt is named `fmp-endpoint-probe-2026-12-05/receipt.json` (SHA-256 `e8addcca9147b3e076545a78ac408497950c39c1e66a8ca7403bda7af39e58da`). It contains status/schema metadata only and is not a provider payload.

### Free-source feasibility

This evidence does not establish a complete free replacement for the production inputs. The frozen snapshot contains 499 hash-verified SEC Company Facts payloads and two FRED series, but no FMP payloads. A Rust-only read of the frozen Company Facts files found at least seven distinct fiscal year-end periods with all six exact mapped SEC proxies present and unconflicted for 18 of 499 issuers. The check used the production-mapped revenue, operating income, net income, diluted weighted-average shares, three-component total-debt sum, and cash-and-cash-equivalents facts; it required matching fiscal periods, annual durations of 350–380 days, and filing dates no later than the snapshot date. It did not emit or retain fact amounts. These periods are not necessarily consecutive, and the count does not compare against normalized feed records or establish all fields needed by the screen.

SEC Company Facts and filings plus FRED can therefore provide useful free evidence for a subset of financial inputs. They do not, on this snapshot, provide a verified S&P 500 membership cross-check, the captured daily price and split history, or complete normalized financial statements for the roster. State Street's dated SPY holdings are a sponsor-roster input, not independent proof of index membership. The SEC Financial Statement Data Sets are a plausible additional free source, but their coverage and reconciliation have not been tested here. No all-free, full-roster acquisition path was verified; this is not proof that another free source cannot fill the gaps. Before paying for an FMP upgrade, confirm its exact constituent and 11-year statement entitlements, since the recorded 402 responses do not identify the account-level cause.

### Evidence still needed

| Check | Evidence to supply |
| --- | --- |
| Ten independent filing reconciliations | A human reviewer reads the exact annual filing for each of ten distinct issuers and records revenue, operating income, net income, diluted weighted-average shares, debt and cash. Record units, period end, accession, SEC document URL, attester and the matching stored SEC Company Facts payload hash. Run `qualify --references FILE` on that snapshot to compare all 60 values. |
| Issuer selection | Cover one bank, insurer, equity REIT, cyclical, recent spinoff, serial acquirer, negative-equity company, dual-class issuer, non-calendar-year issuer and plain industrial. Keep the reasons for these classifications with the private references. |
| Ten Claude light cards | Complete ten external sessions with real filing packs. Retain the original input/output token receipts, ingest the answers and check the run’s recorded usage against the receipts. |
| Rejection audit | Once there are research-backed rejections, run the seeded audit, have the independent sessions answer the blind deep packs, ingest their answers and rerun. Evaluate disagreements before tuning thresholds. |
| Owner judgment | The owner supplies company-specific answers, including circle of competence and variant perception, and the run-level cycle assessment. A finalist also needs the owner’s recorded decision. |

The [blank reference-review worksheet](../evidence/reference-review/worksheet.csv) and [private completion instructions](../evidence/reference-review/README.md) provide a hand-completion path for the ten roles. Its proposals and source bindings were checked offline; its 60 expected amounts, reviewer identities, role confirmations, and field-level citations remain blank. The absent same-period FMP annual records are an independent comparison blocker even after human filing values are supplied.

## Tooling and scope

The project forbids unsafe code in its own crates. Transitive dependencies include unsafe code. Cargo Geiger produced a dependency inventory with warnings. Cargo Deny passed its source, ban and advisory checks on the earlier dependency set and returned license-policy failures. The project has no configured license allowlist or Cargo Vet audit store. These checks provide no third-party license or supply-chain certification. The verification scope does not include a full mutation campaign, real-market calibration or a live time-and-memory benchmark.

The Rust implementation review consulted `nasa-jpl-standards.md`, `latency-throughput-playbook.md`, `runtime-performance-architecture.md`, `zero-cost-abstractions.md` and `mechanical-empathy-toolchain.md`. The original slice-one evidence is preserved in `evidence/` and [SLICE_01_VERIFICATION.md](SLICE_01_VERIFICATION.md).

## Commands on the release source

| Command | Result |
| --- | --- |
| `cargo fmt --all -- --check` | Passed on the final tree |
| `cargo check --locked --all-targets` | Passed on the final tree |
| `cargo clippy --locked --lib --bin screener -- -D warnings` | Passed on the final tree |
| `cargo test --locked --all-targets` | 113 passed, 0 failed |

The earlier `84 passed` nextest run and `5e75c384...` acceptance executable belong to the previous review revision and are retained in the repository history; they are not final-revision claims. The KIM repair release also passed the full locked test suite (113 tests), formatting, and strict library/binary Clippy. Its network-isolated qualification and run replay used the executable whose hash is recorded above.

### Current filing extraction on the frozen recovery snapshot (December 5)

The current v0.2.4 release qualifies the same frozen December 2 roster and recovery snapshot `f6e03706cdac53277e6d5b4e89ce39a804e04aa97cb12e4eac8cd0364013ff73`; it does not change the 504-position denominator. The Rust program and tests match reviewed source commit `9414ad45abe2edcdea6081f30bd91365f520bdfce381c7ddd65355175e6dd7a0`. The public-parent integration commit adds documentation and sanitized CSV evidence only. Current executable SHA-256: `8b8d77382c027bbdc408334ed7bafc7fd5b11bd3cf3690a143451fbf01b7b101`. Qualification JSON SHA-256: `ae5c4e1ae991c663ed0c492edcae837baa85397a57726e66f690b23ce7970c4f`.

| Measure | Current result |
| --- | ---: |
| Holdings with all five required filing groups | **483/504 (95.83%)** |
| Required groups extracted | **2,449/2,520 (97.18%)** |
| Light Filters 1–3 | 485/504 |
| Deep Filters 1–2 | 489/504 |
| Deep Filter 3 | 494/504 |
| Deep Filter 5 | 490/504 |
| Deep Filter 6 | 491/504 |
| Annual source excerpts | 1,965/2,016 |
| Proxy source excerpts | 1,482/1,512 |
| Optional web source excerpts | 0/504 |
| Live filing qualification | **false** |

Compared with the historical KIM-stage 402/504 result, 91 group outcomes changed from fail to pass and eight from pass to fail, for a net gain of 83 groups. Eighty-three holdings gained all five group passes and two lost that status. The final incomplete cohort has 21 holdings and 71 failed required groups: 19 Light, 15 Deep 1–2, 10 Deep 3, 14 Deep 5 and 13 Deep 6. Required-source failure incidences comprise 20 annual groups without an indexed original, 31 captured annual groups without qualifying group evidence, 27 proxy groups without an indexed proxy, and three captured proxy groups without a qualifying section. Ten groups have both annual and proxy failures; the 81 source incidences therefore overlap within 71 groups. The web source is optional and its absence is not a required filing failure. APTV's annual evidence did not meet the business-description contract; AMP and DVN amendments did not supply qualifying Light business evidence. The EXC utility-sales passage now supplies the Deep 1–2 evidence.

The [current per-holding group table](../evidence/live-recovery-2026-12-03/filing-qualification-current.csv) contains 2,520 sanitized rows with historical and prior-candidate pass states, final pass states, deltas, section counts, required filing sources and optional-web availability. SHA-256: `8f5689777e76d0de2398513ee80632ee99000f3d3454a12492227b8e031c2056`. The [current per-holding screen status](../evidence/live-recovery-2026-12-03/screen-status-current.csv) contains 504 rows, all `data_incomplete` with no available price or trigger. SHA-256: `4256e62b97d5763ce5fbad74440f3a181a2c130ab1f9fbf2024317cbd25721e5`. The prior `filing-qualification.csv` and `screen-status.csv` remain unchanged as historical artifacts.

`live_filing_qualification_passed` remains false because the roster is not membership-cross-checked and the human reference set is incomplete (0/10 entries and 0/60 values). The independent 95% extraction threshold and authoritative registry checks pass. FMP financial history and prices are absent; there are also zero external Claude receipts and no owner judgments, which separately block comparative screening and the research/owner workflow. The 95.83% figure is technical filing excerpt extraction, not validated investment answers or completed live qualification.

That recorded release passed the then-current CLI acceptance harness, formatting, strict library/binary Clippy, and all-target Rust tests (195 passed, 0 failed). Current CI replaces the legacy harness with a Rust CLI acceptance test run against the pinned release executable. Network-isolated replay of run `1a28f96138ce884062f28fb08a0ccc6a8bc4878f8c5493b370709bafa31fa394` reproduced the saved output SHA-256 `9f42bc40bb40ada24c9a4af78658145890942c8242f0fa3376ed9fb36ba4979b`. No provider traffic or acquisition was made for this requalification.

## Rust-only acceptance and release checks (December 5)

The former CLI acceptance script has been replaced with `tests/acceptance.rs`, and the script is removed from the repository. Its synthetic CLI flow runs every subprocess in `unshare -Urn`, including fixture refresh, and uses private temporary directories with provider credentials removed. CI verifies the exact test is registered, then invokes it against the release executable with ignored tests included. The completion packet converter and XNYS calendar generator are also Rust tools; the pinned exchange-session bytes remain verified against the recorded SHA-256.

On the integrated candidate, the pinned toolchain passed `cargo fmt --all -- --check`, `cargo check --locked --offline --all-targets`, strict Clippy for the library and both command binaries, and `cargo test --locked --offline --all-targets` (204 passed, 0 failed). The release executable was built offline and passed the exact acceptance command used by CI. Its SHA-256 is `4b3f797b435655068c63c3e26288443847d8df43ede8cd9e03258daa88b37e30`. Astra independently repeated eight historical run replays, seven historical pack payload comparisons, and two prior-generation pack checks against this exact executable. These are compatibility and software checks; they did not acquire data or change the frozen qualification.

## Free SEC Company Facts derivation and live sample (December 6)

The final offline derive used release binary SHA-256 `cd1f972773328173ea69efe8defab42bf11418be3fbcc1b36d4d6ccf4e49b174` on the unchanged frozen parent `f6e03706cdac53277e6d5b4e89ce39a804e04aa97cb12e4eac8cd0364013ff73`. It produced SEC-basis child `a06f8cd8290b6f399d97ce29119322b08cbba704cf26f2ee8f2fc6fa309bb1a2` with 504 security/position rows, 88,760 per-security SQL fact rows, no observed split events, and 44,770 indexed gaps. The frozen roster has 504 positions: 502 issuer tickers plus the retained US-dollar cash and Hologic contra positions. The snapshot has 501 issuer records, including those two provisional no-CIK rows, and 499 distinct resolved CIK identities. The per-security projection contains 88,400 canonical issuer/period/field entries (4,420 issuer-periods × 20 fields); dual-class securities repeat issuer-level entries under their respective ticker keys. Those canonical entries comprise 49,478 values, 38,904 missing values and 18 conflicts. The optimized `b2b30439…` release first derived this child and its identical-input repeat left SQL counts unchanged; after a reporting-label and lint-annotation-only source update, the final `cd1f9727…` release re-derived the same child with identical SQL counts and recomputed the same run ID. The original parent and its stored runs were not modified. Child verification found 504 positions and 2,160 raw payload attributions. Offline replay wrote canonical snapshot JSON whose SHA-256 equals the child ID. Archived export and recomputed output for run `2b2019dc8bcd8bfbe387620342f8b3b9d538a580d10dd477cc6e4fda69713917` matched byte-for-byte (9,511,332 bytes; SHA-256 `c40dbb025e4007ec589354e0ba4e2ce6e9fe8c32e562cee9035bb7e86b3a93af`). These derivation, run, verification, replay and repeat commands were executed in an empty network namespace.

The final SEC mapper independently audited 50,256 cited source locators against the frozen originals; those are evidence locations, not a row count. The 49,478 values, 38,904 missing fields and 18 conflicts sum to the 88,400 canonical issuer/period/field entries. The mapper accepted standalone `InterestExpense` as its distinct field and did not substitute debt interest or other similarly named concepts. These are Company Facts mappings, not independent feed-vs-SEC reconciliations. The derivation does not claim full normalized FMP parity.

The derived screen produced 504/504 `data_incomplete` outcomes because no price observations were captured in the frozen parent; there were zero audit disagreements. It did not classify the provisional fund roster as complete index membership. A separate one-equity, real SEC live refresh for AAPL used the explicitly dated local roster override, captured at `2026-12-06T00:00:00Z` for `as_of=2026-12-02`, and made no FMP requests. SEC ticker map, submissions, filing-history shard and Company Facts requests each returned HTTP 200 on the first attempt. The snapshot contains six raw payload references, 12 SEC annual-period records and 122 named gaps; optional Alpaca and FRED credentials were absent, so no requests were sent to them, the close remains missing, and split history is incomplete. `Store::verify` passed on the durable copy. The one-row sample proves the live SEC route works; it does not qualify the broader sponsor roster.

For local continuation, the independently verified stores are reachable through `qualification/free-sec-2026-12-02/store` and `qualification/free-sec-2026-12-02/live-aapl-store`; these workspace links point to the same complete stores and do not duplicate raw payloads. Use the read-only schema-v3 examples in [FREE_REFRESH.md](FREE_REFRESH.md) to query field values, source/provenance, per-security quote/split status and gaps. No private provider payloads or credentials are included in this repository.

The final filing extraction measure remains 483/504 holdings (95.83%) and 2,449/2,520 required groups (97.18%) from the separately verified v0.2.4 filing qualification. That qualification was not re-run during the financial-data ingestion verification; the research extraction sources and filing corpus were unchanged. The figure remains a technical excerpt result, not formal live readiness. Live qualification remains false: sponsor membership is provisional and the independent reference set remains 0/10 roles and 0/60 values. External Claude receipts and owner judgments are also absent from the broader research workflow. The free SEC-derived run is data-incomplete and must not be represented as a completed screen.

On the final working tree, `cargo fmt --all -- --check`, `cargo check --locked --offline --all-targets`, strict Clippy for the library and both binaries, and `cargo test --locked --offline --all-targets` passed: **234 passed, 0 failed, 0 ignored**. The exact release acceptance test was explicitly registered (`synthetic_cli_acceptance_full_workflow: test`) and passed in `unshare -Urn` against the release executable. No Python files, dependencies, commands or runtime paths are present in the repository.

## SEC finance-lease mapping follow-up (December 6)

Starting from merged `origin/main` `859eeef`, a new source-mapping change added only the native total `FinanceLeaseLiability` and its legacy carrying-balance alias `CapitalLeaseObligations`. Both are accepted only as direct instant balances from the selected annual accession; disagreements remain `Conflict` with both source pointers. The mapper does not sum `FinanceLeaseLiabilityCurrent` and `FinanceLeaseLiabilityNoncurrent`, and does not use `FinanceLeaseLiabilityPaymentsDue` (undiscounted). Positive lease liabilities remain available as reported observations but carry `sec_companyfacts_lease_bridge_scope_unverified`; they are never treated as `financeLeasesOutsideDebt`, so the equity bridge remains Missing unless that separate outside-debt measure is independently established. Only an explicitly reported zero can use the existing zero-lease branch. No investment formula or decision rule changed.

The independent frozen-corpus audit found 1,293 native-total issuer-periods across 243 issuers and 153 legacy-total periods across 51 issuers, with 12 overlapping periods (nine equal and three conflicting). After retaining conflicts as `Conflict`, 1,431 direct total values map across 253 issuers: 1,405 positive and 26 reported zero; none are negative. The other 2,986 of 4,420 canonical lease field slots remain Missing, and three are Conflict. Of the mapped values, 1,440 raw fact pointers were checked, including both pointers for nine agreeing alias pairs; all 51,696 pointers across the full final mapper matched their payloads, issuer, accession, dates, periods, units and values. The full audit found zero source discrepancies. The 43 component-only periods remain unsupported, and the 13 observed differences between direct totals and maturity-component sums were not synthesized or used to change the direct value.

The optimized release SHA-256 is `91ee70800e315333f9f43713269b3350c5558007b3a8187e7cce64555b4f6bff`. Deriving from unchanged parent `f6e03706cdac53277e6d5b4e89ce39a804e04aa97cb12e4eac8cd0364013ff73` produced child `7acee5744543f4b4481b66fd41524cc154f6a054d9a0eba1e2c589339565d1dd`. This added 1,431 canonical field values and 1,405 positive-lease warning gaps; total indexed gaps fell from 44,770 to 44,744 because 26 exact zeros no longer appear as unsupported fields. The before/after non-lease projection digest is identical (`02e9c30e4fbec1de128ad754a114407af4cf790d73595c7e910b126fe47b4740`). Final canonical field states are 50,909 Value, 37,470 Missing and 21 Conflict across 88,400 entries. The per-security SQL projection has 88,760 rows: 51,108 Value, 37,631 Missing and 21 Conflict. SQLite integrity passed and the foreign-key check returned zero violations. The source snapshot and all earlier child/run records remain intact.

The derived run is `0ceda6a921ce90beb80b19c400b64b26d7940f3f5e0c0777e8eebe98a9a8d169`. It still reports 504/504 `data_incomplete` because the frozen source has no price observations, and has zero audit disagreements. The new lease values are not a basis for calling the screen ready. Snapshot verification found 504 security rows and 2,160 raw payload attributions; offline replay SHA-256 equals the child ID. Run export matched the archived output byte-for-byte (9,511,332 bytes; SHA-256 `d63db33e24003e5023d7ecf63b2828aea68684d9120f405442686f19f65a59b3`). No provider calls were made for this mapping update.

The same release also pins Alpaca bar symbol resolution to the snapshot's `asof` date on every page and records that date in close provenance; focused pagination and provenance tests passed. The application’s 429 cooldown is process-local and is not shared across concurrent processes or persisted across invocations. [FREE_REFRESH.md](FREE_REFRESH.md) now states this limit and the manual wait: honor the recorded bounded cooldown; for an unrepresentable delay, consult the provider before another refresh. No endpoint was retried or probed for this follow-up.

On this branch, `cargo fmt --all -- --check`, `cargo check --locked --offline --all-targets`, strict library and binary Clippy, and `cargo test --locked --offline --all-targets` passed (**237 passed, 0 failed, 0 ignored**). The exact release acceptance case passed under `unshare -Urn` against the pinned binary. The filing extraction measure remains the separately verified 483/504 (95.83%); it was not re-run because this change does not touch research extraction. That technical excerpt result is not live qualification: the roster remains provisional, references are 0/10 roles and 0/60 values, and there are no external Claude receipts or owner judgments.
