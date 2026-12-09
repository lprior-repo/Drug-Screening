---- MODULE RosterLifecycle ----
EXTENDS Naturals
\* Buggy roster_status_from_states(&[]): vacuously returns Complete on empty slice
VARIABLES rowCount, status, done
vars == <<rowCount, status, done>>
Init == rowCount \in {0, 1} /\ status = "init" /\ done = FALSE
Compute == ~done /\ status' = "complete" /\ done' = TRUE /\ UNCHANGED rowCount
Done == done /\ UNCHANGED vars
Next == Compute \/ Done
Spec == Init /\ [][Next]_vars
EmptyRosterNeverComplete == (done /\ rowCount = 0) => (status # "complete")
====
