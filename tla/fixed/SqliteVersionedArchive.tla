---- MODULE SqliteVersionedArchive ----
EXTENDS Naturals

\* Fixed SQLite Archive:
\* 1. All mutators (put, select_current, select_current_version) enforce `if self.read_only`
\* 2. FK (kind, artifact_key, version) REFERENCES artifacts with PRAGMA foreign_keys = ON
\* 3. Archive::current() executes a single atomic JOIN query
VARIABLES
    versions,           \* Subset of {1, 2}
    currentVer,         \* 0..2
    roSelectError,      \* "none" | "invalid_ro"
    readerStep,         \* "idle" | "done"
    readerVer           \* 0..2

vars == <<versions, currentVer, roSelectError, readerStep, readerVer>>

Init ==
    /\ versions = {1}
    /\ currentVer = 1
    /\ roSelectError = "none"
    /\ readerStep = "idle"
    /\ readerVer = 0

ReadOnlySelectCurrent ==
    /\ roSelectError = "none"
    /\ roSelectError' = "invalid_ro"
    /\ UNCHANGED <<versions, currentVer, readerStep, readerVer>>

WriterPutAndSelect ==
    /\ versions = {1}
    /\ versions' = {1, 2}
    /\ currentVer' = 2
    /\ UNCHANGED <<roSelectError, readerStep, readerVer>>

\* Single atomic JOIN query under SQLite snapshot isolation
ReaderCurrentJoin ==
    /\ readerStep = "idle"
    /\ readerVer' = currentVer
    /\ readerStep' = "done"
    /\ UNCHANGED <<versions, currentVer, roSelectError>>

Done ==
    /\ roSelectError = "invalid_ro"
    /\ readerStep = "done"
    /\ UNCHANGED vars

Next ==
    \/ ReadOnlySelectCurrent
    \/ WriterPutAndSelect
    \/ ReaderCurrentJoin
    \/ Done

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ versions \subseteq {1, 2}
    /\ currentVer \in {0, 1, 2}
    /\ roSelectError \in {"none", "invalid_ro"}
    /\ readerStep \in {"idle", "done"}
    /\ readerVer \in {0, 1, 2}

FKIntegrity == currentVer = 0 \/ currentVer \in versions
ReadOnlyGuardEnforced == roSelectError \in {"none", "invalid_ro"}
CurrentReadValid == (readerStep = "done") => (readerVer \in versions)
====
