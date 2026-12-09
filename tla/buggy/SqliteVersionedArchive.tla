---- MODULE SqliteVersionedArchive ----
EXTENDS Naturals

\* Buggy Archive:
\* 1. select_current / select_current_version omit `if self.read_only` guard -> raw SQLite error
\* 2. Archive::current() runs 2 non-transactional queries (current_artifacts then artifacts)
VARIABLES
    versions,           \* Set of versions present in artifacts table (subset of 1..2)
    currentVer,         \* 0 (none) or 1..2
    roSelectError,      \* "none" | "invalid_ro" | "raw_sqlite_err"
    readerStep,         \* "idle" | "read_ptr" | "done"
    readerPtr,          \* 0..2
    readerConsistent    \* BOOLEAN

vars == <<versions, currentVer, roSelectError, readerStep, readerPtr, readerConsistent>>

Init ==
    /\ versions = {1}
    /\ currentVer = 1
    /\ roSelectError = "none"
    /\ readerStep = "idle"
    /\ readerPtr = 0
    /\ readerConsistent = TRUE

\* Buggy: read-only caller invokes select_current_version -> hits SQLite write error instead of Error::Invalid
ReadOnlySelectCurrent ==
    /\ roSelectError = "none"
    /\ roSelectError' = "raw_sqlite_err"
    /\ UNCHANGED <<versions, currentVer, readerStep, readerPtr, readerConsistent>>

\* Writer appends v2 and selects it
WriterPutAndSelect ==
    /\ versions = {1}
    /\ versions' = {1, 2}
    /\ currentVer' = 2
    /\ UNCHANGED <<roSelectError, readerStep, readerPtr, readerConsistent>>

\* Reader step 1: SELECT version FROM current_artifacts
ReaderReadPtr ==
    /\ readerStep = "idle"
    /\ readerPtr' = currentVer
    /\ readerStep' = "read_ptr"
    /\ UNCHANGED <<versions, currentVer, roSelectError, readerConsistent>>

\* Reader step 2: SELECT ... FROM artifacts WHERE version = readerPtr (stale vs currentVer)
ReaderReadArtifact ==
    /\ readerStep = "read_ptr"
    /\ readerStep' = "done"
    /\ readerConsistent' = (readerPtr = currentVer /\ readerPtr \in versions)
    /\ UNCHANGED <<versions, currentVer, roSelectError, readerPtr>>

Done ==
    /\ roSelectError # "none"
    /\ readerStep = "done"
    /\ UNCHANGED vars

Next ==
    \/ ReadOnlySelectCurrent
    \/ WriterPutAndSelect
    \/ ReaderReadPtr
    \/ ReaderReadArtifact
    \/ Done

Spec == Init /\ [][Next]_vars

ReadOnlyGuardEnforced == roSelectError # "raw_sqlite_err"
CurrentReadAtomic == readerConsistent
====
