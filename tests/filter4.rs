//! Filter 4 engine: hand-checked values, gates, statuses and determinism on a
//! synthetic 40-company universe. Every company is invented.

use std::collections::BTreeMap;

use rust_decimal::Decimal;
use screener::error::Result;
use screener::filter4::{
    self, Approval, CertaintyTier, F4Context, F4Status, Gate, MispricingCause, MispricingReview,
    OwnerInputs, RiskReview, ValuationReview, Verified, VerifiedMarket, VerifiedSecurity,
};
use screener::model::{
    AnnualRecord, DatedObservation, Issuer, MacroSeries, MonthlyClose, Observation, PriceHistory,
    Provenance, SCHEMA_VERSION, Security, Snapshot, SnapshotMode, Universe,
};
use screener::policy::{self, Policy};

const AS_OF: &str = "2026-12-04";

fn value(amount: Decimal, unit: &str) -> Observation {
    Observation::Value {
        amount,
        provenance: Provenance {
            payload_hash: "0".repeat(64),
            source: "synthetic:test".into(),
            location: "/test".into(),
            fiscal_period: None,
            unit: unit.into(),
            retrieved_at: "2026-12-04T00:00:00Z".into(),
            transformations: Vec::new(),
        },
    }
}

#[derive(Clone)]
struct Profile {
    ocf: i64,
    net_income: i64,
    shares: Vec<i64>,
    total_assets: Vec<i64>,
    acquisitions: i64,
    buybacks: i64,
}

impl Profile {
    fn quality() -> Self {
        Self {
            ocf: 190,
            net_income: 140,
            shares: vec![100; 10],
            total_assets: vec![1_100; 10],
            acquisitions: 0,
            buybacks: 30,
        }
    }

    fn filler(index: i64) -> Self {
        Self {
            ocf: 120,
            net_income: 140,
            shares: vec![100; 10],
            total_assets: (0..10).map(|year| 1_000 + year * 10 + index).collect(),
            acquisitions: 0,
            buybacks: 10,
        }
    }
}

fn annuals(profile: &Profile) -> Vec<AnnualRecord> {
    (0..10_usize)
        .map(|index| {
            let year = 2016 + i32::try_from(index).unwrap_or(0);
            let period_end = format!("{year}-12-31");
            let shares = profile.shares.get(index).copied().unwrap_or(100);
            let assets = profile.total_assets.get(index).copied().unwrap_or(1_100);
            let fields: BTreeMap<String, Observation> = [
                ("revenue", 1_000),
                ("operatingIncome", 200),
                ("netIncome", profile.net_income),
                ("weightedAverageShsOutDil", shares),
                ("interestExpense", 10),
                ("interestPaid", 10),
                ("cashAndCashEquivalents", 100),
                ("shortTermInvestments", 0),
                ("totalDebt", 200),
                ("capitalLeaseObligations", 0),
                ("financeLeasesOutsideDebt", 0),
                ("minorityInterest", 0),
                ("preferredStock", 0),
                ("totalStockholdersEquity", 800),
                ("goodwill", 0),
                ("intangibleAssets", 0),
                ("totalCurrentAssets", 400),
                ("totalLiabilities", 300),
                ("totalAssets", assets),
                ("depreciationAndAmortization", 50),
                ("capitalExpenditure", -50),
                ("acquisitionsNet", -profile.acquisitions),
                ("operatingCashFlow", profile.ocf),
                ("dividendPayments", 50),
                ("shareRepurchasePayments", profile.buybacks),
                ("shareIssuanceProceeds", 0),
            ]
            .into_iter()
            .map(|(name, amount)| (name.to_owned(), value(Decimal::from(amount), "USD")))
            .collect();
            AnnualRecord {
                fiscal_year: year,
                period_end,
                currency: "USD".into(),
                fields,
            }
        })
        .collect()
}

fn history(latest: Decimal, year_ago: Decimal) -> PriceHistory {
    let closes = vec![
        MonthlyClose {
            month: "2025-11".into(),
            close: year_ago,
        },
        MonthlyClose {
            month: "2026-11".into(),
            close: latest,
        },
    ];
    PriceHistory {
        source: "synthetic:alpaca".into(),
        payload_hashes: Vec::new(),
        complete: true,
        raw_monthly: closes.clone(),
        split_adjusted_monthly: closes,
        daily_endpoints: Vec::new(),
    }
}

struct Company {
    ticker: String,
    industry: Option<String>,
    profile: Profile,
    price: Option<Decimal>,
    trend: Option<(Decimal, Decimal)>,
}

fn snapshot(companies: &[Company]) -> Snapshot {
    let mut issuers = Vec::new();
    let mut securities = Vec::new();
    for company in companies {
        let id = format!("test:{}", company.ticker);
        issuers.push(Issuer {
            id: id.clone(),
            cik: None,
            cik_provenance: None,
            name: format!("{} Corp", company.ticker),
            sector: None,
            industry: company.industry.clone(),
            annuals: annuals(&company.profile),
            sec_annuals: Vec::new(),
            filings: Vec::new(),
            filing_history_complete: None,
        });
        securities.push(Security {
            ticker: company.ticker.clone(),
            issuer_id: id,
            exchange: None,
            price: company.price.map_or_else(
                || Observation::Missing {
                    reason: "no close".into(),
                },
                |price| value(price, "USD_per_share"),
            ),
            price_date: Some(AS_OF.into()),
            splits: Vec::new(),
            split_history_coverage: None,
            share_basis: None,
            share_basis_override: None,
            price_history: company.trend.map(|(latest, prior)| history(latest, prior)),
        });
    }
    issuers.sort_by(|a, b| a.id.cmp(&b.id));
    securities.sort_by(|a, b| a.ticker.cmp(&b.ticker));
    let ig = MacroSeries {
        series_id: "BAMLC0A0CMEY".into(),
        observations: vec![DatedObservation {
            date: "2026-12-03".into(),
            value: value(Decimal::from(5), "percent"),
        }],
    };
    // An observation for every modeled month keeps real and nominal dollars equal.
    let cpi = MacroSeries {
        series_id: "CPIAUCSL".into(),
        observations: (2016..=2026)
            .flat_map(|year| {
                (1..=12).map(move |month| DatedObservation {
                    date: format!("{year}-{month:02}-01"),
                    value: value(Decimal::from(300), "index_1982_1984_100"),
                })
            })
            .collect(),
    };
    let treasury = MacroSeries {
        series_id: "DGS10".into(),
        observations: vec![DatedObservation {
            date: "2026-12-03".into(),
            value: value(Decimal::new(45, 1), "percent"),
        }],
    };
    Snapshot {
        schema_version: SCHEMA_VERSION,
        producer_version: "test".into(),
        as_of: AS_OF.into(),
        captured_at: "2026-12-04T00:00:00Z".into(),
        mode: SnapshotMode::Fixture,
        policy_hash: "0".repeat(64),
        financial_basis: None,
        derived_from_snapshot: None,
        universe: Universe {
            source: "synthetic:test".into(),
            membership_complete: false,
            cross_check: "synthetic".into(),
            etf_only: Vec::new(),
            feed_only: Vec::new(),
            sponsor_position_count: None,
            non_equity_positions: Vec::new(),
        },
        issuers,
        securities,
        macro_series: vec![
            ig,
            cpi,
            treasury,
            MacroSeries {
                series_id: "DGS3MO".into(),
                observations: vec![DatedObservation {
                    date: "2026-12-03".into(),
                    value: value(Decimal::from(4), "percent"),
                }],
            },
        ],
        payloads: Vec::new(),
        attempts: Vec::new(),
        gaps: Vec::new(),
    }
}

fn universe(subject: Company) -> Vec<Company> {
    let mut companies = vec![subject];
    for index in 0..39_i64 {
        companies.push(Company {
            ticker: format!("F{index:02}"),
            industry: Some("Widgets".into()),
            profile: Profile::filler(index),
            price: Some(Decimal::from(40 + index)),
            trend: Some((Decimal::from(110), Decimal::from(100))),
        });
    }
    companies
}

fn quality(price: Decimal) -> Company {
    Company {
        ticker: "CHP".into(),
        industry: Some("Widgets".into()),
        profile: Profile::quality(),
        price: Some(price),
        trend: Some((Decimal::from(115), Decimal::from(100))),
    }
}

fn policy() -> Result<Policy> {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("policy.toml");
    Ok(policy::load(&path)?.0)
}

fn run(companies: &[Company], owner: &OwnerInputs) -> Result<filter4::F4Run> {
    filter4::evaluate(&snapshot(companies), "snap", &policy()?, "hash", owner)
}

fn verified<T>(value: T) -> Verified<T> {
    Verified {
        value,
        reference: "synthetic test working paper".into(),
    }
}

fn complete_context() -> F4Context {
    F4Context {
        snapshot_id: "snap".into(),
        policy_hash: "hash".into(),
        reviewer: "Synthetic test owner".into(),
        market: VerifiedMarket {
            as_of: Some(AS_OF.into()),
            cape: Some(verified(Decimal::from(20))),
            sp500_earnings_yield: Some(verified(Decimal::new(6, 2))),
        },
        securities: BTreeMap::from([(
            "CHP".into(),
            VerifiedSecurity {
                certainty: Some(verified(CertaintyTier::A)),
                valuation: Some(verified(ValuationReview::default())),
                risk: Some(verified(RiskReview {
                    maximum_price_to_value: Decimal::new(66, 2),
                    preserve_margin_under_shock: false,
                })),
                anchors: Some(verified(Approval::Approved)),
                mispricing: Some(verified(MispricingReview {
                    cause: MispricingCause::ForcedSelling,
                    rationale: "A synthetic mandate-driven holder completed a forced sale.".into(),
                    closing_mechanism:
                        "Buyers can reprice the quote once the artificial supply clears.".into(),
                })),
                alternatives: Some(verified(Approval::Approved)),
                ..VerifiedSecurity::default()
            },
        )]),
    }
}

fn run_with_context(snapshot: &Snapshot, context: &F4Context) -> Result<filter4::F4Run> {
    filter4::evaluate_with_context(
        snapshot,
        "snap",
        &policy()?,
        "hash",
        &OwnerInputs::default(),
        context,
    )
}

fn find<'a>(run: &'a filter4::F4Run, ticker: &str) -> Result<&'a filter4::SecurityResult> {
    run.securities
        .iter()
        .find(|item| item.ticker == ticker)
        .ok_or_else(|| screener::error::Error::Integrity(format!("{ticker} missing")))
}

#[test]
fn earnings_power_value_matches_hand_calculation() -> Result<()> {
    let result = run_with_context(
        &snapshot(&universe(quality(Decimal::from(9)))),
        &complete_context(),
    )?;
    let chp = find(&result, "CHP")?;
    // Unlevered FCF = 190 + 10 × 0.75 − min(50, 50) = 147.5; ÷ 0.09 = 1638.88…
    // Less net claims (200 debt − 100 cash) = 1538.88…; ÷ 100 shares.
    let epv = chp
        .valuation
        .epv_per_share
        .ok_or_else(|| screener::error::Error::Integrity("epv".into()))?;
    assert_eq!(epv.round_dp(4), Decimal::new(153_889, 4));
    // NCAV = (400 − 300) / 100.
    assert_eq!(chp.valuation.ncav_per_share, Some(Decimal::ONE));
    // Trigger = 0.66 × EPV.
    let trigger = chp
        .valuation
        .trigger_price
        .ok_or_else(|| screener::error::Error::Integrity("trigger".into()))?;
    assert_eq!(trigger.round_dp(2), Decimal::new(1016, 2));
    // Normalized FCF yield = 140 / (9 × 100).
    assert_eq!(
        chp.metrics.normalized_fcf_yield.map(|v| v.round_dp(4)),
        Some(Decimal::new(1556, 4))
    );
    // Hurdle = max(6%, 5% + 1.5%).
    assert_eq!(result.market.fcf_yield_hurdle, Some(Decimal::new(65, 3)));
    assert_eq!(chp.ranking.position, Some(1));
    assert!(matches!(chp.fcf_gate, Gate::Pass(_)));
    assert!(matches!(chp.gates.cash_conversion, Gate::Pass(_)));
    assert!(matches!(chp.gates.dilution, Gate::Pass(_)));
    assert_eq!(chp.status, F4Status::Pass, "{:?}", chp.reasons);
    assert!(
        result
            .review_items
            .iter()
            .all(|item| item.ticker != "CHP" || !item.blocking)
    );
    Ok(())
}

#[test]
fn price_above_trigger_goes_to_the_watchlist() -> Result<()> {
    let result = run_with_context(
        &snapshot(&universe(quality(Decimal::from(12)))),
        &complete_context(),
    )?;
    assert_eq!(find(&result, "CHP")?.status, F4Status::WatchPrice);
    Ok(())
}

#[test]
fn lower_price_never_produces_a_worse_status() -> Result<()> {
    let mut previous: Option<F4Status> = None;
    for cents in [2_000_i64, 1_500, 1_200, 1_000, 900, 700, 500] {
        let result = run_with_context(
            &snapshot(&universe(quality(Decimal::new(cents, 2)))),
            &complete_context(),
        )?;
        let status = find(&result, "CHP")?.status;
        if let Some(before) = previous {
            // F4Status orders best first, so a lower price must not increase it.
            assert!(status <= before, "{before:?} -> {status:?} at {cents}");
        }
        previous = Some(status);
    }
    Ok(())
}

#[test]
fn dilution_without_acquisitions_is_a_value_trap() -> Result<()> {
    let mut company = quality(Decimal::from(9));
    company.profile.shares = vec![70, 74, 78, 82, 86, 90, 94, 100, 106, 112];
    let mut snap = snapshot(&universe(company));
    if let Some(issuer) = snap
        .issuers
        .iter_mut()
        .find(|issuer| issuer.id == "test:CHP")
    {
        for annual in &mut issuer.annuals {
            annual.fields.insert(
                "stockConsiderationForBusinessAcquisitions".into(),
                value(Decimal::ZERO, "USD"),
            );
        }
    }
    let result = run_with_context(&snap, &complete_context())?;
    let chp = find(&result, "CHP")?;
    assert!(
        matches!(chp.gates.dilution, Gate::Fail(_)),
        "{:?}",
        chp.gates.dilution
    );
    assert_eq!(chp.status, F4Status::ValueTrap);
    Ok(())
}

#[test]
fn dilution_with_material_acquisitions_needs_review() -> Result<()> {
    let mut company = quality(Decimal::from(9));
    company.profile.shares = vec![70, 74, 78, 82, 86, 90, 94, 100, 106, 112];
    company.profile.acquisitions = 60;
    let result = run(&universe(company), &OwnerInputs::default())?;
    let chp = find(&result, "CHP")?;
    assert!(matches!(chp.gates.dilution, Gate::Review(_)));
    assert_eq!(chp.status, F4Status::ReviewRequired);
    assert!(
        result
            .review_items
            .iter()
            .any(|item| item.id == "CHP:dilution" && item.blocking)
    );
    Ok(())
}

#[test]
fn missing_price_is_data_incomplete() -> Result<()> {
    let mut company = quality(Decimal::from(9));
    company.price = None;
    let result = run(&universe(company), &OwnerInputs::default())?;
    let chp = find(&result, "CHP")?;
    assert_eq!(chp.status, F4Status::DataIncomplete);
    assert!(!chp.reasons.is_empty());
    Ok(())
}

#[test]
fn weak_trend_waits_on_the_watchlist() -> Result<()> {
    let mut company = quality(Decimal::from(9));
    company.trend = Some((Decimal::from(60), Decimal::from(100)));
    let result = run_with_context(&snapshot(&universe(company)), &complete_context())?;
    let chp = find(&result, "CHP")?;
    assert_eq!(chp.trend.bottom_fifth, Some(true));
    assert_eq!(chp.status, F4Status::WatchTrend);
    Ok(())
}

#[test]
fn owner_cape_without_dated_provenance_is_diagnostic() -> Result<()> {
    let owner = OwnerInputs {
        cape: Some(Decimal::from(38)),
        cape_source: Some("test".into()),
    };
    let result = run(&universe(quality(Decimal::from(9))), &owner)?;
    assert_eq!(result.market.defensive, None);
    assert_eq!(result.market.owner_cape, Some(Decimal::from(38)));
    let mut context = complete_context();
    context.market.cape = Some(verified(Decimal::from(38)));
    let reviewed = run_with_context(&snapshot(&universe(quality(Decimal::from(9)))), &context)?;
    assert_eq!(reviewed.market.defensive, Some(true));
    assert_eq!(reviewed.market.cape_used, Some(Decimal::from(38)));
    Ok(())
}

#[test]
fn banks_are_sent_for_review_not_ranked_on_cash_flow() -> Result<()> {
    let mut company = quality(Decimal::from(9));
    company.industry = Some("Banks - Regional".into());
    let result = run(&universe(company), &OwnerInputs::default())?;
    let chp = find(&result, "CHP")?;
    assert_eq!(chp.sector_group, "bank");
    assert_eq!(chp.status, F4Status::ReviewRequired);
    assert_eq!(chp.ranking.position, None);
    Ok(())
}

#[test]
fn identical_inputs_give_identical_bytes() -> Result<()> {
    let companies = universe(quality(Decimal::from(9)));
    let first = serde_json::to_vec(&run(&companies, &OwnerInputs::default())?)?;
    let second = serde_json::to_vec(&run(&companies, &OwnerInputs::default())?)?;
    assert_eq!(first, second);
    Ok(())
}

#[test]
fn too_small_a_universe_is_data_incomplete_not_a_pass() -> Result<()> {
    let companies = vec![quality(Decimal::from(9))];
    let result = run(&companies, &OwnerInputs::default())?;
    assert_eq!(find(&result, "CHP")?.status, F4Status::DataIncomplete);
    Ok(())
}

#[test]
fn weekly_report_lists_passes_questions_and_answers() -> Result<()> {
    use screener::weekly::{self, Confidence, ReviewAnswer, ReviewAnswers, Verdict};
    let mut context = complete_context();
    if let Some(evidence) = context.securities.get_mut("CHP") {
        evidence.mispricing = None;
    }
    let snap = snapshot(&universe(quality(Decimal::from(9))));
    let result = run_with_context(&snap, &context)?;
    let bytes = serde_json::to_vec_pretty(&result)?;
    let hash = screener::model::sha256(&bytes);
    let report = weekly::render(&result, None, None)?;
    assert!(!report.contains("## Passes Filter 4"));
    assert!(report.contains("explain_mispricing"));
    assert!(report.contains("AI: not answered yet"));
    assert!(report.contains("| Status | Listings |"));

    let answer = ReviewAnswer {
        id: "CHP:explain_mispricing".into(),
        verdict: Verdict::Unsure,
        confidence: Confidence::Low,
        answer: "Synthetic company; no evidence exists.".into(),
        sources: Vec::new(),
    };
    let good = ReviewAnswers {
        schema_version: 1,
        f4_sha256: hash.clone(),
        answers: vec![answer.clone()],
    };
    weekly::validate_answers(&result, &hash, &good)?;
    let rendered = weekly::render(&result, None, Some(&good))?;
    assert!(rendered.contains("Synthetic company; no evidence exists."));
    assert!(!rendered.contains("## Passes Filter 4"));
    assert_eq!(find(&result, "CHP")?.status, F4Status::ReviewRequired);
    let cleared = run_with_context(&snap, &complete_context())?;
    assert!(weekly::render(&cleared, None, None)?.contains("## Passes Filter 4"));

    let stale = ReviewAnswers {
        f4_sha256: "f".repeat(64),
        ..good.clone()
    };
    assert!(weekly::validate_answers(&result, &hash, &stale).is_err());
    let unknown = ReviewAnswers {
        answers: vec![ReviewAnswer {
            id: "ZZZ:made_up".into(),
            ..answer
        }],
        ..good
    };
    assert!(weekly::validate_answers(&result, &hash, &unknown).is_err());
    Ok(())
}

#[test]
fn weekly_watchlist_orders_rows_by_absolute_distance_to_trigger() -> Result<()> {
    use screener::weekly;
    let snap = snapshot(&universe(quality(Decimal::from(9))));
    let mut result = run_with_context(&snap, &complete_context())?;
    for (ticker, status, price) in [
        ("F00", F4Status::WatchTrend, 50_i64),
        ("F01", F4Status::WatchTrend, 99),
        ("F02", F4Status::WatchPrice, 110),
        ("F03", F4Status::WatchPrice, 130),
    ] {
        let security = result
            .securities
            .iter_mut()
            .find(|item| item.ticker == ticker)
            .ok_or_else(|| screener::error::Error::Integrity(format!("{ticker} missing")))?;
        security.status = status;
        security.price = Some(Decimal::from(price));
        security.valuation.trigger_price = Some(Decimal::from(100));
    }
    let report = weekly::render(&result, None, None)?;
    let table = report
        .split_once("## Watchlist")
        .and_then(|(_, rest)| rest.split("\n\n").nth(1))
        .ok_or_else(|| screener::error::Error::Integrity("watchlist table absent".into()))?;
    let observed: Vec<&str> = table
        .lines()
        .filter_map(|line| line.strip_prefix("| "))
        .filter_map(|row| row.split(" | ").next())
        .filter(|cell| matches!(*cell, "F00" | "F01" | "F02" | "F03"))
        .collect();
    assert_eq!(observed, ["F01", "F02", "F03", "F00"]);
    Ok(())
}

#[test]
fn report_names_status_changes_since_last_week() -> Result<()> {
    let mut last_week = run_with_context(
        &snapshot(&universe(quality(Decimal::from(12)))),
        &complete_context(),
    )?;
    last_week.as_of = "2026-11-27".into();
    let this_week = run_with_context(
        &snapshot(&universe(quality(Decimal::from(9)))),
        &complete_context(),
    )?;
    let report = screener::weekly::render(&this_week, Some(&last_week), None)?;
    assert!(report.contains("- CHP: watch_price → pass"), "{report}");
    Ok(())
}

#[test]
fn flat_revenue_gets_no_growth_credit() -> Result<()> {
    let result = run_with_context(
        &snapshot(&universe(quality(Decimal::from(9)))),
        &complete_context(),
    )?;
    let chp = find(&result, "CHP")?;
    // Flat revenue: no growth credit, value rests on earnings power alone.
    assert!(!chp.valuation.growth_allowed);
    assert!(chp.valuation.lens.starts_with("earnings power value"));
    Ok(())
}

#[test]
fn weak_earnings_yield_is_recorded_and_needs_anchor_disposition() -> Result<()> {
    let mut company = quality(Decimal::from(9));
    // Earnings yield 20 / 900 ≈ 2.2%, below the 5% IG yield; cash flow still strong.
    company.profile.net_income = 20;
    let mut context = complete_context();
    if let Some(evidence) = context.securities.get_mut("CHP") {
        evidence.anchors = None;
    }
    let result = run_with_context(&snapshot(&universe(company)), &context)?;
    let chp = find(&result, "CHP")?;
    assert_eq!(chp.anchors.earnings_yield_passes, Some(false));
    assert_ne!(chp.status, F4Status::Pass, "{:?}", chp.reasons);
    assert!(
        result
            .review_items
            .iter()
            .any(|item| item.ticker == chp.ticker && item.blocking && item.code == "anchors")
    );
    Ok(())
}

fn run_snapshot(snapshot: &Snapshot, owner: &OwnerInputs) -> Result<filter4::F4Run> {
    filter4::evaluate(snapshot, "snap", &policy()?, "hash", owner)
}

#[test]
fn missing_ig_yield_never_lets_a_company_pass() -> Result<()> {
    let mut snap = snapshot(&universe(quality(Decimal::from(9))));
    snap.macro_series
        .retain(|series| series.series_id != "BAMLC0A0CMEY");
    let result = run_snapshot(&snap, &OwnerInputs::default())?;
    let chp = find(&result, "CHP")?;
    assert!(matches!(chp.fcf_gate, Gate::Missing(_)));
    assert_eq!(chp.status, F4Status::DataIncomplete);
    Ok(())
}

#[test]
fn an_uncomputable_value_trap_gate_is_not_a_pass() -> Result<()> {
    let mut snap = snapshot(&universe(quality(Decimal::from(9))));
    for issuer in &mut snap.issuers {
        if issuer.id == "test:CHP" {
            for annual in &mut issuer.annuals {
                annual.fields.remove("totalAssets");
            }
        }
    }
    let result = run_snapshot(&snap, &OwnerInputs::default())?;
    let chp = find(&result, "CHP")?;
    assert_eq!(chp.status, F4Status::DataIncomplete, "{:?}", chp.reasons);
    assert!(chp.reasons.iter().any(|r| r.contains("total assets")));
    Ok(())
}

#[test]
fn high_pe_needs_verified_filters_one_and_two_to_use_the_exception() -> Result<()> {
    use screener::filter4::QualityReview;
    let mut company = quality(Decimal::from(7));
    company.profile.net_income = 40;
    let snap = snapshot(&universe(company));
    let mut context = complete_context();
    let unverified = run_with_context(&snap, &context)?;
    assert_eq!(unverified.market.defensive, Some(false));
    assert_eq!(
        find(&unverified, "CHP")?.anchors.pe_limit_applied,
        Some(Decimal::from(15))
    );
    if let Some(evidence) = context.securities.get_mut("CHP") {
        evidence.quality = Some(verified(QualityReview::BothStrong));
    }
    let reviewed = run_with_context(&snap, &context)?;
    assert_eq!(
        find(&reviewed, "CHP")?.anchors.pe_limit_applied,
        Some(Decimal::from(20))
    );
    Ok(())
}

#[test]
fn split_between_year_end_and_filing_is_not_applied_twice() -> Result<()> {
    use screener::model::{FinancialBasis, SecAnnualRecord, SecFactState, SecFactValue, Split};
    // The 10-K for FY2025 (period end 2025-12-31, filed 2026-02-20) already
    // reports 300 post-split shares for a 3-for-1 split on 2026-01-15.
    let mut company = quality(Decimal::from(3));
    company.profile.shares = vec![300; 10];
    let mut snap = snapshot(&universe(company));
    snap.financial_basis = Some(FinancialBasis::SecCompanyFacts);
    for issuer in &mut snap.issuers {
        issuer.sec_annuals = issuer
            .annuals
            .iter()
            .map(|annual| SecAnnualRecord {
                fiscal_year: Some(annual.fiscal_year),
                period_end: annual.period_end.clone(),
                currency: "USD".into(),
                accession: format!("0000000000-{}-000001", annual.fiscal_year),
                form: "10-K".into(),
                filing_date: format!("{}-02-20", annual.fiscal_year.saturating_add(1)),
                report_date: annual.period_end.clone(),
                payload_hash: "0".repeat(64),
                source: "synthetic:sec".into(),
                retrieved_at: "2026-12-04T00:00:00Z".into(),
                fields: annual
                    .fields
                    .iter()
                    .map(|(name, observation)| {
                        (
                            name.clone(),
                            SecFactValue {
                                state: SecFactState::Value,
                                amount: observation.amount(),
                                unit: "USD".into(),
                                concepts: Vec::new(),
                                locations: Vec::new(),
                                start_date: None,
                                reason: None,
                                transformations: Vec::new(),
                            },
                        )
                    })
                    .collect(),
                same_accession_share_periods: Vec::new(),
                current_balance: None,
            })
            .collect();
    }
    for security in &mut snap.securities {
        if security.ticker == "CHP" {
            security.splits = vec![Split {
                date: "2026-01-15".into(),
                numerator: value(Decimal::from(3), "shares"),
                denominator: value(Decimal::ONE, "shares"),
            }];
        }
    }
    let result = run_snapshot(&snap, &OwnerInputs::default())?;
    let chp = find(&result, "CHP")?;
    assert_eq!(chp.shares, Some(Decimal::from(300)));
    assert_eq!(chp.market_cap, Some(Decimal::from(900)));
    Ok(())
}

#[test]
fn missing_cpi_never_invents_a_normalized_earnings_yield() -> Result<()> {
    let mut snap = snapshot(&universe(quality(Decimal::from(9))));
    snap.macro_series
        .retain(|series| series.series_id != "CPIAUCSL");
    let result = run_snapshot(&snap, &OwnerInputs::default())?;
    let chp = find(&result, "CHP")?;
    assert_eq!(chp.status, F4Status::ReviewRequired);
    assert_eq!(chp.metrics.normalized_earnings_yield, None);
    assert_eq!(chp.valuation.intrinsic_value_per_share, None);
    assert_eq!(chp.valuation.epv_per_share, None);
    Ok(())
}

/// Price history for CHP: November 2025 raw and split-adjusted closes, a
/// same-session December 2026 daily anchor, and optional recorded splits.
fn with_split_history(
    snap: &mut Snapshot,
    raw_nov_2025: i64,
    adjusted_nov_2025: i64,
    splits: &[&str],
) {
    use screener::model::{DailyPriceAnchor, Split};
    for security in &mut snap.securities {
        if security.ticker != "CHP" {
            continue;
        }
        if let Some(history) = security.price_history.as_mut() {
            history.raw_monthly = vec![
                MonthlyClose {
                    month: "2025-11".into(),
                    close: Decimal::from(raw_nov_2025),
                },
                MonthlyClose {
                    month: "2026-11".into(),
                    close: Decimal::from(115),
                },
            ];
            history.split_adjusted_monthly = vec![
                MonthlyClose {
                    month: "2025-11".into(),
                    close: Decimal::from(adjusted_nov_2025),
                },
                MonthlyClose {
                    month: "2026-11".into(),
                    close: Decimal::from(115),
                },
            ];
            if let Some(price) = security.price.amount() {
                let payload_hash = "0".repeat(64);
                history.payload_hashes = vec![payload_hash.clone()];
                history.daily_endpoints = vec![DailyPriceAnchor {
                    date: AS_OF.into(),
                    split_adjusted_close: price,
                    payload_hash,
                }];
            }
        }
        security.splits = splits
            .iter()
            .map(|date| Split {
                date: (*date).into(),
                numerator: value(Decimal::TWO, "shares"),
                denominator: value(Decimal::ONE, "shares"),
            })
            .collect();
    }
}

#[test]
fn split_records_that_disagree_with_adjusted_prices_block_the_result() -> Result<()> {
    // Adjusted prices show a 2-for-1 split after November 2025 (raw 20,
    // adjusted 10) but no split event was recorded.
    let mut snap = snapshot(&universe(quality(Decimal::from(9))));
    with_split_history(&mut snap, 20, 10, &[]);
    let result = run_snapshot(&snap, &OwnerInputs::default())?;
    let chp = find(&result, "CHP")?;
    assert_eq!(chp.status, F4Status::DataIncomplete);
    assert!(
        chp.reasons
            .iter()
            .any(|reason| reason.starts_with("split records disagree"))
    );

    // With the 2-for-1 event recorded after the share basis, the sources agree
    // and the share count doubles.
    let mut snap = snapshot(&universe(quality(Decimal::new(45, 1))));
    with_split_history(&mut snap, 20, 10, &["2026-06-15"]);
    let result = run_snapshot(&snap, &OwnerInputs::default())?;
    let chp = find(&result, "CHP")?;
    assert!(
        !chp.reasons
            .iter()
            .any(|reason| reason.starts_with("split records disagree"))
    );
    assert_eq!(chp.shares, Some(Decimal::from(200)));
    Ok(())
}

#[test]
fn unrecorded_split_inside_the_basis_month_is_caught() -> Result<()> {
    // Share basis is 2025-12-31. A 2-for-1 split on 2025-12-15 shows up in
    // November's raw / adjusted ratio but is missing from the split events.
    let mut snap = snapshot(&universe(quality(Decimal::from(9))));
    with_split_history(&mut snap, 20, 10, &[]);
    let result = run_snapshot(&snap, &OwnerInputs::default())?;
    assert_eq!(find(&result, "CHP")?.status, F4Status::DataIncomplete);
    // Recorded, it agrees (and, being before the basis date, is not applied
    // to the already-restated share count).
    let mut snap = snapshot(&universe(quality(Decimal::from(9))));
    with_split_history(&mut snap, 20, 10, &["2025-12-15"]);
    let result = run_snapshot(&snap, &OwnerInputs::default())?;
    let chp = find(&result, "CHP")?;
    assert!(
        !chp.reasons
            .iter()
            .any(|reason| reason.starts_with("split records disagree"))
    );
    assert_eq!(chp.shares, Some(Decimal::from(100)));
    Ok(())
}

#[test]
fn dilution_with_untagged_acquisitions_goes_to_review() -> Result<()> {
    let mut company = quality(Decimal::from(9));
    company.profile.shares = vec![70, 74, 78, 82, 86, 90, 94, 100, 106, 112];
    let mut snap = snapshot(&universe(company));
    for issuer in &mut snap.issuers {
        if issuer.id == "test:CHP" {
            for annual in &mut issuer.annuals {
                annual.fields.remove("acquisitionsNet");
            }
        }
    }
    let result = run_snapshot(&snap, &OwnerInputs::default())?;
    let chp = find(&result, "CHP")?;
    assert!(
        matches!(chp.gates.dilution, Gate::Review(_)),
        "{:?}",
        chp.gates.dilution
    );
    Ok(())
}

#[test]
fn a_missing_trap_metric_holds_eligible_candidates_and_cannot_publish_a_trigger() -> Result<()> {
    for (price, expected) in [
        (60_i64, F4Status::ScreenedOut),
        (9, F4Status::DataIncomplete),
    ] {
        let mut snap = snapshot(&universe(quality(Decimal::from(price))));
        for issuer in &mut snap.issuers {
            if issuer.id == "test:CHP" {
                for annual in &mut issuer.annuals {
                    annual.fields.remove("totalAssets");
                }
            }
        }
        let result = run_snapshot(&snap, &OwnerInputs::default())?;
        let chp = find(&result, "CHP")?;
        assert_eq!(chp.status, expected, "at {price}");
        assert!(chp.valuation.trigger_price.is_none());
    }
    Ok(())
}

#[test]
fn policy_caps_cannot_exceed_the_rule_ceiling() -> Result<()> {
    let mut policy = policy()?;
    policy.validate_filter4()?;
    policy.margin.tier_a = Decimal::new(67, 2);
    assert!(policy.validate_filter4().is_err());
    policy.margin.tier_a = Decimal::new(66, 2);
    policy.margin.provisional_cap = Decimal::new(67, 2);
    assert!(policy.validate_filter4().is_err());
    policy.margin.provisional_cap = Decimal::new(66, 2);
    policy.margin.value_shock = Decimal::new(24, 2);
    assert!(policy.validate_filter4().is_err());
    Ok(())
}

#[test]
fn snapshot_and_policy_approvals_cannot_move_to_another_run() -> Result<()> {
    let snap = snapshot(&universe(quality(Decimal::from(9))));
    let mut context = complete_context();
    context.snapshot_id = "other snapshot".into();
    assert!(run_with_context(&snap, &context).is_err());
    context.snapshot_id = "snap".into();
    context.policy_hash = "other policy".into();
    assert!(run_with_context(&snap, &context).is_err());
    Ok(())
}

#[test]
fn stale_daily_quotes_and_stale_ig_cannot_clear_filter_four() -> Result<()> {
    let mut snap = snapshot(&universe(quality(Decimal::from(9))));
    if let Some(chp) = snap
        .securities
        .iter_mut()
        .find(|security| security.ticker == "CHP")
    {
        chp.price_date = Some("2026-11-10".into());
    }
    let result = run_with_context(&snap, &complete_context())?;
    let chp = find(&result, "CHP")?;
    assert_eq!(chp.status, F4Status::DataIncomplete);
    assert!(chp.valuation.trigger_price.is_none());
    assert!(
        chp.reasons
            .iter()
            .any(|reason| reason.contains("sessions old"))
    );
    for series in snap
        .macro_series
        .iter_mut()
        .filter(|series| series.series_id == "BAMLC0A0CMEY")
    {
        for row in &mut series.observations {
            row.date = "2026-11-10".into();
        }
    }
    let result = run_with_context(&snap, &complete_context())?;
    assert_eq!(result.market.ig_yield_date.as_deref(), Some("2026-11-10"));
    assert!(result.market.ig_yield.is_none());
    assert!(
        result
            .securities
            .iter()
            .all(|row| row.status != F4Status::Pass)
    );
    Ok(())
}

#[test]
fn watch_report_explains_conflicting_cross_checks() -> Result<()> {
    let snap = snapshot(&universe(quality(Decimal::from(12))));
    let mut result = run_with_context(&snap, &complete_context())?;
    let Some(chp) = result.securities.iter_mut().find(|row| row.ticker == "CHP") else {
        return Err(screener::error::Error::Integrity(
            "missing synthetic subject".into(),
        ));
    };
    assert_eq!(chp.status, F4Status::WatchPrice);
    chp.anchors.normalized_pe = Some(Decimal::new(4894, 2));
    chp.anchors.pe_passes = Some(false);
    chp.anchors.earnings_yield_passes = Some(false);
    chp.anchors.ev_to_ebit_own_years = 0;
    let report = screener::weekly::render(&result, None, None)?;
    assert!(report.contains("## Watchlist"));
    assert!(report.contains("P/E 48.94 (limit 15, fails)"));
    assert!(report.contains("0 fiscal closes"));
    assert!(report.contains("Discount after 25% value shock"));
    Ok(())
}

#[test]
fn strict_bond_anchor_holds_when_normalized_earnings_are_missing() -> Result<()> {
    let mut bank = quality(Decimal::from(9));
    bank.industry = Some("Banks - Regional".into());
    let mut snap = snapshot(&universe(bank));
    if let Some(issuer) = snap
        .issuers
        .iter_mut()
        .find(|issuer| issuer.id == "test:CHP")
    {
        for annual in &mut issuer.annuals {
            annual.fields.remove("netIncome");
        }
    }
    let mut context = complete_context();
    if let Some(evidence) = context.securities.get_mut("CHP") {
        evidence.financial_valuation = Some(verified(filter4::FinancialValuation {
            intrinsic_value_per_share: Decimal::from(20),
            comparable_cash_yield: Decimal::new(15, 2),
            passed_sector_precheck: true,
            passed_sector_value_traps: true,
        }));
    }
    let mut policy = policy()?;
    policy.filter4.earnings_yield_anchor_blocks = true;
    let result = filter4::evaluate_with_context(
        &snap,
        "snap",
        &policy,
        "hash",
        &OwnerInputs::default(),
        &context,
    )?;
    assert_eq!(find(&result, "CHP")?.status, F4Status::ReviewRequired);
    assert!(
        result
            .review_items
            .iter()
            .any(|item| item.id == "CHP:earnings_yield_anchor" && item.blocking)
    );
    Ok(())
}

#[test]
fn cash_conversion_rejection_names_the_gap_without_a_review_item() -> Result<()> {
    let mut company = quality(Decimal::from(9));
    company.profile.net_income = 300;
    let result = run(&universe(company), &OwnerInputs::default())?;
    let chp = find(&result, "CHP")?;
    assert_eq!(chp.status, F4Status::ValueTrap);
    assert_eq!(chp.valuation.trigger_price, None);
    assert!(
        chp.reasons
            .iter()
            .any(|reason| reason.contains("free cash flow is only")),
        "{:?}",
        chp.reasons
    );
    assert!(
        result
            .review_items
            .iter()
            .all(|item| item.id != "CHP:explain_fcf_gap"),
        "a rejected issuer keeps no orphan explain_fcf_gap review item"
    );
    Ok(())
}

#[test]
fn a_known_cash_yield_failure_rejects_even_without_a_composite() -> Result<()> {
    let mut snap = snapshot(&universe(quality(Decimal::from(80))));
    for annual in snap
        .issuers
        .iter_mut()
        .filter(|issuer| issuer.id == "test:CHP")
        .flat_map(|issuer| &mut issuer.annuals)
    {
        annual.fields.remove("shareIssuanceProceeds");
        annual.fields.remove("operatingIncome");
        annual.fields.remove("netIncome");
    }
    let result = run_snapshot(&snap, &OwnerInputs::default())?;
    let stock = find(&result, "CHP")?;
    assert!(stock.ranking.position.is_none());
    assert!(matches!(stock.fcf_gate, Gate::Fail(_)));
    assert_eq!(stock.status, F4Status::ScreenedOut);
    assert!(stock.valuation.trigger_price.is_none());
    Ok(())
}

#[test]
fn a_known_trap_gate_rejects_before_an_incomplete_composite() -> Result<()> {
    let mut company = quality(Decimal::from(9));
    company.profile.net_income = 300;
    let mut snap = snapshot(&universe(company));
    for issuer in snap
        .issuers
        .iter_mut()
        .filter(|issuer| issuer.id == "test:CHP")
    {
        for (index, annual) in issuer.annuals.iter_mut().enumerate() {
            annual.fields.remove("shareIssuanceProceeds");
            annual.fields.remove("operatingIncome");
            // Keep latest 3 years of netIncome for cash_conversion while omitting 5-year earnings yield.
            if index < 7 {
                annual.fields.remove("netIncome");
            }
        }
    }
    let result = run_snapshot(&snap, &OwnerInputs::default())?;
    let stock = find(&result, "CHP")?;
    assert!(stock.ranking.position.is_none());
    assert!(matches!(stock.fcf_gate, Gate::Pass(_)));
    assert!(matches!(stock.gates.cash_conversion, Gate::Fail(_)));
    assert_eq!(stock.status, F4Status::ScreenedOut);
    assert!(
        stock
            .reasons
            .iter()
            .any(|reason| reason.contains("Independent value-trap rejection"))
    );
    assert!(stock.valuation.trigger_price.is_none());
    Ok(())
}

#[test]
fn optimistic_fcf_ceiling_only_proves_rejection() -> Result<()> {
    for (price, expected) in [
        (80_i64, F4Status::ScreenedOut),
        (9, F4Status::DataIncomplete),
    ] {
        let mut snap = snapshot(&universe(quality(Decimal::from(price))));
        for annual in snap
            .issuers
            .iter_mut()
            .filter(|issuer| issuer.id == "test:CHP")
            .flat_map(|issuer| &mut issuer.annuals)
        {
            annual.fields.remove("capitalExpenditure");
        }
        let result = run_snapshot(&snap, &OwnerInputs::default())?;
        let stock = find(&result, "CHP")?;
        assert!(stock.metrics.normalized_fcf_yield.is_none());
        assert!(stock.metrics.fcf_yield_upper_bound.is_some());
        assert!(stock.ranking.position.is_some());
        assert_eq!(stock.ranking.metrics_used, 4);
        assert_eq!(stock.status, expected);
        assert!(stock.valuation.trigger_price.is_none());
    }
    Ok(())
}

#[test]
fn relative_gate_failure_does_not_make_an_incomplete_composite_decisive() -> Result<()> {
    let mut company = quality(Decimal::from(5));
    company.profile.ocf = 100;
    company.profile.net_income = 50;
    let mut companies = universe(company);
    companies.extend((0..40_i64).map(|index| Company {
        ticker: format!("U{index:02}"),
        industry: Some("Widgets".into()),
        profile: Profile::filler(index),
        price: Some(Decimal::from(100)),
        trend: None,
    }));
    let mut snap = snapshot(&companies);
    for annual in snap
        .issuers
        .iter_mut()
        .filter(|issuer| issuer.id.starts_with("test:U"))
        .flat_map(|issuer| &mut issuer.annuals)
    {
        annual.fields.remove("interestPaid");
    }
    for issuer in snap
        .issuers
        .iter_mut()
        .filter(|issuer| issuer.id == "test:CHP")
    {
        for (index, annual) in issuer.annuals.iter_mut().enumerate() {
            annual.fields.remove("shareIssuanceProceeds");
            annual.fields.remove("operatingIncome");
            if index < 7 {
                annual.fields.remove("netIncome");
            }
        }
    }
    let result = run_snapshot(&snap, &OwnerInputs::default())?;
    let stock = find(&result, "CHP")?;
    assert!(stock.ranking.position.is_none());
    assert!(matches!(stock.fcf_gate, Gate::Pass(_)));
    assert!(matches!(stock.gates.cash_profitability, Gate::Fail(_)));
    assert!(matches!(stock.gates.cash_conversion, Gate::Pass(_)));
    assert_eq!(stock.status, F4Status::DataIncomplete);
    Ok(())
}

#[test]
fn independently_proved_relative_failure_survives_a_missing_quote() -> Result<()> {
    let mut company = quality(Decimal::from(9));
    company.profile.ocf = 100;
    company.profile.net_income = 25;
    company.price = None;
    let result = run_snapshot(&snapshot(&universe(company)), &OwnerInputs::default())?;
    let stock = find(&result, "CHP")?;
    assert_eq!(stock.status, F4Status::ScreenedOut);
    assert!(stock.ranking.position.is_none());
    assert!(stock.reasons.iter().any(|reason| {
        reason.contains("Independent value-trap rejection (cash_profitability)")
    }));
    Ok(())
}

#[test]
fn verified_statements_can_reject_even_if_capex_and_quote_are_missing() -> Result<()> {
    let mut company = quality(Decimal::from(9));
    company.profile.net_income = 400;
    company.price = None;
    let mut snap = snapshot(&universe(company));
    for annual in snap
        .issuers
        .iter_mut()
        .filter(|issuer| issuer.id == "test:CHP")
        .flat_map(|issuer| &mut issuer.annuals)
    {
        annual.fields.remove("capitalExpenditure");
    }
    let result = run_snapshot(&snap, &OwnerInputs::default())?;
    let stock = find(&result, "CHP")?;
    assert_eq!(stock.status, F4Status::ScreenedOut);
    assert!(stock.valuation.fcf_to_net_income.is_none());
    assert!(
        matches!(&stock.gates.cash_conversion, Gate::Fail(reason) if reason.contains("highest possible"))
    );
    assert!(stock.valuation.trigger_price.is_none());
    Ok(())
}

#[test]
fn value_trap_gate_precedence_avoids_orphan_review_items() -> Result<()> {
    // Simultaneous dilution Review (rising shares + acquisitions) + cash_conversion Fail
    // -> ValueTrap with zero orphan blocking CHP review items.
    let mut company = quality(Decimal::from(9));
    company.profile.shares = vec![100, 100, 100, 100, 100, 100, 106, 112, 118, 125];
    company.profile.acquisitions = 60;
    company.profile.net_income = 400;
    let result = run_snapshot(&snapshot(&universe(company)), &OwnerInputs::default())?;
    let stock = find(&result, "CHP")?;
    assert_eq!(stock.status, F4Status::ValueTrap);
    assert!(
        !result
            .review_items
            .iter()
            .any(|item| item.ticker == "CHP" && item.blocking)
    );
    Ok(())
}

#[test]
fn unverified_prior_watch_trend_does_not_latch_stabilization_hold() -> Result<()> {
    // Week 1: trend is None -> WatchTrend with TimingState::Unverified.
    let mut week1_company = quality(Decimal::from(9));
    week1_company.trend = None;
    let week1_snap = snapshot(&universe(week1_company));
    let pol = policy()?;
    let ctx = complete_context();
    let week1 = filter4::evaluate_weekly(
        &week1_snap,
        "snap",
        &pol,
        "hash",
        &OwnerInputs::default(),
        Some(&ctx),
        None,
    )?;
    let chp1 = find(&week1, "CHP")?;
    assert_eq!(chp1.status, F4Status::WatchTrend);
    assert_eq!(chp1.trend.state, Some(filter4::TimingState::Unverified));

    // Week 2: strong trend -> must Confirm and Pass (not latch WaitForStabilization).
    let mut week2_company = quality(Decimal::from(9));
    week2_company.trend = Some((Decimal::from(140), Decimal::from(100)));
    let mut week2_snap = snapshot(&universe(week2_company));
    week2_snap.as_of = "2026-12-07".into();
    let mut ctx2 = complete_context();
    ctx2.snapshot_id = "snap2".into();
    ctx2.market.as_of = Some("2026-12-07".into());
    let week2 = filter4::evaluate_weekly(
        &week2_snap,
        "snap2",
        &pol,
        "hash",
        &OwnerInputs::default(),
        Some(&ctx2),
        Some(&week1),
    )?;
    let chp2 = find(&week2, "CHP")?;
    assert_eq!(chp2.trend.state, Some(filter4::TimingState::Confirmed));
    assert_eq!(chp2.status, F4Status::Pass);
    Ok(())
}

#[test]
fn non_degenerate_epv_with_varying_cpi_and_negative_ev_net_cash_issuer() -> Result<()> {
    // Part A: varying 12-month trailing CPI (200 in 2016..=2025, 300 in 2026 => exact 1.5x factor)
    // and CapEx (80) != D&A (50), so min(CapEx, D&A) = 50 is distinct from reported CapEx.
    let mut company = quality(Decimal::from(9));
    company.profile.ocf = 210;
    let mut snap = snapshot(&universe(company));
    for issuer in &mut snap.issuers {
        if issuer.id == "test:CHP" {
            for annual in &mut issuer.annuals {
                annual.fields.insert(
                    "capitalExpenditure".into(),
                    value(Decimal::from(-80), "USD"),
                );
            }
        }
    }
    for series in &mut snap.macro_series {
        if series.series_id == "CPIAUCSL" {
            for row in &mut series.observations {
                let index_val = if row.date.starts_with("2026-") {
                    Decimal::from(300)
                } else {
                    Decimal::from(200)
                };
                row.value = value(index_val, "index_1982_1984_100");
            }
        }
    }
    let result = run_with_context(&snap, &complete_context())?;
    let chp = find(&result, "CHP")?;
    // Real unlevered FCF = (210 + 10 * 0.75 - min(80, 50)) * (300 / 200) = 167.5 * 1.5 = 251.25.
    // EPV = (251.25 / 0.09 - (200 - 100)) / 100 = 8075 / 300 = 26.91666666666666666666666667...
    let epv = chp
        .valuation
        .epv_per_share
        .ok_or_else(|| screener::error::Error::Integrity("epv missing".into()))?;
    let expected_epv = Decimal::from(8_075)
        .checked_div(Decimal::from(300))
        .ok_or_else(|| screener::error::Error::Integrity("expected epv division".into()))?;
    let diff = epv
        .checked_sub(expected_epv)
        .ok_or_else(|| screener::error::Error::Integrity("epv diff overflow".into()))?
        .abs();
    assert!(
        diff <= Decimal::new(1, 20),
        "epv={epv} expected={expected_epv} diff={diff}"
    );

    // Part B: negative-EV net-cash issuer (market_cap = 900, debt = 200, cash = 1500 => EV = -400).
    // Even with ebitda_to_ev = None, 4 of 5 cheapness factors (>= min_metrics = 3) are present,
    // so the issuer must be ranked and Pass rather than falling to DataIncomplete.
    let mut net_cash_snap = snapshot(&universe(quality(Decimal::from(9))));
    for issuer in &mut net_cash_snap.issuers {
        if issuer.id == "test:CHP" {
            for annual in &mut issuer.annuals {
                annual.fields.insert(
                    "cashAndCashEquivalents".into(),
                    value(Decimal::from(1_500), "USD"),
                );
            }
        }
    }
    let net_cash_result = run_with_context(&net_cash_snap, &complete_context())?;
    let net_cash_chp = find(&net_cash_result, "CHP")?;
    assert_eq!(net_cash_chp.enterprise_value, Some(Decimal::from(-400)));
    assert_eq!(net_cash_chp.metrics.ebitda_to_ev, None);
    assert_eq!(net_cash_chp.ranking.metrics_used, 4);
    assert!(net_cash_chp.ranking.position.is_some());
    assert_eq!(
        net_cash_chp.status,
        F4Status::Pass,
        "{:?}",
        net_cash_chp.reasons
    );
    Ok(())
}
