---- MODULE UsUniverseAndGrouping ----
EXTENDS Naturals, FiniteSets

\* Full-US operating-equity listing discovery, per-listing filtering,
\* SEC CIK multi-class grouping, class market-cap summation, and Step 0
\* investable-cap issuer ranking.
\*
\* Refinement Map to Rust:
\*   Variables -> Rust Persistent / Runtime State:
\*     foreignPolicy -> src/sources/us_universe.rs::UsUniverseFilterConfig.foreign_issuers
\*                      (ForeignIssuerPolicy::Exclude | ForeignIssuerPolicy::Include;
\*                       driven by src/policy.rs:84 Filter4Policy::include_foreign_private_issuers)
\*     secCikReq     -> src/sources/us_universe.rs::UsUniverseFilterConfig.sec_cik
\*                      (SecCikRequirement::Optional | SecCikRequirement::Required)
\*     minCapActive  -> src/policy.rs::Filter4Policy::min_investable_market_cap.is_some()
\*     secFeedOk     -> src/sources/us_universe.rs::RawUsFeeds.sec_ok
\*                      (when !sec_ok under Optional, sec_entries is empty so every listing gets
\*                       cik = None and falls back to EquityIssuerKey::Provisional(symbol))
\*     processed     -> Nasdaq Trader directory rows iterated in
\*                      src/sources/us_universe.rs::filter_us_operating_equities
\*                      (note: collect_full_us passes &empty_metadata for name-based SPAC/ADR
\*                       filtering; filter_us_operating_equities accepts caller-supplied CikMetadata)
\*     kept          -> src/sources/us_universe.rs::UsFilterResult.listings
\*     excluded      -> src/sources/us_universe.rs::UsFilterResult.excluded
\*     cikGroups     -> map keyed by EquityIssuerKey (Cik(String) | Provisional(String))
\*                      to CikEquityGroup.listings in src/sources/us_universe.rs::group_by_cik
\*     groupCap      -> combined issuer market cap via src/sources/us_universe.rs::sum_class_market_caps
\*                      (downstream Filter 4 valuation computes multi-class equity via
\*                       src/filter4/share_classes.rs::{filed_equity, normalized_listing_shares})
\*     rankedGroups  -> issuer-level representative cohort eligible for ranking in
\*                      src/filter4.rs::rank_universe (inline p.min_investable_market_cap guard,
\*                       mirroring helper src/sources/us_universe.rs::is_investable_for_ranking)
\*     phase         -> pipeline lifecycle across fetch_raw_us_feeds,
\*                      filter_us_operating_equities, group_by_cik, and rank_universe
\*
\*   Actions -> Rust Functions:
\*     StartDiscovery        -> src/sources/us_universe.rs::{collect_full_us, fetch_raw_us_feeds}
\*                              (fails closed when !sec_ok && sec_cik == SecCikRequirement::Required)
\*     FilterOneListing      -> src/sources/us_universe.rs::{classify_and_record_listing,
\*                              exclusion_reason, non_common_instrument_reason}
\*     FinishFiltering       -> completion of filter_us_operating_equities loop
\*     BuildCikGroupsAndCaps -> src/sources/us_universe.rs::{group_by_cik, sum_class_market_caps}
\*     RankInvestableGroups  -> src/filter4.rs::rank_universe (inline min_investable_market_cap check;
\*                              equivalent to src/sources/us_universe.rs::is_investable_for_ranking)
\*     DoneStutter           -> terminal stutter after Ranked or AbortedFeed

CONSTANTS
    Listings,
    MinInvestableCap,
    dualA,
    dualB,
    dualPref,
    spac,
    etf,
    foreign20f,
    noCikCommon,
    nanoCommon

ASSUME /\ Listings = {dualA, dualB, dualPref, spac, etf, foreign20f, noCikCommon, nanoCommon}
       /\ Cardinality(Listings) = 8
       /\ MinInvestableCap = 50

GroupKeys == {
    "CIK_DUAL", "CIK_FORN", "CIK_NANO",
    "PROV_DUALA", "PROV_DUALB", "PROV_FORN", "PROV_NANO", "PROV_NOCIK"
}

VARIABLES
    foreignPolicy,  \* "Exclude" | "Include"
    secCikReq,      \* "Optional" | "Required"
    minCapActive,   \* BOOLEAN
    secFeedOk,      \* BOOLEAN
    processed,      \* \subseteq Listings
    kept,           \* \subseteq Listings
    excluded,       \* \subseteq Listings
    cikGroups,      \* [GroupKeys -> SUBSET Listings]
    groupCap,       \* [GroupKeys -> 0..400]
    rankedGroups,   \* \subseteq GroupKeys
    phase           \* "Init" | "Filtering" | "Filtered" | "Grouped" | "Ranked" | "AbortedFeed"

vars == <<
    foreignPolicy,
    secCikReq,
    minCapActive,
    secFeedOk,
    processed,
    kept,
    excluded,
    cikGroups,
    groupCap,
    rankedGroups,
    phase
>>

\* Pure listing attribute operators
IsOperatingCommon(l) ==
    l \in {dualA, dualB, foreign20f, noCikCommon, nanoCommon}

IsForeign20F(l) ==
    l = foreign20f

\* When secFeedOk = FALSE (under Optional), sec_entries is empty so every listing has cik = None.
HasSecCik(l) ==
    secFeedOk /\ l /= noCikCommon

CapOf(l) ==
    IF l \in {dualA, dualB} THEN 30
    ELSE IF l = nanoCommon THEN 20
    ELSE 100

GroupKeyOf(l) ==
    IF secFeedOk THEN
        IF l \in {dualA, dualB, dualPref} THEN "CIK_DUAL"
        ELSE IF l = foreign20f THEN "CIK_FORN"
        ELSE IF l = nanoCommon THEN "CIK_NANO"
        ELSE IF l = noCikCommon THEN "PROV_NOCIK"
        ELSE "NONE"
    ELSE
        IF l = dualA THEN "PROV_DUALA"
        ELSE IF l = dualB THEN "PROV_DUALB"
        ELSE IF l = foreign20f THEN "PROV_FORN"
        ELSE IF l = nanoCommon THEN "PROV_NANO"
        ELSE IF l = noCikCommon THEN "PROV_NOCIK"
        ELSE "NONE"

RECURSIVE SumCaps(_)
SumCaps(S) ==
    IF S = {} THEN 0
    ELSE LET x == CHOOSE y \in S : TRUE
         IN CapOf(x) + SumCaps(S \ {x})

ShouldKeep(l) ==
    /\ IsOperatingCommon(l)
    /\ (~IsForeign20F(l) \/ foreignPolicy = "Include")
    /\ (HasSecCik(l) \/ secCikReq = "Optional")

Init ==
    /\ foreignPolicy = "Exclude"
    /\ secCikReq = "Optional"
    /\ minCapActive = FALSE
    /\ secFeedOk = TRUE
    /\ processed = {}
    /\ kept = {}
    /\ excluded = {}
    /\ cikGroups = [g \in GroupKeys |-> {}]
    /\ groupCap = [g \in GroupKeys |-> 0]
    /\ rankedGroups = {}
    /\ phase = "Init"

StartDiscovery(fPol, cikReq, capFilter, secOk) ==
    /\ phase = "Init"
    /\ fPol \in {"Exclude", "Include"}
    /\ cikReq \in {"Optional", "Required"}
    /\ capFilter \in BOOLEAN
    /\ secOk \in BOOLEAN
    /\ foreignPolicy' = fPol
    /\ secCikReq' = cikReq
    /\ minCapActive' = capFilter
    /\ secFeedOk' = secOk
    /\ processed' = {}
    /\ kept' = {}
    /\ excluded' = {}
    /\ cikGroups' = [g \in GroupKeys |-> {}]
    /\ groupCap' = [g \in GroupKeys |-> 0]
    /\ rankedGroups' = {}
    /\ phase' = IF ~secOk /\ cikReq = "Required"
                THEN "AbortedFeed"
                ELSE "Filtering"

FilterOneListing(l) ==
    /\ phase = "Filtering"
    /\ l \in (Listings \ processed)
    /\ processed' = processed \cup {l}
    /\ IF ShouldKeep(l)
       THEN /\ kept' = kept \cup {l}
            /\ excluded' = excluded
       ELSE /\ kept' = kept
            /\ excluded' = excluded \cup {l}
    /\ UNCHANGED <<foreignPolicy, secCikReq, minCapActive, secFeedOk,
                   cikGroups, groupCap, rankedGroups, phase>>

FinishFiltering ==
    /\ phase = "Filtering"
    /\ processed = Listings
    /\ phase' = "Filtered"
    /\ UNCHANGED <<foreignPolicy, secCikReq, minCapActive, secFeedOk,
                   processed, kept, excluded, cikGroups, groupCap, rankedGroups>>

\* Only kept operating-common listings enter CIK multi-class groups & market-cap sums.
BuildCikGroupsAndCaps ==
    /\ phase = "Filtered"
    /\ LET nextGroups == [g \in GroupKeys |-> {l \in kept : GroupKeyOf(l) = g}]
       IN /\ cikGroups' = nextGroups
          /\ groupCap' = [g \in GroupKeys |-> SumCaps(nextGroups[g])]
    /\ phase' = "Grouped"
    /\ UNCHANGED <<foreignPolicy, secCikReq, minCapActive, secFeedOk,
                   processed, kept, excluded, rankedGroups>>

RankInvestableGroups ==
    /\ phase = "Grouped"
    /\ rankedGroups' = {g \in GroupKeys :
           /\ cikGroups[g] /= {}
           /\ (~minCapActive \/ groupCap[g] >= MinInvestableCap)}
    /\ phase' = "Ranked"
    /\ UNCHANGED <<foreignPolicy, secCikReq, minCapActive, secFeedOk,
                   processed, kept, excluded, cikGroups, groupCap>>

DoneStutter ==
    /\ phase \in {"Ranked", "AbortedFeed"}
    /\ UNCHANGED vars

Next ==
    \/ \E fPol \in {"Exclude", "Include"},
          cikReq \in {"Optional", "Required"},
          capFilter \in BOOLEAN,
          secOk \in BOOLEAN :
            StartDiscovery(fPol, cikReq, capFilter, secOk)
    \/ \E l \in (Listings \ processed) : FilterOneListing(l)
    \/ FinishFiltering
    \/ BuildCikGroupsAndCaps
    \/ RankInvestableGroups
    \/ DoneStutter

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ foreignPolicy \in {"Exclude", "Include"}
    /\ secCikReq \in {"Optional", "Required"}
    /\ minCapActive \in BOOLEAN
    /\ secFeedOk \in BOOLEAN
    /\ processed \subseteq Listings
    /\ kept \subseteq Listings
    /\ excluded \subseteq Listings
    /\ cikGroups \in [GroupKeys -> SUBSET Listings]
    /\ groupCap \in [GroupKeys -> 0..400]
    /\ rankedGroups \subseteq GroupKeys
    /\ phase \in {"Init", "Filtering", "Filtered", "Grouped", "Ranked", "AbortedFeed"}

NoNonCommonInAnyCikGroup ==
    \A g \in GroupKeys : \A l \in cikGroups[g] : IsOperatingCommon(l)

SameCikCommonClassesGroupedTogether ==
    (phase \in {"Grouped", "Ranked"} /\ secFeedOk) =>
        (dualA \in cikGroups["CIK_DUAL"]
         /\ dualB \in cikGroups["CIK_DUAL"]
         /\ dualPref \notin cikGroups["CIK_DUAL"])

DualClassCombinedCapPassesFloor ==
    (phase = "Ranked" /\ minCapActive /\ secFeedOk) =>
        ("CIK_DUAL" \in rankedGroups /\ groupCap["CIK_DUAL"] = 60)

SecOutageSplitsDualClassIntoProvisional ==
    (phase = "Ranked" /\ ~secFeedOk /\ minCapActive) =>
        (cikGroups["CIK_DUAL"] = {}
         /\ dualA \in cikGroups["PROV_DUALA"]
         /\ dualB \in cikGroups["PROV_DUALB"]
         /\ "PROV_DUALA" \notin rankedGroups
         /\ "PROV_DUALB" \notin rankedGroups)

NanoCapGroupExcludedFromRanking ==
    (phase = "Ranked" /\ minCapActive) =>
        ("CIK_NANO" \notin rankedGroups /\ "PROV_NANO" \notin rankedGroups)

RequiredCikRejectsProvisional ==
    (phase \in {"Grouped", "Ranked"} /\ secCikReq = "Required") =>
        cikGroups["PROV_NOCIK"] = {}

RequiredCikOutageFailsClosed ==
    phase \in {"Filtering", "Filtered", "Grouped", "Ranked"} =>
        (secFeedOk \/ secCikReq = "Optional")

ForeignPolicyRespected ==
    phase \in {"Filtered", "Grouped", "Ranked"} =>
        (foreign20f \in kept <=> foreignPolicy = "Include")

ListingConservation ==
    phase \in {"Filtered", "Grouped", "Ranked"} =>
        (kept \cup excluded = Listings /\ kept \cap excluded = {})
====
