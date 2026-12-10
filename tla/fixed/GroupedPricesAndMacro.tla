---- MODULE GroupedPricesAndMacro ----
EXTENDS Naturals

\* Refinement Map to Rust:
\*   State Variables -> Rust Persistent / Runtime State:
\*     currency               -> src/sources/grouped_prices.rs::QuoteCurrency (Usd | NonUsd | Unspecified)
\*     rawClosePresent        -> src/sources/grouped_prices.rs::GroupedDailyRow::raw_close
\*     explicitAdjPresent     -> src/sources/grouped_prices.rs::GroupedDailyRow::split_adjusted_close
\*     splitCoverage          -> src/model.rs::SplitHistoryCoverage (None | Incomplete | Complete)
\*     adjDisagreesWithSplits -> src/sources/grouped_prices.rs::apply_verified_splits_to_rows (existing != adjusted)
\*     usdPriceUsable         -> src/sources/grouped_prices.rs::GroupedDailyMarketData::price (Observation::Value iff QuoteCurrency::Usd)
\*     splitAdjCloseUsable    -> src/sources/grouped_prices.rs::PriceHistory::complete (requires USD row + split-adjusted closes / complete splits)
\*     igYieldBps, igState    -> src/sources/macro_valuation.rs::MacroValuationSummary::ig_yield_pct & src/filter4.rs::MarketContext::ig_yield (with observation freshness)
\*     dgs10Bps, dgs10Day     -> src/sources/macro_valuation.rs::MacroValuationSummary::treasury_10y_pct & src/filter4.rs::MarketContext::{treasury_10y, treasury_10y_date}
\*     capeVal, capeDay       -> src/sources/macro_valuation.rs::MacroValuationSummary::cape & src/filter4.rs::latest_macro_ratio(SHILLER_CAPE)
\*     sp500EyBps, sp500EyDay -> src/sources/macro_valuation.rs::MacroValuationSummary::sp500_earnings_yield & src/filter4.rs::MarketContext::verified_sp500_earnings_yield
\*     hurdleBps              -> src/sources/macro_valuation.rs::MacroValuationSummary::fcf_yield_hurdle & src/filter4.rs::MarketContext::fcf_yield_hurdle
\*     dgs3moState, dtb3State -> src/filter4.rs::market_context (DGS3MO / DTB3 observation age: Absent | Stale | Fresh | Future)
\*     tbillSeries            -> src/filter4.rs::MarketContext::tbill_series ("DGS3MO" | "DTB3"; defaults to "DGS3MO" when both absent at src/filter4.rs:1114;
\*                               note: TbillFallbackOrderSoundness models src/filter4.rs::market_context [DGS3MO primary -> DTB3 fallback],
\*                               whereas src/sources/macro_valuation.rs::resolve_tbill_observation checks DTB3 first -> DGS3MO fallback)
\*     tbillFresh             -> src/filter4.rs::MarketContext::tbill_3m.is_some()
\*     ownerCapeHigh          -> src/filter4.rs::OwnerInputs::cape (display-only CLI override; never triggers defensive)
\*     ownerCapeDisplay       -> src/filter4.rs::MarketContext::owner_cape (cape_used.or(owner.cape))
\*     contextOverride        -> src/filter4.rs::F4Context::market::cape (verified override taking precedence over SHILLER_CAPE)
\*     defensiveStatus        -> src/sources/macro_valuation.rs::DefensiveMarketStatus & src/filter4.rs::MarketContext::defensive
\*     phase                  -> pipeline lifecycle (orthogonal Price and Macro lanes from "Init" to "Evaluated" | "ConflictError")
\*
\*   Actions -> Rust Functions:
\*     IngestPriceFeed        -> src/sources/grouped_prices.rs::{parse_grouped_daily_csv, parse_grouped_daily_json}
\*                               (GroupedDailyRow::raw_close is non-optional Decimal, so explicitAdjPresent => rawClosePresent)
\*     IngestMacroFeed        -> src/sources/macro_valuation.rs::{resolve_macro_valuation, latest_fresh_yield, latest_fresh_ratio}
\*                               & src/filter4.rs::market_context
\*     IngestTbillAndContext  -> src/filter4.rs::market_context (DGS3MO/DTB3 fallback + OwnerInputs + F4Context::market::cape)
\*     EvaluatePrice          -> src/sources/grouped_prices.rs::{build_grouped_daily_market_data_with_splits,
\*                               apply_verified_splits_to_rows, record_history_row, finalize_price_history,
\*                               build_latest_price_observation}
\*     EvaluateMacro          -> src/sources/macro_valuation.rs::{compute_fcf_yield_hurdle, classify_defensive_market}
\*                               + src/filter4.rs::market_context (lines 1100-1155)

CONSTANTS
    AsOfDay,
    MaxDay,
    MinFreshDay,
    CapeLimit,
    MinHurdleBps,
    IgSpreadBps

ASSUME MinFreshDay >= 2 /\ MinFreshDay <= AsOfDay /\ AsOfDay < MaxDay
ASSUME CapeLimit > 0 /\ MinHurdleBps > 0 /\ IgSpreadBps >= 0

VARIABLES
    currency,
    rawClosePresent,
    explicitAdjPresent,
    splitCoverage,
    adjDisagreesWithSplits,
    usdPriceUsable,
    splitAdjCloseUsable,
    igYieldBps,
    igState,
    dgs10Bps,
    dgs10Day,
    capeVal,
    capeDay,
    sp500EyBps,
    sp500EyDay,
    hurdleBps,
    dgs3moState,
    dtb3State,
    tbillSeries,
    tbillFresh,
    ownerCapeHigh,
    ownerCapeDisplay,
    contextOverride,
    defensiveStatus,
    phase

vars == <<currency, rawClosePresent, explicitAdjPresent, splitCoverage,
          adjDisagreesWithSplits, usdPriceUsable, splitAdjCloseUsable,
          igYieldBps, igState, dgs10Bps, dgs10Day, capeVal, capeDay,
          sp500EyBps, sp500EyDay, hurdleBps, dgs3moState, dtb3State,
          tbillSeries, tbillFresh, ownerCapeHigh, ownerCapeDisplay,
          contextOverride, defensiveStatus, phase>>

SplitConflict ==
    explicitAdjPresent /\ splitCoverage = "Complete" /\ adjDisagreesWithSplits

EffectiveCapeVal ==
    IF contextOverride = "Low" THEN 25
    ELSE IF contextOverride = "High" THEN 35
    ELSE capeVal

EffectiveCapeFresh ==
    IF contextOverride /= "None"
    THEN TRUE
    ELSE (capeVal > 0 /\ capeDay >= MinFreshDay /\ capeDay <= AsOfDay)

EffectiveEyBps == sp500EyBps

EffectiveEyFresh ==
    sp500EyBps > 0 /\ sp500EyDay >= MinFreshDay /\ sp500EyDay <= AsOfDay

Dgs10Fresh ==
    dgs10Bps > 0 /\ dgs10Day >= MinFreshDay /\ dgs10Day <= AsOfDay

Init ==
    /\ currency = "Unspecified"
    /\ rawClosePresent = FALSE
    /\ explicitAdjPresent = FALSE
    /\ splitCoverage = "None"
    /\ adjDisagreesWithSplits = FALSE
    /\ usdPriceUsable = FALSE
    /\ splitAdjCloseUsable = FALSE
    /\ igYieldBps = 0
    /\ igState = "Absent"
    /\ dgs10Bps = 0
    /\ dgs10Day = 0
    /\ capeVal = 0
    /\ capeDay = 0
    /\ sp500EyBps = 0
    /\ sp500EyDay = 0
    /\ hurdleBps = 0
    /\ dgs3moState = "Absent"
    /\ dtb3State = "Absent"
    /\ tbillSeries = "DGS3MO"
    /\ tbillFresh = FALSE
    /\ ownerCapeHigh = FALSE
    /\ ownerCapeDisplay = 0
    /\ contextOverride = "None"
    /\ defensiveStatus = "Indeterminate"
    /\ phase = "Init"

IngestPriceFeed(curr, rawOk, expAdj, splitCov, disagree) ==
    /\ phase = "Init"
    /\ curr \in {"Usd", "NonUsd", "Unspecified"}
    /\ rawOk \in BOOLEAN
    /\ expAdj \in BOOLEAN
    /\ expAdj => rawOk
    /\ splitCov \in {"None", "Incomplete", "Complete"}
    /\ disagree \in BOOLEAN
    /\ disagree => (rawOk /\ expAdj /\ splitCov = "Complete")
    /\ currency' = curr
    /\ rawClosePresent' = rawOk
    /\ explicitAdjPresent' = expAdj
    /\ splitCoverage' = splitCov
    /\ adjDisagreesWithSplits' = disagree
    /\ phase' = "PriceIngested"
    /\ UNCHANGED <<usdPriceUsable, splitAdjCloseUsable, igYieldBps, igState,
                   dgs10Bps, dgs10Day, capeVal, capeDay, sp500EyBps,
                   sp500EyDay, hurdleBps, dgs3moState, dtb3State,
                   tbillSeries, tbillFresh, ownerCapeHigh, ownerCapeDisplay,
                   contextOverride, defensiveStatus>>

IngestMacroFeed(ig, igSt, dgs10, dgsDay, cape, cDay, ey, eyDay) ==
    /\ phase = "Init"
    /\ <<ig, igSt>> \in {<<0, "Absent">>, <<400, "Stale">>, <<400, "Fresh">>, <<400, "Future">>, <<525, "Fresh">>}
    /\ <<dgs10, dgsDay>> \in {<<0, 0>>, <<450, 1>>, <<450, AsOfDay>>, <<450, MaxDay>>}
    /\ <<cape, cDay>> \in {<<0, 0>>} \cup ({25, 35} \times {1, AsOfDay, MaxDay})
    /\ <<ey, eyDay>> \in {<<0, 0>>} \cup ({400, 550} \times {1, AsOfDay, MaxDay})
    /\ igYieldBps' = ig
    /\ igState' = igSt
    /\ dgs10Bps' = dgs10
    /\ dgs10Day' = dgsDay
    /\ capeVal' = cape
    /\ capeDay' = cDay
    /\ sp500EyBps' = ey
    /\ sp500EyDay' = eyDay
    /\ phase' = "MacroIngested"
    /\ UNCHANGED <<currency, rawClosePresent, explicitAdjPresent, splitCoverage,
                   adjDisagreesWithSplits, usdPriceUsable, splitAdjCloseUsable,
                   hurdleBps, dgs3moState, dtb3State, tbillSeries, tbillFresh,
                   ownerCapeHigh, ownerCapeDisplay, contextOverride, defensiveStatus>>

IngestTbillAndContext(dgs3mo, dtb3, ownerHigh, ctxOverride) ==
    /\ phase = "MacroIngested"
    /\ dgs3mo \in {"Absent", "Stale", "Fresh", "Future"}
    /\ dtb3 \in {"Absent", "Stale", "Fresh", "Future"}
    /\ ownerHigh \in BOOLEAN
    /\ ctxOverride \in {"None", "Low", "High"}
    /\ dgs3moState' = dgs3mo
    /\ dtb3State' = dtb3
    /\ ownerCapeHigh' = ownerHigh
    /\ contextOverride' = ctxOverride
    /\ phase' = "TbillAndContextIngested"
    /\ UNCHANGED <<currency, rawClosePresent, explicitAdjPresent, splitCoverage,
                   adjDisagreesWithSplits, usdPriceUsable, splitAdjCloseUsable,
                   igYieldBps, igState, dgs10Bps, dgs10Day, capeVal, capeDay,
                   sp500EyBps, sp500EyDay, hurdleBps, tbillSeries, tbillFresh,
                   ownerCapeDisplay, defensiveStatus>>

EvaluatePrice ==
    /\ phase = "PriceIngested"
    /\ IF SplitConflict
       THEN /\ usdPriceUsable' = FALSE
            /\ splitAdjCloseUsable' = FALSE
            /\ phase' = "ConflictError"
       ELSE /\ usdPriceUsable' = (rawClosePresent /\ currency = "Usd")
            /\ splitAdjCloseUsable' =
                 ((currency = "Usd")
                  /\ (explicitAdjPresent \/ (rawClosePresent /\ splitCoverage = "Complete")))
            /\ phase' = "Evaluated"
    /\ UNCHANGED <<currency, rawClosePresent, explicitAdjPresent, splitCoverage,
                   adjDisagreesWithSplits, igYieldBps, igState, dgs10Bps, dgs10Day,
                   capeVal, capeDay, sp500EyBps, sp500EyDay, hurdleBps,
                   dgs3moState, dtb3State, tbillSeries, tbillFresh,
                   ownerCapeHigh, ownerCapeDisplay, contextOverride, defensiveStatus>>

EvaluateMacro ==
    /\ phase = "TbillAndContextIngested"
    /\ hurdleBps' =
         IF igState /= "Fresh" \/ igYieldBps = 0 THEN 0
         ELSE IF igYieldBps + IgSpreadBps > MinHurdleBps
              THEN igYieldBps + IgSpreadBps
              ELSE MinHurdleBps
    /\ tbillSeries' =
         IF dgs3moState = "Fresh" THEN "DGS3MO"
         ELSE IF dtb3State = "Fresh" THEN "DTB3"
         ELSE IF dgs3moState = "Stale" THEN "DGS3MO"
         ELSE IF dtb3State = "Stale" THEN "DTB3"
         ELSE "DGS3MO"
    /\ tbillFresh' = (dgs3moState = "Fresh" \/ dtb3State = "Fresh")
    /\ ownerCapeDisplay' =
         IF EffectiveCapeVal > 0 /\ EffectiveCapeFresh THEN EffectiveCapeVal
         ELSE IF ownerCapeHigh THEN 35
         ELSE 0
    /\ LET capeFresh == EffectiveCapeVal > 0 /\ EffectiveCapeFresh
           eyFresh   == EffectiveEyBps > 0 /\ EffectiveEyFresh
           dgsFresh  == dgs10Bps > 0 /\ Dgs10Fresh
       IN defensiveStatus' =
            IF (capeFresh /\ EffectiveCapeVal > CapeLimit)
               \/ (eyFresh /\ dgsFresh /\ EffectiveEyBps < dgs10Bps)
            THEN "Defensive"
            ELSE IF capeFresh /\ EffectiveCapeVal <= CapeLimit
                    /\ eyFresh /\ dgsFresh /\ EffectiveEyBps >= dgs10Bps
                 THEN "NonDefensive"
                 ELSE "Indeterminate"
    /\ phase' = "Evaluated"
    /\ UNCHANGED <<currency, rawClosePresent, explicitAdjPresent, splitCoverage,
                   adjDisagreesWithSplits, usdPriceUsable, splitAdjCloseUsable,
                   igYieldBps, igState, dgs10Bps, dgs10Day, capeVal, capeDay, sp500EyBps,
                   sp500EyDay, dgs3moState, dtb3State, ownerCapeHigh, contextOverride>>

DoneStutter ==
    /\ phase \in {"Evaluated", "ConflictError"}
    /\ UNCHANGED vars

Next ==
    \/ \E curr \in {"Usd", "NonUsd", "Unspecified"},
          rawOk \in BOOLEAN,
          expAdj \in BOOLEAN,
          splitCov \in {"None", "Incomplete", "Complete"},
          disagree \in BOOLEAN :
            IngestPriceFeed(curr, rawOk, expAdj, splitCov, disagree)
    \/ \E ig \in {0, 400, 525},
          igSt \in {"Absent", "Stale", "Fresh", "Future"},
          dgs10 \in {0, 450},
          dgsDay \in {0, 1, AsOfDay, MaxDay},
          cape \in {0, 25, 35},
          cDay \in {0, 1, AsOfDay, MaxDay},
          ey \in {0, 400, 550},
          eyDay \in {0, 1, AsOfDay, MaxDay} :
            IngestMacroFeed(ig, igSt, dgs10, dgsDay, cape, cDay, ey, eyDay)
    \/ \E dgs3mo \in {"Absent", "Stale", "Fresh", "Future"},
          dtb3 \in {"Absent", "Stale", "Fresh", "Future"},
          ownerHigh \in BOOLEAN,
          ctxOverride \in {"None", "Low", "High"} :
            IngestTbillAndContext(dgs3mo, dtb3, ownerHigh, ctxOverride)
    \/ EvaluatePrice
    \/ EvaluateMacro
    \/ DoneStutter

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ currency \in {"Usd", "NonUsd", "Unspecified"}
    /\ rawClosePresent \in BOOLEAN
    /\ explicitAdjPresent \in BOOLEAN
    /\ splitCoverage \in {"None", "Incomplete", "Complete"}
    /\ adjDisagreesWithSplits \in BOOLEAN
    /\ usdPriceUsable \in BOOLEAN
    /\ splitAdjCloseUsable \in BOOLEAN
    /\ igYieldBps \in 0..2000
    /\ igState \in {"Absent", "Stale", "Fresh", "Future"}
    /\ dgs10Bps \in 0..2000
    /\ dgs10Day \in 0..MaxDay
    /\ capeVal \in 0..200
    /\ capeDay \in 0..MaxDay
    /\ sp500EyBps \in 0..2000
    /\ sp500EyDay \in 0..MaxDay
    /\ hurdleBps \in 0..2000
    /\ dgs3moState \in {"Absent", "Stale", "Fresh", "Future"}
    /\ dtb3State \in {"Absent", "Stale", "Fresh", "Future"}
    /\ tbillSeries \in {"DGS3MO", "DTB3"}
    /\ tbillFresh \in BOOLEAN
    /\ ownerCapeHigh \in BOOLEAN
    /\ ownerCapeDisplay \in {0, 25, 35}
    /\ contextOverride \in {"None", "Low", "High"}
    /\ defensiveStatus \in {"Indeterminate", "Defensive", "NonDefensive"}
    /\ phase \in {"Init", "PriceIngested", "MacroIngested", "TbillAndContextIngested", "Evaluated", "ConflictError"}

RawNeverPromotedWithoutVerifiedSplits ==
    phase = "Evaluated" =>
        (splitAdjCloseUsable =>
            (currency = "Usd"
             /\ (explicitAdjPresent \/ (rawClosePresent /\ splitCoverage = "Complete"))))

NonUsdNeverUsable ==
    phase = "Evaluated" =>
        (usdPriceUsable => (currency = "Usd" /\ rawClosePresent))

SplitConflictAbortsEvaluation ==
    SplitConflict => phase /= "Evaluated"

NoFutureOrStaleMacroUsed ==
    phase = "Evaluated" =>
        LET capeFresh == EffectiveCapeVal > 0 /\ EffectiveCapeFresh
            eyFresh   == EffectiveEyBps > 0 /\ EffectiveEyFresh
            dgsFresh  == dgs10Bps > 0 /\ Dgs10Fresh
        IN /\ (hurdleBps > 0 => igState = "Fresh")
           /\ (tbillFresh => (dgs3moState = "Fresh" \/ dtb3State = "Fresh"))
           /\ (defensiveStatus = "Defensive" =>
                 ((capeFresh /\ EffectiveCapeVal > CapeLimit)
                  \/ (eyFresh /\ dgsFresh /\ EffectiveEyBps < dgs10Bps)))
           /\ (defensiveStatus = "NonDefensive" =>
                 (capeFresh /\ EffectiveCapeVal <= CapeLimit
                  /\ eyFresh /\ dgsFresh /\ EffectiveEyBps >= dgs10Bps))

DefensiveLockSoundness ==
    phase = "Evaluated" =>
        ( /\ ((EffectiveCapeVal > CapeLimit /\ EffectiveCapeFresh)
                => defensiveStatus = "Defensive")
          /\ ((EffectiveEyBps > 0 /\ EffectiveEyFresh
               /\ dgs10Bps > 0 /\ Dgs10Fresh /\ EffectiveEyBps < dgs10Bps)
                => defensiveStatus = "Defensive") )

HurdleFloorSoundness ==
    phase = "Evaluated" =>
        ((igState = "Fresh" /\ igYieldBps > 0) =>
            (hurdleBps >= MinHurdleBps /\ hurdleBps >= igYieldBps + IgSpreadBps))

StaleDgs3moNeverBlocksFreshDtb3 ==
    phase = "Evaluated" =>
        (dtb3State = "Fresh" => tbillFresh = TRUE)

TbillFallbackOrderSoundness ==
    phase = "Evaluated" =>
        ( /\ (dgs3moState = "Fresh" => (tbillSeries = "DGS3MO" /\ tbillFresh))
          /\ (dgs3moState /= "Fresh" /\ dtb3State = "Fresh" =>
                (tbillSeries = "DTB3" /\ tbillFresh))
          /\ (dgs3moState /= "Fresh" /\ dtb3State /= "Fresh" => ~tbillFresh) )

OwnerCapeNeverTriggersDefensive ==
    phase = "Evaluated" =>
        ( /\ ((contextOverride = "None"
               /\ ~(capeVal > 0 /\ capeDay >= MinFreshDay /\ capeDay <= AsOfDay)
               /\ ~(sp500EyBps > 0 /\ sp500EyDay >= MinFreshDay /\ sp500EyDay <= AsOfDay))
              => defensiveStatus = "Indeterminate")
          /\ ((ownerCapeHigh
               /\ EffectiveCapeVal > 0 /\ EffectiveCapeVal <= CapeLimit /\ EffectiveCapeFresh
               /\ EffectiveEyBps > 0 /\ EffectiveEyFresh
               /\ dgs10Bps > 0 /\ Dgs10Fresh /\ EffectiveEyBps >= dgs10Bps)
              => defensiveStatus = "NonDefensive") )
====
