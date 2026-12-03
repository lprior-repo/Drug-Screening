# Build slices and handoff

| Slice | Usable increment | Completion evidence |
| --- | --- | --- |
| S1 | Refresh → immutable snapshot → inspect → offline replay | Synthetic end-to-end execution, integrity/failure tests, live account coverage separately qualified |
| S1b | Stream source bytes into a staging store and qualify live full-index capture | Full-text acquisition remains bounded in memory; crash-safe staged publication; actual feed entitlements and membership checked |
| S2a | Normalized standard-company no-growth value → provisional trigger → explanation | Decimal arithmetic boundaries, history/CPI/share contracts, independent hand calculations |
| S2b | Growth-credit and simple sector values → ordered full-universe screen | True elapsed CAGR, reinvestment costs, lens-specific applicability, sector reference cases, replay/split/price invariants |
| S3 | Framework registry → light pack → external session answers → ingest | Original framework bullet coverage; exact quote validation; 10 measured cards; no binary model API |
| S4 | Deep packs → accepted answers → all mandatory gates → decision queue | Lens-specific Filter 6, Filter 7 and owner input, stale answers, complete blocker records, one stored-answer journey |
| S5 | Reconciliation → deterministic audit sample → near misses → change report | Wrong rejection surfaced, failed reconciliation blocks dependent calculations, causal change labels |
| S6 | Whole-index qualification and operating hardening | Reconciliation set, extraction-rate measurement, live coverage, assurance/dependency gates |

## Ownership for the first increment

Source ingestion and fixtures are one lane. Validated storage and publication are a second lane. The CLI, contracts, policy, reports and integration evidence are the integration lane. Shared types are changed by the integration owner after coordination. This keeps parallel work from editing the same files.

## Next session context packet

Read `contract.md`, `VERIFICATION.md`, this file and the exact module relevant to the next slice. `BUILD_SPEC.md` remains authoritative; consult the relevant section when changing behavior. Keep full provider documents in the content-addressed store, outside the main session context. Each implementation task should name its owned files, input/output contracts, acceptance evidence and unresolved domain questions.

Do not re-fetch data for replay or re-open every financial filing to resume implementation. Do not attach an entire universe's evidence to a coding/research prompt. Later company research uses one issuer per external subagent and only its generated evidence pack. The Rust binary remains the deterministic coordinator.

## Decisions needed before the numeric slice

1. CPI annualization and current-dollar reference, including non-calendar fiscal years.
2. Comparable-year definition and explicit behavior when the ten-year growth endpoint is unavailable.
3. Share-class economic allocation and split-adjusted denominator convention.
4. Sector normalization and authoritative FFO / preferred equity / finance-lease sources.
5. Stored trading-calendar input for the five-trading-day price-age rule.

The default margin, growth cap, discount rates and advisory-only anchors are already specified; they do not need renewed approval. None of these unresolved normalization questions can be silently answered by a model and inserted into a deterministic calculation.
