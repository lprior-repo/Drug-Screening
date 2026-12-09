---- MODULE SqliteSnapshotStore ----
EXTENDS Naturals, FiniteSets

\* Models Store::open (configure_writer + ensure_projection_migration) vs
\* Store::open_read_only::verify_manifest with a crash between user_version=3
\* and projection backfill.
VARIABLES
    userVersion,        \* 2 or 3
    migrationRow,       \* BOOLEAN: store_migrations has version=3
    projected,          \* BOOLEAN: existing v2 snapshot has v3 projection rows
    writerState,        \* "init" | "schema_done" | "migrated" | "crashed"
    readerResult        \* "idle" | "ok" | "integrity_err"

vars == <<userVersion, migrationRow, projected, writerState, readerResult>>

Init ==
    /\ userVersion = 2
    /\ migrationRow = FALSE
    /\ projected = FALSE
    /\ writerState = "init"
    /\ readerResult = "idle"

\* configure_writer commits SCHEMA including PRAGMA user_version = 3 BEFORE backfill
WriterRunSchema ==
    /\ writerState = "init"
    /\ userVersion' = 3
    /\ writerState' = "schema_done"
    /\ UNCHANGED <<migrationRow, projected, readerResult>>

WriterCrashAfterSchema ==
    /\ writerState = "schema_done"
    /\ writerState' = "crashed"
    /\ UNCHANGED <<userVersion, migrationRow, projected, readerResult>>

WriterBackfillAndMark ==
    /\ writerState = "schema_done"
    /\ projected' = TRUE
    /\ migrationRow' = TRUE
    /\ writerState' = "migrated"
    /\ UNCHANGED <<userVersion, readerResult>>

\* open_read_only::verify_manifest checks `if database_version >= 3` -> requires projected
ReaderVerify ==
    /\ readerResult = "idle"
    /\ IF userVersion >= 3
       THEN readerResult' = IF projected THEN "ok" ELSE "integrity_err"
       ELSE readerResult' = "ok"
    /\ UNCHANGED <<userVersion, migrationRow, projected, writerState>>

Done ==
    /\ writerState \in {"migrated", "crashed"}
    /\ readerResult # "idle"
    /\ UNCHANGED vars

Next ==
    \/ WriterRunSchema
    \/ WriterCrashAfterSchema
    \/ WriterBackfillAndMark
    \/ ReaderVerify
    \/ Done

Spec == Init /\ [][Next]_vars

\* Invariant: a read-only reader must never get IntegrityError on a valid published snapshot
ReaderNeverSeesUnmigratedV3 == readerResult # "integrity_err"
====
