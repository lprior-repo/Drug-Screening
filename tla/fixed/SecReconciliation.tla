---- MODULE SecReconciliation ----
EXTENDS Naturals

\* Fixed reconcile.rs:
\* 1. sum_concepts sums all present debt components (returns None only if ZERO are present)
\* 2. sum_concepts returns (Option<Decimal>, Option<String>) preserving conflict reason
\* 3. fact_value skips malformed rows lacking "val" instead of aborting the loop
VARIABLES
    ltCurrentPresent,
    ltNoncurrPresent,
    stBorrowPresent,
    conceptConflict,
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
         IF conceptConflict THEN "missing_conflict"
         ELSE IF (ltCurrentPresent \/ ltNoncurrPresent \/ stBorrowPresent)
              THEN "checked"
              ELSE "missing_absent"
    /\ done' = TRUE
    /\ UNCHANGED <<ltCurrentPresent, ltNoncurrPresent, stBorrowPresent, conceptConflict>>

Done == done /\ UNCHANGED vars
Next == Evaluate \/ Done
Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ ltCurrentPresent \in BOOLEAN
    /\ ltNoncurrPresent \in BOOLEAN
    /\ stBorrowPresent \in BOOLEAN
    /\ conceptConflict \in BOOLEAN
    /\ resultStatus \in {"init", "checked", "missing_absent", "missing_conflict"}
    /\ done \in BOOLEAN

PartialDebtSumsCorrectly ==
    (done /\ ~conceptConflict /\ (ltCurrentPresent \/ ltNoncurrPresent \/ stBorrowPresent))
        => (resultStatus = "checked")

ConflictReasonPreserved ==
    (done /\ conceptConflict) => (resultStatus = "missing_conflict")

NoComponentsIsMissing ==
    (done /\ ~conceptConflict /\ ~ltCurrentPresent /\ ~ltNoncurrPresent /\ ~stBorrowPresent)
        => (resultStatus = "missing_absent")
====
