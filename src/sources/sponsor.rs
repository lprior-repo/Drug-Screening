//! Pure parsing for the official State Street SPY XLSX holdings workbook.
//! The caller retains the original workbook bytes as an immutable RawPayload.

use std::io::Cursor;

use calamine::{Data, Reader, Xlsx};
use rust_decimal::prelude::ToPrimitive;

use crate::{
    error::{Error, Result},
    model::MAX_SECURITIES,
};

use super::fmp::Member;

pub(super) struct SponsorRoster {
    pub members: Vec<Member>,
    pub effective_date: String,
    pub non_equity_positions: Vec<SponsorNonEquityPosition>,
    pub source_rows: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SponsorNonEquityPosition {
    pub row_id: String,
    pub identifier: String,
    pub name: String,
    pub reason: String,
}

/// Parse the first worksheet without discarding the original XLSX payload.
/// Cash and other non-security rows stay in that content-addressed workbook;
/// only ticker-shaped issuer rows become candidate securities.
pub(super) fn parse_spy_workbook(bytes: &[u8]) -> Result<SponsorRoster> {
    let cursor = Cursor::new(bytes);
    let mut workbook: Xlsx<_> = Xlsx::new(cursor)
        .map_err(|_| Error::Source("official SPY workbook is not a valid XLSX file".into()))?;
    let sheet_name = workbook
        .sheet_names()
        .first()
        .cloned()
        .ok_or_else(|| Error::Source("official SPY workbook has no worksheets".into()))?;
    let range = workbook
        .worksheet_range(&sheet_name)
        .map_err(|_| Error::Source("official SPY workbook first sheet is unreadable".into()))?;
    if range.height() > 20_000 || range.width() > 128 {
        return Err(Error::Limit("official SPY workbook dimensions".into()));
    }
    let rows: Vec<Vec<String>> = range
        .rows()
        .map(|row| row.iter().map(cell_text).collect())
        .collect();
    let fund_identity = rows.iter().take(4).any(|row| {
        row.iter().enumerate().any(|(index, cell)| {
            normalized_header(cell).contains("fund name")
                && row.get(index.saturating_add(1)).is_some_and(|name| {
                    let cleaned = clean_fund_name(name);
                    cleaned.contains("spdr s&p 500") && cleaned.contains("etf trust")
                })
        })
    });
    let spy_identity = rows.iter().take(4).any(|row| {
        row.iter().enumerate().any(|(index, cell)| {
            normalized_header(cell).contains("ticker symbol")
                && row
                    .get(index.saturating_add(1))
                    .is_some_and(|ticker| ticker.trim().eq_ignore_ascii_case("SPY"))
        })
    });
    if !fund_identity || !spy_identity {
        return Err(Error::Source(
            "workbook does not identify the SPDR S&P 500 ETF Trust (SPY)".into(),
        ));
    }
    let header = rows
        .iter()
        .enumerate()
        .find_map(|(index, row)| {
            let ticker = row.iter().position(|cell| {
                let label = normalized_header(cell);
                matches!(label.as_str(), "ticker" | "symbol")
            })?;
            let name = row.iter().position(|cell| {
                matches!(
                    normalized_header(cell).as_str(),
                    "name" | "security name" | "company name"
                )
            })?;
            Some((index, ticker, name))
        })
        .ok_or_else(|| Error::Source("SPY workbook has no ticker/name holdings header".into()))?;

    let effective_date = extract_effective_date(&rows, header.0)?
        .ok_or_else(|| Error::Source("SPY workbook has no explicit effective/as-of date".into()))?;
    let mut members = Vec::new();
    let mut non_equity_positions = Vec::new();
    let mut source_rows = 0_usize;
    for (row_index, row) in rows.iter().enumerate().skip(header.0.saturating_add(1)) {
        let Some(raw_ticker) = row.get(header.1).map(|cell| cell.trim()) else {
            continue;
        };
        let name = row.get(header.2).map_or("", |cell| cell.trim());
        if raw_ticker.is_empty() && name.is_empty() {
            break;
        }
        source_rows = source_rows.saturating_add(1);
        let ticker = raw_ticker.trim().to_ascii_uppercase();
        if ticker.is_empty()
            || ticker == "-"
            || ticker == "CASH"
            || ticker == "USD"
            || name.to_ascii_uppercase().contains("CONTRA")
        {
            let reason = if name.to_ascii_uppercase().contains("CONTRA") {
                "contra position; retained in sponsor denominator but not issuer equity"
            } else {
                "cash position; retained in sponsor denominator but not issuer equity"
            };
            non_equity_positions.push(SponsorNonEquityPosition {
                row_id: row_index.saturating_add(1).to_string(),
                identifier: if ticker.is_empty() {
                    format!("row:{}", row_index.saturating_add(1))
                } else {
                    ticker
                },
                name: if name.is_empty() {
                    "unlabeled non-equity sponsor position".into()
                } else {
                    name.to_owned()
                },
                reason: reason.into(),
            });
            continue;
        }
        if ticker.len() > 20
            || !ticker.bytes().all(|byte| {
                byte.is_ascii_uppercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'-')
            })
        {
            return Err(Error::Source(
                "SPY workbook contains a nonempty, invalid ticker row".into(),
            ));
        }
        if name.is_empty() || name.len() > 512 {
            return Err(Error::Source(
                "SPY workbook issuer row has missing or oversized name".into(),
            ));
        }
        members
            .try_reserve(1)
            .map_err(|_| Error::Limit("SPY holdings allocation".into()))?;
        members.push(Member {
            ticker,
            name: name.to_owned(),
            cik: None,
            cik_provenance: None,
            cik_conflict: false,
            sector: None,
        });
        if members.len() > MAX_SECURITIES {
            return Err(Error::Limit("SPY security row count".into()));
        }
    }
    if members.is_empty() {
        return Err(Error::Source("SPY workbook contains no issuer rows".into()));
    }
    members.sort_by(|left, right| left.ticker.cmp(&right.ticker));
    if members.windows(2).any(|pair| {
        pair.first().is_some_and(|first| {
            pair.get(1)
                .is_some_and(|second| first.ticker == second.ticker)
        })
    }) {
        return Err(Error::Source(
            "SPY workbook contains duplicate ticker rows".into(),
        ));
    }
    if members.len().saturating_add(non_equity_positions.len()) != source_rows {
        return Err(Error::Integrity(
            "SPY workbook source-row denominator mismatch".into(),
        ));
    }
    Ok(SponsorRoster {
        members,
        effective_date,
        non_equity_positions,
        source_rows,
    })
}

fn extract_effective_date(rows: &[Vec<String>], header_index: usize) -> Result<Option<String>> {
    let mut dates = std::collections::BTreeSet::new();
    for (row_index, row) in rows.iter().take(header_index).enumerate() {
        for (column_index, cell) in row.iter().enumerate() {
            let label = normalized_header(cell);
            let labelled = label.contains("as of")
                || label.contains("effective date")
                || label.contains("holdings:");
            if labelled {
                if let Some(date) = parse_date(cell) {
                    dates.insert(date);
                }
                if let Some(value) = rows
                    .get(row_index)
                    .and_then(|row| row.get(column_index.saturating_add(1)))
                    && let Some(date) = parse_date(value)
                {
                    dates.insert(date);
                }
            }
        }
    }
    // A standardized daily export may repeat the as-of date in a dedicated
    // column. Accept that only if every nonempty row agrees on one date.
    if let Some(header) = rows.get(header_index) {
        for (column, label) in header.iter().enumerate() {
            let normalized = normalized_header(label);
            if normalized.contains("as of") || normalized.contains("effective date") {
                for row in rows.iter().skip(header_index.saturating_add(1)) {
                    if let Some(value) = row.get(column).filter(|value| !value.trim().is_empty())
                        && let Some(date) = parse_date(value)
                    {
                        dates.insert(date);
                    }
                }
            }
        }
    }
    if dates.len() > 1 {
        return Err(Error::Source(
            "SPY workbook contains conflicting explicit dates".into(),
        ));
    }
    Ok(dates.into_iter().next())
}

fn normalized_header(text: &str) -> String {
    text.trim().to_ascii_lowercase().replace(['_', '-'], " ")
}

fn clean_fund_name(text: &str) -> String {
    text.chars()
        .filter(|character| !matches!(*character, '®' | '™'))
        .collect::<String>()
        .to_ascii_lowercase()
}

fn cell_text(cell: &Data) -> String {
    match cell {
        Data::String(value) | Data::DateTimeIso(value) | Data::DurationIso(value) => {
            value.trim().to_owned()
        }
        Data::Int(value) => value.to_string(),
        Data::Float(value) if value.is_finite() => value.to_string(),
        Data::Bool(value) => value.to_string(),
        Data::DateTime(value) => excel_date(value.as_f64()).unwrap_or_default(),
        Data::Error(_) | Data::Empty | Data::Float(_) => String::new(),
    }
}

fn parse_date(text: &str) -> Option<String> {
    let text = text.trim();
    let tokens: Vec<&str> = text.split_whitespace().collect();
    for start in 0..tokens.len() {
        for width in [1_usize, 3] {
            let Some(end) = start.checked_add(width) else {
                continue;
            };
            let Some(parts) = tokens.get(start..end) else {
                continue;
            };
            let joined = parts.join(" ");
            let candidate = joined.trim_matches(|character: char| {
                !character.is_ascii_alphanumeric() && character != '/' && character != '-'
            });
            for pattern in [
                "[year]-[month]-[day]",
                "[month]/[day]/[year]",
                "[month]-[day]-[year]",
                "[day]-[month repr:short]-[year]",
                "[month repr:short] [day], [year]",
                "[month repr:long] [day], [year]",
            ] {
                if let Ok(format) = time::format_description::parse_borrowed::<2>(pattern)
                    && let Ok(date) = time::Date::parse(candidate, &format)
                    && let Ok(formatted) = date.format(
                        &time::format_description::parse_borrowed::<2>("[year]-[month]-[day]")
                            .ok()?,
                    )
                {
                    return Some(formatted);
                }
            }
        }
    }
    // The sponsor export may serialize its as-of cell as an Excel date serial.
    let serial = text.parse::<f64>().ok()?;
    excel_date(serial)
}

fn excel_date(serial: f64) -> Option<String> {
    if !serial.is_finite() || !(1.0..=100_000.0).contains(&serial) {
        return None;
    }
    let days = rust_decimal::Decimal::from_str_exact(&serial.to_string())
        .ok()?
        .floor()
        .to_i64()?;
    let epoch = time::Date::from_calendar_date(1899, time::Month::December, 30).ok()?;
    let date = epoch.checked_add(time::Duration::days(days))?;
    date.format(&time::format_description::parse_borrowed::<2>("[year]-[month]-[day]").ok()?)
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dated_spy_and_preserves_cash_and_contra_in_raw_workbook_rows() -> Result<()> {
        let bytes = include_bytes!("../../tests/fixtures/sponsor-spy/spy-synthetic.xlsx");
        let roster = parse_spy_workbook(bytes)?;
        assert_eq!(roster.effective_date, "2026-12-02");
        assert_eq!(roster.members.len(), 1);
        assert_eq!(roster.members[0].ticker, "AAPL");
        assert_eq!(roster.non_equity_positions.len(), 2);
        assert_eq!(roster.source_rows, 3);
        Ok(())
    }

    #[test]
    fn rejects_non_xlsx_workbook() {
        assert!(parse_spy_workbook(b"ticker,name\nAAPL,Example").is_err());
    }
}
