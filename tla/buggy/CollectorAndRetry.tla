---- MODULE CollectorAndRetry ----
EXTENDS Naturals

\* Buggy Collector:
\* 1. max_attempts > 3 burns 3 live HTTP calls before failing with Error::Invalid
\* 2. merge() mutates self.payloads for item 1, then fails on item 2 -> orphan payload without attempt
\* 3. staged mode overwrites self.current on 2nd fetch -> payload(0) fails with Integrity
VARIABLES
    staged,
    liveCallsBurned,
    maxAttemptsInput,   \* 3 or 4
    preflightError,
    payloadCount,       \* payloads in target collector
    attemptCount,       \* attempts in target collector
    currentIdx,         \* last staged payload index (-1 if none)
    firstPayloadReadable,
    phase               \* "init" | "fetch1" | "fetch2" | "merge_fail" | "done"

vars == <<staged, liveCallsBurned, maxAttemptsInput, preflightError,
          payloadCount, attemptCount, currentIdx, firstPayloadReadable, phase>>

Init ==
    /\ staged \in BOOLEAN
    /\ liveCallsBurned = 0
    /\ maxAttemptsInput \in {3, 4}
    /\ preflightError = FALSE
    /\ payloadCount = 0
    /\ attemptCount = 0
    /\ currentIdx = 0
    /\ firstPayloadReadable = TRUE
    /\ phase = "init"

\* Bug: when max_attempts=4, loop executes 3 live HTTP calls before returning Error::Invalid
FetchWithBadAttempts ==
    /\ phase = "init"
    /\ maxAttemptsInput = 4
    /\ liveCallsBurned' = 3
    /\ preflightError' = TRUE
    /\ phase' = "done"
    /\ UNCHANGED <<staged, maxAttemptsInput, payloadCount, attemptCount, currentIdx, firstPayloadReadable>>

\* First fetch succeeds
Fetch1 ==
    /\ phase = "init"
    /\ maxAttemptsInput = 3
    /\ payloadCount' = 1
    /\ attemptCount' = 1
    /\ currentIdx' = 1
    /\ phase' = "fetch1"
    /\ UNCHANGED <<staged, liveCallsBurned, maxAttemptsInput, preflightError, firstPayloadReadable>>

\* Second fetch in staged mode overwrites self.current -> payload(1) unreadable
Fetch2 ==
    /\ phase = "fetch1"
    /\ payloadCount' = 2
    /\ attemptCount' = 2
    /\ currentIdx' = 2
    /\ firstPayloadReadable' = IF staged THEN FALSE ELSE TRUE
    /\ phase' = "fetch2"
    /\ UNCHANGED <<staged, liveCallsBurned, maxAttemptsInput, preflightError>>

\* Merge from worker fails on 2nd payload after mutating self.payloads for 1st payload
MergePartialFail ==
    /\ phase = "fetch2"
    /\ payloadCount' = payloadCount + 1  \* orphan payload added!
    /\ phase' = "done"                   \* attempts NOT extended!
    /\ UNCHANGED <<staged, liveCallsBurned, maxAttemptsInput, preflightError,
                   attemptCount, currentIdx, firstPayloadReadable>>

Done ==
    /\ phase = "done"
    /\ UNCHANGED vars

Next ==
    \/ FetchWithBadAttempts
    \/ Fetch1
    \/ Fetch2
    \/ MergePartialFail
    \/ Done

Spec == Init /\ [][Next]_vars

PreFlightAttemptsBound == preflightError => liveCallsBurned = 0
MergeAtomic == payloadCount = attemptCount
StagedPayloadAccessible == firstPayloadReadable
====
