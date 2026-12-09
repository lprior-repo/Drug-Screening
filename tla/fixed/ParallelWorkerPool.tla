---- MODULE ParallelWorkerPool ----
EXTENDS Naturals

\* Explicit, fixed bounded worker pool (src/sources/parallel.rs)
CONSTANTS Workers, NumJobs

VARIABLES
    spawned,         \* 1..Workers (FIX 1: require workers >= 1 and provider.worker() valid, else sequential fallback)
    nextJob,
    stopFlag,
    inFlight,
    stagedEvidence,  \* buffered until all jobs succeed (FIX 2: transactional merge on success)
    collectorDirty,
    resultsCount,
    hadFailure,
    done

vars == <<spawned, nextJob, stopFlag, inFlight, stagedEvidence, collectorDirty, resultsCount, hadFailure, done>>

Init ==
    /\ spawned \in 1..Workers
    /\ nextJob = 1
    /\ stopFlag = FALSE
    /\ inFlight = 0
    /\ stagedEvidence = 0
    /\ collectorDirty = FALSE
    /\ resultsCount = 0
    /\ hadFailure = FALSE
    /\ done = FALSE

StartJob ==
    /\ ~done
    /\ inFlight < spawned
    /\ ~stopFlag
    /\ nextJob <= NumJobs
    /\ nextJob' = nextJob + 1
    /\ inFlight' = inFlight + 1
    /\ UNCHANGED <<spawned, stopFlag, stagedEvidence, collectorDirty, resultsCount, hadFailure, done>>

CompleteJob(ok) ==
    /\ ~done
    /\ inFlight > 0
    /\ inFlight' = inFlight - 1
    /\ IF ok THEN
          /\ resultsCount' = resultsCount + 1
          /\ stagedEvidence' = stagedEvidence + 1
          /\ UNCHANGED <<stopFlag, hadFailure>>
       ELSE
          /\ stopFlag' = TRUE
          /\ hadFailure' = TRUE
          /\ UNCHANGED <<resultsCount, stagedEvidence>>
    /\ UNCHANGED <<spawned, nextJob, collectorDirty, done>>

FinishPool ==
    /\ ~done
    /\ inFlight = 0
    /\ (stopFlag \/ nextJob > NumJobs)
    /\ collectorDirty' = (~hadFailure /\ stagedEvidence > 0)
    /\ done' = TRUE
    /\ UNCHANGED <<spawned, nextJob, stopFlag, inFlight, stagedEvidence, resultsCount, hadFailure>>

DoneStutter ==
    /\ done
    /\ UNCHANGED vars

Next ==
    \/ StartJob
    \/ \E ok \in {TRUE, FALSE} : CompleteJob(ok)
    \/ FinishPool
    \/ DoneStutter

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ spawned \in 1..Workers
    /\ nextJob \in 1..(NumJobs + 1)
    /\ stopFlag \in BOOLEAN
    /\ inFlight \in 0..Workers
    /\ stagedEvidence \in 0..NumJobs
    /\ collectorDirty \in BOOLEAN
    /\ resultsCount \in 0..NumJobs
    /\ hadFailure \in BOOLEAN
    /\ done \in BOOLEAN

NonEmptyJobsNeverSilentlyDropped ==
    (done /\ ~hadFailure) => (resultsCount = NumJobs)

FailedCollectLeavesCollectorClean ==
    (done /\ hadFailure) => ~collectorDirty
====
