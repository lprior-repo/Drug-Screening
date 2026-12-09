---- MODULE SupplementAtomicApply ----
EXTENDS Naturals

\* Fixed supplement::apply: validate all facts into a working copy, stage payload,
\* then swap/commit atomically
VARIABLES
    fact2Valid,
    stageOk,
    mutatedFields,
    payloadStaged,
    attemptRecorded,
    result              \* "running" | "validated" | "ok" | "err"

vars == <<fact2Valid, stageOk, mutatedFields, payloadStaged, attemptRecorded, result>>

Init ==
    /\ fact2Valid \in BOOLEAN
    /\ stageOk \in BOOLEAN
    /\ mutatedFields = 0
    /\ payloadStaged = FALSE
    /\ attemptRecorded = FALSE
    /\ result = "running"

ValidateAll ==
    /\ result = "running"
    /\ IF fact2Valid
       THEN result' = "validated"
       ELSE result' = "err"
    /\ UNCHANGED <<fact2Valid, stageOk, mutatedFields, payloadStaged, attemptRecorded>>

StageAndCommit ==
    /\ result = "validated"
    /\ IF stageOk
       THEN /\ mutatedFields' = 2
            /\ payloadStaged' = TRUE
            /\ attemptRecorded' = TRUE
            /\ result' = "ok"
       ELSE /\ result' = "err"
            /\ UNCHANGED <<mutatedFields, payloadStaged, attemptRecorded>>
    /\ UNCHANGED <<fact2Valid, stageOk>>

Done ==
    /\ result \in {"ok", "err"}
    /\ UNCHANGED vars

Next == ValidateAll \/ StageAndCommit \/ Done
Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ fact2Valid \in BOOLEAN
    /\ stageOk \in BOOLEAN
    /\ mutatedFields \in {0, 2}
    /\ payloadStaged \in BOOLEAN
    /\ attemptRecorded \in BOOLEAN
    /\ result \in {"running", "validated", "ok", "err"}

SupplementAllOrNothing ==
    /\ (result = "err") => (mutatedFields = 0 /\ ~payloadStaged /\ ~attemptRecorded)
    /\ (result = "ok") => (mutatedFields = 2 /\ payloadStaged /\ attemptRecorded)
====
