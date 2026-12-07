# Filter 4, as computed

This is how `src/filter4.rs` turns the owner's revised Filter 4 ([text](FILTER4_REVISED.txt)) into arithmetic. All math is checked decimal arithmetic with no floats, no clock and no network. Every threshold is in `policy.toml` under `[filter4]`, unless the line says it reuses another policy value. Same snapshot, policy and flags give byte-identical `f4.json`.

## Inputs

Annual statements come from SEC Company Facts on the free route (`weekly` or `refresh --free-sec`). The paid FMP refresh does not collect the cash-flow fields, Treasury yields or monthly prices, so its snapshots come out `data_incomplete` here. Only USD periods are used, and the last ten fiscal years.

| Field | SEC concepts (first present wins where listed) |
| --- | --- |
| Operating cash flow | `NetCashProvidedByUsedInOperatingActivities`, then `…ContinuingOperations` |
| Total assets | `Assets` |
| Dividends paid | `PaymentsOfDividendsCommonStock`, then `PaymentsOfDividends` |
| Buybacks | `PaymentsForRepurchaseOfCommonStock` |
| Share issuance | `ProceedsFromIssuanceOfCommonStock`, then `ProceedsFromStockOptionsExercised` |

These five are kept out of the existing fiscal-period anchor check, so they cannot change how the original twenty fields map. Each must still carry the same period start as the anchor fields, or it is recorded as ambiguous. Market cap = latest Alpaca close × latest diluted weighted shares × any split ratio dated after that annual report's **filing date** and on or before the price date. A 10-K already restates shares for a split between year-end and filing, so those splits are not applied again. Alpaca does not certify its split history as complete, so the recorded split events are cross-checked against Alpaca's raw ÷ split-adjusted monthly closes. The check covers the window from the month before the filing month to the price month, which catches a split later in the filing month and ignores splits after a backdated price date. It runs for the latest report (a disagreement over 2% makes the company `data_incomplete`) and for the dilution window (a disagreement makes that gate uncomputable). Companies with a disagreement are left out of every universe ranking, the CAPE and the peer medians. Only when that cross-check is impossible (no complete monthly history) does the result carry a caveat and, near the trigger, a share-basis question. Enterprise value = market cap + debt + finance leases + minority interest − cash − short-term investments. A missing lease or minority line counts as zero and is named as a caveat.

## Step 0: value pre-check

Five cheapness metrics, ranked as percentiles across standard (non-financial) companies, one listing per issuer:

| Metric | Formula | Weight |
| --- | --- | --- |
| Normalized FCF yield | mean(OCF − capex, last 5 years) ÷ market cap | 2 |
| OCF yield | latest OCF ÷ market cap | 1 |
| EBITDA / EV | (operating income + D&A) ÷ EV, EV > 0 | 1 |
| Normalized earnings yield | mean(real net income, 5–10 years) ÷ market cap | 1 |
| Net payout yield | (dividends + buybacks − issuance) ÷ market cap | 1 |

Equal values share one percentile (the mean of their positions). The composite is the weighted mean of the available percentiles, and needs FCF yield plus at least 3 metrics. A company passes the pre-check when it ranks in the cheapest third and its normalized FCF yield is at least max(6%, IG + 1.5 points). Banks, insurers, REITs and broker or credit businesses are not ranked on FCF; they go straight to review. They are identified from the policy's industry map or the SEC SIC code: 6020–6036 bank, 6310–6399 insurer, 6798 REIT, other 6100–6299 classification required.

Value-trap gates (any fail → `value_trap`):

| Gate | Rule |
| --- | --- |
| Cash profitability | (OCF + interest expense) ÷ total assets in the top half of the universe |
| Cash conversion | 3-year mean FCF ≥ 80% of 3-year mean net income; negative earnings go to review |
| Accruals | (net income − OCF) ÷ total assets not in the worst third |
| Dilution | diluted shares (split-adjusted) up ≤ 2% a year compounded over 3 years. A larger rise goes to review if acquisitions in the window were ≥ 10% of assets (accretive?), or if shares rose ≥ 80% (possible unrecorded split). Otherwise it fails. |
| Asset growth | not in the top fifth, unless acquisitions ≤ 25% of the asset increase and ROIC > cost of capital. Flat or shrinking assets always pass. |

## Step 1: intrinsic value (Greenwald)

- **NCAV** = current assets − total liabilities, per share (floor; `net_net` when price ≤ NCAV).
- **Earnings power value**: for each of the last 7–10 years, take OCF + interest × (1 − tax) − maintenance capex, where maintenance capex = min(capex, D&A). Restate each year to current dollars with CPI, average them, divide by the cost of capital (`valuation.operating_discount_rate`), then subtract net claims once. FCF below 80% of net income raises a review question asking what explains the gap.
- **Growth value** only if EPV > invested capital (equity + net claims, the reproduction-cost proxy) and ROIC > cost of capital: V = NOPAT × (1 − g/ROIC) ÷ (r − g). Here NOPAT = EPV × r, and g is the real revenue CAGR (decimal bisection, no floats), floored at 0 and capped at 4%. The growth lens raises a blocking "Filter 6 must pass" item.
- The **reproduction cost** itself is a judgment call and is always a review question for passes and watchlist names.

## Step 2: margin of safety

Trigger = 0.66 × value (`margin.provisional_cap`). The certainty tiers from the research workflow can tighten this later. The report shows whether price ≤ 0.75 × value (`margin.value_shock`), the "wrong by 25%" test. The market is **defensive** when CAPE > 30 or the index earnings yield < the 10-year Treasury. Defensive turns off the P/E quality exception.

## Step 3: anchors

| Anchor | Rule | Effect |
| --- | --- | --- |
| Normalized FCF yield | ≥ max(6%, IG + 1.5) | blocks (pre-check) |
| Earnings yield vs IG | normalized earnings yield − IG ≥ `valuation.required_ig_spread` | caveat (owner choice); set `earnings_yield_anchor_blocks = true` to make it `anchor_failed` |
| Normalized P/E | ≤ 15. Above it: a caveat; from 15–20 with FCF yield ≥ 5% in a non-defensive market, also a non-blocking question (are F1 and F2 strong?) | caveat and question |
| EV/EBIT | current vs median of the company's own fiscal-year-end values (raw month-end close × that year's shares) and vs the industry median | reported |
| Net payout yield | > 0 | reported |
| P/E × P/B | ≤ 22.5; not applied when buybacks ≥ 3% of market cap or goodwill + intangibles ≥ 40% of assets | reported |
| Asset coverage | price / tangible book beside return on tangible equity | reported |

## Steps 4–5 and timing

- **Mispricing:** the code supplies signals (depressed earnings: latest < 70% of the cycle average; complexity). The explanation is a blocking review question for every pass.
- **Alternatives:** FCF yield spread over IG, the T-bill, and the median passing company. With no passes, the report states the cash alternative.
- **Entry timing:** a pass in the weakest fifth of 12-month split-adjusted returns becomes `watch_trend`. Recheck it monthly. The trend counts only when the monthly history is complete and its last bar is in the price date's month.

## Missing data

Missing never counts as passing:
- No IG yield means the FCF hurdle cannot be applied, so the company is `data_incomplete`. The tool does not fall back to the bare 6%.
- A value-trap gate that cannot be computed makes the company `data_incomplete`, naming the gate.
- Untagged acquisition spending is unknown, not zero, so top-fifth asset growth, or dilution above the limit, with unknown acquisitions goes to review.
- Missing-gate checks run before the cheapness cut, so an uncomputable gate is `data_incomplete` at any price.
- A fiscal year without a CPI reading makes the company `data_incomplete` (real cycle averages are impossible without it).
- Unreported interest expense or short-term investments are used as zero, with a named caveat on the company.

## Statuses, best first

`pass` → `watch_trend` → `watch_price` → `review_required` → `anchor_failed` → `value_trap` → `screened_out` → `data_incomplete`. A lower price, all else equal, never gives a worse status (tested in both defensive and normal markets). Blocking gate questions are raised only for companies still in contention after the earnings-power and anchor checks.

## Calls made in code (change in policy if you disagree)

- Cash-based operating profitability uses OCF + interest expense as the cash proxy (OCF is after interest under US GAAP).
- Untagged dividend, buyback or issuance lines count as zero in net payout yield, with a caveat, when the cash-flow statement exists.
- Invested capital stands in for reproduction cost in the growth test; the real reproduction cost is left to the owner.
- Fewer than 30 rankable companies means no universe ranks, so results are `data_incomplete`, never a pass.
- An unknown market stance (missing CAPE or yields) counts as defensive, so no P/E quality exception is granted.
- Reproduction-cost and share-basis questions are raised only for passes, blocked results and watchlist names within the research band (price ≤ 1.25 × trigger, `margin.research_band`), to keep the weekly AI pass small.
