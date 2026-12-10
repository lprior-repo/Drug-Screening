---- MODULE TwoStageFunnel ----
EXTENDS Naturals, FiniteSets

\* Explicit, fixed Two-Stage Filter 4 Funnel state machine.
\*
\* Refinement Map to Rust (src/funnel.rs, src/filter4.rs, src/main.rs):
\*   Variables -> Rust state:
\*     incompletePolicy      -> Stage1Options.data_incomplete : DataIncompletePolicy
\*                              ("Reject" | "RetainForStage2", src/funnel.rs:46-58)
\*     minCapActive          -> Policy.filter4.min_investable_market_cap.is_some()
\*                              (src/funnel.rs:212, 312; src/filter4.rs:2006)
\*     snapshotId            -> StageInputs.snapshot_id (src/funnel.rs:35)
\*     policyHash            -> StageInputs.policy_hash (src/funnel.rs:37)
\*     badCikState           -> Issuer.cik validity mode for survBadCik
\*                              ("zeros" | "short" | "none", vs valid_10_digit_cik at src/funnel.rs:635)
\*     stage1SnapshotId      -> Stage1FunnelResult.snapshot_id (src/funnel.rs:143)
\*     stage1PolicyHash      -> Stage1FunnelResult.policy_hash (src/funnel.rs:145)
\*     stage1CohortSize      -> Cardinality of `eligible` in rank_universe during evaluate_weekly
\*                              called by run_stage1_with_options (src/funnel.rs:268; src/filter4.rs:1999)
\*     classified            -> Issuers processed so far by the per-issuer loop in
\*                              run_stage1_with_options (src/funnel.rs:281-283)
\*     stage1Survivors       -> issuer_id set of Stage1FunnelResult.survivors (src/funnel.rs:148)
\*     stage1Rejected        -> issuer_id set of Stage1FunnelResult.rejections (src/funnel.rs:149)
\*     stage1Codes           -> Stage1Rejection.rejection_code per issuer (src/funnel.rs:79-87, 123)
\*     stage2Downloads       -> issuer_id set in plan_stage2_filings(&stage1) (src/funnel.rs:507-536)
\*     stage2DownloadTickers -> union of Stage2FilingTarget.tickers across stage2Downloads
\*                              (src/funnel.rs:520-526)
\*     stage2CohortSize      -> Cardinality of `eligible` in rank_universe during evaluate_weekly
\*                              called by run_stage2_survivor_review (src/funnel.rs:587; src/filter4.rs:1999)
\*     fullRunReviews        -> issuer_id set of F4Run.review_items emitted by evaluate_weekly
\*                              before Stage2Gate filtering (src/funnel.rs:587-596, 1143-1157)
\*     stage2Reviews         -> issuer_id set retained in Stage2Gate.run.review_items after
\*                              filter_stage2_run (src/funnel.rs:187, 554-562)
\*     stage2ReviewTickers   -> ticker set retained in Stage2Gate.run.review_items
\*                              (src/funnel.rs:560-562)
\*     phase                 -> funnel orchestration phase across Stage 1 classification,
\*                              Stage 2 filing planning, and Stage 2 matching/gating
\*
\*   Actions -> Rust functions:
\*     StartStage1           -> src/main.rs:run_f4_stage1 (1931-1962) ->
\*                              src/funnel.rs:run_stage1_with_options -> evaluate_weekly
\*     ClassifyIssuer        -> src/funnel.rs:classify_and_record_issuer -> classify_issuer_outcome
\*                              (circle_of_competence checked at 368-378 BEFORE min_investable_market_cap at 380-392)
\*     FinishStage1          -> completion of Stage 1 issuer loop -> Stage1FunnelResult
\*     PlanAndFetchStage2Filings -> src/funnel.rs:plan_stage2_filings (507-536)
\*     RunStage2Matching     -> src/main.rs:run_f4_stage2 (1964-1997; loads full snapshot via
\*                              load_full_snapshot at 1971) -> src/funnel.rs:run_stage2_survivor_review
\*                              -> Stage2Gate::from_run -> filter_stage2_run
\*     DoneStutter           -> terminal stutter after Stage2Done or MismatchRejected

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

\* Both `nanoCap` and `exclCoc` are below `min_investable_market_cap` so that
\* `ExclusionPrecedesMarketCap` genuinely discriminates the precedence order
\* in `src/funnel.rs:368-392` (`circle_of_competence` BEFORE `min_investable_market_cap`).
BelowMinCap(i) == i \in {nanoCap, exclCoc}

\* Matches src/filter4.rs:1999-2008 (`rank_universe`):
\*   - `incomplete` is excluded because `blocking_data` is non-empty;
\*   - `exclCoc` IS in `evaluate_weekly` when `~minCap`, and excluded by market-cap floor when `minCap`;
\*   - `nanoCap` is in EligibleCohort iff ~minCap (min_investable_market_cap is None).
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

\* Step-by-step issuer classification matching src/funnel.rs:368-415:
\* circle_of_competence exclusion is checked BEFORE min_investable_market_cap,
\* followed by value-trap / status gates and DataIncompletePolicy.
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

RunStage2Matching(sid, ph) ==
    /\ phase = "FilingsFetched"
    /\ sid \in {1, 2}
    /\ ph \in {1, 2}
    /\ snapshotId' = sid
    /\ policyHash' = ph
    /\ IF sid = stage1SnapshotId /\ ph = stage1PolicyHash
       THEN LET stage2Cohort == EligibleCohort(minCapActive)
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
