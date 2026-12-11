---- MODULE DurableRequestControl ----
EXTENDS Naturals, FiniteSets, Sequences

\* Explicit, bug-free state machine for:
\*   - MarketEvidenceStore durable lease (src/market_evidence_store.rs)
\*   - RequestPacing FIFO ticket queue (src/sources/request_pacing.rs)
\*   - LiveProvider monotonic cooldown + RAII reservation release + lease-fenced HTTP (src/sources/transport.rs)

CONSTANTS Workers, MaxTime

VARIABLES
    now,
    dbResOwner,       \* "NONE" or w \in Workers
    dbResUntil,       \* 0..MaxTime
    dbCooldown,       \* "NONE", "TIMED", "INDEFINITE"
    dbCooldownUntil,  \* 0..MaxTime
    memActiveRes,     \* [Workers -> BOOLEAN]
    memCooldown,      \* [Workers -> {"NONE", "TIMED", "INDEFINITE"}]
    memCooldownUntil, \* [Workers -> 0..MaxTime]
    pacingCooldown,   \* "NONE", "TIMED", "INDEFINITE"
    pacingLastStart,  \* 0..MaxTime
    waitQueue,        \* Sequence of Workers (FIFO fairness — prevents starvation)
    pc                \* [Workers -> {"Idle", "DbReserved", "Queued", "Paced"}]

vars == <<now, dbResOwner, dbResUntil, dbCooldown, dbCooldownUntil,
          memActiveRes, memCooldown, memCooldownUntil, pacingCooldown,
          pacingLastStart, waitQueue, pc>>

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
    /\ waitQueue = <<>>
    /\ pc = [w \in Workers |-> "Idle"]

\* FIX 1: Check pacing & reserve FIFO slot BEFORE or WITH RAII guard that releases DB lease on early exit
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
                   pacingCooldown, pacingLastStart, waitQueue>>

\* FIX 2: RAII guard releases DB reservation if pacing rejects (cooldown active)
PacingRejectReleasesDb(w) ==
    /\ pc[w] = "DbReserved"
    /\ pacingCooldown /= "NONE"
    /\ IF memActiveRes[w] /\ dbResOwner = w THEN
          /\ dbResOwner' = "NONE"
          /\ dbResUntil' = 0
          /\ memActiveRes' = [memActiveRes EXCEPT ![w] = FALSE]
       ELSE
          /\ memActiveRes' = [memActiveRes EXCEPT ![w] = FALSE]
          /\ UNCHANGED <<dbResOwner, dbResUntil>>
    /\ pc' = [pc EXCEPT ![w] = "Idle"]
    /\ UNCHANGED <<now, dbCooldown, dbCooldownUntil, memCooldown, memCooldownUntil,
                   pacingCooldown, pacingLastStart, waitQueue>>

\* FIX 3: FIFO queue for RequestPacing (no thundering herd / starvation)
EnqueuePacing(w) ==
    /\ pc[w] = "DbReserved"
    /\ pacingCooldown = "NONE"
    /\ waitQueue' = Append(waitQueue, w)
    /\ pc' = [pc EXCEPT ![w] = "Queued"]
    /\ UNCHANGED <<now, dbResOwner, dbResUntil, dbCooldown, dbCooldownUntil,
                   memActiveRes, memCooldown, memCooldownUntil, pacingCooldown,
                   pacingLastStart>>

GrantPacingHead ==
    /\ Len(waitQueue) > 0
    /\ pacingCooldown = "NONE"
    /\ pacingLastStart < now
    /\ LET w == Head(waitQueue) IN
       IF dbResOwner = w /\ dbResUntil > now THEN
          /\ pacingLastStart' = now
          /\ waitQueue' = Tail(waitQueue)
          /\ pc' = [pc EXCEPT ![w] = "Paced"]
          /\ UNCHANGED <<memActiveRes>>
       ELSE
          \* Lease expired while waiting in pacing queue: fence & abort before HTTP!
          /\ waitQueue' = Tail(waitQueue)
          /\ pc' = [pc EXCEPT ![w] = "Idle"]
          /\ memActiveRes' = [memActiveRes EXCEPT ![w] = FALSE]
          /\ UNCHANGED <<pacingLastStart>>
    /\ UNCHANGED <<now, dbResOwner, dbResUntil, dbCooldown, dbCooldownUntil,
                   memCooldown, memCooldownUntil, pacingCooldown>>

AbortQueuedOnCooldown ==
    /\ Len(waitQueue) > 0
    /\ pacingCooldown /= "NONE"
    /\ LET w == Head(waitQueue) IN
       /\ waitQueue' = Tail(waitQueue)
       /\ IF memActiveRes[w] /\ dbResOwner = w THEN
             /\ dbResOwner' = "NONE"
             /\ dbResUntil' = 0
             /\ memActiveRes' = [memActiveRes EXCEPT ![w] = FALSE]
          ELSE
             /\ memActiveRes' = [memActiveRes EXCEPT ![w] = FALSE]
             /\ UNCHANGED <<dbResOwner, dbResUntil>>
       /\ pc' = [pc EXCEPT ![w] = "Idle"]
    /\ UNCHANGED <<now, dbCooldown, dbCooldownUntil, memCooldown, memCooldownUntil,
                   pacingCooldown, pacingLastStart>>

\* FIX 4: Lease renewal while an in-flight HTTP request still holds an active lease
RenewLease(w) ==
    /\ pc[w] = "Paced"
    /\ dbResOwner = w
    /\ dbResUntil > now
    /\ dbResUntil < MaxTime
    /\ dbResUntil' = IF now + 2 <= MaxTime THEN now + 2 ELSE MaxTime
    /\ UNCHANGED <<now, dbResOwner, dbCooldown, dbCooldownUntil, memActiveRes,
                   memCooldown, memCooldownUntil, pacingCooldown, pacingLastStart,
                   waitQueue, pc>>

\* FIX 5: Monotonic cooldown merge for memCooldown (never shortens or downgrades Indefinite)
Http429(w, isIndef, untilT) ==
    /\ pc[w] = "Paced"
    /\ dbResOwner = w
    /\ dbResUntil > now
    /\ pacingCooldown' = IF pacingCooldown = "INDEFINITE" \/ isIndef THEN "INDEFINITE" ELSE "TIMED"
    /\ memCooldown' = [memCooldown EXCEPT ![w] =
            IF @ = "INDEFINITE" \/ isIndef THEN "INDEFINITE" ELSE "TIMED"]
    /\ memCooldownUntil' = [memCooldownUntil EXCEPT ![w] =
            IF memCooldown[w] = "INDEFINITE" \/ isIndef THEN 0
            ELSE IF untilT > @ THEN untilT ELSE @]
    /\ dbCooldown' = IF dbCooldown = "INDEFINITE" \/ isIndef THEN "INDEFINITE" ELSE "TIMED"
    /\ dbCooldownUntil' = IF dbCooldown = "INDEFINITE" \/ isIndef THEN 0
                          ELSE IF untilT > dbCooldownUntil THEN untilT ELSE dbCooldownUntil
    /\ dbResOwner' = "NONE"
    /\ dbResUntil' = 0
    /\ memActiveRes' = [memActiveRes EXCEPT ![w] = FALSE]
    /\ pc' = [pc EXCEPT ![w] = "Idle"]
    /\ UNCHANGED <<now, pacingLastStart, waitQueue>>

HttpOkFinish(w) ==
    /\ pc[w] = "Paced"
    /\ dbResOwner = w
    /\ dbResUntil > now
    /\ IF memActiveRes[w] /\ dbResOwner = w THEN
          /\ dbResOwner' = "NONE"
          /\ dbResUntil' = 0
          /\ memActiveRes' = [memActiveRes EXCEPT ![w] = FALSE]
       ELSE
          /\ memActiveRes' = [memActiveRes EXCEPT ![w] = FALSE]
          /\ UNCHANGED <<dbResOwner, dbResUntil>>
    /\ pc' = [pc EXCEPT ![w] = "Idle"]
    /\ UNCHANGED <<now, dbCooldown, dbCooldownUntil, memCooldown, memCooldownUntil,
                   pacingCooldown, pacingLastStart, waitQueue>>

\* FIX 6: clear_cooldown does NOT remove memActiveRes unless DB reservation is also cleared
ClearCooldownFixed ==
    /\ dbCooldown' = "NONE"
    /\ dbCooldownUntil' = 0
    /\ UNCHANGED <<now, dbResOwner, dbResUntil, memActiveRes, memCooldown,
                   memCooldownUntil, pacingCooldown, pacingLastStart, waitQueue, pc>>

\* FIX 7: Wall-clock time advances freely during Paced; lease-bound HTTP timeout cancels
\* any in-flight HTTP request whose lease deadline is reached so no expired worker remains in HTTP.
Tick ==
    /\ now < MaxTime
    /\ LET nextNow == now + 1
           expiredInHttp(w) == pc[w] = "Paced" /\ ~(dbResOwner = w /\ dbResUntil > nextNow)
       IN /\ now' = nextNow
          /\ pc' = [w \in Workers |-> IF expiredInHttp(w) THEN "Idle" ELSE pc[w]]
          /\ memActiveRes' = [w \in Workers |-> IF expiredInHttp(w) THEN FALSE ELSE memActiveRes[w]]
    /\ UNCHANGED <<dbResOwner, dbResUntil, dbCooldown, dbCooldownUntil,
                   memCooldown, memCooldownUntil, pacingCooldown,
                   pacingLastStart, waitQueue>>

StutterAtEnd ==
    /\ now = MaxTime
    /\ UNCHANGED vars

Next ==
    \/ Tick
    \/ StutterAtEnd
    \/ ClearCooldownFixed
    \/ GrantPacingHead
    \/ AbortQueuedOnCooldown
    \/ \E w \in Workers :
        \/ ReserveDb(w)
        \/ PacingRejectReleasesDb(w)
        \/ EnqueuePacing(w)
        \/ RenewLease(w)
        \/ \E b \in {TRUE, FALSE}, t \in 1..MaxTime : Http429(w, b, t)
        \/ HttpOkFinish(w)

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ now \in 1..MaxTime
    /\ dbResOwner \in Workers \cup {"NONE"}
    /\ dbResUntil \in 0..MaxTime
    /\ dbCooldown \in {"NONE", "TIMED", "INDEFINITE"}
    /\ dbCooldownUntil \in 0..MaxTime
    /\ memActiveRes \in [Workers -> BOOLEAN]
    /\ memCooldown \in [Workers -> {"NONE", "TIMED", "INDEFINITE"}]
    /\ memCooldownUntil \in [Workers -> 0..MaxTime]
    /\ pacingCooldown \in {"NONE", "TIMED", "INDEFINITE"}
    /\ pacingLastStart \in 0..MaxTime
    /\ Len(waitQueue) <= Cardinality(Workers)
    /\ pc \in [Workers -> {"Idle", "DbReserved", "Queued", "Paced"}]

\* SAFETY INVARIANTS
NoLeakedReservationWhenIdle ==
    \A w \in Workers : (pc[w] = "Idle") => ~(dbResOwner = w /\ dbResUntil > now)

OwnershipSynced ==
    \A w \in Workers : (dbResOwner = w /\ dbResUntil > now) => memActiveRes[w]

PacedHoldsActiveLease ==
    \A w \in Workers : (pc[w] = "Paced") => (dbResOwner = w /\ dbResUntil > now)

MutualExclusionInHttp ==
    Cardinality({w \in Workers : pc[w] = "Paced"}) <= 1

CooldownNeverDowngrades ==
    \A w \in Workers :
        (memCooldown[w] = "INDEFINITE") => (memCooldown'[w] = "INDEFINITE")
CooldownMonotonicProp == [][CooldownNeverDowngrades]_vars
====
