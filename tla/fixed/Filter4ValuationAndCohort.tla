---- MODULE Filter4ValuationAndCohort ----
EXTENDS Integers

\* Fixed valuation.rs + comparisons.rs:
\* 1. Only select a valuation lens when its candidate value > 0; otherwise lens = "none"
\* 2. Two-pass cohort: resolve alternatives review first, include only final Pass in comparables
VARIABLES
    floorVal,
    epvVal,
    growthVal,
    lens,               \* "none" | "ncav" | "epv" | "growth"
    intrinsicPos,
    altApproval,        \* "approved" | "declined"
    inComparables,
    finalStatus,        \* "pass" | "anchor_failed"
    phase               \* "init" | "done"

vars == <<floorVal, epvVal, growthVal, lens, intrinsicPos, altApproval,
          inComparables, finalStatus, phase>>

Init ==
    /\ floorVal \in {-1, 0, 1}
    /\ epvVal \in {-1, 0, 1}
    /\ growthVal \in {-1, 0, 1}
    /\ lens = "none"
    /\ intrinsicPos = FALSE
    /\ altApproval \in {"approved", "declined"}
    /\ inComparables = FALSE
    /\ finalStatus = "pass"
    /\ phase = "init"

Evaluate ==
    /\ phase = "init"
    /\ LET bestVal == IF floorVal >= epvVal /\ floorVal >= growthVal THEN floorVal
                      ELSE IF growthVal > epvVal THEN growthVal ELSE epvVal
           bestLens == IF bestVal <= 0 THEN "none"
                       ELSE IF floorVal >= epvVal /\ floorVal >= growthVal THEN "ncav"
                       ELSE IF growthVal > epvVal THEN "growth" ELSE "epv"
       IN /\ lens' = bestLens
          /\ intrinsicPos' = (bestVal > 0)
    /\ finalStatus' = IF altApproval = "declined" THEN "anchor_failed" ELSE "pass"
    /\ inComparables' = (altApproval = "approved")
    /\ phase' = "done"
    /\ UNCHANGED <<floorVal, epvVal, growthVal, altApproval>>

Done ==
    /\ phase = "done"
    /\ UNCHANGED vars

Next == Evaluate \/ Done
Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ floorVal \in {-1, 0, 1}
    /\ epvVal \in {-1, 0, 1}
    /\ growthVal \in {-1, 0, 1}
    /\ lens \in {"none", "ncav", "epv", "growth"}
    /\ intrinsicPos \in BOOLEAN
    /\ altApproval \in {"approved", "declined"}
    /\ inComparables \in BOOLEAN
    /\ finalStatus \in {"pass", "anchor_failed"}
    /\ phase \in {"init", "done"}

ValuationLensValueConsistent ==
    (phase = "done") => ((lens = "none") <=> ~intrinsicPos)
ComparablesOnlyFinalPassers ==
    (phase = "done" /\ inComparables) => (finalStatus = "pass")
====
