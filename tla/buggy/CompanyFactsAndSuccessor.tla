---- MODULE CompanyFactsAndSuccessor ----
EXTENDS Naturals, FiniteSets

\* Buggy SEC Company Facts Extraction, Balance Fallback & Successor Bridge Model
\*
\* INJECTED BUG (Single-Fault Mutation):
\*   CheckContinuityGate accepts ANY non-empty subset of continuity clauses
\*   (clausesPresent /= {}) instead of requiring ALL ContinuityClauses
\*   (proves_continuity at src/sources/companyfacts/successor.rs:208-221).
\*   Violates SuccessorBridgeRequiresFullProof.

CONSTANTS
    PredCik,
    SuccCik,
    PredecessorAnnualEnd,
    PredecessorCutoff,
    SuccessionDate,
    SuccessorPeriodEnd,
    FutureDate

ASSUME
    /\ PredCik /= SuccCik
    /\ PredecessorAnnualEnd \in Nat
    /\ PredecessorAnnualEnd < PredecessorCutoff
    /\ PredecessorCutoff < SuccessionDate
    /\ SuccessionDate < SuccessorPeriodEnd
    /\ SuccessorPeriodEnd < FutureDate

ContinuityClauses == {"TxDate", "OneForOne", "Rule12g3a", "SameBasis"}
Receipts == {"SuccFacts", "PredFacts", "PredSubs"}

AnnualEvents == {
    "Base10K",
    "NonFinAmend",
    "FinAmend",
    "SameDayTie",
    "RestatementAt4",
    "FutureAmend"
}
NonRelianceEvents == {
    "None",
    "NoticeAt2",
    "NoticeAt3",
    "ResolvedOtherPeriodAt2",
    "ResolvedSamePeriodAt2",
    "FutureNotice"
}
XbrlUnitStates == {
    "ValidUSD",
    "MissingInAmend",
    "WrongUnit",
    "MixedCurrency",
    "DurationConflict"
}
StandardBalanceScenarios == {
    "XbrlCompleteInclLeases",
    "XbrlMissingHtmlFallback",
    "XbrlValueHtmlDisagrees",
    "HtmlMixedCurrency",
    "SeparateLeaseConflict",
    "UnreconciledClassifiedLease",
    "BadShares",
    "FutureBalanceOnly"
}
SuccessorBalanceScenarios == StandardBalanceScenarios \cup {"PredBalanceOnly"}
AllBalanceScenarios == SuccessorBalanceScenarios \cup {"None"}

ClauseConfigs == SUBSET ContinuityClauses
ReceiptConfigs == [Receipts -> BOOLEAN]

AllDates == {0, PredecessorAnnualEnd, PredecessorCutoff, SuccessionDate, SuccessorPeriodEnd, FutureDate}
FactStates == {"None", "Value", "Missing", "Conflict"}

VARIABLES
    mode,
    phase,
    asOf,
    stdReceiptValid,
    annualEvent,
    nonReliance,
    xbrlUnitState,
    predReportDate,
    predNonUsd,
    balanceScenario,
    selectedForm,
    selectedFiled,
    selectedReportDate,
    unboundNonReliance,
    nonFinAmendGap,
    restatedTrail,
    annualRecordState,
    annualCurrency,
    annualFieldState,
    annualSharesState,
    annualFactFiled,
    annualFactSourceForm,
    xbrlDebtPresent,
    htmlCurrencyMismatch,
    balOrigin,
    balPeriod,
    balCurrency,
    balDebtState,
    balDebtSource,
    balDebtIncludesLeases,
    balLeaseState,
    balLeaseAmount,
    balLeaseReconciled,
    balSharesValid,
    bridgeCikOk,
    notePathOk,
    clausesPresent,
    receiptsValid,
    succNonReliance,
    continuityVerified,
    receiptsVerified,
    succBalanceVerified,
    stitchedAnnualOrigin,
    stitchedBalanceOrigin,
    stitchedBalancePeriod,
    auditTrailAttached,
    verifiedPredGapEmitted,
    bridgeOutcome

vars == <<
    mode, phase, asOf, stdReceiptValid,
    annualEvent, nonReliance, xbrlUnitState, predReportDate, predNonUsd, balanceScenario,
    selectedForm, selectedFiled, selectedReportDate,
    unboundNonReliance, nonFinAmendGap, restatedTrail,
    annualRecordState, annualCurrency, annualFieldState, annualSharesState,
    annualFactFiled, annualFactSourceForm,
    xbrlDebtPresent, htmlCurrencyMismatch,
    balOrigin, balPeriod, balCurrency,
    balDebtState, balDebtSource, balDebtIncludesLeases,
    balLeaseState, balLeaseAmount, balLeaseReconciled, balSharesValid,
    bridgeCikOk, notePathOk, clausesPresent, receiptsValid, succNonReliance,
    continuityVerified, receiptsVerified, succBalanceVerified,
    stitchedAnnualOrigin, stitchedBalanceOrigin, stitchedBalancePeriod,
    auditTrailAttached, verifiedPredGapEmitted, bridgeOutcome
>>

EffectiveAsOf ==
    IF mode = "SuccessorReorg" THEN PredecessorCutoff ELSE asOf

CandidateAnnualFilings(ev, repDate) ==
    CASE ev = "Base10K" ->
            {[form |-> "10-K", filed |-> PredecessorAnnualEnd, reportDate |-> repDate]}
      [] ev = "NonFinAmend" ->
            {[form |-> "10-K", filed |-> PredecessorAnnualEnd, reportDate |-> repDate]}
      [] ev = "FinAmend" ->
            {[form |-> "10-K",   filed |-> PredecessorAnnualEnd, reportDate |-> repDate],
             [form |-> "10-K/A", filed |-> PredecessorCutoff,    reportDate |-> repDate]}
      [] ev = "RestatementAt4" ->
            {[form |-> "10-K",          filed |-> PredecessorAnnualEnd, reportDate |-> repDate],
             [form |-> "10-K-Restated", filed |-> SuccessorPeriodEnd,   reportDate |-> SuccessorPeriodEnd]}
      [] ev = "FutureAmend" ->
            {[form |-> "10-K",   filed |-> PredecessorAnnualEnd, reportDate |-> repDate],
             [form |-> "10-K/A", filed |-> FutureDate,           reportDate |-> repDate]}
      [] OTHER -> {}

NoticeDate(nr) ==
    CASE nr = "NoticeAt2"              -> PredecessorCutoff
      [] nr = "NoticeAt3"              -> SuccessionDate
      [] nr = "ResolvedOtherPeriodAt2" -> PredecessorCutoff
      [] nr = "ResolvedSamePeriodAt2"  -> PredecessorCutoff
      [] nr = "FutureNotice"           -> FutureDate
      [] OTHER                         -> 0

NoticeResolvedForPeriod(nr, targetPeriod) ==
    (nr = "ResolvedSamePeriodAt2") /\ (targetPeriod = PredecessorAnnualEnd)

AllReceiptsValid(rv) ==
    \A r \in Receipts : rv[r] = TRUE

Init ==
    /\ mode = "None"
    /\ phase = "Ready"
    /\ asOf = PredecessorCutoff
    /\ stdReceiptValid = TRUE
    /\ annualEvent = "Base10K"
    /\ nonReliance = "None"
    /\ xbrlUnitState = "ValidUSD"
    /\ predReportDate = PredecessorAnnualEnd
    /\ predNonUsd = FALSE
    /\ balanceScenario = "None"
    /\ selectedForm = "None"
    /\ selectedFiled = 0
    /\ selectedReportDate = 0
    /\ unboundNonReliance = FALSE
    /\ nonFinAmendGap = FALSE
    /\ restatedTrail = FALSE
    /\ annualRecordState = "None"
    /\ annualCurrency = "None"
    /\ annualFieldState = "None"
    /\ annualSharesState = "None"
    /\ annualFactFiled = 0
    /\ annualFactSourceForm = "None"
    /\ xbrlDebtPresent = FALSE
    /\ htmlCurrencyMismatch = FALSE
    /\ balOrigin = "None"
    /\ balPeriod = 0
    /\ balCurrency = "None"
    /\ balDebtState = "None"
    /\ balDebtSource = "None"
    /\ balDebtIncludesLeases = FALSE
    /\ balLeaseState = "None"
    /\ balLeaseAmount = 0
    /\ balLeaseReconciled = FALSE
    /\ balSharesValid = FALSE
    /\ bridgeCikOk = FALSE
    /\ notePathOk = FALSE
    /\ clausesPresent = {}
    /\ receiptsValid = [r \in Receipts |-> FALSE]
    /\ succNonReliance = FALSE
    /\ continuityVerified = FALSE
    /\ receiptsVerified = FALSE
    /\ succBalanceVerified = FALSE
    /\ stitchedAnnualOrigin = "None"
    /\ stitchedBalanceOrigin = "None"
    /\ stitchedBalancePeriod = 0
    /\ auditTrailAttached = FALSE
    /\ verifiedPredGapEmitted = FALSE
    /\ bridgeOutcome = "None"

SelectWorkflow(m, startAsOf) ==
    /\ phase = "Ready"
    /\ m \in {"Standard", "SuccessorReorg"}
    /\ startAsOf \in {PredecessorCutoff, SuccessorPeriodEnd}
    /\ mode' = m
    /\ asOf' = startAsOf
    /\ phase' = IF m = "Standard" THEN "StageStandardAnnual" ELSE "StageSuccessorEvidence"
    /\ UNCHANGED <<
        stdReceiptValid,
        annualEvent, nonReliance, xbrlUnitState, predReportDate, predNonUsd, balanceScenario,
        selectedForm, selectedFiled, selectedReportDate,
        unboundNonReliance, nonFinAmendGap, restatedTrail,
        annualRecordState, annualCurrency, annualFieldState, annualSharesState,
        annualFactFiled, annualFactSourceForm,
        xbrlDebtPresent, htmlCurrencyMismatch,
        balOrigin, balPeriod, balCurrency,
        balDebtState, balDebtSource, balDebtIncludesLeases,
        balLeaseState, balLeaseAmount, balLeaseReconciled, balSharesValid,
        bridgeCikOk, notePathOk, clausesPresent, receiptsValid, succNonReliance,
        continuityVerified, receiptsVerified, succBalanceVerified,
        stitchedAnnualOrigin, stitchedBalanceOrigin, stitchedBalancePeriod,
        auditTrailAttached, verifiedPredGapEmitted, bridgeOutcome
       >>

ArriveStandardAnnual(rcptOk, ev, nr, unitSt) ==
    /\ mode = "Standard"
    /\ phase = "StageStandardAnnual"
    /\ rcptOk \in BOOLEAN
    /\ ev \in IF rcptOk THEN AnnualEvents ELSE {"Base10K"}
    /\ nr \in IF rcptOk THEN NonRelianceEvents ELSE {"None"}
    /\ unitSt \in IF rcptOk THEN XbrlUnitStates ELSE {"ValidUSD"}
    /\ (unitSt = "MissingInAmend") => (ev = "FinAmend")
    /\ stdReceiptValid' = rcptOk
    /\ annualEvent' = ev
    /\ nonReliance' = nr
    /\ xbrlUnitState' = unitSt
    /\ predReportDate' = PredecessorAnnualEnd
    /\ predNonUsd' = FALSE
    /\ IF rcptOk THEN
           /\ bridgeOutcome' = "None"
           /\ phase' = "SelectAnnual"
       ELSE
           /\ bridgeOutcome' = "IntegrityError"
           /\ phase' = "Done"
    /\ UNCHANGED <<
        mode, asOf, balanceScenario,
        selectedForm, selectedFiled, selectedReportDate,
        unboundNonReliance, nonFinAmendGap, restatedTrail,
        annualRecordState, annualCurrency, annualFieldState, annualSharesState,
        annualFactFiled, annualFactSourceForm,
        xbrlDebtPresent, htmlCurrencyMismatch,
        balOrigin, balPeriod, balCurrency,
        balDebtState, balDebtSource, balDebtIncludesLeases,
        balLeaseState, balLeaseAmount, balLeaseReconciled, balSharesValid,
        bridgeCikOk, notePathOk, clausesPresent, receiptsValid, succNonReliance,
        continuityVerified, receiptsVerified, succBalanceVerified,
        stitchedAnnualOrigin, stitchedBalanceOrigin, stitchedBalancePeriod,
        auditTrailAttached, verifiedPredGapEmitted
       >>

SelectAnnualFiling ==
    /\ phase = "SelectAnnual"
    /\ LET effAsOf == EffectiveAsOf
           outOfBounds == (mode = "SuccessorReorg" /\ predReportDate >= SuccessionDate)
           eligible ==
               IF outOfBounds \/ annualEvent = "SameDayTie" THEN {}
               ELSE {f \in CandidateAnnualFilings(annualEvent, predReportDate) :
                         f.filed <= effAsOf}
           chosen ==
               IF eligible = {} THEN
                   [form |-> "None", filed |-> 0, reportDate |-> 0]
               ELSE
                   CHOOSE f \in eligible : \A o \in eligible : f.filed >= o.filed
           nDate == NoticeDate(nonReliance)
           unr ==
               /\ chosen.form /= "None"
               /\ nDate > chosen.filed
               /\ nDate <= effAsOf
               /\ ~NoticeResolvedForPeriod(nonReliance, predReportDate)
       IN
       /\ selectedForm' = chosen.form
       /\ selectedFiled' = chosen.filed
       /\ selectedReportDate' = chosen.reportDate
       /\ unboundNonReliance' = unr
       /\ nonFinAmendGap' = (~outOfBounds /\ annualEvent = "NonFinAmend")
       /\ restatedTrail' = (chosen.form = "10-K-Restated")
       /\ phase' = "MapAnnual"
    /\ UNCHANGED <<
        mode, asOf, stdReceiptValid,
        annualEvent, nonReliance, xbrlUnitState, predReportDate, predNonUsd, balanceScenario,
        annualRecordState, annualCurrency, annualFieldState, annualSharesState,
        annualFactFiled, annualFactSourceForm,
        xbrlDebtPresent, htmlCurrencyMismatch,
        balOrigin, balPeriod, balCurrency,
        balDebtState, balDebtSource, balDebtIncludesLeases,
        balLeaseState, balLeaseAmount, balLeaseReconciled, balSharesValid,
        bridgeCikOk, notePathOk, clausesPresent, receiptsValid, succNonReliance,
        continuityVerified, receiptsVerified, succBalanceVerified,
        stitchedAnnualOrigin, stitchedBalanceOrigin, stitchedBalancePeriod,
        auditTrailAttached, verifiedPredGapEmitted, bridgeOutcome
       >>

MapAnnualFields ==
    /\ phase = "MapAnnual"
    /\ IF selectedForm = "None" THEN
           /\ annualRecordState' = "None"
           /\ annualCurrency' = "None"
           /\ annualFieldState' = "None"
           /\ annualSharesState' = "None"
           /\ annualFactFiled' = 0
           /\ annualFactSourceForm' = "None"
       ELSE
           LET curr ==
                   IF xbrlUnitState = "MixedCurrency" THEN "UNK"
                   ELSE IF predNonUsd THEN "EUR"
                   ELSE "USD"
               fState ==
                   IF unboundNonReliance THEN "Missing"
                   ELSE IF xbrlUnitState = "DurationConflict" THEN "Conflict"
                   ELSE IF xbrlUnitState \in {"MixedCurrency", "WrongUnit"} THEN "Missing"
                   ELSE IF xbrlUnitState = "MissingInAmend" /\ selectedForm = "10-K/A" THEN "Missing"
                   ELSE "Value"
               sState ==
                   IF unboundNonReliance THEN "Missing"
                   ELSE IF xbrlUnitState = "DurationConflict" THEN "Conflict"
                   ELSE IF xbrlUnitState = "WrongUnit" THEN "Missing"
                   ELSE IF xbrlUnitState = "MissingInAmend" /\ selectedForm = "10-K/A" THEN "Missing"
                   ELSE "Value"
           IN
           /\ annualRecordState' = "Emitted"
           /\ annualCurrency' = curr
           /\ annualFieldState' = fState
           /\ annualSharesState' = sState
           /\ annualFactFiled' = IF fState = "Value" THEN selectedFiled ELSE 0
           /\ annualFactSourceForm' = IF fState = "Value" THEN selectedForm ELSE "None"
    /\ phase' =
           IF mode = "Standard" THEN "StageBalance"
           ELSE "BridgeStitch"
    /\ UNCHANGED <<
        mode, asOf, stdReceiptValid,
        annualEvent, nonReliance, xbrlUnitState, predReportDate, predNonUsd, balanceScenario,
        selectedForm, selectedFiled, selectedReportDate,
        unboundNonReliance, nonFinAmendGap, restatedTrail,
        xbrlDebtPresent, htmlCurrencyMismatch,
        balOrigin, balPeriod, balCurrency,
        balDebtState, balDebtSource, balDebtIncludesLeases,
        balLeaseState, balLeaseAmount, balLeaseReconciled, balSharesValid,
        bridgeCikOk, notePathOk, clausesPresent, receiptsValid, succNonReliance,
        continuityVerified, receiptsVerified, succBalanceVerified,
        stitchedAnnualOrigin, stitchedBalanceOrigin, stitchedBalancePeriod,
        auditTrailAttached, verifiedPredGapEmitted, bridgeOutcome
       >>

ArriveBalanceEvidence(sc) ==
    /\ phase = "StageBalance"
    /\ sc \in IF mode = "Standard" THEN StandardBalanceScenarios ELSE SuccessorBalanceScenarios
    /\ balanceScenario' = sc
    /\ phase' = "BalanceXbrl"
    /\ UNCHANGED <<
        mode, asOf, stdReceiptValid,
        annualEvent, nonReliance, xbrlUnitState, predReportDate, predNonUsd,
        selectedForm, selectedFiled, selectedReportDate,
        unboundNonReliance, nonFinAmendGap, restatedTrail,
        annualRecordState, annualCurrency, annualFieldState, annualSharesState,
        annualFactFiled, annualFactSourceForm,
        xbrlDebtPresent, htmlCurrencyMismatch,
        balOrigin, balPeriod, balCurrency,
        balDebtState, balDebtSource, balDebtIncludesLeases,
        balLeaseState, balLeaseAmount, balLeaseReconciled, balSharesValid,
        bridgeCikOk, notePathOk, clausesPresent, receiptsValid, succNonReliance,
        continuityVerified, receiptsVerified, succBalanceVerified,
        stitchedAnnualOrigin, stitchedBalanceOrigin, stitchedBalancePeriod,
        auditTrailAttached, verifiedPredGapEmitted, bridgeOutcome
       >>

BuildBalanceXbrl ==
    /\ phase = "BalanceXbrl"
    /\ LET candPeriod ==
               IF balanceScenario = "FutureBalanceOnly" THEN FutureDate
               ELSE IF mode = "SuccessorReorg" THEN SuccessorPeriodEnd
               ELSE PredecessorAnnualEnd
           balBlockedByNonReliance ==
               IF mode = "Standard" THEN unboundNonReliance ELSE succNonReliance
       IN
       IF balBlockedByNonReliance
          \/ candPeriod > asOf
          \/ balanceScenario = "HtmlMixedCurrency"
          \/ (mode = "SuccessorReorg" /\ balanceScenario = "PredBalanceOnly")
       THEN
           /\ xbrlDebtPresent' = FALSE
           /\ htmlCurrencyMismatch' = (balanceScenario = "HtmlMixedCurrency")
           /\ balOrigin' = "None"
           /\ balPeriod' = 0
           /\ balCurrency' = "None"
           /\ balDebtState' = "None"
           /\ balDebtSource' = "None"
           /\ balDebtIncludesLeases' = FALSE
           /\ balLeaseState' = "None"
           /\ balLeaseAmount' = 0
           /\ balLeaseReconciled' = FALSE
           /\ balSharesValid' = FALSE
       ELSE
           LET origin == IF mode = "SuccessorReorg" THEN "Successor" ELSE "Standard"
               hasXbrlDebt == (balanceScenario /= "XbrlMissingHtmlFallback")
               inclLeases == balanceScenario \in {
                   "XbrlCompleteInclLeases", "SeparateLeaseConflict", "BadShares"
               }
           IN
           /\ xbrlDebtPresent' = hasXbrlDebt
           /\ htmlCurrencyMismatch' = FALSE
           /\ balOrigin' = origin
           /\ balPeriod' = candPeriod
           /\ balCurrency' = "USD"
           /\ balDebtState' = IF hasXbrlDebt THEN "Value" ELSE "Missing"
           /\ balDebtSource' = IF hasXbrlDebt THEN "XBRL" ELSE "None"
           /\ balDebtIncludesLeases' = inclLeases
           /\ balLeaseState' = IF inclLeases THEN "Value" ELSE "Missing"
           /\ balLeaseAmount' = 0
           /\ balLeaseReconciled' = FALSE
           /\ balSharesValid' = (balanceScenario /= "BadShares")
    /\ phase' = "BalanceAugment"
    /\ UNCHANGED <<
        mode, asOf, stdReceiptValid,
        annualEvent, nonReliance, xbrlUnitState, predReportDate, predNonUsd, balanceScenario,
        selectedForm, selectedFiled, selectedReportDate,
        unboundNonReliance, nonFinAmendGap, restatedTrail,
        annualRecordState, annualCurrency, annualFieldState, annualSharesState,
        annualFactFiled, annualFactSourceForm,
        bridgeCikOk, notePathOk, clausesPresent, receiptsValid, succNonReliance,
        continuityVerified, receiptsVerified, succBalanceVerified,
        stitchedAnnualOrigin, stitchedBalanceOrigin, stitchedBalancePeriod,
        auditTrailAttached, verifiedPredGapEmitted, bridgeOutcome
       >>

AugmentBalanceHtml ==
    /\ phase = "BalanceAugment"
    /\ IF balOrigin = "None" THEN
           UNCHANGED <<
               balDebtState, balDebtSource, balDebtIncludesLeases,
               balLeaseState, balLeaseAmount, balLeaseReconciled
           >>
       ELSE IF balanceScenario = "XbrlMissingHtmlFallback" THEN
           /\ balDebtState' = "Value"
           /\ balDebtSource' = "HtmlNote"
           /\ balDebtIncludesLeases' = FALSE
           /\ balLeaseState' = "Value"
           /\ balLeaseAmount' = 1
           /\ balLeaseReconciled' = TRUE
       ELSE IF balanceScenario = "SeparateLeaseConflict" THEN
           /\ UNCHANGED <<balDebtState, balDebtSource, balDebtIncludesLeases>>
           /\ balLeaseState' = "Conflict"
           /\ balLeaseAmount' = 0
           /\ balLeaseReconciled' = FALSE
       ELSE
           UNCHANGED <<
               balDebtState, balDebtSource, balDebtIncludesLeases,
               balLeaseState, balLeaseAmount, balLeaseReconciled
           >>
    /\ phase' = IF mode = "Standard" THEN "FinishStandard" ELSE "ValidateSuccBal"
    /\ UNCHANGED <<
        mode, asOf, stdReceiptValid,
        annualEvent, nonReliance, xbrlUnitState, predReportDate, predNonUsd, balanceScenario,
        selectedForm, selectedFiled, selectedReportDate,
        unboundNonReliance, nonFinAmendGap, restatedTrail,
        annualRecordState, annualCurrency, annualFieldState, annualSharesState,
        annualFactFiled, annualFactSourceForm,
        xbrlDebtPresent, htmlCurrencyMismatch,
        balOrigin, balPeriod, balCurrency, balSharesValid,
        bridgeCikOk, notePathOk, clausesPresent, receiptsValid, succNonReliance,
        continuityVerified, receiptsVerified, succBalanceVerified,
        stitchedAnnualOrigin, stitchedBalanceOrigin, stitchedBalancePeriod,
        auditTrailAttached, verifiedPredGapEmitted, bridgeOutcome
       >>

FinishStandard ==
    /\ mode = "Standard"
    /\ phase = "FinishStandard"
    /\ phase' = "Done"
    /\ UNCHANGED <<
        mode, asOf, stdReceiptValid,
        annualEvent, nonReliance, xbrlUnitState, predReportDate, predNonUsd, balanceScenario,
        selectedForm, selectedFiled, selectedReportDate,
        unboundNonReliance, nonFinAmendGap, restatedTrail,
        annualRecordState, annualCurrency, annualFieldState, annualSharesState,
        annualFactFiled, annualFactSourceForm,
        xbrlDebtPresent, htmlCurrencyMismatch,
        balOrigin, balPeriod, balCurrency,
        balDebtState, balDebtSource, balDebtIncludesLeases,
        balLeaseState, balLeaseAmount, balLeaseReconciled, balSharesValid,
        bridgeCikOk, notePathOk, clausesPresent, receiptsValid, succNonReliance,
        continuityVerified, receiptsVerified, succBalanceVerified,
        stitchedAnnualOrigin, stitchedBalanceOrigin, stitchedBalancePeriod,
        auditTrailAttached, verifiedPredGapEmitted, bridgeOutcome
       >>

StageSuccessorEvidence(cikOk, pathOk, clauses, rv, sNr) ==
    /\ mode = "SuccessorReorg"
    /\ phase = "StageSuccessorEvidence"
    /\ cikOk \in BOOLEAN
    /\ pathOk \in BOOLEAN
    /\ clauses \in ClauseConfigs
    /\ rv \in ReceiptConfigs
    /\ sNr \in IF (cikOk /\ pathOk /\ clauses /= {} /\ AllReceiptsValid(rv))
               THEN BOOLEAN ELSE {FALSE}
    /\ bridgeCikOk' = cikOk
    /\ notePathOk' = pathOk
    /\ clausesPresent' = clauses
    /\ receiptsValid' = rv
    /\ succNonReliance' = sNr
    /\ phase' = "CheckContinuity"
    /\ UNCHANGED <<
        mode, asOf, stdReceiptValid,
        annualEvent, nonReliance, xbrlUnitState, predReportDate, predNonUsd, balanceScenario,
        selectedForm, selectedFiled, selectedReportDate,
        unboundNonReliance, nonFinAmendGap, restatedTrail,
        annualRecordState, annualCurrency, annualFieldState, annualSharesState,
        annualFactFiled, annualFactSourceForm,
        xbrlDebtPresent, htmlCurrencyMismatch,
        balOrigin, balPeriod, balCurrency,
        balDebtState, balDebtSource, balDebtIncludesLeases,
        balLeaseState, balLeaseAmount, balLeaseReconciled, balSharesValid,
        continuityVerified, receiptsVerified, succBalanceVerified,
        stitchedAnnualOrigin, stitchedBalanceOrigin, stitchedBalancePeriod,
        auditTrailAttached, verifiedPredGapEmitted, bridgeOutcome
       >>

\* BUG: Accepts ANY non-empty subset of continuity clauses instead of ALL ContinuityClauses!
CheckContinuityGate ==
    /\ mode = "SuccessorReorg"
    /\ phase = "CheckContinuity"
    /\ IF bridgeCikOk
          /\ asOf >= SuccessorPeriodEnd
          /\ notePathOk
          /\ clausesPresent /= {}
       THEN
           /\ continuityVerified' = TRUE
           /\ bridgeOutcome' = "None"
           /\ phase' = "CheckReceipts"
       ELSE
           /\ continuityVerified' = FALSE
           /\ bridgeOutcome' = "Skipped"
           /\ phase' = "Done"
    /\ UNCHANGED <<
        mode, asOf, stdReceiptValid,
        annualEvent, nonReliance, xbrlUnitState, predReportDate, predNonUsd, balanceScenario,
        selectedForm, selectedFiled, selectedReportDate,
        unboundNonReliance, nonFinAmendGap, restatedTrail,
        annualRecordState, annualCurrency, annualFieldState, annualSharesState,
        annualFactFiled, annualFactSourceForm,
        xbrlDebtPresent, htmlCurrencyMismatch,
        balOrigin, balPeriod, balCurrency,
        balDebtState, balDebtSource, balDebtIncludesLeases,
        balLeaseState, balLeaseAmount, balLeaseReconciled, balSharesValid,
        bridgeCikOk, notePathOk, clausesPresent, receiptsValid, succNonReliance,
        receiptsVerified, succBalanceVerified,
        stitchedAnnualOrigin, stitchedBalanceOrigin, stitchedBalancePeriod,
        auditTrailAttached, verifiedPredGapEmitted
       >>

CheckReceiptsGate ==
    /\ mode = "SuccessorReorg"
    /\ phase = "CheckReceipts"
    /\ IF AllReceiptsValid(receiptsValid) THEN
           /\ receiptsVerified' = TRUE
           /\ bridgeOutcome' = "None"
           /\ phase' = "StageBalance"
       ELSE
           /\ receiptsVerified' = FALSE
           /\ bridgeOutcome' = "IntegrityError"
           /\ phase' = "Done"
    /\ UNCHANGED <<
        mode, asOf, stdReceiptValid,
        annualEvent, nonReliance, xbrlUnitState, predReportDate, predNonUsd, balanceScenario,
        selectedForm, selectedFiled, selectedReportDate,
        unboundNonReliance, nonFinAmendGap, restatedTrail,
        annualRecordState, annualCurrency, annualFieldState, annualSharesState,
        annualFactFiled, annualFactSourceForm,
        xbrlDebtPresent, htmlCurrencyMismatch,
        balOrigin, balPeriod, balCurrency,
        balDebtState, balDebtSource, balDebtIncludesLeases,
        balLeaseState, balLeaseAmount, balLeaseReconciled, balSharesValid,
        bridgeCikOk, notePathOk, clausesPresent, receiptsValid, succNonReliance,
        continuityVerified, succBalanceVerified,
        stitchedAnnualOrigin, stitchedBalanceOrigin, stitchedBalancePeriod,
        auditTrailAttached, verifiedPredGapEmitted
       >>

ValidateSuccessorBalance ==
    /\ mode = "SuccessorReorg"
    /\ phase = "ValidateSuccBal"
    /\ IF balOrigin = "Successor"
          /\ balPeriod = SuccessorPeriodEnd
          /\ balCurrency = "USD"
          /\ balSharesValid
          /\ ~succNonReliance
       THEN
           /\ succBalanceVerified' = TRUE
           /\ bridgeOutcome' = "None"
           /\ phase' = "StagePredAnnual"
       ELSE
           /\ succBalanceVerified' = FALSE
           /\ bridgeOutcome' = "Skipped"
           /\ phase' = "Done"
    /\ UNCHANGED <<
        mode, asOf, stdReceiptValid,
        annualEvent, nonReliance, xbrlUnitState, predReportDate, predNonUsd, balanceScenario,
        selectedForm, selectedFiled, selectedReportDate,
        unboundNonReliance, nonFinAmendGap, restatedTrail,
        annualRecordState, annualCurrency, annualFieldState, annualSharesState,
        annualFactFiled, annualFactSourceForm,
        xbrlDebtPresent, htmlCurrencyMismatch,
        balOrigin, balPeriod, balCurrency,
        balDebtState, balDebtSource, balDebtIncludesLeases,
        balLeaseState, balLeaseAmount, balLeaseReconciled, balSharesValid,
        bridgeCikOk, notePathOk, clausesPresent, receiptsValid, succNonReliance,
        continuityVerified, receiptsVerified,
        stitchedAnnualOrigin, stitchedBalanceOrigin, stitchedBalancePeriod,
        auditTrailAttached, verifiedPredGapEmitted
       >>

StagePredecessorAnnual(ev, nr, repDate, nonUsd) ==
    /\ mode = "SuccessorReorg"
    /\ phase = "StagePredAnnual"
    /\ ev \in {"Base10K", "FinAmend", "SameDayTie", "FutureAmend"}
    /\ nr \in {"None", "NoticeAt2", "FutureNotice"}
    /\ repDate \in {PredecessorAnnualEnd, SuccessionDate}
    /\ nonUsd \in BOOLEAN
    /\ annualEvent' = ev
    /\ nonReliance' = nr
    /\ xbrlUnitState' = "ValidUSD"
    /\ predReportDate' = repDate
    /\ predNonUsd' = nonUsd
    /\ phase' = "SelectAnnual"
    /\ UNCHANGED <<
        mode, asOf, stdReceiptValid, balanceScenario,
        selectedForm, selectedFiled, selectedReportDate,
        unboundNonReliance, nonFinAmendGap, restatedTrail,
        annualRecordState, annualCurrency, annualFieldState, annualSharesState,
        annualFactFiled, annualFactSourceForm,
        xbrlDebtPresent, htmlCurrencyMismatch,
        balOrigin, balPeriod, balCurrency,
        balDebtState, balDebtSource, balDebtIncludesLeases,
        balLeaseState, balLeaseAmount, balLeaseReconciled, balSharesValid,
        bridgeCikOk, notePathOk, clausesPresent, receiptsValid, succNonReliance,
        continuityVerified, receiptsVerified, succBalanceVerified,
        stitchedAnnualOrigin, stitchedBalanceOrigin, stitchedBalancePeriod,
        auditTrailAttached, verifiedPredGapEmitted, bridgeOutcome
       >>

StitchSuccessorHistory ==
    /\ mode = "SuccessorReorg"
    /\ phase = "BridgeStitch"
    /\ IF annualRecordState = "Emitted"
          /\ predReportDate = PredecessorAnnualEnd
          /\ annualCurrency = "USD"
          /\ ~unboundNonReliance
          /\ ~succNonReliance
          /\ annualFieldState = "Value"
          /\ succBalanceVerified
       THEN
           /\ stitchedAnnualOrigin' = "Predecessor"
           /\ stitchedBalanceOrigin' = balOrigin
           /\ stitchedBalancePeriod' = balPeriod
           /\ auditTrailAttached' = TRUE
           /\ verifiedPredGapEmitted' = TRUE
           /\ bridgeOutcome' = "Stitched"
           /\ phase' = "Done"
       ELSE
           /\ stitchedAnnualOrigin' = "None"
           /\ stitchedBalanceOrigin' = "None"
           /\ stitchedBalancePeriod' = 0
           /\ auditTrailAttached' = FALSE
           /\ verifiedPredGapEmitted' = FALSE
           /\ bridgeOutcome' = "Skipped"
           /\ phase' = "Done"
    /\ UNCHANGED <<
        mode, asOf, stdReceiptValid,
        annualEvent, nonReliance, xbrlUnitState, predReportDate, predNonUsd, balanceScenario,
        selectedForm, selectedFiled, selectedReportDate,
        unboundNonReliance, nonFinAmendGap, restatedTrail,
        annualRecordState, annualCurrency, annualFieldState, annualSharesState,
        annualFactFiled, annualFactSourceForm,
        xbrlDebtPresent, htmlCurrencyMismatch,
        balOrigin, balPeriod, balCurrency,
        balDebtState, balDebtSource, balDebtIncludesLeases,
        balLeaseState, balLeaseAmount, balLeaseReconciled, balSharesValid,
        bridgeCikOk, notePathOk, clausesPresent, receiptsValid, succNonReliance,
        continuityVerified, receiptsVerified, succBalanceVerified
       >>

AdvanceAsOfStandard ==
    /\ mode = "Standard"
    /\ phase = "Done"
    /\ asOf < SuccessorPeriodEnd
    /\ asOf' = SuccessorPeriodEnd
    /\ phase' = IF stdReceiptValid THEN "SelectAnnual" ELSE "Done"
    /\ selectedForm' = "None"
    /\ selectedFiled' = 0
    /\ selectedReportDate' = 0
    /\ unboundNonReliance' = FALSE
    /\ nonFinAmendGap' = FALSE
    /\ restatedTrail' = FALSE
    /\ annualRecordState' = "None"
    /\ annualCurrency' = "None"
    /\ annualFieldState' = "None"
    /\ annualSharesState' = "None"
    /\ annualFactFiled' = 0
    /\ annualFactSourceForm' = "None"
    /\ xbrlDebtPresent' = FALSE
    /\ htmlCurrencyMismatch' = FALSE
    /\ balOrigin' = "None"
    /\ balPeriod' = 0
    /\ balCurrency' = "None"
    /\ balDebtState' = "None"
    /\ balDebtSource' = "None"
    /\ balDebtIncludesLeases' = FALSE
    /\ balLeaseState' = "None"
    /\ balLeaseAmount' = 0
    /\ balLeaseReconciled' = FALSE
    /\ balSharesValid' = FALSE
    /\ UNCHANGED <<
        mode, stdReceiptValid, annualEvent, nonReliance, xbrlUnitState, predReportDate, predNonUsd,
        balanceScenario,
        bridgeCikOk, notePathOk, clausesPresent, receiptsValid, succNonReliance,
        continuityVerified, receiptsVerified, succBalanceVerified,
        stitchedAnnualOrigin, stitchedBalanceOrigin, stitchedBalancePeriod,
        auditTrailAttached, verifiedPredGapEmitted, bridgeOutcome
       >>

AdvanceAsOfSuccessor ==
    /\ mode = "SuccessorReorg"
    /\ phase = "Done"
    /\ asOf < SuccessorPeriodEnd
    /\ asOf' = SuccessorPeriodEnd
    /\ phase' = "CheckContinuity"
    /\ bridgeOutcome' = "None"
    /\ continuityVerified' = FALSE
    /\ receiptsVerified' = FALSE
    /\ succBalanceVerified' = FALSE
    /\ UNCHANGED <<
        mode, stdReceiptValid, annualEvent, nonReliance, xbrlUnitState, predReportDate, predNonUsd,
        balanceScenario,
        selectedForm, selectedFiled, selectedReportDate,
        unboundNonReliance, nonFinAmendGap, restatedTrail,
        annualRecordState, annualCurrency, annualFieldState, annualSharesState,
        annualFactFiled, annualFactSourceForm,
        xbrlDebtPresent, htmlCurrencyMismatch,
        balOrigin, balPeriod, balCurrency,
        balDebtState, balDebtSource, balDebtIncludesLeases,
        balLeaseState, balLeaseAmount, balLeaseReconciled, balSharesValid,
        bridgeCikOk, notePathOk, clausesPresent, receiptsValid, succNonReliance,
        stitchedAnnualOrigin, stitchedBalanceOrigin, stitchedBalancePeriod,
        auditTrailAttached, verifiedPredGapEmitted
       >>

DoneStutter ==
    /\ phase = "Done"
    /\ asOf = SuccessorPeriodEnd
    /\ UNCHANGED vars

Progress ==
    \/ \E m \in {"Standard", "SuccessorReorg"}, d \in {PredecessorCutoff, SuccessorPeriodEnd} :
         SelectWorkflow(m, d)
    \/ \E rcptOk \in BOOLEAN, ev \in AnnualEvents, nr \in NonRelianceEvents, u \in XbrlUnitStates :
         ArriveStandardAnnual(rcptOk, ev, nr, u)
    \/ SelectAnnualFiling
    \/ MapAnnualFields
    \/ \E sc \in SuccessorBalanceScenarios : ArriveBalanceEvidence(sc)
    \/ BuildBalanceXbrl
    \/ AugmentBalanceHtml
    \/ FinishStandard
    \/ \E cOk \in BOOLEAN, pOk \in BOOLEAN, cl \in ClauseConfigs, rv \in ReceiptConfigs, sNr \in BOOLEAN :
         StageSuccessorEvidence(cOk, pOk, cl, rv, sNr)
    \/ CheckContinuityGate
    \/ CheckReceiptsGate
    \/ ValidateSuccessorBalance
    \/ \E ev \in {"Base10K", "FinAmend", "SameDayTie", "FutureAmend"},
          nr \in {"None", "NoticeAt2", "FutureNotice"},
          rd \in {PredecessorAnnualEnd, SuccessionDate},
          nu \in BOOLEAN :
         StagePredecessorAnnual(ev, nr, rd, nu)
    \/ StitchSuccessorHistory
    \/ AdvanceAsOfStandard
    \/ AdvanceAsOfSuccessor

Next == Progress \/ DoneStutter

Spec == Init /\ [][Next]_vars
LiveSpec == Spec /\ WF_vars(Progress)

TypeOK ==
    /\ mode \in {"None", "Standard", "SuccessorReorg"}
    /\ phase \in {
        "Ready", "StageStandardAnnual", "StageSuccessorEvidence",
        "CheckContinuity", "CheckReceipts",
        "SelectAnnual", "MapAnnual",
        "StageBalance", "BalanceXbrl", "BalanceAugment",
        "FinishStandard", "ValidateSuccBal", "StagePredAnnual",
        "BridgeStitch", "Done"
       }
    /\ asOf \in {PredecessorCutoff, SuccessorPeriodEnd}
    /\ stdReceiptValid \in BOOLEAN
    /\ annualEvent \in AnnualEvents
    /\ nonReliance \in NonRelianceEvents
    /\ xbrlUnitState \in XbrlUnitStates
    /\ predReportDate \in {PredecessorAnnualEnd, SuccessionDate}
    /\ predNonUsd \in BOOLEAN
    /\ balanceScenario \in AllBalanceScenarios
    /\ selectedForm \in {"None", "10-K", "10-K/A", "10-K-Restated"}
    /\ selectedFiled \in AllDates
    /\ selectedReportDate \in AllDates
    /\ unboundNonReliance \in BOOLEAN
    /\ nonFinAmendGap \in BOOLEAN
    /\ restatedTrail \in BOOLEAN
    /\ annualRecordState \in {"None", "Emitted"}
    /\ annualCurrency \in {"None", "USD", "EUR", "UNK"}
    /\ annualFieldState \in FactStates
    /\ annualSharesState \in FactStates
    /\ annualFactFiled \in AllDates
    /\ annualFactSourceForm \in {"None", "10-K", "10-K/A", "10-K-Restated"}
    /\ xbrlDebtPresent \in BOOLEAN
    /\ htmlCurrencyMismatch \in BOOLEAN
    /\ balOrigin \in {"None", "Standard", "Successor", "Predecessor"}
    /\ balPeriod \in AllDates
    /\ balCurrency \in {"None", "USD", "EUR"}
    /\ balDebtState \in FactStates
    /\ balDebtSource \in {"None", "XBRL", "HtmlNote"}
    /\ balDebtIncludesLeases \in BOOLEAN
    /\ balLeaseState \in FactStates
    /\ balLeaseAmount \in {0, 1}
    /\ balLeaseReconciled \in BOOLEAN
    /\ balSharesValid \in BOOLEAN
    /\ bridgeCikOk \in BOOLEAN
    /\ notePathOk \in BOOLEAN
    /\ clausesPresent \subseteq ContinuityClauses
    /\ receiptsValid \in [Receipts -> BOOLEAN]
    /\ succNonReliance \in BOOLEAN
    /\ continuityVerified \in BOOLEAN
    /\ receiptsVerified \in BOOLEAN
    /\ succBalanceVerified \in BOOLEAN
    /\ stitchedAnnualOrigin \in {"None", "Predecessor", "Successor"}
    /\ stitchedBalanceOrigin \in {"None", "Standard", "Successor", "Predecessor"}
    /\ stitchedBalancePeriod \in AllDates
    /\ auditTrailAttached \in BOOLEAN
    /\ verifiedPredGapEmitted \in BOOLEAN
    /\ bridgeOutcome \in {"None", "Stitched", "Skipped", "IntegrityError"}

NoFutureFilingLeak ==
    /\ selectedFiled <= EffectiveAsOf
    /\ annualFactFiled <= EffectiveAsOf
    /\ (balOrigin /= "None") => (balPeriod <= asOf)
    /\ (nonReliance = "FutureNotice") => ~unboundNonReliance
    /\ (balanceScenario = "FutureBalanceOnly") => (balOrigin = "None")

NonRelianceWithholdsUnverifiedData ==
    /\ unboundNonReliance =>
         /\ annualFieldState /= "Value"
         /\ annualSharesState /= "Value"
         /\ (mode = "Standard") => (balOrigin = "None")
    /\ succNonReliance => (balOrigin = "None" /\ bridgeOutcome /= "Stitched")
    /\ (phase \in {"StageBalance", "BalanceXbrl", "BalanceAugment", "FinishStandard", "BridgeStitch", "Done"}
        /\ selectedForm /= "None"
        /\ NoticeDate(nonReliance) > selectedFiled
        /\ NoticeDate(nonReliance) <= EffectiveAsOf
        /\ ~NoticeResolvedForPeriod(nonReliance, predReportDate))
       => (unboundNonReliance /\ annualFieldState /= "Value" /\ annualSharesState /= "Value")
    /\ (phase \in {"StageBalance", "BalanceXbrl", "BalanceAugment", "FinishStandard", "Done"}
        /\ mode = "Standard"
        /\ annualEvent = "Base10K"
        /\ nonReliance = "ResolvedSamePeriodAt2")
       => ~unboundNonReliance

AmendmentAndUnitIntegrity ==
    /\ (annualFieldState = "Value") => (annualFactSourceForm = selectedForm)
    /\ (xbrlUnitState \in {"WrongUnit", "MixedCurrency"}) => (annualFieldState /= "Value")
    /\ (phase \in {"StageBalance", "BalanceXbrl", "BalanceAugment", "FinishStandard", "Done"}
        /\ mode = "Standard" /\ stdReceiptValid /\ selectedForm /= "None"
        /\ ~unboundNonReliance /\ xbrlUnitState = "MixedCurrency")
       => (annualFieldState = "Missing" /\ annualSharesState = "Value")
    /\ (phase \in {"StageBalance", "BalanceXbrl", "BalanceAugment", "FinishStandard", "Done"}
        /\ mode = "Standard" /\ stdReceiptValid /\ selectedForm /= "None"
        /\ ~unboundNonReliance /\ xbrlUnitState = "DurationConflict")
       => (annualFieldState = "Conflict" /\ annualSharesState = "Conflict")
    /\ (annualEvent = "SameDayTie") => (selectedForm = "None" /\ annualFieldState /= "Value")
    /\ (xbrlUnitState = "MissingInAmend" /\ selectedForm = "10-K/A") => (annualFieldState /= "Value")

BalanceFallbackAndLeaseConsistency ==
    /\ (balDebtSource = "HtmlNote") => ~xbrlDebtPresent
    /\ (balDebtState = "Value" /\ balDebtIncludesLeases /\ balLeaseState = "Value")
       => (balLeaseAmount = 0)
    /\ (balLeaseState = "Value" /\ balLeaseAmount > 0)
       => (~balDebtIncludesLeases /\ balLeaseReconciled)
    /\ (balOrigin /= "None") => (balCurrency /= "None" /\ ~htmlCurrencyMismatch)
    /\ (phase \in {"FinishStandard", "ValidateSuccBal", "StagePredAnnual", "BridgeStitch", "Done"}
        /\ balanceScenario = "SeparateLeaseConflict"
        /\ balOrigin /= "None")
       => (balLeaseState = "Conflict")

SuccessorBridgeRequiresFullProof ==
    (bridgeOutcome = "Stitched") =>
        /\ mode = "SuccessorReorg"
        /\ bridgeCikOk
        /\ asOf >= SuccessorPeriodEnd
        /\ notePathOk
        /\ clausesPresent = ContinuityClauses
        /\ AllReceiptsValid(receiptsValid)
        /\ ~unboundNonReliance
        /\ ~succNonReliance
        /\ stitchedAnnualOrigin = "Predecessor"
        /\ stitchedBalanceOrigin = "Successor"
        /\ stitchedBalancePeriod = SuccessorPeriodEnd
        /\ balCurrency = "USD"
        /\ balSharesValid
        /\ predReportDate < SuccessionDate
        /\ selectedFiled <= PredecessorCutoff
        /\ annualCurrency = "USD"
        /\ annualFieldState = "Value"
        /\ auditTrailAttached
        /\ verifiedPredGapEmitted

BadReceiptsFailWithIntegrityError ==
    /\ (mode = "SuccessorReorg" /\ continuityVerified /\ ~AllReceiptsValid(receiptsValid) /\ phase = "Done")
       => (bridgeOutcome = "IntegrityError")
    /\ (mode = "Standard" /\ ~stdReceiptValid /\ phase = "Done")
       => (bridgeOutcome = "IntegrityError" /\ annualRecordState = "None")

AsOfMonotonic == [][asOf' >= asOf]_vars
EventuallyTerminal == <>(phase = "Done" /\ asOf = SuccessorPeriodEnd)

====
