---- MODULE SupplementAtomicApply ----
EXTENDS Naturals

\* Buggy supplement::apply: mutates issuer.annuals in-place inside loop before
\* validating later facts or staging payload
VARIABLES
    fact2Valid,
    mutatedFields,      \* 0, 1, 2
    payloadStaged,
    attemptRecorded,
    result              \* "running" | "ok" | "err"

vars == <<fact2Valid, mutatedFields, payloadStaged, attemptRecorded, result>>

Init ==
    /\ fact2Valid \in BOOLEAN
    /\ mutatedFields = 0
    /\ payloadStaged = FALSE
    /\ attemptRecorded = FALSE
    /\ result = "running"

ApplyFact1 ==
    /\ result = "running"
    /\ mutatedFields = 0
    /\ mutatedFields' = 1
    /\ UNCHANGED <<fact2Valid, payloadStaged, attemptRecorded, result>>

ApplyFact2 ==
    /\ result = "running"
    /\ mutatedFields = 1
    /\ IF fact2Valid
       THEN /\ mutatedFields' = 2
            /\ payloadStaged' = TRUE
            /\ attemptRecorded' = TRUE
            /\ result' = "ok"
       ELSE /\ result' = "err"  \* Fact 1 mutation leaked!
            /\ UNCHANGED <<mutatedFields, payloadStaged, attemptRecorded>>
    /\ UNCHANGED fact2Valid

Done ==
    /\ result \in {"ok", "err"}
    /\ UNCHANGED vars

Next == ApplyFact1 \/ ApplyFact2 \/ Done
Spec == Init /\ [][Next]_vars

SupplementAllOrNothing ==
    /\ (result = "err") => (mutatedFields = 0 /\ ~payloadStaged /\ ~attemptRecorded)
    /\ (result = "ok") => (mutatedFields = 2 /\ payloadStaged /\ attemptRecorded)
====
