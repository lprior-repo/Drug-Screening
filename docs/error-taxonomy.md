# Error taxonomy — S1

> Historical slice-one design supplied with the starting archive. See the current [operator guide](../README.md) and [delivery plan](SLICES.md).

| Error class | Meaning | Outcome |
| --- | --- | --- |
| Invalid input | Malformed date, identity, policy or unsupported schema | Reject command/draft |
| Resource limit | Response, aggregate bytes, entity, observation or retry bound exceeded | Reject operation with named bound |
| Source unavailable | No usable membership, credentials or endpoint failure | Fail refresh when universe unavailable; otherwise record scoped gap |
| Integrity failure | Hash, provenance, attribution, identity or canonical manifest mismatch | Reject publication/replay |
| Not found | Requested published snapshot/security absent | Named read failure |
| Persistence I/O / SQLite | Filesystem, flush, sync or transaction failure | No successful publication receipt |
| Provider parse | Malformed response/schema | Preserve bounded received payload and named gap |

These are data/engineering failures, never investment rejections. The implementation retains contextual details without API credentials, filing text or entire provider error bodies in terminal output.
