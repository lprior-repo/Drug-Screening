---- MODULE CollectorAndRetry ----
EXTENDS Naturals

\* Fixed Collector (src/sources/collect.rs + src/sources/free.rs):
\* Refinement map:
\*   maxAttemptsInput -> Collector.max_attempts (validated in 1..=3 before HTTP loop, BUG-16)
\*   liveCallsBurned  -> HTTP calls issued before validation error
\*   staged           -> Collector.staging.is_some() (disk-staged keeps only latest payload in RAM
\*                       by design per src/sources/enrich.rs:1030)
\*   payloadCount / attemptCount -> Collector.references.len() / Collector.attempts.len()
\*   MergeFailClean / MergeCommitAtomic -> pre-validated Collector::merge() (BUG-22, BUG-31)

VARIABLES
    staged,
    liveCallsBurned,
    maxAttemptsInput,
    preflightError,
    payloadCount,
    attemptCount,
    phase               \* "init" | "fetch1" | "fetch2" | "done"

vars == <<staged, liveCallsBurned, maxAttemptsInput, preflightError,
          payloadCount, attemptCount, phase>>

Init ==
    /\ staged \in BOOLEAN
    /\ liveCallsBurned = 0
    /\ maxAttemptsInput \in {0, 3, 4}
    /\ preflightError = FALSE
    /\ payloadCount = 0
    /\ attemptCount = 0
    /\ phase = "init"

PreflightReject ==
    /\ phase = "init"
    /\ (maxAttemptsInput = 0 \/ maxAttemptsInput > 3)
    /\ preflightError' = TRUE
    /\ liveCallsBurned' = 0
    /\ phase' = "done"
    /\ UNCHANGED <<staged, maxAttemptsInput, payloadCount, attemptCount>>

Fetch1 ==
    /\ phase = "init"
    /\ maxAttemptsInput \in 1..3
    /\ payloadCount' = 1
    /\ attemptCount' = 1
    /\ liveCallsBurned' = 1
    /\ phase' = "fetch1"
    /\ UNCHANGED <<staged, maxAttemptsInput, preflightError>>

Fetch2 ==
    /\ phase = "fetch1"
    /\ payloadCount' = 2
    /\ attemptCount' = 2
    /\ liveCallsBurned' = 2
    /\ phase' = "fetch2"
    /\ UNCHANGED <<staged, maxAttemptsInput, preflightError>>

\* Atomic merge: either fails during pre-validation (no mutation) or commits both payloads & attempts
MergeFailClean ==
    /\ phase = "fetch2"
    /\ phase' = "done"
    /\ UNCHANGED <<staged, liveCallsBurned, maxAttemptsInput, preflightError,
                   payloadCount, attemptCount>>

MergeCommitAtomic ==
    /\ phase = "fetch2"
    /\ payloadCount' = payloadCount + 2
    /\ attemptCount' = attemptCount + 2
    /\ phase' = "done"
    /\ UNCHANGED <<staged, liveCallsBurned, maxAttemptsInput, preflightError>>

Done ==
    /\ phase = "done"
    /\ UNCHANGED vars

Next ==
    \/ PreflightReject
    \/ Fetch1
    \/ Fetch2
    \/ MergeFailClean
    \/ MergeCommitAtomic
    \/ Done

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ staged \in BOOLEAN
    /\ liveCallsBurned \in 0..2
    /\ maxAttemptsInput \in {0, 3, 4}
    /\ preflightError \in BOOLEAN
    /\ payloadCount \in 0..4
    /\ attemptCount \in 0..4
    /\ phase \in {"init", "fetch1", "fetch2", "done"}

PreFlightAttemptsBound == preflightError => liveCallsBurned = 0
MergeAtomic == payloadCount = attemptCount
====
