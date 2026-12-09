---- MODULE SqliteSnapshotStore ----
EXTENDS Naturals, FiniteSets

\* Fixed SQLite Store: schema creation + projection backfill + store_migrations
\* + PRAGMA user_version=3 commit atomically in one BEGIN IMMEDIATE transaction
\* (with PRAGMA foreign_keys = ON). Readers either see v2 or fully migrated v3.
VARIABLES
    userVersion,
    migrationRow,
    projected,
    fkEnabled,
    writerState,        \* "init" | "in_tx" | "migrated" | "rolled_back"
    readerResult        \* "idle" | "ok" | "integrity_err"

vars == <<userVersion, migrationRow, projected, fkEnabled, writerState, readerResult>>

Init ==
    /\ userVersion = 2
    /\ migrationRow = FALSE
    /\ projected = FALSE
    /\ fkEnabled = TRUE
    /\ writerState = "init"
    /\ readerResult = "idle"

WriterBeginTx ==
    /\ writerState = "init"
    /\ writerState' = "in_tx"
    /\ UNCHANGED <<userVersion, migrationRow, projected, fkEnabled, readerResult>>

\* Crash before commit -> SQLite rolls back transaction completely
WriterCrashBeforeCommit ==
    /\ writerState = "in_tx"
    /\ writerState' = "rolled_back"
    /\ UNCHANGED <<userVersion, migrationRow, projected, fkEnabled, readerResult>>

\* Atomic commit: user_version=3, projected=TRUE, migrationRow=TRUE together
WriterCommitAtomic ==
    /\ writerState = "in_tx"
    /\ userVersion' = 3
    /\ projected' = TRUE
    /\ migrationRow' = TRUE
    /\ writerState' = "migrated"
    /\ UNCHANGED <<fkEnabled, readerResult>>

ReaderVerify ==
    /\ readerResult = "idle"
    /\ IF userVersion >= 3
       THEN readerResult' = IF (projected /\ migrationRow) THEN "ok" ELSE "integrity_err"
       ELSE readerResult' = "ok"
    /\ UNCHANGED <<userVersion, migrationRow, projected, fkEnabled, writerState>>

Done ==
    /\ writerState \in {"migrated", "rolled_back"}
    /\ readerResult # "idle"
    /\ UNCHANGED vars

Next ==
    \/ WriterBeginTx
    \/ WriterCrashBeforeCommit
    \/ WriterCommitAtomic
    \/ ReaderVerify
    \/ Done

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ userVersion \in {2, 3}
    /\ migrationRow \in BOOLEAN
    /\ projected \in BOOLEAN
    /\ fkEnabled = TRUE
    /\ writerState \in {"init", "in_tx", "migrated", "rolled_back"}
    /\ readerResult \in {"idle", "ok", "integrity_err"}

ReaderNeverSeesUnmigratedV3 == readerResult # "integrity_err"
V3ImpliesProjected == (userVersion = 3) => (projected /\ migrationRow)
====
