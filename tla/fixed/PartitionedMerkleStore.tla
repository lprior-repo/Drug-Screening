---- MODULE PartitionedMerkleStore ----
EXTENDS Naturals

\* Refinement Map to Rust (src/partitioned_store.rs):
\*   PartitionedStore (src/partitioned_store.rs:224) owns CAS directories
\*   (issuers/, markets/, macros/, manifests/) and SQLite (partitioned.sqlite3).
\*
\*   State Variables -> Rust State:
\*     casIssuers         -> immutable CAS objects in <root>/issuers/<issuer_hash>
\*     casMarkets         -> immutable CAS objects in <root>/markets/<market_hash>
\*     casMacros          -> immutable CAS objects in <root>/macros/<macro_hash>
\*     manifestFiles      -> immutable CAS manifests in <root>/manifests/<snapshot_id>
\*     sqliteSnaps        -> committed rows in partitioned_snapshots & snapshot_issuer_partitions
\*     sqliteLeaves       -> SQLite snapshot_issuer_partitions.issuer_hash per (sid, issuer)
\*     sqliteTampered     -> fault-injected (sid, issuer) rows where SQLite diverges from CAS manifest
\*     snapLeaves[sid]    -> PartitionedSnapshotManifest.leaves[*].issuer_hash (immutable per sid)
\*     snapMarkets[sid]   -> PartitionedSnapshotManifest.leaves[*].market_hash (immutable per sid)
\*     snapMacro[sid]     -> PartitionedSnapshotManifest.macro_hash (immutable per sid)
\*     snapMerkle[sid]    -> PartitionedSnapshotManifest.merkle_root (collision-free commitment)
\*     snapParent[sid]    -> PartitionedSnapshotManifest.derived_from_snapshot (0=none, 1=parent)
\*     parentSnapshotCopy -> reference copy of Snapshot 1 leaves for immutability verification
\*     supplementTargets  -> keys of updates from collect_supplement_updates
\*     stagedMacro/Leaves/Markets -> in-memory PartitionedSnapshotManifest before commit_manifest
\*     verifiedSnaps      -> snapshots verified by PartitionedStore::verify_all
\*     loadedBundles      -> (sid, issuer) pairs verified by PartitionedStore::load_issuer_bundle
\*     lastMaterialized   -> last (sid, subset) reconstructed by PartitionedStore::materialize_subset
\*     readError          -> Error::Integrity / Error::NotFound / I/O failure observed by readers
\*     tamperDetected     -> latched TRUE when LoadIssuerBundle / MaterializeSubset detects SQLite-vs-CAS divergence
\*     phase              -> publish_snapshot / commit_manifest / crash-recovery / supplement state
\*
\*   Actions -> Rust Functions:
\*     BeginPublish, WritePublishMacro, WritePublishIssuerCas, WritePublishMarketCas ->
\*       PartitionedStore::publish_snapshot (src/partitioned_store.rs:256-263),
\*       write_macro_partition (492-497), write_issuer_and_market_partitions (499-516),
\*       write_leaf_pair (518-549)
\*     BeginSupplement, WriteSupplementCas ->
\*       PartitionedStore::publish_issuer_supplement (src/partitioned_store.rs:268-292),
\*       apply_supplement_updates (551-572), write_supplement_leaf (574-600)
\*       (modeled after parent Snapshot 1 is indexed in sqliteSnaps; Rust loads manifests/<parent> directly)
\*     WriteManifestCas ->
\*       PartitionedStore::commit_manifest step 1: write_cas_object(manifests/, ...) (line 718)
\*     IndexManifestSqlite ->
\*       PartitionedStore::commit_manifest step 2: index_manifest (723-741)
\*       with TransactionBehavior::Immediate (line 733)
\*     CrashDuringStaging, CrashDuringSupplement -> crash before manifest CAS write
\*     CrashBetweenCasAndSqlite -> crash after manifests/<sid> CAS write (line 718)
\*       and before SQLite TransactionBehavior::Immediate commit (line 733)
\*     RecoverOrRetryIndex ->
\*       caller retries publish_snapshot (256-263) / publish_issuer_supplement (268-292)
\*       -> commit_manifest -> load_manifest_with_len (743-755) + index_manifest (723-741)
\*       calling verify_existing_snapshot_index (769-808) for idempotent recovery/retry
\*     TamperSqliteIndex -> fault injection corrupting SQLite leaf hash relative to CAS manifest
\*     VerifyAll -> PartitionedStore::verify_all (src/partitioned_store.rs:376-394)
\*     LoadIssuerBundle -> PartitionedStore::load_issuer_bundle (verifies manifest Merkle + SQLite parity)
\*     MaterializeSubset -> PartitionedStore::materialize_subset (verifies manifest Merkle + SQLite parity)

CONSTANTS Issuers, SnapIds

VARIABLES
    casIssuers,
    casMarkets,
    casMacros,
    manifestFiles,
    sqliteSnaps,
    sqliteLeaves,
    sqliteTampered,
    snapLeaves,
    snapMarkets,
    snapMacro,
    snapMerkle,
    snapParent,
    parentSnapshotCopy,
    supplementTargets,
    stagedMacro,
    stagedLeaves,
    stagedMarkets,
    verifiedSnaps,
    loadedBundles,
    lastMaterialized,
    readError,
    tamperDetected,
    phase

vars == <<
    casIssuers, casMarkets, casMacros,
    manifestFiles, sqliteSnaps, sqliteLeaves, sqliteTampered,
    snapLeaves, snapMarkets, snapMacro, snapMerkle, snapParent,
    parentSnapshotCopy, supplementTargets,
    stagedMacro, stagedLeaves, stagedMarkets,
    verifiedSnaps, loadedBundles, lastMaterialized,
    readError, tamperDetected, phase
>>

ZeroLeafMap == [i \in Issuers |-> 0]
ZeroMerkle == <<0, ZeroLeafMap, ZeroLeafMap>>

Init ==
    /\ casIssuers = {}
    /\ casMarkets = {}
    /\ casMacros = {}
    /\ manifestFiles = {}
    /\ sqliteSnaps = {}
    /\ sqliteLeaves = [sid \in SnapIds |-> ZeroLeafMap]
    /\ sqliteTampered = {}
    /\ snapLeaves = [sid \in SnapIds |-> ZeroLeafMap]
    /\ snapMarkets = [sid \in SnapIds |-> ZeroLeafMap]
    /\ snapMacro = [sid \in SnapIds |-> 0]
    /\ snapMerkle = [sid \in SnapIds |-> ZeroMerkle]
    /\ snapParent = [sid \in SnapIds |-> 0]
    /\ parentSnapshotCopy = ZeroLeafMap
    /\ supplementTargets = {}
    /\ stagedMacro = 0
    /\ stagedLeaves = ZeroLeafMap
    /\ stagedMarkets = ZeroLeafMap
    /\ verifiedSnaps = {}
    /\ loadedBundles = {}
    /\ lastMaterialized = [sid |-> 0, issuers |-> {}]
    /\ readError = FALSE
    /\ tamperDetected = FALSE
    /\ phase = "Init"

\* --- Stage 1: Initial Publish (Snapshot 1) ---

BeginPublish ==
    /\ phase = "Init"
    /\ stagedMacro' = 0
    /\ stagedLeaves' = ZeroLeafMap
    /\ stagedMarkets' = ZeroLeafMap
    /\ phase' = "StagingPublish"
    /\ UNCHANGED <<casIssuers, casMarkets, casMacros, manifestFiles, sqliteSnaps,
                   sqliteLeaves, sqliteTampered,
                   snapLeaves, snapMarkets, snapMacro, snapMerkle, snapParent,
                   parentSnapshotCopy, supplementTargets,
                   verifiedSnaps, loadedBundles, lastMaterialized, readError, tamperDetected>>

WritePublishMacro ==
    /\ phase = "StagingPublish"
    /\ stagedMacro = 0
    /\ casMacros' = casMacros \cup {1}
    /\ stagedMacro' = 1
    /\ UNCHANGED <<casIssuers, casMarkets, manifestFiles, sqliteSnaps,
                   sqliteLeaves, sqliteTampered,
                   snapLeaves, snapMarkets, snapMacro, snapMerkle, snapParent,
                   parentSnapshotCopy, supplementTargets, stagedLeaves, stagedMarkets,
                   verifiedSnaps, loadedBundles, lastMaterialized, readError, tamperDetected, phase>>

WritePublishIssuerCas(i) ==
    /\ phase = "StagingPublish"
    /\ stagedLeaves[i] = 0
    /\ casIssuers' = casIssuers \cup {<<i, 1>>}
    /\ stagedLeaves' = [stagedLeaves EXCEPT ![i] = 1]
    /\ UNCHANGED <<casMarkets, casMacros, manifestFiles, sqliteSnaps,
                   sqliteLeaves, sqliteTampered,
                   snapLeaves, snapMarkets, snapMacro, snapMerkle, snapParent,
                   parentSnapshotCopy, supplementTargets, stagedMacro, stagedMarkets,
                   verifiedSnaps, loadedBundles, lastMaterialized, readError, tamperDetected, phase>>

WritePublishMarketCas(i) ==
    /\ phase = "StagingPublish"
    /\ stagedMarkets[i] = 0
    /\ casMarkets' = casMarkets \cup {<<i, 1>>}
    /\ stagedMarkets' = [stagedMarkets EXCEPT ![i] = 1]
    /\ UNCHANGED <<casIssuers, casMacros, manifestFiles, sqliteSnaps,
                   sqliteLeaves, sqliteTampered,
                   snapLeaves, snapMarkets, snapMacro, snapMerkle, snapParent,
                   parentSnapshotCopy, supplementTargets, stagedMacro, stagedLeaves,
                   verifiedSnaps, loadedBundles, lastMaterialized, readError, tamperDetected, phase>>

CrashDuringStaging ==
    /\ phase = "StagingPublish"
    /\ stagedMacro' = 0
    /\ stagedLeaves' = ZeroLeafMap
    /\ stagedMarkets' = ZeroLeafMap
    /\ phase' = "Init"
    /\ UNCHANGED <<casIssuers, casMarkets, casMacros, manifestFiles, sqliteSnaps,
                   sqliteLeaves, sqliteTampered,
                   snapLeaves, snapMarkets, snapMacro, snapMerkle, snapParent,
                   parentSnapshotCopy, supplementTargets,
                   verifiedSnaps, loadedBundles, lastMaterialized, readError, tamperDetected>>

\* --- Stage 2: Zero-Copy Supplement (Snapshot 2, parent = 1) ---

BeginSupplement(targets) ==
    /\ phase = "Snap1Ready"
    /\ 1 \in manifestFiles
    /\ 1 \in sqliteSnaps
    /\ 2 \notin manifestFiles
    /\ 2 \notin sqliteSnaps
    /\ targets \subseteq Issuers
    /\ targets # {}
    /\ supplementTargets' = targets
    /\ stagedMacro' = snapMacro[1]
    /\ stagedMarkets' = snapMarkets[1]
    /\ stagedLeaves' = [i \in Issuers |->
                           IF i \in targets THEN 2 ELSE snapLeaves[1][i]]
    /\ phase' = "StagingSupplement"
    /\ UNCHANGED <<casIssuers, casMarkets, casMacros, manifestFiles, sqliteSnaps,
                   sqliteLeaves, sqliteTampered,
                   snapLeaves, snapMarkets, snapMacro, snapMerkle, snapParent,
                   parentSnapshotCopy,
                   verifiedSnaps, loadedBundles, lastMaterialized, readError, tamperDetected>>

WriteSupplementCas(i) ==
    /\ phase = "StagingSupplement"
    /\ i \in supplementTargets
    /\ <<i, 2>> \notin casIssuers
    /\ casIssuers' = casIssuers \cup {<<i, 2>>}
    /\ UNCHANGED <<casMarkets, casMacros, manifestFiles, sqliteSnaps,
                   sqliteLeaves, sqliteTampered,
                   snapLeaves, snapMarkets, snapMacro, snapMerkle, snapParent,
                   parentSnapshotCopy, supplementTargets,
                   stagedMacro, stagedLeaves, stagedMarkets,
                   verifiedSnaps, loadedBundles, lastMaterialized, readError, tamperDetected, phase>>

CrashDuringSupplement ==
    /\ phase = "StagingSupplement"
    /\ supplementTargets' = {}
    /\ stagedMacro' = 0
    /\ stagedLeaves' = ZeroLeafMap
    /\ stagedMarkets' = ZeroLeafMap
    /\ phase' = "Snap1Ready"
    /\ UNCHANGED <<casIssuers, casMarkets, casMacros, manifestFiles, sqliteSnaps,
                   sqliteLeaves, sqliteTampered,
                   snapLeaves, snapMarkets, snapMacro, snapMerkle, snapParent,
                   parentSnapshotCopy,
                   verifiedSnaps, loadedBundles, lastMaterialized, readError, tamperDetected>>

\* --- Two-Phase Persistent Commit (CAS Manifest -> SQLite Index) & Crash Recovery ---

WriteManifestCas(sid) ==
    /\ sid \notin manifestFiles
    /\ IF sid = 1
       THEN /\ phase = "StagingPublish"
            /\ stagedMacro = 1
            /\ 1 \in casMacros
            /\ \A i \in Issuers :
                /\ stagedLeaves[i] = 1
                /\ <<i, 1>> \in casIssuers
                /\ stagedMarkets[i] = 1
                /\ <<i, 1>> \in casMarkets
       ELSE /\ phase = "StagingSupplement"
            /\ 1 \in manifestFiles
            /\ stagedMacro \in casMacros
            /\ \A i \in Issuers :
                /\ <<i, stagedLeaves[i]>> \in casIssuers
                /\ <<i, stagedMarkets[i]>> \in casMarkets
    /\ manifestFiles' = manifestFiles \cup {sid}
    /\ snapMacro' = [snapMacro EXCEPT ![sid] = stagedMacro]
    /\ snapLeaves' = [snapLeaves EXCEPT ![sid] = stagedLeaves]
    /\ snapMarkets' = [snapMarkets EXCEPT ![sid] = stagedMarkets]
    /\ snapMerkle' = [snapMerkle EXCEPT ![sid] = <<stagedMacro, stagedLeaves, stagedMarkets>>]
    /\ snapParent' = [snapParent EXCEPT ![sid] = IF sid = 1 THEN 0 ELSE 1]
    /\ parentSnapshotCopy' = IF sid = 1 THEN stagedLeaves ELSE parentSnapshotCopy
    /\ phase' = IF sid = 1 THEN "ManifestCasWritten1" ELSE "ManifestCasWritten2"
    /\ UNCHANGED <<casIssuers, casMarkets, casMacros, sqliteSnaps,
                   sqliteLeaves, sqliteTampered,
                   supplementTargets, stagedMacro, stagedLeaves, stagedMarkets,
                   verifiedSnaps, loadedBundles, lastMaterialized, readError, tamperDetected>>

IndexManifestSqlite(sid) ==
    /\ sid \in manifestFiles
    /\ sid \notin sqliteSnaps
    /\ phase = IF sid = 1 THEN "ManifestCasWritten1" ELSE "ManifestCasWritten2"
    /\ sqliteSnaps' = sqliteSnaps \cup {sid}
    /\ sqliteLeaves' = [sqliteLeaves EXCEPT ![sid] = snapLeaves[sid]]
    /\ stagedMacro' = 0
    /\ stagedLeaves' = ZeroLeafMap
    /\ stagedMarkets' = ZeroLeafMap
    /\ phase' = IF sid = 1 THEN "Snap1Ready" ELSE "Snap2Ready"
    /\ UNCHANGED <<casIssuers, casMarkets, casMacros, manifestFiles, sqliteTampered,
                   snapLeaves, snapMarkets, snapMacro, snapMerkle, snapParent,
                   parentSnapshotCopy, supplementTargets,
                   verifiedSnaps, loadedBundles, lastMaterialized, readError, tamperDetected>>

CrashBetweenCasAndSqlite(sid) ==
    /\ sid \in manifestFiles
    /\ sid \notin sqliteSnaps
    /\ phase = IF sid = 1 THEN "ManifestCasWritten1" ELSE "ManifestCasWritten2"
    /\ stagedMacro' = 0
    /\ stagedLeaves' = ZeroLeafMap
    /\ stagedMarkets' = ZeroLeafMap
    /\ phase' = IF sid = 1 THEN "CrashPendingIndex1" ELSE "CrashPendingIndex2"
    /\ UNCHANGED <<casIssuers, casMarkets, casMacros, manifestFiles, sqliteSnaps,
                   sqliteLeaves, sqliteTampered,
                   snapLeaves, snapMarkets, snapMacro, snapMerkle, snapParent,
                   parentSnapshotCopy, supplementTargets,
                   verifiedSnaps, loadedBundles, lastMaterialized, readError, tamperDetected>>

RecoverOrRetryIndex(sid) ==
    /\ sid \in manifestFiles
    /\ snapMerkle[sid] = <<snapMacro[sid], snapLeaves[sid], snapMarkets[sid]>>
    /\ \/ /\ sid \notin sqliteSnaps
          /\ phase = IF sid = 1 THEN "CrashPendingIndex1" ELSE "CrashPendingIndex2"
          /\ sqliteSnaps' = sqliteSnaps \cup {sid}
          /\ sqliteLeaves' = [sqliteLeaves EXCEPT ![sid] = snapLeaves[sid]]
          /\ phase' = IF sid = 1 THEN "Snap1Ready" ELSE "Snap2Ready"
          /\ UNCHANGED <<casIssuers, casMarkets, casMacros, manifestFiles, sqliteTampered,
                         snapLeaves, snapMarkets, snapMacro, snapMerkle, snapParent,
                         parentSnapshotCopy, supplementTargets,
                         stagedMacro, stagedLeaves, stagedMarkets,
                         verifiedSnaps, loadedBundles, lastMaterialized, readError, tamperDetected>>
       \/ /\ sid \in sqliteSnaps
          /\ phase \in {"Snap1Ready", "Snap2Ready"}
          /\ UNCHANGED vars

\* --- SQLite Tamper Fault Injection ---

TamperSqliteIndex(sid, i) ==
    /\ sid \in sqliteSnaps
    /\ <<sid, i>> \notin sqliteTampered
    /\ ~readError
    /\ sqliteLeaves' = [sqliteLeaves EXCEPT ![sid][i] = 0]
    /\ sqliteTampered' = sqliteTampered \cup {<<sid, i>>}
    /\ UNCHANGED <<casIssuers, casMarkets, casMacros, manifestFiles, sqliteSnaps,
                   snapLeaves, snapMarkets, snapMacro, snapMerkle, snapParent,
                   parentSnapshotCopy, supplementTargets,
                   stagedMacro, stagedLeaves, stagedMarkets,
                   verifiedSnaps, loadedBundles, lastMaterialized,
                   readError, tamperDetected, phase>>

\* --- Concurrent Reader & Verifier Actions ---

SnapshotIntegrityOk(sid) ==
    /\ sid \in manifestFiles
    /\ snapMacro[sid] \in casMacros
    /\ \A i \in Issuers :
        /\ <<i, snapLeaves[sid][i]>> \in casIssuers
        /\ <<i, snapMarkets[sid][i]>> \in casMarkets
        /\ sqliteLeaves[sid][i] = snapLeaves[sid][i]
    /\ snapMerkle[sid] = <<snapMacro[sid], snapLeaves[sid], snapMarkets[sid]>>

SubsetIntegrityOk(sid, sub) ==
    /\ sid \in manifestFiles
    /\ snapMacro[sid] \in casMacros
    /\ \A i \in sub :
        /\ <<i, snapLeaves[sid][i]>> \in casIssuers
        /\ <<i, snapMarkets[sid][i]>> \in casMarkets
        /\ sqliteLeaves[sid][i] = snapLeaves[sid][i]
    /\ snapMerkle[sid] = <<snapMacro[sid], snapLeaves[sid], snapMarkets[sid]>>

VerifyAll(sid) ==
    /\ sid \in sqliteSnaps
    /\ sid \notin verifiedSnaps
    /\ ~readError
    /\ IF SnapshotIntegrityOk(sid)
       THEN /\ verifiedSnaps' = verifiedSnaps \cup {sid}
            /\ UNCHANGED <<readError, tamperDetected>>
       ELSE /\ readError' = TRUE
            /\ tamperDetected' = (tamperDetected \/ \E i \in Issuers : sqliteLeaves[sid][i] # snapLeaves[sid][i])
            /\ UNCHANGED verifiedSnaps
    /\ UNCHANGED <<casIssuers, casMarkets, casMacros, manifestFiles, sqliteSnaps,
                   sqliteLeaves, sqliteTampered,
                   snapLeaves, snapMarkets, snapMacro, snapMerkle, snapParent,
                   parentSnapshotCopy, supplementTargets,
                   stagedMacro, stagedLeaves, stagedMarkets,
                   loadedBundles, lastMaterialized, phase>>

LoadIssuerBundle(sid, i) ==
    /\ sid \in sqliteSnaps
    /\ <<sid, i>> \notin loadedBundles
    /\ ~readError
    /\ IF /\ sid \in manifestFiles
          /\ <<i, snapLeaves[sid][i]>> \in casIssuers
          /\ <<i, snapMarkets[sid][i]>> \in casMarkets
          /\ snapMacro[sid] \in casMacros
          /\ snapMerkle[sid] = <<snapMacro[sid], snapLeaves[sid], snapMarkets[sid]>>
          /\ sqliteLeaves[sid][i] = snapLeaves[sid][i]
       THEN /\ loadedBundles' = loadedBundles \cup {<<sid, i>>}
            /\ UNCHANGED <<readError, tamperDetected>>
       ELSE /\ readError' = TRUE
            /\ tamperDetected' = (tamperDetected \/ (sqliteLeaves[sid][i] # snapLeaves[sid][i]))
            /\ UNCHANGED loadedBundles
    /\ UNCHANGED <<casIssuers, casMarkets, casMacros, manifestFiles, sqliteSnaps,
                   sqliteLeaves, sqliteTampered,
                   snapLeaves, snapMarkets, snapMacro, snapMerkle, snapParent,
                   parentSnapshotCopy, supplementTargets,
                   stagedMacro, stagedLeaves, stagedMarkets,
                   verifiedSnaps, lastMaterialized, phase>>

MaterializeSubset(sid, sub) ==
    /\ sid \in verifiedSnaps
    /\ sub \subseteq Issuers
    /\ sub # {}
    /\ ~readError
    /\ lastMaterialized # [sid |-> sid, issuers |-> sub]
    /\ IF SubsetIntegrityOk(sid, sub)
       THEN /\ lastMaterialized' = [sid |-> sid, issuers |-> sub]
            /\ UNCHANGED <<readError, tamperDetected>>
       ELSE /\ readError' = TRUE
            /\ tamperDetected' = (tamperDetected \/ \E i \in sub : sqliteLeaves[sid][i] # snapLeaves[sid][i])
            /\ UNCHANGED lastMaterialized
    /\ UNCHANGED <<casIssuers, casMarkets, casMacros, manifestFiles, sqliteSnaps,
                   sqliteLeaves, sqliteTampered,
                   snapLeaves, snapMarkets, snapMacro, snapMerkle, snapParent,
                   parentSnapshotCopy, supplementTargets,
                   stagedMacro, stagedLeaves, stagedMarkets,
                   verifiedSnaps, loadedBundles, phase>>

DoneStutter ==
    /\ (phase = "Snap2Ready" \/ readError)
    /\ UNCHANGED vars

Next ==
    \/ BeginPublish
    \/ WritePublishMacro
    \/ \E i \in Issuers : WritePublishIssuerCas(i)
    \/ \E i \in Issuers : WritePublishMarketCas(i)
    \/ CrashDuringStaging
    \/ \E sid \in SnapIds : WriteManifestCas(sid)
    \/ \E sid \in SnapIds : IndexManifestSqlite(sid)
    \/ \E sid \in SnapIds : CrashBetweenCasAndSqlite(sid)
    \/ \E sid \in SnapIds : RecoverOrRetryIndex(sid)
    \/ \E targets \in SUBSET Issuers : BeginSupplement(targets)
    \/ \E i \in Issuers : WriteSupplementCas(i)
    \/ CrashDuringSupplement
    \/ \E sid \in SnapIds, i \in Issuers : TamperSqliteIndex(sid, i)
    \/ \E sid \in SnapIds : VerifyAll(sid)
    \/ \E sid \in SnapIds, i \in Issuers : LoadIssuerBundle(sid, i)
    \/ \E sid \in SnapIds, sub \in SUBSET Issuers : MaterializeSubset(sid, sub)
    \/ DoneStutter

Spec == Init /\ [][Next]_vars

\* --- Invariants ---

TypeOK ==
    /\ casIssuers \subseteq (Issuers \X SnapIds)
    /\ casMarkets \subseteq (Issuers \X SnapIds)
    /\ casMacros \subseteq SnapIds
    /\ manifestFiles \subseteq SnapIds
    /\ sqliteSnaps \subseteq SnapIds
    /\ sqliteLeaves \in [SnapIds -> [Issuers -> ({0} \cup SnapIds)]]
    /\ sqliteTampered \subseteq (SnapIds \X Issuers)
    /\ snapLeaves \in [SnapIds -> [Issuers -> ({0} \cup SnapIds)]]
    /\ snapMarkets \in [SnapIds -> [Issuers -> ({0} \cup SnapIds)]]
    /\ snapMacro \in [SnapIds -> ({0} \cup SnapIds)]
    /\ snapMerkle \in [SnapIds -> (({0} \cup SnapIds) \X [Issuers -> ({0} \cup SnapIds)] \X [Issuers -> ({0} \cup SnapIds)])]
    /\ snapParent \in [SnapIds -> ({0} \cup SnapIds)]
    /\ parentSnapshotCopy \in [Issuers -> ({0} \cup SnapIds)]
    /\ supplementTargets \subseteq Issuers
    /\ stagedMacro \in ({0} \cup SnapIds)
    /\ stagedLeaves \in [Issuers -> ({0} \cup SnapIds)]
    /\ stagedMarkets \in [Issuers -> ({0} \cup SnapIds)]
    /\ verifiedSnaps \subseteq SnapIds
    /\ loadedBundles \subseteq (SnapIds \X Issuers)
    /\ lastMaterialized \in [sid : ({0} \cup SnapIds), issuers : SUBSET Issuers]
    /\ readError \in BOOLEAN
    /\ tamperDetected \in BOOLEAN
    /\ phase \in {
           "Init", "StagingPublish", "ManifestCasWritten1",
           "CrashPendingIndex1", "Snap1Ready",
           "StagingSupplement", "ManifestCasWritten2",
           "CrashPendingIndex2", "Snap2Ready"
       }

NoReaderErrorOnIndexedSnapshot ==
    (sqliteTampered = {}) => ~readError

TamperErrorMatchesDivergence ==
    readError => (sqliteTampered # {})

TamperDetectedConsistent ==
    tamperDetected => (readError /\ sqliteTampered # {})

IndexedSnapshotHasAllCasAndManifest ==
    \A sid \in sqliteSnaps :
        /\ sid \in manifestFiles
        /\ snapMacro[sid] \in casMacros
        /\ \A i \in Issuers :
            /\ <<i, snapLeaves[sid][i]>> \in casIssuers
            /\ <<i, snapMarkets[sid][i]>> \in casMarkets

ParentSnapshotImmutableAfterSupplement ==
    (1 \in sqliteSnaps /\ 2 \in sqliteSnaps) =>
        /\ snapParent[2] = 1
        /\ snapLeaves[1] = parentSnapshotCopy
        /\ snapMacro[2] = snapMacro[1]
        /\ snapMarkets[2] = snapMarkets[1]
        /\ \A i \in Issuers \ supplementTargets :
            snapLeaves[2][i] = snapLeaves[1][i]

MerkleCommitmentSound ==
    \A sid \in manifestFiles :
        snapMerkle[sid] = <<snapMacro[sid], snapLeaves[sid], snapMarkets[sid]>>
====
