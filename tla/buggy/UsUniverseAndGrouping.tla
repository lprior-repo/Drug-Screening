---- MODULE UsUniverseAndGrouping ----
EXTENDS Naturals, FiniteSets

\* Buggy UsUniverseAndGrouping:
\* Groups all discovered listings sharing a CIK with any kept listing
\* (pulling preferred share dualPref into "CIK_DUAL" alongside dualA and dualB),
\* inflating groupCap["CIK_DUAL"] from 60 to 160 instead of filtering non-common
\* share classes before CIK grouping.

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

IsOperatingCommon(l) ==
    l \in {dualA, dualB, foreign20f, noCikCommon, nanoCommon}

IsForeign20F(l) ==
    l = foreign20f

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

\* BUG: groups all discovered listings sharing a CIK with any kept listing
\* (pulling dualPref into "CIK_DUAL" alongside dualA and dualB, inflating
\* groupCap["CIK_DUAL"] from 60 to 160).
BuildCikGroupsAndCaps ==
    /\ phase = "Filtered"
    /\ LET nextGroups == [g \in GroupKeys |->
               {l \in Listings : GroupKeyOf(l) = g /\ \E k \in kept : GroupKeyOf(k) = g}]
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
