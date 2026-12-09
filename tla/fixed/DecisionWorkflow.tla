---- MODULE DecisionWorkflow ----
EXTENDS Naturals

\* Explicit, fixed 7-filter Decision & Workflow Aggregation state machine
VARIABLES
    phase,               \* "Init", "Aggregated", "PreviewDone", "FinalDone"
    metricsComplete,
    priceInBand,
    priceAtTrigger,
    lightPass,
    deepComplete,
    hardStopFailed,
    ownerDecisionPassed, \* Explicitly populated from owner filter verdicts (not hardcoded empty!)
    reconStatus,
    previewStatus,
    finalStatus,
    regLightHash,
    auditOwnLightHash,
    auditUsedLightHash

vars == <<phase, metricsComplete, priceInBand, priceAtTrigger, lightPass, deepComplete,
          hardStopFailed, ownerDecisionPassed, reconStatus, previewStatus, finalStatus,
          regLightHash, auditOwnLightHash, auditUsedLightHash>>

\* FIX 1: Hard-stop failure (Filters 1..=3) takes precedence over recon_pending / recon_failed
\* FIX 2: ownerDecisionPassed must be explicitly TRUE to reach ReadyForDecision
DecideStatus(mComp, pBand, pTrig, lPass, dComp, hardStop, ownPass, recon) ==
    LET reqRecon == pBand /\ lPass /\ ~hardStop
        reconPending == reqRecon /\ (recon = "None")
    IN
    IF ~mComp THEN "DataIncomplete"
    ELSE IF hardStop THEN "Rejected"
    ELSE IF (recon = "Failed") \/ reconPending THEN "DataIncomplete"
    ELSE IF ~lPass THEN "NeedsResearch"
    ELSE IF ~pBand THEN "Watchlist"
    ELSE IF ~dComp THEN "DeepReview"
    ELSE IF ~ownPass THEN "DeepReview"
    ELSE IF ~pTrig THEN "Watchlist"
    ELSE "ReadyForDecision"

Init ==
    /\ phase = "Init"
    /\ metricsComplete = TRUE
    /\ priceInBand = TRUE
    /\ priceAtTrigger \in {TRUE, FALSE}
    /\ lightPass = TRUE
    /\ deepComplete = TRUE
    /\ hardStopFailed \in {TRUE, FALSE}
    /\ ownerDecisionPassed \in {TRUE, FALSE}
    /\ reconStatus = "None"
    /\ previewStatus = "None"
    /\ finalStatus = "None"
    /\ regLightHash = 1
    /\ auditOwnLightHash = 2
    /\ auditUsedLightHash = 0

\* FIX 3: Isolate CardContext.light_answer_hash per group (regular vs audit)
Aggregate ==
    /\ phase = "Init"
    /\ auditUsedLightHash' = auditOwnLightHash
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

HardStopNeverMaskedAsDataIncomplete ==
    (phase = "FinalDone" /\ hardStopFailed) => (finalStatus = "Rejected")

OwnerRejectionBlocksReady ==
    (phase = "FinalDone" /\ ~ownerDecisionPassed) => (finalStatus /= "ReadyForDecision")

AuditUsesOwnLightHash ==
    (phase /= "Init" /\ auditOwnLightHash /= 0) => (auditUsedLightHash = auditOwnLightHash)
====
