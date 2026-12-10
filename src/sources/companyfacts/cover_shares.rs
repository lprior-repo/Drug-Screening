//! Separate legal class counts and listing identifiers from an SEC cover.
use std::collections::{BTreeMap, BTreeSet};

use rust_decimal::Decimal;

use crate::model::{SecClassEconomicParity, SecClassShares, SecFactState, SecFactValue};

use super::{
    balance_html::{attribute, inline_amount, rendered_text, valid_identifier},
    documents::FilingDocument,
    parse_date,
};

const STOCK_AXIS: &str = "us-gaap:StatementClassOfStockAxis";
const COVER_CONCEPT: &str = "dei:EntityCommonStockSharesOutstanding";
const MAX_COVER_CLASSES: usize = 32;

#[derive(Default)]
pub(super) struct CoverEvidence {
    pub(super) classes: Vec<SecClassShares>,
    pub(super) complete: bool,
    pub(super) parity: Option<SecClassEconomicParity>,
}

impl CoverEvidence {
    pub(super) fn sole_outstanding_common(&self) -> Option<(String, SecFactValue)> {
        if !self.complete {
            return None;
        }
        let mut positive = self
            .classes
            .iter()
            .filter(|class| class.is_common && class.shares > Decimal::ZERO);
        let share = positive.next()?;
        if positive.next().is_some() {
            return None;
        }
        Some((share.shares_as_of.clone(), SecFactValue {
            state: SecFactState::Value, amount: Some(share.shares), unit: "shares".into(),
            concepts: vec!["EntityCommonStockSharesOutstanding".into()],
            locations: self.classes.iter().filter(|class| class.is_common).flat_map(|class| class.locations.iter().cloned()).collect(),
            start_date: None, reason: None,
            transformations: vec!["exact SEC cover identifies only one common share class with nonzero outstanding shares".into()],
        }))
    }
}

#[derive(Clone, Copy)]
struct Context<'a> {
    date: Option<&'a str>,
    scope: ContextScope<'a>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ContextScope<'a> {
    Issuer,
    Class(&'a str),
    Other,
}

#[derive(Default)]
struct Listing<'a> {
    ticker: Option<(String, &'a str)>,
    title: Option<(String, &'a str)>,
    conflict: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ClassKind {
    Common,
    Nonvoting,
    Labeled(String),
    Convertible,
    Preferred,
}

pub(super) fn extract(document: &FilingDocument<'_>, cik: &str, period_end: &str) -> CoverEvidence {
    let contexts = contexts(document.html, cik);
    let units = shares_units(document.html);
    let mut book = BTreeMap::<&str, SecClassShares>::new();
    let mut conflicts = BTreeSet::new();
    let mut complete = true;
    for (tag, body) in elements(document.html, "<ix:nonFraction ", "</ix:nonFraction>") {
        if attribute(tag, "name") != Some(COVER_CONCEPT) {
            continue;
        }
        let Some(context) = attribute(tag, "contextRef").and_then(|id| contexts.get(id)) else {
            complete = false;
            continue;
        };
        let Some(date) = context.date else {
            complete = false;
            continue;
        };
        if date < period_end || date > document.filing.filing_date.as_str() {
            complete = false;
            continue;
        }
        let ContextScope::Class(member) = context.scope else {
            if context.scope == ContextScope::Other
                && cover_amount(tag, body) != Some(Decimal::ZERO)
            {
                complete = false;
            }
            continue;
        };
        let parsed = attribute(tag, "id")
            .filter(|id| valid_identifier(id))
            .zip(cover_amount(tag, body));
        let (Some((id, shares)), Some(kind)) = (parsed, member_kind(member)) else {
            complete = false;
            continue;
        };
        if !attribute(tag, "unitRef").is_some_and(|unit| units.contains(unit))
            || shares < Decimal::ZERO
            || !shares.fract().is_zero()
        {
            complete = false;
            continue;
        }
        let precision = attribute(tag, "decimals")
            .filter(|value| *value == "INF" || value.parse::<i16>().is_ok())
            .map(str::to_owned);
        let fact = SecClassShares {
            member: member.into(),
            shares,
            shares_as_of: date.into(),
            precision,
            is_common: kind != ClassKind::Preferred,
            ticker: None,
            title: None,
            locations: vec![locator(&document.hash, id)],
        };
        match book.entry(member) {
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(fact);
            }
            std::collections::btree_map::Entry::Occupied(mut entry) => {
                let prior = entry.get_mut();
                if prior.shares != fact.shares
                    || prior.shares_as_of != fact.shares_as_of
                    || prior.precision != fact.precision
                {
                    conflicts.insert(member);
                    complete = false;
                } else {
                    prior.locations.extend(fact.locations);
                }
            }
        }
    }
    if book.len() > MAX_COVER_CLASSES {
        return CoverEvidence::default();
    }
    let mut classes = book
        .into_iter()
        .filter_map(|(member, fact)| (!conflicts.contains(member)).then_some(fact))
        .collect::<Vec<_>>();
    if classes.is_empty() {
        return CoverEvidence::default();
    }
    let expected_date = classes.first().map(|class| class.shares_as_of.as_str());
    complete &= classes
        .iter()
        .all(|class| Some(class.shares_as_of.as_str()) == expected_date);
    complete &= bind_listings(document, &contexts, &mut classes);
    let parity = economic_parity(document, &classes);
    CoverEvidence {
        classes,
        complete,
        parity,
    }
}

fn contexts<'a>(html: &'a str, cik: &str) -> BTreeMap<&'a str, Context<'a>> {
    elements(html, "<xbrli:context ", "</xbrli:context>")
        .filter_map(|(tag, body)| {
            let id = attribute(tag, "id")?;
            let (_, identifier) = body.split_once("<xbrli:identifier")?;
            let (_, identifier) = identifier.split_once('>')?;
            let (identifier, _) = identifier.split_once("</xbrli:identifier>")?;
            if identifier.trim().trim_start_matches('0') != cik.trim_start_matches('0') {
                return None;
            }
            let date = body
                .split_once("<xbrli:instant>")
                .and_then(|(_, body)| body.split_once("</xbrli:instant>"))
                .map(|(date, _)| date.trim())
                .filter(|date| parse_date(date).is_ok());
            let mut dimensions =
                elements(body, "<xbrldi:explicitMember ", "</xbrldi:explicitMember>");
            let scope = match (dimensions.next(), dimensions.next()) {
                (Some((dimension, value)), None)
                    if attribute(dimension, "dimension") == Some(STOCK_AXIS)
                        && !body.contains("<xbrldi:typedMember") =>
                {
                    ContextScope::Class(value.trim())
                }
                (None, None)
                    if !body.contains("<xbrli:segment") && !body.contains("<xbrli:scenario") =>
                {
                    ContextScope::Issuer
                }
                _ => ContextScope::Other,
            };
            Some((id, Context { date, scope }))
        })
        .collect()
}

fn shares_units(html: &str) -> BTreeSet<&str> {
    elements(html, "<xbrli:unit ", "</xbrli:unit>")
        .filter_map(|(tag, body)| {
            if body.contains("<xbrli:divide") {
                return None;
            }
            let (_, body) = body.split_once("<xbrli:measure>")?;
            let (measure, _) = body.split_once("</xbrli:measure>")?;
            let id = attribute(tag, "id")?;
            (measure.trim() == "xbrli:shares" && valid_identifier(id)).then_some(id)
        })
        .collect()
}

fn elements<'a, 'pattern>(
    html: &'a str,
    start: &'pattern str,
    end: &'pattern str,
) -> impl Iterator<Item = (&'a str, &'a str)> + 'pattern
where
    'a: 'pattern,
{
    html.split(start).skip(1).filter_map(move |chunk| {
        let (tag, rest) = chunk.split_once('>')?;
        let (body, _) = rest.split_once(end)?;
        Some((tag, body))
    })
}

fn locator(hash: &str, id: &str) -> String {
    format!("sec-inline:{hash}#{id}")
}

fn cover_amount(tag: &str, body: &str) -> Option<Decimal> {
    if attribute(tag, "xsi:nil") == Some("true") {
        return None;
    }
    if matches!(
        attribute(tag, "format"),
        Some(
            "ixt-sec:numwordsen" | "ixt-sec:num-words-en" | "ixt:fixed-zero" | "ixt-sec:fixed-zero"
        )
    ) && matches!(
        body.trim().to_ascii_lowercase().as_str(),
        "no" | "none" | "zero"
    ) {
        return Some(Decimal::ZERO);
    }
    inline_amount(tag, body)
}

fn bind_listings(
    document: &FilingDocument<'_>,
    contexts: &BTreeMap<&str, Context<'_>>,
    classes: &mut [SecClassShares],
) -> bool {
    let mut tagged = BTreeMap::<&str, Listing>::new();
    for (tag, content) in elements(document.html, "<ix:nonNumeric ", "</ix:nonNumeric>") {
        let Some(name) = attribute(tag, "name") else {
            continue;
        };
        if !matches!(name, "dei:TradingSymbol" | "dei:Security12bTitle") {
            continue;
        }
        let Some(context) =
            attribute(tag, "contextRef").filter(|context| contexts.contains_key(context))
        else {
            continue;
        };
        let Some(id) = attribute(tag, "id").filter(|id| valid_identifier(id)) else {
            continue;
        };
        let acc = tagged.entry(context).or_default();
        if name == "dei:TradingSymbol" {
            let symbol = rendered_text(content).to_ascii_uppercase();
            if symbol.is_empty()
                || symbol.len() > 24
                || !symbol.bytes().all(|b| {
                    b.is_ascii_uppercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-')
                })
            {
                continue;
            }
            acc.conflict |= acc.ticker.as_ref().is_some_and(|prior| prior.0 != symbol);
            acc.ticker = Some((symbol, id));
        } else {
            let name = rendered_text(content);
            acc.conflict |= acc.title.as_ref().is_some_and(|prior| prior.0 != name);
            acc.title = Some((name, id));
        }
    }
    let mut verified = true;
    let mut conflicts = BTreeSet::new();
    for (context, listed) in tagged {
        let Some((symbol, symbol_id)) = listed.ticker else {
            continue;
        };
        let Some((title, title_id)) = listed.title else {
            continue;
        };
        let Some(kind) = title_kind(&title) else {
            continue;
        };
        if listed.conflict {
            verified = false;
            continue;
        }
        let exact = contexts
            .get(context)
            .and_then(|context| match context.scope {
                ContextScope::Class(member) => Some(member),
                _ => None,
            });
        let by_exact = exact.filter(|member| classes.iter().any(|class| class.member == *member));
        let mut candidates = classes.iter_mut().filter(|class| {
            if let Some(member) = by_exact {
                return class.member == member;
            }
            member_kind(&class.member).is_some_and(|actual| actual == kind)
        });
        let Some(class) = candidates.next() else {
            verified &= kind == ClassKind::Preferred;
            continue;
        };
        if candidates.next().is_some()
            || class.is_common != (kind != ClassKind::Preferred)
            || conflicts.contains(&class.member)
        {
            verified = false;
            continue;
        }
        if class.ticker.as_deref().is_some_and(|prior| prior != symbol) {
            verified = false;
            conflicts.insert(class.member.clone());
            class.ticker = None;
            class.title = None;
            continue;
        }
        class.ticker = Some(symbol);
        class.title = Some(title);
        class.locations.push(locator(&document.hash, symbol_id));
        class.locations.push(locator(&document.hash, title_id));
    }
    verified
        && classes
            .iter()
            .any(|class| class.is_common && class.ticker.is_some())
}

fn member_kind(member: &str) -> Option<ClassKind> {
    let name = member
        .split_once(':')?
        .1
        .strip_suffix("Member")?
        .to_ascii_lowercase();
    if name.contains("preferred") {
        return Some(ClassKind::Preferred);
    }
    if name.contains("nonvotingcommonstock") {
        return Some(ClassKind::Nonvoting);
    }
    if name == "commonstock" || name == "commonstockclassundefined" {
        return Some(ClassKind::Common);
    }
    if name == "convertiblecommonstock" {
        return Some(ClassKind::Convertible);
    }
    if let Some(rest) = name.strip_prefix("commonclass") {
        return class_code(rest).map(ClassKind::Labeled);
    }
    if let Some(rest) = name.strip_prefix("class") {
        if let Some((suffix, _)) = rest.split_once("commonstockclass") {
            return class_code(rest.split_once("commonstockclass")?.1)
                .or_else(|| class_code(suffix))
                .map(ClassKind::Labeled);
        }
        let end = rest
            .find("commonstock")
            .or_else(|| rest.find("ordinaryshares"))?;
        return class_code(rest.get(..end)?).map(ClassKind::Labeled);
    }
    None
}

fn class_code(value: &str) -> Option<String> {
    let mut letters = value.bytes();
    let first = letters.next()?;
    (first.is_ascii_lowercase() && letters.all(|byte| byte.is_ascii_digit()) && value.len() <= 4)
        .then(|| value.to_owned())
}

fn title_kind(text: &str) -> Option<ClassKind> {
    if text.contains("preferred stock") || text.contains("preference shares") {
        return Some(ClassKind::Preferred);
    }
    if [
        "warrant",
        "notes",
        "debenture",
        "convertible into",
        "depositary",
        "units",
    ]
    .iter()
    .any(|word| text.contains(word))
    {
        return None;
    }
    if !text.contains("common stock") && !text.contains("ordinary shares") {
        return None;
    }
    if text.contains("non-voting") || text.contains("nonvoting") {
        return Some(ClassKind::Nonvoting);
    }
    if let Some((_, rest)) = text.split_once("class ") {
        let code = rest.split(|ch: char| !ch.is_ascii_alphanumeric()).next()?;
        return class_code(code).map(ClassKind::Labeled);
    }
    Some(ClassKind::Common)
}

fn economic_parity(
    document: &FilingDocument<'_>,
    classes: &[SecClassShares],
) -> Option<SecClassEconomicParity> {
    let html = document.html.to_ascii_lowercase();
    let positions = [
        "identical",
        "same economic rights",
        "equal per-share distributions",
        "pari passu",
    ];
    let mut proofs = positions
        .iter()
        .flat_map(|marker| html.match_indices(marker).take(256))
        .filter_map(|(offset, _)| {
            let mut begin = offset.saturating_sub(1_800);
            let mut end = html.len().min(offset.saturating_add(1_800));
            while !html.is_char_boundary(begin) {
                begin = begin.checked_add(1)?;
            }
            while !html.is_char_boundary(end) {
                end = end.checked_sub(1)?;
            }
            let plain = rendered_text(html.get(begin..end)?);
            plain.split(". ").find_map(|sentence| {
                let members = parity_members(sentence, classes)?;
                Some(SecClassEconomicParity {
                    members,
                    location: locator(&document.hash, &format!("text-byte-{offset}")),
                    statement: sentence.into(),
                })
            })
        })
        .collect::<Vec<_>>();
    proofs.sort_by(|first, second| {
        second
            .members
            .len()
            .cmp(&first.members.len())
            .then_with(|| first.location.cmp(&second.location))
    });
    proofs.into_iter().next()
}

fn parity_members(sentence: &str, classes: &[SecClassShares]) -> Option<Vec<String>> {
    if !sentence.contains("common stock")
        && !sentence.contains("common shares")
        && !sentence.contains("ordinary shares")
    {
        return None;
    }
    if sentence.len() > 650
        || [
            " will ",
            " would ",
            "proposed",
            "unless",
            "preferred stock",
            "warrants",
            "do not",
            "does not",
            "not identical",
            "not entitled",
            "may have different",
            "different dividend",
            "different liquidation",
            "unequal",
        ]
        .iter()
        .any(|word| sentence.contains(word))
    {
        return None;
    }
    let all = sentence.contains("all shares of common stock")
        || sentence.contains("all classes of common stock");
    let direct = (sentence.contains("identical")
        || sentence.contains("equal per-share distributions")
        || sentence.contains("pari passu"))
        && sentence.contains("dividend")
        && sentence.contains("liquidation");
    let economic = sentence.contains("has the same economic rights as")
        || sentence.contains("have the same economic rights as");
    let exceptions = [
        "are identical, except",
        "are identical except",
        "have identical rights, except",
        "have identical rights except",
    ];
    let equivalent_except = exceptions
        .iter()
        .find_map(|phrase| {
            sentence
                .split_once(phrase)
                .map(|(_, exceptions)| exceptions)
        })
        .is_some_and(|exceptions| {
            let allowed = [
                "with",
                "respect",
                "to",
                "certain",
                "voting",
                "transfer",
                "and",
                "conversion",
                "rights",
                "powers",
                "as",
                "regards",
                "only",
                "differences",
                "in",
                "the",
                "solely",
                "their",
            ];
            let words = exceptions
                .split(|char: char| !char.is_ascii_alphabetic())
                .filter(|word| !word.is_empty())
                .collect::<Vec<_>>();
            !words.is_empty()
                && words.iter().all(|word| allowed.contains(word))
                && words.contains(&"voting")
        });
    if !(direct || economic || equivalent_except) {
        return None;
    }
    let words = sentence
        .split(|char: char| !char.is_ascii_alphanumeric() && char != '-')
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>();
    let codes = words
        .windows(2)
        .filter_map(|pair| match pair {
            ["class", code] => class_code(code),
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    let members = classes
        .iter()
        .filter_map(|class| {
            if !class.is_common {
                return None;
            }
            let matched = match member_kind(&class.member)? {
                ClassKind::Labeled(code) => codes.contains(&code),
                ClassKind::Nonvoting => {
                    sentence.contains("non-voting common stock")
                        || sentence.contains("nonvoting common stock")
                }
                ClassKind::Common | ClassKind::Convertible | ClassKind::Preferred => false,
            };
            (all || matched).then(|| class.member.clone())
        })
        .collect::<Vec<_>>();
    (members.len() >= 2).then_some(members)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::{Error, Result};
    use crate::model::{Dataset, FilingEvidence, RawPayload};

    const CIK: &str = "0000000001";
    const ACCESSION: &str = "0000000001-26-000013";
    const REPORT: &str = "2026-09-30";
    const FILED: &str = "2026-11-03";
    const COVER_DATE: &str = "2026-10-25";
    const CLASS_A: &str = "us-gaap:CommonClassAMember";
    const CLASS_B: &str = "us-gaap:CommonClassBMember";

    fn context(id: &str, cik: &str, date: &str, member: Option<&str>) -> String {
        let dimension = member.map_or_else(String::new, |value| format!(r#"<xbrli:segment><xbrldi:explicitMember dimension="{STOCK_AXIS}">{value}</xbrldi:explicitMember></xbrli:segment>"#));
        format!(
            r#"<xbrli:context id="{id}"><xbrli:entity><xbrli:identifier>{cik}</xbrli:identifier>{dimension}</xbrli:entity><xbrli:period><xbrli:instant>{date}</xbrli:instant></xbrli:period></xbrli:context>"#
        )
    }

    fn filing_evidence() -> FilingEvidence {
        FilingEvidence {
            form: "10-Q".into(),
            accession: ACCESSION.into(),
            filing_date: FILED.into(),
            report_date: Some(REPORT.into()),
            primary_document: "issuer.htm".into(),
            items: None,
            amended_annual: false,
            non_reliance: false,
        }
    }

    fn extract_cover(content: String) -> Result<CoverEvidence> {
        let source = format!(
            "sec/Archives/edgar/data/1/{}/issuer.htm",
            ACCESSION.replace('-', "")
        );
        let payloads = [RawPayload::new(
            &source,
            Dataset::QuarterlyReport,
            Some(format!("cik:{CIK}")),
            "2026-12-08T00:00:00Z",
            content.into_bytes(),
        )?];
        let docs = super::super::documents::filing_documents(
            CIK,
            &format!("cik:{CIK}"),
            &[filing_evidence()],
            &payloads,
            "2026-12-07",
        )?;
        let document = docs
            .get(ACCESSION)
            .ok_or_else(|| Error::Integrity("missing synthetic cover document".into()))?;
        Ok(extract(document, CIK, REPORT))
    }

    fn html_cover(
        second_amount: &str,
        second_format: &str,
        title: &str,
        statement: &str,
    ) -> String {
        format!(
            r#"<xbrli:unit id="shares"><xbrli:measure>xbrli:shares</xbrli:measure></xbrli:unit>{}{}{}
            <ix:nonNumeric id="title" contextRef="issuer" name="dei:Security12bTitle"><span>{title}</span></ix:nonNumeric>
            <ix:nonNumeric id="symbol" contextRef="issuer" name="dei:TradingSymbol"><span>STK</span></ix:nonNumeric>
            <ix:nonFraction id="count-a" contextRef="a" unitRef="shares" name="{COVER_CONCEPT}" format="ixt:num-dot-decimal" decimals="0">1,000</ix:nonFraction>
            <ix:nonFraction id="count-b" contextRef="b" unitRef="shares" name="{COVER_CONCEPT}" format="{second_format}" decimals="0">{second_amount}</ix:nonFraction>
            <div>{statement}</div>"#,
            context("issuer", CIK, REPORT, None),
            context("a", CIK, COVER_DATE, Some(CLASS_A)),
            context("b", CIK, COVER_DATE, Some(CLASS_B))
        )
    }

    #[test]
    fn nested_cover_symbols_bind_without_summing_distinct_class_shares() -> Result<()> {
        let text = "The holders of our Class A and Class B common stock have identical liquidation and dividend rights but different voting rights.";
        let cover = extract_cover(html_cover(
            "250",
            "ixt:num-dot-decimal",
            "Class A Common Stock",
            text,
        ))?;
        assert!(cover.complete);
        let listed = cover
            .classes
            .iter()
            .find(|class| class.ticker.as_deref() == Some("STK"))
            .ok_or_else(|| Error::Integrity("missing proven class listing".into()))?;
        assert_eq!(listed.shares, Decimal::from(1_000));
        assert_eq!(listed.shares_as_of, COVER_DATE);
        assert_eq!(listed.member, CLASS_A);
        assert_eq!(listed.locations.len(), 3);
        assert!(cover.sole_outstanding_common().is_none());
        assert_eq!(
            cover.parity.map(|proof| proof.members),
            Some(vec![CLASS_A.into(), CLASS_B.into()])
        );
        Ok(())
    }

    #[test]
    fn sole_positive_class_requires_explicit_other_zero_and_exact_listing() -> Result<()> {
        let pending = "The holders of our Class A and Class B common stock will have identical liquidation and dividend rights.";
        let cover = extract_cover(html_cover(
            "no",
            "ixt-sec:numwordsen",
            "Class A Common Stock",
            pending,
        ))?;
        assert!(cover.complete);
        assert!(cover.parity.is_none());
        assert_eq!(
            cover
                .sole_outstanding_common()
                .and_then(|(_, fact)| fact.amount),
            Some(Decimal::from(1_000))
        );
        let unresolved =
            extract_cover(html_cover("250", "ixt:num-dot-decimal", "Common Stock", ""))?;
        assert!(!unresolved.complete);
        assert!(
            unresolved
                .classes
                .iter()
                .all(|class| class.ticker.is_none())
        );
        let foreign = extract_cover(
            html_cover("250", "ixt:num-dot-decimal", "Class A Common Stock", "").replace(
                "<xbrli:identifier>0000000001</xbrli:identifier>",
                "<xbrli:identifier>0000000002</xbrli:identifier>",
            ),
        )?;
        assert!(foreign.classes.is_empty());
        Ok(())
    }
}
