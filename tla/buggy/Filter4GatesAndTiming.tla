---- MODULE Filter4GatesAndTiming ----
EXTENDS Naturals

\* Models src/filter4/decision.rs:349-377 (gate order & review emission)
\* and src/filter4/timing.rs:42-110 (multi-week trend stabilization latch)
VARIABLES
    step,
    \* Gate array: 1=cash_profitability, 2=cash_conversion, 3=accruals, 4=dilution, 5=asset_growth
    gates,         \* [1..5 -> {"Pass", "Fail", "Missing", "Review"}]
    f4Status,      \* "Init", "Pass", "ValueTrap", "DataIncomplete", "ReviewRequired", "WatchTrend", "WatchPrice"
    blockingReviews, \* 0..5
    \* Multi-week timing state
    week,
    priorStatus,   \* "None", "Pass", "WatchTrend", "WatchPrice"
    priorTiming,   \* "None", "Unverified", "Weak", "WaitForStabilization", "Confirmed"
    priorStabReq,  \* BOOLEAN
    curTiming,     \* "None", "Unverified", "Weak", "WaitForStabilization", "Confirmed"
    curStabReq     \* BOOLEAN

vars == <<step, gates, f4Status, blockingReviews, week, priorStatus, priorTiming,
          priorStabReq, curTiming, curStabReq>>

Init ==
    /\ step = 1
    /\ gates \in [1..5 -> {"Pass", "Fail", "Missing", "Review"}]
    /\ f4Status = "Init"
    /\ blockingReviews = 0
    /\ week = 1
    /\ priorStatus = "None"
    /\ priorTiming = "None"
    /\ priorStabReq = FALSE
    /\ curTiming = "None"
    /\ curStabReq = FALSE

\* filter4/decision.rs:350-375: sequential loop with early return on Fail/Missing
EvalNextGate ==
    /\ step <= 5
    /\ f4Status \in {"Init", "ReviewRequired"}
    /\ LET g == gates[step] IN
       IF g = "Fail" THEN
          /\ f4Status' = "ValueTrap"
          /\ step' = 6
          /\ UNCHANGED blockingReviews
       ELSE IF g = "Missing" THEN
          /\ f4Status' = "DataIncomplete"
          /\ step' = 6
          /\ UNCHANGED blockingReviews
       ELSE IF g = "Review" THEN
          /\ f4Status' = "ReviewRequired"
          /\ blockingReviews' = blockingReviews + 1
          /\ step' = step + 1
       ELSE
          /\ step' = step + 1
          /\ UNCHANGED <<f4Status, blockingReviews>>
    /\ UNCHANGED <<gates, week, priorStatus, priorTiming, priorStabReq, curTiming, curStabReq>>

FinishGates ==
    /\ step = 6
    /\ f4Status = "Init"
    /\ f4Status' = "Pass"
    /\ UNCHANGED <<step, gates, blockingReviews, week, priorStatus, priorTiming,
                   priorStabReq, curTiming, curStabReq>>

DoneStutter ==
    /\ step = 6 /\ f4Status /= "Init"
    /\ UNCHANGED vars

Next ==
    \/ EvalNextGate
    \/ FinishGates
    \/ DoneStutter

\* INVARIANTS
FailDominatesMissing ==
    (step = 6 /\ \E i \in 1..5 : gates[i] = "Fail") => (f4Status = "ValueTrap")

NoOrphanedBlockingReviews ==
    (step = 6 /\ f4Status \in {"ValueTrap", "DataIncomplete"}) => (blockingReviews = 0)
====
