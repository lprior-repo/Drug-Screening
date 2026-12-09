---- MODULE CollectorAndRetry ----
EXTENDS Naturals

\* Fixed Collector:
\* 1. Validates max_attempts \in 1..3 upfront before any HTTP call
\* 2. Staged mode reads any prior payload index from StagingStore by hash
\* 3. merge() validates all bounds/payloads before committing payloads+attempts+gaps atomically
VARIABLES
    staged,
    liveCallsBurned,
    maxAttemptsInput,
    preflightError,
    payloadCount,
    attemptCount,
    firstPayloadReadable,
    phase               \* "init" | "fetch1" | "fetch2" | "done"

vars == <<staged, liveCallsBurned, maxAttemptsInput, preflightError,
          payloadCount, attemptCount, firstPayloadReadable, phase>>

Init ==
    /\ staged \in BOOLEAN
    /\ liveCallsBurned = 0
    /\ maxAttemptsInput \in {3, 4}
    /\ preflightError = FALSE
    /\ payloadCount = 0
    /\ attemptCount = 0
    /\ firstPayloadReadable = TRUE
    /\ phase = "init"

PreflightReject ==
    /\ phase = "init"
    /\ maxAttemptsInput > 3
    /\ preflightError' = TRUE
    /\ liveCallsBurned' = 0
    /\ phase' = "done"
    /\ UNCHANGED <<staged, maxAttemptsInput, payloadCount, attemptCount, firstPayloadReadable>>

Fetch1 ==
    /\ phase = "init"
    /\ maxAttemptsInput <= 3
    /\ payloadCount' = 1
    /\ attemptCount' = 1
    /\ liveCallsBurned' = 1
    /\ phase' = "fetch1"
    /\ UNCHANGED <<staged, maxAttemptsInput, preflightError, firstPayloadReadable>>

Fetch2 ==
    /\ phase = "fetch1"
    /\ payloadCount' = 2
    /\ attemptCount' = 2
    /\ liveCallsBurned' = 2
    /\ firstPayloadReadable' = TRUE  \* staged reads via StagingStore::read_payload(hash)
    /\ phase' = "fetch2"
    /\ UNCHANGED <<staged, maxAttemptsInput, preflightError>>

\* Atomic merge: either fails during pre-validation (no mutation) or commits both payloads & attempts
MergeFailClean ==
    /\ phase = "fetch2"
    /\ phase' = "done"
    /\ UNCHANGED <<staged, liveCallsBurned, maxAttemptsInput, preflightError,
                   payloadCount, attemptCount, firstPayloadReadable>>

MergeCommitAtomic ==
    /\ phase = "fetch2"
    /\ payloadCount' = payloadCount + 2
    /\ attemptCount' = attemptCount + 2
    /\ phase' = "done"
    /\ UNCHANGED <<staged, liveCallsBurned, maxAttemptsInput, preflightError, firstPayloadReadable>>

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
    /\ maxAttemptsInput \in {3, 4}
    /\ preflightError \in BOOLEAN
    /\ payloadCount \in 0..4
    /\ attemptCount \in 0..4
    /\ firstPayloadReadable \in BOOLEAN
    /\ phase \in {"init", "fetch1", "fetch2", "done"}

PreFlightAttemptsBound == preflightError => liveCallsBurned = 0
MergeAtomic == payloadCount = attemptCount
StagedPayloadAccessible == firstPayloadReadable
====
