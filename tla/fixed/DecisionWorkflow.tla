---- MODULE DecisionWorkflow ----
EXTENDS Naturals

\* Explicit 7-filter Decision & Workflow Aggregation state machine
\* Refinement map:
\*   DecideStatus          -> src/decision.rs:decide (DataIncomplete precedes Rejected on unreconciled data,
\*                            while recording hard-stop failure in reasons per tests/decision.rs:233-260)
\*   Aggregate             -> src/workflow/engine.rs:aggregate (prefers audit group's own Part::Light hash
\*                            when present, falls back to regular light_answer_hash for blind deep audits
\*                            per tests/acceptance.rs:776-792)
\*   ownerDecisionPassed   -> src/workflow/engine.rs:aggregate (owner_filters implemented and wired in src/workflow/engine.rs:544-581)

VARIABLES
    phase,               \* "Init", "Aggregated", "PreviewDone", "FinalDone"
    metricsComplete,
    priceInBand,
    priceAtTrigger,
    lightPass,
    deepComplete,
    hardStopFailed,
    ownerDecisionPassed,
    reconStatus,
    previewStatus,
    finalStatus,
    regLightHash,
    auditOwnLightHash,   \* 0 = blind deep audit (no audit Light card), 2 = audit has own Light card
    auditUsedLightHash

vars == <<phase, metricsComplete, priceInBand, priceAtTrigger, lightPass, deepComplete,
          hardStopFailed, ownerDecisionPassed, reconStatus, previewStatus, finalStatus,
          regLightHash, auditOwnLightHash, auditUsedLightHash>>

Statuses == {"None", "DataIncomplete", "Rejected", "NeedsResearch", "Watchlist", "DeepReview", "ReadyForDecision"}

DecideStatus(mComp, pBand, pTrig, lPass, dComp, hardStop, ownPass, recon) ==
    LET reqRecon == pBand /\ lPass
        reconPending == reqRecon /\ (recon = "None")
    IN
    IF ~mComp \/ (recon = "Failed") \/ reconPending THEN "DataIncomplete"
    ELSE IF hardStop THEN "Rejected"
    ELSE IF ~lPass THEN "NeedsResearch"
    ELSE IF ~pBand THEN "Watchlist"
    ELSE IF ~dComp THEN "DeepReview"
    ELSE IF ~ownPass THEN "DeepReview"
    ELSE IF ~pTrig THEN "Watchlist"
    ELSE "ReadyForDecision"

Init ==
    /\ phase = "Init"
    /\ metricsComplete \in {TRUE, FALSE}
    /\ priceInBand \in {TRUE, FALSE}
    /\ priceAtTrigger \in {TRUE, FALSE}
    /\ lightPass \in {TRUE, FALSE}
    /\ deepComplete \in {TRUE, FALSE}
    /\ hardStopFailed \in {TRUE, FALSE}
    /\ ownerDecisionPassed \in {TRUE, FALSE}
    /\ reconStatus = "None"
    /\ previewStatus = "None"
    /\ finalStatus = "None"
    /\ regLightHash = 1
    /\ auditOwnLightHash \in {0, 2}
    /\ auditUsedLightHash = 0

\* Prefer audit group's own Part::Light hash if present; otherwise inherit regular light_answer_hash for blind deep audit
Aggregate ==
    /\ phase = "Init"
    /\ auditUsedLightHash' = IF auditOwnLightHash /= 0 THEN auditOwnLightHash ELSE regLightHash
    /\ phase' = "Aggregated"
    /\ UNCHANGED <<metricsComplete, priceInBand, priceAtTrigger, lightPass, deepComplete,
                   hardStopFailed, ownerDecisionPassed, reconStatus, previewStatus,
                   finalStatus, regLightHash, auditOwnLightHash>>

RunPreview ==
    /\ phase = "Aggregated"
    /\ previewStatus' = DecideStatus(metricsComplete, priceInBand, priceAtTrigger,
                                     lightPass, deepComplete, hardStopFailed,
                                     ownerDecisionPassed, "None")
    /\ phase' = "PreviewDone"
    /\ UNCHANGED <<metricsComplete, priceInBand, priceAtTrigger, lightPass, deepComplete,
                   hardStopFailed, ownerDecisionPassed, reconStatus, finalStatus,
                   regLightHash, auditOwnLightHash, auditUsedLightHash>>

RunReconcileAndFinal(reconRes) ==
    /\ phase = "PreviewDone"
    /\ reconRes \in {"Passed", "Failed"}
    /\ LET effectiveRecon == IF previewStatus \in {"Rejected", "Excluded"} THEN "None" ELSE reconRes
       IN
       /\ reconStatus' = effectiveRecon
       /\ finalStatus' = DecideStatus(metricsComplete, priceInBand, priceAtTrigger,
                                      lightPass, deepComplete, hardStopFailed,
                                      ownerDecisionPassed, effectiveRecon)
       /\ phase' = "FinalDone"
    /\ UNCHANGED <<metricsComplete, priceInBand, priceAtTrigger, lightPass, deepComplete,
                   hardStopFailed, ownerDecisionPassed, previewStatus,
                   regLightHash, auditOwnLightHash, auditUsedLightHash>>

DoneStutter ==
    /\ phase = "FinalDone"
    /\ UNCHANGED vars

Next ==
    \/ Aggregate
    \/ RunPreview
    \/ \E r \in {"Passed", "Failed"} : RunReconcileAndFinal(r)
    \/ DoneStutter

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ phase \in {"Init", "Aggregated", "PreviewDone", "FinalDone"}
    /\ metricsComplete \in BOOLEAN
    /\ priceInBand \in BOOLEAN
    /\ priceAtTrigger \in BOOLEAN
    /\ lightPass \in BOOLEAN
    /\ deepComplete \in BOOLEAN
    /\ hardStopFailed \in BOOLEAN
    /\ ownerDecisionPassed \in BOOLEAN
    /\ reconStatus \in {"None", "Passed", "Failed"}
    /\ previewStatus \in Statuses
    /\ finalStatus \in Statuses
    /\ regLightHash \in {1}
    /\ auditOwnLightHash \in {0, 2}
    /\ auditUsedLightHash \in 0..2

HardStopBlocksReady ==
    (phase = "FinalDone" /\ hardStopFailed) => (finalStatus \in {"DataIncomplete", "Rejected"})

OwnerRejectionBlocksReady ==
    (phase = "FinalDone" /\ ~ownerDecisionPassed) => (finalStatus /= "ReadyForDecision")

AuditLightHashResolution ==
    (phase /= "Init") =>
        (auditUsedLightHash = IF auditOwnLightHash /= 0 THEN auditOwnLightHash ELSE regLightHash)
====
