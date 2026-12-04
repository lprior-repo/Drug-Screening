# Boundary map — S1

> Historical slice-one design supplied with the starting archive. See the current [operator guide](../README.md) and [delivery plan](SLICES.md).

| Boundary | Responsibility | Prohibited capability |
| --- | --- | --- |
| `sources` | Blocking FMP/FRED/SEC I/O; local fixtures; exact bytes; parsing and attribution | Investment verdicts or model calls |
| `model` | Wire schema, decimal observations, hash/date utilities | Network, ambient clock, persistence |
| Store validation constructor | Pure bounded validation/canonicalization of draft | Writes before acceptance |
| `store` publication | Content-addressed files, sync, SQLite atomic index | Network |
| `policy` | Bounded TOML parsing and policy validation | Hidden policy defaults |
| `report` | Deterministic inspection, coverage and canonical snapshot exports | Source fetching or investment conclusions |
| CLI refresh edge | Reads credentials/configuration and acquisition time | Exposing secrets or unbounded terminal output |
| CLI replay/read edge | Read-only store and explicit snapshot | Source client construction, ambient-time decisions |

The application has no async runtime. Safe Rust wrappers handle SQLite and TLS dependencies; no first-party unsafe is permitted. Dependency internals are not claimed formally verified. SHA-256 provides content identity and corruption detection, not authentication of a provider or proof that a filed number is economically correct.
