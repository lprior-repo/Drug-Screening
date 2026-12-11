//! End-to-end integration tests covering all 5 full-US pipeline areas:
//! 1. Full-US universe filtering, CIK multi-class grouping, and investable tiering
//! 2. CLI `sec-bulk-ingest` and `sec-daily-delta` against real Deflate ZIPs & daily index
//! 3. Grouped-daily flat-file prices, 6,000-ticker batch planning, and automatic Shiller/DTB3 macro lock
//! 4. Partitioned Merkle store (`partition-snapshot`, `verify-partition`) and two-stage funnel CLI
//! 5. Filter 4 deterministic maintenance CapEx, 25% stress test, SIC P/B, P/E*P/B exemption, and mispricing pre-tags

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use flate2::{Compression, write::DeflateEncoder};
use rust_decimal::Decimal;
use screener::error::{Error, Result};
use screener::filter4::{
    self, CertaintyTier, F4Context, F4Run, F4Status, MispricingCause, OwnerInputs, ReviewItem,
    RiskReview, ValuationReview, Verified, VerifiedMarket, VerifiedSecurity,
};
use screener::funnel::{Stage1FunnelResult, Stage2FilingTarget};
use screener::model::{
    AnnualRecord, AttemptState, Dataset, DatedObservation, FetchAttempt, FilingEvidence, Issuer,
    MacroSeries, MarketCapTier, Observation, PayloadRef, Provenance, RawPayload, SCHEMA_VERSION,
    SecFilerType, Security, Snapshot, SnapshotDraft, SnapshotMode, Universe, sha256,
};
use screener::partitioned_store::PartitionedStore;
use screener::policy::{self, Policy};
use screener::sources::grouped_prices::plan_alpaca_batches;
use screener::sources::load_grouped_daily_prices;
use screener::sources::macro_valuation::{
    SERIES_CPI, SERIES_IG_YIELD, SERIES_TBILL_3M, SERIES_TREASURY_10Y, parse_shiller_bundle_csv,
};
use screener::sources::sec_bulk::{BulkFeed, DailyDelta, DeltaTrigger, SecBulkStore};
use screener::sources::us_universe::{
    CikMetadata, ForeignIssuerPolicy, SecCikRequirement, UsUniverseFilterConfig,
    filter_us_operating_equities, group_by_cik, is_investable_for_ranking, parse_nasdaq_listed,
    parse_other_listed, parse_sec_ticker_exchange_map, sum_class_market_caps,
};
use screener::store::Store;
use tempfile::TempDir;

const AS_OF: &str = "2026-12-04";
const CAPTURED_AT: &str = "2026-12-04T00:00:00Z";

fn project_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn load_repo_policy() -> Result<(Policy, Vec<u8>)> {
    let path = project_dir().join("policy.toml");
    let bytes = fs::read(&path)?;
    let (policy, _) = policy::load(&path)?;
    Ok((policy, bytes))
}

fn run_screener(store_root: &Path, args: &[&str]) -> Result<Output> {
    Command::new(env!("CARGO_BIN_EXE_screener"))
        .current_dir(project_dir())
        .arg("--store")
        .arg(store_root)
        .args(args)
        .env_remove("FMP_API_KEY")
        .env_remove("FRED_API_KEY")
        .env_remove("SEC_USER_AGENT")
        .env("HTTP_PROXY", "http://127.0.0.1:9")
        .env("HTTPS_PROXY", "http://127.0.0.1:9")
        .env("ALL_PROXY", "http://127.0.0.1:9")
        .output()
        .map_err(Error::from)
}

fn stdout_utf8(output: &Output, label: &str) -> Result<String> {
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(Error::Invalid(format!(
            "{label} failed with status {:?}: {stderr}",
            output.status.code()
        )));
    }
    String::from_utf8(output.stdout.clone())
        .map_err(|_| Error::Invalid(format!("{label} stdout was not valid UTF-8")))
}

fn raw_payload(dataset: Dataset, source: &str, bytes: &[u8]) -> Result<RawPayload> {
    RawPayload::new(source, dataset, None, CAPTURED_AT, bytes.to_vec())
}

fn obs(amount: Decimal, unit: &str, hash: &str, source: &str, period: &str) -> Observation {
    Observation::Value {
        amount,
        provenance: Provenance {
            payload_hash: hash.to_owned(),
            source: source.to_owned(),
            location: "/test".to_owned(),
            fiscal_period: Some(period.to_owned()),
            unit: unit.to_owned(),
            retrieved_at: CAPTURED_AT.to_owned(),
            transformations: Vec::new(),
        },
    }
}

fn build_deflate_zip(entries: &[(&str, &[u8])]) -> Result<Vec<u8>> {
    const LFH_SIG: u32 = 0x0403_4b50;
    const CD_SIG: u32 = 0x0201_4b50;
    const EOCD_SIG: u32 = 0x0605_4b50;
    const DEFLATE: u16 = 8;

    let (mut out, mut cd) = (Vec::new(), Vec::new());
    for (name, data) in entries {
        let offset = u32::try_from(out.len()).map_err(|_| Error::Limit("ZIP offset".into()))?;
        let crc = crc32fast::hash(data);
        let uncomp = u32::try_from(data.len()).map_err(|_| Error::Limit("ZIP uncomp".into()))?;
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(data)?;
        let compressed = encoder.finish()?;
        let comp = u32::try_from(compressed.len()).map_err(|_| Error::Limit("ZIP comp".into()))?;
        let name_bytes = name.as_bytes();
        let name_len =
            u16::try_from(name_bytes.len()).map_err(|_| Error::Limit("ZIP name".into()))?;
        for chunk in [
            LFH_SIG.to_le_bytes().as_slice(),
            &20_u16.to_le_bytes(),
            &0_u16.to_le_bytes(),
            &DEFLATE.to_le_bytes(),
            &0_u32.to_le_bytes(),
            &crc.to_le_bytes(),
            &comp.to_le_bytes(),
            &uncomp.to_le_bytes(),
            &name_len.to_le_bytes(),
            &0_u16.to_le_bytes(),
            name_bytes,
            &compressed,
        ] {
            out.extend_from_slice(chunk);
        }
        cd.push((name_bytes.to_vec(), offset, crc, comp, uncomp));
    }

    let cd_offset = u32::try_from(out.len()).map_err(|_| Error::Limit("ZIP CD offset".into()))?;
    for (name_bytes, offset, crc, comp, uncomp) in &cd {
        let name_len =
            u16::try_from(name_bytes.len()).map_err(|_| Error::Limit("ZIP CD name".into()))?;
        for chunk in [
            CD_SIG.to_le_bytes().as_slice(),
            &20_u16.to_le_bytes(),
            &20_u16.to_le_bytes(),
            &0_u16.to_le_bytes(),
            &DEFLATE.to_le_bytes(),
            &0_u32.to_le_bytes(),
            &crc.to_le_bytes(),
            &comp.to_le_bytes(),
            &uncomp.to_le_bytes(),
            &name_len.to_le_bytes(),
            &[0_u8; 12],
            &offset.to_le_bytes(),
            name_bytes,
        ] {
            out.extend_from_slice(chunk);
        }
    }
    let cd_end = u32::try_from(out.len()).map_err(|_| Error::Limit("ZIP end".into()))?;
    let cd_len = cd_end
        .checked_sub(cd_offset)
        .ok_or_else(|| Error::Integrity("ZIP CD underflow".into()))?;
    let count = u16::try_from(cd.len()).map_err(|_| Error::Limit("ZIP count".into()))?;
    for chunk in [
        EOCD_SIG.to_le_bytes().as_slice(),
        &0_u32.to_le_bytes(),
        &count.to_le_bytes(),
        &count.to_le_bytes(),
        &cd_len.to_le_bytes(),
        &cd_offset.to_le_bytes(),
        &0_u16.to_le_bytes(),
    ] {
        out.extend_from_slice(chunk);
    }
    Ok(out)
}

fn cpi_series(hash: &str, source: &str) -> MacroSeries {
    let mut observations = Vec::new();
    for year in 2016_i32..=2026_i32 {
        for month in 1_u8..=12_u8 {
            let date = format!("{year:04}-{month:02}-01");
            if date.as_str() <= AS_OF {
                observations.push(DatedObservation {
                    date: date.clone(),
                    value: obs(
                        Decimal::from(300_i64),
                        "index_1982_1984_100",
                        hash,
                        source,
                        &date,
                    ),
                });
            }
        }
    }
    MacroSeries {
        series_id: SERIES_CPI.to_owned(),
        observations,
    }
}

fn standard_macro_series(
    ig_pct: Decimal,
    ig_hash: &str,
    dgs10_hash: &str,
    dtb3_hash: &str,
    cpi_hash: &str,
    source: &str,
) -> Vec<MacroSeries> {
    let dated = |series_id: &str, val: Decimal, hash: &str| MacroSeries {
        series_id: series_id.to_owned(),
        observations: vec![DatedObservation {
            date: "2026-12-03".to_owned(),
            value: obs(val, "percent", hash, source, "2026-12-03"),
        }],
    };
    vec![
        dated(SERIES_IG_YIELD, ig_pct, ig_hash),
        dated(SERIES_TREASURY_10Y, Decimal::new(450, 2), dgs10_hash),
        dated(SERIES_TBILL_3M, Decimal::new(425, 2), dtb3_hash),
        cpi_series(cpi_hash, source),
    ]
}

#[derive(Clone, Copy)]
struct AnnualParams {
    ocf: i64,
    net_income: i64,
    revenue: i64,
    ebit: i64,
    capex: i64,
    depreciation: i64,
    buybacks: i64,
    dividends: i64,
    goodwill: i64,
    intangibles: i64,
    total_assets: i64,
    shares: i64,
    scale: i64,
}

impl AnnualParams {
    fn filler(total_assets: i64) -> Self {
        Self {
            ocf: 120,
            net_income: 140,
            revenue: 1_000,
            ebit: 200,
            capex: -50,
            depreciation: 50,
            buybacks: 10,
            dividends: 50,
            goodwill: 0,
            intangibles: 0,
            total_assets,
            shares: 100,
            scale: 1,
        }
    }
}

fn build_annual(year: i32, p: &AnnualParams, hash: &str, source: &str) -> Result<AnnualRecord> {
    let period_end = format!("{year:04}-12-31");
    let sc = |v: i64| {
        v.checked_mul(p.scale)
            .ok_or_else(|| Error::Limit("annual field scale overflow".into()))
    };
    let entries = [
        ("revenue", p.revenue),
        ("operatingIncome", p.ebit),
        ("netIncome", p.net_income),
        ("weightedAverageShsOutDil", p.shares),
        ("interestExpense", sc(10)?),
        ("interestPaid", sc(10)?),
        ("cashAndCashEquivalents", sc(100)?),
        ("shortTermInvestments", 0),
        ("totalDebt", sc(200)?),
        ("capitalLeaseObligations", 0),
        ("financeLeasesOutsideDebt", 0),
        ("minorityInterest", 0),
        ("preferredStock", 0),
        ("totalStockholdersEquity", sc(800)?),
        ("goodwill", p.goodwill),
        ("intangibleAssets", p.intangibles),
        ("totalCurrentAssets", sc(400)?),
        ("totalLiabilities", sc(300)?),
        ("totalAssets", p.total_assets),
        ("depreciationAndAmortization", p.depreciation),
        ("capitalExpenditure", p.capex),
        ("acquisitionsNet", 0),
        ("operatingCashFlow", p.ocf),
        ("dividendPayments", p.dividends),
        ("shareRepurchasePayments", p.buybacks),
        ("shareIssuanceProceeds", 0),
    ];
    let fields = entries
        .into_iter()
        .map(|(k, v)| {
            (
                k.to_owned(),
                obs(Decimal::from(v), "USD", hash, source, &period_end),
            )
        })
        .collect();
    Ok(AnnualRecord {
        fiscal_year: year,
        period_end,
        currency: "USD".to_owned(),
        fields,
    })
}

fn push_payload(
    draft: &mut Vec<RawPayload>,
    snap: &mut Vec<PayloadRef>,
    attempts: &mut Vec<FetchAttempt>,
    dataset: Dataset,
    subject: Option<String>,
    source: &str,
    bytes: Vec<u8>,
) -> Result<String> {
    let raw = RawPayload::new(source, dataset.clone(), subject.clone(), CAPTURED_AT, bytes)?;
    let hash = raw.reference.hash.clone();
    snap.push(raw.reference.clone());
    attempts.push(FetchAttempt {
        source: source.to_owned(),
        dataset,
        subject,
        state: AttemptState::Success,
        payload_hash: Some(hash.clone()),
        detail: "synthetic integration payload".to_owned(),
    });
    draft.push(raw);
    Ok(hash)
}

#[test]
fn area1_us_universe_filter_cik_grouping_and_investable_tiering() -> Result<()> {
    let sec_json = br#"{
        "fields": ["cik", "name", "ticker", "exchange"],
        "data": [
            [1652044, "Alphabet Inc.", "GOOG", "Nasdaq"],
            [1652044, "Alphabet Inc.", "GOOGL", "Nasdaq"],
            [320193, "Apple Inc.", "AAPL", "Nasdaq"],
            [1999999, "Alpha Merger Vehicle Corp.", "SPAC1", "Nasdaq"],
            [1577552, "Foreign Issuer Ltd", "FORN", "NYSE"]
        ]
    }"#;
    let sec_entries = parse_sec_ticker_exchange_map(&raw_payload(
        Dataset::SecTickerExchangeMap,
        "sec/files/company_tickers_exchange.json",
        sec_json,
    )?)?;
    assert_eq!(sec_entries.len(), 5);
    assert_eq!(
        sec_entries.first().map(|e| e.cik.as_str()),
        Some("0001652044")
    );

    let nasdaq_txt = concat!(
        "Symbol|Security Name|Market Category|Test Issue|Financial Status|Round Lot Size|ETF|NextShares\n",
        "GOOG|Alphabet Inc. - Class C Capital Stock|Q|N|N|100|N|N\n",
        "GOOGL|Alphabet Inc. - Class A Common Stock|Q|N|N|100|N|N\n",
        "AAPL|Apple Inc. - Common Stock|Q|N|N|100|N|N\n",
        "QQQ|Invesco QQQ Trust|G|N|N|100|Y|N\n",
        "ZTST|Nasdaq Test Issue|Q|Y|N|100|N|N\n",
        "SPAC1|Alpha Merger Vehicle Corp.|Q|N|N|100|N|N\n",
        "AACIW|Armada Acquisition Warrant|Q|N|N|100|N|N\n",
        "AACIU|Armada Acquisition Unit|Q|N|N|100|N|N\n",
        "AACIR|Armada Acquisition Right|Q|N|N|100|N|N\n",
        "File Creation Time: 1204202618:00|||||||\n"
    );
    let other_txt = concat!(
        "ACT Symbol|Security Name|Exchange|CQS Symbol|ETF|Round Lot Size|Test Issue|NASDAQ Symbol\n",
        "SPY|SPDR S&P 500 ETF Trust|P|SPY|Y|100|N|SPY\n",
        "JPM-PA|JPMorgan Chase Preferred Series A|N|JPM-PA|N|100|N|JPM-PA\n",
        "FORN|Foreign Issuer Ltd|N|FORN|N|100|N|FORN\n",
        "File Creation Time: 1204202618:00|||||||\n"
    );

    let mut listings = parse_nasdaq_listed(&raw_payload(
        Dataset::NasdaqListed,
        "nasdaq_trader/dynamic/SymDir/nasdaqlisted.txt",
        nasdaq_txt.as_bytes(),
    )?)?;
    listings.extend(parse_other_listed(&raw_payload(
        Dataset::OtherListed,
        "nasdaq_trader/dynamic/SymDir/otherlisted.txt",
        other_txt.as_bytes(),
    )?)?);

    let cik_metadata = BTreeMap::from([
        (
            "0001999999".to_owned(),
            CikMetadata {
                sic_code: Some(6770),
                filer_type: SecFilerType::Domestic10K,
            },
        ),
        (
            "0001577552".to_owned(),
            CikMetadata {
                sic_code: Some(7389),
                filer_type: SecFilerType::Foreign20F,
            },
        ),
        (
            "0001652044".to_owned(),
            CikMetadata {
                sic_code: Some(7370),
                filer_type: SecFilerType::Domestic10K,
            },
        ),
        (
            "0000320193".to_owned(),
            CikMetadata {
                sic_code: Some(3571),
                filer_type: SecFilerType::Domestic10K,
            },
        ),
    ]);

    let domestic = filter_us_operating_equities(
        &listings,
        &sec_entries,
        &cik_metadata,
        &UsUniverseFilterConfig {
            foreign_issuers: ForeignIssuerPolicy::Exclude,
            sec_cik: SecCikRequirement::Optional,
        },
    )?;
    let domestic_tickers: Vec<&str> = domestic
        .listings
        .iter()
        .map(|l| l.ticker.as_str())
        .collect();
    assert_eq!(domestic_tickers, vec!["AAPL", "GOOG", "GOOGL"]);

    for (ticker, prefix) in [
        ("QQQ", "excluded_etf_or_nextshares"),
        ("SPY", "excluded_etf_or_nextshares"),
        ("SPAC1", "excluded_spac"),
        ("JPM-PA", "excluded_preferred"),
        ("AACIW", "excluded_warrant"),
        ("AACIU", "excluded_unit"),
        ("AACIR", "excluded_right"),
        ("ZTST", "excluded_test_issue"),
        ("FORN", "excluded_foreign_private"),
    ] {
        let item = domestic
            .excluded
            .iter()
            .find(|e| e.ticker.as_deref() == Some(ticker))
            .ok_or_else(|| Error::Invalid(format!("expected {ticker} to be excluded")))?;
        assert!(item.reason.starts_with(prefix), "{ticker}: {}", item.reason);
    }

    let with_foreign = filter_us_operating_equities(
        &listings,
        &sec_entries,
        &cik_metadata,
        &UsUniverseFilterConfig {
            foreign_issuers: ForeignIssuerPolicy::Include,
            sec_cik: SecCikRequirement::Required,
        },
    )?;
    let foreign_tickers: Vec<&str> = with_foreign
        .listings
        .iter()
        .map(|l| l.ticker.as_str())
        .collect();
    assert_eq!(foreign_tickers, vec!["AAPL", "FORN", "GOOG", "GOOGL"]);

    let groups = group_by_cik(&domestic.listings)?;
    assert_eq!(groups.len(), 2);
    let goog = groups
        .iter()
        .find(|g| g.cik() == Some("0001652044"))
        .ok_or_else(|| Error::Invalid("missing Alphabet CIK group".into()))?;
    assert_eq!(goog.issuer_id(), "cik:0001652044");
    assert_eq!(goog.share_class_count(), 2);
    assert_eq!(goog.primary_ticker, "GOOG");

    assert_eq!(
        sum_class_market_caps(&[
            Decimal::from(120_000_000_000_i64),
            Decimal::from(90_000_000_000_i64)
        ]),
        Some((Decimal::from(210_000_000_000_i64), MarketCapTier::Mega))
    );
    assert_eq!(sum_class_market_caps(&[Decimal::MAX, Decimal::ONE]), None);

    for (cap, tier) in [
        (200_000_000_000_i64, MarketCapTier::Mega),
        (10_000_000_000_i64, MarketCapTier::Large),
        (2_000_000_000_i64, MarketCapTier::Mid),
        (300_000_000_i64, MarketCapTier::Small),
        (50_000_000_i64, MarketCapTier::Micro),
        (49_999_999_i64, MarketCapTier::Nano),
    ] {
        assert_eq!(MarketCapTier::from_market_cap(Decimal::from(cap)), tier);
    }

    let floor = Some(Decimal::from(50_000_000_i64));
    assert!(!is_investable_for_ranking(
        Some(Decimal::from(49_999_999_i64)),
        floor
    ));
    assert!(is_investable_for_ranking(
        Some(Decimal::from(50_000_000_i64)),
        floor
    ));
    assert!(!is_investable_for_ranking(None, floor));
    Ok(())
}

#[test]
fn area2_cli_sec_bulk_ingest_and_daily_delta() -> Result<()> {
    let temp = TempDir::new()?;
    let store_root = temp.path().join("store");
    let sub_zip = temp.path().join("submissions.zip");
    let facts_zip = temp.path().join("companyfacts.zip");
    let idx_path = temp.path().join("master.20261204.idx");

    let submissions_json = serde_json::to_vec(&serde_json::json!({
        "cik": "0000000001", "name": "Example Utility Corp.", "sic": "4911",
        "sicDescription": "ELECTRIC SERVICES",
        "filings": { "recent": {
            "form": ["10-K", "10-Q", "10-12B", "8-K"],
            "accessionNumber": [
                "0000000001-26-000010", "0000000001-26-000011",
                "0000000001-26-000012", "0000000001-26-000013"
            ],
            "filingDate": ["2026-02-10", "2026-05-05", "2026-01-15", "2026-06-01"],
            "reportDate": ["2025-12-31", "2026-03-31", "", ""],
            "primaryDocument": ["k2025.htm", "q1.htm", "f10.htm", "k8.htm"],
            "items": ["", "", "", "2.05"]
        } }
    }))?;
    fs::write(
        &sub_zip,
        build_deflate_zip(&[("CIK0000000001.json", &submissions_json)])?,
    )?;

    let facts_json = serde_json::to_vec(&serde_json::json!({
        "cik": 1, "entityName": "Example Utility Corp.",
        "facts": { "us-gaap": { "Revenues": { "units": { "USD": [{
            "start": "2025-01-01", "end": "2025-12-31", "val": 1250000000,
            "accn": "0000000001-26-000010", "fy": 2025, "fp": "FY", "form": "10-K", "filed": "2026-02-10"
        }] } } } }
    }))?;
    fs::write(
        &facts_zip,
        build_deflate_zip(&[("CIK0000000001.json", &facts_json)])?,
    )?;

    let sub_str = sub_zip
        .to_str()
        .ok_or_else(|| Error::Invalid("submissions path".into()))?;
    let facts_str = facts_zip
        .to_str()
        .ok_or_else(|| Error::Invalid("companyfacts path".into()))?;
    let ingest_out = run_screener(
        &store_root,
        &[
            "sec-bulk-ingest",
            "--as-of",
            AS_OF,
            "--submissions-zip",
            sub_str,
            "--companyfacts-zip",
            facts_str,
            "--captured-at",
            CAPTURED_AT,
        ],
    )?;
    let ingest_stdout = stdout_utf8(&ingest_out, "sec-bulk-ingest")?;
    assert!(ingest_stdout.contains("Submissions bulk ingest: 1 issuer(s), 4 filing(s)"));
    assert!(ingest_stdout.contains("CompanyFacts bulk ingest: 1 issuer(s), 1 fact(s)"));

    let db_path = store_root.join("sec_bulk.sqlite3");
    let bulk_store = SecBulkStore::open(&db_path)?;
    assert_eq!(bulk_store.issuer_count()?, 1);
    let issuer = bulk_store
        .issuer("0000000001")?
        .ok_or_else(|| Error::Invalid("missing ingested issuer".into()))?;
    assert_eq!(issuer.entity_name, "Example Utility Corp.");
    assert_eq!(issuer.sic.as_deref(), Some("4911"));
    assert_eq!(bulk_store.filings_for_cik("0000000001")?.len(), 4);
    let facts = bulk_store.facts_for_cik("0000000001", "Revenues")?;
    assert_eq!(facts.len(), 1);
    assert_eq!(facts.first().map(|f| f.val.as_str()), Some("1250000000"));
    assert!(bulk_store.watermark(BulkFeed::Submissions)?.is_some());
    assert!(bulk_store.watermark(BulkFeed::CompanyFacts)?.is_some());

    fs::write(
        &idx_path,
        concat!(
            "Description: Daily Index\n",
            "CIK|Company Name|Form Type|Date Filed|Filename\n",
            "--------------------------------------------------------------------------------\n",
            "9999999|Watermark Old Corp|10-K|20261201|edgar/data/9999999/old.txt\n",
            "1001|Alpha Annual Corp|10-K|20261204|edgar/data/1001/10k.txt\n",
            "1002|Beta Quarterly Corp|10-Q|20261204|edgar/data/1002/10q.txt\n",
            "1003|Gamma Current Corp|8-K|20261204|edgar/data/1003/8k.txt\n",
            "1004|Delta SpinCo|10-12B|20261204|edgar/data/1004/1012b.txt\n",
            "1005|Epsilon Insider|4|20261204|edgar/data/1005/form4.txt\n",
            "1006|Zeta Foreign 20F|20-F|20261204|edgar/data/1006/20f.txt\n",
            "1007|Eta Canadian 40F|40-F|20261204|edgar/data/1007/40f.txt\n"
        ),
    )?;
    let idx_str = idx_path
        .to_str()
        .ok_or_else(|| Error::Invalid("index path".into()))?;
    let delta_out = run_screener(
        &store_root,
        &[
            "sec-daily-delta",
            "--index-file",
            idx_str,
            "--index-date",
            AS_OF,
            "--since",
            "2026-12-01",
            "--as-of",
            AS_OF,
        ],
    )?;
    let delta: DailyDelta = serde_json::from_str(&stdout_utf8(&delta_out, "sec-daily-delta")?)?;
    assert_eq!(delta.index_date, AS_OF);
    assert_eq!(delta.total_rows, 8);
    for (cik, trigger) in [
        ("0000001001", DeltaTrigger::Annual),
        ("0000001002", DeltaTrigger::Quarterly),
        ("0000001003", DeltaTrigger::PossibleNonReliance8K),
        ("0000001004", DeltaTrigger::CorporateEventForm10),
        ("0000001006", DeltaTrigger::Annual),
        ("0000001007", DeltaTrigger::Annual),
    ] {
        assert_eq!(
            delta.affected_ciks.get(cik).map(|s| s.contains(&trigger)),
            Some(true)
        );
    }
    assert!(!delta.affected_ciks.contains_key("0009999999"));
    assert!(!delta.affected_ciks.contains_key("0000001005"));
    Ok(())
}

#[test]
fn area3_grouped_daily_prices_and_automatic_macro_defensive_lock() -> Result<()> {
    let temp = TempDir::new()?;
    let prices_dir = temp.path().join("grouped_daily");
    fs::create_dir_all(&prices_dir)?;
    fs::write(
        prices_dir.join("2025-11-28.csv"),
        "ticker,date,close,split_adjusted_close,volume,currency\nAAPL,2025-11-28,200.00,100.00,5000000,USD\n",
    )?;
    fs::write(
        prices_dir.join("2026-11-30.jsonl"),
        "{\"ticker\":\"AAPL\",\"date\":\"2026-11-30\",\"close\":\"110.00\",\"split_adjusted_close\":\"110.00\",\"volume\":4000000,\"currency\":\"USD\"}\n",
    )?;
    fs::write(
        prices_dir.join("2026-12-04.csv"),
        "ticker,date,close,split_adjusted_close,volume,currency\nAAPL,2026-12-04,115.50,115.50,4500000,USD\n",
    )?;

    let dates = vec![
        "2025-11-28".to_owned(),
        "2026-11-30".to_owned(),
        AS_OF.to_owned(),
    ];
    let tickers = BTreeSet::from(["AAPL".to_owned()]);
    let market_map = load_grouped_daily_prices(&prices_dir, &dates, &tickers, AS_OF, CAPTURED_AT)?;
    let aapl = market_map
        .get("AAPL")
        .ok_or_else(|| Error::Invalid("missing AAPL grouped-daily market data".into()))?;
    assert_eq!(aapl.price_date.as_deref(), Some(AS_OF));
    assert_eq!(aapl.price.amount(), Some(Decimal::new(11_550, 2)));
    let history = aapl
        .price_history
        .as_ref()
        .ok_or_else(|| Error::Invalid("missing AAPL PriceHistory".into()))?;
    assert!(history.complete);
    assert_eq!(
        history.raw_monthly.first().map(|m| m.close),
        Some(Decimal::new(20_000, 2))
    );
    assert_eq!(
        history.split_adjusted_monthly.first().map(|m| m.close),
        Some(Decimal::new(10_000, 2))
    );
    assert!(history.daily_endpoints.iter().any(|d| d.date == AS_OF));

    let batch_tickers: Vec<String> = (0_usize..6_000_usize)
        .map(|idx| format!("T{idx:04}"))
        .collect();
    let batch_plan = plan_alpaca_batches(&batch_tickers)?;
    assert_eq!(
        (batch_plan.total_tickers, batch_plan.batch_count),
        (6_000, 60)
    );
    assert!(batch_plan.batches.iter().all(|b| b.len() == 100));

    let mut gaps = Vec::new();
    let (shiller_cape, sp500_ey) = parse_shiller_bundle_csv(
        &raw_payload(
            Dataset::ShillerCape,
            "local:shiller_bundle.csv",
            b"date,price,earnings,cape\n2026-11-30,6000,210,34.50\n",
        )?,
        AS_OF,
        &mut gaps,
    )?;
    assert!(gaps.is_empty());

    let (policy, policy_bytes) = load_repo_policy()?;
    let policy_hash = sha256(&policy_bytes);
    let zero_hash = "0".repeat(64);
    let annuals = (2016_i32..=2025_i32)
        .map(|y| {
            build_annual(
                y,
                &AnnualParams::filler(1_100),
                &zero_hash,
                "synthetic:test",
            )
        })
        .collect::<Result<Vec<_>>>()?;

    let build_macro_snapshot = |ig_pct: Decimal| -> Snapshot {
        let mut macro_series = standard_macro_series(
            ig_pct,
            &zero_hash,
            &zero_hash,
            &zero_hash,
            &zero_hash,
            "synthetic:test",
        );
        macro_series.push(shiller_cape.clone());
        macro_series.push(sp500_ey.clone());
        // Include a STALE DGS3MO observation to prove it never blocks fallback to fresh DTB3.
        macro_series.push(MacroSeries {
            series_id: "DGS3MO".to_owned(),
            observations: vec![DatedObservation {
                date: "2026-01-02".to_owned(),
                value: obs(
                    Decimal::new(500, 2),
                    "percent",
                    &zero_hash,
                    "synthetic:test",
                    "2026-01-02",
                ),
            }],
        });
        Snapshot {
            schema_version: SCHEMA_VERSION,
            producer_version: "test".to_owned(),
            as_of: AS_OF.to_owned(),
            captured_at: CAPTURED_AT.to_owned(),
            mode: SnapshotMode::Fixture,
            policy_hash: policy_hash.clone(),
            financial_basis: None,
            derived_from_snapshot: None,
            universe: Universe {
                source: "synthetic:test".to_owned(),
                membership_complete: false,
                cross_check: "synthetic".to_owned(),
                etf_only: Vec::new(),
                feed_only: Vec::new(),
                sponsor_position_count: None,
                non_equity_positions: Vec::new(),
            },
            issuers: vec![Issuer {
                id: "cik:0000000001".to_owned(),
                cik: Some("0000000001".to_owned()),
                cik_provenance: None,
                name: "Macro Test Corp".to_owned(),
                sector: None,
                industry: Some("SIC 3571 Electronic Computers".to_owned()),
                annuals: annuals.clone(),
                sec_annuals: Vec::new(),
                filings: Vec::new(),
                filing_history_complete: None,
            }],
            securities: vec![Security {
                ticker: "MCR".to_owned(),
                issuer_id: "cik:0000000001".to_owned(),
                exchange: Some("NASDAQ".to_owned()),
                price: obs(
                    Decimal::from(10_i64),
                    "USD_per_share",
                    &zero_hash,
                    "synthetic:test",
                    AS_OF,
                ),
                price_date: Some(AS_OF.to_owned()),
                splits: Vec::new(),
                split_history_coverage: None,
                share_basis: None,
                share_basis_override: None,
                price_history: None,
            }],
            macro_series,
            payloads: Vec::new(),
            attempts: Vec::new(),
            gaps: Vec::new(),
        }
    };

    // High IG (5.25% + 1.50% = 6.75%), ZERO F4Context and ZERO OwnerInputs.
    let run_high = filter4::evaluate_weekly(
        &build_macro_snapshot(Decimal::new(525, 2)),
        "snap-macro-high",
        &policy,
        &policy_hash,
        &OwnerInputs::default(),
        None,
        None,
    )?;
    assert_eq!(run_high.market.defensive, Some(true));
    assert_eq!(
        run_high.market.tbill_series.as_deref(),
        Some(SERIES_TBILL_3M)
    );
    assert_eq!(run_high.market.cape_used, Some(Decimal::new(3450, 2)));
    assert_eq!(
        run_high.market.verified_sp500_earnings_yield,
        Some(Decimal::new(35, 3))
    );
    assert_eq!(run_high.market.fcf_yield_hurdle, Some(Decimal::new(675, 4)));

    // Lower IG (4.00% + 1.50% = 5.50% -> floored at 6.00%).
    let run_low = filter4::evaluate_weekly(
        &build_macro_snapshot(Decimal::new(400, 2)),
        "snap-macro-low",
        &policy,
        &policy_hash,
        &OwnerInputs::default(),
        None,
        None,
    )?;
    assert_eq!(run_low.market.defensive, Some(true));
    assert_eq!(
        run_low.market.tbill_series.as_deref(),
        Some(SERIES_TBILL_3M)
    );
    assert_eq!(run_low.market.fcf_yield_hurdle, Some(Decimal::new(6, 2)));
    Ok(())
}

#[test]
fn area4_partitioned_store_and_two_stage_funnel_end_to_end() -> Result<()> {
    let temp = TempDir::new()?;
    let (store_root, stage1_dir, stage2_dir) = (
        temp.path().join("store"),
        temp.path().join("stage1_out"),
        temp.path().join("stage2_out"),
    );

    let (policy, policy_bytes) = load_repo_policy()?;
    let policy_hash = sha256(&policy_bytes);
    let (mut draft_payloads, mut snap_payloads, mut attempts) =
        (Vec::new(), Vec::new(), Vec::new());

    drop(push_payload(
        &mut draft_payloads,
        &mut snap_payloads,
        &mut attempts,
        Dataset::Policy,
        None,
        "local:policy.toml",
        policy_bytes,
    )?);
    let ig_hash = push_payload(
        &mut draft_payloads,
        &mut snap_payloads,
        &mut attempts,
        Dataset::IgYield,
        Some(SERIES_IG_YIELD.to_owned()),
        "synthetic:macro",
        b"ig=5.0".to_vec(),
    )?;
    let dgs10_hash = push_payload(
        &mut draft_payloads,
        &mut snap_payloads,
        &mut attempts,
        Dataset::TreasuryYield,
        Some(SERIES_TREASURY_10Y.to_owned()),
        "synthetic:macro",
        b"dgs10=4.5".to_vec(),
    )?;
    let dtb3_hash = push_payload(
        &mut draft_payloads,
        &mut snap_payloads,
        &mut attempts,
        Dataset::TreasuryYield,
        Some(SERIES_TBILL_3M.to_owned()),
        "synthetic:macro",
        b"dtb3=4.25".to_vec(),
    )?;
    let cpi_hash = push_payload(
        &mut draft_payloads,
        &mut snap_payloads,
        &mut attempts,
        Dataset::Cpi,
        Some(SERIES_CPI.to_owned()),
        "synthetic:macro",
        b"cpi=300".to_vec(),
    )?;

    let (mut issuers, mut securities) = (Vec::new(), Vec::new());
    for idx in 1_u32..=90_u32 {
        let cik_num = 1_000_u32
            .checked_add(idx)
            .ok_or_else(|| Error::Limit("CIK overflow".into()))?;
        let cik = format!("{cik_num:010}");
        let issuer_id = format!("cik:{cik}");
        let ticker = format!("T{cik_num}");
        let cheap = idx <= 30;
        let income_hash = push_payload(
            &mut draft_payloads,
            &mut snap_payloads,
            &mut attempts,
            Dataset::Income,
            Some(issuer_id.clone()),
            "synthetic:income",
            format!("income:{issuer_id}").into_bytes(),
        )?;
        let price_hash = push_payload(
            &mut draft_payloads,
            &mut snap_payloads,
            &mut attempts,
            Dataset::Prices,
            Some(ticker.clone()),
            "synthetic:prices",
            format!("price:{ticker}").into_bytes(),
        )?;
        let mut params = AnnualParams::filler(1_100);
        if cheap {
            params.ocf = 250;
            params.buybacks = 30;
        }
        let annuals = (2016_i32..=2025_i32)
            .map(|y| build_annual(y, &params, &income_hash, "synthetic:income"))
            .collect::<Result<Vec<_>>>()?;
        let price = Decimal::from(if cheap { 10_i64 } else { 200_i64 });
        issuers.push(Issuer {
            id: issuer_id.clone(),
            cik: Some(cik),
            cik_provenance: None,
            name: format!("Funnel Issuer {idx}"),
            sector: None,
            industry: Some("SIC 3571 Electronic Computers".to_owned()),
            annuals,
            sec_annuals: Vec::new(),
            filings: Vec::new(),
            filing_history_complete: None,
        });
        securities.push(Security {
            ticker,
            issuer_id,
            exchange: Some("NASDAQ".to_owned()),
            price: obs(
                price,
                "USD_per_share",
                &price_hash,
                "synthetic:prices",
                AS_OF,
            ),
            price_date: Some(AS_OF.to_owned()),
            splits: Vec::new(),
            split_history_coverage: None,
            share_basis: None,
            share_basis_override: None,
            price_history: None,
        });
    }

    let snapshot = Snapshot {
        schema_version: SCHEMA_VERSION,
        producer_version: screener::ENGINE_VERSION.to_owned(),
        as_of: AS_OF.to_owned(),
        captured_at: CAPTURED_AT.to_owned(),
        mode: SnapshotMode::Fixture,
        policy_hash: policy_hash.clone(),
        financial_basis: None,
        derived_from_snapshot: None,
        universe: Universe {
            source: "synthetic:funnel_90".to_owned(),
            membership_complete: true,
            cross_check: "synthetic 90-issuer funnel".to_owned(),
            etf_only: Vec::new(),
            feed_only: Vec::new(),
            sponsor_position_count: None,
            non_equity_positions: Vec::new(),
        },
        issuers,
        securities,
        macro_series: standard_macro_series(
            Decimal::from(5_i64),
            &ig_hash,
            &dgs10_hash,
            &dtb3_hash,
            &cpi_hash,
            "synthetic:macro",
        ),
        payloads: snap_payloads,
        attempts,
        gaps: Vec::new(),
    };

    let snapshot_for_oracle = snapshot.clone();
    let mut store = Store::open(&store_root)?;
    let snapshot_id = store.publish(SnapshotDraft {
        snapshot,
        payloads: draft_payloads,
    })?;
    drop(store);

    let part_out = run_screener(
        &store_root,
        &["partition-snapshot", "--snapshot", &snapshot_id],
    )?;
    let partitioned_id = stdout_utf8(&part_out, "partition-snapshot")?
        .lines()
        .find_map(|line| line.strip_prefix("Partitioned snapshot: "))
        .ok_or_else(|| Error::Invalid("missing partitioned snapshot ID".into()))?
        .trim()
        .to_owned();

    let verify_all = stdout_utf8(
        &run_screener(
            &store_root,
            &["verify-partition", "--snapshot", &partitioned_id],
        )?,
        "verify-partition full",
    )?;
    assert!(verify_all.contains("merkle_root=") && verify_all.contains("90 issuer(s)"));

    let verify_one = stdout_utf8(
        &run_screener(
            &store_root,
            &[
                "verify-partition",
                "--snapshot",
                &partitioned_id,
                "--issuer",
                "cik:0000001001",
            ],
        )?,
        "verify-partition single issuer",
    )?;
    assert!(verify_one.contains("Verified issuer partition cik:0000001001"));

    let stage1_str = stage1_dir
        .to_str()
        .ok_or_else(|| Error::Invalid("stage1_dir".into()))?;
    let stage1_stdout = stdout_utf8(
        &run_screener(
            &store_root,
            &[
                "f4-stage1",
                "--snapshot",
                &partitioned_id,
                "--partitioned",
                "--output-dir",
                stage1_str,
            ],
        )?,
        "f4-stage1",
    )?;
    assert!(stage1_stdout.contains("30 survivor(s), 60 rejected (of 90 issuer(s))"));

    let (stage1_json, stage2_plan) = (
        stage1_dir.join("stage1.json"),
        stage1_dir.join("stage2-filing-plan.json"),
    );
    assert!(stage1_json.is_file() && stage2_plan.is_file());

    let stage1: Stage1FunnelResult = serde_json::from_slice(&fs::read(&stage1_json)?)?;
    assert_eq!(
        (
            stage1.telemetry.total_issuers,
            stage1.telemetry.survivor_count,
            stage1.telemetry.rejected_count
        ),
        (90, 30, 60)
    );
    let survivor_issuers: BTreeSet<String> = stage1
        .survivors
        .iter()
        .map(|s| s.issuer_id.clone())
        .collect();
    let survivor_tickers: BTreeSet<String> = stage1
        .survivors
        .iter()
        .flat_map(|s| s.tickers.iter().cloned())
        .collect();
    let rejected_tickers: BTreeSet<String> =
        stage1.rejections.iter().map(|r| r.ticker.clone()).collect();

    let filing_plan: Vec<Stage2FilingTarget> = serde_json::from_slice(&fs::read(&stage2_plan)?)?;
    assert_eq!(filing_plan.len(), 30);
    assert!(
        filing_plan
            .iter()
            .all(|t| survivor_issuers.contains(&t.issuer_id))
    );

    let stage1_json_str = stage1_json
        .to_str()
        .ok_or_else(|| Error::Invalid("stage1.json".into()))?;
    let stage2_str = stage2_dir
        .to_str()
        .ok_or_else(|| Error::Invalid("stage2_dir".into()))?;
    let stage2_stdout = stdout_utf8(
        &run_screener(
            &store_root,
            &[
                "f4-stage2",
                "--snapshot",
                &partitioned_id,
                "--stage1",
                stage1_json_str,
                "--partitioned",
                "--output-dir",
                stage2_str,
            ],
        )?,
        "f4-stage2",
    )?;
    assert!(stage2_stdout.contains("30 survivor security(ies)"));

    let (f4_path, review_path, report_path) = (
        stage2_dir.join("f4.json"),
        stage2_dir.join("review-items.json"),
        stage2_dir.join("report.md"),
    );
    assert!(f4_path.is_file() && review_path.is_file() && report_path.is_file());

    let f4_run: F4Run = serde_json::from_slice(&fs::read(&f4_path)?)?;
    assert_eq!(f4_run.securities.len(), 30);
    assert!(
        f4_run
            .securities
            .iter()
            .all(|s| survivor_tickers.contains(&s.ticker) && !rejected_tickers.contains(&s.ticker))
    );
    let full_oracle = filter4::evaluate_weekly(
        &snapshot_for_oracle,
        &partitioned_id,
        &policy,
        &policy_hash,
        &OwnerInputs::default(),
        None,
        None,
    )?;
    for survivor in &f4_run.securities {
        let expected = full_oracle
            .securities
            .iter()
            .find(|s| s.ticker == survivor.ticker)
            .ok_or_else(|| Error::Invalid(format!("missing oracle row for {}", survivor.ticker)))?;
        assert_eq!(survivor.status, expected.status);
        assert_eq!(survivor.ranking, expected.ranking);
        assert_eq!(survivor.metrics, expected.metrics);
        assert_eq!(survivor.valuation, expected.valuation);
        assert_eq!(survivor.gates, expected.gates);
    }
    let review_items: Vec<ReviewItem> = serde_json::from_slice(&fs::read(&review_path)?)?;
    assert!(!review_items.is_empty());
    assert!(
        review_items
            .iter()
            .all(|i| survivor_tickers.contains(&i.ticker))
    );
    assert!(!fs::read_to_string(&report_path)?.trim().is_empty());
    Ok(())
}

#[test]
fn area5_filter4_determinism_wired_into_evaluate_weekly() -> Result<()> {
    let (policy, policy_bytes) = load_repo_policy()?;
    let policy_hash = sha256(&policy_bytes);
    let zero_hash = "0".repeat(64);

    let util_id = "cik:0000009001".to_owned();
    let util_annuals = (2016_i32..=2025_i32)
        .map(|year| {
            let params = if year < 2025 {
                AnnualParams {
                    ocf: 19_000_000,
                    net_income: 14_000_000,
                    revenue: 100_000_000,
                    ebit: 20_000_000,
                    capex: -5_000_000,
                    depreciation: 4_000_000,
                    buybacks: 3_000_000,
                    dividends: 5_000_000,
                    goodwill: 5_000_000,
                    intangibles: 5_000_000,
                    total_assets: 110_000_000,
                    shares: 10_000_000,
                    scale: 100_000,
                }
            } else {
                AnnualParams {
                    ocf: 30_000_000,
                    net_income: 4_000_000,
                    revenue: 105_000_000,
                    ebit: 5_250_000,
                    capex: -20_000_000,
                    depreciation: 4_000_000,
                    buybacks: 6_000_000,
                    dividends: 2_000_000,
                    goodwill: 5_000_000,
                    intangibles: 5_000_000,
                    total_assets: 110_000_000,
                    shares: 10_000_000,
                    scale: 100_000,
                }
            };
            build_annual(year, &params, &zero_hash, "synthetic:test")
        })
        .collect::<Result<Vec<_>>>()?;

    let mut issuers = vec![Issuer {
        id: util_id.clone(),
        cik: Some("0000009001".to_owned()),
        cik_provenance: None,
        name: "Area5 Electric Services Corp.".to_owned(),
        sector: Some("Utilities".to_owned()),
        industry: Some("SIC 4911 Electric Services".to_owned()),
        annuals: util_annuals,
        sec_annuals: Vec::new(),
        filings: vec![
            FilingEvidence {
                form: "10-12B".to_owned(),
                accession: "0000009001-26-000001".to_owned(),
                filing_date: "2026-02-01".to_owned(),
                report_date: None,
                primary_document: "f10.htm".to_owned(),
                items: None,
                amended_annual: false,
                non_reliance: false,
            },
            FilingEvidence {
                form: "8-K".to_owned(),
                accession: "0000009001-26-000002".to_owned(),
                filing_date: "2026-10-01".to_owned(),
                report_date: None,
                primary_document: "k8_205.htm".to_owned(),
                items: Some("2.05".to_owned()),
                amended_annual: false,
                non_reliance: false,
            },
        ],
        filing_history_complete: None,
    }];
    let mut securities = vec![Security {
        ticker: "UTIL".to_owned(),
        issuer_id: util_id,
        exchange: Some("NYSE".to_owned()),
        price: obs(
            Decimal::from(9_i64),
            "USD_per_share",
            &zero_hash,
            "synthetic:test",
            AS_OF,
        ),
        price_date: Some(AS_OF.to_owned()),
        splits: Vec::new(),
        split_history_coverage: None,
        share_basis: None,
        share_basis_override: None,
        price_history: None,
    }];

    for index in 0_i64..39_i64 {
        let issuer_id = format!("test:F{index:02}");
        let ticker = format!("F{index:02}");
        let annuals = (2016_i32..=2025_i32)
            .map(|year| {
                let offset = i64::from(year)
                    .saturating_sub(2016)
                    .saturating_mul(10)
                    .saturating_add(index);
                build_annual(
                    year,
                    &AnnualParams::filler(1_000_i64.saturating_add(offset)),
                    &zero_hash,
                    "synthetic:test",
                )
            })
            .collect::<Result<Vec<_>>>()?;
        issuers.push(Issuer {
            id: issuer_id.clone(),
            cik: None,
            cik_provenance: None,
            name: format!("Filler {index:02} Corp"),
            sector: None,
            industry: Some("SIC 3571 Electronic Computers".to_owned()),
            annuals,
            sec_annuals: Vec::new(),
            filings: Vec::new(),
            filing_history_complete: None,
        });
        securities.push(Security {
            ticker,
            issuer_id,
            exchange: Some("NASDAQ".to_owned()),
            price: obs(
                Decimal::from(40_i64.saturating_add(index)),
                "USD_per_share",
                &zero_hash,
                "synthetic:test",
                AS_OF,
            ),
            price_date: Some(AS_OF.to_owned()),
            splits: Vec::new(),
            split_history_coverage: None,
            share_basis: None,
            share_basis_override: None,
            price_history: None,
        });
    }
    issuers.sort_by(|a, b| a.id.cmp(&b.id));
    securities.sort_by(|a, b| a.ticker.cmp(&b.ticker));

    let snapshot = Snapshot {
        schema_version: SCHEMA_VERSION,
        producer_version: "test".to_owned(),
        as_of: AS_OF.to_owned(),
        captured_at: CAPTURED_AT.to_owned(),
        mode: SnapshotMode::Fixture,
        policy_hash: policy_hash.clone(),
        financial_basis: None,
        derived_from_snapshot: None,
        universe: Universe {
            source: "synthetic:area5".to_owned(),
            membership_complete: true,
            cross_check: "synthetic".to_owned(),
            etf_only: Vec::new(),
            feed_only: Vec::new(),
            sponsor_position_count: None,
            non_equity_positions: Vec::new(),
        },
        issuers,
        securities,
        macro_series: standard_macro_series(
            Decimal::from(5_i64),
            &zero_hash,
            &zero_hash,
            &zero_hash,
            &zero_hash,
            "synthetic:test",
        ),
        payloads: Vec::new(),
        attempts: Vec::new(),
        gaps: Vec::new(),
    };

    let context = F4Context {
        snapshot_id: "snap-area5".to_owned(),
        policy_hash: policy_hash.clone(),
        reviewer: "Area 5 Integration Test".to_owned(),
        market: VerifiedMarket::default(),
        securities: BTreeMap::from([(
            "UTIL".to_owned(),
            VerifiedSecurity {
                certainty: Some(Verified {
                    value: CertaintyTier::A,
                    reference: "synthetic working paper".to_owned(),
                }),
                valuation: Some(Verified {
                    value: ValuationReview::default(),
                    reference: "synthetic working paper".to_owned(),
                }),
                risk: Some(Verified {
                    value: RiskReview {
                        maximum_price_to_value: Decimal::new(66, 2),
                        preserve_margin_under_shock: false,
                    },
                    reference: "synthetic working paper".to_owned(),
                }),
                ..VerifiedSecurity::default()
            },
        )]),
    };

    let run = filter4::evaluate_weekly(
        &snapshot,
        "snap-area5",
        &policy,
        &policy_hash,
        &OwnerInputs::default(),
        Some(&context),
        None,
    )?;

    let util = run
        .securities
        .iter()
        .find(|s| s.ticker == "UTIL")
        .ok_or_else(|| Error::Invalid("UTIL result missing".into()))?;

    assert_eq!(util.market_cap_tier, Some(MarketCapTier::Micro));
    assert_eq!(util.exchange.as_deref(), Some("NYSE"));
    let est_capex = util
        .valuation
        .estimated_maintenance_capex
        .ok_or_else(|| Error::Invalid("estimated_maintenance_capex missing".into()))?;
    let capex_diff = est_capex
        .checked_sub(Decimal::from(8_200_000_i64))
        .ok_or_else(|| Error::Limit("maintenance capex diff overflow".into()))?
        .abs();
    assert!(
        capex_diff <= Decimal::new(1, 15),
        "estimated_maintenance_capex={est_capex} expected=8200000"
    );
    assert!(
        run.review_items
            .iter()
            .any(|item| item.ticker == "UTIL" && item.code == "maintenance_capex_divergence"),
        "expected maintenance_capex_divergence review item; got {:?}",
        run.review_items
    );
    assert_eq!(util.valuation.stress_test_25pct, Some(true));
    assert!(util.anchors.pb_ranking_enabled);
    assert_eq!(
        util.anchors.pe_times_pb_exemption.as_deref(),
        Some("heavy buybacks (>50% of FCF) distort book equity")
    );
    assert!(util.mispricing_tags.contains(&MispricingCause::Complexity));
    assert!(util.mispricing_tags.contains(&MispricingCause::Neglect));
    assert!(
        util.mispricing_tags
            .contains(&MispricingCause::TemporaryEarningsDepression)
    );
    assert_eq!(util.status, F4Status::ReviewRequired);
    Ok(())
}

#[test]
fn area4_partitioned_store_rejects_tampered_sqlite_leaf_and_cas_object() -> Result<()> {
    let temp = TempDir::new()?;
    let part_root = temp.path().join("partitioned");
    let (_, policy_bytes) = load_repo_policy()?;
    let policy_hash = sha256(&policy_bytes);
    let zero_hash = "0".repeat(64);
    let issuer_id = "cik:0000002001".to_owned();
    let annuals = (2016_i32..=2025_i32)
        .map(|y| {
            build_annual(
                y,
                &AnnualParams::filler(1_100),
                &zero_hash,
                "synthetic:test",
            )
        })
        .collect::<Result<Vec<_>>>()?;
    let snapshot = Snapshot {
        schema_version: SCHEMA_VERSION,
        producer_version: screener::ENGINE_VERSION.to_owned(),
        as_of: AS_OF.to_owned(),
        captured_at: CAPTURED_AT.to_owned(),
        mode: SnapshotMode::Fixture,
        policy_hash,
        financial_basis: None,
        derived_from_snapshot: None,
        universe: Universe {
            source: "synthetic:tamper".to_owned(),
            membership_complete: true,
            cross_check: "synthetic".to_owned(),
            etf_only: Vec::new(),
            feed_only: Vec::new(),
            sponsor_position_count: None,
            non_equity_positions: Vec::new(),
        },
        issuers: vec![Issuer {
            id: issuer_id.clone(),
            cik: Some("0000002001".to_owned()),
            cik_provenance: None,
            name: "Tamper Test Corp.".to_owned(),
            sector: None,
            industry: Some("SIC 3571 Electronic Computers".to_owned()),
            annuals,
            sec_annuals: Vec::new(),
            filings: Vec::new(),
            filing_history_complete: None,
        }],
        securities: vec![Security {
            ticker: "TMPR".to_owned(),
            issuer_id: issuer_id.clone(),
            exchange: Some("NASDAQ".to_owned()),
            price: obs(
                Decimal::from(10_i64),
                "USD_per_share",
                &zero_hash,
                "synthetic:test",
                AS_OF,
            ),
            price_date: Some(AS_OF.to_owned()),
            splits: Vec::new(),
            split_history_coverage: None,
            share_basis: None,
            share_basis_override: None,
            price_history: None,
        }],
        macro_series: standard_macro_series(
            Decimal::from(5_i64),
            &zero_hash,
            &zero_hash,
            &zero_hash,
            &zero_hash,
            "synthetic:test",
        ),
        payloads: Vec::new(),
        attempts: Vec::new(),
        gaps: Vec::new(),
    };

    let mut pstore = PartitionedStore::open(&part_root)?;
    let snapshot_id = pstore.publish_snapshot(&snapshot)?;
    let manifest = pstore.load_manifest(&snapshot_id)?;
    let leaf = manifest
        .leaves
        .first()
        .ok_or_else(|| Error::Invalid("missing manifest leaf".into()))?;
    let original_issuer_hash = leaf.issuer_hash.clone();
    let subset = BTreeSet::from([issuer_id.clone()]);

    // 1. Tamper with SQLite leaf row: both load_issuer_bundle and materialize_subset must reject.
    let db = rusqlite::Connection::open(part_root.join("partitioned.sqlite3"))?;
    let forged_hash = "f".repeat(64);
    db.execute(
        "UPDATE snapshot_issuer_partitions SET issuer_hash = ?1 WHERE snapshot_id = ?2 AND issuer_id = ?3",
        rusqlite::params![&forged_hash, &snapshot_id, &issuer_id],
    )?;
    assert!(matches!(
        pstore.load_issuer_bundle(&snapshot_id, &issuer_id),
        Err(Error::Integrity(_))
    ));
    assert!(matches!(
        pstore.materialize_subset(&snapshot_id, &subset),
        Err(Error::Integrity(_))
    ));

    // Restore SQLite leaf row so we can test CAS file tampering independently.
    db.execute(
        "UPDATE snapshot_issuer_partitions SET issuer_hash = ?1 WHERE snapshot_id = ?2 AND issuer_id = ?3",
        rusqlite::params![&original_issuer_hash, &snapshot_id, &issuer_id],
    )?;
    assert!(pstore.load_issuer_bundle(&snapshot_id, &issuer_id).is_ok());

    // 2. Tamper with CAS issuer object bytes: both load_issuer_bundle and materialize_subset must reject.
    let cas_path = part_root.join("issuers").join(&original_issuer_hash);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&cas_path, fs::Permissions::from_mode(0o600))?;
    }
    fs::write(&cas_path, br#"{"tampered":true}"#)?;
    assert!(matches!(
        pstore.load_issuer_bundle(&snapshot_id, &issuer_id),
        Err(Error::Integrity(_))
    ));
    assert!(matches!(
        pstore.materialize_subset(&snapshot_id, &subset),
        Err(Error::Integrity(_))
    ));
    Ok(())
}
