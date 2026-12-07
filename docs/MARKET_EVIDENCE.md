# Market evidence receipts

Market evidence is captured separately from screen snapshots. A receipt preserves provider responses and their parsed price and split observations; it is not fed into a screener run automatically. Use the receipt to review source values and coverage before deciding whether they are suitable for a later workflow.

The command's `--store` argument remains the parent store root. Market-evidence receipts and their raw response objects are saved under `<store>/market-evidence/`; keep backups of the parent store rather than copying only the receipt index.

## Capture one security or a dated roster

Set `--as-of` to the exact daily-bar date to capture and `--from` to the start of the split-event request. Use an explicit provider set and capture timestamp when you need repeatable request inputs. When `--captured-at` is omitted for a single-symbol request, the CLI records its current UTC time. A supplied timestamp may be fixed in the past but cannot be in the future; roster runs use a fixed timestamp so resumed rows share one capture identity. The date is not a promise that each provider can return that date: if a provider has no exact-date close, the receipt records it as unavailable instead of substituting an older bar.

```sh
STORE=data/free
read -r -p 'Ticker: ' SYMBOL
read -r -p 'Split lookback start (YYYY-MM-DD): ' SPLIT_FROM
read -r -p 'Exact close date (YYYY-MM-DD): ' AS_OF
read -r -p 'Capture timestamp (RFC3339 with timezone): ' CAPTURED_AT

screener --store "$STORE" market-evidence \
  --symbol "$SYMBOL" \
  --from "$SPLIT_FROM" \
  --as-of "$AS_OF" \
  --captured-at "$CAPTURED_AT" \
  --provider fmp \
  --provider twelve-data \
  --provider eodhd
```

For roster mode, supply a dated CSV with the exact ordered header `ticker,name,asset_type,as_of`. Each row's date must equal `--as-of`; the file is limited to 2 MiB and 5,000 rows. Keep the roster and its source with the receipt. The CSV is an operator-supplied list; it does not prove index membership. `--captured-at` is required for resumable roster capture. `--request-budget` is a hard cap and must be at least `2 × distinct equity tickers × selected providers` before any request is made. The bounded market-evidence path makes at most one close request and one split request per selected provider and distinct ticker, without pagination or retries; a failed response is retained as a gap. A 429 stops the affected provider immediately and persists its hold; too-small budgets are rejected before network access.

```sh
read -r -p 'Dated roster CSV path: ' ROSTER_CSV
read -r -p 'Maximum provider requests: ' REQUEST_BUDGET

screener --store "$STORE" market-evidence \
  --roster-csv "$ROSTER_CSV" \
  --request-budget "$REQUEST_BUDGET" \
  --from "$SPLIT_FROM" \
  --as-of "$AS_OF" \
  --captured-at "$CAPTURED_AT" \
  --provider twelve-data \
  --provider eodhd
```

Set credentials through the process environment: `FMP_API_KEY`, `TWELVE_DATA_API_KEY`, and `EODHD_API_KEY`. The provider option restricts which services are selected; without it the command selects all three. A missing key is recorded as `NotConfigured` without sending a request. `FMP_API_KEY` may require a paid plan for the requested history. The optional `--demo` mode is limited to provider-approved AAPL examples from Twelve Data and EODHD; it is not available for roster captures. Do not put key values in command arguments, CSVs, or checked-in files.

The HTTP collector applies a provider cooldown after 429 responses. It uses `Retry-After` up to 900 seconds, or a 60-second default when that header is absent or invalid. Ordinary per-provider spacing is waited out automatically and is not treated as a provider 429. A delay that cannot be represented within this bound creates a persisted indefinite provider hold; the actual wait is unknown. Inspect the response and provider limits before deliberately clearing it:

```sh
screener --store "$STORE" market-evidence-clear-cooldown --provider twelve-data
```

A provider cooldown can leave a receipt with explicit gaps. The request cap is checked before network access; an insufficient cap rejects the roster before partial capture begins.

## Replay, compare, and refetch later

Keep the receipt identifier printed by capture. Replay verifies and exports the captured receipt offline; it does not contact providers. Compare two receipts offline to inspect value and coverage changes.

```sh
read -r -p 'Receipt ID to replay: ' RECEIPT_ID
screener --store "$STORE" market-evidence-replay --receipt "$RECEIPT_ID"

read -r -p 'Earlier receipt ID: ' LEFT_RECEIPT
read -r -p 'Later receipt ID: ' RIGHT_RECEIPT
screener --store "$STORE" market-evidence-compare \
  --left "$LEFT_RECEIPT" \
  --right "$RIGHT_RECEIPT"
```

For a roster receipt, replay its roster-run ID with `--roster`; this verifies the roster and member-to-receipt links and reports captured, excluded, failed, blocked, and pending counts:

```sh
screener --store "$STORE" market-evidence-replay --receipt "$ROSTER_ID" --roster
```

Roster rows remain pending until recorded. A roster is complete only when all expected rows are resolved and none are failed, blocked, or pending. An interrupted run therefore remains incomplete and can be resumed/verified without pretending unprocessed rows were covered.

To check data a year later, preserve and replay the original receipt first. Then issue a new capture using the **same** symbol or roster, provider set, `--from`, and historical `--as-of`, with a new capture timestamp. Compare the new receipt with the archived one. This shows what the provider returned on each capture; it does not establish that the provider retains every date or that its historical response is immutable. Retain separate copies of the store, roster, and capture output before upgrades or cleanup. A new capture must never overwrite the original receipt.

Use explicit providers and date bounds for both captures. The manifest is deterministic for identical request inputs and response payloads, but provider corrections, revised history, and capture timestamps can produce a different receipt. Pass the same provider values, symbol or roster, date bounds, and adjustment mode when reproducing a capture. The comparison is an audit of captured evidence, not a historical price reconstruction.

## What a price or split observation means

The parser accepts only a close dated exactly `--as-of`. It preserves the raw decimal, provider symbol metadata when returned, request symbol when the response does not echo one, currency evidence, adjustment basis, response hash, retrieval timestamp, and JSON pointer. Twelve Data is queried with `interval=1day`, `adjust=none`, and an exclusive end date of the calendar day after `--as-of`; both quote and split parsers still reject rows dated after the requested as-of date. Its response does not echo the adjustment request, so the raw basis is request-backed. EODHD uses `close`, not `adjusted_close`; its `.US` market suffix is retained as request-derived currency context when the response omits currency.

FMP's non-split-adjusted endpoint returns its documented `adjClose` field. The receipt preserves that source-field basis, but FMP does not report currency on this route; the amount is therefore not marked usable as a raw USD close until currency is independently established.

Split ratios are stored as new shares over old shares. Twelve Data's `from_factor/to_factor` supplies that share multiplier; its separate `ratio` is the inverse price-adjustment ratio and is checked for consistency. EODHD's `split` field is parsed as `new_shares/old_shares`.

The AAPL parser control has a 7-for-1 split dated 2014-06-09 and a 4-for-1 split dated 2020-08-31. These values test parsing and ratio direction only. A short response, empty split list, API error, or successfully paginated query does not prove that no other splits occurred. The current provider responses do not certify complete split-history coverage; receipts must keep that coverage unverified. Do not use them to unlock split-dependent per-share valuation or price triggers.

Provider limitations also apply to closes. Twelve Data's response must identify the requested common stock, USD currency, and daily interval. EODHD's response array does not echo a symbol or timezone, so the captured request subject and `.US` request suffix remain part of its provenance. Error responses, invalid or conflicting duplicate rows, unsupported currency or adjustment, and missing exact-date closes are typed unavailable states. A stored raw number is not automatically valuation-eligible.

## Provider references

- [Twelve Data time series](https://twelvedata.com/docs/market-data/time-series) and [splits](https://twelvedata.com/docs/fundamentals/splits)
- [EODHD end-of-day API](https://eodhd.com/financial-apis/api-for-historical-data-and-volumes) and [splits API](https://eodhd.com/financial-apis/api-splits-dividends)
- [FMP historical EOD non-split-adjusted endpoint](https://site.financialmodelingprep.com/developer/docs/stable/historical-price-eod-non-split-adjusted)

Check the current provider documentation and entitlements before expanding a capture beyond these narrow examples. API limits and demo permissions can change. Provider errors and gaps remain part of the receipt.
