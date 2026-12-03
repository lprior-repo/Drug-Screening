# Workflow model — S1

> Historical slice-one design supplied with the starting archive. See the current [operator guide](../README.md) and [delivery plan](SLICES.md).

## Refresh

1. Parse bounded CLI/configuration inputs and explicit as-of date.
2. Acquire a nonempty membership source or end with a source error.
3. Fetch bounded per-issuer/per-security/macro evidence. Preserve failures as named outcomes and gaps. Missing individual data does not remove a member.
4. Assemble an untrusted draft with exact payloads and policy attribution.
5. Validate and canonicalize purely, producing a private validated draft or semantic failure.
6. Write, sync and publish immutable content-addressed objects with no replacement.
7. Commit the SQLite publication index. The successful commit is the visibility boundary.

Terminal outcomes: published snapshot; source/configuration rejection; validation/resource rejection; persistence error. No path converts a failure into an empty successful universe.

A blocked acquisition with received evidence returns a `FailedRefresh` artifact. The shell archives its raw payloads and bounded failure record under a separate failure namespace. It never inserts that record into the published snapshot index. Failed refresh evidence therefore cannot be mistaken for a valid empty universe.

## Replay

Parse snapshot hash; open existing store read-only; look up published manifest; verify its identity and canonical form; validate all referenced raw hashes and provenance; emit bounded summary or canonical full artifact. There is no source client in this path.

## Recovery, concurrency and idempotence

Interrupted refresh may leave unindexed immutable objects. They are not published snapshots. Same-content publication is idempotent. Competing writers may share content objects but cannot replace them with different bytes. SQLite transactions serialize publication metadata. A corrupt existing object fails integrity checking. No automatic garbage collection or deletion is in S1.

HTTP retries have at most three attempts, finite timeouts and bounded responses. Traversals operate on bounded vectors/files. SEC request spacing is at least 200 ms within the process; cross-process aggregate-rate coordination is not claimed. Cancellation is process termination: the atomic publication boundary controls whether a snapshot is visible.
