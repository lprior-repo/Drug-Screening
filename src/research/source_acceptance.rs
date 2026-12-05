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

/// Current-only Deep 1–2 contract. Callers must keep this out of historical
/// assembly/replay paths so saved 0.2.0–0.2.3 behavior remains stable.
pub(super) fn deep12_business_sections_acceptable(annual_sections: &[&EvidenceSection]) -> bool {
    annual_sections
        .iter()
        .any(|section| is_deep12_business_body(section))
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
    let title = normalize_heading(&section.title);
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
            "differentiator",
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
    let text = normalize(&body);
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
        "infrastructure",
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
    .any(|term| contains_term(&text, term));
    let issuer_subject = has_any_word(&text, &["we", "our", "issuer", "company", "its"])
        || has_named_subject_action(&body);
    let definition_intro = [
        "in this report",
        "for purposes of this report",
        "the term ",
        "means the corporation",
        "unless the context otherwise requires",
        "forward-looking statement",
        "the glossary",
        "glossary",
        "definitions of",
        "definition of",
        "abbreviations",
    ]
    .iter()
    .any(|term| text.trim_start().starts_with(term));
    let operating_action = has_any_word(
        &text,
        &[
            "provide",
            "provides",
            "provided",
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
            "licenses",
            "extracts",
            "sold",
            "offered",
            "designed",
            "developed",
            "manufactured",
            "produced",
            "distributed",
            "delivered",
            "operated",
            "supplied",
            "supported",
            "built",
            "created",
            "managed",
            "licensed",
            "producing",
            "selling",
            "operating",
            "serving",
        ],
    );
    let description_after_intro = has_business_description_after_intro(&body);
    let definition_only = definition_intro && !description_after_intro;
    let forward_looking_only = text.contains("forward-looking statement")
        && (text.contains("may differ materially")
            || text.contains("actual results")
            || text.contains("actual outcomes"))
        && !description_after_intro;
    let first_sentence = text.split(['.', '!', '?']).next().unwrap_or("");
    let mission_intro = first_sentence.split_whitespace().take(5).any(|word| {
        word.contains("mission") || word.contains("purpose") || word.contains("vision")
    });
    let mission_only = mission_intro
        && !text.split(['.', '!', '?']).skip(1).any(|sentence| {
            has_any_word(
                sentence,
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
                    "licenses",
                    "sold",
                    "offered",
                    "delivered",
                    "supplied",
                    "supported",
                    "built",
                    "created",
                    "managed",
                    "licensed",
                    "extracts",
                    "producing",
                    "selling",
                    "operating",
                    "serving",
                ],
            ) || [
                "product",
                "service",
                "platform",
                "software",
                "equipment",
                "semiconductor",
                "food",
                "beverage",
                "gas",
                "data",
                "network",
                "technology",
                "customer",
                "segment",
                "distribution",
                "manufacturing",
                "property",
                "real estate",
            ]
            .iter()
            .any(|term| contains_term(sentence, term))
        });
    let purpose_only = (text.trim_start().starts_with("purpose and mission")
        || text.trim_start().starts_with("purpose:"))
        && !(operating_action && offering);
    let transaction_only = [
        "reorganization",
        "vested liabilities",
        "plan of reorganization",
        "court-approved plan",
        "reverse merger",
        "bankruptcy",
        "creditors",
        "settlement agreement",
    ]
    .iter()
    .any(|term| text.contains(term))
        && !has_standalone_business_description(&body);
    let narrative = !is_stub_body(&body)
        && !definition_only
        && !forward_looking_only
        && !mission_only
        && !purpose_only
        && !transaction_only
        && !reference_dominated_body(&body);
    let structured_business_heading = [
        "business",
        "business segments",
        "our customers",
        "services",
        "overview",
        "differentiator",
    ]
    .iter()
    .any(|candidate| title.trim() == *candidate || title.ends_with(candidate));
    narrative
        && (canonical_item1_business
            || (issuer_subject && action && offering)
            || (issuer_subject && structured_business_heading))
}

fn has_named_subject_action(body: &str) -> bool {
    const ACTIONS: &[&str] = &[
        "provide",
        "provides",
        "provided",
        "offer",
        "offers",
        "offered",
        "design",
        "designs",
        "develop",
        "develops",
        "manufacture",
        "manufactures",
        "produce",
        "produces",
        "sell",
        "sells",
        "distribute",
        "distributes",
        "deliver",
        "delivers",
        "serve",
        "serves",
        "operate",
        "operates",
        "supply",
        "supplies",
        "manage",
        "manages",
        "generate",
        "generates",
        "is",
    ];
    body.split("\n\n").any(|paragraph| {
        let words: Vec<&str> = paragraph
            .split(|character: char| !character.is_ascii_alphanumeric())
            .filter(|word| !word.is_empty())
            .collect();
        let mut capitalized = 0usize;
        for word in &words {
            let first = word.chars().next();
            if first.is_some_and(|character| character.is_ascii_uppercase()) {
                capitalized = capitalized.saturating_add(1);
            } else {
                break;
            }
        }
        let acronym_subject = capitalized == 1
            && words.first().is_some_and(|word| {
                word.len() >= 2 && word.bytes().all(|byte| byte.is_ascii_uppercase())
            });
        (capitalized >= 2 || acronym_subject)
            && words
                .get(capitalized)
                .is_some_and(|action| ACTIONS.contains(&action.to_ascii_lowercase().as_str()))
    })
}

fn is_deep5_body(section: &EvidenceSection) -> bool {
    let title = normalize_heading(&section.title);
    let administrative_title = [
        "beneficial owner",
        "ownership",
        "stockholder",
        "shareholder",
        "equity compensation",
    ]
    .iter()
    .any(|term| title.contains(term));
    if administrative_title && !title.contains("risk") {
        return false;
    }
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
    if is_stub_body(&body)
        || numeric_table_dominated(&body)
        || normalize(&body).contains("table of contents")
        || (title.contains("legal proceeding") && contains_incorporation_by_reference(&body))
    {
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
    (mechanism || customer_metric) && impact && !reference_dominated_body(&body)
}

fn is_deep12_business_body(section: &EvidenceSection) -> bool {
    let title = normalize_heading(&section.title);
    let administrative_title = [
        "compensation",
        "ethics",
        "governance",
        "nominee",
        "director",
        "executive officer",
        "human capital",
    ]
    .iter()
    .any(|term| title.contains(term));
    if administrative_title || is_toc_title(&title) {
        return false;
    }

    let business_title = [
        "business",
        "description",
        "product",
        "service",
        "segment",
        "operation",
        "customer",
        "merchant",
        "market",
        "industry",
        "competition",
        "overview",
        "risk",
        "exposure",
    ]
    .iter()
    .any(|term| title.contains(term));
    if !business_title {
        return false;
    }

    let body = narrative_body(section);
    if is_stub_body(&body) || numeric_table_dominated(&body) || reference_dominated_body(&body) {
        return false;
    }
    let text = normalize(&body);
    let issuer_context = has_any_word(
        &text,
        &["we", "our", "company", "issuer", "its", "business"],
    );
    let operating_activity = has_any_word(
        &text,
        &[
            "provide",
            "provides",
            "provided",
            "offer",
            "offers",
            "offered",
            "design",
            "designs",
            "develop",
            "develops",
            "manufacture",
            "manufactures",
            "produce",
            "produces",
            "sell",
            "sells",
            "sold",
            "distribute",
            "distributes",
            "deliver",
            "delivers",
            "serve",
            "serves",
            "operate",
            "operates",
            "supply",
            "supplies",
            "support",
            "supports",
            "connect",
            "connects",
            "facilitate",
            "facilitates",
            "enable",
            "enables",
            "market",
            "markets",
            "license",
            "licenses",
            "manage",
            "manages",
            "generate",
            "generates",
        ],
    );
    let business_economics = [
        "product",
        "service",
        "platform",
        "software",
        "customer",
        "client",
        "merchant",
        "consumer",
        "marketplace",
        "demand",
        "industry",
        "competition",
        "segment",
        "operating model",
        "transaction volume",
        "payment volume",
        "purchase volume",
        "merchant fee",
        "take rate",
        "pricing",
        "sales",
        "advertising",
        "delivery",
        "distribution",
        "equipment",
        "real estate",
        "business model",
    ]
    .iter()
    .any(|term| contains_term(&text, term));
    let tied_risk = (text.contains("risk") || text.contains("exposure"))
        && business_economics
        && [
            "may", "could", "might", "threaten", "reduce", "harm", "disrupt", "pressure",
        ]
        .iter()
        .any(|term| text.contains(term));
    let utility_customer_revenue = contains_term(&text, "customer")
        && has_any_word(&text, &["revenue", "sales"])
        && ["electric", "electricity", "natural gas", "tariff"]
            .iter()
            .any(|term| contains_term(&text, term));
    issuer_context
        && business_economics
        && (operating_activity || tied_risk || utility_customer_revenue)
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
    for line in body.lines().filter(|line| !line.trim().is_empty()) {
        let words = line.split_whitespace().count();
        word_count = word_count.saturating_add(words);
        if is_reference_line(line) {
            reference_words = reference_words.saturating_add(words);
        }
    }
    reference_words > 0 && reference_words == word_count
}

fn is_reference_line(line: &str) -> bool {
    let lower = line.trim().to_ascii_lowercase();
    let item_reference = lower.starts_with("item ")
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

fn narrative_body(section: &EvidenceSection) -> String {
    let mut lines = section.text.lines();
    let first = lines.next().unwrap_or("");
    let first_title = first.trim_start().strip_prefix('#').unwrap_or(first).trim();
    let skip_title =
        first.trim_start().starts_with('#') || normalize(first_title) == normalize(&section.title);
    let content = if skip_title {
        lines.collect::<Vec<_>>().join("\n")
    } else {
        section.text.clone()
    };
    content
        .chars()
        .filter(|character| {
            !matches!(
                character,
                '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{2060}' | '\u{feff}'
            )
        })
        .collect()
}

fn is_stub_body(body: &str) -> bool {
    let nonempty: Vec<String> = body
        .lines()
        .map(|line| normalize(line).trim().to_owned())
        .filter(|line| !line.is_empty())
        .collect();
    nonempty.is_empty()
        || nonempty.iter().all(|line| {
            let normalized = line.trim_matches(|character: char| !character.is_alphanumeric());
            [
                "general",
                "overview",
                "business",
                "contents",
                "summary",
                "continued",
                "page",
                "pages",
                "business overview",
                "our business",
                "executive overview",
                "purpose and mission",
                "purpose",
                "mission",
                "page",
                "pages",
            ]
            .contains(&normalized)
                || (normalized.contains('/') && normalized.ends_with(" strategy"))
                || (normalized.starts_with("business strategy")
                    && normalized.contains('–')
                    && !normalized.contains('.'))
                || (normalized.starts_with("purpose:") && !normalized.contains('.'))
                || normalized.starts_with("index to ")
        })
}

fn has_business_description_after_intro(body: &str) -> bool {
    body.split("\n\n").skip(1).any(|paragraph| {
        let text = normalize(paragraph);
        if [" means ", " refers to ", " defined as ", " abbreviation "]
            .iter()
            .any(|term| text.contains(term))
        {
            return false;
        }
        let subject = has_any_word(&text, &["we", "our", "issuer", "company", "its"]);
        let action = has_any_word(
            &text,
            &[
                "provide",
                "provides",
                "provided",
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
                "operate",
                "operates",
                "operated",
                "supply",
                "supplies",
                "supplied",
                "support",
                "supports",
                "supported",
                "build",
                "builds",
                "built",
                "create",
                "creates",
                "created",
                "manage",
                "manages",
                "managed",
                "market",
                "markets",
                "license",
                "licenses",
                "licensed",
                "extract",
                "extracts",
                "sold",
                "available",
            ],
        );
        let offering = [
            "product",
            "service",
            "platform",
            "software",
            "equipment",
            "insurance",
            "beverage",
            "gas",
            "semiconductor",
            "technology",
            "customer",
            "segment",
            "distribution",
            "channel",
            "store",
            "online",
            "in-home",
            "client",
            "manufacturing",
            "property",
            "real estate",
        ]
        .iter()
        .any(|term| contains_term(&text, term));
        let channel_modes = ["store", "online", "home", "retail", "installation"]
            .iter()
            .filter(|term| contains_term(&text, term))
            .count();
        subject
            && ((action && offering)
                || (offering && contains_term(&text, "channel"))
                || channel_modes >= 2)
    })
}

fn has_standalone_business_description(body: &str) -> bool {
    body.split("\n\n").any(|paragraph| {
        let text = normalize(paragraph);
        let subject = has_any_word(&text, &["we", "our", "issuer", "company", "its"]);
        let action = has_any_word(
            &text,
            &[
                "provide",
                "provides",
                "provided",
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
                "operate",
                "operates",
                "operated",
                "supply",
                "supplies",
                "supplied",
                "support",
                "supports",
                "supported",
                "build",
                "builds",
                "built",
                "create",
                "creates",
                "created",
                "manage",
                "manages",
                "managed",
                "market",
                "markets",
                "license",
                "licenses",
                "licensed",
                "extract",
                "extracts",
                "available",
            ],
        );
        let offering = [
            "product",
            "service",
            "platform",
            "software",
            "equipment",
            "automotive",
            "industrial",
            "technology",
            "customer",
            "segment",
            "distribution",
            "manufacturing",
            "property",
            "real estate",
        ]
        .iter()
        .any(|term| contains_term(&text, term));
        subject && action && offering
    })
}

fn numeric_table_dominated(body: &str) -> bool {
    let mut nonempty_lines = 0usize;
    let mut numeric_lines = 0usize;
    for line in body.lines().filter(|line| !line.trim().is_empty()) {
        nonempty_lines = nonempty_lines.saturating_add(1);
        let words: Vec<&str> = line.split_whitespace().collect();
        let has_digit = line.chars().any(|character| character.is_ascii_digit());
        let alphabetic_words = words
            .iter()
            .filter(|word| word.chars().any(char::is_alphabetic))
            .count();
        if (has_digit || line.contains('%') || line.contains('$')) && alphabetic_words <= 4 {
            numeric_lines = numeric_lines.saturating_add(1);
        }
    }
    nonempty_lines > 1 && numeric_lines.saturating_mul(2) >= nonempty_lines
}

fn has_any_word(text: &str, expected: &[&str]) -> bool {
    text.split(|character: char| !character.is_alphanumeric())
        .any(|word| expected.contains(&word))
}

fn contains_term(text: &str, term: &str) -> bool {
    let words: Vec<&str> = text
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    let expected: Vec<&str> = term.split_whitespace().collect();
    !expected.is_empty()
        && words.windows(expected.len()).any(|window| {
            window
                .iter()
                .zip(&expected)
                .all(|(actual, expected)| actual.starts_with(expected))
        })
}

fn normalize(value: &str) -> String {
    value.to_ascii_lowercase()
}

fn normalize_heading(value: &str) -> String {
    normalize(value)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn contains_incorporation_by_reference(body: &str) -> bool {
    let normalized = normalize(body);
    let words: Vec<&str> = normalized
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    words.iter().enumerate().any(|(index, word)| {
        word.starts_with("incorporat")
            && words
                .get(index.saturating_add(1)..index.saturating_add(17).min(words.len()))
                .is_some_and(|between| {
                    between
                        .iter()
                        .position(|word| *word == "by")
                        .is_some_and(|by_index| {
                            between
                                .get(by_index.saturating_add(1)..)
                                .is_some_and(|after_by| {
                                    after_by.iter().any(|word| word.starts_with("reference"))
                                })
                        })
                })
    })
}

#[cfg(test)]
mod tests {
    use super::is_business_description;
    use crate::research::EvidenceSection;

    fn section(title: &str, text: &str) -> EvidenceSection {
        EvidenceSection {
            title: title.into(),
            start_line: 1,
            end_line: 1,
            source: "annual_report".into(),
            source_reference: "test/annual.htm".into(),
            text: text.into(),
        }
    }

    #[test]
    fn strips_duplicate_titles_and_format_only_bodies() {
        assert!(!is_business_description(&section(
            "Overview",
            "Overview\n\u{200b}\u{feff}"
        )));
        assert!(!is_business_description(&section(
            "Item 1. Business",
            "Item 1. Business\nDefinitions of Abbreviations\nABC means a filing term."
        )));
        assert!(is_business_description(&section(
            "Item 1. Business",
            "Item 1. Business\nThe company sells beverage products to retail customers."
        )));
        assert!(is_business_description(&section(
            "Differentiators",
            "Differentiators\nThe company provides data analytics services to insurance customers."
        )));
        assert!(is_business_description(&section(
            "Lines of Business",
            "Lines of Business\nState Street provides investment servicing and investment management to institutional customers."
        )));
        assert!(!is_business_description(&section(
            "Shorter Product Development Cycles",
            "Shorter Product Development Cycles\nRapid product and technology changes can shorten product development cycles across the automotive industry. Suppliers may face costs and design changes as vehicle platforms evolve."
        )));
        assert!(is_business_description(&section(
            "Product Development",
            "Product Development\nOur company designs and sells automotive control products to vehicle manufacturers and provides related engineering services."
        )));
        assert!(!is_business_description(&section(
            "Executive Overview",
            "Executive Overview\nOur Business"
        )));
        assert!(!is_business_description(&section(
            "Item 1. Business",
            "Item 1. Business\nAptiv completed a court-approved plan of reorganization, vested liabilities in a debtor entity, and stated that automotive operations were unchanged."
        )));
        assert!(is_business_description(&section(
            "Item 1. Business",
            "Item 1. Business\nAptiv completed a court-approved plan of reorganization and vested liabilities in a debtor entity.\n\nAptiv is a global industrial technology company. We deliver software and products to automotive customers around the world."
        )));
    }

    #[test]
    fn deep5_rejects_spaced_incorporation_reference_and_admin_tables() {
        assert!(!super::is_deep5_body(&section(
            "Item 3.    Legal Proceedings",
            "Item 3. Legal Proceedings\nThat information is incorporated into this report by reference."
        )));
        assert!(!super::is_deep5_body(&section(
            "Item 12. Security Ownership of Beneficial Owners and Management",
            "Item 12. Security Ownership\nCommon stock 1,250,000\nOptions 75,000\nRestricted units 14,000"
        )));
        assert!(super::is_deep5_body(&section(
            "Litigation Risk",
            "Litigation and product liability claims could disrupt product sales, increase costs, and harm our customer relationships."
        )));
    }

    #[test]
    fn deep12_accepts_business_economics_and_rejects_admin_text() {
        let dash = section(
            "Description of Business",
            "We operate an online marketplace that connects local merchants with consumers and provides delivery and advertising services. Merchant partners sell products through the platform, which generates transaction fees from local commerce.",
        );
        let dvn = section(
            "Compensation Program and Risk-Taking",
            "Our compensation program aligns executive salary, annual incentive awards, and long-term stock awards with performance and risk oversight.",
        );
        let echo = section(
            "Risk Assessment",
            "The committee reviews salary levels, equity awards, and compensation mix for employees and executives.",
        );
        let tsla = section(
            "Code of Business Ethics and Corporate Governance Guidelines",
            "Employees and directors are expected to act with integrity and follow the company's ethics and governance policies.",
        );
        let utility_sales = section(
            "Electric and Gas Revenue by Customer Class (Utility Registrants)",
            "The company reports electric sales, natural gas sales, and tariff sales by major customer classes, including residential and commercial customers.",
        );
        let dash_refs = [&dash];
        let dvn_refs = [&dvn];
        let echo_refs = [&echo];
        let tsla_refs = [&tsla];
        let utility_refs = [&utility_sales];
        assert!(super::deep12_business_sections_acceptable(&dash_refs));
        assert!(!super::deep12_business_sections_acceptable(&dvn_refs));
        assert!(!super::deep12_business_sections_acceptable(&echo_refs));
        assert!(!super::deep12_business_sections_acceptable(&tsla_refs));
        assert!(super::deep12_business_sections_acceptable(&utility_refs));
    }
}
