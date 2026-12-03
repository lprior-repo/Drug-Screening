# S&P 500 Seven-Filter Screener: Build Spec

Dec 2, 2026 · @Lewis

## Purpose and operating model

The tool screens every S&P 500 member against the seven-filter framework and produces a research shortlist with trigger prices. It does not produce buy recommendations, and the final judgment on any company stays with you.

Three parties each have one job.

| Party                | Job                                                                        | Never does                                |
| -------------------- | -------------------------------------------------------------------------- | ----------------------------------------- |
| Rust binary          | Fetches data, computes every number, applies every rule, sets every status | Calls a model                             |
| Claude, in a session | Answers framework questions from evidence packs, with quoted evidence      | Sets a status, or changes a number        |
| You                  | Maintain the policy file, review finalists, own the variant view           | Override a result without a logged reason |

**Reproducibility contract.** The same snapshot, policy file, ingested answers and binary version produce byte-identical results. A replay makes no network request and reads no model output that is not already stored.

**Expected output.** A pass rate of 0.1% to 0.8% means 0 to 4 companies are ready in any run. An empty ready list is a valid result. The main product is the watchlist: quality-assessed companies with the price at which each becomes actionable.

## Locked decisions

These were agreed in conversation and should not be reopened during the build.

| Decision              | Choice                                                                                                                                         |
| --------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------- |
| Where the AI runs     | Inside Claude sessions, with no API key. One company per subagent, so the main session never reads a filing.                                   |
| Value lenses          | Two: a no-growth value and a growth-credit value. A company advances if it is cheap on either.                                                 |
| Margin of safety      | Price at or below 66% of value on both lenses, tighter for lower certainty tiers.                                                              |
| Growth                | The growth lens makes Filter 6 mandatory for that company.                                                                                     |
| Universe              | Every member. Banks, insurers and REITs get a simple sector value in version 1.                                                                |
| Data                  | Paid feed (Financial Modeling Prep Premium) for fundamentals, prices and constituents. SEC filings for text evidence. FRED for yields and CPI. |
| Graham anchors        | Advisory flags. They never gate.                                                                                                               |
| Numeric quality rules | Flags the AI must address. They never reject on their own.                                                                                     |
| 25% value shock       | Reported with the remaining cushion. Not a gate.                                                                                               |
| Unknown answers       | Never treated as a failure.                                                                                                                    |
| Out of version 1      | Historical backtesting and a liquidation-value model.                                                                                          |

## Pipeline and statuses

Five stages run in a fixed order. Only a confirmed failure with verified evidence removes a company.

| Stage                                                  | Who            | Covers                                                                  | Can it reject?                                              |
| ------------------------------------------------------ | -------------- | ----------------------------------------------------------------------- | ----------------------------------------------------------- |
| 1. Compute metrics, values, flags, stress tests        | Rust           | Every member, every run                                                 | Only via your circle-of-competence file, which starts empty |
| 2. Light card: a subset of Filters 1 to 3              | Claude session | Every member, once per annual filing, in priority order across sessions | Only on a failure backed by a verified quote                |
| 3. Price gate                                          | Rust           | Every member, every run                                                 | No. Above trigger goes to the watchlist                     |
| 4. Deep questionnaire: every question in the framework | Claude session | Companies priced at or below 125% of trigger                            | Same rule as stage 2                                        |
| 5. Decision                                            | You            | Companies that clear stage 4                                            | Yes                                                         |

The stage order maps to the framework's flow. Filters 1 and 2 are a hard stop, then Filter 3, then Filter 4 routes to the watchlist. Filter 5 is required, Filter 6 applies under the growth lens, and Filter 7 comes before any purchase.

### Statuses

| Status             | Meaning                                                          | What moves it                           |
| ------------------ | ---------------------------------------------------------------- | --------------------------------------- |
| Data incomplete    | Missing, stale or conflicting data blocks a reliable calculation | A refresh that fills the gap            |
| Needs research     | No light card yet, or too many unknown answers                   | A session that ingests a card           |
| Rejected           | A hard-stop filter failed with verified evidence                 | A new annual filing re-queues the card  |
| Watchlist          | No confirmed failure, price above trigger                        | Price falling to the research band      |
| Deep review        | Inside the research band, questionnaire not complete             | A session that ingests the deep answers |
| Ready for decision | All required filters pass and price is at or below trigger       | Your decision                           |

A company keeps every blocking reason, even though it shows one status. Companies in Needs research still show a provisional trigger price and distance to it, so research can be ordered by price.

## Data and snapshots

Every run reads from one immutable snapshot, and only the refresh command touches the network.

| Dataset                                              | Source                                                                      | Used for                          |
| ---------------------------------------------------- | --------------------------------------------------------------------------- | --------------------------------- |
| Index membership, share classes, sector and industry | Financial Modeling Prep, cross-checked against an S&P 500 ETF holdings file | The universe                      |
| Annual statements, at least 10 fiscal years          | Financial Modeling Prep                                                     | All calculations                  |
| Closing prices, splits, diluted share counts         | Financial Modeling Prep                                                     | The price gate                    |
| Annual report and proxy statement text               | SEC EDGAR                                                                   | Evidence packs                    |
| Amended annual reports and non-reliance notices      | SEC EDGAR filing index                                                      | The restatement flag              |
| Investment-grade yield (series BAMLC0A0CMEY) and CPI | FRED                                                                        | The bond anchor and real earnings |

**Issuer and security are separate records.** Statements belong to the issuer. Price, trigger and status belong to each listed share class, so a company with two classes is analyzed once and priced twice.

**Refresh** fetches everything, hashes each payload and publishes a new snapshot atomically. A failed fetch is recorded against the affected company and never replaced with a zero or a default.

**Replay** runs against a named snapshot with no network access. The change report compares two runs and names the cause of each status change: price, new filing, policy edit or new answers.

**Provenance.** Each stored number keeps its source, fiscal period, unit, retrieval time, payload hash and any transformation applied.

**Reconciliation follows the funnel.** Feed figures are checked against the SEC's reported facts only for companies entering stage 4. Revenue, operating income, net income, share count, debt and cash must match within the policy tolerance, or the company becomes Data incomplete.

**Request limits.** SEC requests carry a declared user agent and run at 5 per second, under the SEC's ceiling of 10. Retries are bounded.

The feed returns the latest restated figures, not what was known on a past date. That is fine for current screening and is the reason backtesting is out of version 1.

## Deterministic calculations

Rust computes every number below from the snapshot and the policy file, in decimal arithmetic. Every default named here lives in the policy file.

### Normalization

- **Window:** the last 10 complete fiscal years. Fewer than 7 comparable years gives Data incomplete with the reason "insufficient history".
- **Real terms:** each year is restated to current dollars with CPI. The nominal series is stored beside it.
- **GAAP only:** reported operating income, never management's adjusted figures. Stock compensation stays an expense.
- **Tax:** one policy rate applied to operating income.
- **Share base:** the latest diluted share count, split-adjusted.

### Lens 1: no-growth value

1. Normalized operating income = 10-year average operating margin × latest fiscal-year revenue.
2. After-tax operating income = normalized operating income × (1 − tax rate).
3. Operating value = after-tax operating income ÷ discount rate.
4. Equity value = operating value + cash and short-term investments − debt − finance leases − preferred equity − minority interests.
5. Value per share = equity value ÷ diluted shares.

Maintenance spending is assumed equal to depreciation. The business is valued unlevered first and debt is subtracted once, in step 4.

### Lens 2: growth-credit value

1. Growth rate = the lower of the 5-year and 10-year real revenue growth rates, floored at zero and capped by policy.
2. Reinvestment rate = the 10-year median of (capital spending + acquisitions − depreciation) ÷ after-tax operating income, bounded between 0 and 0.9.
3. For the growth period, after-tax operating income grows at the growth rate. Each year's cash flow is that income × (1 − reinvestment rate).
4. After the growth period, the business is valued as no-growth: final-year after-tax operating income ÷ discount rate.
5. Both parts are discounted to today and bridged to equity value per share as in lens 1.

The growth rate and reinvestment rate both come from the same history, so growth is never credited without its cost.

### Sector values

| Group                                   | Value per share                                                                                                 |
| --------------------------------------- | --------------------------------------------------------------------------------------------------------------- |
| Banks, consumer finance, broker-dealers | Tangible book per share × (normalized return on tangible equity ÷ equity discount rate), with a capped multiple |
| Insurers                                | Book value per share × (normalized return on equity ÷ equity discount rate), with a capped multiple             |
| Equity REITs                            | Normalized funds from operations, less a maintenance allowance, ÷ equity discount rate                          |

The policy file maps each industry to a group. Payment networks, exchanges and asset managers use the two standard lenses. Sector values have no growth lens in version 1 and are labeled "simple sector value" in every output.

### Margin of safety and trigger price

- Trigger price = cap × value per share, computed for each lens.
- The cap depends on the certainty tier from the light card: 0.66 for tier A, 0.60 for tier B, 0.50 for tier C.
- Before a card exists, the trigger is provisional at 0.66 and labeled as such.
- The price condition passes when price is at or below the trigger on either lens. The output names the lens.
- The 25% shock is reported as value × 0.75 and the discount that remains at the current price.

### Advisory anchors

| Anchor                                      | Rule                                                                           | Not applicable when                         |
| ------------------------------------------- | ------------------------------------------------------------------------------ | ------------------------------------------- |
| Price to cycle-average earnings             | At or below 15, using 10-year average real net income ÷ current diluted shares | Average earnings are zero or negative       |
| Price to earnings × price to book           | At or below 22.5                                                               | Earnings or book value are zero or negative |
| Earnings yield minus investment-grade yield | At or above the required spread                                                | Earnings are zero or negative               |
| Price to tangible book                      | Reported beside return on tangible equity                                      | Tangible book is zero or negative           |
| Net current asset value per share           | Current assets − total liabilities, reported only                              | Financial companies                         |

Anchors raise flags and never change a status on their own.

### Quality flags

A raised flag must be addressed in the AI's answers. A flag alone never rejects.

- Return on capital below the discount rate in 6 or more of 10 years
- Two or more loss years in the window
- Real revenue down more than 20% in any single year
- Diluted shares up more than 2% a year over 5 years
- An amended annual report or non-reliance notice in the last 5 years
- A goodwill impairment above 10% of equity in any year
- Capital spending above 1.5 × depreciation in 6 or more of 10 years
- Stressed interest coverage below 2

### Stress tests

- Interest coverage at normalized operating income, and at 60% of it
- Net debt ÷ normalized operating income before depreciation
- The worst year in the window: lowest operating margin and largest revenue decline

These feed Filter 5 as evidence.

### Run-level market context

Each run records the investment-grade yield, the index's median earnings yield and the count of members at or below trigger. You add one short note on where the cycle stands. Filter 7's cycle questions are answered once per run, not once per company.

## AI stages inside Claude sessions

Claude answers questions, and Rust validates, stores and applies those answers. The binary never calls a model, so a replay costs no tokens.

### Question registry

Every bullet in the framework file becomes one entry in `questions.toml`, with a stable id, the verbatim text, its filter, its stage and its source. A build test fails if any framework bullet has no entry.

| Source          | Examples                                               | Answered by                                 |
| --------------- | ------------------------------------------------------ | ------------------------------------------- |
| Computed        | Return history, valuation steps, anchors               | Rust, pre-filled in the pack                |
| Annual report   | Demand drivers, customers, competition, risks          | Claude, from the pack                       |
| Proxy statement | Pay incentives, tenure, management depth               | Claude, from the pack                       |
| Web             | Consensus view, competitor comparisons, scuttlebutt    | Claude with web search, at lower confidence |
| Owner           | Whether you understand the business, your variant view | You                                         |
| Run-level       | Cycle and sentiment questions                          | You, once per run                           |

### Session loop

1. `screener queue` lists the next companies, ordered by distance to trigger.
2. `screener pack` writes one evidence pack file per company.
3. The session starts one subagent per company. It reads the pack and the schema and writes one answer file.
4. `screener ingest` validates each answer file, then stores it or rejects it with reasons.
5. `screener coverage` prints progress. The next session resumes from the queue.

The main session reads only command output and never opens a pack. This protocol ships in the repo as a skill, so every session runs it the same way.

### Evidence packs

- **Light pack:** computed metrics, raised flags and the business description from the annual report, under a size cap.
- **Deep packs:** one per filter group, so no single read is large. Filters 1 and 2 share a pack, and Filters 3, 5 and 6 each get their own.
- **Extraction:** a deterministic parser cuts the sections from the filing. A failed extraction is recorded and leaves the company in Needs research. A pack is never silently empty.
- **Identity:** each pack carries a content hash that its answers must reference.

### Answer schema

Each question gets:

- A short answer, at most 60 words
- An assessment: favorable, unfavorable, neutral or unknown
- A verbatim quote from the pack, with its location
- A confidence: high, medium or low

Each filter gets a verdict of pass, fail or unknown, plus the question ids a fail rests on. The light card also assigns the certainty tier. The file header records the pack hash, prompt version, model name and date.

### Rubric

- A fail requires the filing itself to establish the negative. Missing information is unknown.
- Every raised flag must be addressed by a named answer.
- A web answer can support a verdict but can never be the only basis for a fail.

### What ingest enforces

- The file matches the schema and covers every registry question for its stage.
- Every quote appears verbatim in the pack. An answer with a missing quote is downgraded to unknown.
- A fail stands only if a basis question is unfavorable with a verified quote. Otherwise the verdict becomes unknown.
- The pack hash matches a pack in the current snapshot.
- Answers are immutable. A new answer for the same pack is a new version, and the old one is kept.

### How Rust applies the answers

- A verified fail on Filter 1, 2 or 3 sets Rejected and records the filter.
- A filter passes when its verdict is pass and unknown answers stay within the policy share.
- Ready for decision requires Filters 1, 2, 3 and 5 to pass, Filter 6 to pass under the growth lens, price at or below trigger, and a run-level note.
- A new annual filing, an amended report or a non-reliance notice makes the stored answers stale and re-queues the company.

### Annual report amendments

For a managed SEC refresh, choose the latest annual reporting period by indexed `reportDate`, then bind the annual body to the unique original filing for that period. A later-filed amendment from an older period does not replace a newer original. Pair amendments only when CIK, base form, and exact `reportDate` match; bind downloaded bodies by the SEC archive accession path and primary document, not by filename alone. Capture the original and up to four same-period amendment bodies as separate, hashed sources.

If the latest period has no unique original, an annual period is missing or malformed, or an amendment predates its original, withhold annual-backed research and keep the result Unknown. Same-day amendments are still shown as separately attributed excerpts, but their order is unresolved and affected answers remain Unknown. A missing amendment body or requested section also leaves affected answers Unknown. Packs expose the original and amendment excerpts with their own accession references. The normal answer workflow can resolve a question when the captured pack contains the applicable, ordered amendment excerpt and the answer cites that excerpt verbatim; no separate approval state is added. When the amendment’s scope or effect cannot be established from the captured material, retain Unknown and acquire or review sufficiently scoped evidence before answering.

Historical snapshots without amendment acquisition records or annual-period gap records keep their prior pack and invalidation semantics. A managed amendment attempt, including a failed body request, or an unresolved annual-period selection changes the filing stamp so an older answer cannot silently survive a new unresolved amendment context.

## Recall safeguards

The design accepts extra research on borderline companies in exchange for not dropping a good one.

| Safeguard                                          | What it prevents                                                        |
| -------------------------------------------------- | ----------------------------------------------------------------------- |
| Unknown is never a fail                            | Dropping a company because a filing was silent                          |
| Verified quotes                                    | A rejection built on an invented or misread passage                     |
| Two value lenses                                   | Missing a durable grower that looks expensive on no-growth value        |
| Sector values for banks, insurers and REITs        | Excluding about a fifth of the index by default                         |
| Research band at 125% of trigger                   | Meeting a company for the first time after its price has already fallen |
| Light cards for the whole index, cached per filing | A cheap company waiting on research it never received                   |
| Seeded audit sample                                | Rejections that are too strict going unnoticed                          |
| Near-miss report                                   | Companies one rule or a few percent away staying invisible              |
| Rejections expire with the filing                  | A stale judgment blocking a changed business                            |
| Coverage counters on every run                     | Missing data being mistaken for a clean result                          |

**Audit sample.** Each run selects 10 Rejected companies, seeded by the snapshot id so the selection is reproducible. A fresh subagent runs the deep questionnaire without seeing the original card. Disagreements appear in the run summary.

**Near-miss report.** It lists watchlist companies inside the research band, companies rejected on exactly one filter, and companies missing an anchor by under 10%.

**Coverage counters.** Every run prints four counts: members in the universe, members with complete data, members with a light card, and members with a complete deep questionnaire.

## Policy file

Every tunable lives in `policy.toml`, and each run records the file's hash. The defaults below are proposals for you to set before the first real run.

| Setting                                     | Proposed default                                           |
| ------------------------------------------- | ---------------------------------------------------------- |
| Normalization window                        | 10 years, minimum 7                                        |
| Tax rate on operating income                | 25%                                                        |
| Discount rate, operating companies          | 9%                                                         |
| Equity discount rate, sector values         | 10%                                                        |
| Growth period                               | 10 years                                                   |
| Growth rate cap                             | 8% a year                                                  |
| Reinvestment rate bounds                    | 0 to 0.9                                                   |
| Book multiple cap, banks and insurers       | 2.0                                                        |
| REIT maintenance allowance                  | 15% of funds from operations                               |
| Margin cap by certainty tier                | 0.66, 0.60, 0.50                                           |
| Value shock                                 | 25%                                                        |
| Research band                               | 125% of trigger                                            |
| Required spread over investment-grade yield | 2.0 percentage points                                      |
| Unknown answers allowed per filter          | 25%                                                        |
| Audit sample size                           | 10 per run                                                 |
| Reconciliation tolerance                    | 1%                                                         |
| Oldest acceptable price                     | 5 trading days                                             |
| Light pack size cap                         | 12,000 tokens                                              |
| Circle-of-competence exclusions             | Empty                                                      |
| Industry to sector-group mapping            | Banks, insurers and equity REITs mapped; all else standard |
| Flag thresholds                             | As listed under Quality flags                              |

Changing any setting creates a new policy version. The change report attributes any resulting status change to that edit.

## Commands and output

Only `refresh` uses the network, and no command prints more than a screen by default.

| Command             | What it does                                                       |
| ------------------- | ------------------------------------------------------------------ |
| `screener refresh`  | Fetches all data and publishes a new snapshot                      |
| `screener run`      | Computes, applies the rules, stores results and prints the summary |
| `screener queue`    | Lists the next companies needing a light card or deep pass         |
| `screener pack`     | Writes the evidence packs for one company                          |
| `screener ingest`   | Validates and stores one answer file                               |
| `screener explain`  | Shows one company: numbers, flags, answers and blocking reasons    |
| `screener diff`     | Compares two runs and names the cause of each change               |
| `screener coverage` | Prints the coverage counters and queue length                      |
| `screener audit`    | Lists the seeded audit sample for the run                          |
| `screener export`   | Writes full results to CSV or JSON                                 |

**Output limits.** These exist because a Claude session reads the terminal.

- The run summary is at most 60 lines: the ready list, the 20 companies nearest trigger, status counts, changes since the last run, audit disagreements and coverage.
- `explain` is at most 80 lines. A `--full` option writes the complete record to a file.
- No command prints a filing or an evidence pack to the terminal.

## Rust architecture

The tool is one binary with a pure core and all input and output at the edges.

| Module     | Responsibility                                                                                               |
| ---------- | ------------------------------------------------------------------------------------------------------------ |
| `core`     | Types, normalization, both lenses, sector values, anchors, flags and rules. No I/O, no clock, no randomness. |
| `sources`  | Clients for the feed, SEC and FRED, with rate limiting and bounded retries                                   |
| `store`    | SQLite index plus content-addressed payload files, with atomic snapshot publication                          |
| `packs`    | Filing section extraction and pack assembly                                                                  |
| `research` | Question registry, answer schema, ingest validation and queue ordering                                       |
| `report`   | Run summary, explain, diff and export                                                                        |
| `cli`      | Argument parsing and wiring                                                                                  |

**Crates.** `rust_decimal`, `serde`, `rusqlite`, a blocking HTTP client, `clap`, `sha2`, `toml` and `thiserror`, with versions pinned in the lockfile. There is no async runtime. A refresh is a few thousand rate-limited requests, which a blocking client handles in minutes.

**Engineering rules.**

- Money and ratios use decimals. No float appears in any decision path.
- Missing, not applicable and zero are three distinct states.
- Every list has a stable order: ticker, then issuer id.
- Values are stored at full precision and rounded half-even only for display.
- The run date is an input. The core never reads the clock.
- Seeded selection uses the snapshot id.
- Loops, retries, queues and payload sizes are all bounded.
- The core follows your rust-contract and Holzmann skills.

## Verification

Results are not trusted until every check below passes.

| Check               | Pass condition                                                                                 |
| ------------------- | ---------------------------------------------------------------------------------------------- |
| Replay              | Two runs on the same snapshot, policy and answers produce the same results hash                |
| No network in `run` | The command succeeds with networking disabled                                                  |
| Reconciliation set  | Hand-checked values match filings for 10 companies chosen to be awkward                        |
| Boundaries          | Negative earnings, negative book value and zero denominators give not applicable, never a pass |
| Thresholds          | Exact threshold values behave as the policy file documents                                     |
| Monotonicity        | With all else fixed, a lower price never produces a worse status                               |
| Split invariance    | A stock split changes no price-to-value ratio                                                  |
| Missing data        | Removing a field produces Data incomplete with a named reason                                  |
| Fabricated quote    | An answer whose quote is not in the pack is downgraded at ingest                               |
| Unsupported fail    | A fail verdict with no verified basis becomes unknown                                          |
| Registry coverage   | Every framework bullet has a registry entry                                                    |
| Extraction rate     | Section extraction succeeds for at least 95% of members, and failures are listed               |
| Output limits       | The summary and `explain` stay within their line limits                                        |

The reconciliation set covers a bank, an insurer, a REIT, a cyclical company, a recent spinoff, a serial acquirer, a negative-equity company, a dual-class issuer, a company with a non-calendar fiscal year and a plain industrial.

## Build order

Each milestone is usable on its own, and the first two need no AI at all.

1. **Snapshot.** Build `refresh`, the universe with issuer and security records, statements, prices and yields. Include the coverage counters and a feed entitlement check.
   - Done when every member is accounted for and every gap is named.
2. **Deterministic screen.** Build normalization, both lenses, sector values, triggers, anchors, flags, stress tests, statuses, the run summary and `explain`.
   - Done when the full index is ranked by distance to provisional trigger and the replay hash is stable.
3. **Light cards.** Build the question registry, light packs, answer schema, `ingest`, `queue` and the session skill.
   - Done when 10 cards ingest cleanly and the token cost per card has been measured.
4. **Deep review.** Build deep packs, the rules over answers, certainty tiers, the Ready status and `diff`.
   - Done when one company can travel from Needs research to Ready on stored answers alone.
5. **Recall checks.** Build the audit sample, the near-miss report and reconciliation for stage 4 entrants.
   - Done when a deliberately wrong rejection is caught by the audit.
6. **Hardening.** Complete the reconciliation set, measure the extraction rate and tune the policy from audit findings.
   - Done when every check in Verification passes.

## Open items

None of these blocks milestone 1, and each has a default that applies if you say nothing.

| Item                     | Why it matters                                                                                                                                         | Default                                                                                 |
| ------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------- |
| Earnings base for lens 1 | Average margin × latest revenue values the business at its current size. A strict 10-year average of earnings is lower for any company that has grown. | Margin × latest revenue. The strict average still drives the price-to-earnings anchor.  |
| Policy defaults          | The discount rates, tier caps, required spread and growth cap are your investment policy, not engineering choices.                                     | The proposed values                                                                     |
| Feed entitlements        | Untested: whether the Premium plan returns constituents, 10 years of statements for every member and an industry field.                                | Milestone 1 runs a coverage check. An ETF holdings file is the fallback for membership. |
| Session capacity         | The token cost of a light card is unmeasured, so the number of sessions needed to card the full index is unknown.                                      | Measured on 10 companies in milestone 3 before the full pass                            |
| Sector values            | The bank, insurer and REIT values are simple and deserve less confidence than the standard lenses.                                                     | Labeled in every output                                                                 |
| Web-sourced answers      | Consensus and scuttlebutt answers cannot be verified against a pack.                                                                                   | Lower confidence, and never the only basis for a fail                                   |
| Bond yield history       | FRED keeps only 3 years of the investment-grade series.                                                                                                | Fine for current screening. It limits any later backtest.                               |

## Sources

Plan prices and history limits come from [Financial Modeling Prep's pricing page](https://site.financialmodelingprep.com/api/pricing-md). The yield series and its 3-year note come from [FRED](https://fred.stlouisfed.org/series/BAMLC0A0CMEY). Both are as shown in search results on 2 December 2026 and should be re-checked at purchase. The framework itself is your seven-filter document.
