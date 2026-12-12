//! Streaming inline-XBRL parser: one `quick_xml` pass over the primary document,
//! collecting contexts, units and facts without building a DOM.
//!
//! Elements are matched by their literal prefixed names (`ix:nonFraction`,
//! `xbrli:context`, ...). Exceeding a bound stops parsing and sets `truncated`.
//! HTML void tags (`<br>`, `<hr>`, ...) never open an element, and an end tag closes
//! the nearest open element with its name; stray end tags are ignored. Truncated or
//! otherwise broken XML is an error.
use std::str::FromStr;

use quick_xml::Decoder;
use quick_xml::Reader;
use quick_xml::events::{BytesEnd, BytesRef, BytesStart, Event};
use rust_decimal::Decimal;

use super::types::{
    FactKind, IxbrlDocument, IxbrlFact, MAX_FACT_TEXT_CHARS, XbrlContext, XbrlDimension, XbrlPeriod,
};
use crate::error::{Error, Result};

/// Resource bounds for one parse. Hitting any bound stops parsing and sets `truncated`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub max_facts: usize,
    pub max_contexts: usize,
    pub max_depth: usize,
}

const DEFAULT_LIMITS: Limits = Limits {
    max_facts: 200_000,
    max_contexts: 50_000,
    max_depth: 512,
};

/// Parses an inline-XBRL XHTML document with the default bounds.
pub fn parse_ixbrl(bytes: &[u8]) -> Result<IxbrlDocument> {
    parse_with_limits(bytes, DEFAULT_LIMITS)
}

fn parse_with_limits(bytes: &[u8], limits: Limits) -> Result<IxbrlDocument> {
    let text = std::str::from_utf8(bytes).map_err(|e| {
        Error::Invalid(format!("iXBRL is not UTF-8 after byte {}", e.valid_up_to()))
    })?;
    let mut reader = Reader::from_str(text);
    // End-tag matching is done by `Parser`, which tolerates HTML-style mismatches.
    reader.config_mut().check_end_names = false;
    reader.config_mut().allow_unmatched_ends = true;
    let mut parser = Parser::new(limits, reader.decoder());
    loop {
        let event = reader.read_event().map_err(|e| {
            Error::Invalid(format!(
                "malformed XML near byte {}: {e}",
                reader.error_position()
            ))
        })?;
        if matches!(parser.handle(event, reader.buffer_position())?, Flow::Stop) {
            break;
        }
    }
    parser.finish()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Flow {
    Continue,
    Stop,
}

/// Predefined XML entities; anything else (`&nbsp;`, `&copy;`, ...) becomes a space.
fn predefined_entity(name: &str) -> Option<&'static str> {
    match name {
        "amp" => Some("&"),
        "lt" => Some("<"),
        "gt" => Some(">"),
        "quot" => Some("\""),
        "apos" => Some("'"),
        _ => None,
    }
}

/// HTML void elements take no content and no end tag, even when written without a slash.
const VOID_ELEMENTS: &[&[u8]] = &[
    b"area", b"base", b"br", b"col", b"hr", b"img", b"input", b"link", b"meta", b"wbr",
];

/// Whether a local element name is an HTML void element (case-insensitive).
pub(super) fn is_void_element(local: &[u8]) -> bool {
    VOID_ELEMENTS
        .iter()
        .any(|tag| local.eq_ignore_ascii_case(tag))
}

/// Accumulates text with whitespace collapsed and a character cap.
#[derive(Default)]
struct Collector {
    text: String,
    chars: usize,
    pending_space: bool,
    overflow: bool,
}

impl Collector {
    fn push_str(&mut self, s: &str) {
        for ch in s.chars() {
            self.push_char(ch);
        }
    }

    fn push_char(&mut self, ch: char) {
        if ch.is_whitespace() {
            self.pending_space = self.chars > 0;
            return;
        }
        if self.pending_space {
            self.pending_space = false;
            self.emit(' ');
        }
        self.emit(ch);
    }

    fn emit(&mut self, ch: char) {
        if self.chars < MAX_FACT_TEXT_CHARS {
            self.text.push(ch);
            self.chars = self.chars.saturating_add(1);
        } else {
            self.overflow = true;
        }
    }

    /// Returns the collapsed text and whether it was cut at the cap.
    fn finish(self) -> (String, bool) {
        (self.text, self.overflow)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Numerator,
    Denominator,
}

#[derive(Debug)]
enum Leaf {
    Identifier { scheme: String },
    Instant,
    StartDate,
    EndDate,
    Explicit { axis: String },
    Measure,
}

/// Parse state for one `ix:nonFraction` / `ix:nonNumeric` element.
struct FactMeta {
    index: usize,
    kind: FactKind,
    format: Option<String>,
    scale: Option<String>,
    negative: bool,
    nil: bool,
}

enum Kind {
    Other,
    Context,
    Unit,
    Leaf(Leaf),
    Fact(Box<FactMeta>),
}

/// One open element. `name` is matched by end tags; `text` is present only for
/// elements whose text is retained.
struct El {
    name: Box<[u8]>,
    kind: Kind,
    text: Option<Collector>,
}

#[derive(Default)]
struct CtxBuild {
    id: Option<String>,
    entity_scheme: String,
    entity_id: String,
    instant: Option<String>,
    start: Option<String>,
    end: Option<String>,
    forever: bool,
    dimensions: Vec<XbrlDimension>,
    has_typed: bool,
}

#[derive(Default)]
struct UnitBuild {
    id: Option<String>,
    numerator: Vec<String>,
    denominator: Vec<String>,
    divide: bool,
}

struct Parser {
    limits: Limits,
    decoder: Decoder,
    doc: IxbrlDocument,
    stack: Vec<El>,
    ctx: Option<CtxBuild>,
    unit: Option<UnitBuild>,
    unit_side: Side,
    saw_root: bool,
    stopped: bool,
}

fn attr_value(e: &BytesStart<'_>, decoder: Decoder, key: &[u8]) -> Result<Option<String>> {
    for attr in e.attributes() {
        let attr = attr.map_err(|err| Error::Invalid(format!("bad attribute: {err}")))?;
        if attr.key.as_ref() == key {
            let value = attr
                .decode_and_unescape_value_with(decoder, |name| {
                    Some(predefined_entity(name).unwrap_or(" "))
                })
                .map_err(|err| Error::Invalid(format!("bad attribute value: {err}")))?;
            return Ok(Some(value.into_owned()));
        }
    }
    Ok(None)
}

fn is_iso_date(s: &str) -> bool {
    s.len() == 10
        && s.as_bytes().iter().enumerate().all(|(i, c)| {
            if i == 4 || i == 7 {
                *c == b'-'
            } else {
                c.is_ascii_digit()
            }
        })
}

impl Parser {
    fn new(limits: Limits, decoder: Decoder) -> Self {
        Self {
            limits,
            decoder,
            doc: IxbrlDocument::default(),
            stack: Vec::new(),
            ctx: None,
            unit: None,
            unit_side: Side::Numerator,
            saw_root: false,
            stopped: false,
        }
    }

    fn stop(&mut self) -> Flow {
        self.doc.truncated = true;
        self.stopped = true;
        Flow::Stop
    }

    fn handle(&mut self, event: Event<'_>, at: u64) -> Result<Flow> {
        match event {
            Event::Start(e) => {
                let void = is_void_element(e.local_name().as_ref());
                self.open(&e, void)
            }
            Event::Empty(e) => self.open(&e, true),
            Event::End(e) => {
                self.close(&e);
                Ok(Flow::Continue)
            }
            Event::Text(t) => {
                let s = t
                    .decode()
                    .map_err(|err| Error::Invalid(format!("bad text encoding: {err}")))?;
                self.route_text(&s);
                Ok(Flow::Continue)
            }
            Event::CData(t) => {
                let s = t
                    .decode()
                    .map_err(|err| Error::Invalid(format!("bad CDATA encoding: {err}")))?;
                self.route_text(&s);
                Ok(Flow::Continue)
            }
            Event::GeneralRef(r) => {
                self.route_ref(&r, at)?;
                Ok(Flow::Continue)
            }
            Event::Eof => Ok(Flow::Stop),
            _ => Ok(Flow::Continue),
        }
    }

    fn route_text(&mut self, s: &str) {
        for el in &mut self.stack {
            if let Some(c) = el.text.as_mut() {
                c.push_str(s);
            }
        }
    }

    fn route_ref(&mut self, r: &BytesRef<'_>, at: u64) -> Result<()> {
        let resolved = if r.is_char_ref() {
            match r.resolve_char_ref() {
                Ok(Some(ch)) => ch.to_string(),
                _ => {
                    return Err(Error::Invalid(format!(
                        "invalid character reference near byte {at}"
                    )));
                }
            }
        } else {
            match r.decode() {
                Ok(name) => predefined_entity(&name).unwrap_or(" ").to_owned(),
                Err(_) => " ".to_owned(),
            }
        };
        self.route_text(&resolved);
        Ok(())
    }

    fn open(&mut self, e: &BytesStart<'_>, empty: bool) -> Result<Flow> {
        if self.stack.len() >= self.limits.max_depth {
            return Ok(self.stop());
        }
        self.saw_root = true;
        let Some((kind, text)) = self.classify(e)? else {
            return Ok(self.stop());
        };
        if empty {
            self.finish_el(kind, text);
        } else {
            self.stack.push(El {
                name: e.name().as_ref().into(),
                kind,
                text,
            });
        }
        Ok(Flow::Continue)
    }

    /// Decides what an opened element means. `Ok(None)` means a bound was hit.
    fn classify(&mut self, e: &BytesStart<'_>) -> Result<Option<(Kind, Option<Collector>)>> {
        let decoder = self.decoder;
        let name = e.name();
        let plain = |kind: Kind| Ok(Some((kind, None)));
        let texted = |kind: Kind| Ok(Some((kind, Some(Collector::default()))));
        match name.as_ref() {
            b"xbrli:context" => {
                if self.doc.contexts.len() >= self.limits.max_contexts {
                    return Ok(None);
                }
                self.ctx = Some(CtxBuild {
                    id: attr_value(e, decoder, b"id")?,
                    ..CtxBuild::default()
                });
                plain(Kind::Context)
            }
            b"xbrli:unit" => {
                self.unit = Some(UnitBuild {
                    id: attr_value(e, decoder, b"id")?,
                    ..UnitBuild::default()
                });
                self.unit_side = Side::Numerator;
                plain(Kind::Unit)
            }
            b"xbrli:unitNumerator" => {
                self.unit_side = Side::Numerator;
                plain(Kind::Other)
            }
            b"xbrli:unitDenominator" => {
                self.unit_side = Side::Denominator;
                plain(Kind::Other)
            }
            b"xbrli:divide" => {
                if let Some(unit) = self.unit.as_mut() {
                    unit.divide = true;
                }
                plain(Kind::Other)
            }
            b"xbrli:measure" if self.unit.is_some() => texted(Kind::Leaf(Leaf::Measure)),
            b"xbrli:identifier" if self.ctx.is_some() => {
                let scheme = attr_value(e, decoder, b"scheme")?.unwrap_or_default();
                texted(Kind::Leaf(Leaf::Identifier { scheme }))
            }
            b"xbrli:instant" if self.ctx.is_some() => texted(Kind::Leaf(Leaf::Instant)),
            b"xbrli:startDate" if self.ctx.is_some() => texted(Kind::Leaf(Leaf::StartDate)),
            b"xbrli:endDate" if self.ctx.is_some() => texted(Kind::Leaf(Leaf::EndDate)),
            b"xbrli:forever" => {
                if let Some(ctx) = self.ctx.as_mut() {
                    ctx.forever = true;
                }
                plain(Kind::Other)
            }
            b"xbrldi:typedMember" => {
                if let Some(ctx) = self.ctx.as_mut() {
                    ctx.has_typed = true;
                }
                plain(Kind::Other)
            }
            b"xbrldi:explicitMember" if self.ctx.is_some() => {
                match attr_value(e, decoder, b"dimension")? {
                    Some(axis) => texted(Kind::Leaf(Leaf::Explicit { axis })),
                    None => plain(Kind::Other),
                }
            }
            b"ix:nonFraction" | b"ix:nonNumeric" => {
                if self.doc.facts.len() >= self.limits.max_facts {
                    return Ok(None);
                }
                let kind = if name.as_ref() == b"ix:nonFraction" {
                    FactKind::NonFraction
                } else {
                    FactKind::NonNumeric
                };
                let Some(concept) = attr_value(e, decoder, b"name")? else {
                    return plain(Kind::Other);
                };
                let nil = attr_value(e, decoder, b"xsi:nil")?.is_some_and(|v| v == "true");
                let index = self.doc.facts.len();
                self.doc.facts.push(IxbrlFact {
                    concept,
                    context_ref: attr_value(e, decoder, b"contextRef")?.unwrap_or_default(),
                    unit_ref: attr_value(e, decoder, b"unitRef")?,
                    decimals: attr_value(e, decoder, b"decimals")?,
                    kind,
                    text: String::new(),
                    amount: None,
                    nil,
                });
                let meta = FactMeta {
                    index,
                    kind,
                    format: attr_value(e, decoder, b"format")?,
                    scale: attr_value(e, decoder, b"scale")?,
                    negative: attr_value(e, decoder, b"sign")?.is_some_and(|v| v == "-"),
                    nil,
                };
                texted(Kind::Fact(Box::new(meta)))
            }
            _ => plain(Kind::Other),
        }
    }

    /// Closes the nearest open element named like `e` and every element opened inside it.
    /// Void elements' end tags and end tags with no open match are ignored.
    fn close(&mut self, e: &BytesEnd<'_>) {
        if is_void_element(e.local_name().as_ref()) {
            return;
        }
        let name = e.name();
        let Some(pos) = self
            .stack
            .iter()
            .rposition(|el| el.name.eq_ignore_ascii_case(name.as_ref()))
        else {
            return;
        };
        while self.stack.len() > pos {
            if let Some(el) = self.stack.pop() {
                self.finish_el(el.kind, el.text);
            }
        }
    }

    /// Applies a completed element to the document.
    fn finish_el(&mut self, kind: Kind, text: Option<Collector>) {
        let text = text.map(Collector::finish);
        match kind {
            Kind::Other => {}
            Kind::Context => self.finish_context(),
            Kind::Unit => self.finish_unit(),
            Kind::Leaf(leaf) => {
                let value = text.map(|(t, _)| t).unwrap_or_default();
                self.apply_leaf(leaf, value);
            }
            Kind::Fact(meta) => {
                let (rendered, overflow) = text.unwrap_or_default();
                self.finish_fact(*meta, rendered, overflow);
            }
        }
    }

    fn apply_leaf(&mut self, leaf: Leaf, value: String) {
        match leaf {
            Leaf::Identifier { scheme } => {
                if let Some(ctx) = self.ctx.as_mut() {
                    ctx.entity_scheme = scheme;
                    ctx.entity_id = value.trim().to_owned();
                }
            }
            Leaf::Instant => {
                if let Some(ctx) = self.ctx.as_mut() {
                    ctx.instant = Some(value.trim().to_owned());
                }
            }
            Leaf::StartDate => {
                if let Some(ctx) = self.ctx.as_mut() {
                    ctx.start = Some(value.trim().to_owned());
                }
            }
            Leaf::EndDate => {
                if let Some(ctx) = self.ctx.as_mut() {
                    ctx.end = Some(value.trim().to_owned());
                }
            }
            Leaf::Explicit { axis } => {
                if let Some(ctx) = self.ctx.as_mut() {
                    ctx.dimensions.push(XbrlDimension {
                        axis,
                        member: value.trim().to_owned(),
                    });
                }
            }
            Leaf::Measure => {
                let measure = value.trim().to_owned();
                if let Some(unit) = self.unit.as_mut() {
                    if measure.is_empty() {
                        return;
                    }
                    match self.unit_side {
                        Side::Numerator => unit.numerator.push(measure),
                        Side::Denominator => unit.denominator.push(measure),
                    }
                }
            }
        }
    }

    fn finish_context(&mut self) {
        let Some(ctx) = self.ctx.take() else {
            return;
        };
        let Some(id) = ctx.id else {
            return;
        };
        let period = if ctx.forever {
            XbrlPeriod::Forever
        } else {
            match (ctx.start, ctx.end, ctx.instant) {
                (Some(start), Some(end), _) if is_iso_date(&start) && is_iso_date(&end) => {
                    XbrlPeriod::Duration { start, end }
                }
                (_, _, Some(date)) if is_iso_date(&date) => XbrlPeriod::Instant { date },
                _ => return,
            }
        };
        let mut dimensions = ctx.dimensions;
        dimensions.sort();
        let (scheme, entity_id) = (ctx.entity_scheme, ctx.entity_id);
        self.doc.contexts.entry(id.clone()).or_insert(XbrlContext {
            id,
            entity_scheme: scheme,
            entity_id,
            period,
            dimensions,
            has_typed_dimension: ctx.has_typed,
        });
    }

    fn finish_unit(&mut self) {
        let Some(unit) = self.unit.take() else {
            return;
        };
        let Some(id) = unit.id else {
            return;
        };
        let canonical = if unit.divide {
            if unit.numerator.is_empty() || unit.denominator.is_empty() {
                return;
            }
            format!(
                "{}/{}",
                unit.numerator.join("*"),
                unit.denominator.join("*")
            )
        } else {
            if unit.numerator.is_empty() {
                return;
            }
            unit.numerator.join("*")
        };
        self.doc.units.entry(id).or_insert(canonical);
    }

    fn finish_fact(&mut self, meta: FactMeta, rendered: String, overflow: bool) {
        let amount = if meta.nil || meta.kind == FactKind::NonNumeric || overflow {
            None
        } else {
            parse_amount(
                &rendered,
                meta.format.as_deref(),
                meta.scale.as_deref(),
                meta.negative,
            )
        };
        if let Some(fact) = self.doc.facts.get_mut(meta.index) {
            fact.text = rendered;
            fact.amount = amount;
        }
    }

    fn finish(mut self) -> Result<IxbrlDocument> {
        if self.stopped {
            // A bound cut the walk short: keep open facts with the text read so far.
            while let Some(el) = self.stack.pop() {
                if let Kind::Fact(meta) = el.kind {
                    let (rendered, overflow) = el.text.map(Collector::finish).unwrap_or_default();
                    self.finish_fact(*meta, rendered, overflow);
                }
            }
        } else {
            if !self.stack.is_empty() {
                return Err(Error::Invalid(format!(
                    "{} element(s) left unclosed at end of document",
                    self.stack.len()
                )));
            }
            if !self.saw_root {
                return Err(Error::Invalid("document has no root element".to_owned()));
            }
        }
        Ok(self.doc)
    }
}

/// How a `format` attribute renders the displayed number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NumberFormat {
    /// `,` thousands separator, `.` decimal point (also the default with no format).
    DotDecimal,
    /// `.` thousands separator, `,` decimal point.
    CommaDecimal,
    /// Displays a dash or similar for zero.
    ZeroDash,
    /// `ixt-sec:numwordsen`: `no`, `none` or `nil` for zero.
    NumWordsEn,
}

fn number_format(format: Option<&str>) -> Option<NumberFormat> {
    let format = match format {
        Some(f) if !f.trim().is_empty() => f,
        _ => return Some(NumberFormat::DotDecimal),
    };
    let (prefix, local) = format.split_once(':')?;
    let ixt_family = matches!(prefix, "ixt" | "ixt2" | "ixt3" | "ixt-sec");
    if !ixt_family {
        return None;
    }
    match local {
        "num-dot-decimal" | "numdotdecimal" => Some(NumberFormat::DotDecimal),
        "num-comma-decimal" | "numcommadecimal" => Some(NumberFormat::CommaDecimal),
        "zerodash" | "fixed-zero" | "fixedzero" | "fixed-false" | "fixedfalse" => {
            Some(NumberFormat::ZeroDash)
        }
        "numwordsen" => Some(NumberFormat::NumWordsEn),
        _ => None,
    }
}

/// Multiplies by `10^scale` (or divides for negative scales) with checked arithmetic.
fn apply_scale(value: Decimal, scale: i32) -> Option<Decimal> {
    if !(-18..=18).contains(&scale) {
        return None;
    }
    let mut power = Decimal::ONE;
    for _ in 0..scale.unsigned_abs() {
        power = power.checked_mul(Decimal::TEN)?;
    }
    if scale < 0 {
        value.checked_div(power)
    } else {
        value.checked_mul(power)
    }
}

/// Parses a displayed numeric value. Unknown formats yield `None` rather than a guess.
fn parse_amount(
    rendered: &str,
    format: Option<&str>,
    scale: Option<&str>,
    negative: bool,
) -> Option<Decimal> {
    let value = match number_format(format)? {
        NumberFormat::ZeroDash => Decimal::ZERO,
        NumberFormat::NumWordsEn => {
            let word = rendered.trim().to_ascii_lowercase();
            if !matches!(word.as_str(), "no" | "none" | "nil") {
                return None;
            }
            Decimal::ZERO
        }
        NumberFormat::DotDecimal => {
            let normalized: String = rendered
                .chars()
                .filter(|c| *c != ',' && !c.is_whitespace())
                .collect();
            Decimal::from_str(&normalized).ok()?
        }
        NumberFormat::CommaDecimal => {
            let normalized: String = rendered
                .chars()
                .filter(|c| *c != '.' && !c.is_whitespace())
                .map(|c| if c == ',' { '.' } else { c })
                .collect();
            Decimal::from_str(&normalized).ok()?
        }
    };
    let scale = match scale {
        Some(s) => s.trim().parse::<i32>().ok()?,
        None => 0,
    };
    let value = apply_scale(value, scale)?;
    if negative {
        Decimal::ZERO.checked_sub(value)
    } else {
        Some(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = r#"<?xml version="1.0"?>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:ix="http://www.xbrl.org/2013/inlineXBRL" xmlns:xbrli="http://www.xbrl.org/2003/instance" xmlns:xbrldi="http://xbrl.org/2006/xbrldi" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"><body><div style="display:none"><ix:header><ix:resources>
<xbrli:context id="c_FY24"><xbrli:entity><xbrli:identifier scheme="http://www.sec.gov/CIK">0000123456</xbrli:identifier></xbrli:entity><xbrli:period><xbrli:startDate>2024-01-01</xbrli:startDate><xbrli:endDate>2024-12-31</xbrli:endDate></xbrli:period></xbrli:context>
<xbrli:unit id="usd"><xbrli:measure>iso4217:USD</xbrli:measure></xbrli:unit>
"#;
    const TAIL: &str = "</ix:resources></ix:header></div></body></html>";

    fn parse(body: &str) -> Result<IxbrlDocument> {
        parse_ixbrl(format!("{HEAD}{body}{TAIL}").as_bytes())
    }

    /// Parses a body that is expected to be well-formed; a failure yields an empty document,
    /// so the assertions that follow fail visibly.
    fn ok(body: &str) -> IxbrlDocument {
        parse(body).unwrap_or_default()
    }

    fn fact<'a>(doc: &'a IxbrlDocument, concept: &str) -> Option<&'a IxbrlFact> {
        doc.facts.iter().find(|f| f.concept == concept)
    }

    fn dec(s: &str) -> Option<Decimal> {
        Decimal::from_str(s).ok()
    }

    fn num(concept: &str, format: &str, scale: &str, sign: &str, text: &str) -> String {
        format!(
            r#"<ix:nonFraction name="{concept}" contextRef="c_FY24" unitRef="usd" decimals="-6" format="{format}" scale="{scale}" sign="{sign}">{text}</ix:nonFraction>"#
        )
    }

    #[test]
    fn plain_integer_applies_scale_and_keeps_attributes() {
        let doc = ok(
            r#"<ix:nonFraction name="us-gaap:Cash" contextRef="c_FY24" unitRef="usd" decimals="-6" scale="6">1,234</ix:nonFraction>"#,
        );
        let f = fact(&doc, "us-gaap:Cash");
        assert_eq!(f.and_then(|f| f.amount), dec("1234000000"));
        assert_eq!(f.map(|f| f.kind), Some(FactKind::NonFraction));
        assert_eq!(f.and_then(|f| f.unit_ref.as_deref()), Some("usd"));
        assert_eq!(f.and_then(|f| f.decimals.as_deref()), Some("-6"));
        assert_eq!(f.map(|f| f.context_ref.as_str()), Some("c_FY24"));
        assert_eq!(f.map(|f| f.text.as_str()), Some("1,234"));
        assert_eq!(f.map(|f| f.nil), Some(false));
    }

    #[test]
    fn sign_minus_negates_the_value() {
        let doc = ok(&num("us-gaap:Loss", "", "0", "-", "5"));
        assert_eq!(fact(&doc, "us-gaap:Loss").and_then(|f| f.amount), dec("-5"));
    }

    #[test]
    fn dot_decimal_format_drops_thousands_commas() {
        let doc = ok(&num(
            "us-gaap:Rev",
            "ixt:num-dot-decimal",
            "0",
            "",
            "1,234,567.89",
        ));
        assert_eq!(
            fact(&doc, "us-gaap:Rev").and_then(|f| f.amount),
            dec("1234567.89")
        );
    }

    #[test]
    fn comma_decimal_format_swaps_separators() {
        let doc = ok(&num(
            "us-gaap:Rev",
            "ixt3:numcommadecimal",
            "0",
            "",
            "1.234.567,89",
        ));
        assert_eq!(
            fact(&doc, "us-gaap:Rev").and_then(|f| f.amount),
            dec("1234567.89")
        );
    }

    #[test]
    fn zero_formats_and_no_words_yield_zero() {
        let doc = ok(&format!(
            "{}{}{}{}",
            num("a:Dash", "ixt:zerodash", "0", "", "-"),
            num("a:Fixed", "ixt:fixed-zero", "0", "", "—"),
            num("a:Words", "ixt-sec:numwordsen", "0", "", "No"),
            num("a:Other", "ixt-sec:numwordsen", "0", "", "several"),
        ));
        assert_eq!(fact(&doc, "a:Dash").and_then(|f| f.amount), dec("0"));
        assert_eq!(fact(&doc, "a:Fixed").and_then(|f| f.amount), dec("0"));
        assert_eq!(fact(&doc, "a:Words").and_then(|f| f.amount), dec("0"));
        assert_eq!(fact(&doc, "a:Other").and_then(|f| f.amount), None);
    }

    #[test]
    fn unknown_or_foreign_format_never_guesses() {
        let doc = ok(&format!(
            "{}{}",
            num("a:Date", "ixt:datedoteu", "0", "", "12.5"),
            num("a:Foreign", "bogus:num-dot-decimal", "0", "", "12.5"),
        ));
        assert_eq!(fact(&doc, "a:Date").and_then(|f| f.amount), None);
        assert_eq!(fact(&doc, "a:Foreign").and_then(|f| f.amount), None);
    }

    #[test]
    fn xsi_nil_sets_flag_and_clears_amount() {
        let doc = ok(
            r#"<ix:nonFraction name="a:Gone" contextRef="c_FY24" unitRef="usd" xsi:nil="true"></ix:nonFraction>"#,
        );
        let f = fact(&doc, "a:Gone");
        assert_eq!(f.map(|f| f.nil), Some(true));
        assert_eq!(f.and_then(|f| f.amount), None);
    }

    #[test]
    fn negative_scale_divides_by_power_of_ten() {
        let doc = ok(&num("a:Scaled", "", "-3", "", "12,345"));
        assert_eq!(fact(&doc, "a:Scaled").and_then(|f| f.amount), dec("12.345"));
    }

    #[test]
    fn out_of_range_scale_is_not_applied() {
        let doc = ok(&num("a:Huge", "", "19", "", "1"));
        assert_eq!(fact(&doc, "a:Huge").and_then(|f| f.amount), None);
    }

    #[test]
    fn nested_fact_inside_nonnumeric_is_emitted_in_order_and_text_includes_it() {
        let doc = ok(
            r#"<ix:nonNumeric name="dei:Note" contextRef="c_FY24">See <ix:nonFraction name="us-gaap:Debt" contextRef="c_FY24" unitRef="usd" scale="3">250</ix:nonFraction> million   total.</ix:nonNumeric>"#,
        );
        let names: Vec<&str> = doc.facts.iter().map(|f| f.concept.as_str()).collect();
        assert_eq!(names, ["dei:Note", "us-gaap:Debt"]);
        assert_eq!(
            doc.facts.first().map(|f| f.text.as_str()),
            Some("See 250 million total.")
        );
        assert_eq!(doc.facts.first().map(|f| f.amount), Some(None));
        assert_eq!(doc.facts.get(1).and_then(|f| f.amount), dec("250000"));
    }

    #[test]
    fn explicit_and_typed_dimensions_are_recorded_sorted() {
        let doc = ok(
            r#"<xbrli:context id="c_DIM"><xbrli:entity><xbrli:identifier scheme="s">1</xbrli:identifier><xbrli:segment><xbrldi:explicitMember dimension="us-gaap:StatementBusinessSegmentsAxis">abc:WidgetMember</xbrldi:explicitMember><xbrldi:explicitMember dimension="abc:Axis">abc:AMember</xbrldi:explicitMember><xbrldi:typedMember dimension="abc:Typed"><abc:Code>X</abc:Code></xbrldi:typedMember></xbrli:segment></xbrli:entity><xbrli:period><xbrli:instant>2024-06-30</xbrli:instant></xbrli:period></xbrli:context>"#,
        );
        let Some(ctx) = doc.contexts.get("c_DIM") else {
            return assert!(false, "c_DIM missing");
        };
        assert_eq!(ctx.entity_scheme, "s");
        assert_eq!(ctx.entity_id, "1");
        assert!(ctx.has_typed_dimension);
        let axes: Vec<(&str, &str)> = ctx
            .dimensions
            .iter()
            .map(|d| (d.axis.as_str(), d.member.as_str()))
            .collect();
        assert_eq!(
            axes,
            [
                ("abc:Axis", "abc:AMember"),
                ("us-gaap:StatementBusinessSegmentsAxis", "abc:WidgetMember")
            ]
        );
    }

    #[test]
    fn instant_duration_and_forever_periods() {
        let doc = ok(
            r#"<xbrli:context id="c_I"><xbrli:entity><xbrli:identifier scheme="s">1</xbrli:identifier></xbrli:entity><xbrli:period><xbrli:instant>2024-06-30</xbrli:instant></xbrli:period></xbrli:context><xbrli:context id="c_F"><xbrli:entity><xbrli:identifier scheme="s">1</xbrli:identifier></xbrli:entity><xbrli:period><xbrli:forever/></xbrli:period></xbrli:context>"#,
        );
        assert_eq!(
            doc.contexts.get("c_I").map(|c| c.period.clone()),
            Some(XbrlPeriod::Instant {
                date: "2024-06-30".to_owned()
            })
        );
        assert_eq!(
            doc.contexts.get("c_F").map(|c| c.period.clone()),
            Some(XbrlPeriod::Forever)
        );
        assert_eq!(
            doc.contexts.get("c_FY24").map(|c| c.period.clone()),
            Some(XbrlPeriod::Duration {
                start: "2024-01-01".to_owned(),
                end: "2024-12-31".to_owned()
            })
        );
    }

    #[test]
    fn context_with_invalid_or_missing_period_is_skipped() {
        let doc = ok(
            r#"<xbrli:context id="c_BAD1"><xbrli:entity><xbrli:identifier scheme="s">1</xbrli:identifier></xbrli:entity><xbrli:period><xbrli:instant>06/30/2024</xbrli:instant></xbrli:period></xbrli:context><xbrli:context id="c_BAD2"><xbrli:entity><xbrli:identifier scheme="s">1</xbrli:identifier></xbrli:entity></xbrli:context><xbrli:context id="c_BAD3"><xbrli:entity><xbrli:identifier scheme="s">1</xbrli:identifier></xbrli:entity><xbrli:period><xbrli:startDate>2024-01-01</xbrli:startDate></xbrli:period></xbrli:context>"#,
        );
        assert!(!doc.contexts.contains_key("c_BAD1"));
        assert!(!doc.contexts.contains_key("c_BAD2"));
        assert!(!doc.contexts.contains_key("c_BAD3"));
        assert!(doc.contexts.contains_key("c_FY24"));
    }

    #[test]
    fn divide_unit_renders_numerator_over_denominator() {
        let doc = ok(
            r#"<xbrli:unit id="usdps"><xbrli:divide><xbrli:unitNumerator><xbrli:measure>iso4217:USD</xbrli:measure></xbrli:unitNumerator><xbrli:unitDenominator><xbrli:measure>xbrli:shares</xbrli:measure></xbrli:unitDenominator></xbrli:divide></xbrli:unit><xbrli:unit id="mix"><xbrli:divide><xbrli:unitNumerator><xbrli:measure>a:X</xbrli:measure><xbrli:measure>b:Y</xbrli:measure></xbrli:unitNumerator><xbrli:unitDenominator><xbrli:measure>xbrli:shares</xbrli:measure></xbrli:unitDenominator></xbrli:divide></xbrli:unit>"#,
        );
        assert_eq!(
            doc.units.get("usdps").map(String::as_str),
            Some("iso4217:USD/xbrli:shares")
        );
        assert_eq!(
            doc.units.get("mix").map(String::as_str),
            Some("a:X*b:Y/xbrli:shares")
        );
        assert_eq!(
            doc.units.get("usd").map(String::as_str),
            Some("iso4217:USD")
        );
    }

    #[test]
    fn entity_references_do_not_abort_parsing() {
        let doc = ok(&format!(
            "{}<ix:nonNumeric name=\"a:Txt\" contextRef=\"c_FY24\">alpha&nbsp;beta&bogus;gamma&amp;&#160;end</ix:nonNumeric>",
            num("a:Spaced", "", "0", "", "1&nbsp;234"),
        ));
        assert_eq!(fact(&doc, "a:Spaced").and_then(|f| f.amount), dec("1234"));
        assert_eq!(
            fact(&doc, "a:Txt").map(|f| f.text.as_str()),
            Some("alpha beta gamma& end")
        );
    }

    #[test]
    fn whitespace_collapses_and_text_is_capped() {
        let long = "a".repeat(MAX_FACT_TEXT_CHARS.saturating_add(500));
        let doc = ok(&format!(
            "<ix:nonNumeric name=\"a:Ws\" contextRef=\"c_FY24\">  Hello\n   world  </ix:nonNumeric><ix:nonNumeric name=\"a:Long\" contextRef=\"c_FY24\">{long}</ix:nonNumeric>{}",
            num(
                "a:Digits",
                "",
                "0",
                "",
                &"7".repeat(MAX_FACT_TEXT_CHARS.saturating_add(1))
            ),
        ));
        assert_eq!(
            fact(&doc, "a:Ws").map(|f| f.text.as_str()),
            Some("Hello world")
        );
        assert_eq!(
            fact(&doc, "a:Long").map(|f| f.text.chars().count()),
            Some(MAX_FACT_TEXT_CHARS)
        );
        assert_eq!(fact(&doc, "a:Digits").and_then(|f| f.amount), None);
    }

    #[test]
    fn fact_bound_truncates_and_sets_flag() {
        let body = format!(
            "{}{}",
            num("a:One", "", "0", "", "1"),
            num("a:Two", "", "0", "", "2")
        );
        let limits = Limits {
            max_facts: 1,
            max_contexts: 50_000,
            max_depth: 512,
        };
        let doc =
            parse_with_limits(format!("{HEAD}{body}{TAIL}").as_bytes(), limits).unwrap_or_default();
        assert_eq!(doc.facts.len(), 1);
        assert!(doc.truncated);
        assert!(!ok(&body).truncated);
    }

    #[test]
    fn context_and_depth_bounds_truncate() {
        let limits = Limits {
            max_facts: 200_000,
            max_contexts: 0,
            max_depth: 512,
        };
        let doc = parse_with_limits(format!("{HEAD}{TAIL}").as_bytes(), limits).unwrap_or_default();
        assert!(doc.contexts.is_empty());
        assert!(doc.truncated);
        let shallow = Limits {
            max_facts: 200_000,
            max_contexts: 50_000,
            max_depth: 2,
        };
        let doc =
            parse_with_limits(format!("{HEAD}{TAIL}").as_bytes(), shallow).unwrap_or_default();
        assert!(doc.truncated);
    }

    #[test]
    fn malformed_documents_return_invalid_with_position() {
        for bytes in [
            b"<html><body><ix:nonFraction name=\"a:B\">12".as_slice(),
            b"<a><b>".as_slice(),
            b"".as_slice(),
            b"<a>\xff</a>".as_slice(),
            b"<a>&#xZZ;</a>".as_slice(),
        ] {
            let err = parse_ixbrl(bytes);
            assert!(
                matches!(&err, Err(Error::Invalid(msg)) if msg.contains("byte") || msg.contains("unclosed") || msg.contains("root")),
                "{err:?}"
            );
        }
    }

    #[test]
    fn html_void_tags_without_a_slash_do_not_open_elements() {
        let doc = ok(
            r#"<p>text<br>more <ix:nonFraction name="us-gaap:Rev" contextRef="c_FY24" unitRef="usd" scale="3">1,000</ix:nonFraction></p>
<hr><img src="x.png"><META charset="utf-8"><p>after</p>"#,
        );
        let f = fact(&doc, "us-gaap:Rev");
        assert_eq!(f.and_then(|f| f.amount), dec("1000000"));
        assert_eq!(f.map(|f| f.text.as_str()), Some("1,000"));
    }

    #[test]
    fn stray_void_end_tags_are_ignored_inside_a_fact() {
        let doc = ok(
            r#"<ix:nonFraction name="us-gaap:Cash" contextRef="c_FY24" unitRef="usd" scale="0">5</br>,000</ix:nonFraction>"#,
        );
        let f = fact(&doc, "us-gaap:Cash");
        assert_eq!(f.map(|f| f.text.as_str()), Some("5,000"));
        assert_eq!(f.and_then(|f| f.amount), dec("5000"));
    }

    #[test]
    fn mismatched_end_tag_closes_the_nearest_open_element_and_its_facts() {
        let doc = ok(
            r#"<div><ix:nonFraction name="us-gaap:Cash" contextRef="c_FY24" unitRef="usd" scale="0">1,<span>234</div>567<ix:nonFraction name="us-gaap:Debt" contextRef="c_FY24" unitRef="usd" scale="0">9</ix:nonFraction>"#,
        );
        let f = fact(&doc, "us-gaap:Cash");
        assert_eq!(f.map(|f| f.text.as_str()), Some("1,234"));
        assert_eq!(f.and_then(|f| f.amount), dec("1234"));
        assert_eq!(fact(&doc, "us-gaap:Debt").and_then(|f| f.amount), dec("9"));
    }

    #[test]
    fn truncated_documents_are_invalid_errors() {
        for body in [
            r#"<p>Revenue <ix:nonFraction name="us-gaap:Rev" contextRef="c_FY24" unitRef="usd" scale="3">1,0"#,
            r#"<p>Revenue</p><p><ix:nonFraction name="us-gaap:Rev" contextRef="c_FY24""#,
            "<p>Revenue</p><p>open <span>",
        ] {
            let result = parse_ixbrl(format!("{HEAD}{body}").as_bytes());
            assert!(matches!(&result, Err(Error::Invalid(_))), "{result:?}");
        }
    }
}
