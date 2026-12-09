---- MODULE ParallelWorkerPool ----
EXTENDS Naturals

\* Models src/sources/parallel.rs:19-102
CONSTANTS Workers, NumJobs

VARIABLES
    spawned,         \* 0..Workers (could be 0 if provider.worker() returns None or workers=0)
    nextJob,         \* 1..(NumJobs+1)
    stopFlag,        \* BOOLEAN
    inFlight,        \* 0..Workers
    resultsCount,    \* 0..NumJobs
    collectorDirty,  \* BOOLEAN (evidence merged into collector)
    hadFailure,      \* BOOLEAN
    done             \* BOOLEAN

vars == <<spawned, nextJob, stopFlag, inFlight, resultsCount, collectorDirty, hadFailure, done>>

Init ==
    /\ spawned \in 0..Workers
    /\ nextJob = 1
    /\ stopFlag = FALSE
    /\ inFlight = 0
    /\ resultsCount = 0
    /\ collectorDirty = FALSE
    /\ hadFailure = FALSE
    /\ done = FALSE

StartJob ==
    /\ ~done
    /\ spawned > 0
    /\ inFlight < spawned
    /\ ~stopFlag
    /\ nextJob <= NumJobs
    /\ nextJob' = nextJob + 1
    /\ inFlight' = inFlight + 1
    /\ UNCHANGED <<spawned, stopFlag, resultsCount, collectorDirty, hadFailure, done>>

\* Worker finishes a job with Ok or Err; coordinator merges evidence into collector (parallel.rs:52)
CompleteJob(ok) ==
    /\ ~done
    /\ inFlight > 0
    /\ inFlight' = inFlight - 1
    /\ collectorDirty' = TRUE
    /\ IF ok THEN
          /\ resultsCount' = resultsCount + 1
          /\ UNCHANGED <<stopFlag, hadFailure>>
       ELSE
          /\ stopFlag' = TRUE
          /\ hadFailure' = TRUE
          /\ UNCHANGED resultsCount
    /\ UNCHANGED <<spawned, nextJob, done>>

FinishPool ==
    /\ ~done
    /\ inFlight = 0
    /\ (spawned = 0 \/ stopFlag \/ nextJob > NumJobs)
    /\ done' = TRUE
    /\ UNCHANGED <<spawned, nextJob, stopFlag, inFlight, resultsCount, collectorDirty, hadFailure>>

DoneStutter ==
    /\ done
    /\ UNCHANGED vars

Next ==
    \/ StartJob
    \/ \E ok \in {TRUE, FALSE} : CompleteJob(ok)
    \/ FinishPool
    \/ DoneStutter

\* INVARIANTS
NonEmptyJobsNeverSilentlyDropped ==
    (done /\ ~hadFailure) => (resultsCount = NumJobs)

FailedCollectLeavesCollectorClean ==
    (done /\ hadFailure) => ~collectorDirty
====
