---- MODULE ResearchSourceAcceptance ----
EXTENDS Naturals

\* Buggy ResearchSourceAcceptance (Single-Fault Mutation):
\* Injects ONE realistic regression against src/research/source_acceptance.rs:11-65:
\*   ValidatePack omits source_is_bound(pack, section) — checking only
\*   section.source = "annual_report" without requiring a non-empty source_reference
\*   matching an annual_report or annual_report_amendment entry in pack.source_refs.
\*   Violates LightRequiresSubstantiveBoundBusiness and
\*   UnboundSectionNeverAcceptedForGatedDirectPack.

Scopes == {"light", "deep12", "deep5", "deep6"}

EngineModes == {"current", "historical"}

SectionKinds == {
    "none",
    "limit_err",
    "toc_nav",
    "def_fls_mission_tx",
    "admin_pay_gov",
    "biz_substantive",
    "risk_substantive"
}

ContentKinds == {
    "toc_nav",
    "def_fls_mission_tx",
    "admin_pay_gov",
    "biz_substantive",
    "risk_substantive"
}

BizBodyKinds == {"none", "limit_err", "def_fls_mission_tx", "biz_substantive"}

RecoveredKinds == {"none", "toc_nav", "biz_substantive", "risk_substantive"}

AmendOrdinaryKinds == {"none", "limit_err", "admin_pay_gov", "biz_substantive", "risk_substantive"}

AmendRecoveredKinds == {"none", "biz_substantive", "risk_substantive"}

AmendRefValidities == {"ok", "empty_ref", "collides_orig", "dup_amend"}

DirectBindings == {"none", "bound_annual", "bound_amendment", "empty_ref", "unbound_ref", "proxy_ref_only"}

FallbackMethods == {"none", "ordinary", "business_body", "structural_recovery", "ordinary_unacceptable"}

SourceKinds == {"annual_report", "annual_report_amendment", "proxy"}

RefIds == {"NONE", "orig_ref", "amend1_ref", "amend2_ref", "proxy_ref", "orphan_ref"}

GapKinds == {"amend_without_section", "chrono_ambiguous"}

TerminalPhases == {"Verified", "Rejected", "DirectAccepted", "DirectRejected"}

Phases == {
    "Init",
    "CheckingIntegrity",
    "ExtractingOriginal",
    "ProcessingAmendment",
    "BuildingPack",
    "PendingRehash",
    "Assembled",
    "Verified",
    "Rejected",
    "ValidatingDirect",
    "DirectAccepted",
    "DirectRejected"
}

VARIABLES
    engineMode,
    scope,
    origHashOk,
    origOrdinary,
    origBizBody,
    origRecovered,
    amendCount,
    amendHashOk,
    amendRefValidity,
    amendOrdinary,
    amendBizBody,
    amendRecovered,
    amend2Ok,
    amendChronoAmbig,
    directBinding,
    fallbackUsed,
    amendFallbackUsed,
    packSections,
    sourceRefs,
    extractionGaps,
    packHashFresh,
    hashTampered,
    citedRef,
    answerAssessment,
    phase

vars == <<
    engineMode,
    scope,
    origHashOk,
    origOrdinary,
    origBizBody,
    origRecovered,
    amendCount,
    amendHashOk,
    amendRefValidity,
    amendOrdinary,
    amendBizBody,
    amendRecovered,
    amend2Ok,
    amendChronoAmbig,
    directBinding,
    fallbackUsed,
    amendFallbackUsed,
    packSections,
    sourceRefs,
    extractionGaps,
    packHashFresh,
    hashTampered,
    citedRef,
    answerAssessment,
    phase
>>

InputVars == <<
    engineMode,
    scope,
    origHashOk,
    origOrdinary,
    origBizBody,
    origRecovered,
    amendCount,
    amendHashOk,
    amendRefValidity,
    amendOrdinary,
    amendBizBody,
    amendRecovered,
    amend2Ok,
    amendChronoAmbig
>>

AcceptanceRequired(sc) ==
    sc \in {"light", "deep5", "deep12"}

IsLightBusinessBody(k) ==
    k = "biz_substantive"

IsDeep5Body(k) ==
    k = "risk_substantive"

IsDeep12BusinessBody(k) ==
    k = "biz_substantive"

SectionAcceptableForScope(sc, k) ==
    IF sc = "light" THEN IsLightBusinessBody(k)
    ELSE IF sc = "deep5" THEN IsDeep5Body(k)
    ELSE IF sc = "deep12" THEN IsDeep12BusinessBody(k)
    ELSE TRUE

CurrentAnnualSourceAcceptable(sc, kinds) ==
    IF sc = "light" THEN \E k \in kinds : IsLightBusinessBody(k)
    ELSE IF sc = "deep5" THEN \E k \in kinds : IsDeep5Body(k)
    ELSE IF sc = "deep12" THEN \E k \in kinds : IsDeep12BusinessBody(k)
    ELSE TRUE

SourceIsBound(refs, s) ==
    /\ s.ref /= "NONE"
    /\ \E sr \in refs :
           /\ sr.kind \in {"annual_report", "annual_report_amendment"}
           /\ sr.ref = s.ref

\* BUG: Omits SourceIsBound(refs, s) — accepts unbound, empty-ref, and proxy-ref annual sections!
ValidatePack(sc, secs, refs) ==
    LET annualSecs == {s \in secs : s.source = "annual_report"}
    IN /\ (sc = "light" => \E s \in annualSecs : IsLightBusinessBody(s.kind))
       /\ (sc = "deep5" => \E s \in annualSecs : IsDeep5Body(s.kind))

RetainedFilingSections(sc, refId, kind) ==
    IF sc = "deep12" /\ kind = "biz_substantive" THEN
        {[source |-> "annual_report", ref |-> refId, kind |-> "biz_substantive"],
         [source |-> "annual_report", ref |-> refId, kind |-> "risk_substantive"]}
    ELSE
        {[source |-> "annual_report", ref |-> refId, kind |-> kind]}

ExtractAnnualFallback(sc, ord, biz, rec) ==
    IF ord = "limit_err" THEN
        [status |-> "limit_err", kind |-> "none", method |-> "none"]
    ELSE IF ord /= "none" /\ (~AcceptanceRequired(sc) \/ SectionAcceptableForScope(sc, ord)) THEN
        [status |-> "ok", kind |-> ord, method |-> "ordinary"]
    ELSE IF sc = "light" /\ biz = "limit_err" THEN
        [status |-> "limit_err", kind |-> "none", method |-> "none"]
    ELSE IF sc = "light" /\ IsLightBusinessBody(biz) THEN
        [status |-> "ok", kind |-> biz, method |-> "business_body"]
    ELSE IF rec /= "none" /\ (~AcceptanceRequired(sc) \/ SectionAcceptableForScope(sc, rec)) THEN
        [status |-> "ok", kind |-> rec, method |-> "structural_recovery"]
    ELSE IF ord = "none" THEN
        [status |-> "not_found", kind |-> "none", method |-> "none"]
    ELSE
        [status |-> "ok", kind |-> ord, method |-> "ordinary_unacceptable"]

LatestAmendRef(cnt) ==
    IF cnt = 2 THEN "amend2_ref"
    ELSE IF cnt = 1 THEN "amend1_ref"
    ELSE "NONE"

NeedsFallback(em, sc, ord) ==
    em = "current"
    /\ ord /= "limit_err"
    /\ ~(ord /= "none" /\ (~AcceptanceRequired(sc) \/ SectionAcceptableForScope(sc, ord)))

Init ==
    /\ engineMode = "current"
    /\ scope = "light"
    /\ origHashOk = TRUE
    /\ origOrdinary = "none"
    /\ origBizBody = "none"
    /\ origRecovered = "none"
    /\ amendCount = 0
    /\ amendHashOk = TRUE
    /\ amendRefValidity = "ok"
    /\ amendOrdinary = "none"
    /\ amendBizBody = "none"
    /\ amendRecovered = "none"
    /\ amend2Ok = TRUE
    /\ amendChronoAmbig = FALSE
    /\ directBinding = "none"
    /\ fallbackUsed = "none"
    /\ amendFallbackUsed = "none"
    /\ packSections = {}
    /\ sourceRefs = {}
    /\ extractionGaps = {}
    /\ packHashFresh = FALSE
    /\ hashTampered = FALSE
    /\ citedRef = "NONE"
    /\ answerAssessment = "none"
    /\ phase = "Init"

StartAssembly ==
    /\ phase = "Init"
    /\ \E em \in EngineModes, sc \in Scopes, oHash \in BOOLEAN :
         \E oOrd \in (IF oHash THEN SectionKinds ELSE {"biz_substantive"}) :
           \E oBiz \in (IF oHash /\ NeedsFallback(em, sc, oOrd) /\ sc = "light"
                        THEN BizBodyKinds ELSE {"none"}) :
             \E oRec \in (IF oHash /\ NeedsFallback(em, sc, oOrd)
                             /\ ~(sc = "light" /\ oBiz \in {"limit_err", "biz_substantive"})
                          THEN RecoveredKinds ELSE {"none"}) :
               \E aCnt \in (IF oHash THEN {0, 1, 2} ELSE {0}) :
                 \E aHash \in (IF aCnt >= 1 THEN BOOLEAN ELSE {TRUE}) :
                   \E aRefVal \in (IF aCnt = 0 THEN {"ok"}
                                   ELSE IF aCnt = 1 THEN {"ok", "empty_ref", "collides_orig"}
                                   ELSE AmendRefValidities) :
                     \E aOrd \in (IF aCnt >= 1 /\ aHash /\ aRefVal = "ok"
                                  THEN (IF aCnt = 2 THEN {"biz_substantive", "risk_substantive"}
                                        ELSE AmendOrdinaryKinds)
                                  ELSE IF aCnt >= 1 THEN {"biz_substantive"}
                                  ELSE {"none"}) :
                       \E aBiz \in (IF aCnt = 1 /\ aHash /\ aRefVal = "ok"
                                       /\ NeedsFallback(em, sc, aOrd) /\ sc = "light"
                                    THEN {"none", "limit_err", "biz_substantive"} ELSE {"none"}) :
                         \E aRec \in (IF aCnt = 1 /\ aHash /\ aRefVal = "ok"
                                         /\ NeedsFallback(em, sc, aOrd)
                                         /\ ~(sc = "light" /\ aBiz \in {"limit_err", "biz_substantive"})
                                      THEN AmendRecoveredKinds ELSE {"none"}) :
                           \E a2Ok \in (IF aCnt = 2 /\ aHash /\ aRefVal = "ok" THEN BOOLEAN ELSE {TRUE}) :
                             \E aAmb \in (IF aCnt = 1 /\ aHash /\ aRefVal = "ok" THEN BOOLEAN ELSE {FALSE}) :
                               /\ engineMode' = em
                               /\ scope' = sc
                               /\ origHashOk' = oHash
                               /\ origOrdinary' = oOrd
                               /\ origBizBody' = oBiz
                               /\ origRecovered' = oRec
                               /\ amendCount' = aCnt
                               /\ amendHashOk' = aHash
                               /\ amendRefValidity' = aRefVal
                               /\ amendOrdinary' = aOrd
                               /\ amendBizBody' = aBiz
                               /\ amendRecovered' = aRec
                               /\ amend2Ok' = a2Ok
                               /\ amendChronoAmbig' = aAmb
                               /\ directBinding' = "none"
                               /\ fallbackUsed' = "none"
                               /\ amendFallbackUsed' = "none"
                               /\ packSections' = {}
                               /\ sourceRefs' = {}
                               /\ extractionGaps' = {}
                               /\ packHashFresh' = FALSE
                               /\ hashTampered' = FALSE
                               /\ citedRef' = "NONE"
                               /\ answerAssessment' = "none"
                               /\ phase' = "CheckingIntegrity"

CheckInputIntegrity ==
    /\ phase = "CheckingIntegrity"
    /\ IF (amendCount >= 1 /\ (~amendHashOk \/ amendRefValidity /= "ok")) \/ ~origHashOk THEN
           phase' = "Rejected"
       ELSE
           phase' = "ExtractingOriginal"
    /\ UNCHANGED <<InputVars, directBinding, fallbackUsed, amendFallbackUsed,
                   packSections, sourceRefs, extractionGaps, packHashFresh,
                   hashTampered, citedRef, answerAssessment>>

ExtractOriginal ==
    /\ phase = "ExtractingOriginal"
    /\ IF engineMode = "historical" THEN
           IF origOrdinary \in {"none", "limit_err"} THEN
               /\ phase' = "Rejected"
               /\ UNCHANGED <<fallbackUsed, packSections, sourceRefs>>
           ELSE
               /\ fallbackUsed' = "ordinary"
               /\ packSections' = {[source |-> "annual_report", ref |-> "orig_ref", kind |-> origOrdinary]}
               /\ sourceRefs' = {[kind |-> "annual_report", ref |-> "orig_ref"]}
               /\ phase' = "ProcessingAmendment"
       ELSE
           LET res == ExtractAnnualFallback(scope, origOrdinary, origBizBody, origRecovered)
           IN IF res.status \in {"limit_err", "not_found"} THEN
                  /\ fallbackUsed' = res.method
                  /\ phase' = "Rejected"
                  /\ UNCHANGED <<packSections, sourceRefs>>
              ELSE IF ~CurrentAnnualSourceAcceptable(scope, {res.kind}) THEN
                  /\ fallbackUsed' = res.method
                  /\ phase' = "Rejected"
                  /\ UNCHANGED <<packSections, sourceRefs>>
              ELSE
                  /\ fallbackUsed' = res.method
                  /\ packSections' = RetainedFilingSections(scope, "orig_ref", res.kind)
                  /\ sourceRefs' = {[kind |-> "annual_report", ref |-> "orig_ref"]}
                  /\ phase' = "ProcessingAmendment"
    /\ UNCHANGED <<InputVars, directBinding, amendFallbackUsed, extractionGaps,
                   packHashFresh, hashTampered, citedRef, answerAssessment>>

ProcessAmendment ==
    /\ phase = "ProcessingAmendment"
    /\ IF amendCount = 0 THEN
           /\ phase' = "BuildingPack"
           /\ UNCHANGED <<amendFallbackUsed, packSections, sourceRefs, extractionGaps>>
       ELSE
           LET amend1Ref == [kind |-> "annual_report_amendment", ref |-> "amend1_ref"]
               amend2Ref == [kind |-> "annual_report_amendment", ref |-> "amend2_ref"]
               baseRefs == sourceRefs \cup {amend1Ref} \cup (IF amendCount = 2 THEN {amend2Ref} ELSE {})
               chronoGaps == IF amendChronoAmbig THEN {"chrono_ambiguous"} ELSE {}
               a2Kind == IF scope = "deep5" THEN "risk_substantive" ELSE "biz_substantive"
               a2Secs == IF amendCount = 2 /\ amend2Ok
                         THEN RetainedFilingSections(scope, "amend2_ref", a2Kind)
                         ELSE {}
               a2Gaps == IF amendCount = 2 /\ ~amend2Ok THEN {"amend_without_section"} ELSE {}
           IN IF engineMode = "historical" THEN
                  IF amendOrdinary = "limit_err" THEN
                      /\ phase' = "Rejected"
                      /\ amendFallbackUsed' = "none"
                      /\ sourceRefs' = baseRefs
                      /\ extractionGaps' = extractionGaps \cup chronoGaps
                      /\ UNCHANGED packSections
                  ELSE IF amendOrdinary = "none" THEN
                      /\ amendFallbackUsed' = "none"
                      /\ sourceRefs' = baseRefs
                      /\ extractionGaps' = extractionGaps \cup chronoGaps \cup {"amend_without_section"} \cup a2Gaps
                      /\ packSections' = packSections \cup a2Secs
                      /\ phase' = "BuildingPack"
                  ELSE
                      /\ amendFallbackUsed' = "ordinary"
                      /\ sourceRefs' = baseRefs
                      /\ extractionGaps' = extractionGaps \cup chronoGaps \cup a2Gaps
                      /\ packSections' = packSections
                                         \cup {[source |-> "annual_report", ref |-> "amend1_ref", kind |-> amendOrdinary]}
                                         \cup a2Secs
                      /\ phase' = "BuildingPack"
              ELSE
                  LET res == ExtractAnnualFallback(scope, amendOrdinary, amendBizBody, amendRecovered)
                  IN IF res.status = "limit_err" THEN
                         /\ phase' = "Rejected"
                         /\ amendFallbackUsed' = res.method
                         /\ sourceRefs' = baseRefs
                         /\ extractionGaps' = extractionGaps \cup chronoGaps
                         /\ UNCHANGED packSections
                     ELSE IF res.status = "not_found" \/ ~CurrentAnnualSourceAcceptable(scope, {res.kind}) THEN
                         /\ amendFallbackUsed' = res.method
                         /\ sourceRefs' = baseRefs
                         /\ extractionGaps' = extractionGaps \cup chronoGaps \cup {"amend_without_section"} \cup a2Gaps
                         /\ packSections' = packSections \cup a2Secs
                         /\ phase' = "BuildingPack"
                     ELSE
                         /\ amendFallbackUsed' = res.method
                         /\ sourceRefs' = baseRefs
                         /\ extractionGaps' = extractionGaps \cup chronoGaps \cup a2Gaps
                         /\ packSections' = packSections
                                            \cup RetainedFilingSections(scope, "amend1_ref", res.kind)
                                            \cup a2Secs
                         /\ phase' = "BuildingPack"
    /\ UNCHANGED <<InputVars, directBinding, fallbackUsed, packHashFresh,
                   hashTampered, citedRef, answerAssessment>>

BuildAndValidatePack ==
    /\ phase = "BuildingPack"
    /\ IF engineMode = "current" /\ ~ValidatePack(scope, packSections, sourceRefs) THEN
           /\ phase' = "Rejected"
           /\ packHashFresh' = FALSE
       ELSE
           /\ packHashFresh' = FALSE
           /\ phase' = "PendingRehash"
    /\ UNCHANGED <<InputVars, directBinding, fallbackUsed, amendFallbackUsed,
                   packSections, sourceRefs, extractionGaps, hashTampered, citedRef, answerAssessment>>

RehashPack ==
    /\ phase = "PendingRehash"
    /\ packHashFresh' = TRUE
    /\ phase' = "Assembled"
    /\ UNCHANGED <<InputVars, directBinding, fallbackUsed, amendFallbackUsed,
                   packSections, sourceRefs, extractionGaps, hashTampered, citedRef, answerAssessment>>

TamperPackHash ==
    /\ phase = "Assembled"
    /\ packHashFresh = TRUE
    /\ packHashFresh' = FALSE
    /\ hashTampered' = TRUE
    /\ UNCHANGED <<InputVars, directBinding, fallbackUsed, amendFallbackUsed,
                   packSections, sourceRefs, extractionGaps, citedRef, answerAssessment, phase>>

VerifyAnswersAndReplay ==
    /\ phase = "Assembled"
    /\ IF ~packHashFresh THEN
           /\ phase' = "Rejected"
           /\ UNCHANGED <<citedRef, answerAssessment>>
       ELSE
           LET citeChoices == IF amendCount = 2 THEN {"orig_ref", "amend1_ref", "amend2_ref"}
                              ELSE IF amendCount = 1 THEN {"orig_ref", "amend1_ref"}
                              ELSE {"orig_ref"}
               latestRef == LatestAmendRef(amendCount)
           IN \E cRef \in citeChoices :
                /\ citedRef' = cRef
                /\ LET amendUnresolved == "amend_without_section" \in extractionGaps
                                          \/ "chrono_ambiguous" \in extractionGaps
                       latestAmendExists == latestRef /= "NONE"
                   IN answerAssessment' =
                          IF latestAmendExists /\ (amendUnresolved \/ cRef /= latestRef)
                          THEN "unknown"
                          ELSE "supported"
                /\ phase' = "Verified"
    /\ UNCHANGED <<InputVars, directBinding, fallbackUsed, amendFallbackUsed,
                   packSections, sourceRefs, extractionGaps, packHashFresh, hashTampered>>

StartDirectPackCheck ==
    /\ phase = "Init"
    /\ \E sc \in Scopes,
          k \in ContentKinds,
          binding \in {"bound_annual", "bound_amendment", "empty_ref", "unbound_ref", "proxy_ref_only"} :
         /\ engineMode' = "current"
         /\ scope' = sc
         /\ origHashOk' = TRUE
         /\ origOrdinary' = k
         /\ origBizBody' = "none"
         /\ origRecovered' = "none"
         /\ amendCount' = IF binding = "bound_amendment" THEN 1 ELSE 0
         /\ amendHashOk' = TRUE
         /\ amendRefValidity' = "ok"
         /\ amendOrdinary' = "none"
         /\ amendBizBody' = "none"
         /\ amendRecovered' = "none"
         /\ amend2Ok' = TRUE
         /\ amendChronoAmbig' = FALSE
         /\ directBinding' = binding
         /\ fallbackUsed' = "none"
         /\ amendFallbackUsed' = "none"
         /\ packSections' =
                IF binding = "bound_annual" THEN
                    {[source |-> "annual_report", ref |-> "orig_ref", kind |-> k]}
                ELSE IF binding = "bound_amendment" THEN
                    {[source |-> "annual_report", ref |-> "amend1_ref", kind |-> k]}
                ELSE IF binding = "empty_ref" THEN
                    {[source |-> "annual_report", ref |-> "NONE", kind |-> k]}
                ELSE IF binding = "unbound_ref" THEN
                    {[source |-> "annual_report", ref |-> "orphan_ref", kind |-> k]}
                ELSE
                    {[source |-> "annual_report", ref |-> "proxy_ref", kind |-> k]}
         /\ sourceRefs' =
                IF binding = "bound_annual" THEN
                    {[kind |-> "annual_report", ref |-> "orig_ref"]}
                ELSE IF binding = "bound_amendment" THEN
                    {[kind |-> "annual_report_amendment", ref |-> "amend1_ref"]}
                ELSE IF binding = "proxy_ref_only" THEN
                    {[kind |-> "proxy", ref |-> "proxy_ref"]}
                ELSE
                    {[kind |-> "annual_report", ref |-> "orig_ref"]}
         /\ extractionGaps' = {}
         /\ packHashFresh' = TRUE
         /\ hashTampered' = FALSE
         /\ citedRef' = "NONE"
         /\ answerAssessment' = "none"
         /\ phase' = "ValidatingDirect"

ValidateDirectPack ==
    /\ phase = "ValidatingDirect"
    /\ phase' = IF ValidatePack(scope, packSections, sourceRefs)
                THEN "DirectAccepted"
                ELSE "DirectRejected"
    /\ UNCHANGED <<InputVars, directBinding, fallbackUsed, amendFallbackUsed,
                   packSections, sourceRefs, extractionGaps, packHashFresh,
                   hashTampered, citedRef, answerAssessment>>

DoneStutter ==
    /\ phase \in TerminalPhases
    /\ UNCHANGED vars

Progress ==
    \/ StartAssembly
    \/ CheckInputIntegrity
    \/ ExtractOriginal
    \/ ProcessAmendment
    \/ BuildAndValidatePack
    \/ RehashPack
    \/ VerifyAnswersAndReplay
    \/ StartDirectPackCheck
    \/ ValidateDirectPack

Next ==
    \/ Progress
    \/ TamperPackHash
    \/ DoneStutter

Spec == Init /\ [][Next]_vars

LiveSpec == Spec /\ WF_vars(Progress)

TypeOK ==
    /\ engineMode \in EngineModes
    /\ scope \in Scopes
    /\ origHashOk \in BOOLEAN
    /\ origOrdinary \in SectionKinds
    /\ origBizBody \in BizBodyKinds
    /\ origRecovered \in RecoveredKinds
    /\ amendCount \in {0, 1, 2}
    /\ amendHashOk \in BOOLEAN
    /\ amendRefValidity \in AmendRefValidities
    /\ amendOrdinary \in AmendOrdinaryKinds
    /\ amendBizBody \in {"none", "limit_err", "biz_substantive"}
    /\ amendRecovered \in AmendRecoveredKinds
    /\ amend2Ok \in BOOLEAN
    /\ amendChronoAmbig \in BOOLEAN
    /\ directBinding \in DirectBindings
    /\ fallbackUsed \in FallbackMethods
    /\ amendFallbackUsed \in FallbackMethods
    /\ packSections \subseteq [source : {"annual_report", "proxy"}, ref : RefIds, kind : ContentKinds]
    /\ sourceRefs \subseteq [kind : SourceKinds, ref : RefIds]
    /\ extractionGaps \subseteq GapKinds
    /\ packHashFresh \in BOOLEAN
    /\ hashTampered \in BOOLEAN
    /\ citedRef \in {"NONE", "orig_ref", "amend1_ref", "amend2_ref"}
    /\ answerAssessment \in {"none", "supported", "unknown"}
    /\ phase \in Phases

LightRequiresSubstantiveBoundBusiness ==
    ((phase \in {"PendingRehash", "Assembled", "Verified"} /\ engineMode = "current" /\ scope = "light")
     \/ (phase = "DirectAccepted" /\ scope = "light")) =>
        \E s \in packSections :
            s.source = "annual_report"
            /\ SourceIsBound(sourceRefs, s)
            /\ IsLightBusinessBody(s.kind)

Deep5RequiresSubstantiveBoundRisk ==
    ((phase \in {"PendingRehash", "Assembled", "Verified"} /\ engineMode = "current" /\ scope = "deep5")
     \/ (phase = "DirectAccepted" /\ scope = "deep5")) =>
        \E s \in packSections :
            s.source = "annual_report"
            /\ SourceIsBound(sourceRefs, s)
            /\ IsDeep5Body(s.kind)

CurrentDeep12RequiresSubstantiveBusiness ==
    (phase \in {"PendingRehash", "Assembled", "Verified"} /\ engineMode = "current" /\ scope = "deep12") =>
        LET annualRefs == {s.ref : s \in {x \in packSections : x.source = "annual_report"}}
        IN /\ "orig_ref" \in annualRefs
           /\ \A r \in annualRefs :
                  \E s \in packSections :
                      s.source = "annual_report"
                      /\ s.ref = r
                      /\ SourceIsBound(sourceRefs, s)
                      /\ IsDeep12BusinessBody(s.kind)

HistoricalDeep12ReplayPreserved ==
    (engineMode = "historical"
     /\ scope = "deep12"
     /\ origHashOk
     /\ origOrdinary = "admin_pay_gov"
     /\ (amendCount = 0 \/ (amendHashOk /\ amendRefValidity = "ok" /\ amendOrdinary /= "limit_err"))) =>
        (phase /= "Rejected" \/ hashTampered)

CollisionAndDuplicateAmendmentRejected ==
    (amendCount >= 1 /\ amendRefValidity /= "ok") =>
        phase \notin {"ExtractingOriginal", "ProcessingAmendment", "BuildingPack",
                      "PendingRehash", "Assembled", "Verified"}

AmendmentCannotRescueUnqualifiedOriginal ==
    (phase \in {"PendingRehash", "Assembled", "Verified"} /\ engineMode = "current" /\ AcceptanceRequired(scope)) =>
        \E s \in packSections :
            s.ref = "orig_ref" /\ SectionAcceptableForScope(scope, s.kind)

UnqualifiedAmendmentExcludedAndFlagged ==
    (phase \in {"PendingRehash", "Assembled", "Verified"} /\ engineMode = "current" /\ amendCount >= 1) =>
        LET aRefs == IF amendCount = 2 THEN {"amend1_ref", "amend2_ref"} ELSE {"amend1_ref"}
        IN \A ar \in aRefs :
               /\ [kind |-> "annual_report_amendment", ref |-> ar] \in sourceRefs
               /\ ((\E s \in packSections : s.ref = ar) /\ AcceptanceRequired(scope)) =>
                      (\E s \in packSections : s.ref = ar /\ SectionAcceptableForScope(scope, s.kind))
               /\ ((\A s \in packSections : s.ref /= ar) =>
                      "amend_without_section" \in extractionGaps)

LimitErrorNeverFallsBack ==
    /\ (origHashOk /\ origOrdinary = "limit_err") =>
           (phase \notin {"PendingRehash", "Assembled", "Verified"} /\ fallbackUsed = "none")
    /\ (engineMode = "current" /\ scope = "light" /\ origHashOk /\ origBizBody = "limit_err") =>
           (phase \notin {"PendingRehash", "Assembled", "Verified"} /\ fallbackUsed = "none")
    /\ (amendCount >= 1 /\ origHashOk /\ amendHashOk /\ amendRefValidity = "ok"
        /\ (amendOrdinary = "limit_err"
            \/ (engineMode = "current" /\ scope = "light" /\ amendBizBody = "limit_err"))) =>
           (phase \notin {"PendingRehash", "Assembled", "Verified"} /\ amendFallbackUsed = "none")

UnboundSectionNeverAcceptedForGatedDirectPack ==
    (phase = "DirectAccepted" /\ scope \in {"light", "deep5"}) =>
        directBinding \in {"bound_annual", "bound_amendment"}

PackHashIntegrityBeforeVerification ==
    phase = "Verified" => (packHashFresh /\ ~hashTampered)

StaleOrUnresolvedAmendmentDowngradesAnswer ==
    (phase = "Verified"
     /\ amendCount >= 1
     /\ ("amend_without_section" \in extractionGaps
         \/ "chrono_ambiguous" \in extractionGaps
         \/ citedRef /= LatestAmendRef(amendCount))) =>
        answerAssessment = "unknown"

OrdinaryAcceptableNeverReplacedByFallback ==
    (phase \in {"PendingRehash", "Assembled", "Verified"}
     /\ engineMode = "current"
     /\ origOrdinary \in ContentKinds
     /\ (~AcceptanceRequired(scope) \/ SectionAcceptableForScope(scope, origOrdinary))) =>
        fallbackUsed = "ordinary"

TerminalPhaseAbsorbing ==
    [][(phase \in TerminalPhases) => (phase' = phase /\ answerAssessment' = answerAssessment)]_vars

InputsImmutableAfterStart ==
    [][(phase /= "Init") => (InputVars' = InputVars)]_vars

EventuallyTerminates ==
    <>(phase \in TerminalPhases)
====
