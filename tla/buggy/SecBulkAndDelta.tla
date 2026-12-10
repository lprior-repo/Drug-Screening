---- MODULE SecBulkAndDelta ----
EXTENDS Naturals

\* Buggy SEC Bulk Archive & Daily Index Delta Synchronization:
\* RefreshDelta8K(c) mistakenly clears ALL pending triggers for CIK c (both "8K" and "Annual")
\* while only calling upsert_submissions_json without upsert_companyfacts_json.
\* As a result, AdvanceFactsWatermarkAfterDelta advances factsWatermark even though
\* companyfacts for that CIK were never refreshed, violating FactsWatermarkImpliesFactsComplete.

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

\* BUG: clears ALL pending triggers for c (dropping "Annual" too!) while only updating dbSubsDay
RefreshDelta8K(c) ==
    /\ subZipPhase /= "Streaming"
    /\ factsZipPhase /= "Streaming"
    /\ "8K" \in deltaPending[c]
    /\ deltaPending' = [deltaPending EXCEPT ![c] = {}]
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
