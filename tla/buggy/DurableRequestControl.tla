---- MODULE DurableRequestControl ----
EXTENDS Naturals, FiniteSets

CONSTANTS Workers, MaxTime, MaxRetries

VARIABLES
    now,
    dbResOwner,       \* "NONE" or w \in Workers
    dbResUntil,       \* 0..MaxTime
    dbCooldown,       \* "NONE", "TIMED", "INDEFINITE"
    dbCooldownUntil,  \* 0..MaxTime
    memActiveRes,     \* [Workers -> BOOLEAN] (self.active_reservations)
    memCooldown,      \* [Workers -> {"NONE", "TIMED", "INDEFINITE"}] (self.cooldowns for non-paced)
    memCooldownUntil, \* [Workers -> 0..MaxTime]
    pacingCooldown,   \* "NONE", "TIMED", "INDEFINITE"
    pacingLastStart,  \* 0..MaxTime
    pc,               \* [Workers -> {"Idle", "DbReserved", "Paced", "HttpDone", "LeakedEarlyExit", "Starved"}]
    retries           \* [Workers -> 0..MaxRetries]

vars == <<now, dbResOwner, dbResUntil, dbCooldown, dbCooldownUntil,
          memActiveRes, memCooldown, memCooldownUntil, pacingCooldown,
          pacingLastStart, pc, retries>>

Init ==
    /\ now = 1
    /\ dbResOwner = "NONE"
    /\ dbResUntil = 0
    /\ dbCooldown = "NONE"
    /\ dbCooldownUntil = 0
    /\ memActiveRes = [w \in Workers |-> FALSE]
    /\ memCooldown = [w \in Workers |-> "NONE"]
    /\ memCooldownUntil = [w \in Workers |-> 0]
    /\ pacingCooldown = "NONE"
    /\ pacingLastStart = 0
    /\ pc = [w \in Workers |-> "Idle"]
    /\ retries = [w \in Workers |-> 0]

\* transport.rs:757-770 -> market_evidence_store.rs:1594-1675
ReserveDb(w) ==
    /\ pc[w] = "Idle"
    /\ dbCooldown /= "INDEFINITE"
    /\ ~(dbCooldown = "TIMED" /\ dbCooldownUntil > now)
    /\ ~(dbResOwner /= "NONE" /\ dbResUntil > now)
    /\ dbResOwner' = w
    /\ dbResUntil' = IF now + 2 <= MaxTime THEN now + 2 ELSE MaxTime
    /\ memActiveRes' = [memActiveRes EXCEPT ![w] = TRUE]
    /\ pc' = [pc EXCEPT ![w] = "DbReserved"]
    /\ UNCHANGED <<now, dbCooldown, dbCooldownUntil, memCooldown, memCooldownUntil,
                   pacingCooldown, pacingLastStart, retries>>

\* transport.rs:771-774: pacing.reserve() returns Hold(detail) -> EARLY RETURN WITHOUT finish_request()!
PacingEarlyReturnBug(w) ==
    /\ pc[w] = "DbReserved"
    /\ pacingCooldown /= "NONE"
    /\ pc' = [pc EXCEPT ![w] = "LeakedEarlyExit"]
    /\ UNCHANGED <<now, dbResOwner, dbResUntil, dbCooldown, dbCooldownUntil,
                   memActiveRes, memCooldown, memCooldownUntil, pacingCooldown,
                   pacingLastStart, retries>>

\* request_pacing.rs:55-89: pacing.reserve() Wait branch (non-FIFO, retries up to MaxRetries)
PacingWaitOrStart(w) ==
    /\ pc[w] = "DbReserved"
    /\ pacingCooldown = "NONE"
    /\ IF pacingLastStart = now THEN
          IF retries[w] + 1 >= MaxRetries THEN
              /\ pc' = [pc EXCEPT ![w] = "Starved"]
              /\ retries' = [retries EXCEPT ![w] = retries[w] + 1]
              /\ UNCHANGED pacingLastStart
          ELSE
              /\ retries' = [retries EXCEPT ![w] = retries[w] + 1]
              /\ UNCHANGED <<pc, pacingLastStart>>
       ELSE
          /\ pacingLastStart' = now
          /\ pc' = [pc EXCEPT ![w] = "Paced"]
          /\ retries' = [retries EXCEPT ![w] = 0]
    /\ UNCHANGED <<now, dbResOwner, dbResUntil, dbCooldown, dbCooldownUntil,
                   memActiveRes, memCooldown, memCooldownUntil, pacingCooldown>>

\* transport.rs:791-799 + 886-899: 429 received; register_cooldown overwrites memCooldown (bug for non-paced)
Http429(w, isIndef, untilT) ==
    /\ pc[w] = "Paced"
    /\ pacingCooldown' = IF pacingCooldown = "INDEFINITE" \/ isIndef THEN "INDEFINITE" ELSE "TIMED"
    /\ memCooldown' = [memCooldown EXCEPT ![w] = IF isIndef THEN "INDEFINITE" ELSE "TIMED"]
    /\ memCooldownUntil' = [memCooldownUntil EXCEPT ![w] = IF isIndef THEN 0 ELSE untilT]
    /\ dbCooldown' = IF dbCooldown = "INDEFINITE" \/ isIndef THEN "INDEFINITE" ELSE "TIMED"
    /\ dbCooldownUntil' = IF dbCooldown = "INDEFINITE" \/ isIndef THEN 0
                          ELSE IF untilT > dbCooldownUntil THEN untilT ELSE dbCooldownUntil
    /\ dbResOwner' = "NONE"
    /\ dbResUntil' = 0
    /\ memActiveRes' = [memActiveRes EXCEPT ![w] = FALSE]
    /\ pc' = [pc EXCEPT ![w] = "Idle"]
    /\ UNCHANGED <<now, pacingLastStart, retries>>

\* transport.rs:880-882: normal HTTP completion releases reservation
HttpOkFinish(w) ==
    /\ pc[w] = "Paced"
    /\ IF memActiveRes[w] /\ dbResOwner = w THEN
          /\ dbResOwner' = "NONE"
          /\ dbResUntil' = 0
          /\ memActiveRes' = [memActiveRes EXCEPT ![w] = FALSE]
       ELSE
          /\ memActiveRes' = [memActiveRes EXCEPT ![w] = FALSE]
          /\ UNCHANGED <<dbResOwner, dbResUntil>>
    /\ pc' = [pc EXCEPT ![w] = "Idle"]
    /\ UNCHANGED <<now, dbCooldown, dbCooldownUntil, memCooldown, memCooldownUntil,
                   pacingCooldown, pacingLastStart, retries>>

\* market_evidence_store.rs:1572-1579: clear_cooldown removes memActiveRes WITHOUT clearing DB reservation!
ClearCooldownBug(w) ==
    /\ dbCooldown' = "NONE"
    /\ dbCooldownUntil' = 0
    /\ memActiveRes' = [memActiveRes EXCEPT ![w] = FALSE]
    /\ UNCHANGED <<now, dbResOwner, dbResUntil, memCooldown, memCooldownUntil,
                   pacingCooldown, pacingLastStart, pc, retries>>

Tick ==
    /\ now < MaxTime
    /\ now' = now + 1
    /\ UNCHANGED <<dbResOwner, dbResUntil, dbCooldown, dbCooldownUntil,
                   memActiveRes, memCooldown, memCooldownUntil, pacingCooldown,
                   pacingLastStart, pc, retries>>

\* External peer publishes pacing cooldown while w is between ReserveDb and Pacing
PeerSetsPacingCooldown ==
    /\ pacingCooldown = "NONE"
    /\ pacingCooldown' = "TIMED"
    /\ UNCHANGED <<now, dbResOwner, dbResUntil, dbCooldown, dbCooldownUntil,
                   memActiveRes, memCooldown, memCooldownUntil, pacingLastStart, pc, retries>>

Next ==
    \/ Tick
    \/ PeerSetsPacingCooldown
    \/ \E w \in Workers :
        \/ ReserveDb(w)
        \/ PacingEarlyReturnBug(w)
        \/ PacingWaitOrStart(w)
        \/ \E b \in {TRUE, FALSE}, t \in 1..MaxTime : Http429(w, b, t)
        \/ HttpOkFinish(w)
        \/ ClearCooldownBug(w)

\* INVARIANTS
NoLeakedReservationOnEarlyExit ==
    \A w \in Workers : (pc[w] \in {"LeakedEarlyExit", "Starved"}) => (dbResOwner /= w)

OwnershipSynced ==
    \A w \in Workers : (dbResOwner = w /\ dbResUntil > now) => memActiveRes[w]

MemCooldownMonotonic ==
    \A w \in Workers :
        (memCooldown[w] = "INDEFINITE") => (memCooldown'[w] = "INDEFINITE")

====
