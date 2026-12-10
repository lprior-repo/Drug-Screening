---- MODULE TwoStageFunnel ----
EXTENDS Naturals, FiniteSets

\* Buggy Two-Stage Filter 4 Funnel state machine:
\*   1. RunStage2Matching materializes only stage1Survivors into the ranking cohort
\*      (setting stage2CohortSize' = Cardinality(stage1Survivors \cap EligibleCohort(minCapActive))),
\*      shrinking the peer cohort below Stage 1's full EligibleCohort(minCapActive) and
\*      violating Stage2PreservesFullEligibleCohort.
\*   2. RunStage2Matching also skips checking ph = stage1PolicyHash (checking only sid),
\*      violating Stage2BindsSnapshotAndPolicy when Stage 2 runs under a stale/changed policy.

CONSTANTS
    Issuers,
    survMulti,
    survBadCik,
    trap,
    exclCoc,
    nanoCap,
    incomplete

ASSUME Issuers = {survMulti, survBadCik, trap, exclCoc, nanoCap, incomplete}
       /\ Cardinality(Issuers) = 6

VARIABLES
    incompletePolicy,
    minCapActive,
    snapshotId,
    policyHash,
    badCikState,
    stage1SnapshotId,
    stage1PolicyHash,
    stage1CohortSize,
    classified,
    stage1Survivors,
    stage1Rejected,
    stage1Codes,
    stage2Downloads,
    stage2DownloadTickers,
    stage2CohortSize,
    fullRunReviews,
    stage2Reviews,
    stage2ReviewTickers,
    phase

vars == <<incompletePolicy, minCapActive, snapshotId, policyHash, badCikState,
          stage1SnapshotId, stage1PolicyHash, stage1CohortSize,
          classified, stage1Survivors, stage1Rejected, stage1Codes,
          stage2Downloads, stage2DownloadTickers, stage2CohortSize,
          fullRunReviews, stage2Reviews, stage2ReviewTickers, phase>>

Tickers == {"t1", "t2", "tBadCik", "tTrap", "tExcl", "tNano", "tIncomp"}

IssuerTickers(i) ==
    IF i = survMulti THEN {"t1", "t2"}
    ELSE IF i = survBadCik THEN {"tBadCik"}
    ELSE IF i = trap THEN {"tTrap"}
    ELSE IF i = exclCoc THEN {"tExcl"}
    ELSE IF i = nanoCap THEN {"tNano"}
    ELSE {"tIncomp"}

CikState(i) ==
    IF i = survBadCik THEN badCikState
    ELSE "valid"

HasValidCik(i) == CikState(i) = "valid"

BelowMinCap(i) == i \in {nanoCap, exclCoc}

EligibleCohort(minCap) ==
    {i \in Issuers :
        /\ i /= incomplete
        /\ (minCap => ~BelowMinCap(i))}

Init ==
    /\ incompletePolicy = "Reject"
    /\ minCapActive = TRUE
    /\ snapshotId = 1
    /\ policyHash = 1
    /\ badCikState = "short"
    /\ stage1SnapshotId = 0
    /\ stage1PolicyHash = 0
    /\ stage1CohortSize = 0
    /\ classified = {}
    /\ stage1Survivors = {}
    /\ stage1Rejected = {}
    /\ stage1Codes = [i \in Issuers |-> "NONE"]
    /\ stage2Downloads = {}
    /\ stage2DownloadTickers = {}
    /\ stage2CohortSize = 0
    /\ fullRunReviews = {}
    /\ stage2Reviews = {}
    /\ stage2ReviewTickers = {}
    /\ phase = "Init"

StartStage1(pol, minCap, sid, ph, badCik) ==
    /\ phase = "Init"
    /\ pol \in {"Reject", "RetainForStage2"}
    /\ minCap \in BOOLEAN
    /\ sid \in {1, 2}
    /\ ph \in {1, 2}
    /\ badCik \in {"zeros", "short", "none"}
    /\ incompletePolicy' = pol
    /\ minCapActive' = minCap
    /\ snapshotId' = sid
    /\ policyHash' = ph
    /\ badCikState' = badCik
    /\ stage1SnapshotId' = sid
    /\ stage1PolicyHash' = ph
    /\ stage1CohortSize' = Cardinality(EligibleCohort(minCap))
    /\ classified' = {}
    /\ stage1Survivors' = {}
    /\ stage1Rejected' = {}
    /\ stage1Codes' = [i \in Issuers |-> "NONE"]
    /\ phase' = "Classifying"
    /\ UNCHANGED <<stage2Downloads, stage2DownloadTickers, stage2CohortSize,
                   fullRunReviews, stage2Reviews, stage2ReviewTickers>>

ClassifyIssuer(i) ==
    /\ phase = "Classifying"
    /\ i \in Issuers \ classified
    /\ classified' = classified \cup {i}
    /\ IF i = exclCoc
       THEN /\ stage1Rejected' = stage1Rejected \cup {i}
            /\ stage1Codes' = [stage1Codes EXCEPT ![i] = "Excluded"]
            /\ UNCHANGED stage1Survivors
       ELSE IF minCapActive /\ BelowMinCap(i)
       THEN /\ stage1Rejected' = stage1Rejected \cup {i}
            /\ stage1Codes' = [stage1Codes EXCEPT ![i] = "BelowInvestableMarketCap"]
            /\ UNCHANGED stage1Survivors
       ELSE IF i = trap
       THEN /\ stage1Rejected' = stage1Rejected \cup {i}
            /\ stage1Codes' = [stage1Codes EXCEPT ![i] = "ValueTrap"]
            /\ UNCHANGED stage1Survivors
       ELSE IF i = incomplete /\ incompletePolicy = "Reject"
       THEN /\ stage1Rejected' = stage1Rejected \cup {i}
            /\ stage1Codes' = [stage1Codes EXCEPT ![i] = "DataIncomplete"]
            /\ UNCHANGED stage1Survivors
       ELSE /\ stage1Survivors' = stage1Survivors \cup {i}
            /\ UNCHANGED <<stage1Rejected, stage1Codes>>
    /\ UNCHANGED <<incompletePolicy, minCapActive, snapshotId, policyHash, badCikState,
                   stage1SnapshotId, stage1PolicyHash, stage1CohortSize,
                   stage2Downloads, stage2DownloadTickers, stage2CohortSize,
                   fullRunReviews, stage2Reviews, stage2ReviewTickers, phase>>

FinishStage1 ==
    /\ phase = "Classifying"
    /\ classified = Issuers
    /\ phase' = "Stage1Done"
    /\ UNCHANGED <<incompletePolicy, minCapActive, snapshotId, policyHash, badCikState,
                   stage1SnapshotId, stage1PolicyHash, stage1CohortSize,
                   classified, stage1Survivors, stage1Rejected, stage1Codes,
                   stage2Downloads, stage2DownloadTickers, stage2CohortSize,
                   fullRunReviews, stage2Reviews, stage2ReviewTickers>>

PlanAndFetchStage2Filings ==
    /\ phase = "Stage1Done"
    /\ LET downloads == {i \in stage1Survivors : HasValidCik(i)}
       IN /\ stage2Downloads' = downloads
          /\ stage2DownloadTickers' = UNION {IssuerTickers(i) : i \in downloads}
    /\ phase' = "FilingsFetched"
    /\ UNCHANGED <<incompletePolicy, minCapActive, snapshotId, policyHash, badCikState,
                   stage1SnapshotId, stage1PolicyHash, stage1CohortSize,
                   classified, stage1Survivors, stage1Rejected, stage1Codes,
                   stage2CohortSize, fullRunReviews, stage2Reviews, stage2ReviewTickers>>

\* BUG: Materializes only stage1Survivors instead of full EligibleCohort(minCapActive),
\* AND omits the policyHash = stage1PolicyHash guard.
RunStage2Matching(sid, ph) ==
    /\ phase = "FilingsFetched"
    /\ sid \in {1, 2}
    /\ ph \in {1, 2}
    /\ snapshotId' = sid
    /\ policyHash' = ph
    /\ IF sid = stage1SnapshotId
       THEN LET stage2Cohort == stage1Survivors \cap EligibleCohort(minCapActive)
                rawReviews == {survMulti, trap, exclCoc}
                survTickers == UNION {IssuerTickers(i) : i \in stage1Survivors}
                rawTickers == UNION {IssuerTickers(i) : i \in rawReviews}
                gatedTickers == {t \in rawTickers : t \in survTickers}
                gatedIssuers == {i \in rawReviews : IssuerTickers(i) \cap gatedTickers /= {}}
            IN /\ stage2CohortSize' = Cardinality(stage2Cohort)
               /\ fullRunReviews' = rawReviews
               /\ stage2Reviews' = gatedIssuers
               /\ stage2ReviewTickers' = gatedTickers
               /\ phase' = "Stage2Done"
       ELSE /\ stage2CohortSize' = 0
            /\ fullRunReviews' = {}
            /\ stage2Reviews' = {}
            /\ stage2ReviewTickers' = {}
            /\ phase' = "MismatchRejected"
    /\ UNCHANGED <<incompletePolicy, minCapActive, badCikState,
                   stage1SnapshotId, stage1PolicyHash, stage1CohortSize,
                   classified, stage1Survivors, stage1Rejected, stage1Codes,
                   stage2Downloads, stage2DownloadTickers>>

DoneStutter ==
    /\ phase \in {"Stage2Done", "MismatchRejected"}
    /\ UNCHANGED vars

Next ==
    \/ \E pol \in {"Reject", "RetainForStage2"},
          minCap \in BOOLEAN,
          sid \in {1, 2},
          ph \in {1, 2},
          badCik \in {"zeros", "short", "none"} :
           StartStage1(pol, minCap, sid, ph, badCik)
    \/ \E i \in Issuers \ classified : ClassifyIssuer(i)
    \/ FinishStage1
    \/ PlanAndFetchStage2Filings
    \/ \E sid \in {1, 2}, ph \in {1, 2} : RunStage2Matching(sid, ph)
    \/ DoneStutter

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ incompletePolicy \in {"Reject", "RetainForStage2"}
    /\ minCapActive \in BOOLEAN
    /\ snapshotId \in {1, 2}
    /\ policyHash \in {1, 2}
    /\ badCikState \in {"zeros", "short", "none"}
    /\ stage1SnapshotId \in {0, 1, 2}
    /\ stage1PolicyHash \in {0, 1, 2}
    /\ stage1CohortSize \in 0..Cardinality(Issuers)
    /\ classified \subseteq Issuers
    /\ stage1Survivors \subseteq Issuers
    /\ stage1Rejected \subseteq Issuers
    /\ stage1Codes \in [Issuers -> {"NONE", "Excluded", "BelowInvestableMarketCap", "ValueTrap", "DataIncomplete"}]
    /\ stage2Downloads \subseteq Issuers
    /\ stage2DownloadTickers \subseteq Tickers
    /\ stage2CohortSize \in 0..Cardinality(Issuers)
    /\ fullRunReviews \subseteq Issuers
    /\ stage2Reviews \subseteq Issuers
    /\ stage2ReviewTickers \subseteq Tickers
    /\ phase \in {"Init", "Classifying", "Stage1Done", "FilingsFetched", "Stage2Done", "MismatchRejected"}

ClassificationConservation ==
    phase \in {"Stage1Done", "FilingsFetched", "Stage2Done"} =>
        (stage1Survivors \cup stage1Rejected = Issuers /\ stage1Survivors \cap stage1Rejected = {})

ClassifyingPartitionInvariant ==
    phase = "Classifying" =>
        (stage1Survivors \cup stage1Rejected = classified /\ stage1Survivors \cap stage1Rejected = {})

ExclusionPrecedesMarketCap ==
    exclCoc \in stage1Rejected => stage1Codes[exclCoc] = "Excluded"

NoRejectedOrInvalidCikInDownloads ==
    \A i \in stage2Downloads : i \in stage1Survivors /\ CikState(i) = "valid"

NoRejectedReviewItemLeaked ==
    phase = "Stage2Done" =>
        (\A i \in stage2Reviews : i \in stage1Survivors) /\ (trap \notin stage2Reviews /\ exclCoc \notin stage2Reviews)

MultiClassTickersPreserved ==
    phase \in {"FilingsFetched", "Stage2Done"} =>
        /\ (survMulti \in stage2Downloads => IssuerTickers(survMulti) \subseteq stage2DownloadTickers)
        /\ (stage2ReviewTickers \subseteq UNION {IssuerTickers(i) : i \in stage1Survivors})

Stage2PreservesFullEligibleCohort ==
    phase = "Stage2Done" => (stage2CohortSize = stage1CohortSize)

Stage2BindsSnapshotAndPolicy ==
    phase = "Stage2Done" => (stage1SnapshotId = snapshotId /\ stage1PolicyHash = policyHash)
====
