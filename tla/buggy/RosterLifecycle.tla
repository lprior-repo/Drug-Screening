---- MODULE RosterLifecycle ----
EXTENDS Naturals

\* Buggy Market Evidence Roster Lifecycle (src/market_evidence_store.rs before BUG-17 fix):
\* roster_status_from_states(&[]) omits the is_empty() check, so an empty roster
\* vacuously passes both .any(pending) and .any(failed|blocked) and returns Complete.

VARIABLES
    rowCount,     \* 0..2
    rowState,     \* [1..2 -> {"Pending", "Captured", "Excluded", "Failed", "Blocked"}]
    rowSeq,       \* [1..2 -> 0..2]
    rosterStatus  \* "Incomplete", "CompleteWithGaps", "Complete"

vars == <<rowCount, rowState, rowSeq, rosterStatus>>

ActiveRows == 1..rowCount

ComputeStatusBuggy(n, rs) ==
    IF \E r \in 1..n : rs[r] = "Pending" THEN "Incomplete"
    ELSE IF \E r \in 1..n : rs[r] \in {"Failed", "Blocked"} THEN "CompleteWithGaps"
    ELSE "Complete"

Init ==
    /\ rowCount \in 0..2
    /\ rowState = [r \in 1..2 |-> "Pending"]
    /\ rowSeq = [r \in 1..2 |-> 0]
    /\ rosterStatus = ComputeStatusBuggy(rowCount, [r \in 1..2 |-> "Pending"])

TransitionRow(r, nextS) ==
    /\ r \in ActiveRows
    /\ rowState[r] \in {"Pending", "Failed", "Blocked"}
    /\ nextS \in {"Captured", "Excluded", "Failed", "Blocked"}
    /\ rowSeq[r] < 2
    /\ LET newRowState == [rowState EXCEPT ![r] = nextS] IN
       /\ rowState' = newRowState
       /\ rowSeq' = [rowSeq EXCEPT ![r] = rowSeq[r] + 1]
       /\ rosterStatus' = ComputeStatusBuggy(rowCount, newRowState)
    /\ UNCHANGED rowCount

IdempotentReplay ==
    /\ UNCHANGED vars

Next ==
    \/ \E r \in ActiveRows, s \in {"Captured", "Excluded", "Failed", "Blocked"} : TransitionRow(r, s)
    \/ IdempotentReplay

Spec == Init /\ [][Next]_vars

EmptyRosterNeverComplete ==
    (rowCount = 0) => (rosterStatus = "Incomplete")
====
