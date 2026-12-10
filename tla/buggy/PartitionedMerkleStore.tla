---- MODULE PartitionedMerkleStore ----
EXTENDS Naturals

\* Buggy PartitionedMerkleStore:
\*   WriteManifestCas(2) (followed by IndexManifestSqlite(2) or RecoverOrRetryIndex(2))
\*   commits Snapshot 2's manifest and SQLite index BEFORE all supplementTargets
\*   issuer CAS objects have been flushed to casIssuers, leaving a dangling CAS pointer.
\*   Concurrent VerifyAll(2) / LoadIssuerBundle(2, i) hits the missing CAS object and
\*   sets readError = TRUE, violating IndexedSnapshotHasAllCasAndManifest and
\*   NoReaderErrorOnIndexedSnapshot.

CONSTANTS Issuers, SnapIds

VARIABLES
    casIssuers,
    casMarkets,
    casMacros,
    manifestFiles,
    sqliteSnaps,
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
    phase

vars == <<
    casIssuers, casMarkets, casMacros,
    manifestFiles, sqliteSnaps,
    snapLeaves, snapMarkets, snapMacro, snapMerkle, snapParent,
    parentSnapshotCopy, supplementTargets,
    stagedMacro, stagedLeaves, stagedMarkets,
    verifiedSnaps, loadedBundles, lastMaterialized, readError, phase
>>

ZeroLeafMap == [i \in Issuers |-> 0]
ZeroMerkle == <<0, ZeroLeafMap, ZeroLeafMap>>

Init ==
    /\ casIssuers = {}
    /\ casMarkets = {}
    /\ casMacros = {}
    /\ manifestFiles = {}
    /\ sqliteSnaps = {}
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
    /\ phase = "Init"

BeginPublish ==
    /\ phase = "Init"
    /\ stagedMacro' = 0
    /\ stagedLeaves' = ZeroLeafMap
    /\ stagedMarkets' = ZeroLeafMap
    /\ phase' = "StagingPublish"
    /\ UNCHANGED <<casIssuers, casMarkets, casMacros, manifestFiles, sqliteSnaps,
                   snapLeaves, snapMarkets, snapMacro, snapMerkle, snapParent,
                   parentSnapshotCopy, supplementTargets,
                   verifiedSnaps, loadedBundles, lastMaterialized, readError>>

WritePublishMacro ==
    /\ phase = "StagingPublish"
    /\ stagedMacro = 0
    /\ casMacros' = casMacros \cup {1}
    /\ stagedMacro' = 1
    /\ UNCHANGED <<casIssuers, casMarkets, manifestFiles, sqliteSnaps,
                   snapLeaves, snapMarkets, snapMacro, snapMerkle, snapParent,
                   parentSnapshotCopy, supplementTargets, stagedLeaves, stagedMarkets,
                   verifiedSnaps, loadedBundles, lastMaterialized, readError, phase>>

WritePublishIssuerCas(i) ==
    /\ phase = "StagingPublish"
    /\ stagedLeaves[i] = 0
    /\ casIssuers' = casIssuers \cup {<<i, 1>>}
    /\ stagedLeaves' = [stagedLeaves EXCEPT ![i] = 1]
    /\ UNCHANGED <<casMarkets, casMacros, manifestFiles, sqliteSnaps,
                   snapLeaves, snapMarkets, snapMacro, snapMerkle, snapParent,
                   parentSnapshotCopy, supplementTargets, stagedMacro, stagedMarkets,
                   verifiedSnaps, loadedBundles, lastMaterialized, readError, phase>>

WritePublishMarketCas(i) ==
    /\ phase = "StagingPublish"
    /\ stagedMarkets[i] = 0
    /\ casMarkets' = casMarkets \cup {<<i, 1>>}
    /\ stagedMarkets' = [stagedMarkets EXCEPT ![i] = 1]
    /\ UNCHANGED <<casIssuers, casMacros, manifestFiles, sqliteSnaps,
                   snapLeaves, snapMarkets, snapMacro, snapMerkle, snapParent,
                   parentSnapshotCopy, supplementTargets, stagedMacro, stagedLeaves,
                   verifiedSnaps, loadedBundles, lastMaterialized, readError, phase>>

CrashDuringStaging ==
    /\ phase = "StagingPublish"
    /\ stagedMacro' = 0
    /\ stagedLeaves' = ZeroLeafMap
    /\ stagedMarkets' = ZeroLeafMap
    /\ phase' = "Init"
    /\ UNCHANGED <<casIssuers, casMarkets, casMacros, manifestFiles, sqliteSnaps,
                   snapLeaves, snapMarkets, snapMacro, snapMerkle, snapParent,
                   parentSnapshotCopy, supplementTargets,
                   verifiedSnaps, loadedBundles, lastMaterialized, readError>>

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
                   snapLeaves, snapMarkets, snapMacro, snapMerkle, snapParent,
                   parentSnapshotCopy,
                   verifiedSnaps, loadedBundles, lastMaterialized, readError>>

WriteSupplementCas(i) ==
    /\ phase = "StagingSupplement"
    /\ i \in supplementTargets
    /\ <<i, 2>> \notin casIssuers
    /\ casIssuers' = casIssuers \cup {<<i, 2>>}
    /\ UNCHANGED <<casMarkets, casMacros, manifestFiles, sqliteSnaps,
                   snapLeaves, snapMarkets, snapMacro, snapMerkle, snapParent,
                   parentSnapshotCopy, supplementTargets,
                   stagedMacro, stagedLeaves, stagedMarkets,
                   verifiedSnaps, loadedBundles, lastMaterialized, readError, phase>>

CrashDuringSupplement ==
    /\ phase = "StagingSupplement"
    /\ supplementTargets' = {}
    /\ stagedMacro' = 0
    /\ stagedLeaves' = ZeroLeafMap
    /\ stagedMarkets' = ZeroLeafMap
    /\ phase' = "Snap1Ready"
    /\ UNCHANGED <<casIssuers, casMarkets, casMacros, manifestFiles, sqliteSnaps,
                   snapLeaves, snapMarkets, snapMacro, snapMerkle, snapParent,
                   parentSnapshotCopy,
                   verifiedSnaps, loadedBundles, lastMaterialized, readError>>

\* DELIBERATE BUG: for sid = 2, omits checking <<i, stagedLeaves[i]>> \in casIssuers
\* so manifest/SQLite commit can race ahead of supplement CAS issuer flush.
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
                <<i, stagedMarkets[i]>> \in casMarkets
    /\ manifestFiles' = manifestFiles \cup {sid}
    /\ snapMacro' = [snapMacro EXCEPT ![sid] = stagedMacro]
    /\ snapLeaves' = [snapLeaves EXCEPT ![sid] = stagedLeaves]
    /\ snapMarkets' = [snapMarkets EXCEPT ![sid] = stagedMarkets]
    /\ snapMerkle' = [snapMerkle EXCEPT ![sid] = <<stagedMacro, stagedLeaves, stagedMarkets>>]
    /\ snapParent' = [snapParent EXCEPT ![sid] = IF sid = 1 THEN 0 ELSE 1]
    /\ parentSnapshotCopy' = IF sid = 1 THEN stagedLeaves ELSE parentSnapshotCopy
    /\ phase' = IF sid = 1 THEN "ManifestCasWritten1" ELSE "ManifestCasWritten2"
    /\ UNCHANGED <<casIssuers, casMarkets, casMacros, sqliteSnaps,
                   supplementTargets, stagedMacro, stagedLeaves, stagedMarkets,
                   verifiedSnaps, loadedBundles, lastMaterialized, readError>>

IndexManifestSqlite(sid) ==
    /\ sid \in manifestFiles
    /\ sid \notin sqliteSnaps
    /\ phase = IF sid = 1 THEN "ManifestCasWritten1" ELSE "ManifestCasWritten2"
    /\ sqliteSnaps' = sqliteSnaps \cup {sid}
    /\ stagedMacro' = 0
    /\ stagedLeaves' = ZeroLeafMap
    /\ stagedMarkets' = ZeroLeafMap
    /\ phase' = IF sid = 1 THEN "Snap1Ready" ELSE "Snap2Ready"
    /\ UNCHANGED <<casIssuers, casMarkets, casMacros, manifestFiles,
                   snapLeaves, snapMarkets, snapMacro, snapMerkle, snapParent,
                   parentSnapshotCopy, supplementTargets,
                   verifiedSnaps, loadedBundles, lastMaterialized, readError>>

CrashBetweenCasAndSqlite(sid) ==
    /\ sid \in manifestFiles
    /\ sid \notin sqliteSnaps
    /\ phase = IF sid = 1 THEN "ManifestCasWritten1" ELSE "ManifestCasWritten2"
    /\ stagedMacro' = 0
    /\ stagedLeaves' = ZeroLeafMap
    /\ stagedMarkets' = ZeroLeafMap
    /\ phase' = IF sid = 1 THEN "CrashPendingIndex1" ELSE "CrashPendingIndex2"
    /\ UNCHANGED <<casIssuers, casMarkets, casMacros, manifestFiles, sqliteSnaps,
                   snapLeaves, snapMarkets, snapMacro, snapMerkle, snapParent,
                   parentSnapshotCopy, supplementTargets,
                   verifiedSnaps, loadedBundles, lastMaterialized, readError>>

RecoverOrRetryIndex(sid) ==
    /\ sid \in manifestFiles
    /\ snapMerkle[sid] = <<snapMacro[sid], snapLeaves[sid], snapMarkets[sid]>>
    /\ \/ /\ sid \notin sqliteSnaps
          /\ phase = IF sid = 1 THEN "CrashPendingIndex1" ELSE "CrashPendingIndex2"
          /\ sqliteSnaps' = sqliteSnaps \cup {sid}
          /\ phase' = IF sid = 1 THEN "Snap1Ready" ELSE "Snap2Ready"
          /\ UNCHANGED <<casIssuers, casMarkets, casMacros, manifestFiles,
                         snapLeaves, snapMarkets, snapMacro, snapMerkle, snapParent,
                         parentSnapshotCopy, supplementTargets,
                         stagedMacro, stagedLeaves, stagedMarkets,
                         verifiedSnaps, loadedBundles, lastMaterialized, readError>>
       \/ /\ sid \in sqliteSnaps
          /\ phase \in {"Snap1Ready", "Snap2Ready"}
          /\ UNCHANGED vars

SnapshotIntegrityOk(sid) ==
    /\ sid \in manifestFiles
    /\ snapMacro[sid] \in casMacros
    /\ \A i \in Issuers :
        /\ <<i, snapLeaves[sid][i]>> \in casIssuers
        /\ <<i, snapMarkets[sid][i]>> \in casMarkets
    /\ snapMerkle[sid] = <<snapMacro[sid], snapLeaves[sid], snapMarkets[sid]>>

SubsetIntegrityOk(sid, sub) ==
    /\ sid \in manifestFiles
    /\ snapMacro[sid] \in casMacros
    /\ \A i \in sub :
        /\ <<i, snapLeaves[sid][i]>> \in casIssuers
        /\ <<i, snapMarkets[sid][i]>> \in casMarkets
    /\ snapMerkle[sid] = <<snapMacro[sid], snapLeaves[sid], snapMarkets[sid]>>

VerifyAll(sid) ==
    /\ sid \in sqliteSnaps
    /\ sid \notin verifiedSnaps
    /\ ~readError
    /\ IF SnapshotIntegrityOk(sid)
       THEN /\ verifiedSnaps' = verifiedSnaps \cup {sid}
            /\ UNCHANGED readError
       ELSE /\ readError' = TRUE
            /\ UNCHANGED verifiedSnaps
    /\ UNCHANGED <<casIssuers, casMarkets, casMacros, manifestFiles, sqliteSnaps,
                   snapLeaves, snapMarkets, snapMacro, snapMerkle, snapParent,
                   parentSnapshotCopy, supplementTargets,
                   stagedMacro, stagedLeaves, stagedMarkets,
                   loadedBundles, lastMaterialized, phase>>

LoadIssuerBundle(sid, i) ==
    /\ sid \in sqliteSnaps
    /\ <<sid, i>> \notin loadedBundles
    /\ ~readError
    /\ IF /\ <<i, snapLeaves[sid][i]>> \in casIssuers
          /\ <<i, snapMarkets[sid][i]>> \in casMarkets
          /\ snapMacro[sid] \in casMacros
          /\ snapMerkle[sid] = <<snapMacro[sid], snapLeaves[sid], snapMarkets[sid]>>
       THEN /\ loadedBundles' = loadedBundles \cup {<<sid, i>>}
            /\ UNCHANGED readError
       ELSE /\ readError' = TRUE
            /\ UNCHANGED loadedBundles
    /\ UNCHANGED <<casIssuers, casMarkets, casMacros, manifestFiles, sqliteSnaps,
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
            /\ UNCHANGED readError
       ELSE /\ readError' = TRUE
            /\ UNCHANGED lastMaterialized
    /\ UNCHANGED <<casIssuers, casMarkets, casMacros, manifestFiles, sqliteSnaps,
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
    \/ \E sid \in SnapIds : VerifyAll(sid)
    \/ \E sid \in SnapIds, i \in Issuers : LoadIssuerBundle(sid, i)
    \/ \E sid \in SnapIds, sub \in SUBSET Issuers : MaterializeSubset(sid, sub)
    \/ DoneStutter

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ casIssuers \subseteq (Issuers \X SnapIds)
    /\ casMarkets \subseteq (Issuers \X SnapIds)
    /\ casMacros \subseteq SnapIds
    /\ manifestFiles \subseteq SnapIds
    /\ sqliteSnaps \subseteq SnapIds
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
    /\ phase \in {
           "Init", "StagingPublish", "ManifestCasWritten1",
           "CrashPendingIndex1", "Snap1Ready",
           "StagingSupplement", "ManifestCasWritten2",
           "CrashPendingIndex2", "Snap2Ready"
       }

NoReaderErrorOnIndexedSnapshot == ~readError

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
