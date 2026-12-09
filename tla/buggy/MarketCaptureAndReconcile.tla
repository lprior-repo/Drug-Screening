---- MODULE MarketCaptureAndReconcile ----
EXTENDS Naturals

\* Buggy market_capture.rs:
\* 1. First HTTP 429 ("HTTP 429") does not contain "cooldown" -> Failed/Error instead of Throttled
\* 2. Price parse failure leaves price_request=Captured -> ProviderState=Unavailable instead of Error
\* 3. Observed close with wrong date still yields ProviderState=Success
VARIABLES
    httpOutcome,        \* "ok_exact" | "ok_wrong_date" | "ok_bad_json" | "http_429_first"
    priceReqStatus,     \* "init" | "captured" | "throttled" | "failed" | "parse_failed"
    closeDateValid,     \* "init" | "matched" | "unavailable"
    providerState,      \* "init" | "success" | "throttled" | "error" | "unavailable"
    done

vars == <<httpOutcome, priceReqStatus, closeDateValid, providerState, done>>

Init ==
    /\ httpOutcome \in {"ok_exact", "ok_wrong_date", "ok_bad_json", "http_429_first"}
    /\ priceReqStatus = "init"
    /\ closeDateValid = "init"
    /\ providerState = "init"
    /\ done = FALSE

Process ==
    /\ ~done
    /\ priceReqStatus' =
         IF httpOutcome = "http_429_first" THEN "failed"  \* Bug 1: not "throttled"
         ELSE "captured"                                   \* Bug 2: bad_json stays "captured"
    /\ closeDateValid' =
         IF httpOutcome = "ok_exact" THEN "matched"
         ELSE "unavailable"
    /\ providerState' =
         IF httpOutcome = "http_429_first" THEN "error"
         ELSE IF httpOutcome \in {"ok_exact", "ok_wrong_date"} THEN "success" \* Bug 3
         ELSE "unavailable"
    /\ done' = TRUE
    /\ UNCHANGED httpOutcome

Done == done /\ UNCHANGED vars

Next == Process \/ Done
Spec == Init /\ [][Next]_vars

First429IsThrottled ==
    (done /\ httpOutcome = "http_429_first") => (providerState = "throttled")
ParseFailureIsError ==
    (done /\ httpOutcome = "ok_bad_json") => (providerState = "error")
SuccessRequiresValidDate ==
    (done /\ providerState = "success") => (closeDateValid = "matched")
====
