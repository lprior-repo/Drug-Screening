//! Group-specific source checks for filing-extraction qualification.
//!
//! The checks are intentionally limited to the required Light annual
//! description and Deep Filter 5 risk evidence. They reject navigation,
//! references, and unrelated note headings without a fixed excerpt-length rule.

use crate::error::{Error, Result};

use super::{EvidencePack, EvidenceSection};

pub(super) fn validate_pack(pack: &EvidencePack) -> Result<()> {
    let annual_sections: Vec<&EvidenceSection> = pack
        .sections
        .iter()
        .filter(|section| section.source == "annual_report" && source_is_bound(pack, section))
        .collect();
    validate_sections(&pack.stage, &pack.scope_filters, &annual_sections)
}

pub(super) fn validate_sections(
    stage: &str,
    filters: &[u8],
    annual_sections: &[&EvidenceSection],
) -> Result<()> {
    if stage == "light"
        && !annual_sections
            .iter()
            .any(|section| super::light_business_description_candidate(section))
    {
        return Err(Error::NotFound(
            "Light pack lacks a substantive annual-report business description".into(),
        ));
    }
    if stage == "deep"
        && filters == [5]
        && !annual_sections.iter().any(|section| is_deep5_body(section))
    {
        return Err(Error::NotFound(
            "Deep Filter 5 lacks a substantive annual-report body section".into(),
        ));
    }
    Ok(())
}

pub(super) fn pack_is_acceptable(pack: &EvidencePack) -> bool {
    validate_pack(pack).is_ok()
}

fn source_is_bound(pack: &EvidencePack, section: &EvidenceSection) -> bool {
    !section.source_reference.is_empty()
        && pack.source_refs.iter().any(|source| {
            matches!(
                source.kind.as_str(),
                "annual_report" | "annual_report_amendment"
            ) && source.reference == section.source_reference
        })
}

pub(super) fn is_business_description(section: &EvidenceSection) -> bool {
    let title = normalize(&section.title);
    let canonical_item1_business = title.starts_with("item 1") && title.contains("business");
    let business_title = canonical_item1_business
        || [
            "business",
            "product",
            "service",
            "segment",
            "line of business",
            "overview",
            "operation",
            "customer",
        ]
        .iter()
        .any(|term| title.contains(term));
    let excluded_title = [
        "audit",
        "divestiture",
        "acquisition",
        "business combination",
        "debt",
        "commitment",
        "legal proceeding",
        "risk factor",
        "financial statement",
        "note ",
        "commitments",
        "incorporated by reference",
        "glossary",
        "definition",
        "purchase agreement",
    ]
    .iter()
    .any(|term| title.contains(term));
    if !business_title || excluded_title || is_toc_title(&title) {
        return false;
    }
    let body = narrative_body(section);
    let text = normalize(body);
    let action = has_any_word(
        &text,
        &[
            "provide",
            "provides",
            "provided",
            "offering",
            "offers",
            "offered",
            "design",
            "designs",
            "designed",
            "develop",
            "develops",
            "developed",
            "manufacture",
            "manufactures",
            "manufactured",
            "produce",
            "produces",
            "produced",
            "sell",
            "sells",
            "sold",
            "distribute",
            "distributes",
            "distributed",
            "deliver",
            "delivers",
            "delivered",
            "serve",
            "serves",
            "served",
            "serving",
            "operate",
            "operates",
            "operated",
            "supply",
            "supplies",
            "supplied",
            "support",
            "supports",
            "supported",
            "make",
            "makes",
            "made",
            "engage",
            "engages",
            "engaged",
            "consist",
            "consists",
            "include",
            "includes",
            "included",
            "is",
            "are",
            "was",
            "were",
            "build",
            "builds",
            "built",
            "create",
            "creates",
            "created",
            "manages",
            "manage",
            "managed",
        ],
    ) || text.contains("provider of");
    let offering = [
        "product",
        "service",
        "platform",
        "software",
        "solution",
        "customer",
        "segment",
        "brand",
        "device",
        "equipment",
        "technology",
        "investment servicing",
        "investment management",
        "pharmaceutical distribution",
        "pharmac",
        "drug",
        "healthcare",
        "medical",
        "cloud",
        "businesses",
        "pharmacies",
        "applications",
        "institutional clients",
        "aerospace",
        "insurance",
        "bank",
        "energy",
        "power",
        "utility",
        "oil",
        "gas",
        "chemical",
        "construction",
        "material",
        "food",
        "beverage",
        "transport",
        "aircraft",
        "defense",
        "retail",
        "consumer",
        "semiconductor",
        "data",
        "network",
        "telecommunication",
        "real estate",
        "property",
        "resort",
        "hotel",
        "financial services",
        "industry",
        "infrastructure",
        "sales",
        "revenue",
        "office",
        "homes",
        "electric",
        "media",
        "entertainment",
        "household",
        "water",
        "industrial",
        "vehicles",
        "automotive",
        "internet",
        "mortgage",
        "credit",
        "trust",
        "securities",
        "fund",
        "asset",
        "capital",
        "portfolio",
        "distribution",
        "chain",
        "building",
        "hospital",
        "manufacturing",
        "offerings",
        "seller",
        "manufacturing partner",
        "design and build",
    ]
    .iter()
    .any(|term| text.contains(term));
    let definition_only = [
        "in this report",
        "for purposes of this report",
        "the term ",
        "means the corporation",
        "unless the context otherwise requires",
        "forward-looking statement",
    ]
    .iter()
    .any(|term| text.contains(term));
    let mission_only = text.contains("mission")
        && !has_any_word(
            &text,
            &[
                "provide",
                "offers",
                "designs",
                "develops",
                "manufactures",
                "produces",
                "sells",
                "distributes",
                "delivers",
                "serves",
                "operates",
                "supplies",
                "supports",
                "builds",
                "creates",
                "manages",
                "markets",
                "license",
                "licenses",
            ],
        );
    let narrative = !body.trim().is_empty()
        && !definition_only
        && !mission_only
        && !reference_dominated_body(body);
    let structured_business_heading = [
        "business",
        "business segments",
        "our customers",
        "services",
        "overview",
    ]
    .iter()
    .any(|candidate| title.trim() == *candidate || title.ends_with(candidate));
    narrative && (canonical_item1_business || (action && offering) || structured_business_heading)
}

fn is_deep5_body(section: &EvidenceSection) -> bool {
    let title = normalize(&section.title);
    let relevant_title = [
        "risk",
        "competition",
        "competitive",
        "technology",
        "customer",
        "industry",
        "management",
        "legal",
    ]
    .iter()
    .any(|term| title.contains(term));
    if !relevant_title || is_toc_title(&title) {
        return false;
    }
    let body = narrative_body(section);
    if body.is_empty() || normalize(body).contains("table of contents") {
        return false;
    }
    let narrative_lines: Vec<&str> = body
        .lines()
        .filter(|line| !line.trim().is_empty() && !is_reference_line(line))
        .collect();
    if narrative_lines.is_empty() {
        return false;
    }
    let narrative = normalize(&narrative_lines.join(" "));
    let customer_metric = (narrative.contains("customer") || narrative.contains("client"))
        && (narrative.contains("accounted for")
            || narrative.contains("concentration")
            || narrative.contains("largest customer")
            || narrative.contains("significant customer"))
        && (narrative.contains('%')
            || narrative.contains("percent")
            || narrative.contains("concentr"));
    let mechanism = [
        "competit",
        "technology",
        "price",
        "volatil",
        "supplier",
        "market",
        "recession",
        "regulat",
        "lawsuit",
        "litigat",
        "cyber",
        "product",
        "execution",
        "capital",
        "interest rate",
        "demand",
        "loss",
        "estimat",
        "concentration",
        "fraud",
        "margin",
        "financ",
        "commodity",
        "raw material",
        "credit",
        "safety",
        "environment",
        "oil and gas",
        "pricing",
    ]
    .iter()
    .any(|term| narrative.contains(term));
    let impact = [
        "risk",
        "expos",
        "may",
        "might",
        "could",
        "can ",
        "adverse",
        "affect",
        "impact",
        "reduce",
        "declin",
        "decreas",
        "hurt",
        "damage",
        "disrupt",
        "loss",
        "vulnerab",
        "sensitive",
        "pressure",
        "below",
        "less than",
        "percent",
        "%",
        "not exceed",
        "subject to",
        "depend",
        "impair",
        "delay",
        "increase costs",
    ]
    .iter()
    .any(|term| narrative.contains(term));
    (mechanism || customer_metric) && impact && !reference_dominated_body(body)
}

fn is_toc_title(title: &str) -> bool {
    title.contains("table of contents") || title.trim() == "contents"
}

fn reference_dominated_body(body: &str) -> bool {
    if body.is_empty() || normalize(body).contains("table of contents") {
        return true;
    }
    let mut word_count = 0usize;
    let mut reference_words = 0usize;
    let mut reference_lines = 0usize;
    for line in body.lines().filter(|line| !line.trim().is_empty()) {
        let words = line.split_whitespace().count();
        word_count = word_count.saturating_add(words);
        if is_reference_line(line) {
            reference_words = reference_words.saturating_add(words);
            reference_lines = reference_lines.saturating_add(1);
        }
    }
    reference_lines > 0 && (reference_words.saturating_mul(2) >= word_count || reference_lines >= 2)
}

fn is_reference_line(line: &str) -> bool {
    let lower = line.trim().to_ascii_lowercase();
    let item_reference = lower.contains("item ")
        && (lower.contains("see ")
            || lower.contains("refer")
            || lower.contains("page ")
            || lower.contains("......")
            || lower.contains("...."));
    let page_leader = (lower.contains("....") || lower.contains("……"))
        && lower
            .split_whitespace()
            .last()
            .is_some_and(|last| last.chars().all(|character| character.is_ascii_digit()));
    let explicit_reference = lower.starts_with("see ")
        || lower.starts_with("refer to ")
        || lower.starts_with("for more information, see ")
        || lower.starts_with("see item ")
        || lower.starts_with("refer to item ")
        || lower.starts_with("refer to note ")
        || lower.starts_with("see note ")
        || lower.starts_with("see also ")
        || lower.starts_with("incorporated by reference")
        || lower.contains("incorporated by reference");
    let pages_index = lower.starts_with("page ") || lower.starts_with("pages ");
    item_reference || page_leader || explicit_reference || pages_index
}

fn narrative_body(section: &EvidenceSection) -> &str {
    let mut lines = section.text.lines();
    if lines
        .next()
        .is_some_and(|line| line.trim_start().starts_with('#'))
    {
        // Observe but do not rewrite the original excerpt or source offsets.
        let offset = section
            .text
            .find('\n')
            .map_or(section.text.len(), |index| index + 1);
        section.text.get(offset..).unwrap_or("")
    } else {
        &section.text
    }
}

fn has_any_word(text: &str, expected: &[&str]) -> bool {
    text.split(|character: char| !character.is_alphanumeric())
        .any(|word| expected.contains(&word))
}

fn normalize(value: &str) -> String {
    value.to_ascii_lowercase()
}
