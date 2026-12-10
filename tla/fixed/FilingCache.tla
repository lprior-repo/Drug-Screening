---- MODULE FilingCache ----
EXTENDS Naturals, Sequences

\* Fixed SEC Primary Filing Cache State Machine & Security/Integrity Contract
\*
\* Models the exact lifecycle, eligibility rules, composite-key isolation,
\* latest-retrieved_at precedence, and fail-closed on-disk tamper detection of
\* FilingCache across Store::open_read_only, Store::latest_live_snapshot,
\* Store::verify_manifest, FilingCache::index, FilingCache::find, and
\* store::read_archived_payload.
\*
\* ============================================================================
\* Refinement Map to Rust Implementation
\* ============================================================================
\*
\*   Variables -> Rust Types, Persistent State, & Runtime Fields:
\*     storeHealthy      -> on-disk archive validity checked by Store::open_read_only
\*                          (src/store.rs:542-557: require_directory root/payloads/manifests,
\*                           validate_read_only_header lines 2691-2705,
\*                           validate_database_version lines 2677-2683)
\*     archiveScenario   -> contents of SQLite `snapshots` table (src/store.rs:49-57):
\*                          "Empty", "FixtureOnly", "MultiLiveAndFixture", or "FixtureSqlModeTampered"
\*                          (modeled via explicit ArchiveRows with id, sqlMode, manifestMode, capturedAt)
\*     manifestValid     -> integrity & canonicality of manifests/<id> and SQLite
\*                          projection rows checked by Store::verify_manifest
\*                          (src/store.rs:846-868: ContentHash::parse, read_index,
\*                           read_object, sha256 check lines 850-852, validate_bounds,
\*                           canonicalize, validate_snapshot, encode_manifest equality
\*                           lines 857-859, index.check line 860, projection indices
\*                           lines 861-866; explicitly does NOT read raw payloads)
\*     cachePhase        -> lifecycle phase of FilingCache::open (src/sources/filing_cache.rs:19-29)
\*                          and immutable post-open Arc<FilingCache> (src/sources/transport.rs:197-208,638)
\*     selectedSnap      -> Option<String> returned by Store::latest_live_snapshot
\*                          (src/store.rs:918-926: WHERE mode = 'live' ORDER BY captured_at DESC, id ASC LIMIT 1)
\*     processedIds      -> fold progress over snapshot.payloads.into_iter() in FilingCache::index
\*                          (src/sources/filing_cache.rs:45-75; modeled over arbitrary orderings)
\*     filings           -> FilingCache.filings: BTreeMap<(String, Dataset, Option<String>), PayloadRef>
\*                          (src/sources/filing_cache.rs:15, 31-76; 0 = absent, 1..10 = ReceiptById(id))
\*     diskBlobs         -> on-disk content-addressed payload files archive/payloads/<hash>
\*                          read by read_archived_payload -> read_object -> read_regular_file
\*                          (src/store.rs:2707-2739, require_directory/require_file lines 2542-2560)
\*     lastOutcome       -> Result<Option<Received>> returned by FilingCache::find
\*                          (src/sources/filing_cache.rs:78-103) and consumed by
\*                          LiveProvider::fetch (src/sources/transport.rs:718-722) and
\*                          Collector::fetch_inner (src/sources/collect.rs:75-91)
\*
\*   Actions -> Direct Rust Functions & Environment Faults:
\*     OpenReadOnly             -> Store::open_read_only(archive)
\*                                 (src/sources/filing_cache.rs:20, src/store.rs:542-557)
\*     SelectLatestLiveSnapshot -> Store::latest_live_snapshot()
\*                                 (src/sources/filing_cache.rs:21-24, src/store.rs:918-926)
\*                                 None -> empty BTreeMap::new() -> Ready;
\*                                 Some(id) -> SnapshotSelected
\*     VerifyManifest           -> Store::verify_manifest(&id)
\*                                 (src/sources/filing_cache.rs:22, src/store.rs:846-868)
\*                                 Err(_) -> OpenFailed (fails closed); Ok(snap) -> Indexing
\*     IndexReceipt(id)         -> one receipt iteration of FilingCache::index
\*                                 (src/sources/filing_cache.rs:31-76, is_primary_filing lines 106-114)
\*                                 enforces AttemptState::Success, bytes != 0, is_primary_filing,
\*                                 composite key (source, dataset, subject), latest retrieved_at wins
\*     FinishIndexing           -> completion of FilingCache::open returning Ok(FilingCache)
\*                                 attached via Provider::use_filing_cache
\*                                 (src/sources/filing_cache.rs:25-28, src/sources/transport.rs:197-201,
\*                                  src/sources/free.rs:42-44, src/sources.rs:225-226)
\*     Find(req)                -> FilingCache::find(&self, request)
\*                                 (src/sources/filing_cache.rs:78-103):
\*                                 guards (lines 79-84: Service::Sec, query.is_empty, Archives/edgar/data/),
\*                                 composite key lookup (lines 85-92, Request::source transport.rs:58-80),
\*                                 read_archived_payload SHA-256 check (line 93, store.rs:2727-2739),
\*                                 exact byte-length check (lines 94-98),
\*                                 Delivery::Cached with original retrieved_at (lines 99-102,
\*                                  transport.rs:718-722, collect.rs:80-90)
\*     CorruptManifestOnDisk    -> [Environment Fault] external corruption/tampering of manifest
\*                                 file or SQLite index row prior to verify_manifest
\*     MutateDiskBlob(h, fault) -> [Environment Fault] external corruption (hash mismatch),
\*                                 truncation, length discrepancy, or deletion/symlink replacement
\*                                 of archive/payloads/<h> after open (since verify_manifest
\*                                 intentionally omits raw payload reads)
\*     TerminalOpenFailed       -> terminal fail-closed stutter after FilingCache::open returns Err
\*
\*   Bounds & Abstractions:
\*     - Two distinct issuer CIKs (CikA, CikB) plus NoneSubject ("None" for Option::None)
\*       witness cross-subject isolation and duplicate-key resolution.
\*     - All four primary filing Dataset variants plus two mutable SEC Dataset variants
\*       (SecCompanyFacts, SecSubmissions) are modeled explicitly.
\*     - Receipt fold explores all 2^10 subset schedules, proving order-independence across
\*       distinct parsed RFC 3339 retrieved_at instants (src/sources/filing_cache.rs:69
\*       parses RFC 3339 via parse_rfc3339 and uses strict `<`, so equal-instant ties for
\*       the same key keep first-in-compare_payload order).
\*     - Disk blob faults explore all combinations over active indexed hashes once Ready
\*       (commutes with open/index because verify_manifest never reads payloads/).
\*     - No symmetry reduction is used; liveness is checked on the exact unreduced graph.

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

\* Mirrors is_primary_filing(dataset, source) at src/sources/filing_cache.rs:106-114.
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

\* Explicit SQLite `snapshots` table rows (src/store.rs:49-57, 860, 918-926).
\* idRank models lexicographical `id ASC` tie-breaking when `captured_at` is equal
\* (e.g. "SnapLiveLatest" < "SnapLiveOld" -> idRank 1 < 2).
\* FixtureSqlModeTampered models tampering SQLite `mode` to 'live' on a fixture snapshot;
\* latest_live_snapshot selects it, then verify_manifest (index.check) fails closed.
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

\* Mirrors Store::latest_live_snapshot (src/store.rs:918-926):
\* WHERE mode = 'live' ORDER BY captured_at DESC, id ASC LIMIT 1.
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

\* Representative receipt set inside SnapLiveLatest covering every index branch:
\*   1: eligible primary filing, older timestamp (t = 1)
\*   2: same composite key as 1, newer timestamp (t = MaxRetrievedAt) -> must win
\*   3: same URL & subject as 2, different dataset (Proxy) -> must stay distinct
\*   4: same URL & dataset as 2, different subject (CikB) -> must stay distinct
\*   5: primary filing with bytes = 0 and Success attempt -> must be excluded
\*   6: SAME key as 1 & 2, newer timestamp (MaxRetrievedAt + 1), distinct hash "h6",
\*      but AttemptState::Failed -> proves HasSuccessfulAttempt MUST match payload_hash
\*   7: mutable SecCompanyFacts on api/xbrl/companyfacts -> must be excluded
\*   8: eligible AnnualReportAmendment with Option::None subject -> must stay isolated
\*   9: primary dataset on non-archive SEC URL -> must be excluded
\*  10: mutable SecSubmissions on archive SEC URL -> must be excluded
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

\* Attempts in SnapLiveLatest: receipt 6 has AttemptState::Failed; all others have Success;
\* plus an extra NotConfigured attempt with no payload_hash (store.rs:1475-1488).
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

\* Exact eligibility predicate from FilingCache::index (src/sources/filing_cache.rs:32-58).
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

\* Exhaustive representative request catalog covering every guard and lookup branch.
Requests == {
    \* Eligible primary filing hits (shared URL across dataset & subject)
    [service |-> "Sec", hasQuery |-> FALSE, endpoint |-> EpShared, dataset |-> "AnnualReport",          subject |-> CikA],
    [service |-> "Sec", hasQuery |-> FALSE, endpoint |-> EpShared, dataset |-> "Proxy",                 subject |-> CikA],
    [service |-> "Sec", hasQuery |-> FALSE, endpoint |-> EpShared, dataset |-> "AnnualReport",          subject |-> CikB],
    \* Rejected by FilingCache::find pre-guards (lines 79-84)
    [service |-> "Fmp", hasQuery |-> FALSE, endpoint |-> EpShared, dataset |-> "AnnualReport",          subject |-> CikA],
    [service |-> "Sec", hasQuery |-> TRUE,  endpoint |-> EpShared, dataset |-> "AnnualReport",          subject |-> CikA],
    [service |-> "Sec", hasQuery |-> FALSE, endpoint |-> EpFacts,  dataset |-> "SecCompanyFacts",       subject |-> CikA],
    [service |-> "Sec", hasQuery |-> FALSE, endpoint |-> EpSubs,   dataset |-> "SecSubmissions",        subject |-> CikA],
    [service |-> "Sec", hasQuery |-> FALSE, endpoint |-> EpSubs,   dataset |-> "AnnualReport",          subject |-> CikA],
    \* Excluded by FilingCache::index eligibility or absent from snapshot
    [service |-> "Sec", hasQuery |-> FALSE, endpoint |-> EpShared, dataset |-> "SecCompanyFacts",       subject |-> CikA],
    [service |-> "Sec", hasQuery |-> FALSE, endpoint |-> EpShared, dataset |-> "QuarterlyReport",       subject |-> CikA],
    [service |-> "Sec", hasQuery |-> FALSE, endpoint |-> EpShared, dataset |-> "AnnualReportAmendment", subject |-> CikA],
    [service |-> "Sec", hasQuery |-> FALSE, endpoint |-> EpShared, dataset |-> "Proxy",                 subject |-> CikB],
    \* Option::None subject isolation & eligible AnnualReportAmendment hit probe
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

\* --- Environment fault prior to verify_manifest ---

CorruptManifestOnDisk ==
    /\ cachePhase \in {"Closed", "StoreOpened", "SnapshotSelected"}
    /\ manifestValid = TRUE
    /\ manifestValid' = FALSE
    /\ UNCHANGED <<storeHealthy, archiveScenario, cachePhase, selectedSnap,
                   processedIds, filings, diskBlobs, lastOutcome>>

\* --- FilingCache::open lifecycle (src/sources/filing_cache.rs:19-29) ---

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

\* --- FilingCache::index fold (src/sources/filing_cache.rs:31-76) ---

IndexReceipt(id) ==
    /\ cachePhase = "Indexing"
    /\ id \in ReceiptIds \ processedIds
    /\ processedIds' = processedIds \cup {id}
    /\ LET r == ReceiptById(id)
           k == ReceiptKey(r)
           priorId == filings[k]
       IN filings' =
            IF IsEligibleReceipt(r)
               /\ (priorId = NoReceipt \/ ReceiptById(priorId).retrieved_at < r.retrieved_at)
            THEN [filings EXCEPT ![k] = id]
            ELSE filings
    /\ UNCHANGED <<storeHealthy, archiveScenario, manifestValid, cachePhase,
                   selectedSnap, diskBlobs, lastOutcome>>

FinishIndexing ==
    /\ cachePhase = "Indexing"
    /\ processedIds = ReceiptIds
    /\ cachePhase' = "Ready"
    /\ UNCHANGED <<storeHealthy, archiveScenario, manifestValid, selectedSnap,
                   processedIds, filings, diskBlobs, lastOutcome>>

\* --- Post-open adversarial on-disk blob mutations ---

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

\* --- FilingCache::find(request) (src/sources/filing_cache.rs:78-103) ---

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

\* Explicit terminal stutter when FilingCache::open failed closed.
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

\* ============================================================================
\* Safety Invariants
\* ============================================================================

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

\* ============================================================================
\* Temporal Properties
\* ============================================================================

FilingsImmutableOnceReady ==
    [][cachePhase = "Ready" => (cachePhase' = "Ready" /\ filings' = filings)]_vars

OpenFailedIsTerminal ==
    [][cachePhase = "OpenFailed" => UNCHANGED vars]_vars

OpenEventuallyResolves ==
    <>(cachePhase \in {"Ready", "OpenFailed"})

====
