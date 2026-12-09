---- MODULE QualificationGate ----
EXTENDS Naturals

\* Fixed qualification.rs:
\* Any unacceptable pack (or missing source_ref) strips the source from extracted_sources
\* and emits an ExtractionFailure so SourceCoverage, failures, and outcome.passed agree.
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
    /\ failureEntries' = IF (packOk /\ evidenceAcceptable) THEN 0 ELSE 1
    /\ filingSourcesComplete' = (packOk /\ evidenceAcceptable)
    /\ done' = TRUE
    /\ UNCHANGED <<packOk, evidenceAcceptable>>

Done == done /\ UNCHANGED vars

Next == Evaluate \/ Done
Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ packOk \in BOOLEAN
    /\ evidenceAcceptable \in BOOLEAN
    /\ outcomePassed \in BOOLEAN
    /\ failureEntries \in {0, 1}
    /\ filingSourcesComplete \in BOOLEAN
    /\ done \in BOOLEAN

FailedOutcomeRecordedInFailures ==
    (done /\ ~outcomePassed) => (failureEntries > 0 /\ ~filingSourcesComplete)
PassedOutcomeClean ==
    (done /\ outcomePassed) => (failureEntries = 0 /\ filingSourcesComplete)
====
