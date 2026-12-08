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

1. Captures the State Street SPY holdings, SEC Company Facts and filing index and text, Alpaca daily and monthly closes, and FRED's IG yield, CPI, 10-year Treasury and 3-month T-bill. It publishes one immutable snapshot.
2. Runs Filter 4 and writes `data/free/weekly/2026-12-11/`:
   - `report.md`: the human summary
   - `f4.json`: every number, gate and status for every company
   - `review-items.json`: the questions for the AI pass
3. Compares with the most recent earlier week and lists every status change.

Optional flags:

- `--cape 38.2 --cape-source "Shiller, Nov 2026"`: use Shiller's published CAPE. Without it, CAPE is computed from the screened companies (total market cap ÷ total 10-year average real earnings). The two differ somewhat because the S&P weights by float.
- `--index-only`: skip filing text. This is faster, but research packs then lack filing text.
- `--etf-holdings roster.csv`: use your own `ticker,name,as_of` roster instead of the SPY workbook.

To rerun Filter 4 on an existing snapshot without fetching anything: `screener f4 --snapshot ID --output-dir DIR [--previous OLD/f4.json]`.

## The AI review pass

Open a Claude session in the repo and ask it to run the `weekly-review` skill on `data/free/weekly/<date>`. It reads `report.md` and `review-items.json` and researches each question from the filings and the web. It writes `review-answers.json`, then runs:

```sh
screener --store data/free f4-answers --dir data/free/weekly/2026-12-11 --answers review-answers.json
```

The command reuses the same previous week as the original run (saved as `previous-f4.json`). It checks every answer against the exact `f4.json` it was written for (SHA-256), rejects unknown or duplicate items and over-long answers, and re-renders `report.md` with the notes under each question. **Statuses never change from an AI answer.** Blocking questions stay blocking until you decide. Use `screener decision` in the existing research workflow for anything you act on.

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

Without `--as-of`, `weekly` uses the last trading session before today from the bundled NYSE calendar, which is Friday for a Saturday run and skips holidays. That is also the date of the SPY holdings file State Street publishes. The full refresh with filing text takes a while (SEC allows 5 requests a second across about 500 companies), so leave it an hour.

On Sunday, open Claude in the repo and say "run the weekly-review skill on data/free/weekly/<date>".

## What the report contains

- **Bottom line:** what passes, or the cash recommendation (T-bill and IG yields).
- **Market:** IG yield, 10-year, T-bill, CAPE, the index earnings yield, defensive or normal stance, and the FCF hurdle in force.
- **Passes Filter 4:** price, trigger (0.66 × value), value, basis (earnings power or growth).
- **Watchlist:** the 25 nearest to trigger, and names waiting on the 12-month trend.
- **Questions the code cannot settle:** blocking first, with AI notes once attached.
- **Changes since last week.**
- **Value traps:** cheap names failing a gate, and which gate.
- **Coverage:** status counts and the most common missing inputs.

The exact formulas are in [FILTER4.md](FILTER4.md).
