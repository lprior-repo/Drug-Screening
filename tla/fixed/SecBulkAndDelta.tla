---- MODULE SecBulkAndDelta ----
EXTENDS Naturals

\* Fixed SEC Bulk Archive Streaming & Daily Index Delta Synchronization
\*
\* Refinement Map to Rust (src/sources/sec_bulk.rs):
\*   Variables -> Persistent SQLite & Runtime State:
\*     Ciks              -> normalized 10-digit SEC CIK keys (normalize_cik, line 1787)
\*     day               -> logical ingestion calendar date (as_of / index_date)
\*     subWatermark      -> sec_bulk_watermarks.last_date for BulkFeed::Submissions
\*                          (schema lines 66-69, BulkFeed lines 90-103, set_watermark lines 814-841)
\*     factsWatermark    -> sec_bulk_watermarks.last_date for BulkFeed::CompanyFacts
\*                          (independent primary key in sec_bulk_watermarks)
\*     subZipPhase       -> streaming lifecycle of SecBulkStore::ingest_submissions_zip (lines 626-658)
\*                          and BatchTx (lines 548-594)
\*     subZipTargetDay   -> as_of date of active/aborted submissions.zip ingestion
\*     subZipSeen        -> CIK members already yielded by stream_zip_members_with_limit
\*                          (lines 224-262; CRC-32 validation & on_member callback at lines 250-256)
\*     subZipStaged      -> uncommitted CIK rows buffered in active BatchTx (ops < BULK_TX_BATCH_SIZE = 50)
\*     factsZipPhase     -> streaming lifecycle of SecBulkStore::ingest_companyfacts_zip (lines 660-686)
\*     factsZipTargetDay -> last_date derived from updated_at of active/aborted companyfacts.zip
\*     factsZipSeen      -> CIK members already committed by ingest_companyfacts_member (lines 929-947)
\*     dbSubsDay[c]      -> latest committed filing date for CIK c in sec_bulk_filings (lines 74-80)
\*     dbFactsDay[c]     -> latest committed fact date for CIK c in sec_bulk_facts (lines 81-88)
\*     deltaPending[c]   -> accumulated DeltaTrigger set per CIK across DailyDelta.affected_ciks
\*                          ("Annual" -> Annual | Quarterly | CorporateEventForm10,
\*                           "8K"     -> PossibleNonReliance8K; lines 192-204, 1756-1765)
\*     deltaDay          -> latest DailyDelta.index_date processed by parse_daily_index
\*     subsRequired[c]   -> latest index_date requiring submissions refresh for CIK c (0 if none)
\*     factsRequired[c]  -> latest index_date requiring companyfacts refresh for CIK c (0 if none)
\*
\*   Actions -> Direct SecBulkStore / Module Functions vs Daily-Delta Coordination Contract:
\*     [Direct src/sources/sec_bulk.rs Methods]
\*     StartSubsZip              -> SecBulkStore::ingest_submissions_zip entry (lines 626-648)
\*     StreamValidSubsMember(c)  -> stream_zip_members -> ingest_submissions_member (lines 908-927)
\*                                  stages rows in BatchTx
\*     FlushSubsBatch            -> BatchTx::record_op COMMIT at BULK_TX_BATCH_SIZE = 50 (lines 51, 571-579)
\*                                  commits prefix batch mid-stream while archive continues
\*     StreamCorruptSubsMember   -> CRC-32 / size-limit / JSON error in stream_zip_members ->
\*                                  BatchTx::finish(Err(_)) issues SQLite ROLLBACK on subZipStaged only;
\*                                  previously flushed prefix rows stay committed, subWatermark unchanged
\*     CommitSubsZip             -> BatchTx::finish(Ok(())) commits trailing batch and calls
\*                                  SecBulkStore::set_watermark(BulkFeed::Submissions) unconditionally
\*                                  (lines 649-656; full archive covers all CIKs through subZipTargetDay)
\*     StartFactsZip             -> SecBulkStore::ingest_companyfacts_zip entry (lines 660-677)
\*     StreamValidFactsMember(c) -> ingest_companyfacts_member per-CIK Immediate tx commit (lines 929-947)
\*     StreamCorruptFactsMember  -> CRC-32 / size-limit / JSON error aborts stream_zip_members_with_limit;
\*                                  already-committed per-CIK rows stay valid, factsWatermark unchanged
\*     CommitFactsZip            -> stream_zip_members_with_limit Ok(_) calls
\*                                  SecBulkStore::set_watermark(BulkFeed::CompanyFacts) unconditionally
\*                                  (lines 675-684; full archive covers all CIKs through factsZipTargetDay)
\*     ParseDailyIndex(da, d8)   -> parse_daily_index (lines 1667-1723, since_date = watermark;
\*                                  requires baseline bulk watermark > 0)
\*                                  unions new triggers into deltaPending[c] across multi-day backlogs
\*     RefreshDeltaAnnual(c)     -> SecBulkStore::upsert_submissions_json + upsert_companyfacts_json
\*                                  (lines 688-725); clears only "Annual" from deltaPending[c]
\*     RefreshDelta8K(c)         -> SecBulkStore::upsert_submissions_json (lines 688-708);
\*                                  clears only "8K" from deltaPending[c] (never clears "Annual")
\*
\*     [Daily-Delta Coordination Contract Across SecBulkStore Calls]
\*     (SecBulkStore itself has no deltaPending SQLite table; these model the caller contract.)
\*     AdvanceSubWatermarkAfterDelta   -> caller invokes set_watermark(BulkFeed::Submissions, deltaDay)
\*                                        only after baseline bulk completed (subWatermark > 0),
\*                                        no CorruptAbort is active (subZipPhase = "Idle"), and all
\*                                        deltaPending triggers are cleared
\*     AdvanceFactsWatermarkAfterDelta -> caller invokes set_watermark(BulkFeed::CompanyFacts, deltaDay)
\*                                        only after baseline bulk completed (factsWatermark > 0),
\*                                        no CorruptAbort is active (factsZipPhase = "Idle"), and all
\*                                        "Annual" triggers are cleared
\*     AdvanceDay                      -> logical calendar advance (preserves CorruptAbort until a
\*                                        fresh full bulk archive succeeds; allowed with delta backlog)
\*     StutterAtEnd                    -> terminal idle stutter at MaxDay once backlog is drained

CONSTANTS Ciks, MaxDay

ASSUME MaxDay \in Nat /\ MaxDay >= 2 /\ Ciks /= {}

VARIABLES
    day,
    subWatermark,
    factsWatermark,
    subZipPhase,
    subZipTargetDay,
    subZipSeen,
    subZipStaged,
    factsZipPhase,
    factsZipTargetDay,
    factsZipSeen,
    dbSubsDay,
    dbFactsDay,
    deltaPending,
    deltaDay,
    subsRequired,
    factsRequired

vars == <<
    day, subWatermark, factsWatermark,
    subZipPhase, subZipTargetDay, subZipSeen, subZipStaged,
    factsZipPhase, factsZipTargetDay, factsZipSeen,
    dbSubsDay, dbFactsDay, deltaPending, deltaDay,
    subsRequired, factsRequired
>>

Init ==
    /\ day = 1
    /\ subWatermark = 0
    /\ factsWatermark = 0
    /\ subZipPhase = "Idle"
    /\ subZipTargetDay = 0
    /\ subZipSeen = {}
    /\ subZipStaged = {}
    /\ factsZipPhase = "Idle"
    /\ factsZipTargetDay = 0
    /\ factsZipSeen = {}
    /\ dbSubsDay = [c \in Ciks |-> 0]
    /\ dbFactsDay = [c \in Ciks |-> 0]
    /\ deltaPending = [c \in Ciks |-> {}]
    /\ deltaDay = 0
    /\ subsRequired = [c \in Ciks |-> 0]
    /\ factsRequired = [c \in Ciks |-> 0]

\* --- Submissions bulk ZIP (BatchTx with mid-stream flushes) ---

StartSubsZip ==
    /\ subZipPhase /= "Streaming"
    /\ factsZipPhase /= "Streaming"
    /\ day > subWatermark
    /\ subZipPhase' = "Streaming"
    /\ subZipTargetDay' = day
    /\ subZipSeen' = {}
    /\ subZipStaged' = {}
    /\ UNCHANGED <<day, subWatermark, factsWatermark,
                   factsZipPhase, factsZipTargetDay, factsZipSeen,
                   dbSubsDay, dbFactsDay, deltaPending, deltaDay,
                   subsRequired, factsRequired>>

StreamValidSubsMember(c) ==
    /\ subZipPhase = "Streaming"
    /\ c \notin subZipSeen
    /\ subZipSeen' = subZipSeen \cup {c}
    /\ subZipStaged' = subZipStaged \cup {c}
    /\ UNCHANGED <<day, subWatermark, factsWatermark,
                   subZipPhase, subZipTargetDay,
                   factsZipPhase, factsZipTargetDay, factsZipSeen,
                   dbSubsDay, dbFactsDay, deltaPending, deltaDay,
                   subsRequired, factsRequired>>

\* Models BatchTx::record_op COMMIT when ops >= BULK_TX_BATCH_SIZE mid-stream
FlushSubsBatch ==
    /\ subZipPhase = "Streaming"
    /\ subZipStaged /= {}
    /\ subZipSeen /= Ciks
    /\ dbSubsDay' =
         [c \in Ciks |->
            IF c \in subZipStaged /\ dbSubsDay[c] < subZipTargetDay
            THEN subZipTargetDay
            ELSE dbSubsDay[c]]
    /\ subZipStaged' = {}
    /\ UNCHANGED <<day, subWatermark, factsWatermark,
                   subZipPhase, subZipTargetDay, subZipSeen,
                   factsZipPhase, factsZipTargetDay, factsZipSeen,
                   dbFactsDay, deltaPending, deltaDay,
                   subsRequired, factsRequired>>

\* Corrupt member aborts stream; BatchTx::finish(Err(_)) rolls back uncommitted subZipStaged
\* while previously flushed prefix rows stay committed and subWatermark does not advance.
StreamCorruptSubsMember ==
    /\ subZipPhase = "Streaming"
    /\ subZipPhase' = "CorruptAbort"
    /\ subZipSeen' = {}
    /\ subZipStaged' = {}
    /\ UNCHANGED <<day, subWatermark, factsWatermark, subZipTargetDay,
                   factsZipPhase, factsZipTargetDay, factsZipSeen,
                   dbSubsDay, dbFactsDay, deltaPending, deltaDay,
                   subsRequired, factsRequired>>

CommitSubsZip ==
    /\ subZipPhase = "Streaming"
    /\ subZipSeen = Ciks
    /\ dbSubsDay' =
         [c \in Ciks |->
            IF c \in subZipStaged /\ dbSubsDay[c] < subZipTargetDay
            THEN subZipTargetDay
            ELSE dbSubsDay[c]]
    /\ subZipPhase' = "Idle"
    /\ subZipTargetDay' = 0
    /\ subZipSeen' = {}
    /\ subZipStaged' = {}
    /\ subWatermark' =
         IF subWatermark < subZipTargetDay
         THEN subZipTargetDay
         ELSE subWatermark
    /\ UNCHANGED <<day, factsWatermark,
                   factsZipPhase, factsZipTargetDay, factsZipSeen,
                   dbFactsDay, deltaPending, deltaDay,
                   subsRequired, factsRequired>>

\* --- CompanyFacts bulk ZIP (per-CIK Immediate tx commit) ---

StartFactsZip ==
    /\ factsZipPhase /= "Streaming"
    /\ subZipPhase /= "Streaming"
    /\ day > factsWatermark
    /\ factsZipPhase' = "Streaming"
    /\ factsZipTargetDay' = day
    /\ factsZipSeen' = {}
    /\ UNCHANGED <<day, subWatermark, factsWatermark,
                   subZipPhase, subZipTargetDay, subZipSeen, subZipStaged,
                   dbSubsDay, dbFactsDay, deltaPending, deltaDay,
                   subsRequired, factsRequired>>

StreamValidFactsMember(c) ==
    /\ factsZipPhase = "Streaming"
    /\ c \notin factsZipSeen
    /\ factsZipSeen' = factsZipSeen \cup {c}
    /\ dbFactsDay' =
         [dbFactsDay EXCEPT ![c] =
            IF @ < factsZipTargetDay THEN factsZipTargetDay ELSE @]
    /\ UNCHANGED <<day, subWatermark, factsWatermark,
                   subZipPhase, subZipTargetDay, subZipSeen, subZipStaged,
                   factsZipPhase, factsZipTargetDay,
                   dbSubsDay, deltaPending, deltaDay,
                   subsRequired, factsRequired>>

StreamCorruptFactsMember ==
    /\ factsZipPhase = "Streaming"
    /\ factsZipPhase' = "CorruptAbort"
    /\ factsZipSeen' = {}
    /\ UNCHANGED <<day, subWatermark, factsWatermark,
                   subZipPhase, subZipTargetDay, subZipSeen, subZipStaged,
                   factsZipTargetDay,
                   dbSubsDay, dbFactsDay, deltaPending, deltaDay,
                   subsRequired, factsRequired>>

CommitFactsZip ==
    /\ factsZipPhase = "Streaming"
    /\ factsZipSeen = Ciks
    /\ factsZipPhase' = "Idle"
    /\ factsZipTargetDay' = 0
    /\ factsZipSeen' = {}
    /\ factsWatermark' =
         IF factsWatermark < factsZipTargetDay
         THEN factsZipTargetDay
         ELSE factsWatermark
    /\ UNCHANGED <<day, subWatermark,
                   subZipPhase, subZipTargetDay, subZipSeen, subZipStaged,
                   dbSubsDay, dbFactsDay, deltaPending, deltaDay,
                   subsRequired, factsRequired>>

\* --- Daily Index & Multi-Day Delta Refresh ---

ParseDailyIndex(dirtyAnnual, dirty8k) ==
    /\ subZipPhase /= "Streaming"
    /\ factsZipPhase /= "Streaming"
    /\ (subWatermark > 0 \/ factsWatermark > 0)
    /\ (day > subWatermark) \/ (day > factsWatermark)
    /\ (day <= subWatermark) => (dirty8k = {})
    /\ deltaDay < day
    /\ deltaDay' = day
    /\ deltaPending' =
         [c \in Ciks |->
            deltaPending[c]
            \cup (IF c \in dirtyAnnual THEN {"Annual"} ELSE {})
            \cup (IF c \in dirty8k THEN {"8K"} ELSE {})]
    /\ subsRequired' =
         [c \in Ciks |->
            IF c \in (dirtyAnnual \cup dirty8k) THEN day ELSE subsRequired[c]]
    /\ factsRequired' =
         [c \in Ciks |->
            IF c \in dirtyAnnual THEN day ELSE factsRequired[c]]
    /\ UNCHANGED <<day, subWatermark, factsWatermark,
                   subZipPhase, subZipTargetDay, subZipSeen, subZipStaged,
                   factsZipPhase, factsZipTargetDay, factsZipSeen,
                   dbSubsDay, dbFactsDay>>

RefreshDeltaAnnual(c) ==
    /\ subZipPhase /= "Streaming"
    /\ factsZipPhase /= "Streaming"
    /\ "Annual" \in deltaPending[c]
    /\ deltaPending' = [deltaPending EXCEPT ![c] = @ \ {"Annual"}]
    /\ dbSubsDay' = [dbSubsDay EXCEPT ![c] = IF @ < deltaDay THEN deltaDay ELSE @]
    /\ dbFactsDay' = [dbFactsDay EXCEPT ![c] = IF @ < deltaDay THEN deltaDay ELSE @]
    /\ UNCHANGED <<day, subWatermark, factsWatermark,
                   subZipPhase, subZipTargetDay, subZipSeen, subZipStaged,
                   factsZipPhase, factsZipTargetDay, factsZipSeen,
                   deltaDay, subsRequired, factsRequired>>

RefreshDelta8K(c) ==
    /\ subZipPhase /= "Streaming"
    /\ factsZipPhase /= "Streaming"
    /\ "8K" \in deltaPending[c]
    /\ deltaPending' = [deltaPending EXCEPT ![c] = @ \ {"8K"}]
    /\ dbSubsDay' = [dbSubsDay EXCEPT ![c] = IF @ < deltaDay THEN deltaDay ELSE @]
    /\ UNCHANGED <<day, subWatermark, factsWatermark,
                   subZipPhase, subZipTargetDay, subZipSeen, subZipStaged,
                   factsZipPhase, factsZipTargetDay, factsZipSeen,
                   dbFactsDay, deltaDay, subsRequired, factsRequired>>

AdvanceSubWatermarkAfterDelta ==
    /\ subZipPhase = "Idle"
    /\ factsZipPhase /= "Streaming"
    /\ subWatermark > 0
    /\ deltaDay > subWatermark
    /\ \A c \in Ciks : deltaPending[c] = {}
    /\ subWatermark' = deltaDay
    /\ UNCHANGED <<day, factsWatermark,
                   subZipPhase, subZipTargetDay, subZipSeen, subZipStaged,
                   factsZipPhase, factsZipTargetDay, factsZipSeen,
                   dbSubsDay, dbFactsDay, deltaPending, deltaDay,
                   subsRequired, factsRequired>>

AdvanceFactsWatermarkAfterDelta ==
    /\ factsZipPhase = "Idle"
    /\ subZipPhase /= "Streaming"
    /\ factsWatermark > 0
    /\ deltaDay > factsWatermark
    /\ \A c \in Ciks : "Annual" \notin deltaPending[c]
    /\ factsWatermark' = deltaDay
    /\ UNCHANGED <<day, subWatermark,
                   subZipPhase, subZipTargetDay, subZipSeen, subZipStaged,
                   factsZipPhase, factsZipTargetDay, factsZipSeen,
                   dbSubsDay, dbFactsDay, deltaPending, deltaDay,
                   subsRequired, factsRequired>>

\* Allowed even while deltaPending is non-empty (multi-day delta backlog);
\* preserves CorruptAbort state until a fresh bulk ZIP completes cleanly.
AdvanceDay ==
    /\ day < MaxDay
    /\ subZipPhase /= "Streaming"
    /\ factsZipPhase /= "Streaming"
    /\ day' = day + 1
    /\ UNCHANGED <<subWatermark, factsWatermark,
                   subZipPhase, subZipTargetDay, subZipSeen, subZipStaged,
                   factsZipPhase, factsZipTargetDay, factsZipSeen,
                   dbSubsDay, dbFactsDay, deltaPending, deltaDay,
                   subsRequired, factsRequired>>

StutterAtEnd ==
    /\ day = MaxDay
    /\ subZipPhase /= "Streaming"
    /\ factsZipPhase /= "Streaming"
    /\ \A c \in Ciks : deltaPending[c] = {}
    /\ UNCHANGED vars

Next ==
    \/ StartSubsZip
    \/ \E c \in Ciks : StreamValidSubsMember(c)
    \/ FlushSubsBatch
    \/ StreamCorruptSubsMember
    \/ CommitSubsZip
    \/ StartFactsZip
    \/ \E c \in Ciks : StreamValidFactsMember(c)
    \/ StreamCorruptFactsMember
    \/ CommitFactsZip
    \/ \E da \in SUBSET Ciks, d8 \in SUBSET Ciks : ParseDailyIndex(da, d8)
    \/ \E c \in Ciks : RefreshDeltaAnnual(c)
    \/ \E c \in Ciks : RefreshDelta8K(c)
    \/ AdvanceSubWatermarkAfterDelta
    \/ AdvanceFactsWatermarkAfterDelta
    \/ AdvanceDay
    \/ StutterAtEnd

Spec == Init /\ [][Next]_vars

SubsStreamStep ==
    \/ \E c \in Ciks : StreamValidSubsMember(c)
    \/ FlushSubsBatch
    \/ StreamCorruptSubsMember
    \/ CommitSubsZip

FactsStreamStep ==
    \/ \E c \in Ciks : StreamValidFactsMember(c)
    \/ StreamCorruptFactsMember
    \/ CommitFactsZip

LiveSpec ==
    /\ Spec
    /\ WF_vars(SubsStreamStep)
    /\ WF_vars(FactsStreamStep)
    /\ \A c \in Ciks : SF_vars(RefreshDeltaAnnual(c))
    /\ \A c \in Ciks : SF_vars(RefreshDelta8K(c))

TypeOK ==
    /\ day \in 1..MaxDay
    /\ subWatermark \in 0..MaxDay
    /\ factsWatermark \in 0..MaxDay
    /\ subZipPhase \in {"Idle", "Streaming", "CorruptAbort"}
    /\ subZipTargetDay \in 0..MaxDay
    /\ subZipSeen \subseteq Ciks
    /\ subZipStaged \subseteq subZipSeen
    /\ factsZipPhase \in {"Idle", "Streaming", "CorruptAbort"}
    /\ factsZipTargetDay \in 0..MaxDay
    /\ factsZipSeen \subseteq Ciks
    /\ dbSubsDay \in [Ciks -> 0..MaxDay]
    /\ dbFactsDay \in [Ciks -> 0..MaxDay]
    /\ deltaPending \in [Ciks -> SUBSET {"Annual", "8K"}]
    /\ deltaDay \in 0..MaxDay
    /\ subsRequired \in [Ciks -> 0..MaxDay]
    /\ factsRequired \in [Ciks -> 0..MaxDay]

DbDaysBoundedByDay ==
    \A c \in Ciks : dbSubsDay[c] <= day /\ dbFactsDay[c] <= day

NoUncommittedSubsOnCorruptAbort ==
    (subZipPhase = "CorruptAbort") => (subZipStaged = {})

SubWatermarkImpliesSubsComplete ==
    subWatermark > 0 =>
        \A c \in Ciks :
            /\ dbSubsDay[c] >= 1
            /\ ((subsRequired[c] > 0 /\ subsRequired[c] <= subWatermark) => (dbSubsDay[c] >= subsRequired[c]))

FactsWatermarkImpliesFactsComplete ==
    factsWatermark > 0 =>
        \A c \in Ciks :
            /\ dbFactsDay[c] >= 1
            /\ ((factsRequired[c] > 0 /\ factsRequired[c] <= factsWatermark) => (dbFactsDay[c] >= factsRequired[c]))

PartialBulkNeverAdvancesWatermark ==
    /\ (subZipPhase = "CorruptAbort") => (subWatermark < subZipTargetDay)
    /\ (factsZipPhase = "CorruptAbort") => (factsWatermark < factsZipTargetDay)

WatermarksMonotonic ==
    [][subWatermark' >= subWatermark /\ factsWatermark' >= factsWatermark]_vars

PendingAnnualEventuallyRefreshed ==
    \A c \in Ciks : ("Annual" \in deltaPending[c]) ~> ("Annual" \notin deltaPending[c])

Pending8KEventuallyRefreshed ==
    \A c \in Ciks : ("8K" \in deltaPending[c]) ~> ("8K" \notin deltaPending[c])
====
