---
name: weekly-review
description: Answer the weekly Filter 4 review questions (review-items.json) with sourced notes and attach them to the weekly report.
---

# Weekly Filter 4 review

Use this after `screener weekly` (or `screener f4`) has written a weekly directory such as `data/free/weekly/2026-12-11/`. Rust has already computed every number and set every status. Your job is narrow: answer the questions the code could not settle, say plainly when you are unsure, and cite where each answer comes from. You never change a number or a status.

## Steps

1. Read `report.md` for context, then `review-items.json`. Do not read `f4.json` whole; look up a single company's entry only when a question needs its numbers.
2. Work blocking items first (`"blocking": true`), then the rest. For each item:
   - Use the company's own filings first. For a pass or watchlist name, `screener pack --run RUN --ticker T --part deep4` gives the Filter 4 excerpts when a research run exists. Otherwise use web search on the company's 10-K, 10-Q and earnings materials.
   - Answer the exact question in at most 120 words, with concrete figures and dates.
   - Set `verdict`:
     - `resolved`: the evidence answers the question.
     - `concern`: the evidence points against the company on this question.
     - `unsure`: you could not settle it. This is the right answer whenever the evidence is thin, conflicting or older than a year. Unsure answers are the point of this pass: they tell the owner where to look.
   - Set `confidence` to `high`, `medium` or `low`, and list `sources` (URLs or accession numbers, at most 10). Every `resolved` or `concern` answer needs at least one source; only `unsure` may have none.
3. Write `review-answers.json` next to the report:

```json
{
  "schema_version": 1,
  "f4_sha256": "<sha256 of f4.json, printed by the weekly command>",
  "answers": [
    {
      "id": "TICKER:code",
      "verdict": "resolved",
      "confidence": "medium",
      "answer": "…",
      "sources": ["https://…"]
    }
  ]
}
```

   Compute the hash with `sha256sum f4.json` if you do not have it. Each `id` must match a review item exactly; skip items you did not research rather than guessing.
4. Attach the answers: `screener --store STORE f4-answers --dir WEEK_DIR --answers WEEK_DIR/review-answers.json`. Fix and rerun if it rejects the file.
5. Report back in five lines or fewer: how many items you answered, how many are `unsure` or `concern`, and the blocking items the owner must decide.

## Question types

| Code | What to establish |
| --- | --- |
| `explain_mispricing` | The specific cause: temporary earnings depression, macro fear, complexity, neglect or forced selling, and evidence that it is temporary. If you cannot name one, say unsure. |
| `reproduction_cost` | Roughly what a new entrant would spend to rebuild the asset base (plants, stores, licences, brand, customer relationships) vs the EPV and invested capital shown. |
| `gate_dilution` | Whether share issuance funded an acquisition that clearly raised per-share value, or whether something else (such as a split) explains it. |
| `gate_asset_growth` | Whether the asset growth is organic and earning above the cost of capital. |
| `pe_quality_exception` | Whether Filters 1 and 2 (business understanding, durable advantage) are strong. Unsure unless the evidence is clear. |
| `explain_fcf_gap` | Why free cash flow ran below 80% of net income (working capital build, capex cycle, non-cash gains). |
| `financial_company` | Cheapness on normalized earnings and price-to-book (FFO for a REIT) vs its own history and peers. |
| `growth_needs_filter6` | Note that Filter 6 research is required; summarize any growth evidence you find. |
| `share_basis` | Whether a split or share-class change since the last annual report affects the share count. |

## Rules

- Never invent figures, quotes or sources. If you did not find it, the verdict is `unsure`.
- Never state or imply a buy or sell decision. The owner decides.
- Do not edit `f4.json`, `review-items.json` or `report.md` by hand.
