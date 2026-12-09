---- MODULE CardPackIngestAndRevision ----
EXTENDS Naturals

\* Buggy cards.rs & decision.rs:
\* 1. coverage() checks key.ends_with("/research/light"), missing current-engine keys
\* 2. explain() filters ALL stage=="deep" answers by security_ticker, dropping Deep12/Deep3/Deep5/Deep6
\* 3. require_revised_filter4 demotes ReadyForDecision->DeepReview without updating coverage.queue
VARIABLES
    currentEngine,
    lightRecorded,
    deep12Recorded,
    deep4Recorded,
    coverageLightCount,
    explainDeep12Visible,
    companyStatus,      \* "ready" | "deep_review"
    coverageQueue,      \* 0 or 1
    phase               \* "init" | "ingested" | "audited" | "done"

vars == <<currentEngine, lightRecorded, deep12Recorded, deep4Recorded,
          coverageLightCount, explainDeep12Visible, companyStatus, coverageQueue, phase>>

Init ==
    /\ currentEngine = TRUE
    /\ lightRecorded = FALSE
    /\ deep12Recorded = FALSE
    /\ deep4Recorded = FALSE
    /\ coverageLightCount = 0
    /\ explainDeep12Visible = FALSE
    /\ companyStatus = "ready"
    /\ coverageQueue = 0
    /\ phase = "init"

IngestCards ==
    /\ phase = "init"
    /\ lightRecorded' = TRUE
    /\ deep12Recorded' = TRUE
    /\ deep4Recorded' = TRUE
    /\ phase' = "ingested"
    /\ UNCHANGED <<currentEngine, coverageLightCount, explainDeep12Visible, companyStatus, coverageQueue>>

\* Bug 1 & 2: coverage misses current-engine light key; explain drops Deep12 (no security_ticker)
RunCoverageAndExplain ==
    /\ phase = "ingested"
    /\ coverageLightCount' = IF currentEngine THEN 0 ELSE 1
    /\ explainDeep12Visible' = IF currentEngine THEN FALSE ELSE TRUE
    /\ phase' = "audited"
    /\ UNCHANGED <<currentEngine, lightRecorded, deep12Recorded, deep4Recorded, companyStatus, coverageQueue>>

\* Bug 3: require_revised_filter4 demotes ready -> deep_review but leaves coverageQueue = 0
ReviseFilter4 ==
    /\ phase = "audited"
    /\ companyStatus' = "deep_review"
    \* coverageQueue NOT recomputed!
    /\ phase' = "done"
    /\ UNCHANGED <<currentEngine, lightRecorded, deep12Recorded, deep4Recorded,
                   coverageLightCount, explainDeep12Visible, coverageQueue>>

Done ==
    /\ phase = "done"
    /\ UNCHANGED vars

Next ==
    \/ IngestCards
    \/ RunCoverageAndExplain
    \/ ReviseFilter4
    \/ Done

Spec == Init /\ [][Next]_vars

CoverageTracksCurrentLightTokens ==
    (phase \in {"audited", "done"} /\ lightRecorded) => coverageLightCount = 1
ExplainIncludesAllDeepParts ==
    (phase \in {"audited", "done"} /\ deep12Recorded) => explainDeep12Visible
RevisionCoverageConsistent ==
    (companyStatus = "deep_review") => coverageQueue = 1
====
