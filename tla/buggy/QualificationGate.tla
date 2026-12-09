---- MODULE QualificationGate ----
EXTENDS Naturals

\* Buggy qualification.rs:
\* When assemble_with_amendments returns Ok(pack) but group_source_evidence_acceptable(pack)
\* is FALSE, outcome.passed=FALSE and group.failed increments, yet source_failures is empty,
\* failures vec is empty, and filing_sources_complete stays TRUE.
VARIABLES
    packOk,
    evidenceAcceptable,
    outcomePassed,
    failureEntries,
    filingSourcesComplete,
    done

vars == <<packOk, evidenceAcceptable, outcomePassed, failureEntries, filingSourcesComplete, done>>

Init ==
    /\ packOk \in BOOLEAN
    /\ evidenceAcceptable \in BOOLEAN
    /\ outcomePassed = FALSE
    /\ failureEntries = 0
    /\ filingSourcesComplete = TRUE
    /\ done = FALSE

Evaluate ==
    /\ ~done
    /\ outcomePassed' = (packOk /\ evidenceAcceptable)
    \* Bug: only records failures when ~packOk, ignoring packOk /\ ~evidenceAcceptable
    /\ failureEntries' = IF ~packOk THEN 1 ELSE 0
    /\ filingSourcesComplete' = IF ~packOk THEN FALSE ELSE TRUE
    /\ done' = TRUE
    /\ UNCHANGED <<packOk, evidenceAcceptable>>

Done == done /\ UNCHANGED vars

Next == Evaluate \/ Done
Spec == Init /\ [][Next]_vars

FailedOutcomeRecordedInFailures ==
    (done /\ ~outcomePassed) => (failureEntries > 0 /\ ~filingSourcesComplete)
====
