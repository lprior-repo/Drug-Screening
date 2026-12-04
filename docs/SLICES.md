# Delivery plan and acceptance boundaries

| Stage | Implemented path | Evidence |
| --- | --- | --- |
| 1. Acquire | Blocking FMP, SEC and FRED adapters, dated ETF comparison, share-class metadata, immutable disk staging and atomic snapshot publication | Source/parser tests, attribution and corruption tests, crash/concurrency tests, original snapshot replay |
| 2. Screen | GAAP normalization, two decimal operating-company lenses, three sector methods, shock, anchors, flags and prices per class | Hand-calculated synthetic values, split and price invariants, policy and numeric edge cases |
| 3. Research | Source-line registry, light packs, bounded quote verification, immutable answer versions and session protocol | Exact original framework coverage, invalid quote and unsupported fail tests, CLI ingest/export |
| 4. Decide | Deep groups, certainty tiers, filing freshness, conditional Filter 6, owner inputs, run context and decision log | Synthetic company carried to Ready, owner decision recorded, prior run reproduced inside a network namespace |
| 5. Check recall | Six-field stage-four SEC reconciliation, seeded blind audit, near misses and causal diffs | Synthetic SEC mismatch, invented incorrect rejection detected by independent audit, stale answers requeued |
| 6. Qualify operations | Whole-snapshot filing extraction report, independent reference-set checker and optional session-token receipts | Software checks run locally. Actual universe, real filings, human reference amounts and model session usage require live inputs. |

Each live run is distinguished by snapshot, registry, policy, binary version and frozen research references. The definitive acceptance results for the delivered files are in [VERIFICATION.md](VERIFICATION.md). The original product brief is [BUILD_SPEC.md](BUILD_SPEC.md).
