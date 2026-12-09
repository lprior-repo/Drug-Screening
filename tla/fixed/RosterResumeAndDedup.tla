---- MODULE RosterResumeAndDedup ----
EXTENDS Naturals

\* Fixed main.rs market-evidence roster loop:
\* outcome_by_symbol records (state, Option<receipt>, Option<reason>) for ALL
\* attempted symbols (Captured, Blocked, AND Failed) so duplicate rows mirror
\* the exact same state and receipt linkage without repeating provider calls.
VARIABLES
    fetchOutcome,       \* "captured" | "blocked" | "failed"
    row1State,          \* "pending" | "captured" | "blocked" | "failed"
    row2State,          \* "pending" | "captured" | "blocked" | "failed"
    providerCalls,      \* 0..1
    phase               \* "row1" | "row2" | "done"

vars == <<fetchOutcome, row1State, row2State, providerCalls, phase>>

Init ==
    /\ fetchOutcome \in {"captured", "blocked", "failed"}
    /\ row1State = "pending"
    /\ row2State = "pending"
    /\ providerCalls = 0
    /\ phase = "row1"

ProcessRow1 ==
    /\ phase = "row1"
    /\ row1State' = fetchOutcome
    /\ providerCalls' = 1
    /\ phase' = "row2"
    /\ UNCHANGED <<fetchOutcome, row2State>>

ProcessRow2 ==
    /\ phase = "row2"
    /\ row2State' = row1State
    /\ phase' = "done"
    /\ UNCHANGED <<fetchOutcome, row1State, providerCalls>>

Done == phase = "done" /\ UNCHANGED vars
Next == ProcessRow1 \/ ProcessRow2 \/ Done
Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ fetchOutcome \in {"captured", "blocked", "failed"}
    /\ row1State \in {"pending", "captured", "blocked", "failed"}
    /\ row2State \in {"pending", "captured", "blocked", "failed"}
    /\ providerCalls \in {0, 1}
    /\ phase \in {"row1", "row2", "done"}

DuplicateSymbolStateConsistent ==
    (phase = "done") => (row1State = row2State)

AtMostOneProviderCall ==
    providerCalls <= 1
====
