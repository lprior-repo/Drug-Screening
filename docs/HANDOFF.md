# Continue in a new Codex session

Attach the GitHub repository `lprior-repo/Drug-Screening` and check the current implementation PR and branch before editing. Read [the build specification](BUILD_SPEC.md), [the framework](FRAMEWORK.txt), and the [latest verification record](VERIFICATION.md). Preserve existing user changes and keep measured results separate from gaps and owner-supplied evidence.

## Current status and acquisition choices

The project has two acquisition paths. The normal `refresh` path retains the historical FMP-based workflow and its existing snapshots. The no-FMP `refresh --free-sec` path captures a dated State Street SPY sponsor roster, SEC Company Facts and filings, with optional free Alpaca market data and FRED macro data. SEC acquisition does not require a paid credential. The free roster is provisional: sponsor holdings identify fund positions but do not certify S&P 500 membership, and the run records that limitation.

Consult [the free refresh operator guide](FREE_REFRESH.md) for the commands, runtime credentials, price and split limits, gaps, and read-only SQL examples. Use the [verification record](VERIFICATION.md) for the latest measured status; do not treat old qualification notes as current results.

The default free refresh fetches the dated State Street SPY workbook. `--etf-holdings` instead accepts an explicit local CSV with `ticker,name,as_of`; it is an operator-supplied roster, not an official membership cross-check. Keep the effective date and source attribution with the snapshot. `--index-only` omits filing text and is unsuitable when research packs need filing evidence.

The blank reviewer worksheet in [the reference-review folder](../evidence/reference-review/worksheet.csv) is a separate human-attestation workflow. It contains no human values or confirmations. Copy it outside the checkout before entering private information; do not invent attestations or owner answers.

## Credential handling

Set `SEC_USER_AGENT` at runtime to the operator's organization and monitored contact. Keep the actual value private and out of logs, docs, source control, and chat. The free SEC route does not need FMP credentials. `APCA_API_KEY_ID` and `APCA_API_SECRET_KEY` are optional for Alpaca; without them, acquisition records explicit missing-data gaps. `FRED_API_KEY` is optional for FRED data. FMP remains available to the normal paid refresh path. Never print credential values or probe a provider unless that work is requested.

## Portable copy

The downloadable ZIP also contains `handoff/Drug-Screening.bundle` and `bin/screener`. To recreate the two branches locally, extract the ZIP and run these commands from its top-level directory:

```sh
git clone -b main handoff/Drug-Screening.bundle continued-screener
git -C continued-screener switch --track origin/implementation/seven-filter
```

To continue on GitHub from a clone of the bundle, point `origin` at `https://github.com/lprior-repo/Drug-Screening.git`. Compare the remote branch heads before pushing.
