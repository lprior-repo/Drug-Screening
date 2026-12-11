use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::{error::Error, fs, path::Path, process::Command};
use tempfile::TempDir;

fn cli(store: &Path, args: &[&str]) -> Result<String, Box<dyn Error>> {
    let output = Command::new(env!("CARGO_BIN_EXE_screener"))
        .arg("--store")
        .arg(store)
        .args(args)
        .env_remove("FMP_API_KEY")
        .env_remove("FRED_API_KEY")
        .env_remove("SEC_USER_AGENT")
        .env("HTTP_PROXY", "http://127.0.0.1:9")
        .env("HTTPS_PROXY", "http://127.0.0.1:9")
        .env("ALL_PROXY", "http://127.0.0.1:9")
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
fn operator_reported_ffo_has_verifiable_provenance_and_sector_value() -> Result<(), Box<dyn Error>>
{
    let dir = TempDir::new()?;
    let store = dir.path().join("store");
    let input = dir.path().join("facts.json");
    let pol = dir.path().join("policy.toml");
    let ffo_by_year: [(i32, i64); 11] = [
        (2015, 14_000_000),
        (2016, 18_500_000),
        (2017, 16_000_000),
        (2018, 22_500_000),
        (2019, 19_000_000),
        (2020, 15_500_000),
        (2021, 24_000_000),
        (2022, 21_500_000),
        (2023, 26_000_000),
        (2024, 23_000_000),
        (2025, 28_500_000),
    ];
    let facts: Vec<_> = ffo_by_year
        .iter()
        .map(|(year, amount)| {
            json!({
                "field": "fundsFromOperations",
                "currency": "USD",
                "period_end": format!("{year}-12-31"),
                "amount": amount.to_string(),
                "report_url": "https://example.invalid/synthetic-ffo",
                "location": "invented reconciliation table, row 12",
                "quote": format!("Synthetic funds from operations (USD) {amount}")
            })
        })
        .collect();
    fs::write(
        &input,
        serde_json::to_vec(&json!({"issuer_id":"cik:0000000002","facts":facts}))?,
    )?;
    let raw = fs::read_to_string("policy.toml")?;
    fs::write(
        &pol,
        format!("{raw}\n\"cik:0000000002\" = \"equity_reit\"\n"),
    )?;
    let refresh = cli(
        &store,
        &[
            "refresh",
            "--fixture",
            "fixtures/synthetic",
            "--as-of",
            "2026-12-03",
            "--captured-at",
            "2026-12-03T00:00:00Z",
            "--reported-facts",
            input.to_str().ok_or("path")?,
            "--policy",
            pol.to_str().ok_or("path")?,
        ],
    )?;
    let snap = refresh
        .split_whitespace()
        .nth(1)
        .ok_or("missing snapshot receipt")?;
    let verified = screener::store::Store::open_read_only(&store)?.verify(snap)?;
    let raw = verified
        .payloads
        .iter()
        .find(|p| p.source == "local:reported-facts")
        .ok_or("missing supplement")?;
    assert_eq!(raw.hash, screener::model::sha256(&fs::read(input)?));
    let run = cli(&store, &["run", "--snapshot", snap])?;
    let id = run.split_whitespace().nth(1).ok_or("missing run id")?;
    let out = dir.path().join("output.json");
    cli(
        &store,
        &[
            "export",
            "--run",
            id,
            "--output",
            out.to_str().ok_or("path")?,
        ],
    )?;
    let result: Value = serde_json::from_slice(&fs::read(out)?)?;
    let company = result["companies"]
        .as_array()
        .ok_or("no results")?
        .iter()
        .find(|x| x["ticker"] == "FULL")
        .ok_or("issuer missing")?;
    assert_eq!(company["metrics"]["simple_sector_value"], true);
    let price = company["metrics"]["sector_value"]["value"]
        .as_str()
        .ok_or("missing FFO value")?;
    let actual = Decimal::from_str_exact(price)?;
    let policy = screener::policy::load(&pol)?.0;
    let series = verified
        .macro_series
        .iter()
        .find(|series| series.series_id == policy.data.cpi_series)
        .ok_or("missing CPI series")?;
    let current_end = series
        .observations
        .iter()
        .rposition(|item| item.date.as_str() <= "2026-12-03")
        .ok_or("missing current CPI endpoint")?;
    let current = trailing_mean(&series.observations, current_end)?;
    let first_year = 2025_i32
        .checked_sub(i32::try_from(policy.data.target_annual_years).map_err(|_| "target years")?)
        .ok_or("FFO start year underflow")?
        .checked_add(1)
        .ok_or("FFO start year")?;
    let mut real_ffo_sum = Decimal::ZERO;
    for (year, nominal) in ffo_by_year {
        if year < first_year || year > 2025 {
            continue;
        }
        let prefix = format!("{year:04}-12-");
        let end = series
            .observations
            .iter()
            .rposition(|item| item.date.starts_with(&prefix))
            .ok_or("missing fiscal December CPI endpoint")?;
        let factor = current
            .checked_div(trailing_mean(&series.observations, end)?)
            .ok_or("CPI factor")?;
        let real_ffo = Decimal::from(nominal)
            .checked_mul(factor)
            .ok_or("real FFO")?;
        real_ffo_sum = real_ffo_sum.checked_add(real_ffo).ok_or("real FFO sum")?;
    }
    let normalized_ffo = real_ffo_sum
        .checked_div(Decimal::from(policy.data.target_annual_years))
        .ok_or("normalized FFO")?;
    let maintained_ffo = normalized_ffo
        .checked_mul(
            Decimal::ONE
                .checked_sub(policy.valuation.reit_maintenance_allowance)
                .ok_or("maintenance factor")?,
        )
        .ok_or("maintained FFO")?;
    let equity_value = maintained_ffo
        .checked_div(policy.valuation.sector_discount_rate)
        .ok_or("REIT equity value")?;
    let expected = equity_value
        .checked_div(Decimal::from(10_000_000))
        .ok_or("expected sector value per share")?;
    assert!(
        actual
            .checked_sub(expected)
            .ok_or("sector value difference")?
            .abs()
            <= Decimal::new(1, 25)
    );
    Ok(())
}

fn trailing_mean(
    observations: &[screener::model::DatedObservation],
    end: usize,
) -> Result<Decimal, Box<dyn Error>> {
    let start = end.checked_sub(11).ok_or("CPI history is too short")?;
    let window = observations.get(start..=end).ok_or("CPI window missing")?;
    let total = window
        .iter()
        .try_fold(Decimal::ZERO, |sum, item| {
            item.value.amount().and_then(|value| sum.checked_add(value))
        })
        .ok_or("CPI window value missing or overflowed")?;
    Ok(total.checked_div(Decimal::from(12)).ok_or("CPI mean")?)
}
