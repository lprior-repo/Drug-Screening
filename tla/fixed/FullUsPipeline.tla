---- MODULE FullUsPipeline ----
EXTENDS Naturals, FiniteSets

\* Unified end-to-end compositional orchestration spec for the full-US screener
\* across multi-generation publication runs, concurrent readers, and crash recovery.
\*
\* Refinement Map to Rust (src/):
\*   1. Implemented Individual CLI / Library Stages:
\*      - Universe Discovery & Filtering:
\*        src/sources/us_universe.rs (us_universe::collect_full_us,
\*        filter_us_operating_equities, group_by_cik)
\*      - SEC Bulk Store & Daily Index Delta Refresh:
\*        src/sources/sec_bulk.rs (sec_bulk::SecBulkStore, parse_daily_index)
\*      - Grouped Daily Prices & Macro Valuation:
\*        src/sources/grouped_prices.rs + src/sources/macro_valuation.rs
\*      - Content-Addressed Partitioned Merkle Store:
\*        src/partitioned_store.rs (PartitionedStore::publish_snapshot,
\*        PartitionedStore::publish_issuer_supplement, PartitionedStore::verify_all)
\*      - Two-Stage Deterministic Funnel:
\*        src/funnel.rs (funnel::run_stage1_with_options,
\*        funnel::plan_stage2_filings, funnel::run_stage2_survivor_review)
\*      - Filter 4 Atomic Multi-Generation Publication:
\*        src/f4_publication.rs (Publication::lock, Publication::sweep_orphaned_generations,
\*        Publication::publish, Publication::select)
\*
\*   2. Compositional Cross-Stage Orchestration Contract (modeled by this spec):
\*      Binds the individual Rust stages end-to-end across sequential generations
\*      (curRun \in 1..MaxGen), snapshot/policy parity (stage1SnapshotId,
\*      supplementSnapshotId, derivedFromSnapshot, stage2SnapshotId, policyMatch),
\*      crash recovery (pubCrashDirty), and concurrent reader interleaving
\*      (readerPc, readerObservedGen, readerSawCorrupt).
\*      This spec models the cross-stage contract rather than claiming a single
\*      existing Rust entrypoint wires every stage together.
\*
\*   Variables -> State:
\*     curRun                   -> active pipeline generation/run index (1..MaxGen)
\*     phase                    -> orchestration stage across full-US pipeline
\*     universeClean            -> us_universe::collect_full_us (ETFs/NextShares/test issues excluded)
\*     deltaPending             -> sec_bulk::parse_daily_index CIKs awaiting delta refresh
\*     secWatermarkFresh        -> sec_bulk::SecBulkStore watermark updated after deltaPending = {}
\*     macroFresh               -> macro_valuation + grouped_prices fresh and <= as_of
\*     merkleVerified           -> PartitionedStore::verify_all Merkle root verified
\*     parentUntouchedPreserved -> PartitionedStore::publish_issuer_supplement (survivor supplement only)
\*     stage1Survivors          -> funnel::run_stage1_with_options survivor issuer set (excludes trap)
\*     stage1CohortSize         -> Stage1Telemetry.total_issuers (src/funnel.rs:130) /
\*                                 Ranking.ranked (src/filter4.rs:124) full-universe cohort size
\*     stage1SnapshotId         -> StageInputs::snapshot_id bound to Stage 1
\*     supplementSnapshotId     -> distinct snapshot_id published by publish_issuer_supplement (0 if no survivors)
\*     derivedFromSnapshot      -> PartitionedSnapshotManifest::derived_from_snapshot lineage back to stage1SnapshotId
\*     stage2Downloads          -> funnel::plan_stage2_filings targets (subset of stage1Survivors
\*                                 having valid 10-digit non-zero CIK per valid_10_digit_cik at line 517)
\*     stage2CohortSize         -> funnel::run_stage2_survivor_review preserved full-universe cohort size
\*                                 (Ranking.ranked from load_full_snapshot -> materialize_snapshot at src/main.rs:1864-1870)
\*     stage2Reviews            -> funnel::run_stage2_survivor_review ReviewItem issuers
\*     stage2SnapshotId         -> StageInputs::snapshot_id bound to Stage 2 (base or derived supplement snapshot)
\*     policyMatch              -> StageInputs::policy_hash parity between Stage 1 and Stage 2
\*     publishedGen             -> f4_publication::Publication visible symlink generation (0 = none)
\*     gen1WasPublished         -> monotonic ghost history flag set TRUE when Gen 1 commits atomically
\*     genValid                 -> [1..MaxGen -> BOOLEAN] complete verified gen-* bundle on disk
\*     genSnapshot              -> [1..MaxGen -> 0..(2 * MaxGen)] snapshot ID backing each published generation
\*     stagingGen               -> in-progress generation directory before atomic symlink swap
\*     pubCrashDirty            -> orphaned partial gen-* left by crash, swept by Publication::lock
\*     faultsEnabled            -> environment fault-injection toggle (FALSE = clean-run liveness lane)
\*     readerPc                 -> concurrent reader lifecycle ("Idle", "Reading", "Done")
\*     readerObservedGen        -> generation resolved by concurrent reader from destination symlink
\*     readerSawCorrupt         -> latched TRUE if reader observes missing/incomplete/unbacked bundle
\*     retriesLeft              -> bounded retry budget (0..1) per run on transient failure/crash
\*
\*   Actions -> Rust Functions / Environment Events:
\*     DiscoverUniverse             -> us_universe::collect_full_us + filter_us_operating_equities + group_by_cik
\*     IngestSecBulkAndDelta        -> sec_bulk::SecBulkStore + parse_daily_index
\*     RefreshSecDelta / FinalizeSec-> sec_bulk::SecBulkStore delta refresh + watermark advance
\*     IngestPricesAndMacro         -> grouped_prices + macro_valuation
\*     PublishPartitionedOk / Retry / StaleAbort / FailAbort -> PartitionedStore::publish_snapshot + verify_all
\*     RunStage1WithSurvivors       -> src/main.rs:run_f4_stage1 -> funnel::run_stage1_with_options
\*     RunStage2Ok / Mismatch       -> src/main.rs:run_f4_stage2 -> funnel::plan_stage2_filings +
\*                                     PartitionedStore::publish_issuer_supplement (producing distinct
\*                                     supplementSnapshotId with derived_from_snapshot = stage1SnapshotId) +
\*                                     funnel::run_stage2_survivor_review accepting derived supplement lineage
\*     BeginPubStaging              -> f4_publication::Publication::publish (create_generation + write files)
\*     CommitPubAtomic              -> f4_publication::Publication::select (atomic symlink swap)
\*     CrashDuringStaging           -> environment crash mid-staging leaving orphaned gen-*
\*     RecoverPublicationLock       -> f4_publication::Publication::lock -> sweep_orphaned_generations
\*     StartNextRun                 -> begin next generation run while prior publishedGen stays live
\*     ReaderStart / Finish / Reset -> concurrent reader resolving the destination symlink directly
\*                                     (note: Publication::visible at src/f4_publication.rs:163-166 is the
\*                                      lock-held writer API; readers follow the symlink atomically)

CONSTANTS Issuers, surv, trap, MaxGen

ASSUME surv \in Issuers /\ trap \in Issuers /\ surv /= trap /\ MaxGen \in Nat /\ MaxGen >= 2

VARIABLES
    curRun,
    phase,
    universeClean,
    deltaPending,
    secWatermarkFresh,
    macroFresh,
    merkleVerified,
    parentUntouchedPreserved,
    stage1Survivors,
    stage1CohortSize,
    stage1SnapshotId,
    supplementSnapshotId,
    derivedFromSnapshot,
    stage2Downloads,
    stage2CohortSize,
    stage2Reviews,
    stage2SnapshotId,
    policyMatch,
    publishedGen,
    gen1WasPublished,
    genValid,
    genSnapshot,
    stagingGen,
    pubCrashDirty,
    faultsEnabled,
    readerPc,
    readerObservedGen,
    readerSawCorrupt,
    retriesLeft

vars == <<
    curRun, phase, universeClean, deltaPending, secWatermarkFresh,
    macroFresh, merkleVerified, parentUntouchedPreserved,
    stage1Survivors, stage1CohortSize, stage1SnapshotId,
    supplementSnapshotId, derivedFromSnapshot,
    stage2Downloads, stage2CohortSize, stage2Reviews, stage2SnapshotId,
    policyMatch, publishedGen, gen1WasPublished, genValid, genSnapshot, stagingGen,
    pubCrashDirty, faultsEnabled, readerPc, readerObservedGen, readerSawCorrupt,
    retriesLeft
>>

Stage2SnapshotLineageValid ==
    \/ (stage2SnapshotId = stage1SnapshotId /\ derivedFromSnapshot = 0)
    \/ (stage2SnapshotId = supplementSnapshotId
        /\ supplementSnapshotId /= 0
        /\ supplementSnapshotId /= stage1SnapshotId
        /\ derivedFromSnapshot = stage1SnapshotId)

Init ==
    /\ curRun = 1
    /\ phase = "Init"
    /\ universeClean = FALSE
    /\ deltaPending = {}
    /\ secWatermarkFresh = FALSE
    /\ macroFresh = FALSE
    /\ merkleVerified = FALSE
    /\ parentUntouchedPreserved = FALSE
    /\ stage1Survivors = {}
    /\ stage1CohortSize = 0
    /\ stage1SnapshotId = 0
    /\ supplementSnapshotId = 0
    /\ derivedFromSnapshot = 0
    /\ stage2Downloads = {}
    /\ stage2CohortSize = 0
    /\ stage2Reviews = {}
    /\ stage2SnapshotId = 0
    /\ policyMatch = FALSE
    /\ publishedGen = 0
    /\ gen1WasPublished = FALSE
    /\ genValid = [g \in 1..MaxGen |-> FALSE]
    /\ genSnapshot = [g \in 1..MaxGen |-> 0]
    /\ stagingGen = 0
    /\ pubCrashDirty = FALSE
    /\ faultsEnabled \in BOOLEAN
    /\ readerPc = "Idle"
    /\ readerObservedGen = 0
    /\ readerSawCorrupt = FALSE
    /\ retriesLeft = 1

DiscoverUniverse ==
    /\ phase = "Init"
    /\ universeClean' = TRUE
    /\ phase' = "UniverseReady"
    /\ UNCHANGED <<curRun, deltaPending, secWatermarkFresh, macroFresh, merkleVerified,
                   parentUntouchedPreserved, stage1Survivors, stage1CohortSize, stage1SnapshotId,
                   supplementSnapshotId, derivedFromSnapshot,
                   stage2Downloads, stage2CohortSize, stage2Reviews, stage2SnapshotId,
                   policyMatch, publishedGen, gen1WasPublished, genValid, genSnapshot, stagingGen,
                   pubCrashDirty, faultsEnabled, readerPc, readerObservedGen, readerSawCorrupt, retriesLeft>>

IngestSecBulkAndDelta(dirty) ==
    /\ phase = "UniverseReady"
    /\ deltaPending = {}
    /\ ~secWatermarkFresh
    /\ deltaPending' = dirty
    /\ secWatermarkFresh' = (dirty = {})
    /\ UNCHANGED <<curRun, phase, universeClean, macroFresh, merkleVerified,
                   parentUntouchedPreserved, stage1Survivors, stage1CohortSize, stage1SnapshotId,
                   supplementSnapshotId, derivedFromSnapshot,
                   stage2Downloads, stage2CohortSize, stage2Reviews, stage2SnapshotId,
                   policyMatch, publishedGen, gen1WasPublished, genValid, genSnapshot, stagingGen,
                   pubCrashDirty, faultsEnabled, readerPc, readerObservedGen, readerSawCorrupt, retriesLeft>>

RefreshSecDelta(i) ==
    /\ phase = "UniverseReady"
    /\ i \in deltaPending
    /\ deltaPending' = deltaPending \ {i}
    /\ secWatermarkFresh' = ((deltaPending \ {i}) = {})
    /\ UNCHANGED <<curRun, phase, universeClean, macroFresh, merkleVerified,
                   parentUntouchedPreserved, stage1Survivors, stage1CohortSize, stage1SnapshotId,
                   supplementSnapshotId, derivedFromSnapshot,
                   stage2Downloads, stage2CohortSize, stage2Reviews, stage2SnapshotId,
                   policyMatch, publishedGen, gen1WasPublished, genValid, genSnapshot, stagingGen,
                   pubCrashDirty, faultsEnabled, readerPc, readerObservedGen, readerSawCorrupt, retriesLeft>>

SecCrashAbort ==
    /\ phase = "UniverseReady"
    /\ faultsEnabled
    /\ phase' = "RunAborted"
    /\ UNCHANGED <<curRun, universeClean, deltaPending, secWatermarkFresh, macroFresh,
                   merkleVerified, parentUntouchedPreserved,
                   stage1Survivors, stage1CohortSize, stage1SnapshotId,
                   supplementSnapshotId, derivedFromSnapshot,
                   stage2Downloads, stage2CohortSize, stage2Reviews, stage2SnapshotId,
                   policyMatch, publishedGen, gen1WasPublished, genValid, genSnapshot, stagingGen,
                   pubCrashDirty, faultsEnabled, readerPc, readerObservedGen, readerSawCorrupt, retriesLeft>>

FinalizeSec ==
    /\ phase = "UniverseReady"
    /\ deltaPending = {}
    /\ secWatermarkFresh
    /\ phase' = "SecReady"
    /\ UNCHANGED <<curRun, universeClean, deltaPending, secWatermarkFresh, macroFresh,
                   merkleVerified, parentUntouchedPreserved,
                   stage1Survivors, stage1CohortSize, stage1SnapshotId,
                   supplementSnapshotId, derivedFromSnapshot,
                   stage2Downloads, stage2CohortSize, stage2Reviews, stage2SnapshotId,
                   policyMatch, publishedGen, gen1WasPublished, genValid, genSnapshot, stagingGen,
                   pubCrashDirty, faultsEnabled, readerPc, readerObservedGen, readerSawCorrupt, retriesLeft>>

IngestPricesAndMacro(fresh) ==
    /\ phase = "SecReady"
    /\ (~faultsEnabled) => fresh
    /\ macroFresh' = fresh
    /\ phase' = "MarketReady"
    /\ UNCHANGED <<curRun, universeClean, deltaPending, secWatermarkFresh,
                   merkleVerified, parentUntouchedPreserved,
                   stage1Survivors, stage1CohortSize, stage1SnapshotId,
                   supplementSnapshotId, derivedFromSnapshot,
                   stage2Downloads, stage2CohortSize, stage2Reviews, stage2SnapshotId,
                   policyMatch, publishedGen, gen1WasPublished, genValid, genSnapshot, stagingGen,
                   pubCrashDirty, faultsEnabled, readerPc, readerObservedGen, readerSawCorrupt, retriesLeft>>

PublishPartitionedOk ==
    /\ phase = "MarketReady"
    /\ universeClean
    /\ deltaPending = {}
    /\ secWatermarkFresh
    /\ macroFresh
    /\ merkleVerified' = TRUE
    /\ phase' = "PartitionedReady"
    /\ UNCHANGED <<curRun, universeClean, deltaPending, secWatermarkFresh, macroFresh,
                   parentUntouchedPreserved,
                   stage1Survivors, stage1CohortSize, stage1SnapshotId,
                   supplementSnapshotId, derivedFromSnapshot,
                   stage2Downloads, stage2CohortSize, stage2Reviews, stage2SnapshotId,
                   policyMatch, publishedGen, gen1WasPublished, genValid, genSnapshot, stagingGen,
                   pubCrashDirty, faultsEnabled, readerPc, readerObservedGen, readerSawCorrupt, retriesLeft>>

PublishPartitionedRetry ==
    /\ phase = "MarketReady"
    /\ ~macroFresh
    /\ retriesLeft > 0
    /\ retriesLeft' = retriesLeft - 1
    /\ macroFresh' = FALSE
    /\ phase' = "SecReady"
    /\ UNCHANGED <<curRun, universeClean, deltaPending, secWatermarkFresh,
                   merkleVerified, parentUntouchedPreserved,
                   stage1Survivors, stage1CohortSize, stage1SnapshotId,
                   supplementSnapshotId, derivedFromSnapshot,
                   stage2Downloads, stage2CohortSize, stage2Reviews, stage2SnapshotId,
                   policyMatch, publishedGen, gen1WasPublished, genValid, genSnapshot, stagingGen,
                   pubCrashDirty, faultsEnabled, readerPc, readerObservedGen, readerSawCorrupt>>

PublishPartitionedStaleAbort ==
    /\ phase = "MarketReady"
    /\ ~macroFresh
    /\ retriesLeft = 0
    /\ phase' = "RunAborted"
    /\ UNCHANGED <<curRun, universeClean, deltaPending, secWatermarkFresh, macroFresh,
                   merkleVerified, parentUntouchedPreserved,
                   stage1Survivors, stage1CohortSize, stage1SnapshotId,
                   supplementSnapshotId, derivedFromSnapshot,
                   stage2Downloads, stage2CohortSize, stage2Reviews, stage2SnapshotId,
                   policyMatch, publishedGen, gen1WasPublished, genValid, genSnapshot, stagingGen,
                   pubCrashDirty, faultsEnabled, readerPc, readerObservedGen, readerSawCorrupt, retriesLeft>>

PublishPartitionedFailAbort ==
    /\ phase = "MarketReady"
    /\ faultsEnabled
    /\ phase' = "RunAborted"
    /\ UNCHANGED <<curRun, universeClean, deltaPending, secWatermarkFresh, macroFresh,
                   merkleVerified, parentUntouchedPreserved,
                   stage1Survivors, stage1CohortSize, stage1SnapshotId,
                   supplementSnapshotId, derivedFromSnapshot,
                   stage2Downloads, stage2CohortSize, stage2Reviews, stage2SnapshotId,
                   policyMatch, publishedGen, gen1WasPublished, genValid, genSnapshot, stagingGen,
                   pubCrashDirty, faultsEnabled, readerPc, readerObservedGen, readerSawCorrupt, retriesLeft>>

\* Stage 1 deterministically rejects `trap` so only `surv` (or {}) can survive.
RunStage1WithSurvivors(s) ==
    /\ phase = "PartitionedReady"
    /\ s \subseteq (Issuers \ {trap})
    /\ stage1Survivors' = s
    /\ stage1CohortSize' = Cardinality(Issuers)
    /\ stage1SnapshotId' = curRun
    /\ phase' = "Stage1Done"
    /\ UNCHANGED <<curRun, universeClean, deltaPending, secWatermarkFresh, macroFresh,
                   merkleVerified, parentUntouchedPreserved,
                   supplementSnapshotId, derivedFromSnapshot,
                   stage2Downloads, stage2CohortSize, stage2Reviews, stage2SnapshotId,
                   policyMatch, publishedGen, gen1WasPublished, genValid, genSnapshot, stagingGen,
                   pubCrashDirty, faultsEnabled, readerPc, readerObservedGen, readerSawCorrupt, retriesLeft>>

\* Stage 2 publishes a distinct derived supplement snapshot (derived_from_snapshot = stage1SnapshotId)
\* when survivors exist, and accepts either the base snapshot or its derived supplement lineage.
RunStage2Ok ==
    /\ phase = "Stage1Done"
    /\ LET hasSurv == surv \in stage1Survivors
           suppId  == IF hasSurv THEN MaxGen + stage1SnapshotId ELSE 0
       IN /\ stage2Downloads' = {i \in stage1Survivors : i = surv}
          /\ parentUntouchedPreserved' = TRUE
          /\ stage2CohortSize' = stage1CohortSize
          /\ stage2Reviews' = {i \in stage1Survivors : i = surv}
          /\ supplementSnapshotId' = suppId
          /\ derivedFromSnapshot' = IF hasSurv THEN stage1SnapshotId ELSE 0
          /\ stage2SnapshotId' = IF hasSurv THEN suppId ELSE stage1SnapshotId
          /\ policyMatch' = TRUE
          /\ phase' = "Stage2Ready"
    /\ UNCHANGED <<curRun, universeClean, deltaPending, secWatermarkFresh, macroFresh,
                   merkleVerified, stage1Survivors, stage1CohortSize, stage1SnapshotId,
                   publishedGen, gen1WasPublished, genValid, genSnapshot, stagingGen,
                   pubCrashDirty, faultsEnabled, readerPc, readerObservedGen, readerSawCorrupt, retriesLeft>>

RunStage2Mismatch(snap, derivedFrom, pMatch) ==
    /\ phase = "Stage1Done"
    /\ faultsEnabled
    /\ ((snap /= stage1SnapshotId /\ derivedFrom /= stage1SnapshotId) \/ ~pMatch)
    /\ stage2SnapshotId' = snap
    /\ derivedFromSnapshot' = derivedFrom
    /\ policyMatch' = pMatch
    /\ phase' = "RunAborted"
    /\ UNCHANGED <<curRun, universeClean, deltaPending, secWatermarkFresh, macroFresh,
                   merkleVerified, parentUntouchedPreserved,
                   stage1Survivors, stage1CohortSize, stage1SnapshotId, supplementSnapshotId,
                   stage2Downloads, stage2CohortSize, stage2Reviews,
                   publishedGen, gen1WasPublished, genValid, genSnapshot, stagingGen,
                   pubCrashDirty, faultsEnabled, readerPc, readerObservedGen, readerSawCorrupt, retriesLeft>>

Stage2CrashAbort ==
    /\ phase \in {"Stage1Done", "Stage2Ready"}
    /\ faultsEnabled
    /\ ~pubCrashDirty
    /\ phase' = "RunAborted"
    /\ UNCHANGED <<curRun, universeClean, deltaPending, secWatermarkFresh, macroFresh,
                   merkleVerified, parentUntouchedPreserved,
                   stage1Survivors, stage1CohortSize, stage1SnapshotId,
                   supplementSnapshotId, derivedFromSnapshot,
                   stage2Downloads, stage2CohortSize, stage2Reviews, stage2SnapshotId,
                   policyMatch, publishedGen, gen1WasPublished, genValid, genSnapshot, stagingGen,
                   pubCrashDirty, faultsEnabled, readerPc, readerObservedGen, readerSawCorrupt, retriesLeft>>

BeginPubStaging ==
    /\ phase = "Stage2Ready"
    /\ ~pubCrashDirty
    /\ stagingGen = 0
    /\ stagingGen' = curRun
    /\ phase' = "StagingPub"
    /\ UNCHANGED <<curRun, universeClean, deltaPending, secWatermarkFresh, macroFresh,
                   merkleVerified, parentUntouchedPreserved,
                   stage1Survivors, stage1CohortSize, stage1SnapshotId,
                   supplementSnapshotId, derivedFromSnapshot,
                   stage2Downloads, stage2CohortSize, stage2Reviews, stage2SnapshotId,
                   policyMatch, publishedGen, gen1WasPublished, genValid, genSnapshot,
                   pubCrashDirty, faultsEnabled, readerPc, readerObservedGen, readerSawCorrupt, retriesLeft>>

CommitPubAtomic ==
    /\ phase = "StagingPub"
    /\ ~pubCrashDirty
    /\ stagingGen = curRun
    /\ universeClean
    /\ secWatermarkFresh
    /\ macroFresh
    /\ merkleVerified
    /\ parentUntouchedPreserved
    /\ policyMatch
    /\ Stage2SnapshotLineageValid
    /\ stage2CohortSize = stage1CohortSize
    /\ stage2Downloads \subseteq stage1Survivors
    /\ stage2Reviews \subseteq stage1Survivors
    /\ genValid' = [genValid EXCEPT ![curRun] = TRUE]
    /\ genSnapshot' = [genSnapshot EXCEPT ![curRun] = stage2SnapshotId]
    /\ publishedGen' = curRun
    /\ gen1WasPublished' = (gen1WasPublished \/ curRun = 1)
    /\ stagingGen' = 0
    /\ phase' = "RunComplete"
    /\ UNCHANGED <<curRun, universeClean, deltaPending, secWatermarkFresh, macroFresh,
                   merkleVerified, parentUntouchedPreserved,
                   stage1Survivors, stage1CohortSize, stage1SnapshotId,
                   supplementSnapshotId, derivedFromSnapshot,
                   stage2Downloads, stage2CohortSize, stage2Reviews, stage2SnapshotId,
                   policyMatch, pubCrashDirty, faultsEnabled,
                   readerPc, readerObservedGen, readerSawCorrupt, retriesLeft>>

CrashDuringStaging ==
    /\ phase = "StagingPub"
    /\ faultsEnabled
    /\ ~pubCrashDirty
    /\ stagingGen = curRun
    /\ pubCrashDirty' = TRUE
    /\ UNCHANGED <<curRun, phase, universeClean, deltaPending, secWatermarkFresh, macroFresh,
                   merkleVerified, parentUntouchedPreserved,
                   stage1Survivors, stage1CohortSize, stage1SnapshotId,
                   supplementSnapshotId, derivedFromSnapshot,
                   stage2Downloads, stage2CohortSize, stage2Reviews, stage2SnapshotId,
                   policyMatch, publishedGen, gen1WasPublished, genValid, genSnapshot, stagingGen,
                   faultsEnabled, readerPc, readerObservedGen, readerSawCorrupt, retriesLeft>>

RecoverPublicationLock ==
    /\ phase = "StagingPub"
    /\ pubCrashDirty
    /\ pubCrashDirty' = FALSE
    /\ stagingGen' = 0
    /\ IF retriesLeft > 0
       THEN /\ retriesLeft' = retriesLeft - 1
            /\ phase' = "Stage2Ready"
       ELSE /\ retriesLeft' = retriesLeft
            /\ phase' = "RunAborted"
    /\ UNCHANGED <<curRun, universeClean, deltaPending, secWatermarkFresh, macroFresh,
                   merkleVerified, parentUntouchedPreserved,
                   stage1Survivors, stage1CohortSize, stage1SnapshotId,
                   supplementSnapshotId, derivedFromSnapshot,
                   stage2Downloads, stage2CohortSize, stage2Reviews, stage2SnapshotId,
                   policyMatch, publishedGen, gen1WasPublished, genValid, genSnapshot,
                   faultsEnabled, readerPc, readerObservedGen, readerSawCorrupt>>

StartNextRun ==
    /\ curRun < MaxGen
    /\ phase \in {"RunComplete", "RunAborted"}
    /\ ~pubCrashDirty
    /\ curRun' = curRun + 1
    /\ phase' = "Init"
    /\ universeClean' = FALSE
    /\ deltaPending' = {}
    /\ secWatermarkFresh' = FALSE
    /\ macroFresh' = FALSE
    /\ merkleVerified' = FALSE
    /\ parentUntouchedPreserved' = FALSE
    /\ stage1Survivors' = {}
    /\ stage1CohortSize' = 0
    /\ stage1SnapshotId' = 0
    /\ supplementSnapshotId' = 0
    /\ derivedFromSnapshot' = 0
    /\ stage2Downloads' = {}
    /\ stage2CohortSize' = 0
    /\ stage2Reviews' = {}
    /\ stage2SnapshotId' = 0
    /\ policyMatch' = FALSE
    /\ stagingGen' = 0
    /\ retriesLeft' = 1
    /\ UNCHANGED <<publishedGen, gen1WasPublished, genValid, genSnapshot,
                   pubCrashDirty, faultsEnabled,
                   readerPc, readerObservedGen, readerSawCorrupt>>

ReaderStart ==
    /\ readerPc = "Idle"
    /\ publishedGen \in 1..MaxGen
    /\ readerPc' = "Reading"
    /\ readerObservedGen' = publishedGen
    /\ readerSawCorrupt' = (readerSawCorrupt \/ ~genValid[publishedGen] \/ genSnapshot[publishedGen] = 0)
    /\ UNCHANGED <<curRun, phase, universeClean, deltaPending, secWatermarkFresh,
                   macroFresh, merkleVerified, parentUntouchedPreserved,
                   stage1Survivors, stage1CohortSize, stage1SnapshotId,
                   supplementSnapshotId, derivedFromSnapshot,
                   stage2Downloads, stage2CohortSize, stage2Reviews, stage2SnapshotId,
                   policyMatch, publishedGen, gen1WasPublished, genValid, genSnapshot, stagingGen,
                   pubCrashDirty, faultsEnabled, retriesLeft>>

ReaderFinish ==
    /\ readerPc = "Reading"
    /\ readerObservedGen \in 1..MaxGen
    /\ readerPc' = "Done"
    /\ readerSawCorrupt' = (readerSawCorrupt \/ ~genValid[readerObservedGen] \/ genSnapshot[readerObservedGen] = 0)
    /\ UNCHANGED <<curRun, phase, universeClean, deltaPending, secWatermarkFresh,
                   macroFresh, merkleVerified, parentUntouchedPreserved,
                   stage1Survivors, stage1CohortSize, stage1SnapshotId,
                   supplementSnapshotId, derivedFromSnapshot,
                   stage2Downloads, stage2CohortSize, stage2Reviews, stage2SnapshotId,
                   policyMatch, publishedGen, gen1WasPublished, genValid, genSnapshot, stagingGen,
                   pubCrashDirty, faultsEnabled, readerObservedGen, retriesLeft>>

ReaderReset ==
    /\ readerPc = "Done"
    /\ publishedGen > readerObservedGen
    /\ readerPc' = "Idle"
    /\ readerObservedGen' = 0
    /\ UNCHANGED <<curRun, phase, universeClean, deltaPending, secWatermarkFresh,
                   macroFresh, merkleVerified, parentUntouchedPreserved,
                   stage1Survivors, stage1CohortSize, stage1SnapshotId,
                   supplementSnapshotId, derivedFromSnapshot,
                   stage2Downloads, stage2CohortSize, stage2Reviews, stage2SnapshotId,
                   policyMatch, publishedGen, gen1WasPublished, genValid, genSnapshot, stagingGen,
                   pubCrashDirty, faultsEnabled, readerSawCorrupt, retriesLeft>>

TerminalStutter ==
    /\ curRun = MaxGen
    /\ phase \in {"RunComplete", "RunAborted"}
    /\ ~pubCrashDirty
    /\ UNCHANGED vars

IngestSec == \E dirty \in SUBSET Issuers : IngestSecBulkAndDelta(dirty)
RefreshAllDelta == \E i \in Issuers : RefreshSecDelta(i)
IngestMarket == \E fresh \in BOOLEAN : IngestPricesAndMacro(fresh)
RunStage1 == \E s \in SUBSET {surv} : RunStage1WithSurvivors(s)
RunStage2MismatchAbort == \E snap \in 1..(2 * MaxGen), pMatch \in BOOLEAN : RunStage2Mismatch(snap, 0, pMatch)

Next ==
    \/ DiscoverUniverse
    \/ IngestSec
    \/ RefreshAllDelta
    \/ SecCrashAbort
    \/ FinalizeSec
    \/ IngestMarket
    \/ PublishPartitionedOk
    \/ PublishPartitionedRetry
    \/ PublishPartitionedStaleAbort
    \/ PublishPartitionedFailAbort
    \/ RunStage1
    \/ RunStage2Ok
    \/ RunStage2MismatchAbort
    \/ Stage2CrashAbort
    \/ BeginPubStaging
    \/ CommitPubAtomic
    \/ CrashDuringStaging
    \/ RecoverPublicationLock
    \/ StartNextRun
    \/ ReaderStart
    \/ ReaderFinish
    \/ ReaderReset
    \/ TerminalStutter

Spec == Init /\ [][Next]_vars

LiveSpec ==
    /\ Spec
    /\ WF_vars(DiscoverUniverse)
    /\ WF_vars(IngestSec)
    /\ WF_vars(RefreshAllDelta)
    /\ WF_vars(FinalizeSec)
    /\ WF_vars(IngestMarket)
    /\ WF_vars(PublishPartitionedOk)
    /\ WF_vars(PublishPartitionedRetry)
    /\ WF_vars(PublishPartitionedStaleAbort)
    /\ WF_vars(RunStage1)
    /\ WF_vars(RunStage2Ok)
    /\ WF_vars(BeginPubStaging)
    /\ WF_vars(CommitPubAtomic)
    /\ WF_vars(RecoverPublicationLock)
    /\ WF_vars(ReaderFinish)
    /\ WF_vars(StartNextRun)

TypeOK ==
    /\ curRun \in 1..MaxGen
    /\ phase \in {
        "Init", "UniverseReady", "SecReady", "MarketReady",
        "PartitionedReady", "Stage1Done", "Stage2Ready",
        "StagingPub", "RunComplete", "RunAborted"
       }
    /\ universeClean \in BOOLEAN
    /\ deltaPending \subseteq Issuers
    /\ secWatermarkFresh \in BOOLEAN
    /\ macroFresh \in BOOLEAN
    /\ merkleVerified \in BOOLEAN
    /\ parentUntouchedPreserved \in BOOLEAN
    /\ stage1Survivors \subseteq Issuers
    /\ stage1CohortSize \in 0..Cardinality(Issuers)
    /\ stage1SnapshotId \in 0..MaxGen
    /\ supplementSnapshotId \in 0..(2 * MaxGen)
    /\ derivedFromSnapshot \in 0..MaxGen
    /\ stage2Downloads \subseteq Issuers
    /\ stage2CohortSize \in 0..Cardinality(Issuers)
    /\ stage2Reviews \subseteq Issuers
    /\ stage2SnapshotId \in 0..(2 * MaxGen)
    /\ policyMatch \in BOOLEAN
    /\ publishedGen \in 0..MaxGen
    /\ gen1WasPublished \in BOOLEAN
    /\ genValid \in [1..MaxGen -> BOOLEAN]
    /\ genSnapshot \in [1..MaxGen -> 0..(2 * MaxGen)]
    /\ stagingGen \in 0..MaxGen
    /\ pubCrashDirty \in BOOLEAN
    /\ faultsEnabled \in BOOLEAN
    /\ readerPc \in {"Idle", "Reading", "Done"}
    /\ readerObservedGen \in 0..MaxGen
    /\ readerSawCorrupt \in BOOLEAN
    /\ retriesLeft \in 0..1

ReaderNeverSeesCorruptOrMissingBundle ==
    ~readerSawCorrupt

PublishedGenAlwaysValidAndVerified ==
    publishedGen > 0 => (genValid[publishedGen] /\ genSnapshot[publishedGen] > 0)

AbortedGen2PreservesLiveGen1 ==
    (curRun = 2 /\ phase = "RunAborted" /\ gen1WasPublished) => (publishedGen = 1 /\ genValid[1])

Stage2NeverTouchesRejected ==
    /\ trap \notin stage2Downloads
    /\ trap \notin stage2Reviews
    /\ stage2Downloads \subseteq stage1Survivors
    /\ stage2Reviews \subseteq stage1Survivors

Stage2CohortAndSnapshotBound ==
    phase \in {"Stage2Ready", "StagingPub", "RunComplete"} =>
        ( /\ stage2CohortSize = stage1CohortSize
          /\ Stage2SnapshotLineageValid
          /\ policyMatch )

PublishedRequiresFreshUpstream ==
    publishedGen = curRun =>
        ( /\ universeClean
          /\ secWatermarkFresh
          /\ macroFresh
          /\ merkleVerified )

EventualCleanTermination ==
    <>(curRun = MaxGen /\ phase \in {"RunComplete", "RunAborted"} /\ ~pubCrashDirty)

ReaderNeverStuck ==
    [](readerPc = "Reading" => <>(readerPc = "Done"))

CleanRunEventuallyPublishes ==
    (~faultsEnabled) => <>(curRun = MaxGen /\ phase = "RunComplete" /\ publishedGen = MaxGen)
====
