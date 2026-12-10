---- MODULE FullUsPipeline ----
EXTENDS Naturals, FiniteSets

\* Buggy FullUsPipeline compositional orchestration model:
\*   During BeginPubStaging for Gen 2 (when Gen 1 is already live), the writer
\*   non-atomically deletes/invalidates the prior live generation (`genValid[publishedGen]`)
\*   before staging and atomic symlink swap complete, leaving concurrent readers
\*   exposed to a missing/corrupt bundle and violating PublishedGenAlwaysValidAndVerified
\*   and ReaderNeverSeesCorruptOrMissingBundle.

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
    stage2Downloads, stage2CohortSize, stage2Reviews, stage2SnapshotId,
    policyMatch, publishedGen, gen1WasPublished, genValid, genSnapshot, stagingGen,
    pubCrashDirty, faultsEnabled, readerPc, readerObservedGen, readerSawCorrupt,
    retriesLeft
>>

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
                   stage2Downloads, stage2CohortSize, stage2Reviews, stage2SnapshotId,
                   policyMatch, publishedGen, gen1WasPublished, genValid, genSnapshot, stagingGen,
                   pubCrashDirty, faultsEnabled, readerPc, readerObservedGen, readerSawCorrupt, retriesLeft>>

RunStage1WithSurvivors(s) ==
    /\ phase = "PartitionedReady"
    /\ s \subseteq (Issuers \ {trap})
    /\ stage1Survivors' = s
    /\ stage1CohortSize' = Cardinality(Issuers)
    /\ stage1SnapshotId' = curRun
    /\ phase' = "Stage1Done"
    /\ UNCHANGED <<curRun, universeClean, deltaPending, secWatermarkFresh, macroFresh,
                   merkleVerified, parentUntouchedPreserved,
                   stage2Downloads, stage2CohortSize, stage2Reviews, stage2SnapshotId,
                   policyMatch, publishedGen, gen1WasPublished, genValid, genSnapshot, stagingGen,
                   pubCrashDirty, faultsEnabled, readerPc, readerObservedGen, readerSawCorrupt, retriesLeft>>

RunStage2Ok ==
    /\ phase = "Stage1Done"
    /\ stage2Downloads' = {i \in stage1Survivors : i = surv}
    /\ parentUntouchedPreserved' = TRUE
    /\ stage2CohortSize' = stage1CohortSize
    /\ stage2Reviews' = {i \in stage1Survivors : i = surv}
    /\ stage2SnapshotId' = stage1SnapshotId
    /\ policyMatch' = TRUE
    /\ phase' = "Stage2Ready"
    /\ UNCHANGED <<curRun, universeClean, deltaPending, secWatermarkFresh, macroFresh,
                   merkleVerified, stage1Survivors, stage1CohortSize, stage1SnapshotId,
                   publishedGen, gen1WasPublished, genValid, genSnapshot, stagingGen,
                   pubCrashDirty, faultsEnabled, readerPc, readerObservedGen, readerSawCorrupt, retriesLeft>>

RunStage2Mismatch(snap, pMatch) ==
    /\ phase = "Stage1Done"
    /\ faultsEnabled
    /\ (snap /= stage1SnapshotId \/ ~pMatch)
    /\ stage2SnapshotId' = snap
    /\ policyMatch' = pMatch
    /\ phase' = "RunAborted"
    /\ UNCHANGED <<curRun, universeClean, deltaPending, secWatermarkFresh, macroFresh,
                   merkleVerified, parentUntouchedPreserved,
                   stage1Survivors, stage1CohortSize, stage1SnapshotId,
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
                   stage2Downloads, stage2CohortSize, stage2Reviews, stage2SnapshotId,
                   policyMatch, publishedGen, gen1WasPublished, genValid, genSnapshot, stagingGen,
                   pubCrashDirty, faultsEnabled, readerPc, readerObservedGen, readerSawCorrupt, retriesLeft>>

\* BUG: Staging Gen 2 non-atomically invalidates/deletes the live prior generation
\* (`genValid[publishedGen]`) before Gen 2 finishes staging and swaps atomically!
BeginPubStaging ==
    /\ phase = "Stage2Ready"
    /\ ~pubCrashDirty
    /\ stagingGen = 0
    /\ stagingGen' = curRun
    /\ genValid' =
           IF publishedGen > 0
           THEN [genValid EXCEPT ![publishedGen] = FALSE]
           ELSE genValid
    /\ phase' = "StagingPub"
    /\ UNCHANGED <<curRun, universeClean, deltaPending, secWatermarkFresh, macroFresh,
                   merkleVerified, parentUntouchedPreserved,
                   stage1Survivors, stage1CohortSize, stage1SnapshotId,
                   stage2Downloads, stage2CohortSize, stage2Reviews, stage2SnapshotId,
                   policyMatch, publishedGen, gen1WasPublished, genSnapshot,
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
    /\ stage2SnapshotId = stage1SnapshotId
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
RunStage2MismatchAbort == \E snap \in 1..MaxGen, pMatch \in BOOLEAN : RunStage2Mismatch(snap, pMatch)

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
    /\ stage2Downloads \subseteq Issuers
    /\ stage2CohortSize \in 0..Cardinality(Issuers)
    /\ stage2Reviews \subseteq Issuers
    /\ stage2SnapshotId \in 0..MaxGen
    /\ policyMatch \in BOOLEAN
    /\ publishedGen \in 0..MaxGen
    /\ gen1WasPublished \in BOOLEAN
    /\ genValid \in [1..MaxGen -> BOOLEAN]
    /\ genSnapshot \in [1..MaxGen -> 0..MaxGen]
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
          /\ stage2SnapshotId = stage1SnapshotId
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
