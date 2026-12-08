# Filter 4 valuation rules

The evaluator applies the [December 2026 rules](FILTER4_REVISED.txt) to a frozen snapshot, policy and optional owner evidence. It uses checked decimal arithmetic. The same inputs produce the same result. [Weekly workflow and owner evidence](WEEKLY.md).

## Price and financial inputs

- Use a positive USD close within the policy's trading-session limit. Compute current market capitalization from dated common shares outstanding. Diluted weighted-average shares are used for historical dilution. Split evidence must reconcile the share and price bases. Listing-class calculations require compatible claim allocation and quotes when an issuer has multiple listings.
- Select financials by actual fiscal period, accession, currency and filing date. The SEC mapper checks the primary statement context when tags disagree. It permits narrowly supported revisions and withholds superseded or incompatible facts. Filing and quote dates are evaluated as of the snapshot.
- Enterprise value is market cap plus current debt, finance leases outside debt, preferred claims and minority interests, less cash and short-term investments. Use one dated balance basis. Unresolved components leave the bridge unverified.
- The FCF hurdle uses the latest eligible investment-grade effective yield. Stale yields cannot establish a hurdle. CPI needs the relevant fiscal month. The three-month Treasury alternative uses the FRED DGS3MO investment basis.

## Step 0

The standard screen ranks complete five-factor issuer cohorts. Equal values share a rank. FCF yield carries twice the weight of each other factor.

| Factor | Calculation |
| --- | --- |
| Normalized FCF yield | Five consecutive fiscal years of average operating cash flow less capital expenditures, divided by market cap |
| Operating cash-flow yield | Latest comparable operating cash flow divided by market cap |
| EBITDA / EV | Operating income plus depreciation and amortization, divided by positive enterprise value |
| Normalized earnings yield | Five to ten consecutive years of inflation-adjusted earnings divided by market cap |
| Net payout yield | Dividends plus buybacks less share issuance, divided by market cap |

To reach valuation, the issuer must rank in the cheapest third and clear the greater of 6% FCF yield or the current IG yield plus 1.5 percentage points. The standard gates exclude low cash profitability, poor three-year cash conversion, high operating accruals, excessive dilution and excessive asset growth. Cash profitability uses reported cash interest, and cash conversion pairs like-for-like financial scope. The cash-profitability and accruals comparisons use current financial statements even if an issuer's quote or share basis is incomplete. A relative gate independently rejects a listing with missing valuation inputs only if the result holds under the most favorable placement of every unmeasured issuer. Dilution and asset growth exceptions require cited owner evidence. A below-80% conversion result retains its research question even when the gate fails.

A decisive cash-yield, cash-conversion, or dilution failure can rule out a listing while other measurements remain unavailable. An early cash-profitability or accrual rejection requires a full-roster rank bound that still fails if all unmeasured peers are placed favorably. When five consecutive comparable operating cash flows and a current market cap are known, incomplete nonnegative capex can supply an optimistic upper bound on FCF yield. A ceiling below the lead hurdle proves a rejection. The ceiling cannot supply a composite factor or clear the hurdle.

A dated listed share class can prove a lower bound on issuer market capitalization. Distinct classes with counts from the same observation date and a complete cover disclosure can contribute to the bound together. Each class needs a matching quote and verified split treatment. Combining that bound with the highest supported free cash flow can establish a rejection. A verified quote for every common class establishes issuer market capitalization. Per-share valuation also requires a supported economic equivalence between the classes.

Financials, certain balance-sheet businesses and classified REITs require a sector-specific owner appraisal that documents the pre-check, value-trap gates, sustainable yield and intrinsic value.

## Steps 1–2

Earnings power capitalizes seven to ten consecutive years of reviewed real operating cash flow after maintenance investment. The bridge adds supported after-tax cash interest before capitalization and subtracts current senior claims afterward. The result includes the cycle calculation and any cited adjustments. Where no documented maintenance split is supplied, the reviewed model uses the lower of reported capital expenditures and depreciation.

The asset lens reports NCAV and uses realizable NCAV as a valuation basis only when the owner verifies the floor and supports it with a reproduction-cost appraisal. Growth credit requires a reviewed reproduction cost below operating earnings power and sustained incremental returns above the cost of capital.

The exact trigger uses the lower of the certainty-tier cap, the Filter 5 risk cap and the global cap. It cannot exceed 66% of intrinsic value. The report shows the discounted value and cushion after a 25% value shock. The owner can require the same safety margin on the stressed value.

## Steps 3–5 and timing

The lead FCF test is decisive. Normalized P/E uses 15× by default and permits up to 20× with verified strong Filters 1 and 2, the applicable yield tests and a verified nondefensive regime. The regime uses cited S&P 500 earnings yield and CAPE, plus the dated 10-year Treasury yield. The roster-derived figures are diagnostics.

Compare normalized earnings yield to current IG, EV/EBIT to other issuers and to dated historical observations, payout to a three-year cash record, and the price premium to tangible equity. P/E × P/B is a secondary check with documented exceptions. Unresolved anchors require owner disposition. Under strict bond policy, a failed comparison rejects the candidate and a missing comparison holds it for evidence.

A pass needs an owner-cited cause for the mispricing, a plausible way for the discount to close, and risk-adjusted comparisons with available alternatives. Peer comparisons exclude the candidate's issuer and include otherwise price-qualified securities waiting on timing. A weak 12-month return holds the entry. An earlier weak result requires stabilization evidence alongside an eligible current price. Live timing uses comparable dated split-adjusted endpoints checked against the current quote basis.

A weekly result is a Filter 4 result. The seven-filter workflow requires its own complete research and reconciliation before the owner can accept a security.
