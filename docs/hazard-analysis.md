# Hazard analysis — S1

> Historical slice-one design supplied with the starting archive. See the current [operator guide](../README.md) and [delivery plan](SLICES.md).

| ID | Risk | Required boundary / invariant | Evidence status |
| --- | --- | --- | --- |
| H01 | Partial snapshot becomes visible after failure | Index commit after durable immutable objects | Implementation checks pending execution |
| H02 | Replay changes with time/network | Explicit snapshot; read-only path; no network dependency in replay call graph | Integration checks pending |
| H03 | One share class/issuer silently dropped | Distinct security identity and validated issuer references | Dual-class fixture planned |
| H04 | Missing value becomes zero/pass | Tagged observations and named gaps | Parser checks planned; no decisions in S1 |
| H05 | Fabricated or broken provenance | Verified payload hashes and matching attribution for each value | Integrity checks pending |
| H06 | Path traversal / resource exhaustion | Hash and symbol constructors; bounded input, nesting, counts, payloads | Adversarial checks pending |
| H07 | Concurrent writes overwrite content | No-replace object publication, capability-gated writes, SQLite commit | Schedule/model-check evidence not yet available |
| H08 | Provider keys leak in errors | Fixed service endpoints, redacted request errors, no URL-with-key logging | Static/source checks pending |
| H09 | Fixture presented as live full-index proof | Immutable fixture mode and separately named coverage counters | CLI checks pending |
| H10 | Ambiguous source period used as comparable history | Preserve fiscal dates/currency; no normalization assumptions in S1 | Dependent numeric contract deferred |
| H11 | Industry bucket misvalues a payment network | Ambiguous labels require classification before valuation | No sector valuation in S1 |
| H12 | Build or proof claims exceed evidence | Pinned toolchain/lockfile, exact command receipts, explicit missing-tool ledger | Acceptance is bounded to actual evidence |

Performance workload: <=2,000 securities, <=2,000 issuers, <=40 annual records per issuer, <=20,000 payload attributions, <=32 MiB per payload, <=512 MiB aggregate raw bytes. This is a bounded batch ingestion tool. No latency, throughput, allocation-optimality, or fastest-implementation claim is made. Performance/release measurement remains a separate lane.
