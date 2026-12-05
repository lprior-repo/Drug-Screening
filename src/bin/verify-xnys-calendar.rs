use sha2::{Digest, Sha256};
use std::{env, fs, process::ExitCode};
use time::Date;

const EXPECTED_SHA256: &str = "f1bbab29eae7342dc8502d320a8f3d7a8e7567d33b4828ab348fecf64f886945";
const EXPECTED_ROWS: usize = 11_577;
const HISTORICAL_CLOSURES: &[&str] = &[
    "1994-04-27", // Richard Nixon funeral
    "2001-09-11",
    "2001-09-12",
    "2001-09-13",
    "2001-09-14",
    "2004-06-11", // Ronald Reagan funeral
    "2007-01-02", // Gerald Ford funeral
    "2012-10-29", // Hurricane Sandy
    "2012-10-30",
    "2018-12-05", // George H. W. Bush funeral
    "2025-01-09", // Jimmy Carter funeral
];

fn main() -> ExitCode {
    let path = env::args()
        .nth(1)
        .unwrap_or_else(|| "data-sources/xnys-sessions.txt".to_owned());
    match verify(&path) {
        Ok(()) => {
            println!("verified {path}: {EXPECTED_ROWS} XNYS sessions, SHA-256 {EXPECTED_SHA256}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("calendar verification failed: {message}");
            ExitCode::FAILURE
        }
    }
}

fn verify(path: &str) -> Result<(), String> {
    let bytes = fs::read(path).map_err(|error| format!("cannot read {path}: {error}"))?;
    let digest = format!("{:x}", Sha256::digest(&bytes));
    if digest != EXPECTED_SHA256 {
        return Err(format!(
            "SHA-256 {digest} does not match pinned {EXPECTED_SHA256}"
        ));
    }
    let text = std::str::from_utf8(&bytes).map_err(|error| format!("not UTF-8: {error}"))?;
    if !text.ends_with('\n') {
        return Err("missing final newline".into());
    }
    let dates: Vec<&str> = text.lines().collect();
    if dates.len() != EXPECTED_ROWS {
        return Err(format!(
            "expected {EXPECTED_ROWS} rows, got {}",
            dates.len()
        ));
    }
    let date_format = time::format_description::parse_borrowed::<2>("[year]-[month]-[day]")
        .map_err(|error| format!("invalid verifier date format: {error}"))?;
    let mut previous = None;
    for date in &dates {
        Date::parse(date, &date_format)
            .map_err(|error| format!("invalid ISO date {date}: {error}"))?;
        if previous.is_some_and(|prior| prior >= *date) {
            return Err(format!("dates are not strictly increasing at {date}"));
        }
        previous = Some(*date);
    }
    if dates.first() != Some(&"1990-01-02") || dates.last() != Some(&"2035-12-31") {
        return Err("unexpected first or last session date".into());
    }
    if let Some(open_date) = HISTORICAL_CLOSURES
        .iter()
        .find(|closure| dates.binary_search(closure).is_ok())
    {
        return Err(format!(
            "known full-day closure appears as a session: {open_date}"
        ));
    }
    Ok(())
}
