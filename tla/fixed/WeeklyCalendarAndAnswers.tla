---- MODULE WeeklyCalendarAndAnswers ----
EXTENDS Naturals, Integers, Sequences, FiniteSets

\* Weekly Filter 4 calendar provenance, trading-session date math,
\* previous-week diff gating, AI review-answer validation, and
\* annotation-only report rendering.
\*
\* Target Rust sources:
\*   - src/calendar_source.rs (pinned XNYS closure table & session regeneration)
\*   - src/calendar.rs        (last_session_before, price_age)
\*   - src/weekly.rs          (validate_answers, render)
\*   - src/main.rs            (Command::Weekly, run_filter4, attach_answers,
\*                             previous_week, comparable_filter4)
\*
\* Refinement Map to Rust:
\*   Constants -> Rust Constants / Static Data:
\*     CalStart             -> src/calendar_source.rs:16 ("1990-01-01") &
\*                             src/calendar.rs:37 ("1990-01-01")
\*     FirstSession         -> src/calendar.rs:19 ("1990-01-02", first open day
\*                             because 1990-01-01 is closed New Year's Day)
\*     CalEnd               -> src/calendar_source.rs:18 ("2035-12-31") &
\*                             src/calendar.rs:19,37 ("2035-12-31")
\*     PinnedSessionCount   -> src/calendar_source.rs:10 PINNED_XNYS_SESSION_COUNT (11_577;
\*                             scaled to 5 in this 9-day finite window)
\*     AnswersSchemaVersion -> src/weekly.rs:16 ANSWERS_SCHEMA_VERSION (1)
\*     MaxAnswerWords       -> src/weekly.rs:17 MAX_ANSWER_WORDS (120)
\*     MaxSources           -> src/weekly.rs:107 (10 sources per answer)
\*
\*   Variables -> Rust Persistent / Runtime State:
\*     calState             -> outcome of src/calendar_source.rs:13-68
\*                             generate_xnys_sessions() ("Init" | "Verified" | "Rejected")
\*     calCandidate         -> candidate closure table fed to generate_xnys_sessions()
\*                             (models data-sources/xnys-closed-weekdays.txt integrity)
\*     sessions             -> src/calendar.rs:8-13 SESSIONS / sessions()
\*                             (compile-time include_str!("xnys-sessions.txt");
\*                              calendar_source::generate_xnys_sessions verifies that
\*                              embedded file at test time in tests/calendar.rs:18)
\*     queryDate            -> `date` argument to src/calendar.rs:17 last_session_before(date)
\*                             (called from src/main.rs:599-603 Command::Weekly)
\*     resolvedAsOf         -> Ok(as_of) returned by src/calendar.rs:17-31 last_session_before
\*                             (0 when absent/rejected)
\*     priceDate            -> `price_date` argument to src/calendar.rs:34 price_age
\*     priceAsOf            -> `as_of` argument to src/calendar.rs:34 price_age
\*     priceAgeResult       -> Ok(age) returned by src/calendar.rs:34-50 price_age
\*                             (-1 when absent/rejected)
\*     f4Hash               -> model::sha256(&f4_bytes) of published f4.json
\*                             (src/main.rs:2156,2178,2202)
\*     runPolicy            -> active run.policy_hash (varies across policy re-publications)
\*     captureEpoch         -> snapshot.captured_at ordering enforced across re-publications
\*                             for the same as_of (src/main.rs:2143-2151)
\*     prevRun              -> structured previous-week F4Run attributes
\*                             (present, asOf, schemaVer, engineVer, policyHash) checked by
\*                             src/main.rs:1842-1847 comparable_filter4 &
\*                             src/weekly.rs:600-605 render()
\*     diffRendered         -> whether "## Changes since <previous.as_of>" is emitted
\*                             (src/weekly.rs:600-661; uses effective blocker-demoted status)
\*     diffStatus           -> effective statuses emitted into "## Changes since ..."
\*                             (src/weekly.rs:607-645; never influenced by AI answers)
\*     blockingItems        -> review_items with blocking == true
\*                             (src/weekly.rs:315-325)
\*     attachedAnswers      -> per-ReviewItem validated ReviewAnswer records attached from
\*                             review-answers.json (verdict, words, bytesOk, cleanText,
\*                             srcCount, srcClean; src/weekly.rs:63-117, 555-568)
\*     attachedMeta         -> validated ReviewAnswers envelope metadata
\*                             (schema_version, f4_sha256, withinMax, knownOnly, noDup;
\*                              src/weekly.rs:54-59, 63-90)
\*     renderedPasses       -> `passes` vector in src/weekly.rs:319-325
\*                             (item.status == Pass && !blockers.contains_key(ticker))
\*     effectiveStatus      -> coverage status rendered in src/weekly.rs:705-719
\*                             (demotes blocked Pass -> ReviewRequired; never uses answers)
\*     lastOutcome          -> last validation/publication outcome for trace clarity
\*     stage                -> end-to-end lifecycle phase
\*
\*   Actions -> Rust Functions:
\*     VerifyCalendarSource    -> src/calendar_source.rs:13-68 generate_xnys_sessions()
\*     CheckPriceAge           -> src/calendar.rs:34-50 price_age(price_date, as_of)
\*     ResolveWeeklyAsOf       -> src/calendar.rs:17-31 last_session_before(date)
\*                                invoked by src/main.rs:593-605 Command::Weekly
\*     PublishWeeklyRun        -> src/main.rs:2085-2193 run_filter4() &
\*                                src/weekly.rs:289-747 render()
\*     AttachAnswers           -> src/main.rs:2195-2226 attach_answers() ->
\*                                src/weekly.rs:63-117 validate_answers() &
\*                                src/weekly.rs:289-747 render()
\*     RepublishSameBytes      -> src/main.rs:2152-2160 run_filter4() when
\*                                selected == f4_bytes (re-validates & preserves valid answers,
\*                                or fails closed if existing answers file on disk is invalid)
\*     RepublishChangedF4      -> src/main.rs:2141-2160 run_filter4() when selected != f4_bytes
\*                                at same or newer captureEpoch (optionally changing runPolicy;
\*                                drops stale answers and re-gates previous-week diff comparability)
\*     RejectOlderCaptureReplay -> src/main.rs:2143-2151 run_filter4() rejecting
\*                                candEpoch < captureEpoch for same as_of
\*     DoneStutter             -> terminal/quiescent stutter (deadlock-free)

CONSTANTS
    CalStart,
    FirstSession,
    CalEnd,
    PinnedSessionCount,
    AnswersSchemaVersion,
    MaxAnswerWords,
    MaxSources

ASSUME /\ CalStart = 1
       /\ FirstSession = 2
       /\ CalEnd = 9
       /\ PinnedSessionCount = 5
       /\ AnswersSchemaVersion = 1
       /\ MaxAnswerWords = 120
       /\ MaxSources = 10

\* 9-day finite XNYS calendar window:
\*   1 = Mon (New Year's holiday closure -> FirstSession is 2, mirroring 1990-01-01/02)
\*   2 = Tue (session), 3 = Wed (session), 4 = Thu (session)
\*   5 = Fri (holiday / unscheduled weekday closure, mirroring e.g. 2025-01-09)
\*   6 = Sat (weekend), 7 = Sun (weekend)
\*   8 = Mon (session), 9 = Tue (session, CalEnd mirroring 2035-12-31)
\* Out-of-range test probes: 0 (< CalStart) and 10 (> CalEnd).
CalDays == CalStart..CalEnd
DateProbes == 0..(CalEnd + 1)
Weekdays == {1, 2, 3, 4, 5, 8, 9}
Weekends == {6, 7}
ExpectedClosures == <<1, 5>>
ExpectedSessions == {2, 3, 4, 8, 9}

CalendarCandidates == {
    "Valid",          \* <<1, 5>> -> 5 sessions {2,3,4,8,9}, matches pinned count & digest
    "Unsorted",       \* <<5, 1>> -> violates strictly increasing (calendar_source.rs:25)
    "Duplicate",      \* <<1, 1>> -> violates strictly increasing / unique (calendar_source.rs:25,35)
    "WeekendClosure", \* <<1, 6>> -> day 6 is Saturday (calendar_source.rs:30)
    "OutOfRange",     \* <<1, 10>> -> day 10 > CalEnd (calendar_source.rs:30)
    "DriftedCount",   \* <<1>> -> 6 sessions /= PinnedSessionCount (calendar_source.rs:55)
    "DriftedDigest"   \* <<1, 4>> -> 5 sessions {2,3,5,8,9} /= ExpectedSessions (calendar_source.rs:62)
}

ClosuresOf(cand) ==
    CASE cand = "Valid"          -> <<1, 5>>
      [] cand = "Unsorted"       -> <<5, 1>>
      [] cand = "Duplicate"      -> <<1, 1>>
      [] cand = "WeekendClosure" -> <<1, 6>>
      [] cand = "OutOfRange"     -> <<1, 10>>
      [] cand = "DriftedCount"   -> <<1>>
      [] cand = "DriftedDigest"  -> <<1, 4>>

RangeSeq(s) == {s[i] : i \in 1..Len(s)}

StrictlyIncreasing(s) ==
    \A i \in 1..(Len(s) - 1) : s[i] < s[i + 1]

AllInRangeWeekdays(s) ==
    \A i \in 1..Len(s) : s[i] \in CalDays /\ s[i] \in Weekdays

NoDuplicatesSeq(s) ==
    Cardinality(RangeSeq(s)) = Len(s)

GeneratedSessions(s) ==
    {d \in CalDays : d \in Weekdays /\ d \notin RangeSeq(s)}

\* Exact model of src/calendar_source.rs:13-68 generate_xnys_sessions().
\* Digest check matches exact generated session set against pinned artifact.
ValidCalendarCandidate(cand) ==
    LET cs == ClosuresOf(cand)
        gs == GeneratedSessions(cs)
    IN /\ StrictlyIncreasing(cs)
       /\ AllInRangeWeekdays(cs)
       /\ NoDuplicatesSeq(cs)
       /\ Cardinality(gs) = PinnedSessionCount
       /\ gs = ExpectedSessions

\* Exact model of src/calendar.rs:17-31 last_session_before(date).
ValidLastSessionQuery(d) ==
    d > FirstSession /\ d <= CalEnd

LastSessionBefore(sess, d) ==
    LET earlier == {s \in sess : s < d}
    IN CHOOSE m \in earlier : \A x \in earlier : x <= m

\* Exact model of src/calendar.rs:34-50 price_age(price_date, as_of).
ValidPriceAgeQuery(sess, pDate, asOfDate) ==
    /\ pDate <= asOfDate
    /\ pDate >= CalStart
    /\ asOfDate <= CalEnd
    /\ pDate \in sess

PriceAgeCount(sess, pDate, asOfDate) ==
    Cardinality({s \in sess : pDate < s /\ s <= asOfDate})

\* Weekly F4 securities and review items:
\*   "CHP" has raw status Pass + blocking ReviewItem "R_BLK" (must be demoted to ReviewRequired).
\*   "VAL" has raw status Pass + non-blocking ReviewItem "R_NOTE" (must stay Pass).
Securities == {"CHP", "VAL"}
ReviewItems == {"R_BLK", "R_NOTE"}
StatusValues == {"Pass", "ReviewRequired"}
VerdictValues == {"None", "Resolved", "Concern", "Unsure"}
F4Hashes == {"None", "H1", "H2"}

CurrentSchema == 1
CurrentEngine == 1
CurrentPolicy == 1

NoPrevRun ==
    [present |-> FALSE, asOf |-> 0, schemaVer |-> 0, engineVer |-> 0, policyHash |-> 0]

PrevRunDomain == [
    present    : BOOLEAN,
    asOf       : DateProbes,
    schemaVer  : {0, 1, 2},
    engineVer  : {0, 1, 2},
    policyHash : {0, 1, 2}
]

PrevCandidates(runAsOf) == {
    NoPrevRun,
    [present |-> TRUE, asOf |-> runAsOf - 1, schemaVer |-> 1, engineVer |-> 1, policyHash |-> 1],
    [present |-> TRUE, asOf |-> runAsOf,     schemaVer |-> 1, engineVer |-> 1, policyHash |-> 1],
    [present |-> TRUE, asOf |-> runAsOf + 1, schemaVer |-> 1, engineVer |-> 1, policyHash |-> 1],
    [present |-> TRUE, asOf |-> runAsOf - 1, schemaVer |-> 2, engineVer |-> 1, policyHash |-> 1],
    [present |-> TRUE, asOf |-> runAsOf - 1, schemaVer |-> 1, engineVer |-> 2, policyHash |-> 1],
    [present |-> TRUE, asOf |-> runAsOf - 1, schemaVer |-> 1, engineVer |-> 1, policyHash |-> 2]
}

\* Exact comparability predicate from src/weekly.rs:600-605 & src/main.rs:1842-1847.
PrevIsComparable(pr, runAsOf, pol) ==
    /\ pr.present
    /\ pr.asOf < runAsOf
    /\ pr.schemaVer = CurrentSchema
    /\ pr.engineVer = CurrentEngine
    /\ pr.policyHash = pol

NoSingleAnswer == [
    verdict   |-> "None",
    words     |-> 0,
    bytesOk   |-> TRUE,
    cleanText |-> TRUE,
    srcCount  |-> 0,
    srcClean  |-> TRUE
]

SingleAnswerDomain == [
    verdict   : VerdictValues,
    words     : {0, 1, 10, 15, 20, 120, 121},
    bytesOk   : BOOLEAN,
    cleanText : BOOLEAN,
    srcCount  : {0, 1, 10, 11},
    srcClean  : BOOLEAN
]

EmptyAnswers == [id \in ReviewItems |-> NoSingleAnswer]

NoAnswerMeta == [
    schema    |-> 0,
    f4Hash    |-> "None",
    withinMax |-> TRUE,
    knownOnly |-> TRUE,
    noDup     |-> TRUE
]

AnswerMetaDomain == [
    schema    : {0, 1, 2},
    f4Hash    : F4Hashes,
    withinMax : BOOLEAN,
    knownOnly : BOOLEAN,
    noDup     : BOOLEAN
]

\* Comprehensive candidate ReviewAnswers profiles exercising EVERY envelope AND
\* per-answer guard in src/weekly.rs:62-119 validate_answers().
AnswerProfiles == {
    \* Valid profiles:
    "ValidResolvedBlk",        \* Verdict::Resolved on blocking item with 1 source
    "ValidConcernBlk",         \* Verdict::Concern on blocking item with 120 words, 10 sources
    "ValidUnsureBlkNoSrc",     \* Verdict::Unsure on blocking item with 1 word, 0 sources
    "ValidConcernNote",        \* Verdict::Concern on non-blocking note with 1 source
    "ValidBothResolvedConcern",\* Resolved on R_BLK + Concern on R_NOTE, each with 1 source
    \* Invalid envelope profiles:
    "BadSchema",               \* schema_version = 2 /= 1
    "StaleHash",               \* f4_sha256 /= current f4Hash
    "TooManyAnswers",          \* answers.len() > MAX_ANSWERS
    "UnknownItem",             \* id not in run.review_items
    "DuplicateItem",           \* duplicate answer id
    \* Invalid per-answer profiles (including mixed multi-answer & decoupled byte/control-char guards):
    "ZeroWords",               \* 0 words
    "TooManyWords",            \* 121 > 120 words
    "OverBytes",               \* > MAX_ANSWER_BYTES (with clean text)
    "ControlInAnswer",         \* control char in answer text (within byte bound)
    "ResolvedNoSource",        \* Verdict::Resolved with 0 sources
    "MixedSecondMissingSource",\* R_BLK valid (1 source), R_NOTE Concern with 0 sources!
    "TooManySources",          \* 11 > 10 sources
    "MalformedSource",         \* blank / >500B / control char in source
    "UnsureMalformedSource"    \* Verdict::Unsure still enforces source cleanliness (weekly.rs:107-114)
}

OtherHash(h) == IF h = "H1" THEN "H2" ELSE "H1"

ProfileMeta(prof, curHash) ==
    CASE prof = "BadSchema" ->
            [schema |-> 2, f4Hash |-> curHash, withinMax |-> TRUE, knownOnly |-> TRUE, noDup |-> TRUE]
      [] prof = "StaleHash" ->
            [schema |-> 1, f4Hash |-> OtherHash(curHash), withinMax |-> TRUE, knownOnly |-> TRUE, noDup |-> TRUE]
      [] prof = "TooManyAnswers" ->
            [schema |-> 1, f4Hash |-> curHash, withinMax |-> FALSE, knownOnly |-> TRUE, noDup |-> TRUE]
      [] prof = "UnknownItem" ->
            [schema |-> 1, f4Hash |-> curHash, withinMax |-> TRUE, knownOnly |-> FALSE, noDup |-> TRUE]
      [] prof = "DuplicateItem" ->
            [schema |-> 1, f4Hash |-> curHash, withinMax |-> TRUE, knownOnly |-> TRUE, noDup |-> FALSE]
      [] OTHER ->
            [schema |-> 1, f4Hash |-> curHash, withinMax |-> TRUE, knownOnly |-> TRUE, noDup |-> TRUE]

MkAns(v, w, bOk, cTxt, sc, sCln) ==
    [verdict |-> v, words |-> w, bytesOk |-> bOk, cleanText |-> cTxt, srcCount |-> sc, srcClean |-> sCln]

ProfileAnswers(prof) ==
    CASE prof = "ValidResolvedBlk" ->
            [R_BLK |-> MkAns("Resolved", 20, TRUE, TRUE, 1, TRUE), R_NOTE |-> NoSingleAnswer]
      [] prof = "ValidConcernBlk" ->
            [R_BLK |-> MkAns("Concern", 120, TRUE, TRUE, 10, TRUE), R_NOTE |-> NoSingleAnswer]
      [] prof = "ValidUnsureBlkNoSrc" ->
            [R_BLK |-> MkAns("Unsure", 1, TRUE, TRUE, 0, TRUE), R_NOTE |-> NoSingleAnswer]
      [] prof = "ValidConcernNote" ->
            [R_BLK |-> NoSingleAnswer, R_NOTE |-> MkAns("Concern", 15, TRUE, TRUE, 1, TRUE)]
      [] prof = "ValidBothResolvedConcern" ->
            [R_BLK |-> MkAns("Resolved", 20, TRUE, TRUE, 1, TRUE),
             R_NOTE |-> MkAns("Concern", 15, TRUE, TRUE, 1, TRUE)]
      [] prof = "ZeroWords" ->
            [R_BLK |-> MkAns("Resolved", 0, TRUE, TRUE, 1, TRUE), R_NOTE |-> NoSingleAnswer]
      [] prof = "TooManyWords" ->
            [R_BLK |-> MkAns("Resolved", 121, TRUE, TRUE, 1, TRUE), R_NOTE |-> NoSingleAnswer]
      [] prof = "OverBytes" ->
            [R_BLK |-> MkAns("Resolved", 20, FALSE, TRUE, 1, TRUE), R_NOTE |-> NoSingleAnswer]
      [] prof = "ControlInAnswer" ->
            [R_BLK |-> MkAns("Resolved", 20, TRUE, FALSE, 1, TRUE), R_NOTE |-> NoSingleAnswer]
      [] prof = "ResolvedNoSource" ->
            [R_BLK |-> MkAns("Resolved", 20, TRUE, TRUE, 0, TRUE), R_NOTE |-> NoSingleAnswer]
      [] prof = "MixedSecondMissingSource" ->
            [R_BLK |-> MkAns("Resolved", 20, TRUE, TRUE, 1, TRUE),
             R_NOTE |-> MkAns("Concern", 15, TRUE, TRUE, 0, TRUE)]
      [] prof = "TooManySources" ->
            [R_BLK |-> MkAns("Resolved", 20, TRUE, TRUE, 11, TRUE), R_NOTE |-> NoSingleAnswer]
      [] prof = "MalformedSource" ->
            [R_BLK |-> MkAns("Resolved", 20, TRUE, TRUE, 1, FALSE), R_NOTE |-> NoSingleAnswer]
      [] prof = "UnsureMalformedSource" ->
            [R_BLK |-> MkAns("Unsure", 10, TRUE, TRUE, 1, FALSE), R_NOTE |-> NoSingleAnswer]
      [] OTHER ->
            [R_BLK |-> MkAns("Resolved", 20, TRUE, TRUE, 1, TRUE), R_NOTE |-> NoSingleAnswer]

ValidSingleAnswer(a) ==
    a.verdict = "None"
    \/ ( /\ a.words >= 1
         /\ a.words <= MaxAnswerWords
         /\ a.bytesOk
         /\ a.cleanText
         /\ a.srcCount <= MaxSources
         /\ a.srcClean
         /\ (a.verdict \in {"Resolved", "Concern"} => a.srcCount >= 1) )

\* Exact predicate for src/weekly.rs:63-117 validate_answers() (envelope + per-answer).
ValidateAnswers(meta, ans, curHash) ==
    /\ meta.schema = AnswersSchemaVersion
    /\ meta.f4Hash = curHash
    /\ meta.withinMax
    /\ meta.knownOnly
    /\ meta.noDup
    /\ \A id \in ReviewItems : ValidSingleAnswer(ans[id])

\* Pure rendering of passes and coverage status from blockingItems ONLY
\* (src/weekly.rs:315-325, 607-645, 705-719). AI answers are NEVER consulted.
ComputeRenderedPasses(blk) ==
    {s \in Securities : ~(s = "CHP" /\ "R_BLK" \in blk)}

ComputeEffectiveStatus(blk) ==
    [s \in Securities |->
        IF s = "CHP" /\ "R_BLK" \in blk THEN "ReviewRequired" ELSE "Pass"]

VARIABLES
    calState,         \* "Init" | "Verified" | "Rejected"
    calCandidate,     \* "None" \cup CalendarCandidates
    sessions,         \* SUBSET CalDays
    queryDate,        \* DateProbes
    resolvedAsOf,     \* {0} \cup CalDays
    priceDate,        \* DateProbes
    priceAsOf,        \* DateProbes
    priceAgeResult,   \* -1..PinnedSessionCount
    f4Hash,           \* F4Hashes
    runPolicy,        \* 0..2
    captureEpoch,     \* 0..2
    prevRun,          \* PrevRunDomain
    diffRendered,     \* BOOLEAN
    diffStatus,       \* [Securities -> StatusValues]
    blockingItems,    \* SUBSET ReviewItems
    attachedAnswers,  \* [ReviewItems -> SingleAnswerDomain]
    attachedMeta,     \* AnswerMetaDomain
    renderedPasses,   \* SUBSET Securities
    effectiveStatus,  \* [Securities -> StatusValues]
    lastOutcome,      \* outcome tag
    stage             \* lifecycle phase

vars == <<
    calState,
    calCandidate,
    sessions,
    queryDate,
    resolvedAsOf,
    priceDate,
    priceAsOf,
    priceAgeResult,
    f4Hash,
    runPolicy,
    captureEpoch,
    prevRun,
    diffRendered,
    diffStatus,
    blockingItems,
    attachedAnswers,
    attachedMeta,
    renderedPasses,
    effectiveStatus,
    lastOutcome,
    stage
>>

HasAttachedAnswers ==
    \E id \in ReviewItems : attachedAnswers[id].verdict /= "None"

Init ==
    /\ calState = "Init"
    /\ calCandidate = "None"
    /\ sessions = {}
    /\ queryDate = 0
    /\ resolvedAsOf = 0
    /\ priceDate = 0
    /\ priceAsOf = 0
    /\ priceAgeResult = -1
    /\ f4Hash = "None"
    /\ runPolicy = 0
    /\ captureEpoch = 0
    /\ prevRun = NoPrevRun
    /\ diffRendered = FALSE
    /\ diffStatus = [s \in Securities |-> "ReviewRequired"]
    /\ blockingItems = {}
    /\ attachedAnswers = EmptyAnswers
    /\ attachedMeta = NoAnswerMeta
    /\ renderedPasses = {}
    /\ effectiveStatus = [s \in Securities |-> "ReviewRequired"]
    /\ lastOutcome = "Init"
    /\ stage = "CalBuild"

\* Step 1: Verify pinned XNYS calendar regeneration (src/calendar_source.rs:13-68).
VerifyCalendarSource(cand) ==
    /\ stage = "CalBuild"
    /\ cand \in CalendarCandidates
    /\ calCandidate' = cand
    /\ IF ValidCalendarCandidate(cand)
       THEN /\ calState' = "Verified"
            /\ sessions' = GeneratedSessions(ClosuresOf(cand))
            /\ lastOutcome' = "CalVerified"
            /\ stage' = "CalReady"
       ELSE /\ calState' = "Rejected"
            /\ sessions' = {}
            /\ lastOutcome' = "CalRejected"
            /\ stage' = "CalRejected"
    /\ UNCHANGED <<queryDate, resolvedAsOf, priceDate, priceAsOf, priceAgeResult,
                   f4Hash, runPolicy, captureEpoch, prevRun, diffRendered, diffStatus,
                   blockingItems, attachedAnswers, attachedMeta, renderedPasses,
                   effectiveStatus>>

\* Step 2a: Exhaustive verification of src/calendar.rs:34-50 price_age(price_date, as_of)
\* across all (pDate, asOfDate) pairs in DateProbes x DateProbes (121 pairs).
CheckPriceAge(pDate, asOfDate) ==
    /\ stage = "CalReady"
    /\ calState = "Verified"
    /\ pDate \in DateProbes
    /\ asOfDate \in DateProbes
    /\ priceDate' = pDate
    /\ priceAsOf' = asOfDate
    /\ IF ValidPriceAgeQuery(sessions, pDate, asOfDate)
       THEN /\ priceAgeResult' = PriceAgeCount(sessions, pDate, asOfDate)
            /\ lastOutcome' = "PriceAgeOk"
       ELSE /\ priceAgeResult' = -1
            /\ lastOutcome' = "PriceAgeRejected"
    /\ stage' = "PriceAgeChecked"
    /\ UNCHANGED <<calState, calCandidate, sessions, queryDate, resolvedAsOf,
                   f4Hash, runPolicy, captureEpoch, prevRun, diffRendered, diffStatus,
                   blockingItems, attachedAnswers, attachedMeta, renderedPasses,
                   effectiveStatus>>

\* Step 2b: Resolve weekly --as-of via src/calendar.rs:17-31 last_session_before(date)
\* as invoked by src/main.rs:593-605 Command::Weekly.
ResolveWeeklyAsOf(qDate) ==
    /\ stage = "CalReady"
    /\ calState = "Verified"
    /\ qDate \in DateProbes
    /\ queryDate' = qDate
    /\ IF ValidLastSessionQuery(qDate)
       THEN /\ resolvedAsOf' = LastSessionBefore(sessions, qDate)
            /\ lastOutcome' = "AsOfResolved"
            /\ stage' = "AsOfReady"
       ELSE /\ resolvedAsOf' = 0
            /\ lastOutcome' = "AsOfRejected"
            /\ stage' = "AsOfRejected"
    /\ UNCHANGED <<calState, calCandidate, sessions, priceDate, priceAsOf,
                   priceAgeResult, f4Hash, runPolicy, captureEpoch, prevRun,
                   diffRendered, diffStatus, blockingItems, attachedAnswers,
                   attachedMeta, renderedPasses, effectiveStatus>>

\* Step 3: Publish initial weekly Filter 4 run (src/main.rs:2085-2193, src/weekly.rs:289-747).
PublishWeeklyRun(pr) ==
    /\ stage = "AsOfReady"
    /\ calState = "Verified"
    /\ resolvedAsOf \in sessions
    /\ pr \in PrevCandidates(resolvedAsOf)
    /\ f4Hash' = "H1"
    /\ runPolicy' = CurrentPolicy
    /\ captureEpoch' = 1
    /\ prevRun' = pr
    /\ diffRendered' = PrevIsComparable(pr, resolvedAsOf, CurrentPolicy)
    /\ diffStatus' = ComputeEffectiveStatus({"R_BLK"})
    /\ blockingItems' = {"R_BLK"}
    /\ attachedAnswers' = EmptyAnswers
    /\ attachedMeta' = NoAnswerMeta
    /\ renderedPasses' = ComputeRenderedPasses({"R_BLK"})
    /\ effectiveStatus' = ComputeEffectiveStatus({"R_BLK"})
    /\ lastOutcome' = "WeeklyPublished"
    /\ stage' = "Published"
    /\ UNCHANGED <<calState, calCandidate, sessions, queryDate, resolvedAsOf,
                   priceDate, priceAsOf, priceAgeResult>>

\* Step 4a: Attach AI review answers (src/main.rs:2195-2226 -> src/weekly.rs:63-117, 289-747).
\* Answers are validated strictly and rendered as annotations ONLY; blockingItems,
\* renderedPasses, effectiveStatus, diffStatus, and f4Hash NEVER change.
\* weekly::render() also re-checks previous comparability directly (src/weekly.rs:600-605).
AttachAnswers(prof) ==
    /\ stage = "Published"
    /\ prof \in AnswerProfiles
    /\ LET meta == ProfileMeta(prof, f4Hash)
           ans  == ProfileAnswers(prof)
       IN IF ValidateAnswers(meta, ans, f4Hash)
          THEN /\ attachedAnswers' = ans
               /\ attachedMeta' = meta
               /\ renderedPasses' = ComputeRenderedPasses(blockingItems)
               /\ effectiveStatus' = ComputeEffectiveStatus(blockingItems)
               /\ diffRendered' = PrevIsComparable(prevRun, resolvedAsOf, runPolicy)
               /\ diffStatus' = ComputeEffectiveStatus(blockingItems)
               /\ lastOutcome' = "AnswersAccepted"
          ELSE /\ UNCHANGED <<attachedAnswers, attachedMeta, renderedPasses,
                              effectiveStatus, diffRendered, diffStatus>>
               /\ lastOutcome' = "AnswersRejected"
    /\ UNCHANGED <<calState, calCandidate, sessions, queryDate, resolvedAsOf,
                   priceDate, priceAsOf, priceAgeResult, f4Hash, runPolicy,
                   captureEpoch, prevRun, blockingItems, stage>>

\* Step 4b: Re-publish identical f4.json bytes (src/main.rs:2152-2160).
\* Preserves valid answers (or runs cleanly when no answers exist), and fails closed
\* unconditionally if a tampered/invalid review-answers.json exists on disk.
RepublishSameBytes(diskTampered) ==
    /\ stage = "Published"
    /\ diskTampered \in BOOLEAN
    /\ IF diskTampered
       THEN lastOutcome' = "InvalidAnswersRejected"
       ELSE /\ (~HasAttachedAnswers \/ ValidateAnswers(attachedMeta, attachedAnswers, f4Hash))
            /\ lastOutcome' = "RepublishedSameBytes"
    /\ UNCHANGED <<calState, calCandidate, sessions, queryDate, resolvedAsOf,
                   priceDate, priceAsOf, priceAgeResult, f4Hash, runPolicy,
                   captureEpoch, prevRun, diffRendered, diffStatus, blockingItems,
                   attachedAnswers, attachedMeta, renderedPasses, effectiveStatus, stage>>

\* Step 4c: Re-publish changed f4.json at the SAME or NEWER captureEpoch, optionally
\* under an updated policy hash (nextPolicy \in {1, 2}) (src/main.rs:2141-2173).
\* Because selected != f4_bytes, stale answers bound to H1 are dropped and
\* previous-week diff comparability is re-evaluated against runPolicy'.
RepublishChangedF4(nextEpoch, nextPolicy) ==
    /\ stage = "Published"
    /\ f4Hash = "H1"
    /\ nextEpoch \in {1, 2}
    /\ nextEpoch >= captureEpoch
    /\ nextPolicy \in {1, 2}
    /\ f4Hash' = "H2"
    /\ runPolicy' = nextPolicy
    /\ captureEpoch' = nextEpoch
    /\ diffRendered' = PrevIsComparable(prevRun, resolvedAsOf, nextPolicy)
    /\ diffStatus' = ComputeEffectiveStatus(blockingItems)
    /\ attachedAnswers' = EmptyAnswers
    /\ attachedMeta' = NoAnswerMeta
    /\ renderedPasses' = ComputeRenderedPasses(blockingItems)
    /\ effectiveStatus' = ComputeEffectiveStatus(blockingItems)
    /\ lastOutcome' = "RepublishedNewerF4"
    /\ UNCHANGED <<calState, calCandidate, sessions, queryDate, resolvedAsOf,
                   priceDate, priceAsOf, priceAgeResult, prevRun, blockingItems, stage>>

\* Step 4d: Attempting to replay an older capture (candEpoch < captureEpoch)
\* into the same weekly directory is rejected fail-closed (src/main.rs:2143-2151).
RejectOlderCaptureReplay(candEpoch) ==
    /\ stage = "Published"
    /\ candEpoch \in {1, 2}
    /\ candEpoch < captureEpoch
    /\ lastOutcome' = "OlderCaptureRejected"
    /\ UNCHANGED <<calState, calCandidate, sessions, queryDate, resolvedAsOf,
                   priceDate, priceAsOf, priceAgeResult, f4Hash, runPolicy,
                   captureEpoch, prevRun, diffRendered, diffStatus, blockingItems,
                   attachedAnswers, attachedMeta, renderedPasses, effectiveStatus, stage>>

DoneStutter ==
    /\ stage \in {"CalRejected", "PriceAgeChecked", "AsOfRejected", "Published"}
    /\ UNCHANGED vars

Next ==
    \/ \E cand \in CalendarCandidates : VerifyCalendarSource(cand)
    \/ \E pDate \in DateProbes, asOfDate \in DateProbes : CheckPriceAge(pDate, asOfDate)
    \/ \E qDate \in DateProbes : ResolveWeeklyAsOf(qDate)
    \/ \E pr \in PrevCandidates(resolvedAsOf) : PublishWeeklyRun(pr)
    \/ \E prof \in AnswerProfiles : AttachAnswers(prof)
    \/ \E tampered \in BOOLEAN : RepublishSameBytes(tampered)
    \/ \E nextEpoch \in {1, 2}, nextPolicy \in {1, 2} : RepublishChangedF4(nextEpoch, nextPolicy)
    \/ \E candEpoch \in {1, 2} : RejectOlderCaptureReplay(candEpoch)
    \/ DoneStutter

Spec == Init /\ [][Next]_vars

\* ===========================================================================
\* Invariants & Temporal Properties
\* ===========================================================================

TypeOK ==
    /\ calState \in {"Init", "Verified", "Rejected"}
    /\ calCandidate \in {"None"} \cup CalendarCandidates
    /\ sessions \subseteq CalDays
    /\ queryDate \in DateProbes
    /\ resolvedAsOf \in {0} \cup CalDays
    /\ priceDate \in DateProbes
    /\ priceAsOf \in DateProbes
    /\ priceAgeResult \in -1..PinnedSessionCount
    /\ f4Hash \in F4Hashes
    /\ runPolicy \in 0..2
    /\ captureEpoch \in 0..2
    /\ prevRun \in PrevRunDomain
    /\ diffRendered \in BOOLEAN
    /\ diffStatus \in [Securities -> StatusValues]
    /\ blockingItems \subseteq ReviewItems
    /\ attachedAnswers \in [ReviewItems -> SingleAnswerDomain]
    /\ attachedMeta \in AnswerMetaDomain
    /\ renderedPasses \subseteq Securities
    /\ effectiveStatus \in [Securities -> StatusValues]
    /\ lastOutcome \in {
           "Init", "CalVerified", "CalRejected",
           "PriceAgeOk", "PriceAgeRejected",
           "AsOfResolved", "AsOfRejected",
           "WeeklyPublished", "AnswersAccepted", "AnswersRejected",
           "RepublishedSameBytes", "InvalidAnswersRejected",
           "RepublishedNewerF4", "OlderCaptureRejected"
       }
    /\ stage \in {
           "CalBuild", "CalRejected", "CalReady",
           "PriceAgeChecked", "AsOfRejected", "AsOfReady", "Published"
       }

\* 1. Calendar source provenance & fail-closed integrity (src/calendar_source.rs:13-68).
CalendarIntegrityRequired ==
    /\ (calState = "Verified") =>
           /\ calCandidate = "Valid"
           /\ sessions = ExpectedSessions
           /\ Cardinality(sessions) = PinnedSessionCount
           /\ sessions \cap Weekends = {}
           /\ sessions \cap RangeSeq(ExpectedClosures) = {}
    /\ (calState = "Rejected") => (sessions = {})
    /\ (stage \in {"CalReady", "PriceAgeChecked", "AsOfRejected", "AsOfReady", "Published"}) =>
           (calState = "Verified")

\* 2. last_session_before returns the exact latest XNYS session strictly before queryDate,
\*    skipping weekends and holidays, and fails closed outside (FirstSession, CalEnd]
\*    (src/calendar.rs:17-31).
LastSessionStrictlyBeforeAndValid ==
    /\ (stage \in {"AsOfReady", "Published"}) =>
           /\ queryDate > FirstSession
           /\ queryDate <= CalEnd
           /\ resolvedAsOf \in sessions
           /\ resolvedAsOf < queryDate
           /\ \A s \in sessions : s < queryDate => s <= resolvedAsOf
    /\ (stage = "AsOfRejected") =>
           /\ resolvedAsOf = 0
           /\ (queryDate <= FirstSession \/ queryDate > CalEnd)

\* 3. price_age counts exact trading sessions in (priceDate, priceAsOf], skipping weekends
\*    and closed weekdays, and rejects out-of-range, reversed, or non-session price dates
\*    (src/calendar.rs:34-50).
PriceAgeExactAndValid ==
    (stage = "PriceAgeChecked") =>
        /\ ((priceDate \in {0, 1, 5, 6, 7, 10} \/ priceAsOf = 10 \/ priceDate > priceAsOf) =>
               priceAgeResult = -1)
        /\ IF ValidPriceAgeQuery(sessions, priceDate, priceAsOf)
           THEN /\ priceAgeResult = PriceAgeCount(sessions, priceDate, priceAsOf)
                /\ priceAgeResult >= 0
                /\ (priceDate = priceAsOf => priceAgeResult = 0)
                /\ ((priceDate = 4 /\ priceAsOf \in {4, 5, 6, 7}) => priceAgeResult = 0)
                /\ ((priceDate = 4 /\ priceAsOf = 8) => priceAgeResult = 1)
                /\ ((priceDate = 2 /\ priceAsOf = 9) => priceAgeResult = 4)
           ELSE priceAgeResult = -1

\* 4. Attached AI answers are always schema-valid, strictly bound to the current f4_sha256,
\*    known-ID-only, duplicate-free, and EVERY individual answer satisfies 1..=120 words,
\*    <= MAX_ANSWER_BYTES, no control chars, <=10 clean sources, and >=1 source for Resolved/Concern.
AnswersBoundToCurrentF4 ==
    HasAttachedAnswers =>
        /\ stage = "Published"
        /\ attachedMeta.schema = AnswersSchemaVersion
        /\ attachedMeta.f4Hash = f4Hash
        /\ attachedMeta.withinMax
        /\ attachedMeta.knownOnly
        /\ attachedMeta.noDup
        /\ \A id \in ReviewItems : ValidSingleAnswer(attachedAnswers[id])

\* 5. AI answers are annotations ONLY: they NEVER unblock a blocking ReviewItem,
\*    NEVER flip a blocked security into Passes Filter 4, and non-blocking notes
\*    never suppress a valid Pass (src/weekly.rs:3, 315-325, 564, 607-645, 705-719).
AnswersNeverUnblockOrFlipPass ==
    (stage = "Published") =>
        /\ "R_BLK" \in blockingItems
        /\ "CHP" \notin renderedPasses
        /\ effectiveStatus["CHP"] = "ReviewRequired"
        /\ diffStatus["CHP"] = "ReviewRequired"
        /\ "VAL" \in renderedPasses
        /\ effectiveStatus["VAL"] = "Pass"
        /\ diffStatus["VAL"] = "Pass"

\* 6. Previous-week diff section is rendered iff previous run is strictly earlier
\*    and matches schema, engine, and the CURRENT runPolicy across publish, attach,
\*    and policy-changing re-publications; diff statuses always use effective blocker-demoted
\*    status (src/weekly.rs:600-661, main.rs:1842-1847, 2141-2173, 2203-2208).
PreviousDiffComparability ==
    (stage = "Published") =>
        /\ (diffRendered =>
               /\ prevRun.present
               /\ prevRun.asOf < resolvedAsOf
               /\ prevRun.schemaVer = CurrentSchema
               /\ prevRun.engineVer = CurrentEngine
               /\ prevRun.policyHash = runPolicy
               /\ diffStatus = effectiveStatus)
        /\ ((~prevRun.present
             \/ prevRun.asOf >= resolvedAsOf
             \/ prevRun.schemaVer /= CurrentSchema
             \/ prevRun.engineVer /= CurrentEngine
             \/ prevRun.policyHash /= runPolicy) => ~diffRendered)

\* 7. No stale answer carryover on F4 replacement (same-epoch or newer-epoch).
NoStaleAnswersAfterF4Change ==
    /\ (lastOutcome = "RepublishedNewerF4" => ~HasAttachedAnswers)
    /\ (stage = "Published" => (captureEpoch >= 1 /\ runPolicy \in {1, 2}))

\* Temporal property: published captureEpoch is monotonic across re-publications.
PublicationEpochMonotonic ==
    [][captureEpoch' >= captureEpoch]_vars
====
