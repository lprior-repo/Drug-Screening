# US equity exchange sessions

`xnys-sessions.txt` is the committed source artifact used by the binary. It contains 11,577 sorted XNYS regular-session dates from the first session on 1990-01-02 through 2035-12-31 (the supported calendar interval is 1990-01-01 through 2035-12-31). Early closes count as sessions. The bytes have SHA-256 `f1bbab29eae7342dc8502d320a8f3d7a8e7567d33b4828ab348fecf64f886945`.

The list was generated with the Apache-2.0-licensed `exchange_calendars` 4.13.4 project, calendar `XNYS`, using UTC-normalized session labels. The project source and license are at <https://github.com/gerrymanoim/exchange_calendars>. Future dates reflect the rules known to that release; exceptional closures announced later require updating the artifact. Known historical full-day closures represented in this file include the September 11–14, 2001 shutdown, June 11, 2004, January 2, 2007, October 29–30, 2012, December 5, 2018, and January 9, 2025. Early-close days remain present.

There is no in-repository reimplementation of `exchange_calendars`. Reproducing the exact artifact requires running the named upstream release in its supported environment and exporting UTC-normalized XNYS session labels for 1990-01-01 through 2035-12-31, one ISO date per line with a final newline. This repository intentionally provides no Python instructions or Python regeneration code. The Rust verifier checks the committed artifact's exact SHA-256, line count, date format, sorted uniqueness, endpoints, and selected closure dates; it verifies byte identity and key invariants, it does not regenerate the upstream calendar.

Run the verifier from the project root:

```sh
cargo run --locked --offline --bin verify-xnys-calendar
```

If an upstream refresh is made, preserve its version and generation parameters above, review historical and future differences, update the pinned hash and verification fixtures, and document that the new artifact is a changed upstream output.
