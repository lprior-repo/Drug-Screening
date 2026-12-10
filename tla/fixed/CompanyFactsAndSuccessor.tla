---- MODULE CompanyFactsAndSuccessor ----
EXTENDS Naturals, FiniteSets

\* Fixed SEC Company Facts Extraction, Balance Fallback & Successor Bridge Model
\*
\* Refinement Map to Rust (src/sources/companyfacts/):
\*   Constants -> Domain Constants & Dates:
\*     PredCik              -> XOM_PREDECESSOR_CIK ("0000034088", successor.rs:18)
\*                             / standard issuer CIK
\*     SuccCik              -> XOM_SUCCESSOR_CIK ("0002115436", successor.rs:17)
\*     PredecessorAnnualEnd -> latest predecessor annual period_end ("2025-12-31", successor.rs:122)
\*     PredecessorCutoff    -> PREDECESSOR_CUTOFF ("2026-06-30", successor.rs:25, 98, 117)
\*     SuccessionDate       -> XOM_SUCCESSION_DATE ("2026-07-01", successor.rs:19, 109, 140)
\*     SuccessorPeriodEnd   -> SUCCESSOR_PERIOD_END ("2026-09-30", successor.rs:24, 46, 191)
\*     FutureDate           -> any filing/notice/balance date strictly > as_of (filtered out everywhere)
\*
\*   Variables -> Rust Pipeline & Model State:
\*     mode                 -> Standard map_companyfacts_annual_with_documents (companyfacts.rs:459)
\*                             vs SuccessorReorg map_xom_successor_history (successor.rs:38)
\*     phase                -> explicit control-flow phase across annual, balance, and bridge stages
\*     asOf                 -> caller point-in-time cutoff `as_of: &str` (companyfacts.rs:464,
\*                             current.rs:28, documents.rs:24, successor.rs:41)
\*     stdReceiptValid      -> SHA-256 check on Standard SecCompanyFacts payload (companyfacts.rs:472-476)
\*     annualEvent          -> candidate filing archive for period_end:
\*                             Base10K, NonFinAmend (scope_amendments exclusion, companyfacts.rs:516-533),
\*                             FinAmend (10-K/A filed at 2), SameDayTie (choose_annual_filing len != 1,
\*                             companyfacts.rs:534-557), RestatementAt4 (comparative 10-K filed at 4,
\*                             hidden at asOf=2 and revealed at asOf=4, documents.rs:251-271),
\*                             FutureAmend (10-K/A filed at FutureDate=5, filtered out by <= EffectiveAsOf)
\*     nonReliance          -> 8-K Item 4.02 non-reliance notice presence, filing date, & period-scoped
\*                             resolution (companyfacts.rs:567-579, current.rs:58-65, documents.rs:273-286):
\*                             None | NoticeAt2 (unresolved at 2) | NoticeAt3 (unresolved at 3) |
\*                             ResolvedOtherPeriodAt2 (restates different period -> NOT resolved for 1!) |
\*                             ResolvedSamePeriodAt2 (same-day restatement of period 1 -> resolved!) |
\*                             FutureNotice (filed at FutureDate=5 -> excluded)
\*     xbrlUnitState        -> XBRL fact unit/currency/duration integrity (infer_currency_status
\*                             companyfacts.rs:1108-1135; concept_value companyfacts.rs:1349-1456;
\*                             duration_starts companyfacts.rs:654-658; no original-10-K substitution):
\*                             ValidUSD | MissingInAmend | WrongUnit | MixedCurrency | DurationConflict
\*     predReportDate       -> predecessor filing report_date (< XOM_SUCCESSION_DATE gate,
\*                             successor.rs:106-109)
\*     predNonUsd           -> whether predecessor annual currency is non-USD (rejected at
\*                             successor.rs:122)
\*     balanceScenario      -> primary XBRL vs inline HTML/note balance & lease scenario
\*                             (current.rs:67-136, balance.rs:14-100, 174-208, 362-821,
\*                             capital_financing.rs:27-249, classified_leases.rs:15-56);
\*                             includes FutureBalanceOnly (filed at FutureDate=5) and
\*                             HtmlMixedCurrency (XBRL-vs-HTML mismatch or ambiguous XBRL currency,
\*                             which current.rs:84-90 rejects rather than overriding with HTML)
\*     selectedForm         -> chosen FilingChoice.form (companyfacts.rs:534-563)
\*     selectedFiled        -> chosen FilingChoice.filing_date (selected from CandidateFilings filtered
\*                             by <= EffectiveAsOf; TypeOK allows FutureDate to prove non-vacuity)
\*     selectedReportDate   -> effective report_date (period_end or comparative restatement date,
\*                             companyfacts.rs:564-566)
\*     unboundNonReliance   -> later unresolved non-reliance flag (companyfacts.rs:567-579)
\*     nonFinAmendGap       -> sec_companyfacts_nonfinancial_amendment gap (companyfacts.rs:580-590)
\*     restatedTrail        -> restatement transformation note attached (companyfacts.rs:747-749)
\*     annualRecordState    -> whether SecAnnualRecord was emitted ("None" | "Emitted")
\*     annualCurrency       -> SecAnnualRecord.currency ("None" | "USD" | "EUR" | "UNK")
\*     annualFieldState     -> exact Rust SecFactState for UnitKind::Currency fields
\*                             ("None" | "Value" | "Missing" | "Conflict", model.rs:124-128,
\*                              companyfacts.rs:1695-1699: Invalid/Missing/Unsupported -> Missing,
\*                              Ambiguous -> Conflict)
\*     annualSharesState    -> exact Rust SecFactState for UnitKind::Shares fields
\*                             (companyfacts.rs:650: MixedCurrency blocks Currency fields only,
\*                              while Shares can still emit Value unless non-reliance/duration conflict)
\*     annualFactFiled      -> FactValue.filed bound to emitted Value fact (companyfacts.rs:1425, 1475)
\*     annualFactSourceForm -> form of the filing from which annualFieldState Value was taken
\*                             (must equal selectedForm; prevents 10-K/A backfilling from original 10-K)
\*     xbrlDebtPresent      -> whether primary XBRL Scope::map(totalDebt) succeeded (current.rs:99-112)
\*     htmlCurrencyMismatch -> reported XBRL currency != inline statement currency or XBRL Ambiguous
\*                             (current.rs:84-90)
\*     balOrigin            -> issuer provenance of SecCurrentBalance ("None" | "Standard" | "Successor" | "Predecessor")
\*     balPeriod            -> SecCurrentBalance.period_end (current.rs:55, 138; successor.rs:191)
\*     balCurrency          -> SecCurrentBalance.currency (current.rs:85-90, 139; successor.rs:192)
\*     balDebtState         -> SecCurrentBalance.fields["totalDebt"].state (current.rs:99-119, balance.rs:53)
\*     balDebtSource        -> provenance of totalDebt ("None" | "XBRL" | "HtmlNote")
\*     balDebtIncludesLeases -> whether mapped totalDebt uses lease-inclusive tags (normalized.rs:501-517,
\*                             balance.rs:620-634)
\*     balLeaseState        -> SecCurrentBalance.fields["financeLeasesOutsideDebt"].state (balance.rs:54-80)
\*     balLeaseAmount       -> 0 (zero incremental) or 1 (positive reconciled incremental lease)
\*     balLeaseReconciled   -> TRUE iff placed_finance_leases / classified_finance_leases proved
\*                             current + noncurrent = total in non-debt lines (capital_financing.rs:91-189,
\*                             classified_leases.rs:15-56, balance.rs:707-811)
\*     balSharesValid       -> commonStockSharesOutstanding is Value, unit="shares", amount > 0,
\*                             shares_as_of.is_some() (current.rs:120-136, 151-253; successor.rs:193-201)
\*     bridgeCikOk          -> issuer.cik == Some(XOM_SUCCESSOR_CIK) /\ issuer.id == "cik:..." (successor.rs:44-45)
\*     notePathOk           -> archived successor 10-Q accession, XOM_SUCCESSOR_QUARTER_PATH, SHA-256
\*                             (successor.rs:50-64, documents.rs:19-81)
\*     clausesPresent       -> subset of 4 canonical Note 1 continuity obligations abstracting the
\*                             6 clauses + "basis of financial statement preparation" heading anchor
\*                             checked by proves_continuity (successor.rs:208-221)
\*     receiptsValid        -> SHA-256 + Dataset + CIK + source binding for SuccFacts, PredFacts, PredSubs
\*                             (successor.rs:68-85, 151-164)
\*     succNonReliance      -> unresolved post-succession 8-K Item 4.02 notice on successor CIK
\*                             (current.rs:58-65, successor.rs:124-130)
\*     continuityVerified   -> passed successor.rs:44-67 continuity gate
\*     receiptsVerified     -> passed successor.rs:68-85 valid_receipt gate
\*     succBalanceVerified  -> passed successor.rs:86-94, 166-203 successor_balance gate
\*     stitchedAnnualOrigin -> provenance of stitched annual history ("None" | "Predecessor" | "Successor")
\*     stitchedBalanceOrigin -> provenance of SecCurrentBalance attached at successor.rs:145
\*     stitchedBalancePeriod -> period_end of SecCurrentBalance attached at successor.rs:145
\*     auditTrailAttached   -> continuity evidence_text pushed to all Value fields (successor.rs:146-158)
\*     verifiedPredGapEmitted -> sec_companyfacts_verified_predecessor gap pushed (successor.rs:159-164)
\*     bridgeOutcome        -> "None" | "Stitched" (Ok(Some)) | "Skipped" (Ok(None)) | "IntegrityError" (Err(Integrity))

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

\* Explicit candidate filing records (including FutureDate=5 filings and
\* RestatementAt4 filed at SuccessorPeriodEnd=4) filtered by <= effAsOf.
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

\* Period-scoped documents::resolved_notice (src/sources/companyfacts/documents.rs:273-286):
\* Only a same-day restatement of THIS exact period resolves the notice; restating
\* another period (ResolvedOtherPeriodAt2) does NOT clear non-reliance for PredecessorAnnualEnd.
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

\* --- Workflow Entry ---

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

\* --- Standard Annual Archive Arrival ---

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

\* --- Shared Annual Filing Selection (companyfacts.rs:501-590, documents.rs:190-286) ---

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

\* --- Shared Annual XBRL Field Mapping (companyfacts.rs:630-788, 1108-1135, 1695-1699) ---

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
               \* Exact SecFactState mapping (companyfacts.rs:637-659, 1695-1699):
               \* Ambiguous -> Conflict; Invalid/Missing/Unsupported -> Missing.
               fState ==
                   IF unboundNonReliance THEN "Missing"
                   ELSE IF xbrlUnitState = "DurationConflict" THEN "Conflict"
                   ELSE IF xbrlUnitState \in {"MixedCurrency", "WrongUnit"} THEN "Missing"
                   ELSE IF xbrlUnitState = "MissingInAmend" /\ selectedForm = "10-K/A" THEN "Missing"
                   ELSE "Value"
               \* Shares (UnitKind::Shares) is not blocked by MixedCurrency (companyfacts.rs:650),
               \* but is still blocked by unboundNonReliance, DurationConflict, WrongUnit, MissingInAmend.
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

\* --- Shared Balance-Sheet & Capital-Financing Extraction (current.rs, balance.rs, capital_financing.rs) ---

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

\* --- Successor-Predecessor Bridge (successor.rs::map_xom_successor_history) ---

StageSuccessorEvidence(cikOk, pathOk, clauses, rv, sNr) ==
    /\ mode = "SuccessorReorg"
    /\ phase = "StageSuccessorEvidence"
    /\ cikOk \in BOOLEAN
    /\ pathOk \in BOOLEAN
    /\ clauses \in ClauseConfigs
    /\ rv \in ReceiptConfigs
    /\ sNr \in IF (cikOk /\ pathOk /\ clauses = ContinuityClauses /\ AllReceiptsValid(rv))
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

CheckContinuityGate ==
    /\ mode = "SuccessorReorg"
    /\ phase = "CheckContinuity"
    /\ IF bridgeCikOk
          /\ asOf >= SuccessorPeriodEnd
          /\ notePathOk
          /\ clausesPresent = ContinuityClauses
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

\* successor.rs:119-165: bind successor balance onto latest predecessor annual (2025-12-31, USD)
\* ONLY when neither predecessor nor successor has an unresolved non-reliance notice and
\* predecessor annual fields carry verified Value facts.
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

\* --- Monotonic Temporal Progression of as_of (2 -> 4) ---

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

\* --- Safety Invariants ---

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

\* --- Temporal Properties ---

AsOfMonotonic == [][asOf' >= asOf]_vars
EventuallyTerminal == <>(phase = "Done" /\ asOf = SuccessorPeriodEnd)

====
