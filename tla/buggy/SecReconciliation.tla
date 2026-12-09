---- MODULE SecReconciliation ----
EXTENDS Naturals

\* Buggy reconcile.rs:
\* 1. sum_concepts for totalDebt returns None if ANY single concept is absent
\* 2. sum_concepts discards conflict reason (hardcoded None at call site)
\* 3. legacy fact_value early-returns (None, FALSE) when any row lacks "val"
VARIABLES
    ltCurrentPresent,   \* BOOLEAN
    ltNoncurrPresent,   \* BOOLEAN
    stBorrowPresent,    \* BOOLEAN
    conceptConflict,    \* BOOLEAN
    resultStatus,       \* "init" | "checked" | "missing_absent" | "missing_conflict"
    done

vars == <<ltCurrentPresent, ltNoncurrPresent, stBorrowPresent, conceptConflict, resultStatus, done>>

Init ==
    /\ ltCurrentPresent \in BOOLEAN
    /\ ltNoncurrPresent \in BOOLEAN
    /\ stBorrowPresent \in BOOLEAN
    /\ conceptConflict \in BOOLEAN
    /\ resultStatus = "init"
    /\ done = FALSE

Evaluate ==
    /\ ~done
    /\ resultStatus' =
         IF conceptConflict THEN "missing_absent"  \* Bug 2: conflict reason discarded
         ELSE IF (ltCurrentPresent /\ ltNoncurrPresent /\ stBorrowPresent)
              THEN "checked"
              ELSE "missing_absent"                \* Bug 1: partial debt concepts treated as missing
    /\ done' = TRUE
    /\ UNCHANGED <<ltCurrentPresent, ltNoncurrPresent, stBorrowPresent, conceptConflict>>

Done == done /\ UNCHANGED vars
Next == Evaluate \/ Done
Spec == Init /\ [][Next]_vars

PartialDebtSumsCorrectly ==
    (done /\ ~conceptConflict /\ (ltCurrentPresent \/ ltNoncurrPresent \/ stBorrowPresent))
        => (resultStatus = "checked")

ConflictReasonPreserved ==
    (done /\ conceptConflict) => (resultStatus = "missing_conflict")
====
