//! Accession-bound annual cash-flow facts from issuer-matched inline XBRL.

use std::collections::BTreeMap;

use rust_decimal::Decimal;

use super::{
    FactValue, FieldValue, FilingChoice,
    balance_html::{attribute, inline_amount, rendered_text, valid_identifier},
    documents::FilingDocument,
    parse_date, valid_duration,
};

const MAX_TABLE_BYTES: usize = 2 * 1024 * 1024;
const MAX_TABLE_ROWS: usize = 384;
const MAX_INLINE_CONTEXTS: usize = 12_000;

type StatementBook = BTreeMap<String, Vec<Statement>>;

#[derive(Clone)]
struct Context<'a> {
    start: &'a str,
    end: &'a str,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum RowKind {
    Operating,
    OperatingContinuing,
    OperatingDiscontinued,
    Investing,
    InvestingContinuing,
    InvestingDiscontinued,
    Financing,
    Income,
    Depreciation,
    CapexTotal,
    Physical,
    Software,
    Intangible,
}

#[derive(Clone)]
struct Row {
    kind: RowKind,
    position: usize,
    fact: FactValue,
}

#[derive(Clone)]
struct Statement {
    filing: FilingChoice,
    currency: String,
    start: String,
    end: String,
    archive_hash: String,
    rows: Vec<Row>,
}

pub(super) struct AnnualCashFlowEvidence(StatementBook);

pub(super) struct AnnualFlowAnchor<'a> {
    pub(super) filing: &'a FilingChoice,
    pub(super) currency: Option<&'a str>,
    pub(super) start: Option<&'a str>,
    pub(super) continuing_operating_cash: Option<Decimal>,
}

impl AnnualCashFlowEvidence {
    pub(super) fn collect(
        documents: &BTreeMap<String, FilingDocument<'_>>,
        cik: &str,
        target_periods: &std::collections::BTreeSet<&str>,
    ) -> Self {
        let mut book = StatementBook::new();
        for record in documents
            .values()
            .filter(|item| super::is_annual_form(&item.filing.form))
        {
            statements(record, cik, target_periods)
                .into_iter()
                .for_each(|statement| {
                    book.entry(statement.end.clone())
                        .or_default()
                        .push(statement);
                });
        }
        Self(book)
    }

    pub(super) fn currency(&self, filing: &FilingChoice, end: &str) -> Option<String> {
        let mut matching = self.0.get(end)?.iter().filter(|row| row.filing == *filing);
        let first = matching.next()?;
        matching
            .all(|statement| statement.currency == first.currency)
            .then(|| first.currency.clone())
    }

    pub(super) fn field(
        &self,
        field: &str,
        end: &str,
        anchor: &AnnualFlowAnchor<'_>,
        allow_comparative: bool,
    ) -> Option<FieldValue> {
        let rows = self.0.get(end)?;
        let known_cash = if field == "continuingCapitalExpenditure" {
            Some(
                anchor
                    .continuing_operating_cash
                    .or_else(|| continuing_witness(rows, anchor, allow_comparative))?,
            )
        } else {
            None
        };
        if let Some(known) = known_cash
            && rows.iter().any(|row| {
                row.eligible(anchor.filing, anchor.currency, anchor.start, false)
                    && row
                        .single(RowKind::OperatingContinuing)
                        .is_some_and(|(_, recent, _)| recent != known)
            })
        {
            return None;
        }
        let candidates = |original: bool| {
            rows.iter()
                .filter(move |row| {
                    row.eligible(anchor.filing, anchor.currency, anchor.start, original)
                })
                .filter(move |row| {
                    if field != "continuingCapitalExpenditure" {
                        return true;
                    }
                    row.operating_scope_matches(known_cash)
                })
                .filter_map(move |row| row.field(field))
        };
        let mut matches = candidates(true).peekable();
        if matches.peek().is_some() {
            return agreeing(matches);
        }
        // A later annual filing is allowed to fill a missing historical cash
        // field only when the exact primary statement scope and period agree.
        // A financial amendment still controls whether the period is usable.
        if !allow_comparative || anchor.filing.form.ends_with("/A") {
            return None;
        }
        agreeing(candidates(false))
    }
}

fn continuing_witness(
    rows: &[Statement],
    anchor: &AnnualFlowAnchor<'_>,
    allow_comparative: bool,
) -> Option<Decimal> {
    let candidates = |original| {
        rows.iter()
            .filter(move |row| row.eligible(anchor.filing, anchor.currency, anchor.start, original))
            .filter_map(|row| row.field("continuingOperatingCashFlow"))
    };
    let mut original = candidates(true).peekable();
    let reviewed = if original.peek().is_some() {
        agreeing(original)
    } else if allow_comparative && !anchor.filing.form.ends_with("/A") {
        agreeing(candidates(false))
    } else {
        None
    };
    reviewed.map(|row| row.amount)
}

fn agreeing(mut candidates: impl Iterator<Item = FieldValue>) -> Option<FieldValue> {
    let first = candidates.next()?;
    let start = first.values.first()?.start.as_deref();
    if candidates.any(|alternative| {
        alternative.amount != first.amount
            || alternative.unit != first.unit
            || alternative
                .values
                .first()
                .and_then(|row| row.start.as_deref())
                != start
    }) {
        return None;
    }
    Some(first)
}

impl Statement {
    fn eligible(
        &self,
        target: &FilingChoice,
        currency: Option<&str>,
        start: Option<&str>,
        original: bool,
    ) -> bool {
        currency.is_none_or(|currency| currency == self.currency)
            && start.is_none_or(|start| start == self.start)
            && if original {
                self.filing == *target
            } else {
                self.filing.filing_date > target.filing_date
            }
    }

    fn operating_scope_matches(&self, known: Option<Decimal>) -> bool {
        self.single(RowKind::OperatingContinuing)
            .is_some_and(|(_, reported, _)| known.is_none_or(|known| reported == known))
    }

    fn field(&self, field: &str) -> Option<FieldValue> {
        let (rows, amount, note) = match field {
            "capitalExpenditure" => self.capex(false)?,
            "continuingCapitalExpenditure" => self.capex(true)?,
            "operatingCashFlow" => self.single(RowKind::Operating)?,
            "continuingOperatingCashFlow" => self.single(RowKind::OperatingContinuing)?,
            "discontinuedOperatingCashFlow" => self.single(RowKind::OperatingDiscontinued)?,
            "netIncome" => self.single(RowKind::Income)?,
            "depreciationAndAmortization" => self.consolidated_depreciation()?,
            _ => return None,
        };
        Some(FieldValue {
            amount,
            unit: self.currency.clone(),
            values: rows.into_iter().map(|row| row.fact.clone()).collect(),
            transformations: vec![format!(
                "{note}; archived filing payload {}, source accession {}, annual context {} through {}",
                self.archive_hash, self.filing.accession, self.start, self.end
            )],
        })
    }

    fn single(&self, kind: RowKind) -> Option<(Vec<&Row>, Decimal, &'static str)> {
        let mut rows = self.rows.iter().filter(|row| row.kind == kind);
        let first = rows.next()?;
        if rows.any(|row| row.fact.amount != first.fact.amount) {
            return None;
        }
        Some((
            vec![first],
            first.fact.amount,
            "exact undimensioned annual row on the issuer's consolidated cash-flow statement",
        ))
    }

    fn consolidated_depreciation(&self) -> Option<(Vec<&Row>, Decimal, &'static str)> {
        let first_operating_subtotal = self.rows.iter().find(|row| {
            matches!(
                row.kind,
                RowKind::Operating | RowKind::OperatingContinuing | RowKind::OperatingDiscontinued
            )
        })?;
        if first_operating_subtotal.kind != RowKind::Operating {
            return None;
        }
        let (rows, amount, reason) = self.single(RowKind::Depreciation)?;
        (amount >= Decimal::ZERO
            && rows
                .iter()
                .all(|row| row.position < first_operating_subtotal.position))
        .then_some((rows, amount, reason))
    }

    fn capex(&self, continuing: bool) -> Option<(Vec<&Row>, Decimal, &'static str)> {
        let scope = if continuing {
            RowKind::InvestingContinuing
        } else {
            RowKind::Investing
        };
        let mut totals = self.rows.iter().filter(|row| row.kind == scope);
        let end = totals.next()?.position;
        if totals.next().is_some() {
            return None;
        }
        let start = self
            .rows
            .iter()
            .filter(|row| {
                row.position < end
                    && matches!(
                        row.kind,
                        RowKind::Operating
                            | RowKind::OperatingContinuing
                            | RowKind::OperatingDiscontinued
                            | RowKind::Investing
                            | RowKind::InvestingContinuing
                            | RowKind::InvestingDiscontinued
                    )
            })
            .map(|row| row.position)
            .max()?;
        let eligible = self.rows.iter().filter(|row| {
            row.position > start
                && row.position < end
                && matches!(
                    row.kind,
                    RowKind::CapexTotal
                        | RowKind::Physical
                        | RowKind::Software
                        | RowKind::Intangible
                )
        });
        let mut parts: BTreeMap<RowKind, &Row> = BTreeMap::new();
        for row in eligible {
            if let Some(previous) = parts.insert(row.kind, row)
                && (previous.position != row.position || previous.fact.amount != row.fact.amount)
            {
                return None;
            }
        }
        if let Some(total) = parts.get(&RowKind::CapexTotal).copied() {
            if parts
                .values()
                .any(|part| part.fact.amount.abs() > total.fact.amount.abs())
            {
                return None;
            }
            return Some((
                vec![total],
                Decimal::ZERO.checked_sub(total.fact.amount.abs())?,
                "filed total cash capital expenditures in the matching investing section",
            ));
        }
        // A separately identified physical-expense row is required unless the
        // issuer presents an explicitly comprehensive capital-spending line.
        if !parts.contains_key(&RowKind::Physical) {
            return None;
        }
        let rows: Vec<_> = parts.into_values().collect();
        let total = rows.iter().try_fold(Decimal::ZERO, |sum, row| {
            sum.checked_sub(row.fact.amount.abs())
        })?;
        Some((
            rows,
            total,
            "distinct cash purchases of physical assets and separately presented software or intangible assets in the matching investing section",
        ))
    }
}

fn statements(
    document: &FilingDocument<'_>,
    cik: &str,
    target_periods: &std::collections::BTreeSet<&str>,
) -> Vec<Statement> {
    let contexts = contexts(document.html, cik, target_periods);
    if contexts.is_empty() {
        return Vec::new();
    }
    let units = &document.monetary_units;
    document
        .html
        .split("<table")
        .skip(1)
        .filter_map(|table| table.split_once("</table>").map(|(table, _)| table))
        .filter(|table| {
            table.len() <= MAX_TABLE_BYTES
                && table.contains("NetCashProvidedByUsedInOperatingActivities")
                && table.contains("NetCashProvidedByUsedInInvestingActivities")
                && table.contains("NetCashProvidedByUsedInFinancingActivities")
        })
        .flat_map(|table| parse_table(table, document, &contexts, units))
        .collect()
}

fn parse_table(
    table: &str,
    document: &FilingDocument<'_>,
    contexts: &BTreeMap<&str, Context<'_>>,
    units: &BTreeMap<String, String>,
) -> Vec<Statement> {
    let mut groups: BTreeMap<(&str, &str, &str), Vec<Row>> = BTreeMap::new();
    for (position, raw) in table.split("<tr").skip(1).take(MAX_TABLE_ROWS).enumerate() {
        let Some((row, _)) = raw.split_once("</tr>") else {
            continue;
        };
        let label = row
            .split("<td")
            .skip(1)
            .find_map(|cell| {
                let (_, body) = cell.split_once('>')?;
                let (body, _) = body.split_once("</td>").unwrap_or((body, ""));
                let text = rendered_text(body);
                text.chars().any(char::is_alphabetic).then_some(text)
            })
            .unwrap_or_default();
        for cell in row.split("<ix:nonFraction").skip(1) {
            let Some((context, currency, fact, kind)) =
                tagged_fact(cell, &label, document, contexts, units)
            else {
                continue;
            };
            groups
                .entry((context.start, context.end, currency))
                .or_default()
                .push(Row {
                    kind,
                    position,
                    fact,
                });
        }
    }
    groups
        .into_iter()
        .filter_map(|((start, end, currency), rows)| {
            let has = |kinds: &[RowKind]| rows.iter().any(|r| kinds.contains(&r.kind));
            (has(&[RowKind::Operating, RowKind::OperatingContinuing])
                && has(&[RowKind::Investing, RowKind::InvestingContinuing])
                && has(&[RowKind::Financing]))
            .then(|| Statement {
                filing: document.filing.clone(),
                currency: currency.to_owned(),
                start: start.into(),
                end: end.into(),
                archive_hash: document.hash.clone(),
                rows,
            })
        })
        .collect()
}

fn tagged_fact<'a>(
    cell: &str,
    label: &str,
    document: &FilingDocument<'_>,
    contexts: &'a BTreeMap<&str, Context<'a>>,
    units: &'a BTreeMap<String, String>,
) -> Option<(&'a Context<'a>, &'a str, FactValue, RowKind)> {
    let (tag, body) = cell.split_once('>')?;
    let (value, _) = body.split_once("</ix:nonFraction>")?;
    let context = contexts.get(attribute(tag, "contextRef")?)?;
    let currency = units.get(attribute(tag, "unitRef")?)?;
    let id = attribute(tag, "id").filter(|value| valid_identifier(value))?;
    let name = attribute(tag, "name")?;
    let kind = classify(name, label)?;
    let amount = inline_amount(tag, value)?;
    Some((
        context,
        currency,
        FactValue {
            amount,
            tag: name.into(),
            unit: currency.clone(),
            pointer: format!("/annual-filing/{}/inline-fact/{id}", document.hash),
            accession: document.filing.accession.clone(),
            filed: document.filing.filing_date.clone(),
            start: Some(context.start.into()),
            end: context.end.into(),
        },
        kind,
    ))
}

fn classify(name: &str, label: &str) -> Option<RowKind> {
    let tag = name.strip_prefix("us-gaap:");
    let label = label.trim_start();
    if tag == Some("NetIncomeLoss")
        && (label.starts_with("net income") || label.starts_with("net loss"))
    {
        return Some(RowKind::Income);
    }
    if let Some((kind, activity)) = cash_subtotal(tag)
        && cash_subtotal_caption(label, activity)
    {
        if (matches!(kind, RowKind::Operating | RowKind::Investing)
            && (label.contains("continuing operations")
                || label.contains("discontinued operations")))
            || (matches!(
                kind,
                RowKind::OperatingContinuing | RowKind::InvestingContinuing
            ) && label.contains("discontinued operations"))
            || (matches!(
                kind,
                RowKind::OperatingDiscontinued | RowKind::InvestingDiscontinued
            ) && label.contains("continuing operations")
                && !label.contains("discontinued operations"))
        {
            return None;
        }
        return Some(kind);
    }
    if matches!(
        tag,
        Some("DepreciationAndAmortization" | "DepreciationDepletionAndAmortization")
    ) && label.contains("depreciation")
        && label.contains("amortization")
    {
        return Some(RowKind::Depreciation);
    }
    if label.contains("proceeds")
        || label.contains("net of")
        || label.contains("net purchases")
        || label.contains("business acquisition")
        || label.contains("including finance lease")
    {
        return None;
    }
    match tag {
        Some("PaymentsToAcquireProductiveAssets") => Some(RowKind::CapexTotal),
        Some(
            "PaymentsToAcquirePropertyPlantAndEquipment"
            | "PaymentsToAcquireOtherPropertyPlantAndEquipment"
            | "PaymentsForCapitalImprovements",
        ) => Some(RowKind::Physical),
        Some("PaymentsForSoftware" | "PaymentsToAcquireSoftware" | "PaymentsToDevelopSoftware") => {
            Some(RowKind::Software)
        }
        Some("PaymentsToAcquireIntangibleAssets") => Some(RowKind::Intangible),
        _ if label == "capital expenditures" || label == "capital spending" => {
            Some(RowKind::CapexTotal)
        }
        _ => None,
    }
}

fn cash_subtotal(tag: Option<&str>) -> Option<(RowKind, &'static str)> {
    match tag? {
        "NetCashProvidedByUsedInOperatingActivities" => Some((RowKind::Operating, "operating")),
        "NetCashProvidedByUsedInOperatingActivitiesContinuingOperations" => {
            Some((RowKind::OperatingContinuing, "operating"))
        }
        "CashProvidedByUsedInOperatingActivitiesDiscontinuedOperations" => {
            Some((RowKind::OperatingDiscontinued, "operating"))
        }
        "NetCashProvidedByUsedInInvestingActivities" => Some((RowKind::Investing, "investing")),
        "NetCashProvidedByUsedInInvestingActivitiesContinuingOperations" => {
            Some((RowKind::InvestingContinuing, "investing"))
        }
        "CashProvidedByUsedInInvestingActivitiesDiscontinuedOperations" => {
            Some((RowKind::InvestingDiscontinued, "investing"))
        }
        "NetCashProvidedByUsedInFinancingActivities"
        | "NetCashProvidedByUsedInFinancingActivitiesContinuingOperations" => {
            Some((RowKind::Financing, "financing"))
        }
        _ => None,
    }
}

fn cash_subtotal_caption(label: &str, activity: &str) -> bool {
    label.contains(&format!("{activity} cash flow"))
        || (label.starts_with("cash ") || label.starts_with("net cash "))
            && label.contains(&format!("{activity} activities"))
}

fn contexts<'a>(
    html: &'a str,
    cik: &str,
    targets: &std::collections::BTreeSet<&str>,
) -> BTreeMap<&'a str, Context<'a>> {
    html.split("<xbrli:context ")
        .skip(1)
        .take(MAX_INLINE_CONTEXTS)
        .filter_map(|entry| {
            let (tag, body) = entry.split_once('>')?;
            let id = attribute(tag, "id").filter(|value| valid_identifier(value))?;
            let (context, _) = body.split_once("</xbrli:context>")?;
            if context.contains("<xbrli:segment") || context.contains("<xbrli:scenario") {
                return None;
            }
            let (_, entity) = context.split_once("<xbrli:identifier ")?;
            let (attr, text) = entity.split_once('>')?;
            let (identifier, _) = text.split_once("</xbrli:identifier>")?;
            if attribute(attr, "scheme")? != "http://www.sec.gov/CIK"
                || identifier.trim_start_matches('0') != cik.trim_start_matches('0')
            {
                return None;
            }
            let start = context
                .split_once("<xbrli:startDate>")?
                .1
                .split_once("</xbrli:startDate>")?
                .0;
            let end = context
                .split_once("<xbrli:endDate>")?
                .1
                .split_once("</xbrli:endDate>")?
                .0;
            (targets.contains(end) && parse_date(end).is_ok() && valid_duration(start, end))
                .then_some((id, Context { start, end }))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Dataset, FilingEvidence, RawPayload};

    fn index(accession: &str, filed: &str) -> FilingEvidence {
        FilingEvidence {
            accession: accession.into(),
            filing_date: filed.into(),
            form: "10-K".into(),
            report_date: Some("2025-12-31".into()),
            primary_document: "report.htm".into(),
            items: None,
            amended_annual: false,
            non_reliance: false,
        }
    }

    fn primary_cash_html(cik: &str, recast: bool, physical_cost: &str) -> String {
        let suffix = if recast { "ContinuingOperations" } else { "" };
        let start = "2024-01-01";
        let end = "2024-12-31";
        let subtotal = |name: &str, tag: &str, amount: &str| {
            format!(
                r#"<tr class="row"><td>{name}</td><td><ix:nonFraction name="us-gaap:{tag}" contextRef="ann" unitRef="USD" id="f{tag}">{amount}</ix:nonFraction></td></tr>"#
            )
        };
        let op = subtotal(
            "Operating cash flow from continuing operations",
            &format!("NetCashProvidedByUsedInOperatingActivities{suffix}"),
            "100",
        );
        let capex = subtotal(
            "Purchases of property and equipment",
            "PaymentsToAcquirePropertyPlantAndEquipment",
            physical_cost,
        );
        let software = subtotal("Capitalized software", "PaymentsToDevelopSoftware", "10");
        let investing = subtotal(
            "Cash (used for) provided by investing activities - continuing operations",
            &format!("NetCashProvidedByUsedInInvestingActivities{suffix}"),
            "80",
        );
        let financing = subtotal(
            "Financing cash flow from continuing operations",
            &format!("NetCashProvidedByUsedInFinancingActivities{suffix}"),
            "20",
        );
        format!(
            r#"<xbrli:context id="ann"><xbrli:entity><xbrli:identifier scheme="http://www.sec.gov/CIK">{cik}</xbrli:identifier></xbrli:entity><xbrli:period><xbrli:startDate>{start}</xbrli:startDate><xbrli:endDate>{end}</xbrli:endDate></xbrli:period></xbrli:context>
            <xbrli:unit id="USD"><xbrli:measure>iso4217:USD</xbrli:measure></xbrli:unit>
            <h1>Consolidated statements of cash flows</h1>
            <table>{op}{capex}{software}{investing}{financing}</table>"#
        )
    }

    #[test]
    fn exact_filed_comparative_recovers_only_the_proven_scope() {
        let newer = index("0000000001-26-000002", "2026-02-20");
        let earlier = index("0000000001-25-000001", "2025-02-20");
        let reference = "sec/Archives/edgar/data/1/000000000126000002/report.htm";
        let body = RawPayload::new(
            reference,
            Dataset::AnnualReport,
            Some("cik:0000000001".into()),
            "2026-02-20T00:00:00Z",
            primary_cash_html("0000000001", true, "70").into_bytes(),
        );
        assert!(body.is_ok());
        let Ok(body) = body else { return };
        let filings = [newer, earlier.clone()];
        let source = [body];
        let Ok(docs) = super::super::documents::filing_documents(
            "0000000001",
            "cik:0000000001",
            &filings,
            &source,
            "2026-12-07",
        ) else {
            panic!("filing_documents should succeed");
        };
        let ends = std::collections::BTreeSet::from(["2024-12-31", "2025-12-31"]);
        let data = AnnualCashFlowEvidence::collect(&docs, "0000000001", &ends);
        let old = FilingChoice::from(&earlier);
        let anchor = AnnualFlowAnchor {
            filing: &old,
            currency: Some("USD"),
            start: Some("2024-01-01"),
            continuing_operating_cash: Some(Decimal::from(100)),
        };
        let different_start = AnnualFlowAnchor {
            start: Some("2024-02-01"),
            ..anchor
        };
        let different_cash_scope = AnnualFlowAnchor {
            continuing_operating_cash: Some(Decimal::from(200)),
            ..anchor
        };
        assert!(
            data.field(
                "continuingCapitalExpenditure",
                "2024-12-31",
                &different_cash_scope,
                true
            )
            .is_none()
        );

        assert_eq!(
            data.field("continuingCapitalExpenditure", "2024-12-31", &anchor, true)
                .map(|fact| fact.amount),
            Some(Decimal::from(-80))
        );
        assert_eq!(
            data.field("operatingCashFlow", "2024-12-31", &anchor, true)
                .map(|fact| fact.amount),
            None
        );
        assert_eq!(
            data.field(
                "continuingOperatingCashFlow",
                "2024-12-31",
                &different_start,
                true
            )
            .map(|fact| fact.amount),
            None
        );
        let wrong_issuer = AnnualCashFlowEvidence::collect(&docs, "0000002222", &ends);
        assert!(
            wrong_issuer
                .field("continuingCapitalExpenditure", "2024-12-31", &anchor, true)
                .is_none()
        );
    }
}
