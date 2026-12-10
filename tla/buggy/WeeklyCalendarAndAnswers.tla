---- MODULE WeeklyCalendarAndAnswers ----
EXTENDS Naturals, Integers, Sequences, FiniteSets

\* Buggy WeeklyCalendarAndAnswers:
\* When AttachAnswers validates an AI ReviewAnswer with Verdict::Resolved for
\* a blocking ReviewItem ("R_BLK" on "CHP"), the buggy renderer treats the AI
\* verdict as clearing that blocker, flipping "CHP" from ReviewRequired to Pass
\* and inserting "CHP" into renderedPasses.
\*
\* This violates the core contract in src/weekly.rs:3, 315-325, 564, 607-645, 705-719
\* ("Answers are annotations only; they never change a status") and triggers
\* an exact counterexample on invariant AnswersNeverUnblockOrFlipPass.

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

CalDays == CalStart..CalEnd
DateProbes == 0..(CalEnd + 1)
Weekdays == {1, 2, 3, 4, 5, 8, 9}
Weekends == {6, 7}
ExpectedClosures == <<1, 5>>
ExpectedSessions == {2, 3, 4, 8, 9}

CalendarCandidates == {
    "Valid",
    "Unsorted",
    "Duplicate",
    "WeekendClosure",
    "OutOfRange",
    "DriftedCount",
    "DriftedDigest"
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

ValidCalendarCandidate(cand) ==
    LET cs == ClosuresOf(cand)
        gs == GeneratedSessions(cs)
    IN /\ StrictlyIncreasing(cs)
       /\ AllInRangeWeekdays(cs)
       /\ NoDuplicatesSeq(cs)
       /\ Cardinality(gs) = PinnedSessionCount
       /\ gs = ExpectedSessions

ValidLastSessionQuery(d) ==
    d > FirstSession /\ d <= CalEnd

LastSessionBefore(sess, d) ==
    LET earlier == {s \in sess : s < d}
    IN CHOOSE m \in earlier : \A x \in earlier : x <= m

ValidPriceAgeQuery(sess, pDate, asOfDate) ==
    /\ pDate <= asOfDate
    /\ pDate >= CalStart
    /\ asOfDate <= CalEnd
    /\ pDate \in sess

PriceAgeCount(sess, pDate, asOfDate) ==
    Cardinality({s \in sess : pDate < s /\ s <= asOfDate})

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

AnswerProfiles == {
    "ValidResolvedBlk",
    "ValidConcernBlk",
    "ValidUnsureBlkNoSrc",
    "ValidConcernNote",
    "ValidBothResolvedConcern",
    "BadSchema",
    "StaleHash",
    "TooManyAnswers",
    "UnknownItem",
    "DuplicateItem",
    "ZeroWords",
    "TooManyWords",
    "OverBytes",
    "ControlInAnswer",
    "ResolvedNoSource",
    "MixedSecondMissingSource",
    "TooManySources",
    "MalformedSource",
    "UnsureMalformedSource"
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

ValidateAnswers(meta, ans, curHash) ==
    /\ meta.schema = AnswersSchemaVersion
    /\ meta.f4Hash = curHash
    /\ meta.withinMax
    /\ meta.knownOnly
    /\ meta.noDup
    /\ \A id \in ReviewItems : ValidSingleAnswer(ans[id])

ComputeRenderedPasses(blk) ==
    {s \in Securities : ~(s = "CHP" /\ "R_BLK" \in blk)}

ComputeEffectiveStatus(blk) ==
    [s \in Securities |->
        IF s = "CHP" /\ "R_BLK" \in blk THEN "ReviewRequired" ELSE "Pass"]

VARIABLES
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

\* BUG: Treats an AI answer with verdict = "Resolved" as clearing a blocking
\* review item ("R_BLK"), flipping "CHP" from ReviewRequired to Pass!
AttachAnswers(prof) ==
    /\ stage = "Published"
    /\ prof \in AnswerProfiles
    /\ LET meta == ProfileMeta(prof, f4Hash)
           ans  == ProfileAnswers(prof)
       IN IF ValidateAnswers(meta, ans, f4Hash)
          THEN LET effectiveBlk == {id \in blockingItems : ans[id].verdict /= "Resolved"}
               IN /\ attachedAnswers' = ans
                  /\ attachedMeta' = meta
                  /\ blockingItems' = effectiveBlk
                  /\ renderedPasses' = ComputeRenderedPasses(effectiveBlk)
                  /\ effectiveStatus' = ComputeEffectiveStatus(effectiveBlk)
                  /\ diffRendered' = PrevIsComparable(prevRun, resolvedAsOf, runPolicy)
                  /\ diffStatus' = ComputeEffectiveStatus(effectiveBlk)
                  /\ lastOutcome' = "AnswersAccepted"
          ELSE /\ UNCHANGED <<blockingItems, attachedAnswers, attachedMeta,
                              renderedPasses, effectiveStatus, diffRendered, diffStatus>>
               /\ lastOutcome' = "AnswersRejected"
    /\ UNCHANGED <<calState, calCandidate, sessions, queryDate, resolvedAsOf,
                   priceDate, priceAsOf, priceAgeResult, f4Hash, runPolicy,
                   captureEpoch, prevRun, stage>>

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
    /\ diffStatus' = ComputeEffectiveStatus({"R_BLK"})
    /\ blockingItems' = {"R_BLK"}
    /\ attachedAnswers' = EmptyAnswers
    /\ attachedMeta' = NoAnswerMeta
    /\ renderedPasses' = ComputeRenderedPasses({"R_BLK"})
    /\ effectiveStatus' = ComputeEffectiveStatus({"R_BLK"})
    /\ lastOutcome' = "RepublishedNewerF4"
    /\ UNCHANGED <<calState, calCandidate, sessions, queryDate, resolvedAsOf,
                   priceDate, priceAsOf, priceAgeResult, prevRun, stage>>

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

AnswersBoundToCurrentF4 ==
    HasAttachedAnswers =>
        /\ stage = "Published"
        /\ attachedMeta.schema = AnswersSchemaVersion
        /\ attachedMeta.f4Hash = f4Hash
        /\ attachedMeta.withinMax
        /\ attachedMeta.knownOnly
        /\ attachedMeta.noDup
        /\ \A id \in ReviewItems : ValidSingleAnswer(attachedAnswers[id])

AnswersNeverUnblockOrFlipPass ==
    (stage = "Published") =>
        /\ "R_BLK" \in blockingItems
        /\ "CHP" \notin renderedPasses
        /\ effectiveStatus["CHP"] = "ReviewRequired"
        /\ diffStatus["CHP"] = "ReviewRequired"
        /\ "VAL" \in renderedPasses
        /\ effectiveStatus["VAL"] = "Pass"
        /\ diffStatus["VAL"] = "Pass"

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

NoStaleAnswersAfterF4Change ==
    /\ (lastOutcome = "RepublishedNewerF4" => ~HasAttachedAnswers)
    /\ (stage = "Published" => (captureEpoch >= 1 /\ runPolicy \in {1, 2}))

PublicationEpochMonotonic ==
    [][captureEpoch' >= captureEpoch]_vars
====
