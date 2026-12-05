# Continue in a new Codex session

Attach the GitHub repository `lprior-repo/Drug-Screening` to the new session. Select branch `implementation/seven-filter`. The base `main` is the original uploaded Rust slice. The implementation PR contains the completed offline workflow. GitHub stores the source and the handoff. Each Codex environment controls its own credentials.

## Current qualification status

A live screen and offline replay have been recorded for the December 2, 2026 SPY holdings. Start with the measured coverage, input gaps and outstanding human evidence in the [live verification report](VERIFICATION.md#live-qualification-on-december-3-2026). FMP constituent and history entitlements and a sufficient request quota remain prerequisites for a verified financial screen. The SEC contact is private to the operator.

## Original continuation instructions

> Continue the Rust seven-filter S&P 500 investment screener in lprior-repo/Drug-Screening. Check out implementation/seven-filter or the open implementation PR. Read docs/VERIFICATION.md, docs/BUILD_SPEC.md and docs/FRAMEWORK.txt, then check the PR head and any later commits. Treat existing user work as authoritative and preserve it. Run `cargo test --locked --all-targets`, build `cargo build --locked --release --bin screener`, verify `synthetic_cli_acceptance_full_workflow` is registered, then run that Rust CLI acceptance test against the exact release with `SCREENER_ACCEPTANCE_BIN="$PWD/target/release/screener" cargo test --locked --offline --test acceptance -- --exact synthetic_cli_acceptance_full_workflow --include-ignored`. Linux `unshare` support is required. Keep the owner informed of blockers.
>
> Complete the pending live qualification. Check only whether FMP_API_KEY, FRED_API_KEY and SEC_USER_AGENT are available. Never print their values. If the keys are only in Personal vault, tell me how to bind the existing entries to this environment. Ask me for the SEC contact user agent if one is missing. Probe each provider with a small request and report only the HTTP status or coverage. Download the dated SPY sponsor holdings for the capture date, keep its source and date, normalize the file to ticker,name,as_of, and retain membership discrepancies. Run the live snapshot and offline replay. Measure filing extraction across the full membership. Report all missing or ambiguous inputs and leave unsupported answers Unknown.
>
> Compare six fields against the exact filings for ten distinct awkward issuers using independent human-attested values. Record actual usage receipts for ten external Claude light cards and run the audit. The owner supplies required owner-only answers. Do not invent attestations, usage, owner answers, or a live Ready list. Put reproducible software fixes on the PR, with tests. Report measured results separately from work awaiting a provider or the owner. Leave the PR open for review.

## Data and commands

The free FRED key supplies CPI and investment-grade bond yields. The FMP account needs endpoint entitlements for historical annual statements and current S&P 500 constituents. SEC EDGAR uses a declared contact user agent. The CLI obtains research answers by importing JSON from an external session. No model key is required by the binary.

The SPY sponsor workbook is available directly from State Street. Its first sheet identifies the fund, effective date and constituent rows. Update the holdings for the chosen snapshot date. Keep fund-only positions visible for membership reconciliation. [State Street SPY holdings](https://www.ssga.com/library-content/products/fund-data/etfs/us/holdings-daily-us-en-spy.xlsx)

Use the commands in the [README](../README.md) for fixture runs, acquisition, research packs and owner decisions. For live validation, `qualify --snapshot ID --references FILE --output FILE` produces the per-member and per-field evidence. Keep paid payloads, credentials, personal contact details and private owner research in the run's local store.

The blank offline-derived reviewer packet is in [the worksheet](../evidence/reference-review/worksheet.csv) and its [review instructions](../evidence/reference-review/README.md). It binds ten proposed role candidates to indexed originals and captured Company Facts hashes, but contains no human values or confirmations. Copy the CSV outside the checkout before entering any names or amounts. It is intentionally non-importable until the reviewer fills and verifies the required fields. The frozen December 2 snapshot has no FMP annual statement rows, so a complete `--references` comparison also needs a future comparably entitled snapshot.

## Credential setup

Open **Edit Environment** for the new chat. Select the existing `FMP_API_KEY` and `FRED_API_KEY` entries from the personal vault, save, and apply to that chat. For domain-scoped network secrets use `financialmodelingprep.com` and `api.stlouisfed.org` respectively. Set `SEC_USER_AGENT` to the owner's declared organization and monitored contact. Verify availability by name and run a minimal provider probe. Saving an entry to the vault and binding it to a running environment are separate steps.

## Portable copy

The downloadable ZIP also contains `handoff/Drug-Screening.bundle` and `bin/screener`. To recreate the two branches locally, extract the ZIP and run the following commands from its top-level directory.

```sh
git clone -b main handoff/Drug-Screening.bundle continued-screener
git -C continued-screener switch --track origin/implementation/seven-filter
```

To continue on GitHub from a clone of the bundle, point `origin` at `https://github.com/lprior-repo/Drug-Screening.git`. Compare the remote branch heads before pushing.
