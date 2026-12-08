# Weekly run: free data, Filter 4, AI review

Once a week, one command fetches fresh free data, runs the revised Filter 4 over every S&P 500 holding and writes a report. A Claude session then answers the questions the code could not settle. Rust computes every number and sets every status. The AI only adds notes.

## One-time setup (all free)

| What | Where | Environment variable |
| --- | --- | --- |
| SEC contact (required) | Your name and a monitored email. SEC refuses requests without an email. | `SEC_USER_AGENT="Your Name you@example.com"` |
| Alpaca keys (prices) | Sign up at alpaca.markets, open a **paper** account, create an API key pair. Free Basic plan: daily and monthly bars since 2016, 200 calls/minute. Personal use only. | `APCA_API_KEY_ID`, `APCA_API_SECRET_KEY` |
| FRED key (yields, CPI) | fred.stlouisfed.org → My Account → API Keys | `FRED_API_KEY` |

**Easiest:** put the four `KEY=value` lines in a file named `keys.env` in the repo root, the folder you run `screener` from. The screener reads it automatically. Environment variables, if set, take precedence. `keys.env` is git-ignored. A different path can be given with `SCREENER_KEYS_FILE=/path/to/file`; `.env.screener` is also read.

Without Alpaca keys every company is `data_incomplete` (no price). Without a FRED key there is no investment-grade yield, so the FCF hurdle and earnings-yield anchor cannot be applied.

Build once: `cargo build --locked --release --bin screener`.

## The weekly command

```sh
screener --store data/free weekly            # or add --as-of 2026-12-11
```

`--as-of` is the date of the SPY holdings file and the price date. It defaults to the last trading day before today. The command:

1. Captures the State Street SPY holdings, SEC Company Facts and filing index and text, Alpaca daily and completed monthly closes, and FRED's IG effective yield, CPI, and 10-year and 3-month Treasury constant maturities. It publishes one immutable snapshot.
2. Runs Filter 4 and writes `data/free/weekly/2026-12-11/`:
   - `report.md`: the human summary
   - `f4.json`: every number, gate and status for every company
   - `review-items.json`: the questions for the AI pass
3. Compares with the most recent earlier report when the engine, rule schema and policy match.

Optional flags:

- `--cape 38.2 --cape-source "Shiller, Nov 2026"`: record an unverified CAPE diagnostic. The market stance and premium exception use separately reviewed index-level values for the screen date.
- `--index-only`: skip filing text. This is faster, but research packs then lack filing text.
- `--etf-holdings roster.csv`: use your own `ticker,name,as_of` roster instead of the SPY workbook.

To rerun Filter 4 on an existing snapshot without fetching anything:

```sh
screener --store data/free f4 --snapshot ID --output-dir DIR --context owner-review.json
```

Omit `--context` for the initial screen. Use `--previous OLD/f4.json` for a comparable earlier report.

To recover quarterly filing evidence for an existing live SEC snapshot while keeping the roster and prices:

```sh
screener --store data/free refresh-sec-quarters --snapshot ID
screener --store data/free derive-sec --snapshot SUPPLEMENT_ID --captured-at TIMESTAMP
screener --store data/free f4 --snapshot DERIVED_ID --output-dir DIR
```

The supplement captures primary quarterly filings already indexed by the parent as of its price date. The offline remap adds values supported by those filings and preserves the full payload history.

For an issuer missing comparable annual cash flows or capital spending, fetch the original annual filing bodies and their known amendments from the same archived filing index:

```sh
screener --store data/free refresh-sec-history --snapshot ID --ticker TYL,AMD --periods 3
```

Remap the resulting snapshot with `derive-sec`. The annual mapper can use confirmed comparative columns for the exact fiscal period and operating scope. Company Facts is retained for standardized company-wide data. Individual filings supply evidence that the aggregate API omits, including class-level cover facts and detailed notes.

When the dated snapshot already contains the ExxonMobil successor's September 2026 10-Q, adding `XOM` to the targeted history request also captures the predecessor's SEC Company Facts and filing index. The remap incorporates predecessor annuals only after verifying the SEC filing's continuity and one-for-one share exchange. Current shares and balances come from the successor. The predecessor's filings and facts retain their original SEC identifiers.

SEC, Alpaca, and FRED acquire their inputs concurrently once the roster is known. SEC and Alpaca each use up to eight request workers. FRED has four series. All workers for a provider share one pacing and cooldown gate per refresh. The bundled policy spaces SEC starts by 105 ms, Alpaca by at least 305 ms, and FRED by at least 505 ms. Schedule overlapping refreshes only when their aggregate traffic stays within the provider quotas.

## The AI review pass

Open a Claude session in the repo and ask it to run the `weekly-review` skill on `data/free/weekly/<date>`. It reads `report.md` and `review-items.json` and researches each question from the filings and the web. It writes `review-answers.json`, then runs:

```sh
screener --store data/free f4-answers --dir data/free/weekly/2026-12-11 --answers review-answers.json
```

The command checks each answer against the exact `f4.json` it was written for (SHA-256) and re-renders the report with the frozen prior week. Each update preserves the previous report bundle in the hidden `.DATE.f4-history` sibling directory. The dated directory points to the current complete bundle. Use a dedicated directory for a new output. A separate owner review is the input that can clear a blocking decision.

### Owner review

Supply a local JSON file with the snapshot ID and policy hash from the current `f4.json`, the reviewer name, and the evidence actually reviewed. Each judgment carries a reference to the corresponding filing, data provider or signed working paper. Rates and margins are fractions. CAPE is a multiple.

```json
{
  "snapshot_id": "<full snapshot_id from f4.json>",
  "policy_hash": "<full policy_hash from f4.json>",
  "reviewer": "<owner name>",
  "market": {
    "as_of": "<screen date>",
    "cape": {"value": "38.2", "reference": "<dated Shiller observation>"},
    "sp500_earnings_yield": {"value": "0.045", "reference": "<dated S&P 500 index evidence>"}
  },
  "securities": {
    "<ticker>": {
      "certainty": {"value": "b", "reference": "<Filters 1–3 assessment>"},
      "valuation": {"value": {}, "reference": "<cycle and maintenance capex review>"},
      "risk": {
        "value": {"maximum_price_to_value": "0.55", "preserve_margin_under_shock": true},
        "reference": "<Filter 5 risk and stress judgment>"
      },
      "mispricing": {
        "value": {
          "cause": "forced_selling",
          "rationale": "<what caused the disconnect>",
          "closing_mechanism": "<what could close it>"
        },
        "reference": "<reviewed cause and closing evidence>"
      },
      "alternatives": {"value": "approved", "reference": "<dated risk and opportunity comparison>"}
    }
  }
}
```

The values above are illustrative. An empty valuation object means the owner reviewed the filed amounts and accepted the modeled maintenance estimate. Leave fields out when evidence is unavailable. The revised price screen also runs during `screener run` for live snapshots. Pass the same file as `--f4-context owner-review.json` to freeze it with the seven-filter decision inputs.

## Scheduling on your computer (cron)

1. Create `.env.screener` in the repo root (the repository ignores `.env` and `.env.*`):

   ```sh
   export SEC_USER_AGENT="Your Name you@example.com"
   export APCA_API_KEY_ID="..."
   export APCA_API_SECRET_KEY="..."
   export FRED_API_KEY="..."
   ```

2. `crontab -e` and add (Saturday 07:00 local; the machine must be on):

   ```cron
   0 7 * * 6  cd /path/to/Stock-Screenings && . ./.env.screener && ./target/release/screener --store data/free weekly >> data/free/weekly.log 2>&1
   ```

Without `--as-of`, `weekly` uses the last trading session before today from the bundled NYSE calendar, which is Friday for a Saturday run and skips holidays. That is also the date of the SPY holdings file State Street publishes. Fresh runs download filing bodies. Later runs reuse hash-verified annual and quarterly reports, proxies, and amendments from the latest published live snapshot when the SEC index points to the same accession and document path. Company Facts and filing indexes stay live. Cached receipts retain their original retrieval time.

On Sunday, open Claude in the repo and say "run the weekly-review skill on data/free/weekly/<date>".

## What the report contains

- **Bottom line:** what passes, or the cash recommendation (T-bill and IG yields).
- **Market:** IG yield, 10-year, T-bill, CAPE, the index earnings yield, defensive or normal stance, and the FCF hurdle in force.
- **Passes Filter 4:** price, certainty- and risk-adjusted trigger, intrinsic value, and supporting comparisons.
- **Watchlist:** up to 25 names with a computed entry threshold, their timing state and their unresolved cross-checks.
- **Questions the code cannot settle:** blocking first, with AI notes once attached.
- **Changes since last week.**
- **Value traps:** cheap names failing a gate, and which gate.
- **Coverage:** status counts and the most common missing inputs.

The exact formulas are in [FILTER4.md](FILTER4.md).
