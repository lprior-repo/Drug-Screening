---- MODULE RosterLifecycle ----
EXTENDS Naturals

\* Explicit Market Evidence Roster Lifecycle (src/market_evidence_store.rs)
CONSTANTS Rows \* e.g., {1, 2}

VARIABLES
    rowState,     \* [Rows -> {"Pending", "Captured", "Excluded", "Failed", "Blocked"}]
    rowSeq,       \* [Rows -> 0..3] (history sequence)
    rosterStatus  \* "Incomplete", "CompleteWithGaps", "Complete"

vars == <<rowState, rowSeq, rosterStatus>>

ComputeStatus(rs) ==
    IF \E r \in Rows : rs[r] = "Pending" THEN "Incomplete"
    ELSE IF \E r \in Rows : rs[r] \in {"Failed", "Blocked"} THEN "CompleteWithGaps"
    ELSE "Complete"

Init ==
    /\ rowState = [r \in Rows |-> "Pending"]
    /\ rowSeq = [r \in Rows |-> 0]
    /\ rosterStatus = "Incomplete"

TransitionRow(r, nextS) ==
    /\ rowState[r] \in {"Pending", "Failed", "Blocked"}
    /\ nextS \in {"Captured", "Excluded", "Failed", "Blocked"}
    /\ rowSeq[r] < 2
    /\ LET newRowState == [rowState EXCEPT ![r] = nextS] IN
       /\ rowState' = newRowState
       /\ rowSeq' = [rowSeq EXCEPT ![r] = rowSeq[r] + 1]
       /\ rosterStatus' = ComputeStatus(newRowState)

IdempotentReplay(r) ==
    /\ rowState[r] /= "Pending"
    /\ UNCHANGED vars

Next ==
    \/ \E r \in Rows, s \in {"Captured", "Excluded", "Failed", "Blocked"} : TransitionRow(r, s)
    \/ \E r \in Rows : IdempotentReplay(r)

RosterStatusConsistent ==
    rosterStatus = ComputeStatus(rowState)

TerminalImmutability ==
    \A r \in Rows :
        (rowState[r] \in {"Captured", "Excluded"}) => (rowState'[r] = rowState[r])
TerminalImmutableProp == [][TerminalImmutability]_vars
====
