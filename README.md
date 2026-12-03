# Seven-filter S&P 500 screener

**First vertical slice: deterministic snapshot acquisition, inspection and offline replay.**

The authoritative build contract is [docs/BUILD_SPEC.md](docs/BUILD_SPEC.md). This slice supplies the evidence foundation for the seven-filter screener. It does not yet calculate values, trigger prices, investment statuses or model judgments. No command calls a model. There is no async runtime.

## Build

Install Rust using rustup, then run from this directory:

```sh
cargo build --locked
cargo test --locked
```

`rust-toolchain.toml` selects `nightly-2026-12-02`, including rustfmt and Clippy. `Cargo.lock` pins dependencies. The implementation uses blocking HTTP, SQLite, SHA-256 and decimal values serialized as strings.

## Run the self-contained synthetic example

```sh
cargo run --locked -- --store data/demo refresh \
  --fixture fixtures/synthetic \
  --as-of 2026-12-03 \
  --captured-at 2026-12-03T00:00:00Z
```

The receipt prints the snapshot ID. Substitute it for `SNAPSHOT_ID` below:

```sh
cargo run --locked -- --store data/demo coverage --snapshot SNAPSHOT_ID
cargo run --locked -- --store data/demo explain --snapshot SNAPSHOT_ID --ticker SHORT
cargo run --locked -- --store data/demo explain --snapshot SNAPSHOT_ID --ticker FULL --full full.json
cargo run --locked -- --store data/demo verify --snapshot SNAPSHOT_ID
cargo run --locked -- --store data/demo replay --snapshot SNAPSHOT_ID --output replay-a.json
cargo run --locked -- --store data/demo replay --snapshot SNAPSHOT_ID --output replay-b.json
cargo run --locked -- --store data/demo export --snapshot SNAPSHOT_ID --format csv --output securities.csv
```

The example has four synthetic securities across three issuers, including two share classes, missing fields and short history. It is never labeled as live data. Export paths must not already exist. Read-only commands require an existing store and cannot fetch replacement data. `replay` emits the canonical snapshot manifest and verifies every referenced raw payload; it does not run the later investment screen.

## Live acquisition

Configure `FMP_API_KEY`, `FRED_API_KEY` and `SEC_USER_AGENT` through your shell environment or secret manager. The SEC identity should name the application and a real contact address. Do not paste keys into prompts, policy files or command arguments.

```sh
cargo run --locked -- --store data/live refresh \
  --as-of 2026-12-03 \
  --etf-holdings /absolute/path/etf-holdings.csv \
  --sec-text
```

Use the intended current acquisition date. As-of input does not create historical point-in-time data: feed statements may already include later restatements. The ETF interchange input has `ticker,name,as_of` columns; sponsor preambles, cash lines and symbol conversions require an explicit verified conversion. Undated, stale or mismatched holdings do not establish verified membership. SEC text fetching is enabled with `--sec-text`; without it the filing index is collected and omitted source text is recorded explicitly.

Missing credentials or entitlements are named failures. An unusable universe produces a failed-refresh evidence record and no published snapshot. Individual company failures remain visible without dropping the member. Live Premium entitlements, full-index coverage and the ten-company reconciliation set are not established by the synthetic tests.

## Evidence and reproducibility

The store has a SQLite publication index, immutable `payloads/<sha256>` objects, canonical `manifests/<snapshot-id>` files, and separately archived failed refreshes. A snapshot becomes visible only after its objects have been validated, written and synced and the index transaction has committed. Interrupted writes can leave unindexed objects; those are not published snapshots. Automatic deletion is outside this slice.

Every observed number records the raw payload hash, provider, JSON location, fiscal period, unit, retrieval timestamp and transformations. `Value`, `Missing` and `NotApplicable` are distinct variants. Issuer statements are shared across listed share classes; each security keeps its own price and split history.

The same snapshot replays to the same canonical bytes. Changes in acquisition timestamps produce a different capture; exact refresh idempotence uses the same supplied timestamps. Policy bytes are preserved and hashed within the snapshot. Later screening results will additionally bind the engine version, accepted research and explicit evaluation date.

Hash checking detects corruption and broken references. It does not authenticate a financial provider or prove economic correctness. This slice makes no value, price trigger, research pass or investment rejection claims. The four required coverage counters are visible; data qualification, light cards and deep questionnaires remain zero until their respective slices implement and verify those contracts. Raw price/history availability is reported separately.

## Boundaries and current limits

- At most 2,000 securities/issuers, 40 annual rows per issuer, 20,000 payload attributions, 32 MiB per payload and 512 MiB aggregate raw payload bytes per refresh. Exceeding a bound is a named error.
- Whole-index annual/proxy HTML can exceed that aggregate bound. The current collector then archives a failed refresh; it does not silently drop filings. Streaming raw payloads to a staging store is a follow-on snapshot slice before qualifying bulk full-text acquisition.
- At most three HTTP attempts, finite timeouts, fixed service hosts and no redirects. SEC spacing is at least 200 ms per process. Multiple independent refresh processes are not a coordinated SEC rate limiter; use one live refresh process.
- Eleven annual observations are requested to preserve a potential ten-year growth endpoint. Comparability, annual CPI conversion, split/share normalization, financial-sector valuation and trading-day freshness qualification belong to the numeric slice.
- Unsupported or ambiguous fields remain gaps: a lease aggregate is not silently treated as finance leases; preferred-stock par is not silently assumed to be economic preferred equity; equity REIT FFO and goodwill impairments are not invented.
- Snapshot publication uses local filesystem durability and SQLite rollback journals. A hostile process with write access to the same directories is outside the isolation guarantee.
- SEC filing section extraction, research packs and the external session workflow are later slices. This program never opens a Claude/OpenAI API connection.

## Small-slice work plan

See [docs/SLICES.md](docs/SLICES.md) for the next deliverables and acceptance boundaries. See [docs/contract.md](docs/contract.md) for the domain-model handoff and [docs/VERIFICATION.md](docs/VERIFICATION.md) for executed checks, unavailable gates and residual risks.
