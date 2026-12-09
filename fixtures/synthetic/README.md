# Synthetic source fixture

Every issuer, security, statement amount, filing, price, split, holding, and macro observation in this directory is invented. The JSON and CSV shapes approximate the documented FMP stable, SEC submissions, and FRED observations contracts; this fixture establishes neither actual provider entitlement nor actual index membership.

| Security | Issuer | History | Deliberate case |
| --- | --- | --- | --- |
| SYN.A | cik:0000000001 | 2015–2025 | Shares statements with SYN.B; separate price and split |
| SYN.B | cik:0000000001 | 2015–2025 through SYN.A | Second security of the same synthetic issuer |
| FULL | cik:0000000002 | 2015–2025 | All implemented raw statement fields; genuine reported numeric zero for interest expense |
| SHORT | provisional:SHORT | 2024–2025 | No CIK or industry; missing interest expense, lease amount and acquisitions; null cash |

The fixture includes a matching synthetic holdings CSV, two synthetic SEC submissions payloads with annual and proxy source text, and synthetic FRED-shaped yield/CPI observations. A FRED `.` observation is deliberately missing, alongside a separately reported synthetic `0` yield. Statement capital expenditures preserve the provider-shaped negative cash-flow convention; no valuation transformation is represented.

All payload timestamps are fixed at `2026-12-03T00:00:00Z`; the latest synthetic close is dated `2026-12-02`. Complete annual statements contain eleven fiscal year endpoints so a later ten-year change can use ten elapsed annual intervals. Synthetic status remains mandatory even when all fixture holdings match.
