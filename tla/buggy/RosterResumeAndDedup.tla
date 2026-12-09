---- MODULE RosterResumeAndDedup ----
EXTENDS Naturals

\* Buggy main.rs market-evidence roster loop:
\* Duplicate ticker in the same roster: if row 1 fails with Err -> row 1 = Failed,
\* row 2 hits !attempted_symbols.insert(sym) -> row 2 = Blocked (divergent state!)
VARIABLES
    fetchOutcome,       \* "captured" | "blocked" | "failed"
    row1State,          \* "pending" | "captured" | "blocked" | "failed"
    row2State,          \* "pending" | "captured" | "blocked" | "failed"
    phase               \* "row1" | "row2" | "done"

vars == <<fetchOutcome, row1State, row2State, phase>>

Init ==
    /\ fetchOutcome \in {"captured", "blocked", "failed"}
    /\ row1State = "pending"
    /\ row2State = "pending"
    /\ phase = "row1"

ProcessRow1 ==
    /\ phase = "row1"
    /\ row1State' = fetchOutcome
    /\ phase' = "row2"
    /\ UNCHANGED <<fetchOutcome, row2State>>

\* Bug: if row1 failed, receipt_by_symbol has no entry, so row2 falls into Blocked
ProcessRow2 ==
    /\ phase = "row2"
    /\ row2State' = IF fetchOutcome = "failed" THEN "blocked" ELSE fetchOutcome
    /\ phase' = "done"
    /\ UNCHANGED <<fetchOutcome, row1State>>

Done == phase = "done" /\ UNCHANGED vars
Next == ProcessRow1 \/ ProcessRow2 \/ Done
Spec == Init /\ [][Next]_vars

DuplicateSymbolStateConsistent ==
    (phase = "done") => (row1State = row2State)
====
