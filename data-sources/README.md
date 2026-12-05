# US equity exchange sessions

`xnys-sessions.txt` is the committed XNYS regular-session calendar used by the binary. It contains 11,577 sorted dates from the first session on 1990-01-02 through 2035-12-31; the supported interval starts 1990-01-01 and ends 2035-12-31. Early closes count as sessions. Its pinned SHA-256 is `f1bbab29eae7342dc8502d320a8f3d7a8e7567d33b4828ab348fecf64f886945`.

The reference schedule was generated with Apache-2.0-licensed `exchange_calendars` 4.13.4, calendar `XNYS`, using UTC-normalized session labels. See <https://github.com/gerrymanoim/exchange_calendars> for the upstream project and license. `xnys-closed-weekdays.txt` is a lossless encoding of that pinned schedule's weekdays that were closed. It includes ordinary exchange holidays and exceptional full-day closures, including the September 11–14, 2001 shutdown, June 11, 2004, January 2, 2007, October 29–30, 2012, December 5, 2018, and January 9, 2025. Early closes are absent from the closure list and remain sessions.

The Rust generator iterates dates with weekday logic, excludes the versioned closure list, and checks the expected row count and exact pinned SHA before writing. Regenerate from the repository root with:

```sh
cargo run --locked --offline --example regenerate_xnys_calendar
```

The closure table reproduces this exact upstream schedule without Python or another runtime. It does not infer future holidays: any refreshed schedule needs authoritative XNYS calendar data, a reviewed closure-table update, and a new pinned hash. The checksum verifies byte identity; the closure table's provenance is the committed schedule from the named upstream release.
