---- MODULE ResearchSourceAcceptance ----
EXTENDS Naturals

\* Annual-report extraction fallback chain, source-reference binding,
\* stage/scope acceptance contracts, multi-amendment reference & chronology rules,
\* pack rehash/integrity before verification, and current vs historical (0.2.0-0.2.3)
\* replay semantics.
\*
\* Refinement Map to Rust:
\*   Variables -> Rust Persistent / Runtime State:
\*     engineMode       -> src/workflow/cards.rs:391-392 PackAssemblyInput.current_extraction
\*                         ("current" <=> 0.2.4+ / ENGINE_VERSION;
\*                          "historical" <=> 0.2.0..0.2.3 replay via
\*                          src/workflow/engine.rs:11-55)
\*     scope            -> EvidencePack.{stage, scope_filters}
\*                         ("light"  <=> stage="light",
\*                          "deep12" <=> stage="deep", scope_filters=[1, 2],
\*                          "deep5"  <=> stage="deep", scope_filters=[5],
\*                          "deep6"  <=> stage="deep", scope_filters=[6] — production
\*                                       un-gated annual-report deep group per questions.toml:1001-1338;
\*                                       note Filter 3 in questions.toml:577-648 is proxy-only)
\*     origHashOk       -> src/research.rs:4108-4112
\*                         hash_bytes(annual_report_html) == input.filing_hash
\*     origOrdinary     -> src/research_annual.rs:75 / src/research.rs:452-482
\*                         extract_html_sections outcome on original annual filing
\*     origBizBody      -> src/research_annual.rs:93-109 / src/research.rs:488-540
\*                         extract_business_body outcome on original annual filing (Light;
\*                         non-NotFound errors such as Error::Limit propagate without fallback)
\*     origRecovered    -> src/research_annual.rs:110-165
\*                         recoverable_headings structural recovery outcome on original filing
\*     amendCount       -> amendments.len() in src/research.rs:4035, 4144-4198 (0, 1, or 2)
\*     amendHashOk      -> src/research.rs:4044-4057 SHA-256 validation on amendments
\*     amendRefValidity -> src/research.rs:4045-4056 amendment reference validation:
\*                         "ok" | "empty_ref" | "collides_orig" (== input.filing_id) |
\*                         "dup_amend" (duplicate across amendments)
\*     amendOrdinary    -> src/research.rs:4161-4178 extract_html_sections on first amendment
\*     amendBizBody     -> src/research_annual.rs:93-109 extract_business_body on first amendment
\*     amendRecovered   -> src/research_annual.rs:110-165 recoverable_headings on first amendment
\*     amend2Ok         -> whether second (latest) amendment yields an acceptable section
\*                         when amendCount = 2 (models multi-amendment ordering & latest citation)
\*     amendChronoAmbig -> src/research.rs:3820, 4145-4152
\*                         AnnualReportAmendmentEvidence.chronology_ambiguous
\*     directBinding    -> src/research/source_acceptance.rs:57-65 source_is_bound probe
\*                         (models EvidencePack::build at src/research.rs:3878-3957 and
\*                          qualification checks at src/qualification.rs:448, 474)
\*     fallbackUsed     -> extraction path taken for original in src/research_annual.rs:75-197
\*     amendFallbackUsed-> extraction path taken for amendment in src/research_annual.rs:75-197
\*     packSections     -> EvidencePack.sections (src/research.rs:3869); allows multiple
\*                         sections per filing (e.g. biz_substantive + companion risk_substantive
\*                         on deep12) matching Rust's per-filing .any(...) contract
\*     sourceRefs       -> EvidencePack.source_refs (src/research.rs:3866, 4135-4139, 4156-4160)
\*     extractionGaps   -> EvidencePack.extraction_gaps (src/research.rs:3872, 4149-4152, 4171, 4190)
\*     packHashFresh    -> src/research.rs:4291-4309 post-mutation rehash_pack (4841-4849)
\*                         freshness verified by verify_answers_with_semantics at 4962-4969
\*     citedRef         -> Answer.location -> section_reference(pack, &a.location) at
\*                         src/research.rs:5109, 5348-5355
\*     answerAssessment -> verified Answer.assessment at src/research.rs:5105-5118
\*     phase            -> lifecycle across assembly, validation, rehash, and verification
\*
\*   Operators / Actions -> Rust Functions:
\*     SourceIsBound              -> src/research/source_acceptance.rs:57-65 source_is_bound
\*     IsLightBusinessBody        -> src/research/source_acceptance.rs:67-425 is_business_description
\*     IsDeep5Body                -> src/research/source_acceptance.rs:486-606 is_deep5_body
\*     IsDeep12BusinessBody       -> src/research/source_acceptance.rs:51-55, 608-750
\*                                   deep12_business_sections_acceptable / is_deep12_business_body
\*     CurrentAnnualSourceAcceptable
\*                                -> src/research.rs:309-319 current_annual_source_acceptable
\*     ValidatePack               -> src/research/source_acceptance.rs:11-47
\*                                   validate_pack / validate_sections / pack_is_acceptable
\*     ExtractAnnualFallback      -> src/research_annual.rs:63-206 extract_annual_source_sections
\*                                   + src/research.rs:4459-4488, 4493-4568
\*     StartAssembly              -> src/research.rs:4007-4039 EvidencePack::assemble_with_amendments
\*     CheckInputIntegrity        -> src/research.rs:4044-4057, 4108-4112 reference/SHA-256 checks
\*     ExtractOriginal            -> src/research.rs:4113-4140 + src/research_annual.rs:63-206
\*     ProcessAmendment           -> src/research.rs:4144-4198 per-amendment independent extraction
\*     BuildAndValidatePack       -> src/research.rs:4260-4308 build/build_group + validate_pack
\*                                   + post-build metadata/owner_inputs mutation (packHashFresh = FALSE)
\*     RehashPack                 -> src/research.rs:4309, 4841-4849 rehash_pack(&mut pack)
\*     TamperPackHash             -> [Environment Fault] post-assembly pack/hash mutation prior to
\*                                   verify_answers_with_semantics (src/research.rs:4962-4969)
\*     VerifyAnswersAndReplay     -> src/research.rs:4937-5126 verify_answers / verify_answers_legacy
\*                                   invoked by src/workflow/engine.rs:11-55, 441-452
\*     StartDirectPackCheck       -> src/research.rs:3878-3957 EvidencePack::build / loaded pack
\*     ValidateDirectPack         -> src/research.rs:289-291 group_source_evidence_acceptable /
\*                                   src/research/source_acceptance.rs:11-47 validate_pack
\*     DoneStutter                -> terminal stutter (deadlock freedom)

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

\* ---------------------------------------------------------------------------
\* Pure acceptance & fallback operators matching source_acceptance.rs & research_annual.rs
\* ---------------------------------------------------------------------------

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

\* src/research/source_acceptance.rs:57-65
SourceIsBound(refs, s) ==
    /\ s.ref /= "NONE"
    /\ \E sr \in refs :
           /\ sr.kind \in {"annual_report", "annual_report_amendment"}
           /\ sr.ref = s.ref

\* src/research/source_acceptance.rs:11-43
\* Note: Deep 1-2 is intentionally excluded from validate_pack (current-only contract).
ValidatePack(sc, secs, refs) ==
    LET boundAnnual == {s \in secs : s.source = "annual_report" /\ SourceIsBound(refs, s)}
    IN /\ (sc = "light" => \E s \in boundAnnual : IsLightBusinessBody(s.kind))
       /\ (sc = "deep5" => \E s \in boundAnnual : IsDeep5Body(s.kind))

\* Sections retained for an accepted filing: on deep12 with biz_substantive, models
\* Rust retaining both Item 1 Business and a companion Item 1A Risk section in the
\* same filing (matching section_terms("deep", {1, 2}) and .any(...) acceptance).
RetainedFilingSections(sc, refId, kind) ==
    IF sc = "deep12" /\ kind = "biz_substantive" THEN
        {[source |-> "annual_report", ref |-> refId, kind |-> "biz_substantive"],
         [source |-> "annual_report", ref |-> refId, kind |-> "risk_substantive"]}
    ELSE
        {[source |-> "annual_report", ref |-> refId, kind |-> kind]}

\* src/research_annual.rs:63-206
\* Propagates Error::Limit from BOTH extract_html_sections and extract_business_body
\* without falling back to recoverable_headings.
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

\* ---------------------------------------------------------------------------
\* Initial State & Transitions
\* ---------------------------------------------------------------------------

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

\* src/research.rs:4044-4057 (empty ref, collision with filing_id, duplicate ref, SHA-256)
\* and 4108-4112 (original filing SHA-256).
CheckInputIntegrity ==
    /\ phase = "CheckingIntegrity"
    /\ IF (amendCount >= 1 /\ (~amendHashOk \/ amendRefValidity /= "ok")) \/ ~origHashOk THEN
           phase' = "Rejected"
       ELSE
           phase' = "ExtractingOriginal"
    /\ UNCHANGED <<InputVars, directBinding, fallbackUsed, amendFallbackUsed,
                   packSections, sourceRefs, extractionGaps, packHashFresh,
                   hashTampered, citedRef, answerAssessment>>

\* src/research.rs:4113-4140 + src/research_annual.rs:63-206
ExtractOriginal ==
    /\ phase = "ExtractingOriginal"
    /\ IF engineMode = "historical" THEN
           \* Historical 0.2.0-0.2.3: legacy extract_html_sections only; no current gate.
           IF origOrdinary \in {"none", "limit_err"} THEN
               /\ phase' = "Rejected"
               /\ UNCHANGED <<fallbackUsed, packSections, sourceRefs>>
           ELSE
               /\ fallbackUsed' = "ordinary"
               /\ packSections' = {[source |-> "annual_report", ref |-> "orig_ref", kind |-> origOrdinary]}
               /\ sourceRefs' = {[kind |-> "annual_report", ref |-> "orig_ref"]}
               /\ phase' = "ProcessingAmendment"
       ELSE
           \* Current engine: without_inert_html_regions + extract_annual_source_sections
           \* + current_annual_source_acceptable gate (research.rs:4121-4133).
           LET res == ExtractAnnualFallback(scope, origOrdinary, origBizBody, origRecovered)
           IN IF res.status \in {"limit_err", "not_found"} THEN
                  /\ fallbackUsed' = res.method
                  /\ phase' = "Rejected"
                  /\ UNCHANGED <<packSections, sourceRefs>>
              ELSE IF ~CurrentAnnualSourceAcceptable(scope, {res.kind}) THEN
                  \* Unqualified original fails immediately; amendment cannot rescue it.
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

\* src/research.rs:4144-4198 (processes 0, 1, or 2 ordered amendments)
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

\* src/research.rs:4260-4308: build/build_group hashes first, then mutates scope_filters,
\* source_refs, extraction_gaps, and owner_inputs, leaving packHashFresh = FALSE until RehashPack.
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

\* src/research.rs:4309, 4841-4849: rehash_pack(&mut pack) refreshes pack.pack_hash.
RehashPack ==
    /\ phase = "PendingRehash"
    /\ packHashFresh' = TRUE
    /\ phase' = "Assembled"
    /\ UNCHANGED <<InputVars, directBinding, fallbackUsed, amendFallbackUsed,
                   packSections, sourceRefs, extractionGaps, hashTampered, citedRef, answerAssessment>>

\* [Environment Fault]: post-assembly tampering or stale hash prior to verify_answers_with_semantics.
TamperPackHash ==
    /\ phase = "Assembled"
    /\ packHashFresh = TRUE
    /\ packHashFresh' = FALSE
    /\ hashTampered' = TRUE
    /\ UNCHANGED <<InputVars, directBinding, fallbackUsed, amendFallbackUsed,
                   packSections, sourceRefs, extractionGaps, citedRef, answerAssessment, phase>>

\* src/research.rs:4937-5126 + src/workflow/engine.rs:441-452
\* Verifies pack hash integrity (4962-4969: fails closed with Error::Integrity if ~packHashFresh)
\* and latest amendment citation freshness (5021, 5105-5118) without retroactively breaking
\* historical 0.2.0-0.2.3 replay.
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

\* Direct pack binding probe modeling EvidencePack::build (src/research.rs:3878-3957)
\* and source_acceptance::validate_pack (src/research/source_acceptance.rs:11-65)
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

\* ---------------------------------------------------------------------------
\* Invariants & Temporal Properties
\* ---------------------------------------------------------------------------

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

\* Light requires a substantive bound annual-report business description.
LightRequiresSubstantiveBoundBusiness ==
    ((phase \in {"PendingRehash", "Assembled", "Verified"} /\ engineMode = "current" /\ scope = "light")
     \/ (phase = "DirectAccepted" /\ scope = "light")) =>
        \E s \in packSections :
            s.source = "annual_report"
            /\ SourceIsBound(sourceRefs, s)
            /\ IsLightBusinessBody(s.kind)

\* Deep Filter 5 requires a substantive bound annual-report risk/body section.
Deep5RequiresSubstantiveBoundRisk ==
    ((phase \in {"PendingRehash", "Assembled", "Verified"} /\ engineMode = "current" /\ scope = "deep5")
     \/ (phase = "DirectAccepted" /\ scope = "deep5")) =>
        \E s \in packSections :
            s.source = "annual_report"
            /\ SourceIsBound(sourceRefs, s)
            /\ IsDeep5Body(s.kind)

\* Current-only Deep 1-2 requires substantive business economics per retained filing
\* (matching Rust's per-filing .any(...) contract while allowing companion risk sections).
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

\* Historical 0.2.0-0.2.3 Deep 1-2 replay is NEVER retroactively broken by the current Deep 1-2 gate
\* (provided pack hash is not tampered post-assembly).
HistoricalDeep12ReplayPreserved ==
    (engineMode = "historical"
     /\ scope = "deep12"
     /\ origHashOk
     /\ origOrdinary = "admin_pay_gov"
     /\ (amendCount = 0 \/ (amendHashOk /\ amendRefValidity = "ok" /\ amendOrdinary /= "limit_err"))) =>
        (phase /= "Rejected" \/ hashTampered)

\* Empty, colliding (== filing_id), or duplicate amendment references fail closed before extraction.
CollisionAndDuplicateAmendmentRejected ==
    (amendCount >= 1 /\ amendRefValidity /= "ok") =>
        phase \notin {"ExtractingOriginal", "ProcessingAmendment", "BuildingPack",
                      "PendingRehash", "Assembled", "Verified"}

\* An acceptable amendment can NEVER rescue an unqualified original filing under current extraction.
AmendmentCannotRescueUnqualifiedOriginal ==
    (phase \in {"PendingRehash", "Assembled", "Verified"} /\ engineMode = "current" /\ AcceptanceRequired(scope)) =>
        \E s \in packSections :
            s.ref = "orig_ref" /\ SectionAcceptableForScope(scope, s.kind)

\* Under current extraction, unqualified amendments are excluded per filing and flagged in gaps,
\* while still recorded in sourceRefs so verify_answers downgrades annual-report answers to unknown.
UnqualifiedAmendmentExcludedAndFlagged ==
    (phase \in {"PendingRehash", "Assembled", "Verified"} /\ engineMode = "current" /\ amendCount >= 1) =>
        LET aRefs == IF amendCount = 2 THEN {"amend1_ref", "amend2_ref"} ELSE {"amend1_ref"}
        IN \A ar \in aRefs :
               /\ [kind |-> "annual_report_amendment", ref |-> ar] \in sourceRefs
               /\ ((\E s \in packSections : s.ref = ar) /\ AcceptanceRequired(scope)) =>
                      (\E s \in packSections : s.ref = ar /\ SectionAcceptableForScope(scope, s.kind))
               /\ ((\A s \in packSections : s.ref /= ar) =>
                      "amend_without_section" \in extractionGaps)

\* Non-NotFound extraction errors (Limit) from ordinary OR business_body extraction on
\* EITHER original OR amendment propagate immediately without triggering fallback.
LimitErrorNeverFallsBack ==
    /\ (origHashOk /\ origOrdinary = "limit_err") =>
           (phase \notin {"PendingRehash", "Assembled", "Verified"} /\ fallbackUsed = "none")
    /\ (engineMode = "current" /\ scope = "light" /\ origHashOk /\ origBizBody = "limit_err") =>
           (phase \notin {"PendingRehash", "Assembled", "Verified"} /\ fallbackUsed = "none")
    /\ (amendCount >= 1 /\ origHashOk /\ amendHashOk /\ amendRefValidity = "ok"
        /\ (amendOrdinary = "limit_err"
            \/ (engineMode = "current" /\ scope = "light" /\ amendBizBody = "limit_err"))) =>
           (phase \notin {"PendingRehash", "Assembled", "Verified"} /\ amendFallbackUsed = "none")

\* Source binding enforcement: gated direct packs never accept empty, orphan, or proxy-only refs.
UnboundSectionNeverAcceptedForGatedDirectPack ==
    (phase = "DirectAccepted" /\ scope \in {"light", "deep5"}) =>
        directBinding \in {"bound_annual", "bound_amendment"}

\* Verified packs ALWAYS pass pack-hash integrity verification (never verified while stale/tampered).
PackHashIntegrityBeforeVerification ==
    phase = "Verified" => (packHashFresh /\ ~hashTampered)

\* Stale citations (original or earlier amendment when a newer amendment exists) or
\* unresolved/ambiguous amendments downgrade verified answers to unknown.
StaleOrUnresolvedAmendmentDowngradesAnswer ==
    (phase = "Verified"
     /\ amendCount >= 1
     /\ ("amend_without_section" \in extractionGaps
         \/ "chrono_ambiguous" \in extractionGaps
         \/ citedRef /= LatestAmendRef(amendCount))) =>
        answerAssessment = "unknown"

\* Acceptable ordinary extraction is returned unchanged without invoking fallbacks.
OrdinaryAcceptableNeverReplacedByFallback ==
    (phase \in {"PendingRehash", "Assembled", "Verified"}
     /\ engineMode = "current"
     /\ origOrdinary \in ContentKinds
     /\ (~AcceptanceRequired(scope) \/ SectionAcceptableForScope(scope, origOrdinary))) =>
        fallbackUsed = "ordinary"

\* ---------------------------------------------------------------------------
\* Temporal Properties
\* ---------------------------------------------------------------------------

TerminalPhaseAbsorbing ==
    [][(phase \in TerminalPhases) => (phase' = phase /\ answerAssessment' = answerAssessment)]_vars

InputsImmutableAfterStart ==
    [][(phase /= "Init") => (InputVars' = InputVars)]_vars

EventuallyTerminates ==
    <>(phase \in TerminalPhases)
====
