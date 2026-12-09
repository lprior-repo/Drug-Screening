---- MODULE CardPackIngestAndRevision ----
EXTENDS Naturals

\* Fixed cards.rs & decision.rs:
\* 1. coverage() checks registered.part == Part::Light && !registered.audit
\* 2. explain() scopes security_ticker filter strictly to Part::Deep4
\* 3. require_revised_filter4 recomputes coverage.queue and near_misses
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
    /\ currentEngine \in BOOLEAN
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

RunCoverageAndExplain ==
    /\ phase = "ingested"
    /\ coverageLightCount' = IF lightRecorded THEN 1 ELSE 0
    /\ explainDeep12Visible' = deep12Recorded
    /\ phase' = "audited"
    /\ UNCHANGED <<currentEngine, lightRecorded, deep12Recorded, deep4Recorded, companyStatus, coverageQueue>>

ReviseFilter4 ==
    /\ phase = "audited"
    /\ companyStatus' = "deep_review"
    /\ coverageQueue' = 1
    /\ phase' = "done"
    /\ UNCHANGED <<currentEngine, lightRecorded, deep12Recorded, deep4Recorded,
                   coverageLightCount, explainDeep12Visible>>

Done ==
    /\ phase = "done"
    /\ UNCHANGED vars

Next ==
    \/ IngestCards
    \/ RunCoverageAndExplain
    \/ ReviseFilter4
    \/ Done

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ currentEngine \in BOOLEAN
    /\ lightRecorded \in BOOLEAN
    /\ deep12Recorded \in BOOLEAN
    /\ deep4Recorded \in BOOLEAN
    /\ coverageLightCount \in {0, 1}
    /\ explainDeep12Visible \in BOOLEAN
    /\ companyStatus \in {"ready", "deep_review"}
    /\ coverageQueue \in {0, 1}
    /\ phase \in {"init", "ingested", "audited", "done"}

CoverageTracksCurrentLightTokens ==
    (phase \in {"audited", "done"} /\ lightRecorded) => coverageLightCount = 1
ExplainIncludesAllDeepParts ==
    (phase \in {"audited", "done"} /\ deep12Recorded) => explainDeep12Visible
RevisionCoverageConsistent ==
    (companyStatus = "deep_review") => coverageQueue = 1
====
