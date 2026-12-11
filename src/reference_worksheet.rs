//! Import a privately reviewed CSV worksheet into the qualification reference schema.
//!
//! The converter deliberately requires all human-review fields and all sixty
//! amount checks before it creates any output file. Existing destinations are
//! never replaced.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::Path,
};

use csv::{ReaderBuilder, StringRecord, Trim};
use rust_decimal::Decimal;

use crate::{
    error::{Error, Result},
    model::{validate_date, validate_hash},
    qualification::{ReferenceAttestation, ReferenceCheck, ReferenceSet, validate_reference_set},
};

const MAX_WORKSHEET_BYTES: u64 = 2 * 1024 * 1024;
const ROLES: [&str; 10] = [
    "bank",
    "insurer",
    "equity_reit",
    "cyclical",
    "recent_spinoff",
    "serial_acquirer",
    "negative_equity",
    "dual_class",
    "non_calendar_fiscal_year",
    "plain_industrial",
];
const FIELDS: [(&str, &str); 6] = [
    ("revenue", "revenue_unit"),
    ("operatingIncome", "operatingIncome_unit"),
    ("netIncome", "netIncome_unit"),
    ("weightedAverageShsOutDil", "weightedAverageShsOutDil_unit"),
    ("totalDebt", "totalDebt_unit"),
    ("cashAndCashEquivalents", "cashAndCashEquivalents_unit"),
];
const REQUIRED_COLUMNS: [&str; 31] = [
    "role",
    "ticker",
    "issuer_id",
    "accession",
    "source_url",
    "source_payload_hash",
    "period_end",
    "attested_by",
    "role_decision",
    "role_confirmed_by",
    "role_evidence_reviewed_locator",
    "field_evidence_locator",
    "reviewed_on",
    "comparison_snapshot_id",
    "comparison_accession",
    "comparison_period_end",
    "comparison_payload_hash",
    "comparison_binding_verified_by",
    "comparison_binding_verified_on",
    "revenue_expected",
    "revenue_unit",
    "operatingIncome_expected",
    "operatingIncome_unit",
    "netIncome_expected",
    "netIncome_unit",
    "weightedAverageShsOutDil_expected",
    "weightedAverageShsOutDil_unit",
    "totalDebt_expected",
    "totalDebt_unit",
    "cashAndCashEquivalents_expected",
    "cashAndCashEquivalents_unit",
];

/// Convert a worksheet reader into the exact `ReferenceSet` accepted by `qualify`.
pub fn parse_worksheet<R: Read>(input: R) -> Result<(ReferenceSet, String)> {
    let mut reader = ReaderBuilder::new().trim(Trim::All).from_reader(input);
    let headers = reader.headers()?.clone();
    let columns = column_indices(&headers)?;
    let mut rows = Vec::new();
    for record in reader.records() {
        let record = record?;
        if record.iter().all(str::is_empty) {
            continue;
        }
        rows.push(record);
    }
    if rows.len() != ROLES.len() {
        return Err(Error::Invalid(
            "worksheet must have exactly ten candidate rows".into(),
        ));
    }

    let mut roles = BTreeSet::new();
    let mut tickers = BTreeSet::new();
    let mut issuer_ids = BTreeSet::new();
    let mut comparison_ids = BTreeSet::new();
    let mut entries = Vec::with_capacity(ROLES.len());
    for row in &rows {
        let role = value(row, &columns, "role")?;
        if !ROLES.contains(&role) || !roles.insert(role.to_string()) {
            return Err(Error::Invalid(
                "worksheet must contain each required role exactly once".into(),
            ));
        }
        let ticker = value(row, &columns, "ticker")?;
        let issuer_id = value(row, &columns, "issuer_id")?;
        if ticker.is_empty()
            || issuer_id.is_empty()
            || !tickers.insert(ticker.to_string())
            || !issuer_ids.insert(issuer_id.to_string())
        {
            return Err(Error::Invalid(
                "worksheet tickers and issuers must be nonempty and unique".into(),
            ));
        }

        let accession = value(row, &columns, "accession")?;
        let source_url = value(row, &columns, "source_url")?;
        let source_payload_hash = value(row, &columns, "source_payload_hash")?;
        let period_end = value(row, &columns, "period_end")?;
        let attested_by = value(row, &columns, "attested_by")?;
        let role_decision = value(row, &columns, "role_decision")?;
        let comparison_snapshot_id = value(row, &columns, "comparison_snapshot_id")?;
        let comparison_accession = value(row, &columns, "comparison_accession")?;
        let comparison_period_end = value(row, &columns, "comparison_period_end")?;
        let comparison_payload_hash = value(row, &columns, "comparison_payload_hash")?;
        if role_decision != "confirmed" {
            return Err(row_error(ticker, "role_decision must be confirmed"));
        }
        for name in [
            "role_confirmed_by",
            "role_evidence_reviewed_locator",
            "field_evidence_locator",
            "reviewed_on",
            "comparison_binding_verified_by",
            "comparison_binding_verified_on",
        ] {
            if value(row, &columns, name)?.is_empty() {
                return Err(row_error(ticker, &format!("{name} is required")));
            }
        }
        if accession.is_empty()
            || source_url.is_empty()
            || source_payload_hash.is_empty()
            || period_end.is_empty()
            || attested_by.is_empty()
            || comparison_snapshot_id.is_empty()
            || comparison_accession.is_empty()
            || comparison_period_end.is_empty()
            || comparison_payload_hash.is_empty()
        {
            return Err(row_error(
                ticker,
                "filing and comparison bindings are required",
            ));
        }
        if comparison_accession != accession || comparison_period_end != period_end {
            return Err(row_error(
                ticker,
                "comparison filing identity changed; start a new review",
            ));
        }
        validate_hash(source_payload_hash)
            .map_err(|_| row_error(ticker, "invalid original source payload hash"))?;
        validate_hash(comparison_payload_hash)
            .map_err(|_| row_error(ticker, "invalid comparison payload hash"))?;
        validate_hash(comparison_snapshot_id)
            .map_err(|_| row_error(ticker, "invalid comparison snapshot ID"))?;
        validate_date(period_end).map_err(|_| row_error(ticker, "invalid filing period"))?;
        validate_date(comparison_period_end)
            .map_err(|_| row_error(ticker, "invalid comparison period"))?;
        validate_date(value(row, &columns, "reviewed_on")?)
            .map_err(|_| row_error(ticker, "invalid reviewed_on date"))?;
        validate_date(value(row, &columns, "comparison_binding_verified_on")?)
            .map_err(|_| row_error(ticker, "invalid comparison_binding_verified_on date"))?;
        comparison_ids.insert(comparison_snapshot_id.to_string());

        let mut checks = Vec::with_capacity(FIELDS.len());
        for (field, unit_column) in FIELDS {
            let amount_column = format!("{field}_expected");
            let amount = value(row, &columns, &amount_column)?;
            let unit = value(row, &columns, unit_column)?;
            if amount.is_empty() {
                return Err(row_error(ticker, &format!("{amount_column} is required")));
            }
            let expected_unit = if field == "weightedAverageShsOutDil" {
                "shares"
            } else {
                "USD"
            };
            if unit != expected_unit {
                return Err(row_error(ticker, &format!("invalid unit for {field}")));
            }
            if !is_plain_decimal(amount) {
                return Err(row_error(
                    ticker,
                    &format!("{field} must be a plain decimal string"),
                ));
            }
            let expected = Decimal::from_str_exact(amount)
                .map_err(|_| row_error(ticker, &format!("invalid decimal for {field}")))?;
            checks.push(ReferenceCheck {
                field: field.into(),
                expected,
                unit: unit.into(),
            });
        }
        entries.push(ReferenceAttestation {
            role: role.into(),
            ticker: ticker.into(),
            issuer_id: issuer_id.into(),
            accession: accession.into(),
            source_url: source_url.into(),
            // The verifier compares the signed values with the independently
            // checked comparison snapshot, not the original frozen payload.
            source_payload_hash: comparison_payload_hash.into(),
            period_end: period_end.into(),
            attested_by: attested_by.into(),
            checks,
        });
    }
    if roles.len() != ROLES.len() {
        return Err(Error::Invalid(
            "worksheet must contain each required role exactly once".into(),
        ));
    }
    if comparison_ids.len() != 1 {
        return Err(Error::Invalid(
            "all rows must bind to one comparison snapshot ID".into(),
        ));
    }
    let comparison_id = comparison_ids
        .into_iter()
        .next()
        .ok_or_else(|| Error::Invalid("comparison snapshot ID is required".into()))?;
    let reference_set = ReferenceSet {
        version: 1,
        entries,
    };
    validate_reference_set(&reference_set)?;
    Ok((reference_set, comparison_id))
}

/// Validate a completed worksheet, then create a private JSON file without overwriting.
pub fn convert_file(source: &Path, destination: &Path) -> Result<String> {
    let mut bytes = Vec::new();
    File::open(source)?
        .take(MAX_WORKSHEET_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).map_err(|_| Error::Limit("worksheet byte length".into()))?
        > MAX_WORKSHEET_BYTES
    {
        return Err(Error::Limit("worksheet exceeds 2 MiB".into()));
    }
    let (reference_set, comparison_id) = parse_worksheet(bytes.as_slice())?;
    let mut output_bytes = serde_json::to_vec_pretty(&reference_set)?;
    output_bytes.push(b'\n');

    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut output = options.open(destination)?;
    if let Err(error) = output
        .write_all(&output_bytes)
        .and_then(|()| output.sync_all())
    {
        drop(output);
        if let Err(cleanup_error) = fs::remove_file(destination) {
            return Err(Error::Invalid(format!(
                "could not finish reference JSON ({error}) or remove partial output ({cleanup_error})"
            )));
        }
        return Err(Error::Io(error));
    }
    Ok(comparison_id)
}

fn column_indices(headers: &StringRecord) -> Result<BTreeMap<String, usize>> {
    let mut columns = BTreeMap::new();
    for (index, header) in headers.iter().enumerate() {
        if columns.insert(header.to_string(), index).is_some() {
            return Err(Error::Invalid(format!(
                "duplicate worksheet column: {header}"
            )));
        }
    }
    for required in REQUIRED_COLUMNS {
        if !columns.contains_key(required) {
            return Err(Error::Invalid(format!(
                "worksheet is missing required column: {required}"
            )));
        }
    }
    Ok(columns)
}

fn value<'a>(
    row: &'a StringRecord,
    columns: &BTreeMap<String, usize>,
    name: &str,
) -> Result<&'a str> {
    let index = columns
        .get(name)
        .copied()
        .ok_or_else(|| Error::Invalid(format!("worksheet is missing required column: {name}")))?;
    row.get(index)
        .map(str::trim)
        .ok_or_else(|| Error::Invalid(format!("worksheet row is missing column: {name}")))
}

fn row_error(ticker: &str, detail: &str) -> Error {
    Error::Invalid(format!("{ticker}: {detail}"))
}

fn is_plain_decimal(value: &str) -> bool {
    let value = value.strip_prefix('-').unwrap_or(value);
    if value.is_empty() {
        return false;
    }
    let mut parts = value.split('.');
    let Some(integer) = parts.next() else {
        return false;
    };
    let fraction = parts.next();
    if parts.next().is_some()
        || integer.is_empty()
        || !integer.bytes().all(|byte| byte.is_ascii_digit())
        || (integer.len() > 1 && integer.starts_with('0'))
    {
        return false;
    }
    fraction.is_none_or(|fraction| {
        !fraction.is_empty() && fraction.bytes().all(|byte| byte.is_ascii_digit())
    })
}

#[cfg(test)]
mod tests {
    use std::{fs, io::Cursor};

    use tempfile::tempdir;

    use super::{FIELDS, ROLES, convert_file, is_plain_decimal, parse_worksheet};

    const HEADERS: &str = "role,ticker,issuer_id,accession,source_url,source_payload_hash,period_end,attested_by,role_decision,role_confirmed_by,role_evidence_reviewed_locator,field_evidence_locator,reviewed_on,comparison_snapshot_id,comparison_accession,comparison_period_end,comparison_payload_hash,comparison_binding_verified_by,comparison_binding_verified_on,revenue_expected,revenue_unit,operatingIncome_expected,operatingIncome_unit,netIncome_expected,netIncome_unit,weightedAverageShsOutDil_expected,weightedAverageShsOutDil_unit,totalDebt_expected,totalDebt_unit,cashAndCashEquivalents_expected,cashAndCashEquivalents_unit\n";

    fn complete_csv(blank_field: Option<&str>) -> String {
        let mut output = HEADERS.to_string();
        for (index, role) in ROLES.iter().enumerate() {
            let accession = format!("0000000001-26-{:06}", index.saturating_add(1));
            let url = format!(
                "https://www.sec.gov/Archives/edgar/data/1/{}/sample.htm",
                accession.replace('-', "")
            );
            let mut columns = vec![
                (*role).to_string(),
                format!("T{index}"),
                format!("issuer:{index}"),
                accession.clone(),
                url,
                "b".repeat(64),
                "2025-12-31".into(),
                "Synthetic reviewer".into(),
                "confirmed".into(),
                "Synthetic role reviewer".into(),
                "Synthetic Item 1 locator".into(),
                "Synthetic amount locator".into(),
                "2026-12-03".into(),
                "a".repeat(64),
                accession,
                "2025-12-31".into(),
                "c".repeat(64),
                "Synthetic comparison reviewer".into(),
                "2026-12-03".into(),
            ];
            for (field, _) in FIELDS {
                let amount = format!("{field}_expected");
                columns.push(if blank_field == Some(amount.as_str()) {
                    String::new()
                } else {
                    "123.45".into()
                });
                columns.push(if field == "weightedAverageShsOutDil" {
                    "shares".into()
                } else {
                    "USD".into()
                });
            }
            output.push_str(&columns.join(","));
            output.push('\n');
        }
        output
    }

    #[test]
    fn blank_worksheet_and_blank_required_amount_are_rejected() {
        let blank = format!("{HEADERS}\n");
        assert!(parse_worksheet(Cursor::new(blank)).is_err());
        assert!(parse_worksheet(Cursor::new(complete_csv(Some("netIncome_expected")))).is_err());
    }

    #[test]
    fn decimal_grammar_matches_plain_csv_values_only() {
        for valid in ["0", "-0", "123", "-123.45", "0.001"] {
            assert!(is_plain_decimal(valid), "{valid}");
        }
        for invalid in ["", "+1", "01", "-01", "1.", ".1", "1e4", "1,000", "NaN"] {
            assert!(!is_plain_decimal(invalid), "{invalid}");
        }
    }

    #[test]
    fn nonrepresentable_decimal_scale_is_rejected_without_rounding() {
        let nonrepresentable = format!("0.{}1,USD", "0".repeat(28));
        let csv = complete_csv(None).replace("123.45,USD", &nonrepresentable);
        assert!(parse_worksheet(Cursor::new(csv)).is_err());
    }

    #[test]
    fn representable_decimal_scale_is_preserved() {
        let csv = complete_csv(None).replace("123.45,USD", "123.4500,USD");
        let (set, _) = parse_worksheet(Cursor::new(csv)).expect("synthetic worksheet");
        assert!(
            set.entries
                .first()
                .and_then(|entry| entry.checks.first())
                .is_some_and(|check| check.expected.to_string() == "123.4500")
        );
    }

    #[test]
    fn converts_to_reference_schema_and_uses_comparison_hash() {
        let (set, snapshot_id) =
            parse_worksheet(Cursor::new(complete_csv(None))).expect("synthetic worksheet");
        assert_eq!(set.version, 1);
        assert_eq!(set.entries.len(), 10);
        assert_eq!(snapshot_id, "a".repeat(64));
        for entry in set.entries {
            assert_eq!(entry.source_payload_hash, "c".repeat(64));
            assert_eq!(entry.checks.len(), 6);
            assert!(
                entry
                    .checks
                    .iter()
                    .all(|check| check.expected.to_string() == "123.45")
            );
        }
    }

    #[test]
    fn malformed_binding_is_rejected() {
        let mismatched = complete_csv(None).replace(
            "0000000001-26-000001,2025-12-31,c",
            "0000000001-26-000002,2025-12-31,c",
        );
        assert!(parse_worksheet(Cursor::new(mismatched)).is_err());
    }

    #[test]
    fn conversion_never_overwrites_and_validates_before_creating_output() {
        let directory = tempdir().expect("temporary directory");
        let source = directory.path().join("worksheet.csv");
        let destination = directory.path().join("references.json");
        fs::write(&source, format!("{HEADERS}\n")).expect("write blank worksheet");
        assert!(convert_file(&source, &destination).is_err());
        assert!(!destination.exists());

        fs::write(&source, complete_csv(None)).expect("write completed synthetic worksheet");
        fs::write(&destination, b"keep existing bytes\n").expect("seed destination");
        let result = convert_file(&source, &destination);
        assert!(result.is_err());
        assert_eq!(
            fs::read(&destination).expect("read preserved destination"),
            b"keep existing bytes\n"
        );

        let new_destination = directory.path().join("new-references.json");
        let snapshot_id = convert_file(&source, &new_destination).expect("convert worksheet");
        assert_eq!(snapshot_id, "a".repeat(64));
        let bytes = fs::read(&new_destination).expect("read converted set");
        assert!(bytes.ends_with(b"\n"));
        let set: crate::qualification::ReferenceSet =
            serde_json::from_slice(&bytes).expect("parse set");
        assert_eq!(set.entries.len(), 10);
        let json: serde_json::Value = serde_json::from_slice(&bytes).expect("parse JSON shape");
        let expected_amount = json
            .get("entries")
            .and_then(serde_json::Value::as_array)
            .and_then(|entries| entries.first())
            .and_then(|entry| entry.get("checks"))
            .and_then(serde_json::Value::as_array)
            .and_then(|checks| checks.first())
            .and_then(|check| check.get("expected"))
            .and_then(serde_json::Value::as_str);
        assert_eq!(expected_amount, Some("123.45"));
        assert!(fs::metadata(&new_destination).expect("metadata").is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&new_destination)
                .expect("metadata")
                .permissions()
                .mode();
            assert_eq!(mode & 0o077, 0);
        }
    }
}
