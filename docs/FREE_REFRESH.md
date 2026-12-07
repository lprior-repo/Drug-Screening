# Free SEC refresh and review

This guide describes the no-FMP acquisition path. It uses a dated State Street SPY holdings workbook as a **provisional roster**, SEC Company Facts and filings, and optional Alpaca and FRED data. A roster from a fund is not an independent confirmation of index membership. The report preserves that caveat and lists gaps instead of filling unsupported inputs.

## Runtime setup

Set `SEC_USER_AGENT` in the process environment to the operator's organization and a monitored contact. SEC requests need an identifying user agent, not a paid account or API key. Keep the contact value private and do not put it in commands, checked-in files, or logs.

`APCA_API_KEY_ID` and `APCA_API_SECRET_KEY` are optional. They are the API key pair configured in Alpaca's Paper or Live account dashboard; this guide does not create an account or key. Alpaca's Basic market-data tier is free and is the default for those accounts. It provides 200 historical equity requests per minute and bars back to 2016. Basic real-time equity data is IEX-only, but historical requests can use the consolidated SIP feed when their `end` is at least 15 minutes old. The refresh requests SIP, raw adjustment, and USD currency explicitly. See Alpaca's [plan and history limits](https://docs.alpaca.markets/us/v1.1/docs/about-market-data-api), [historical SIP feed rules](https://docs.alpaca.markets/us/v1.1/docs/market-data-faq), and [historical bars parameters](https://docs.alpaca.markets/us/reference/stockv3bars).

Alpaca's [Basic market-data terms](https://files.alpaca.markets/disclosures/library/TermsAndConditions.pdf) are for personal, non-professional use. They do not cover showing or redistributing data to other people or using it for a business. This free route is appropriate only when the screener and its market data are used privately for one person's non-business research. If absent, the two Alpaca keys do not block the free SEC refresh; Alpaca observations are unavailable and are recorded as gaps. `FRED_API_KEY` is also optional; unavailable macro series remain gaps. This route does not call FMP. The ordinary `refresh` path remains available for the historical FMP-based acquisition and its existing entitlement requirements.

## Capture and screen a dated roster

Use the effective date of the roster and the actual capture timestamp. These prompts collect values from the operator; no example date or snapshot ID is implied.

```sh
STORE=data/free
read -r -p 'Roster effective date (YYYY-MM-DD): ' AS_OF
read -r -p 'Capture timestamp (RFC3339 with timezone): ' CAPTURED_AT

screener --store "$STORE" refresh \
  --free-sec \
  --as-of "$AS_OF" \
  --captured-at "$CAPTURED_AT"
```

The command fetches the State Street SPY workbook by default and requires its effective date to match `--as-of`. Copy the published snapshot ID from its output, then screen that snapshot:

```sh
read -r -p 'Snapshot ID printed by refresh: ' SNAPSHOT_ID
screener --store "$STORE" run --snapshot "$SNAPSHOT_ID"
```

Copy the run ID from the output to inspect coverage or export a result:

```sh
read -r -p 'Run ID printed by run: ' RUN_ID
screener --store "$STORE" coverage --run "$RUN_ID"
screener --store "$STORE" export --run "$RUN_ID" --format csv --output results.csv
```

Use `screener --store "$STORE" explain --run "$RUN_ID" --ticker TICKER` to inspect a security's provenance and gaps. `screener --store "$STORE" verify --snapshot "$SNAPSHOT_ID"` checks stored hashes and references without network access. `screener --store "$STORE" replay --snapshot "$SNAPSHOT_ID" --output replay.json` writes the verified canonical snapshot offline. Use actual ticker symbols where `TICKER` is shown.

`--etf-holdings PATH` selects an explicit local CSV roster with `ticker,name,as_of`; its date must match `--as-of`. This is an operator-supplied roster and does not establish official index membership. `--index-only` captures the filing index but omits filing text, so evidence packs requiring filing text will lack that source.

For a later capture, use a new effective date and capture timestamp to publish a new immutable snapshot, then screen its returned ID. Existing snapshots and runs remain available for replay and comparison. Offline `derive-sec` is a separate workflow for mapping Company Facts already captured in a compatible parent snapshot; it does not acquire new data and will not derive from a parent that already declares a financial basis:

```sh
read -r -p 'Parent snapshot ID with captured SEC Company Facts: ' PARENT_ID
read -r -p 'Derivation timestamp (RFC3339 with timezone): ' DERIVED_AT
screener --store "$STORE" derive-sec --snapshot "$PARENT_ID" --captured-at "$DERIVED_AT"
```

Screen the derived child using the child ID printed by `derive-sec`. The mapper reuses content-addressed raw payloads and performs no network request.

## Interpret price and split coverage

Alpaca historical bars can provide unadjusted daily USD closes for the requested listed symbol and date. A raw close can be retained when its source, date, currency, and security identity are established. Alpaca's corporate-actions documentation describes events and pagination but does not promise a complete history; it also warns that events may be delayed. The snapshot therefore records returned split events and an explicit incomplete coverage boundary/limitation; an empty event list is not proof that no splits occurred. Split-dependent share-basis valuation, price-to-value comparison, and price-trigger eligibility remain unavailable until split history is complete. A raw price observation is not itself a valuation-eligible price. See [corporate actions](https://docs.alpaca.markets/us/reference/corporateactions-1).

For current SEC-basis snapshots, the screen may also report `same_accession_one_year_share_change` when the latest annual filing contains exact diluted weighted-average share values for the latest and immediately prior fiscal year in that same accession. Both annual periods must be contiguous, unit-consistent and unambiguous. This is an issuer-reported one-year share-count comparison, not class-specific dilution; it is informational and does not replace the multi-year policy check. It does not establish a current-price share basis or unlock per-share valuation. The source values and accession provenance are stored in the snapshot manifest's SEC annual record under `same_accession_share_periods`; they are not part of the canonical `sec_financial_facts` SQL projection. Older snapshots that predate this field do not acquire the comparison during replay.

On the frozen 2026-12-02 SEC universe, release 0.2.5 derived child `6376670df39f81ecf167a0d4906034a8ce158a3e17916328e162174cb75447ba` from parent `f6e03706cdac53277e6d5b4e89ce39a804e04aa97cb12e4eac8cd0364013ff73`, then screened it as run `499080f3d5b5c2012876318ffb0f98b39bbaecd57e38394757fb7c5ed5cd3d82`. The new comparison was available for 455 distinct issuer records and 458 listed security rows. All 504 securities remained `data_incomplete`: the snapshot has no price observations and no complete split history. The new metric did not alter the existing flags or unlock a price-dependent result. This is a measured one-year disclosure count, not a claim that SEC data supplies every required market or valuation input.

Check `coverage`, `explain`, and the exported snapshot for per-security and run-level gaps. Missing credentials, missing prices, throttling, incomplete split history, unavailable filings, or unmapped SEC facts remain explicit; do not infer a zero, a no-split history, or a complete value from missing data. On HTTP 429, the collector records an in-memory per-service cooldown. Later requests to that service are skipped while the deadline is active; a long refresh may resume after it expires. A parseable `Retry-After` up to 900 seconds is honored; a missing or malformed header uses the 60-second default. A delay beyond that bound disables the service for the rest of the current refresh. Cooldowns are process-local and are not stored across invocations or coordinated between concurrent processes. After a 429, do not immediately restart: if the failure receipt says `provider cooldown set to N seconds`, wait at least N seconds from that receipt; if it says the provider was disabled for an unrepresentable delay, the actual wait is unknown to the saved receipt, so confirm the current allowance with the provider before another refresh.

## Read-only SQLite inspection

The store's SQLite schema v3 includes `sec_financial_facts`, `security_observations`, `security_splits`, and `snapshot_gaps`. `subject=''` in `snapshot_gaps` denotes a run- or universe-level gap. The following read-only queries were checked against the current schema and the derived-store projection. The `sqlite3` shell is an optional external client; it is not a repository dependency.

```sh
read -r -p 'Snapshot ID to inspect: ' SNAPSHOT_ID
sqlite3 -readonly "$STORE/index.sqlite3" <<SQL
.parameter init
.parameter set :snapshot_id "$SNAPSHOT_ID"
SELECT ticker, period_end, field, state, amount, unit, source, accession
FROM sec_financial_facts
WHERE snapshot_id = :snapshot_id
ORDER BY ticker, period_end, field;

SELECT ticker, price_state, price_amount, price_unit, price_date,
       split_coverage_state, split_coverage_from, split_coverage_through,
       split_event_count, financial_basis
FROM security_observations
WHERE snapshot_id = :snapshot_id
ORDER BY ticker;

SELECT ticker, split_date, numerator_amount, numerator_state,
       numerator_observation_json, denominator_amount, denominator_state,
       denominator_observation_json, split_json
FROM security_splits
WHERE snapshot_id = :snapshot_id
ORDER BY ticker, split_date;

SELECT subject, dataset, code, detail
FROM snapshot_gaps
WHERE snapshot_id = :snapshot_id
ORDER BY subject, dataset, code, detail;
SQL
```

These queries inspect indexed provenance and coverage. They do not replace `verify`, and the immutable store should not be edited directly.
