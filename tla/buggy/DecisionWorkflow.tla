---- MODULE DecisionWorkflow ----
EXTENDS Naturals

\* Models src/decision.rs:406-587 + src/workflow/engine.rs:107-184, 466-471, 569
VARIABLES
    phase,               \* "Init", "Aggregated", "PreviewDone", "FinalDone"
    metricsComplete,     \* BOOLEAN
    priceInBand,         \* BOOLEAN
    priceAtTrigger,      \* BOOLEAN
    lightPass,           \* BOOLEAN
    deepComplete,        \* BOOLEAN
    hardStopFailed,      \* BOOLEAN (verified_fail on filters 1..=3)
    ownerFiltersEmpty,   \* BOOLEAN (engine.rs:569 hardcodes vec![])
    ownerActuallyFailed, \* BOOLEAN (owner actually rejected, but dropped by engine.rs:569)
    reconStatus,         \* "None", "Passed", "Failed"
    previewStatus,       \* Status
    finalStatus,         \* Status
    regLightHash,        \* 0..2
    auditOwnLightHash,   \* 0..2
    auditUsedLightHash   \* 0..2

vars == <<phase, metricsComplete, priceInBand, priceAtTrigger, lightPass, deepComplete,
          hardStopFailed, ownerFiltersEmpty, ownerActuallyFailed, reconStatus,
          previewStatus, finalStatus, regLightHash, auditOwnLightHash, auditUsedLightHash>>

DecideStatus(mComp, pBand, pTrig, lPass, dComp, hardStop, ownEmpty, recon) ==
    LET reqRecon == pBand /\ lPass
        reconPending == reqRecon /\ (recon = "None")
    IN
    IF ~mComp \/ (recon = "Failed") \/ reconPending THEN "DataIncomplete"
    ELSE IF hardStop THEN "Rejected"
    ELSE IF ~lPass THEN "NeedsResearch"
    ELSE IF ~pBand THEN "Watchlist"
    ELSE IF ~dComp THEN "DeepReview"
    \* decision.rs:519-524: empty owner_filters -> .any() is FALSE!
    ELSE IF (~ownEmpty) THEN "DeepReview"
    ELSE IF ~pTrig THEN "Watchlist"
    ELSE "ReadyForDecision"

Init ==
    /\ phase = "Init"
    /\ metricsComplete \in {TRUE}
    /\ priceInBand \in {TRUE}
    /\ priceAtTrigger \in {TRUE, FALSE}
    /\ lightPass \in {TRUE}
    /\ deepComplete \in {TRUE}
    /\ hardStopFailed \in {TRUE, FALSE}
    /\ ownerFiltersEmpty = TRUE  \* engine.rs:569 hardcodes owner_filters: vec![]
    /\ ownerActuallyFailed \in {TRUE, FALSE}
    /\ reconStatus = "None"
    /\ previewStatus = "None"
    /\ finalStatus = "None"
    /\ regLightHash = 1
    /\ auditOwnLightHash = 2
    /\ auditUsedLightHash = 0

Aggregate ==
    /\ phase = "Init"
    \* engine.rs:108-109, 466-471: ctx.light_answer_hash is set by regular, NOT reset for audit!
    /\ auditUsedLightHash' = IF regLightHash /= 0 THEN regLightHash ELSE auditOwnLightHash
    /\ phase' = "Aggregated"
    /\ UNCHANGED <<metricsComplete, priceInBand, priceAtTrigger, lightPass, deepComplete,
                   hardStopFailed, ownerFiltersEmpty, ownerActuallyFailed, reconStatus,
                   previewStatus, finalStatus, regLightHash, auditOwnLightHash>>

RunPreview ==
    /\ phase = "Aggregated"
    /\ previewStatus' = DecideStatus(metricsComplete, priceInBand, priceAtTrigger,
                                     lightPass, deepComplete, hardStopFailed,
                                     ownerFiltersEmpty, "None")
    /\ phase' = "PreviewDone"
    /\ UNCHANGED <<metricsComplete, priceInBand, priceAtTrigger, lightPass, deepComplete,
                   hardStopFailed, ownerFiltersEmpty, ownerActuallyFailed, reconStatus,
                   finalStatus, regLightHash, auditOwnLightHash, auditUsedLightHash>>

\* engine.rs:164-184: skips reconciliation only if previewStatus \in {Rejected, Excluded}
RunReconcileAndFinal(reconRes) ==
    /\ phase = "PreviewDone"
    /\ reconRes \in {"Passed", "Failed"}
    /\ LET effectiveRecon == IF previewStatus \in {"Rejected", "Excluded"} THEN "None" ELSE reconRes
       IN
       /\ reconStatus' = effectiveRecon
       /\ finalStatus' = DecideStatus(metricsComplete, priceInBand, priceAtTrigger,
                                      lightPass, deepComplete, hardStopFailed,
                                      ownerFiltersEmpty, effectiveRecon)
       /\ phase' = "FinalDone"
    /\ UNCHANGED <<metricsComplete, priceInBand, priceAtTrigger, lightPass, deepComplete,
                   hardStopFailed, ownerFiltersEmpty, ownerActuallyFailed, previewStatus,
                   regLightHash, auditOwnLightHash, auditUsedLightHash>>

DoneStutter ==
    /\ phase = "FinalDone"
    /\ UNCHANGED vars

Next ==
    \/ Aggregate
    \/ RunPreview
    \/ \E r \in {"Passed", "Failed"} : RunReconcileAndFinal(r)
    \/ DoneStutter

\* INVARIANTS
HardStopNeverMaskedAsDataIncomplete ==
    (phase = "FinalDone" /\ hardStopFailed) => (finalStatus = "Rejected")

OwnerRejectionBlocksReady ==
    (phase = "FinalDone" /\ ownerActuallyFailed) => (finalStatus /= "ReadyForDecision")

AuditUsesOwnLightHash ==
    (phase /= "Init" /\ auditOwnLightHash /= 0) => (auditUsedLightHash = auditOwnLightHash)
====
