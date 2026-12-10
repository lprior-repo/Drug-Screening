---- MODULE FilingCache ----
EXTENDS Naturals, Sequences

\* Buggy SEC Primary Filing Cache Model
\*
\* INJECTED BUG:
\*   FilingCache::index keys the in-memory map ONLY by source URL (`receipt.source`)
\*   instead of the composite key `(receipt.source, receipt.dataset, receipt.subject)`.
\*   When multiple filings share an EDGAR URL across distinct datasets (e.g.,
\*   AnnualReport vs Proxy) or distinct subjects (CikA vs CikB), all keys sharing
\*   that URL alias the same cache slot, causing cross-dataset / cross-subject
\*   collisions and overwrites (violating CompositeKeyIsolation and
\*   HitAlwaysVerifiedOnDisk).
\*   (Mirrors the exact regression prevented by
\*    src/sources/filing_cache.rs:176-263.)

CONSTANTS
    CikA,
    CikB,
    MaxRetrievedAt

ASSUME /\ CikA /= CikB
       /\ CikA /= "None"
       /\ CikB /= "None"
       /\ MaxRetrievedAt \in Nat
       /\ MaxRetrievedAt >= 2

NoneSubject == "None"
Subjects == {CikA, CikB, NoneSubject}
Services == {"Sec", "Fmp"}

PrimaryDatasets == {
    "AnnualReport",
    "Proxy",
    "AnnualReportAmendment",
    "QuarterlyReport"
}

MutableDatasets == {
    "SecCompanyFacts",
    "SecSubmissions"
}

Datasets == PrimaryDatasets \cup MutableDatasets

EpShared == "Archives/edgar/data/123/0001/shared.htm"
EpFacts  == "api/xbrl/companyfacts/CIK0000000123.json"
EpSubs   == "submissions/CIK0000000123.json"

ArchiveEndpoints == {EpShared}
Endpoints == {EpShared, EpFacts, EpSubs}

SourceOf(svc, ep) ==
    IF svc = "Sec" THEN "sec/" \o ep ELSE "fmp:stable/" \o ep

SrcShared == SourceOf("Sec", EpShared)
SrcFacts  == SourceOf("Sec", EpFacts)
SrcSubs   == SourceOf("Sec", EpSubs)

ArchiveSources == {SrcShared}
SecSources == {SrcShared, SrcFacts, SrcSubs}

IsPrimaryFiling(ds, src) ==
    /\ ds \in PrimaryDatasets
    /\ src \in ArchiveSources

ArchiveScenarios == {
    "Empty",
    "FixtureOnly",
    "MultiLiveAndFixture",
    "TiedLiveCapturedAt",
    "FixtureSqlModeTampered"
}
SnapIds == {"None", "SnapLiveOld", "SnapLiveLatest", "SnapFixture"}

ArchiveRows(sc) ==
    CASE sc = "Empty" -> {}
      [] sc = "FixtureOnly" ->
           { [id |-> "SnapFixture", idRank |-> 1, sqlMode |-> "fixture", manifestMode |-> "fixture", capturedAt |-> 3] }
      [] sc = "MultiLiveAndFixture" ->
           { [id |-> "SnapLiveOld",    idRank |-> 2, sqlMode |-> "live",    manifestMode |-> "live",    capturedAt |-> 1],
             [id |-> "SnapLiveLatest", idRank |-> 1, sqlMode |-> "live",    manifestMode |-> "live",    capturedAt |-> 2],
             [id |-> "SnapFixture",    idRank |-> 3, sqlMode |-> "fixture", manifestMode |-> "fixture", capturedAt |-> 3] }
      [] sc = "TiedLiveCapturedAt" ->
           { [id |-> "SnapLiveOld",    idRank |-> 2, sqlMode |-> "live",    manifestMode |-> "live",    capturedAt |-> 2],
             [id |-> "SnapLiveLatest", idRank |-> 1, sqlMode |-> "live",    manifestMode |-> "live",    capturedAt |-> 2],
             [id |-> "SnapFixture",    idRank |-> 3, sqlMode |-> "fixture", manifestMode |-> "fixture", capturedAt |-> 3] }
      [] sc = "FixtureSqlModeTampered" ->
           { [id |-> "SnapLiveOld",    idRank |-> 2, sqlMode |-> "live",    manifestMode |-> "live",    capturedAt |-> 1],
             [id |-> "SnapFixture",    idRank |-> 3, sqlMode |-> "live",    manifestMode |-> "fixture", capturedAt |-> 3] }

SnapPrecedes(r, o) ==
    \/ r.capturedAt > o.capturedAt
    \/ (r.capturedAt = o.capturedAt /\ r.idRank <= o.idRank)

LatestLiveSnapOf(sc) ==
    LET liveRows == {r \in ArchiveRows(sc) : r.sqlMode = "live"}
    IN IF liveRows = {}
       THEN "None"
       ELSE (CHOOSE r \in liveRows :
               \A o \in liveRows : SnapPrecedes(r, o)).id

SelectedRow(sc, sid) ==
    CHOOSE r \in ArchiveRows(sc) : r.id = sid

NoReceipt == 0
ReceiptIds == 1..10
EntryIds == {NoReceipt} \cup ReceiptIds

ReceiptById(id) ==
    CASE id = 1  -> [id |-> 1,  source |-> SrcShared, dataset |-> "AnnualReport",          subject |-> CikA,        hash |-> "h1",  bytes |-> 100, retrieved_at |-> 1]
      [] id = 2  -> [id |-> 2,  source |-> SrcShared, dataset |-> "AnnualReport",          subject |-> CikA,        hash |-> "h2",  bytes |-> 120, retrieved_at |-> MaxRetrievedAt]
      [] id = 3  -> [id |-> 3,  source |-> SrcShared, dataset |-> "Proxy",                 subject |-> CikA,        hash |-> "h3",  bytes |-> 90,  retrieved_at |-> MaxRetrievedAt]
      [] id = 4  -> [id |-> 4,  source |-> SrcShared, dataset |-> "AnnualReport",          subject |-> CikB,        hash |-> "h4",  bytes |-> 110, retrieved_at |-> 1]
      [] id = 5  -> [id |-> 5,  source |-> SrcShared, dataset |-> "QuarterlyReport",       subject |-> CikA,        hash |-> "h5",  bytes |-> 0,   retrieved_at |-> MaxRetrievedAt]
      [] id = 6  -> [id |-> 6,  source |-> SrcShared, dataset |-> "AnnualReport",          subject |-> CikA,        hash |-> "h6",  bytes |-> 125, retrieved_at |-> MaxRetrievedAt + 1]
      [] id = 7  -> [id |-> 7,  source |-> SrcFacts,  dataset |-> "SecCompanyFacts",       subject |-> CikA,        hash |-> "h7",  bytes |-> 200, retrieved_at |-> MaxRetrievedAt]
      [] id = 8  -> [id |-> 8,  source |-> SrcShared, dataset |-> "AnnualReportAmendment", subject |-> NoneSubject, hash |-> "h8",  bytes |-> 95,  retrieved_at |-> 1]
      [] id = 9  -> [id |-> 9,  source |-> SrcSubs,   dataset |-> "AnnualReport",          subject |-> CikA,        hash |-> "h9",  bytes |-> 130, retrieved_at |-> MaxRetrievedAt]
      [] id = 10 -> [id |-> 10, source |-> SrcShared, dataset |-> "SecSubmissions",        subject |-> CikA,        hash |-> "h10", bytes |-> 140, retrieved_at |-> MaxRetrievedAt]

SnapshotAttempts ==
    { [ source |-> ReceiptById(id).source,
        dataset |-> ReceiptById(id).dataset,
        subject |-> ReceiptById(id).subject,
        state |-> IF id = 6 THEN "Failed" ELSE "Success",
        payload_hash |-> ReceiptById(id).hash ] : id \in ReceiptIds }
    \cup
    { [ source |-> SrcShared,
        dataset |-> "QuarterlyReport",
        subject |-> CikB,
        state |-> "NotConfigured",
        payload_hash |-> "None" ] }

HasSuccessfulAttempt(r) ==
    \E a \in SnapshotAttempts :
        /\ a.state = "Success"
        /\ a.source = r.source
        /\ a.subject = r.subject
        /\ a.dataset = r.dataset
        /\ a.payload_hash = r.hash

IsEligibleReceipt(r) ==
    /\ r.bytes > 0
    /\ IsPrimaryFiling(r.dataset, r.source)
    /\ HasSuccessfulAttempt(r)

ReceiptKey(r) == <<r.source, r.dataset, r.subject>>
RequestKey(req) == <<SourceOf(req.service, req.endpoint), req.dataset, req.subject>>

KeySpace == SecSources \X Datasets \X Subjects
EmptyFilings == [k \in KeySpace |-> NoReceipt]

TrackedHashes == {"h1", "h2", "h3", "h4", "h8"}

ExpectedBytes(h) ==
    CASE h = "h1" -> 100
      [] h = "h2" -> 120
      [] h = "h3" -> 90
      [] h = "h4" -> 110
      [] h = "h8" -> 95

IntactBlob(h) ==
    [status |-> "Intact", hashValid |-> TRUE, bytes |-> ExpectedBytes(h)]

FaultBlob(h, fault) ==
    CASE fault = "HashTampered"   -> [status |-> "Intact",  hashValid |-> FALSE, bytes |-> ExpectedBytes(h)]
      [] fault = "Truncated"      -> [status |-> "Intact",  hashValid |-> FALSE, bytes |-> ExpectedBytes(h) - 1]
      [] fault = "LengthMismatch" -> [status |-> "Intact",  hashValid |-> TRUE,  bytes |-> ExpectedBytes(h) - 1]
      [] fault = "Deleted"        -> [status |-> "Missing", hashValid |-> FALSE, bytes |-> 0]

BlobFaults == {"HashTampered", "Truncated", "LengthMismatch", "Deleted"}

PossibleBlobs(h) ==
    {IntactBlob(h)} \cup {FaultBlob(h, f) : f \in BlobFaults}

AllPossibleBlobs == UNION {PossibleBlobs(h) : h \in TrackedHashes}
NoBlob == [status |-> "None", hashValid |-> FALSE, bytes |-> 0]
BlobOrNone == AllPossibleBlobs \cup {NoBlob}

Requests == {
    [service |-> "Sec", hasQuery |-> FALSE, endpoint |-> EpShared, dataset |-> "AnnualReport",          subject |-> CikA],
    [service |-> "Sec", hasQuery |-> FALSE, endpoint |-> EpShared, dataset |-> "Proxy",                 subject |-> CikA],
    [service |-> "Sec", hasQuery |-> FALSE, endpoint |-> EpShared, dataset |-> "AnnualReport",          subject |-> CikB],
    [service |-> "Fmp", hasQuery |-> FALSE, endpoint |-> EpShared, dataset |-> "AnnualReport",          subject |-> CikA],
    [service |-> "Sec", hasQuery |-> TRUE,  endpoint |-> EpShared, dataset |-> "AnnualReport",          subject |-> CikA],
    [service |-> "Sec", hasQuery |-> FALSE, endpoint |-> EpFacts,  dataset |-> "SecCompanyFacts",       subject |-> CikA],
    [service |-> "Sec", hasQuery |-> FALSE, endpoint |-> EpSubs,   dataset |-> "SecSubmissions",        subject |-> CikA],
    [service |-> "Sec", hasQuery |-> FALSE, endpoint |-> EpSubs,   dataset |-> "AnnualReport",          subject |-> CikA],
    [service |-> "Sec", hasQuery |-> FALSE, endpoint |-> EpShared, dataset |-> "SecCompanyFacts",       subject |-> CikA],
    [service |-> "Sec", hasQuery |-> FALSE, endpoint |-> EpShared, dataset |-> "QuarterlyReport",       subject |-> CikA],
    [service |-> "Sec", hasQuery |-> FALSE, endpoint |-> EpShared, dataset |-> "AnnualReportAmendment", subject |-> CikA],
    [service |-> "Sec", hasQuery |-> FALSE, endpoint |-> EpShared, dataset |-> "Proxy",                 subject |-> CikB],
    [service |-> "Sec", hasQuery |-> FALSE, endpoint |-> EpShared, dataset |-> "AnnualReport",          subject |-> NoneSubject],
    [service |-> "Sec", hasQuery |-> FALSE, endpoint |-> EpShared, dataset |-> "AnnualReportAmendment", subject |-> NoneSubject]
}

NoRequest ==
    [service |-> "None", hasQuery |-> FALSE, endpoint |-> "None", dataset |-> "None", subject |-> CikA]

RequestOrNone == Requests \cup {NoRequest}

OutcomeSet ==
    [ kind : {"None", "Hit", "Miss", "Error"},
      req : RequestOrNone,
      entryId : EntryIds,
      retrievedAt : 0..MaxRetrievedAt,
      readBlob : BlobOrNone ]

EmptyOutcome ==
    [kind |-> "None", req |-> NoRequest, entryId |-> NoReceipt, retrievedAt |-> 0, readBlob |-> NoBlob]

Phases == {"Closed", "StoreOpened", "SnapshotSelected", "Indexing", "Ready", "OpenFailed"}

VARIABLES
    storeHealthy,
    archiveScenario,
    manifestValid,
    cachePhase,
    selectedSnap,
    processedIds,
    filings,
    diskBlobs,
    lastOutcome

vars == <<
    storeHealthy,
    archiveScenario,
    manifestValid,
    cachePhase,
    selectedSnap,
    processedIds,
    filings,
    diskBlobs,
    lastOutcome
>>

Init ==
    /\ storeHealthy \in BOOLEAN
    /\ archiveScenario \in ArchiveScenarios
    /\ manifestValid \in BOOLEAN
    /\ cachePhase = "Closed"
    /\ selectedSnap = "None"
    /\ processedIds = {}
    /\ filings = EmptyFilings
    /\ diskBlobs = [h \in TrackedHashes |-> IntactBlob(h)]
    /\ lastOutcome = EmptyOutcome

CorruptManifestOnDisk ==
    /\ cachePhase \in {"Closed", "StoreOpened", "SnapshotSelected"}
    /\ manifestValid = TRUE
    /\ manifestValid' = FALSE
    /\ UNCHANGED <<storeHealthy, archiveScenario, cachePhase, selectedSnap,
                   processedIds, filings, diskBlobs, lastOutcome>>

OpenReadOnly ==
    /\ cachePhase = "Closed"
    /\ cachePhase' = IF storeHealthy THEN "StoreOpened" ELSE "OpenFailed"
    /\ UNCHANGED <<storeHealthy, archiveScenario, manifestValid, selectedSnap,
                   processedIds, filings, diskBlobs, lastOutcome>>

SelectLatestLiveSnapshot ==
    /\ cachePhase = "StoreOpened"
    /\ LET snap == LatestLiveSnapOf(archiveScenario)
       IN /\ selectedSnap' = snap
          /\ cachePhase' = IF snap = "None" THEN "Ready" ELSE "SnapshotSelected"
    /\ UNCHANGED <<storeHealthy, archiveScenario, manifestValid,
                   processedIds, filings, diskBlobs, lastOutcome>>

VerifyManifest ==
    /\ cachePhase = "SnapshotSelected"
    /\ selectedSnap /= "None"
    /\ LET row == SelectedRow(archiveScenario, selectedSnap)
       IN cachePhase' =
            IF manifestValid /\ row.manifestMode = "live"
            THEN "Indexing"
            ELSE "OpenFailed"
    /\ UNCHANGED <<storeHealthy, archiveScenario, manifestValid, selectedSnap,
                   processedIds, filings, diskBlobs, lastOutcome>>

\* BUGGY: Keys cache entries only by source URL (r.source), collapsing all
\* (source, dataset, subject) triples that share the same EDGAR URL into one slot.
IndexReceipt(id) ==
    /\ cachePhase = "Indexing"
    /\ id \in ReceiptIds \ processedIds
    /\ processedIds' = processedIds \cup {id}
    /\ LET r == ReceiptById(id)
           matchingKeys == {k \in KeySpace : k[1] = r.source}
           priorId == filings[ReceiptKey(r)]
       IN filings' =
            IF IsEligibleReceipt(r)
               /\ (priorId = NoReceipt \/ ReceiptById(priorId).retrieved_at < r.retrieved_at)
            THEN [k \in KeySpace |-> IF k \in matchingKeys THEN id ELSE filings[k]]
            ELSE filings
    /\ UNCHANGED <<storeHealthy, archiveScenario, manifestValid, cachePhase,
                   selectedSnap, diskBlobs, lastOutcome>>

FinishIndexing ==
    /\ cachePhase = "Indexing"
    /\ processedIds = ReceiptIds
    /\ cachePhase' = "Ready"
    /\ UNCHANGED <<storeHealthy, archiveScenario, manifestValid, selectedSnap,
                   processedIds, filings, diskBlobs, lastOutcome>>

ActiveBlobHashes ==
    {ReceiptById(filings[k]).hash : k \in {kk \in KeySpace : filings[kk] /= NoReceipt}}

MutateDiskBlob(h, fault) ==
    /\ cachePhase = "Ready"
    /\ h \in ActiveBlobHashes
    /\ fault \in BlobFaults
    /\ diskBlobs[h] = IntactBlob(h)
    /\ diskBlobs' = [diskBlobs EXCEPT ![h] = FaultBlob(h, fault)]
    /\ UNCHANGED <<storeHealthy, archiveScenario, manifestValid, cachePhase,
                   selectedSnap, processedIds, filings, lastOutcome>>

Find(req) ==
    /\ cachePhase = "Ready"
    /\ req \in Requests
    /\ IF req.service /= "Sec"
          \/ req.hasQuery
          \/ req.endpoint \notin ArchiveEndpoints
       THEN lastOutcome' = [ kind |-> "Miss",
                             req |-> req,
                             entryId |-> NoReceipt,
                             retrievedAt |-> 0,
                             readBlob |-> NoBlob ]
       ELSE LET eid == filings[RequestKey(req)]
            IN IF eid = NoReceipt
               THEN lastOutcome' = [ kind |-> "Miss",
                                     req |-> req,
                                     entryId |-> NoReceipt,
                                     retrievedAt |-> 0,
                                     readBlob |-> NoBlob ]
               ELSE LET entry == ReceiptById(eid)
                        blob == diskBlobs[entry.hash]
                    IN IF blob.status /= "Intact"
                          \/ ~blob.hashValid
                          \/ blob.bytes /= entry.bytes
                       THEN lastOutcome' = [ kind |-> "Error",
                                             req |-> req,
                                             entryId |-> eid,
                                             retrievedAt |-> 0,
                                             readBlob |-> blob ]
                       ELSE lastOutcome' = [ kind |-> "Hit",
                                             req |-> req,
                                             entryId |-> eid,
                                             retrievedAt |-> entry.retrieved_at,
                                             readBlob |-> blob ]
    /\ UNCHANGED <<storeHealthy, archiveScenario, manifestValid, cachePhase,
                   selectedSnap, processedIds, filings, diskBlobs>>

TerminalOpenFailed ==
    /\ cachePhase = "OpenFailed"
    /\ UNCHANGED vars

Next ==
    \/ CorruptManifestOnDisk
    \/ OpenReadOnly
    \/ SelectLatestLiveSnapshot
    \/ VerifyManifest
    \/ \E id \in ReceiptIds : IndexReceipt(id)
    \/ FinishIndexing
    \/ \E h \in ActiveBlobHashes, fault \in BlobFaults : MutateDiskBlob(h, fault)
    \/ \E req \in Requests : Find(req)
    \/ TerminalOpenFailed

Spec == Init /\ [][Next]_vars

OpenProgress ==
    \/ OpenReadOnly
    \/ SelectLatestLiveSnapshot
    \/ VerifyManifest
    \/ \E id \in ReceiptIds : IndexReceipt(id)
    \/ FinishIndexing

LiveSpec == Spec /\ WF_vars(OpenProgress)

TypeOK ==
    /\ storeHealthy \in BOOLEAN
    /\ archiveScenario \in ArchiveScenarios
    /\ manifestValid \in BOOLEAN
    /\ cachePhase \in Phases
    /\ selectedSnap \in SnapIds
    /\ processedIds \subseteq ReceiptIds
    /\ filings \in [KeySpace -> EntryIds]
    /\ DOMAIN diskBlobs = TrackedHashes
    /\ \A h \in TrackedHashes : diskBlobs[h] \in PossibleBlobs(h)
    /\ lastOutcome \in OutcomeSet

ClosedAndFailedHaveEmptyIndex ==
    /\ cachePhase \in {"Closed", "StoreOpened", "SnapshotSelected", "OpenFailed"} =>
           /\ filings = EmptyFilings
           /\ lastOutcome = EmptyOutcome
    /\ (cachePhase = "Ready" /\ selectedSnap = "None") =>
           /\ filings = EmptyFilings
           /\ lastOutcome.kind /= "Hit"

CorruptManifestNeverReady ==
    (selectedSnap /= "None" /\ ~manifestValid) =>
        cachePhase \notin {"Indexing", "Ready"}

OnlyLiveSnapshotsSelected ==
    /\ selectedSnap /= "None" =>
           \E r \in ArchiveRows(archiveScenario) :
               /\ r.id = selectedSnap
               /\ r.sqlMode = "live"
               /\ \A o \in ArchiveRows(archiveScenario) :
                      o.sqlMode = "live" => SnapPrecedes(r, o)
    /\ (cachePhase \in {"Indexing", "Ready"} /\ selectedSnap /= "None") =>
           SelectedRow(archiveScenario, selectedSnap).manifestMode = "live"

OnlyEligiblePrimaryFilingsIndexed ==
    \A k \in KeySpace :
        filings[k] /= NoReceipt =>
            LET r == ReceiptById(filings[k])
            IN /\ r.bytes > 0
               /\ IsPrimaryFiling(r.dataset, r.source)
               /\ HasSuccessfulAttempt(r)

CompositeKeyIsolation ==
    /\ \A k \in KeySpace :
          filings[k] /= NoReceipt => ReceiptKey(ReceiptById(filings[k])) = k
    /\ (cachePhase = "Ready" /\ selectedSnap /= "None") =>
          \A k \in KeySpace :
              (filings[k] /= NoReceipt) <=>
                  (\E id \in ReceiptIds :
                      IsEligibleReceipt(ReceiptById(id)) /\ ReceiptKey(ReceiptById(id)) = k)

IndexCompleteAndLatestWinsWhenReady ==
    (cachePhase = "Ready" /\ selectedSnap /= "None") =>
        \A k \in KeySpace :
            filings[k] /= NoReceipt =>
                \A id \in ReceiptIds :
                    LET r == ReceiptById(id)
                    IN (IsEligibleReceipt(r) /\ ReceiptKey(r) = k) =>
                        ReceiptById(filings[k]).retrieved_at >= r.retrieved_at

HitAlwaysVerifiedOnDisk ==
    lastOutcome.kind = "Hit" =>
        /\ cachePhase = "Ready"
        /\ lastOutcome.req \in Requests
        /\ lastOutcome.req.service = "Sec"
        /\ ~lastOutcome.req.hasQuery
        /\ lastOutcome.req.endpoint \in ArchiveEndpoints
        /\ lastOutcome.req.dataset \in PrimaryDatasets
        /\ lastOutcome.entryId /= NoReceipt
        /\ lastOutcome.entryId = filings[RequestKey(lastOutcome.req)]
        /\ LET entry == ReceiptById(lastOutcome.entryId)
           IN /\ ReceiptKey(entry) = RequestKey(lastOutcome.req)
              /\ lastOutcome.retrievedAt = entry.retrieved_at
              /\ lastOutcome.readBlob \in AllPossibleBlobs
              /\ lastOutcome.readBlob.status = "Intact"
              /\ lastOutcome.readBlob.hashValid = TRUE
              /\ lastOutcome.readBlob.bytes = entry.bytes

MissNeverSwallowsIndexedEntry ==
    lastOutcome.kind = "Miss" =>
        /\ lastOutcome.req \in Requests
        /\ IF lastOutcome.req.service /= "Sec"
              \/ lastOutcome.req.hasQuery
              \/ lastOutcome.req.endpoint \notin ArchiveEndpoints
           THEN TRUE
           ELSE filings[RequestKey(lastOutcome.req)] = NoReceipt

ErrorRequiresTamperedOrMissingBlob ==
    lastOutcome.kind = "Error" =>
        /\ lastOutcome.req \in Requests
        /\ lastOutcome.req.service = "Sec"
        /\ ~lastOutcome.req.hasQuery
        /\ lastOutcome.req.endpoint \in ArchiveEndpoints
        /\ filings[RequestKey(lastOutcome.req)] /= NoReceipt
        /\ lastOutcome.entryId = filings[RequestKey(lastOutcome.req)]
        /\ lastOutcome.retrievedAt = 0
        /\ lastOutcome.readBlob \in AllPossibleBlobs
        /\ \/ lastOutcome.readBlob.status /= "Intact"
           \/ ~lastOutcome.readBlob.hashValid
           \/ lastOutcome.readBlob.bytes /= ReceiptById(filings[RequestKey(lastOutcome.req)]).bytes

FilingsImmutableOnceReady ==
    [][cachePhase = "Ready" => (cachePhase' = "Ready" /\ filings' = filings)]_vars

OpenFailedIsTerminal ==
    [][cachePhase = "OpenFailed" => UNCHANGED vars]_vars

OpenEventuallyResolves ==
    <>(cachePhase \in {"Ready", "OpenFailed"})

====
