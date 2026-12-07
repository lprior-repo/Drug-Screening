//! Filter 4 engine: hand-checked values, gates, statuses and determinism on a
//! synthetic 40-company universe. Every company is invented.

use std::collections::BTreeMap;

use rust_decimal::Decimal;
use screener::error::Result;
use screener::filter4::{self, F4Status, Gate, OwnerInputs};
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
                ("cashAndCashEquivalents", 100),
                ("shortTermInvestments", 0),
                ("totalDebt", 200),
                ("capitalLeaseObligations", 0),
                ("minorityInterest", 0),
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
    PriceHistory {
        source: "synthetic:alpaca".into(),
        payload_hashes: Vec::new(),
        complete: true,
        raw_monthly: Vec::new(),
        split_adjusted_monthly: vec![
            MonthlyClose {
                month: "2025-12".into(),
                close: year_ago,
            },
            MonthlyClose {
                month: "2026-12".into(),
                close: latest,
            },
        ],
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
    // One CPI reading before every fiscal year: real and nominal are equal.
    let cpi = MacroSeries {
        series_id: "CPIAUCSL".into(),
        observations: vec![DatedObservation {
            date: "2015-01-01".into(),
            value: value(Decimal::from(300), "index_1982_1984_100"),
        }],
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
        macro_series: vec![ig, cpi, treasury],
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

fn find<'a>(run: &'a filter4::F4Run, ticker: &str) -> Result<&'a filter4::SecurityResult> {
    run.securities
        .iter()
        .find(|item| item.ticker == ticker)
        .ok_or_else(|| screener::error::Error::Integrity(format!("{ticker} missing")))
}

#[test]
fn earnings_power_value_matches_hand_calculation() -> Result<()> {
    let result = run(
        &universe(quality(Decimal::from(9))),
        &OwnerInputs::default(),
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
            .any(|item| item.ticker == "CHP" && item.code == "explain_mispricing")
    );
    Ok(())
}

#[test]
fn price_above_trigger_goes_to_the_watchlist() -> Result<()> {
    let result = run(
        &universe(quality(Decimal::from(12))),
        &OwnerInputs::default(),
    )?;
    assert_eq!(find(&result, "CHP")?.status, F4Status::WatchPrice);
    Ok(())
}

#[test]
fn lower_price_never_produces_a_worse_status() -> Result<()> {
    let mut previous: Option<F4Status> = None;
    for cents in [2_000_i64, 1_500, 1_200, 1_000, 900, 700, 500] {
        let result = run(
            &universe(quality(Decimal::new(cents, 2))),
            &OwnerInputs::default(),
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
    let result = run(&universe(company), &OwnerInputs::default())?;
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
            .any(|item| item.id == "CHP:gate_dilution" && item.blocking)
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
    let result = run(&universe(company), &OwnerInputs::default())?;
    let chp = find(&result, "CHP")?;
    assert_eq!(chp.trend.bottom_fifth, Some(true));
    assert_eq!(chp.status, F4Status::WatchTrend);
    Ok(())
}

#[test]
fn owner_cape_above_limit_makes_the_market_defensive() -> Result<()> {
    let owner = OwnerInputs {
        cape: Some(Decimal::from(38)),
        cape_source: Some("test".into()),
    };
    let result = run(&universe(quality(Decimal::from(9))), &owner)?;
    assert_eq!(result.market.defensive, Some(true));
    assert_eq!(result.market.cape_used, Some(Decimal::from(38)));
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
    let result = run(
        &universe(quality(Decimal::from(9))),
        &OwnerInputs::default(),
    )?;
    let bytes = serde_json::to_vec_pretty(&result)?;
    let hash = screener::model::sha256(&bytes);
    let report = weekly::render(&result, None, None)?;
    assert!(report.contains("## Passes Filter 4"));
    assert!(report.contains("| CHP |"));
    assert!(report.contains("explain_mispricing"));
    assert!(report.contains("AI: not answered yet"));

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
fn report_names_status_changes_since_last_week() -> Result<()> {
    let last_week = run(
        &universe(quality(Decimal::from(12))),
        &OwnerInputs::default(),
    )?;
    let this_week = run(
        &universe(quality(Decimal::from(9))),
        &OwnerInputs::default(),
    )?;
    let report = screener::weekly::render(&this_week, Some(&last_week), None)?;
    assert!(report.contains("- CHP: watch_price → pass"), "{report}");
    Ok(())
}

#[test]
fn flat_revenue_gets_no_growth_credit() -> Result<()> {
    let result = run(
        &universe(quality(Decimal::from(9))),
        &OwnerInputs::default(),
    )?;
    let chp = find(&result, "CHP")?;
    // Flat revenue: no growth credit, value rests on earnings power alone.
    assert!(!chp.valuation.growth_allowed);
    assert!(chp.valuation.lens.starts_with("earnings power value"));
    Ok(())
}

#[test]
fn weak_earnings_yield_is_flagged_not_blocking() -> Result<()> {
    let mut company = quality(Decimal::from(9));
    // Earnings yield 20 / 900 ≈ 2.2%, below the 5% IG yield; cash flow still strong.
    company.profile.net_income = 20;
    let result = run(&universe(company), &OwnerInputs::default())?;
    let chp = find(&result, "CHP")?;
    assert_eq!(chp.anchors.earnings_yield_passes, Some(false));
    assert_eq!(chp.status, F4Status::Pass, "{:?}", chp.reasons);
    assert!(
        chp.caveats
            .iter()
            .any(|caveat| caveat.starts_with("earnings yield anchor not met"))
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
    assert!(
        chp.reasons
            .iter()
            .any(|r| r.contains("value-trap gate not computable"))
    );
    Ok(())
}

#[test]
fn lower_price_is_never_worse_in_a_normal_market_with_a_high_pe() -> Result<()> {
    // Owner CAPE 20 and a 1% 10-year keep the market non-defensive, so the
    // P/E quality-exception path is reachable. Net income 40 puts P/E at
    // 22.5 at $9 and 17.5 at $7.
    let owner = OwnerInputs {
        cape: Some(Decimal::from(20)),
        cape_source: Some("test".into()),
    };
    let mut previous: Option<F4Status> = None;
    for price in [12_i64, 9, 8, 7, 6] {
        let mut company = quality(Decimal::from(price));
        company.profile.net_income = 40;
        let mut snap = snapshot(&universe(company));
        for series in &mut snap.macro_series {
            if series.series_id == "DGS10" {
                for observation in &mut series.observations {
                    observation.value = value(Decimal::ONE, "percent");
                }
            }
        }
        let result = run_snapshot(&snap, &owner)?;
        assert_eq!(result.market.defensive, Some(false));
        let status = find(&result, "CHP")?.status;
        if let Some(before) = previous {
            assert!(status <= before, "{before:?} -> {status:?} at {price}");
        }
        previous = Some(status);
    }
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
fn missing_cpi_is_data_incomplete_not_nominal() -> Result<()> {
    let mut snap = snapshot(&universe(quality(Decimal::from(9))));
    snap.macro_series
        .retain(|series| series.series_id != "CPIAUCSL");
    let result = run_snapshot(&snap, &OwnerInputs::default())?;
    let chp = find(&result, "CHP")?;
    assert_eq!(chp.status, F4Status::DataIncomplete);
    assert!(
        chp.reasons
            .iter()
            .any(|reason| reason.starts_with("CPI unavailable"))
    );
    Ok(())
}

/// Price history for CHP: November 2025 raw and split-adjusted closes, a
/// December 2026 bar with no later split, and optional recorded splits.
fn with_split_history(
    snap: &mut Snapshot,
    raw_nov_2025: i64,
    adjusted_nov_2025: i64,
    splits: &[&str],
) {
    use screener::model::Split;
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
                    month: "2026-12".into(),
                    close: Decimal::from(115),
                },
            ];
            history.split_adjusted_monthly.insert(
                0,
                MonthlyClose {
                    month: "2025-11".into(),
                    close: Decimal::from(adjusted_nov_2025),
                },
            );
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
fn an_uncomputable_gate_is_data_incomplete_at_any_price() -> Result<()> {
    for price in [60_i64, 9] {
        let mut snap = snapshot(&universe(quality(Decimal::from(price))));
        for issuer in &mut snap.issuers {
            if issuer.id == "test:CHP" {
                for annual in &mut issuer.annuals {
                    annual.fields.remove("totalAssets");
                }
            }
        }
        let result = run_snapshot(&snap, &OwnerInputs::default())?;
        assert_eq!(
            find(&result, "CHP")?.status,
            F4Status::DataIncomplete,
            "at {price}"
        );
    }
    Ok(())
}
