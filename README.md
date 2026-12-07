# Seven-filter S&P 500 research screener

The Rust CLI turns a dated snapshot into a research queue, watchlist with trigger prices, and shortlist for an owner decision. FMP supplies financial statements and prices, SEC filings supply evidence, and FRED supplies CPI and the investment-grade yield. The acquisition command uses the network. The other commands use the local SQLite indexes and hashed files. Research takes place in external Claude sessions. The binary never calls a model or places a trade.

## Try it with the included data

The release ZIP includes a Linux x86-64 executable. A Git clone contains the Rust source. The commands below use the bundled executable if present and build it otherwise. Rustup uses the dated toolchain from `rust-toolchain.toml`. Run these commands from the project directory in a POSIX shell.

```sh
BIN=./bin/screener
if [ ! -x "$BIN" ]; then
  cargo build --locked --release || exit 1
  BIN=./target/release/screener
fi
DEMO=$(mktemp -d)
SNAP=$("$BIN" --store "$DEMO/store" refresh --fixture fixtures/synthetic \
  --as-of 2026-12-03 --captured-at 2026-12-03T00:00:00Z | awk 'NR==1 {print $2}')
RUN=$("$BIN" --store "$DEMO/store" run --snapshot "$SNAP" | awk 'NR==1 {print $2}')
"$BIN" --store "$DEMO/store" coverage --run "$RUN"
"$BIN" --store "$DEMO/store" queue --run "$RUN"
"$BIN" --store "$DEMO/store" explain --run "$RUN" --ticker FULL
"$BIN" --store "$DEMO/store" pack --run "$RUN" --ticker FULL --part light --output "$DEMO/full-light.json"
"$BIN" --store "$DEMO/store" export --run "$RUN" --format csv --output "$DEMO/results.csv"
"$BIN" --store "$DEMO/store" replay --run "$RUN" --output "$DEMO/replayed.json"
"$BIN" --store "$DEMO/store" qualify --snapshot "$SNAP" --output "$DEMO/qualification.json"
```

The fixture contains four securities and three issuers. An empty Ready list is expected. The independent acceptance test constructs an inexpensive synthetic share and walks it through the entire decision and audit workflow.

```sh
cargo test --locked
cargo build --locked --release --bin screener
SCREENER_ACCEPTANCE_BIN="$PWD/target/release/screener" \
  cargo test --locked --offline --test acceptance -- \
    --exact synthetic_cli_acceptance_full_workflow --include-ignored
```

CI first checks that `synthetic_cli_acceptance_full_workflow` appears in the registered test list, then runs that exact test against the release executable.

The Rust acceptance harness exercises the CLI and synthetic workflow with network-isolated subprocesses. Linux `unshare` support is required. The release executable is selected explicitly so the acceptance result applies to the same binary intended for use. The Linux release binary can also run the demo directly from this directory without compiling.

## Live capture

For personal use FMP lists Premium at $69/month on monthly billing. Its published plan matrix includes current S&P 500 constituents and sufficient US annual history, unadjusted prices and splits. Actual coverage is measured on the resulting snapshot. A free FRED key, an SEC user agent with a genuine contact address, and a dated sponsor holdings file complete the acquisition inputs. [FMP endpoint and pricing table](https://site.financialmodelingprep.com/api/pricing-md) · [FRED API keys](https://fred.stlouisfed.org/docs/api/api_key.html) · [SEC data APIs](https://www.sec.gov/search-filings/edgar-application-programming-interfaces)

Set `FMP_API_KEY`, `FRED_API_KEY` and `SEC_USER_AGENT` in the execution environment. The holdings CSV uses `ticker,name,as_of` and the effective date of the holdings. Supply the actual as-of date below. Refresh normally captures filing text. Use `--index-only` for acquisition without evidence packs.

```sh
screener --store data/live refresh --as-of YYYY-MM-DD --etf-holdings holdings.csv
```

When a holding lacks a CIK, refresh can look up its ticker in the SEC’s public company directory and retain the source record. A directory match identifies an issuer for EDGAR filing retrieval. Index membership still requires the dated FMP and sponsor cross-check. An HTTP 429 pauses requests to the affected provider and records skipped inputs while the other providers continue.

Raw receipt failures, missing fields and conflicts stay in the snapshot. The issuer owns the statements. A listing owns its price, share basis, trigger and status. `--share-basis` accepts dated evidence for split assumptions and economic claims. The object below illustrates the input shape with an invented issuer.

```json
{"schema_version":1,"securities":[{"ticker":"FULL","price_basis_date":"2026-12-02","diluted_shares_basis_date":"latest_fiscal_period_end","class_claim_multiplier":"1","economic_equivalence_group":"synthetic-common","reason":"Synthetic capital structure in the fixture"}]}
```

Use a common economic basis only when the class rights and issuer denominator support it. Keep a named gap when allocation cannot be established. A per-issuer `[issuer_sector_groups]` setting in the policy can resolve mixed provider industries, such as credit services, into `standard`, `bank`, `insurer`, or `equity_reit`.

Where provider statements lack a required disclosure, `refresh --reported-facts FILE` accepts up to one file per issuer in normal use. Each file contains an issuer ID and annual facts. Each row carries the amount in whole units of the reporting currency, fiscal period end, report URL, location, and verbatim excerpt. These values are identified as operator transcriptions. The snapshot retains the exact input bytes. Existing observed values cannot be replaced by this import.

```json
{"issuer_id":"cik:0000000002","facts":[{"period_end":"2025-12-31","field":"fundsFromOperations","currency":"USD","amount":"20000000","report_url":"https://example.invalid/synthetic-report","location":"FFO table, row 12","quote":"Synthetic funds from operations (USD) 20,000,000"}]}
```

Supported supplemental fields are `fundsFromOperations`, `realEstateDepreciationAndAmortization`, `gainOnSaleOfRealEstate`, `lossOnSaleOfRealEstate`, `goodwillImpairment`, and `financeLeasesOutsideDebt`. Expense, gain, loss and obligation components use positive magnitudes.

## Weekly Filter 4 run (free data)

`screener --store data/free weekly --as-of YYYY-MM-DD` captures free data (SEC filings, Alpaca prices, FRED yields), then runs the revised Filter 4 for every holding: value pre-check, value-trap gates, Greenwald earnings power value, margin of safety, anchors, defensive-market rule and trend timing. It writes `report.md`, `f4.json` and `review-items.json` under `data/free/weekly/<date>/`. The `weekly-review` skill then has a Claude session answer the questions the code cannot settle; `f4-answers` attaches those notes without changing any status. Setup, scheduling and output: [WEEKLY.md](docs/WEEKLY.md). Exact formulas: [FILTER4.md](docs/FILTER4.md).

## Research and owner decisions

The original decision framework is preserved in [FRAMEWORK.txt](docs/FRAMEWORK.txt). Each registry entry carries its exact source line, stable ID, filter, stage and evidence source. Guidance and section headings remain traceable. The required subset appears in each pack. [Question registry](questions.toml) · [Answer schema](schemas/research-answer.schema.json) · [Claude session skill](.claude/skills/seven-filter-research/SKILL.md)

1. Use `queue --run ID` and `pack --run ID --ticker TICKER --part light --output PACK.json`. A research session reads the generated pack and writes its answers to a file.
2. Use `ingest --run ID --input ANSWER.json`, then rerun `run --snapshot SNAPSHOT`. A new run freezes the selected answers. Older answers and runs remain available. An unsupported fail becomes Unknown. An accepted unfavorable filing quote can support a hard stop.
3. Inside the research band, the program reconciles the latest comparable fiscal period with stored SEC company facts. Deep pack parts are `deep12`, `deep3`, `deep4`, `deep5`, `deep6`, and `deep7`. The growth lens requires Filter 6. Use `--web-evidence` with a JSON array of `{"url":"https://…","text":"captured text"}` entries when applicable.
4. Enter a company-specific owner answer with `owner --snapshot SNAPSHOT --ticker TICKER --question ID --answer TEXT` and create a new run to include it in subsequent packs. Use `context --run ID` for run-level questions. Supply `run --cycle-note TEXT --cycle-answers answers.json` for the cycle assessment. The JSON object maps run-level question IDs to owner text.
5. Inspect `explain --run ID --ticker TICKER --full details.json` for complete details, including verified answer versions. An owner can record a reasoned `decision --run ID --ticker TICKER --action accept|defer|decline --reason TEXT`. Final acceptance checks the owner’s Filter 7 inputs.
6. Use `audit --run ID` for the reproducible sample. Generate each independent deep pack with `--audit` and ingest its answers. A new run compares the independent verdicts to the original rejection. `near-miss` and `diff --from ID --to ID` show borderline cases and status changes.

## Reproduction and conventions

A run freezes the snapshot ID, program version, policy bytes, registry, owner inputs and immutable research references. `replay --run` verifies snapshot objects, reads the frozen references, recomputes the screen and checks its bytes against the saved result. `replay --snapshot` provides the raw snapshot manifest. `export --run` produces screened results. `export --snapshot` produces the raw inventory. Price changes on refresh do not rewrite old runs.

The operating-company calculations use GAAP operating income, checked decimal arithmetic and a cash/debt bridge. The current fiscal-year revenue scales average operating margin. Fiscal-period CPI uses the trailing twelve months ending in the fiscal month. The latest complete CPI window supplies the current-dollar reference. Five- and ten-year growth require actual elapsed endpoints. The policy specifies the mandatory reinvestment charge, discount rates, shock, certainty tiers and research band. A named missing value identifies an unavailable denominator, source or calculation.

The included XNYS session calendar covers 1990 through 2035. Its list was generated using `exchange_calendars 4.13.4` and ships with the binary. Price age counts exchange sessions strictly after the close through the supplied as-of date. Future extraordinary closures require a calendar update. This calendar is used for US listings. [Session calendar](data-sources/xnys-sessions.txt) · [Calendar source](https://github.com/gerrymanoim/exchange_calendars)

## Qualification references

`qualify --snapshot ID --references FILE --output REPORT.json` compares ten human-attested filing references, six fields each, against the exact SEC Company Facts payload and a same-period financial statement. The offline-derived [blank reviewer worksheet](evidence/reference-review/worksheet.csv) and [completion guide](evidence/reference-review/README.md) propose candidates and filing bindings but contain no human values and are intentionally non-importable. Copy the worksheet outside the Git checkout before adding reviewer information. The frozen December 2 snapshot has no FMP annual statement records, so it cannot complete the six-field comparison even after the SEC filing values are reviewed.

## Verification

The source and acceptance results for this delivery are in [VERIFICATION.md](docs/VERIFICATION.md). The documents under `evidence/` and [the slice-one verification report](docs/SLICE_01_VERIFICATION.md) came with the original archive. Live feed entitlements, ten hand-reconciled real issuers, the live filing extraction rate and actual Claude session usage require operational evidence.
