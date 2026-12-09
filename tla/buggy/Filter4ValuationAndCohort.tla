---- MODULE Filter4ValuationAndCohort ----
EXTENDS Integers

\* Buggy valuation.rs + comparisons.rs:
\* 1. standard_value assigns positive lens ("ncav" or "growth") even when value <= 0,
\*    then filters value > 0 to None -> (None, "ncav") contradiction
\* 2. compare_alternatives builds comparables cohort BEFORE alternatives review,
\*    leaving declined (AnchorFailed) companies inside comparables
VARIABLES
    floorVal,           \* -1, 0, 1
    epvVal,             \* -1, 0, 1
    growthVal,          \* -1, 0, 1
    lens,               \* "none" | "ncav" | "epv" | "growth"
    intrinsicPos,       \* BOOLEAN
    altApproval,        \* "approved" | "declined"
    inComparables,      \* BOOLEAN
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
           bestLens == IF floorVal >= epvVal /\ floorVal >= growthVal THEN "ncav"
                       ELSE IF growthVal > epvVal THEN "growth" ELSE "epv"
       IN /\ lens' = bestLens
          /\ intrinsicPos' = (bestVal > 0)
    \* Bug: company added to comparables BEFORE checking altApproval
    /\ inComparables' = TRUE
    /\ finalStatus' = IF altApproval = "declined" THEN "anchor_failed" ELSE "pass"
    /\ phase' = "done"
    /\ UNCHANGED <<floorVal, epvVal, growthVal, altApproval>>

Done ==
    /\ phase = "done"
    /\ UNCHANGED vars

Next == Evaluate \/ Done
Spec == Init /\ [][Next]_vars

ValuationLensValueConsistent ==
    (phase = "done") => ((lens = "none") <=> ~intrinsicPos)
ComparablesOnlyFinalPassers ==
    (phase = "done" /\ inComparables) => (finalStatus = "pass")
====
