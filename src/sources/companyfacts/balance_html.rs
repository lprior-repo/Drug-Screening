//! Exact issuer/date/currency facts from the filed primary inline balance sheet.
use std::collections::{BTreeMap, BTreeSet};

use rust_decimal::Decimal;

use super::documents::FilingDocument;

const MAX_BALANCE_TABLE_BYTES: usize = 2 * 1024 * 1024;
const MAX_TABLE_ROWS: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct BalanceRow {
    pub(super) tag: String,
    pub(super) label: String,
    pub(super) amount: Decimal,
    pub(super) location: String,
}

#[derive(Clone)]
pub(super) struct BalanceStatement {
    pub(super) currency: String,
    pub(super) rows: Vec<BalanceRow>,
}

impl BalanceStatement {
    pub(super) fn extract(
        document: &FilingDocument<'_>,
        cik: &str,
        period_end: &str,
    ) -> Option<Self> {
        let contexts = issuer_instant_contexts(document.html, cik, period_end);
        if contexts.is_empty() {
            return None;
        }
        let units = &document.monetary_units;
        let parts = document
            .html
            .split("<table")
            .enumerate()
            .skip(1)
            .filter_map(|(index, table)| {
                table
                    .split_once("</table>")
                    .map(|(table, _)| (index, table))
            })
            .filter(|(_, table)| table.len() <= MAX_BALANCE_TABLE_BYTES)
            .filter(|(_, table)| {
                table.contains("us-gaap:Assets\"")
                    || table.contains("us-gaap:LiabilitiesAndStockholdersEquity\"")
            })
            .filter_map(|(index, table)| {
                let (currency, rows) = table_rows(table, &contexts, units, &document.hash)?;
                Some((index, Self { currency, rows }))
            })
            .collect::<Vec<_>>();
        let mut statements = parts
            .iter()
            .filter(|(_, table)| validate_statement(&table.rows))
            .map(|(_, table)| table.clone())
            .collect::<Vec<_>>();
        for pair in parts.windows(2) {
            let [(asset_index, asset), (liability_index, liabilities)] = pair else {
                continue;
            };
            if liability_index.saturating_sub(*asset_index) > 3
                || asset.currency != liabilities.currency
                || asset.get("Assets").is_none()
                || asset.get("LiabilitiesAndStockholdersEquity").is_some()
                || liabilities.get("Assets").is_some()
                || liabilities
                    .get("LiabilitiesAndStockholdersEquity")
                    .is_none()
            {
                continue;
            }
            let mut rows = asset.rows.clone();
            rows.extend(liabilities.rows.clone());
            if validate_statement(&rows) {
                statements.push(Self {
                    currency: asset.currency.clone(),
                    rows,
                });
            }
        }
        statements.sort_by_key(|table| std::cmp::Reverse(table.rows.len()));
        let mut statements = statements.into_iter();
        let statement = statements.next()?;
        for other in statements {
            if statement.currency != other.currency
                || statement.get("Assets")?.amount != other.get("Assets")?.amount
                || other.rows.iter().any(|row| {
                    statement
                        .get(&row.tag)
                        .is_some_and(|primary| primary.amount != row.amount)
                })
            {
                return None;
            }
        }
        Some(statement)
    }

    pub(super) fn get(&self, tag: &str) -> Option<&BalanceRow> {
        unique_row(&self.rows, tag)
    }

    /// Some registrants use different contexts for assets and equity. An
    /// independently scoped upper balance sheet can still prove asset lines.
    pub(super) fn extract_current_assets(
        document: &FilingDocument<'_>,
        cik: &str,
        period_end: &str,
    ) -> Option<Self> {
        let contexts = issuer_instant_contexts(document.html, cik, period_end);
        let units = &document.monetary_units;
        let mut candidates = document.html.split("<table").skip(1).filter_map(|body| {
            let (table, _) = body.split_once("</table>")?;
            if table.len() > MAX_BALANCE_TABLE_BYTES
                || !table.contains("us-gaap:AssetsCurrent\"")
                || !table.contains("us-gaap:Assets\"")
            {
                return None;
            }
            let (before_assets, after_assets) = table.split_once("us-gaap:Assets\"")?;
            let asset_end = before_assets
                .len()
                .checked_add("us-gaap:Assets\"".len())?
                .checked_add(after_assets.find("</tr>")?)?;
            let asset_rows = table.get(..asset_end)?;
            let (currency, rows) = table_rows(asset_rows, &contexts, units, &document.hash)?;
            let total = unique_row(&rows, "Assets")?;
            let subtotal = unique_row(&rows, "AssetsCurrent")?;
            if total.label != "total assets"
                || subtotal.label != "total current assets"
                || subtotal.amount <= Decimal::ZERO
                || subtotal.amount > total.amount
                || unique_row(&rows, "CashAndCashEquivalentsAtCarryingValue").is_none()
            {
                return None;
            }
            let end = rows.iter().position(|row| row.tag == "AssetsCurrent")?;
            Some(Self {
                currency,
                rows: rows.get(..=end)?.to_vec(),
            })
        });
        let selected = candidates.next()?;
        candidates
            .all(|row| {
                row.currency == selected.currency
                    && row
                        .rows
                        .iter()
                        .map(|r| (&r.tag, &r.label, r.amount))
                        .eq(selected.rows.iter().map(|r| (&r.tag, &r.label, r.amount)))
            })
            .then_some(selected)
    }
}

fn validate_statement(rows: &[BalanceRow]) -> bool {
    let Some(assets) = unique_row(rows, "Assets") else {
        return false;
    };
    let Some(total) = unique_row(rows, "LiabilitiesAndStockholdersEquity") else {
        return false;
    };
    let equity = unique_row(rows, "StockholdersEquity").or_else(|| {
        unique_row(
            rows,
            "StockholdersEquityIncludingPortionAttributableToNoncontrollingInterest",
        )
    });
    assets.amount > Decimal::ZERO
        && assets.amount == total.amount
        && assets.label.starts_with("total assets")
        && total.label.starts_with("total liabilities")
        && equity.is_some()
}

fn unique_row<'a>(rows: &'a [BalanceRow], tag: &str) -> Option<&'a BalanceRow> {
    let mut matches = rows.iter().filter(|row| row.tag == tag);
    let row = matches.next()?;
    matches.all(|same| same.amount == row.amount).then_some(row)
}

pub(super) fn rendered_text(html: &str) -> String {
    let chunks = html.split('<').enumerate().filter_map(|(index, part)| {
        if index == 0 {
            Some(part)
        } else {
            part.split_once('>').map(|(_, text)| text)
        }
    });
    chunks
        .flat_map(|part| part.split_whitespace())
        .collect::<Vec<_>>()
        .join(" ")
        .replace("&nbsp;", " ")
        .replace("&#160;", " ")
        .replace("&amp;", "&")
        .replace("&#8217;", "'")
        .replace("&#8212;", "—")
        .replace("&#8211;", "–")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_ascii_lowercase()
}

pub(super) fn issuer_instant_contexts(
    html: &str,
    expected_cik: &str,
    period_end: &str,
) -> BTreeSet<String> {
    html.split("<xbrli:context ")
        .skip(1)
        .filter_map(|chunk| {
            let (tag, body) = chunk.split_once('>')?;
            let (context, _) = body.split_once("</xbrli:context>")?;
            if context_date(context, expected_cik)? != period_end {
                return None;
            }
            let id = attribute(tag, "id")?;
            valid_identifier(id).then(|| id.to_owned())
        })
        .collect()
}

pub(super) fn monetary_units(html: &str) -> BTreeMap<String, String> {
    html.split("<xbrli:unit ")
        .skip(1)
        .filter_map(|chunk| {
            let (tag, body) = chunk.split_once('>')?;
            let (unit, _) = body.split_once("</xbrli:unit>")?;
            if unit.contains("<xbrli:divide") {
                return None;
            }
            let key = attribute(tag, "id")?;
            let (_, measure) = unit.split_once("<xbrli:measure>")?;
            let (measure, _) = measure.split_once("</xbrli:measure>")?;
            let currency = measure.trim().strip_prefix("iso4217:")?;
            (valid_identifier(key) && super::valid_currency(currency))
                .then(|| (key.into(), currency.into()))
        })
        .collect()
}

pub(super) fn table_rows(
    table: &str,
    contexts: &BTreeSet<String>,
    units: &BTreeMap<String, String>,
    hash: &str,
) -> Option<(String, Vec<BalanceRow>)> {
    let mut rows = Vec::new();
    let mut currency = None;
    for row in table.split("</tr>").take(MAX_TABLE_ROWS) {
        let mut cells = row.split("<td").skip(1);
        let (label, values) = loop {
            let Some(cell) = cells.next() else {
                break (String::new(), None);
            };
            let Some((_, body)) = cell.split_once('>') else {
                continue;
            };
            let text = rendered_text(body);
            if text.chars().any(char::is_alphabetic) {
                break (text, Some(cells));
            }
        };
        let mut matching = values
            .into_iter()
            .flatten()
            .flat_map(|cell| cell.split("<ix:nonFraction ").skip(1))
            .filter_map(|chunk| {
                let (tag, body) = chunk.split_once('>')?;
                let unit = units.get(attribute(tag, "unitRef")?)?;
                let context = attribute(tag, "contextRef")?;
                if !contexts.contains(context) {
                    return None;
                }
                let id = attribute(tag, "id")?;
                let full_name = attribute(tag, "name")?;
                if !valid_identifier(id) || !full_name.contains(':') {
                    return None;
                }
                let name = full_name
                    .strip_prefix("us-gaap:")
                    .map_or(full_name, |standard| standard);
                let (raw, _) = body.split_once("</ix:nonFraction>")?;
                let amount = inline_amount(tag, raw)?;
                Some((unit, name, id, amount))
            });
        let Some((unit, tag, id, amount)) = matching.next() else {
            continue;
        };
        if matching.any(|(other_unit, other_tag, _, other_amount)| {
            other_unit != unit || other_tag != tag || other_amount != amount
        }) {
            continue;
        }
        if currency.as_ref().is_some_and(|value| value != unit) {
            return None;
        }
        currency.get_or_insert_with(|| unit.clone());
        rows.push(BalanceRow {
            tag: tag.into(),
            label,
            amount,
            location: format!("sec-inline:{hash}#{id}"),
        });
    }
    Some((currency?, rows))
}

pub(super) fn inline_amount(tag: &str, raw: &str) -> Option<Decimal> {
    if attribute(tag, "xsi:nil").is_some_and(|value| value == "true") {
        return None;
    }
    let mut stripped = String::with_capacity(raw.len());
    let mut in_tag = false;
    for ch in raw.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => stripped.push(ch),
            _ => {}
        }
    }
    let cleaned = stripped
        .replace("&nbsp;", "")
        .replace("&#160;", "")
        .replace("&#xA0;", "")
        .replace("&#xa0;", "")
        .replace('\u{00a0}', "");
    let raw = cleaned.trim();
    let local_format = attribute(tag, "format")
        .map(|value| value.rsplit_once(':').map_or(value, |(_, local)| local));
    let unsigned = match local_format {
        Some("num-dot-decimal" | "numdotdecimal") | None => {
            Decimal::from_str_exact(&raw.replace(',', "")).ok()?
        }
        Some("fixed-zero" | "num-zero" | "zerodash" | "numdash")
            if matches!(
                raw,
                "-" | "—" | "–" | "&#8212;" | "&#x2014;" | "&mdash;" | "0" | ""
            ) =>
        {
            Decimal::ZERO
        }
        _ => return None,
    };
    let scale: i32 = attribute(tag, "scale").map_or(Some(0), |value| value.parse().ok())?;
    let magnitude = if scale >= 0 {
        let exp = u32::try_from(scale).ok()?;
        let factor = Decimal::from(10_u64.checked_pow(exp)?);
        unsigned.checked_mul(factor)?
    } else {
        let exp = scale
            .checked_neg()
            .and_then(|value| u32::try_from(value).ok())?;
        let divisor = Decimal::from(10_u64.checked_pow(exp)?);
        unsigned.checked_div(divisor)?
    };
    if attribute(tag, "sign").is_some_and(|sign| sign == "-") {
        magnitude.checked_mul(Decimal::NEGATIVE_ONE)
    } else {
        Some(magnitude)
    }
}

pub(super) fn attribute<'a>(tag: &'a str, key: &str) -> Option<&'a str> {
    if key.is_empty() {
        return None;
    }
    let mut offset = 0;
    while let Some(rel) = tag.get(offset..)?.find(key) {
        let pos = offset.checked_add(rel)?;
        let boundary_ok = if pos == 0 {
            true
        } else {
            tag.as_bytes()
                .get(pos.checked_sub(1)?)
                .is_some_and(|byte| byte.is_ascii_whitespace())
        };
        let after_pos = pos.checked_add(key.len())?;
        let after_name = tag.get(after_pos..)?;
        if boundary_ok && let Some(after_eq) = after_name.strip_prefix('=') {
            if let Some(rest) = after_eq.strip_prefix('"') {
                return rest.split_once('"').map(|(value, _)| value);
            }
            if let Some(rest) = after_eq.strip_prefix('\'') {
                return rest.split_once('\'').map(|(value, _)| value);
            }
        }
        offset = after_pos;
    }
    None
}

pub(super) fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 120
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

pub(super) fn inline_cover_shares(
    document: &FilingDocument<'_>,
    cik: &str,
    period_end: &str,
) -> Option<(String, crate::model::SecFactValue)> {
    let dates = document
        .html
        .split("<xbrli:context ")
        .skip(1)
        .filter_map(|chunk| {
            let (tag, body) = chunk.split_once('>')?;
            let (context, _) = body.split_once("</xbrli:context>")?;
            let date = context_date(context, cik)?;
            if date < period_end || date > document.filing.filing_date.as_str() {
                return None;
            }
            Some((attribute(tag, "id")?, date))
        })
        .collect::<BTreeMap<_, _>>();
    let share_units = document
        .html
        .split("<xbrli:unit ")
        .skip(1)
        .filter_map(|chunk| {
            let (tag, body) = chunk.split_once('>')?;
            let (body, _) = body.split_once("</xbrli:unit>")?;
            if body
                .split_once("<xbrli:measure>")?
                .1
                .split_once("</xbrli:measure>")?
                .0
                .trim()
                != "xbrli:shares"
                || body.contains("<xbrli:divide")
            {
                return None;
            }
            attribute(tag, "id")
        })
        .collect::<BTreeSet<_>>();
    let mut values = document
        .html
        .split("<ix:nonFraction ")
        .skip(1)
        .filter_map(|chunk| {
            let (tag, body) = chunk.split_once('>')?;
            if attribute(tag, "name")? != "dei:EntityCommonStockSharesOutstanding"
                || !share_units.contains(attribute(tag, "unitRef")?)
            {
                return None;
            }
            let date = dates.get(attribute(tag, "contextRef")?)?;
            let (number, _) = body.split_once("</ix:nonFraction>")?;
            let amount = inline_amount(tag, number)?;
            let id = attribute(tag, "id")?;
            if !valid_identifier(id) || amount <= Decimal::ZERO || !amount.fract().is_zero() {
                return None;
            }
            Some((*date, amount, id))
        })
        .collect::<Vec<_>>();
    values.sort_by(|left, right| right.0.cmp(left.0));
    let (date, amount, id) = *values.first()?;
    if values
        .iter()
        .any(|(other_date, other, _)| *other_date == date && *other != amount)
    {
        return None;
    }
    Some((
        date.into(),
        crate::model::SecFactValue {
            state: crate::model::SecFactState::Value,
            amount: Some(amount),
            unit: "shares".into(),
            concepts: vec!["EntityCommonStockSharesOutstanding".into()],
            locations: vec![format!("sec-inline:{}#{id}", document.hash)],
            transformations: vec![format!(
                "exact undimensioned issuer cover shares at {date}; accession {}",
                document.filing.accession
            )],
            start_date: None,
            reason: None,
        },
    ))
}

fn context_date<'a>(context: &'a str, expected_cik: &str) -> Option<&'a str> {
    if context.contains("<xbrli:segment") || context.contains("<xbrli:scenario") {
        return None;
    }
    let (_, identifier) = context.split_once("<xbrli:identifier")?;
    let (_, identifier) = identifier.split_once('>')?;
    let (identifier, _) = identifier.split_once("</xbrli:identifier>")?;
    let (_, instant) = context.split_once("<xbrli:instant>")?;
    let (instant, _) = instant.split_once("</xbrli:instant>")?;
    (identifier.trim().trim_start_matches('0') == expected_cik.trim_start_matches('0')
        && super::parse_date(instant.trim()).is_ok())
    .then_some(instant.trim())
}

pub(super) fn no_finance_leases(
    document: &FilingDocument<'_>,
    date: &str,
) -> Option<(usize, String)> {
    let date = super::parse_date(date).ok()?;
    let date = format!("{} {}, {}", date.month(), date.day(), date.year()).to_ascii_lowercase();
    let expected = [
        format!("we have no finance leases as of {date}."),
        format!("the company had no finance leases as of {date}."),
        format!("as of {date}, we had no finance leases."),
        format!("as of {date}, the company had no finance leases."),
        format!("as of {date}, we did not have any finance leases."),
    ];
    let html = document.html.to_ascii_lowercase();
    html.match_indices("finance leases")
        .take(512)
        .find_map(|(offset, _)| {
            let mut start = offset.saturating_sub(400);
            let mut end = html.len().min(offset.saturating_add(800));
            while !html.is_char_boundary(start) {
                start = start.checked_add(1)?;
            }
            while !html.is_char_boundary(end) {
                end = end.checked_sub(1)?;
            }
            let local = rendered_text(html.get(start..end)?);
            expected
                .iter()
                .find(|statement| local.contains(statement.as_str()))
                .map(|statement| (offset, statement.clone()))
        })
}
