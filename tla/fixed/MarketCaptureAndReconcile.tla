---- MODULE MarketCaptureAndReconcile ----
EXTENDS Naturals

\* Fixed market_capture.rs:
\* 1. HTTP 429 (gap code "rate_limited" OR cooldown) -> MarketRequestStatus::Throttled -> ProviderState::Throttled
\* 2. Parse error -> MarketRequestStatus::ParseFailed -> ProviderState::Error
\* 3. Wrong close date -> CloseDateValidation::Unavailable & ProviderState::Unavailable (not Success)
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
         IF httpOutcome = "http_429_first" THEN "throttled"
         ELSE IF httpOutcome = "ok_bad_json" THEN "parse_failed"
         ELSE "captured"
    /\ closeDateValid' =
         IF httpOutcome = "ok_exact" THEN "matched"
         ELSE "unavailable"
    /\ providerState' =
         IF httpOutcome = "http_429_first" THEN "throttled"
         ELSE IF httpOutcome = "ok_bad_json" THEN "error"
         ELSE IF httpOutcome = "ok_exact" THEN "success"
         ELSE "unavailable"
    /\ done' = TRUE
    /\ UNCHANGED httpOutcome

Done == done /\ UNCHANGED vars

Next == Process \/ Done
Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ httpOutcome \in {"ok_exact", "ok_wrong_date", "ok_bad_json", "http_429_first"}
    /\ priceReqStatus \in {"init", "captured", "throttled", "failed", "parse_failed"}
    /\ closeDateValid \in {"init", "matched", "unavailable"}
    /\ providerState \in {"init", "success", "throttled", "error", "unavailable"}
    /\ done \in BOOLEAN

First429IsThrottled ==
    (done /\ httpOutcome = "http_429_first") => (providerState = "throttled")
ParseFailureIsError ==
    (done /\ httpOutcome = "ok_bad_json") => (providerState = "error" /\ priceReqStatus = "parse_failed")
SuccessRequiresValidDate ==
    (done /\ providerState = "success") => (closeDateValid = "matched")
====
