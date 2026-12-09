---- MODULE Filter4GatesAndTiming ----
EXTENDS Naturals

\* Explicit, fixed Filter 4 Step-0 Gate Dominance & Multi-Week Trend Timing State Machine
VARIABLES
    gates,           \* [1..5 -> {"Pass", "Fail", "Missing", "Review"}]
    f4Status,        \* "Init", "Pass", "ValueTrap", "DataIncomplete", "ReviewRequired"
    blockingReviews, \* 0..5
    \* Multi-week trend timing (2 weeks modeled)
    week,
    priorWasWeakOrWait, \* BOOLEAN (strictly tracks Weak | WaitForStabilization, NOT Unverified!)
    curTiming,          \* "None", "Unverified", "Weak", "WaitForStabilization", "Confirmed"
    curStabReq          \* BOOLEAN

vars == <<gates, f4Status, blockingReviews, week, priorWasWeakOrWait, curTiming, curStabReq>>

Init ==
    /\ gates \in [1..5 -> {"Pass", "Fail", "Missing", "Review"}]
    /\ f4Status = "Init"
    /\ blockingReviews = 0
    /\ week = 1
    /\ priorWasWeakOrWait = FALSE
    /\ curTiming = "None"
    /\ curStabReq = FALSE

\* FIX 1 & 2: Two-phase gate aggregation:
\*   Precedence: Fail (ValueTrap) > Missing (DataIncomplete) > Review (ReviewRequired) > Pass
\*   Only emit blocking ReviewItems when no gate Failed or is Missing!
EvaluateGates ==
    /\ f4Status = "Init"
    /\ IF \E i \in 1..5 : gates[i] = "Fail" THEN
          /\ f4Status' = "ValueTrap"
          /\ blockingReviews' = 0
       ELSE IF \E i \in 1..5 : gates[i] = "Missing" THEN
          /\ f4Status' = "DataIncomplete"
          /\ blockingReviews' = 0
       ELSE IF \E i \in 1..5 : gates[i] = "Review" THEN
          /\ f4Status' = "ReviewRequired"
          /\ blockingReviews' = 1
       ELSE
          /\ f4Status' = "Pass"
          /\ blockingReviews' = 0
    /\ UNCHANGED <<gates, week, priorWasWeakOrWait, curTiming, curStabReq>>

\* FIX 3: Trend stabilization latch only carries forward Weak | WaitForStabilization (never Unverified)
AdvanceTrend(bottom, review) ==
    /\ f4Status /= "Init"
    /\ week <= 2
    /\ bottom \in {"True", "False", "None"}
    /\ review \in {"None", "Waiting", "Stabilized"}
    /\ LET nextState ==
            IF bottom = "None" THEN
                IF priorWasWeakOrWait THEN "WaitForStabilization" ELSE "Unverified"
            ELSE IF bottom = "True" THEN "Weak"
            ELSE IF review = "Waiting" THEN "WaitForStabilization"
            ELSE IF priorWasWeakOrWait /\ review /= "Stabilized" THEN "WaitForStabilization"
            ELSE "Confirmed"
           nextStab ==
            nextState = "WaitForStabilization"
            \/ (nextState = "Weak" /\ (f4Status = "Pass" \/ priorWasWeakOrWait))
       IN
       /\ curTiming' = nextState
       /\ curStabReq' = nextStab
       /\ priorWasWeakOrWait' = nextStab
       /\ week' = week + 1
    /\ UNCHANGED <<gates, f4Status, blockingReviews>>

DoneStutter ==
    /\ f4Status /= "Init" /\ week > 2
    /\ UNCHANGED vars

Next ==
    \/ EvaluateGates
    \/ \E b \in {"True", "False", "None"}, r \in {"None", "Waiting", "Stabilized"} : AdvanceTrend(b, r)
    \/ DoneStutter

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ gates \in [1..5 -> {"Pass", "Fail", "Missing", "Review"}]
    /\ f4Status \in {"Init", "Pass", "ValueTrap", "DataIncomplete", "ReviewRequired"}
    /\ blockingReviews \in 0..5
    /\ week \in 1..3
    /\ priorWasWeakOrWait \in BOOLEAN
    /\ curTiming \in {"None", "Unverified", "Weak", "WaitForStabilization", "Confirmed"}
    /\ curStabReq \in BOOLEAN

FailDominatesMissing ==
    (f4Status /= "Init" /\ \E i \in 1..5 : gates[i] = "Fail") => (f4Status = "ValueTrap")

NoOrphanedBlockingReviews ==
    (f4Status \in {"ValueTrap", "DataIncomplete", "Pass"}) => (blockingReviews = 0)

UnverifiedNeverLatchesStabilization ==
    (curTiming = "Unverified") => ~curStabReq
====
