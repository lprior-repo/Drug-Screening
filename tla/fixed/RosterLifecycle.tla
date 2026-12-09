---- MODULE RosterLifecycle ----
EXTENDS Naturals

\* Explicit Market Evidence Roster Lifecycle (src/market_evidence_store.rs)
\* Refinement map:
\*   rowCount     -> rows.len() (including empty roster 0, BUG-17)
\*   rowState[r]  -> RosterRowState for row r in 1..rowCount
\*   rowSeq[r]    -> per-row transition sequence count
\*   rosterStatus -> roster_status_from_states(&states)
\*   TransitionRow -> MarketEvidenceStore::record_roster_row
\*   IdempotentReplay -> resume skipping already-recorded row

VARIABLES
    rowCount,     \* 0..2 (includes 0 to prove empty roster is Incomplete)
    rowState,     \* [1..2 -> {"Pending", "Captured", "Excluded", "Failed", "Blocked"}]
    rowSeq,       \* [1..2 -> 0..2]
    rosterStatus  \* "Incomplete", "CompleteWithGaps", "Complete"

vars == <<rowCount, rowState, rowSeq, rosterStatus>>

ActiveRows == 1..rowCount

ComputeStatus(n, rs) ==
    IF n = 0 THEN "Incomplete"
    ELSE IF \E r \in 1..n : rs[r] = "Pending" THEN "Incomplete"
    ELSE IF \E r \in 1..n : rs[r] \in {"Failed", "Blocked"} THEN "CompleteWithGaps"
    ELSE "Complete"

Init ==
    /\ rowCount \in 0..2
    /\ rowState = [r \in 1..2 |-> "Pending"]
    /\ rowSeq = [r \in 1..2 |-> 0]
    /\ rosterStatus = ComputeStatus(rowCount, [r \in 1..2 |-> "Pending"])

TransitionRow(r, nextS) ==
    /\ r \in ActiveRows
    /\ rowState[r] \in {"Pending", "Failed", "Blocked"}
    /\ nextS \in {"Captured", "Excluded", "Failed", "Blocked"}
    /\ rowSeq[r] < 2
    /\ LET newRowState == [rowState EXCEPT ![r] = nextS] IN
       /\ rowState' = newRowState
       /\ rowSeq' = [rowSeq EXCEPT ![r] = rowSeq[r] + 1]
       /\ rosterStatus' = ComputeStatus(rowCount, newRowState)
    /\ UNCHANGED rowCount

IdempotentReplay ==
    /\ UNCHANGED vars

Next ==
    \/ \E r \in ActiveRows, s \in {"Captured", "Excluded", "Failed", "Blocked"} : TransitionRow(r, s)
    \/ IdempotentReplay

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ rowCount \in 0..2
    /\ rowState \in [1..2 -> {"Pending", "Captured", "Excluded", "Failed", "Blocked"}]
    /\ rowSeq \in [1..2 -> 0..2]
    /\ rosterStatus \in {"Incomplete", "CompleteWithGaps", "Complete"}

EmptyRosterNeverComplete ==
    (rowCount = 0) => (rosterStatus = "Incomplete")

RosterStatusConsistent ==
    rosterStatus = ComputeStatus(rowCount, rowState)

TerminalImmutability ==
    \A r \in ActiveRows :
        (rowState[r] \in {"Captured", "Excluded"}) => (rowState'[r] = rowState[r])
TerminalImmutableProp == [][TerminalImmutability]_vars
====
