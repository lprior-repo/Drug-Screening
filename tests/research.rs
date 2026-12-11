use std::collections::BTreeMap;

use sha2::{Digest, Sha256};

use screener::research::{
    Answer, AnswerFile, Assessment, CertaintyTier, Confidence, EvidencePack, EvidenceSection,
    FilterAnswer, PackAssemblyInput, PackContent, PackIdentity, QuestionRegistry, Verdict,
    extract_html_sections, extract_sections, verify_answers,
};

#[test]
fn authoritative_registry_matches_each_source_line() {
    let registry = QuestionRegistry::load(std::path::Path::new("questions.toml"));
    assert!(registry.is_ok());
    if let Ok(value) = registry {
        assert_eq!(value.version, "owner-framework-2026-12-03-v1");
        assert_eq!(value.framework_source.authority, "authoritative");
        assert!(value.canonical_hash().is_ok());
        let source = std::fs::read_to_string("docs/FRAMEWORK.txt").unwrap_or_default();
        assert!(value.validate_source_lines(&source).is_ok());
        let source_lines: Vec<String> = source
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| line.trim().to_string())
            .collect();
        assert_eq!(value.questions.len(), source_lines.len());
        assert!(value.validate_authoritative_bullets(&source_lines).is_ok());
        assert!(
            value
                .stage_questions("deep")
                .iter()
                .any(|q| q.stage == "light" && q.repeat_in_deep)
        );
        assert!(
            value
                .stage_questions("run")
                .iter()
                .any(|q| q.run_level && q.owner)
        );
    }
}

#[test]
fn frozen_registry_parse_does_not_read_mutable_framework_paths() {
    let registry = std::fs::read_to_string("questions.toml");
    assert!(registry.is_ok());
    let Some(registry) = registry.ok() else {
        return;
    };
    let frozen = registry.replace(
        "reference = \"docs/FRAMEWORK.txt\"",
        "reference = \"missing/FRAMEWORK.txt\"",
    );
    assert!(QuestionRegistry::from_frozen_toml(&frozen).is_ok());
    assert!(QuestionRegistry::from_toml(&frozen).is_err());
}

#[test]
fn only_light_and_filter_five_deep_packs_carry_quality_flags() {
    assert!(screener::research::carries_flags("light", &[1, 2, 3]));
    assert!(screener::research::carries_flags("deep", &[5]));
    assert!(!screener::research::carries_flags("deep", &[1, 2]));
    assert!(!screener::research::carries_flags("deep", &[3]));
    assert!(!screener::research::carries_flags("deep", &[4]));
    assert!(!screener::research::carries_flags("deep", &[6]));
    assert!(!screener::research::carries_flags("deep", &[7]));
}

#[test]
fn computed_framework_answer_cannot_cite_an_unrelated_fact() {
    let registry = QuestionRegistry::load(std::path::Path::new("questions.toml"));
    assert!(registry.is_ok());
    let Some(registry) = registry.ok() else {
        return;
    };
    let mut facts = BTreeMap::new();
    facts.insert(
        "normalized_operating_income".into(),
        r#"{"state":"amount","value":"1"}"#.into(),
    );
    facts.insert("arbitrary_fact".into(), "true".into());
    let pack = EvidencePack::assemble(
        &registry,
        PackAssemblyInput {
            subject_id: "issuer-1".into(),
            stage: "deep".into(),
            group_filters: vec![4],
            filing_id: "10-k".into(),
            filing_hash: "b".repeat(64),
            proxy_id: None,
            annual_report_html: None,
            proxy_html: None,
            web_evidence: vec![],
            computed_facts: facts,
            owner_inputs: BTreeMap::new(),
            raised_flags: vec![],
            max_excerpt_bytes: 4096,
            current_extraction: false,
        },
    );
    assert!(pack.is_ok(), "{pack:?}");
    let Some(pack) = pack.ok() else {
        return;
    };
    let answers: Vec<Answer> = pack
        .questions
        .iter()
        .map(|question| {
            let targeted = question.id == "framework_line_081";
            Answer {
                question_id: question.id.clone(),
                answer: if targeted { "1" } else { "unknown" }.into(),
                assessment: if targeted {
                    Assessment::Neutral
                } else {
                    Assessment::Unknown
                },
                quote: if targeted { "true" } else { "" }.into(),
                location: if targeted {
                    "computed:arbitrary_fact"
                } else {
                    ""
                }
                .into(),
                confidence: Confidence::Low,
            }
        })
        .collect();
    let mut oversized_answers = answers.clone();
    if let Some(answer) = oversized_answers
        .iter_mut()
        .find(|answer| answer.question_id == "framework_line_081")
    {
        answer.answer = "x".repeat(1_001);
    }
    let oversized_result = verify_answers(
        &pack,
        &registry,
        AnswerFile {
            schema_version: 1,
            pack_hash: pack.hash.clone(),
            registry_version: pack.registry_version.clone(),
            prompt_version: "test-1".into(),
            model_name: "test".into(),
            answered_at: "2026-12-04".into(),
            answers: oversized_answers,
            filters: vec![FilterAnswer {
                filter: 4,
                verdict: Verdict::Unknown,
                fail_basis: vec![],
            }],
            certainty_tier: None,
            owner_notes: BTreeMap::new(),
            run_note: None,
            session_input_tokens: None,
            session_output_tokens: None,
            flag_answers: BTreeMap::new(),
        },
    );
    assert!(oversized_result.is_err());
    let result = verify_answers(
        &pack,
        &registry,
        AnswerFile {
            schema_version: 1,
            pack_hash: pack.hash.clone(),
            registry_version: pack.registry_version.clone(),
            prompt_version: "test-1".into(),
            model_name: "test".into(),
            answered_at: "2026-12-04".into(),
            answers,
            filters: vec![FilterAnswer {
                filter: 4,
                verdict: Verdict::Unknown,
                fail_basis: vec![],
            }],
            certainty_tier: None,
            owner_notes: BTreeMap::new(),
            run_note: None,
            session_input_tokens: None,
            session_output_tokens: None,
            flag_answers: BTreeMap::new(),
        },
    );
    assert!(result.is_ok());
    if let Ok(verified) = result {
        let answer = verified
            .answers
            .iter()
            .find(|answer| answer.question_id == "framework_line_081");
        assert!(answer.is_some_and(|answer| answer.assessment == Assessment::Unknown));
    }
}

#[test]
fn extraction_is_deterministic_and_empty_is_reported() {
    let html =
        "<h2>Risk Factors</h2><p>Demand fell in the period.</p><h2>Properties</h2><p>Offices.</p>";
    let first = extract_html_sections(html, &["risk"], 4096);
    let second = extract_html_sections(html, &["risk"], 4096);
    assert_eq!(first.as_ref().ok(), second.as_ref().ok());
    assert!(first.is_ok());
    assert!(extract_html_sections(html, &["unmatched"], 4096).is_err());
}

#[test]
fn extraction_requires_body_text_and_bounds_reported_line_range() {
    assert!(
        extract_sections(
            "# Risk Factors\n# Properties\nOffice space.\n",
            &["risk"],
            4096
        )
        .is_err()
    );

    let sections = extract_sections(
        "# Risk Factors\nbody\nmore body\n# Properties\nOffice space.\n",
        &["risk"],
        20,
    );
    assert!(sections.is_ok());
    if let Ok(sections) = sections {
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0].start_line, 1);
        assert_eq!(sections[0].end_line, 2);
        assert!(sections[0].text.contains("body"));
        assert!(!sections[0].text.contains("more body"));
    }
}

#[test]
fn styled_edgar_heading_is_found_but_table_of_contents_link_is_skipped() {
    let html = "<div>TABLE OF CONTENTS</div><div>Item 1A. Risk Factors ........ 4</div><div class=\"toc\"><a href=\"#item1a\">Item 1A. Risk Factors</a> CONTENTS PAGE</div><div>PART I</div><div id=\"item1a\"><span>Item 1A. Risk Factors</span><p>Actual risk evidence appears here.</p></div><script>fake risk heading</script>";
    let sections = extract_html_sections(html, &["risk"], 4096);
    assert!(sections.is_ok());
    if let Ok(found) = sections {
        assert_eq!(found.len(), 1);
        assert!(
            found
                .first()
                .is_some_and(|section| section.text.contains("Actual risk evidence"))
        );
        assert!(
            found
                .first()
                .is_some_and(|section| !section.text.contains("CONTENTS PAGE"))
        );
        assert!(
            found
                .first()
                .is_some_and(|section| !section.text.contains("fake risk heading"))
        );
    }
}

#[test]
fn oversized_inline_xbrl_relationship_is_ignored_with_exact_source_provenance() {
    let value = "r".repeat(17_000);
    let relationship = format!(
        "<ix:relationship arcrole=\"{value} > </ix:resources></ix:header> Risk Factors fake hidden quote\" />"
    );
    let risk_body = LONG_RISK_DISCLOSURE;
    let html = format!(
        "<div style=\"display:none\"><ix:header><ix:hidden><h2>Risk Factors</h2><p>Hidden header quote must never appear.</p></ix:hidden><ix:resources>{relationship}</ix:resources></ix:header></div><h2>Risk Factors</h2><!-- Risk Factors hidden comment quote --><p>Visible report body {risk_body}</p>"
    );
    let clean_control = format!("<h2>Risk Factors</h2><p>Visible report body {risk_body}</p>");
    let terms = ["risk", "competition", "adversity"];
    let extracted = extract_html_sections(&html, &terms, 4096);
    let control = extract_html_sections(&clean_control, &terms, 4096);
    assert!(extracted.is_ok(), "{extracted:?}");
    assert!(control.is_ok(), "{control:?}");
    let Some(sections) = extracted.ok() else {
        return;
    };
    let Some(control_sections) = control.ok() else {
        return;
    };
    assert_eq!(sections, control_sections);
    assert_eq!(sections.len(), 1);
    assert!(sections[0].text.contains("Visible report body"));
    assert!(!sections[0].text.contains("Hidden header quote"));
    assert!(!sections[0].text.contains("fake hidden quote"));

    let registry = QuestionRegistry::load(std::path::Path::new("questions.toml"));
    assert!(registry.is_ok());
    let Some(registry) = registry.ok() else {
        return;
    };
    let annual = html.into_bytes();
    let mut digest = Sha256::new();
    digest.update(&annual);
    let hash = format!("{:x}", digest.finalize());
    let filing_id = "sec/Archives/edgar/data/879101/000119312526060760/kim-20251231.htm";
    let assembled = EvidencePack::assemble(
        &registry,
        PackAssemblyInput {
            subject_id: "cik:0000879101".into(),
            stage: "deep".into(),
            group_filters: vec![5],
            filing_id: filing_id.into(),
            filing_hash: hash.clone(),
            proxy_id: None,
            annual_report_html: Some(annual),
            proxy_html: None,
            web_evidence: Vec::new(),
            computed_facts: BTreeMap::new(),
            owner_inputs: BTreeMap::new(),
            raised_flags: Vec::new(),
            max_excerpt_bytes: 4096,
            current_extraction: false,
        },
    );
    assert!(assembled.is_ok(), "{assembled:?}");
    let Some(pack) = assembled.ok() else {
        return;
    };
    assert_eq!(pack.filing_id, filing_id);
    assert_eq!(pack.filing_hash, hash);
    assert!(pack.sections.iter().any(|section| {
        section.source == "annual_report"
            && section.source_reference == filing_id
            && section.text.contains("Visible report body")
            && !section.text.contains("Hidden header quote")
    }));
    let excerpt_bytes = pack
        .sections
        .iter()
        .map(|section| section.text.len())
        .fold(0usize, usize::saturating_add);
    assert!(excerpt_bytes <= 4096);
    assert!(pack.source_refs.iter().any(|source| {
        source.kind == "annual_report" && source.reference == filing_id && source.hash == hash
    }));
}

#[test]
fn inline_xbrl_relationship_cap_is_contextual_self_closing_and_bounded() {
    let value = "x".repeat(17_000);
    let outside = format!(
        "<ix:resources><ix:relationship ref=\"{value}\" /></ix:resources><h2>Risk Factors</h2><p>Visible report body.</p>"
    );
    assert!(matches!(
        extract_html_sections(&outside, &["risk"], 4096),
        Err(screener::error::Error::Limit(_))
    ));

    let missing_resources = format!(
        "<ix:header><ix:relationship ref=\"{value}\" /></ix:header><h2>Risk Factors</h2><p>Visible report body.</p>"
    );
    assert!(matches!(
        extract_html_sections(&missing_resources, &["risk"], 4096),
        Err(screener::error::Error::Limit(_))
    ));

    let spoofed_style = format!(
        "<div data-style=\"display:none\"><ix:header><ix:resources><ix:relationship ref=\"{value}\" /></ix:resources></ix:header></div><h2>Risk Factors</h2><p>Visible report body.</p>"
    );
    assert!(matches!(
        extract_html_sections(&spoofed_style, &["risk"], 4096),
        Err(screener::error::Error::Limit(_))
    ));

    let too_large = "x".repeat(33_000);
    let beyond_bound = format!(
        "<ix:header><ix:resources><ix:relationship ref=\"{too_large}\" /></ix:resources></ix:header><h2>Risk Factors</h2><p>Visible report body.</p>"
    );
    assert!(matches!(
        extract_html_sections(&beyond_bound, &["risk"], 4096),
        Err(screener::error::Error::Limit(_))
    ));

    let open_tag = format!(
        "<ix:header><ix:resources><ix:relationship ref=\"{value}\">hidden text</ix:relationship></ix:resources></ix:header><h2>Risk Factors</h2><p>Visible report body.</p>"
    );
    assert!(matches!(
        extract_html_sections(&open_tag, &["risk"], 4096),
        Err(screener::error::Error::Limit(_))
    ));

    let unclosed_resources = format!(
        "<ix:header><ix:resources><ix:relationship ref=\"{value}\" /></ix:header><h2>Risk Factors</h2><p>Visible report body.</p>"
    );
    assert!(matches!(
        extract_html_sections(&unclosed_resources, &["risk"], 4096),
        Err(screener::error::Error::Limit(_))
    ));

    let unclosed_at_body = format!(
        "<div style=\"display:none\"><ix:header><ix:resources><ix:relationship ref=\"{value}\" /></ix:resources><body></body></ix:header></div><h2>Risk Factors</h2><p>Visible report body.</p>"
    );
    assert!(matches!(
        extract_html_sections(&unclosed_at_body, &["risk"], 4096),
        Err(screener::error::Error::Limit(_))
    ));

    let wrapped_in_textarea = format!(
        "<textarea></textareax><div style=\"display:none\"><ix:header><ix:resources><ix:relationship ref=\"{value}\" /></ix:resources></ix:header></div></textarea><h2>Risk Factors</h2><p>Visible report body.</p>"
    );
    assert!(matches!(
        extract_html_sections(&wrapped_in_textarea, &["risk"], 4096),
        Err(screener::error::Error::Limit(_))
    ));

    let hidden_wrapper_sibling = format!(
        "<div style=\"display:none\"><ix:header><ix:resources><ix:relationship ref=\"{value}\" /></ix:resources></ix:header><h2>Risk Factors</h2><p>Only hidden sibling content.</p></div><h2>Risk Factors</h2><p>Visible report body.</p>"
    );
    assert!(matches!(
        extract_html_sections(&hidden_wrapper_sibling, &["risk"], 4096),
        Err(screener::error::Error::Limit(_))
    ));

    let extra_hidden_div = format!(
        "<div style=\"display:none\"><ix:header><ix:resources><ix:relationship ref=\"{value}\" /></ix:resources></ix:header></div><div style=\"display:none\"><h2>Risk Factors</h2><p>Hidden unrelated text.</p></div><h2>Risk Factors</h2><p>Visible report body.</p>"
    );
    assert!(matches!(
        extract_html_sections(&extra_hidden_div, &["risk"], 4096),
        Err(screener::error::Error::Limit(_))
    ));

    let template_body = format!(
        "<div style=\"display:none\"><ix:header><ix:resources><ix:relationship ref=\"{value}\" /></ix:resources></ix:header></div><template><h2>Risk Factors</h2><p>Hidden template text.</p></template>"
    );
    assert!(matches!(
        extract_html_sections(&template_body, &["risk"], 4096),
        Err(screener::error::Error::Limit(_))
    ));

    let comment_forge = format!(
        "<!-- <ix:header><ix:resources> --><ix:relationship ref=\"{value}\" /><h2>Risk Factors</h2><p>Visible report body.</p>"
    );
    assert!(matches!(
        extract_html_sections(&comment_forge, &["risk"], 4096),
        Err(screener::error::Error::Limit(_))
    ));

    let script_forge = format!(
        "<script>const fake = '<ix:header><ix:resources>';</script><ix:relationship ref=\"{value}\" /><h2>Risk Factors</h2><p>Visible report body.</p>"
    );
    assert!(matches!(
        extract_html_sections(&script_forge, &["risk"], 4096),
        Err(screener::error::Error::Limit(_))
    ));

    let attribute_forge = format!(
        "<div data=\"<ix:header><ix:resources>\">content</div><ix:relationship ref=\"{value}\" /><h2>Risk Factors</h2><p>Visible report body.</p>"
    );
    assert!(matches!(
        extract_html_sections(&attribute_forge, &["risk"], 4096),
        Err(screener::error::Error::Limit(_))
    ));

    let oversized_visible = format!(
        "<div title=\"{}\">content</div><h2>Risk Factors</h2><p>Visible report body.</p>",
        "x".repeat(17_000)
    );
    assert!(matches!(
        extract_html_sections(&oversized_visible, &["risk"], 4096),
        Err(screener::error::Error::Limit(_))
    ));
}

#[test]
fn short_unclosed_comments_keep_legacy_extraction_behavior() {
    let malformed = "<h2>Risk Factors</h2><p>Visible report body.</p><!-- unmatched comment";
    let result = extract_html_sections(malformed, &["risk"], 4096);
    assert!(result.is_ok(), "{result:?}");
    if let Ok(sections) = result {
        assert_eq!(sections.len(), 1);
        assert!(sections[0].text.contains("Visible report body"));
    }
}

#[test]
fn sec_heading_entities_are_decoded_before_matching_and_excerpting() {
    let html = "<html><h2>Item&#160;7. Management&#8217;s Discussion</h2><p>Real body evidence.</p></html>";
    let result = extract_html_sections(html, &["management"], 4096);
    assert!(result.is_ok());
    if let Ok(sections) = result {
        assert_eq!(
            sections.first().map(|section| section.title.as_str()),
            Some("Item 7. Management’s Discussion")
        );
    }
}

#[test]
fn body_heading_after_toc_without_part_one_is_retained() {
    let text = "TABLE OF CONTENTS\nMANAGEMENT:\nPage 12\nOTHER INFORMATION:\nPage 13\nMANAGEMENT:\nThe board oversees management through regular meetings and receives detailed reports on performance, strategy, risk, compensation, succession, governance, controls, and long term planning throughout each fiscal year. Directors review these matters with the executive team and document their decisions in committee records.";
    let result = extract_sections(text, &["management"], 4096);
    assert!(result.is_ok());
    if let Ok(sections) = result {
        assert_eq!(sections.len(), 1);
        assert!(
            sections
                .first()
                .is_some_and(|section| section.text.contains("The board oversees"))
        );
    }
}

#[test]
fn long_unlinked_toc_rows_do_not_unlock_body_extraction() {
    let text = "TABLE OF CONTENTS\nMANAGEMENT:\nOverview of company management structure, strategic responsibilities, executive compensation, director oversight, annual plans, committee review, and related governance policy ........ 5\nCompensation decisions and director oversight for the annual period ........ 8\nRisk governance and committee reporting across the company ........ 11";
    let result = extract_sections(text, &["management"], 4096);
    assert!(matches!(result, Err(screener::error::Error::NotFound(_))));
}

#[test]
fn standalone_styled_div_headings_need_a_contiguous_prose_sibling() {
    let body = "Employees across the company receive training in technical specialties, customer service, operations, leadership, safety, and product development. Managers review progress each quarter and identify opportunities for mentoring, professional growth, and deeper expertise in the markets and industries the company serves. Employees also receive continuing education, peer guidance, and career planning support.";
    let filter6_terms = [
        "product",
        "research",
        "development",
        "sales",
        "marketing",
        "employee",
        "management",
        "accounting",
        "industry",
    ];
    let span_heading = format!(
        "<article><div><span style=\"font-weight:700\">Our Employees</span></div><div><span>{body}</span></div><div><span>Subsequent sales information must not be attached to this employee section.</span></div></article>"
    );
    let result = extract_html_sections(&span_heading, &filter6_terms, 4096);
    assert!(result.is_ok());
    if let Ok(sections) = result {
        assert!(
            sections
                .iter()
                .any(|section| section.title == "Our Employees")
        );
        assert!(
            sections
                .iter()
                .all(|section| !section.text.contains("Subsequent sales"))
        );
    }

    let div_heading = format!(
        "<div style=\"font-weight:bold\"><span style=\"font-weight:normal\">Leadership Development</span></div><div><span>{body}</span></div>"
    );
    assert!(extract_html_sections(&div_heading, &filter6_terms, 4096).is_ok());

    let paragraph_heading =
        format!("<p><span style=\"font-weight:700\">Employee Development</span></p><p>{body}</p>");
    assert!(extract_html_sections(&paragraph_heading, &filter6_terms, 4096).is_ok());

    let short_body = "<div><span style=\"font-weight:700\">Our Employees</span></div><div><span>Seven words of brief text.</span></div>";
    assert!(matches!(
        extract_html_sections(short_body, &filter6_terms, 4096),
        Err(screener::error::Error::NotFound(_))
    ));

    let table_heading = format!(
        "<table><tr><td><div><span style=\"font-weight:700\">Our Employees</span></div><div><span>{body}</span></div></td></tr></table>"
    );
    assert!(matches!(
        extract_html_sections(&table_heading, &filter6_terms, 4096),
        Err(screener::error::Error::NotFound(_))
    ));

    let linked_heading = format!(
        "<div><a href=\"#employees\"><span style=\"font-weight:700\">Our Employees</span></a></div><div><span>{body}</span></div>"
    );
    assert!(matches!(
        extract_html_sections(&linked_heading, &filter6_terms, 4096),
        Err(screener::error::Error::NotFound(_))
    ));

    let vote_body = "This management proposal asks shareholders to approve a voting amendment for future annual meetings. The board believes the change will improve accountability, but investors have raised concerns about voting rights, director elections, shareholder approval, ownership concentration, and future amendments. The proposal applies to all holders and does not change operating plans.";
    let vote_proposal = format!(
        "<div style=\"font-weight:bold\">Management Proposal to Amend Voting Rights</div><div><span>{vote_body}</span></div>"
    );
    assert!(matches!(
        extract_html_sections(&vote_proposal, &filter6_terms, 4096),
        Err(screener::error::Error::NotFound(_))
    ));

    let succession_body = "The committee reviews executive succession scenarios and leadership continuity plans throughout the year. Directors evaluate experience in key roles, readiness of internal candidates, mentoring assignments, emergency coverage, and long term organizational resilience. These discussions are revisited after material changes and documented in the governance calendar.";
    let succession = format!(
        "<p><span style=\"font-weight:700\">Management Succession Planning</span></p><p>{succession_body}</p>"
    );
    assert!(extract_html_sections(&succession, &filter6_terms, 4096).is_ok());

    let nested_succession = format!(
        "<p><span><span style=\"font-weight:bold\">Management Succession Planning</span></span></p><p>{succession_body}</p>"
    );
    assert!(extract_html_sections(&nested_succession, &filter6_terms, 4096).is_ok());

    let mixed_nested_succession = format!(
        "<p><span>Other text <span style=\"font-weight:bold\">Management Succession Planning</span></span></p><p>{succession_body}</p>"
    );
    assert!(matches!(
        extract_html_sections(&mixed_nested_succession, &filter6_terms, 4096),
        Err(screener::error::Error::NotFound(_))
    ));

    let linked_nested_succession = format!(
        "<p><span><span style=\"font-weight:bold\"><a href=\"#succession\">Management Succession Planning</a></span></span></p><p>{succession_body}</p>"
    );
    assert!(matches!(
        extract_html_sections(&linked_nested_succession, &filter6_terms, 4096),
        Err(screener::error::Error::NotFound(_))
    ));

    let accounting_heading = format!(
        "<div style=\"font-weight:bold\">Accounting Considerations</div><div><span>{body}</span></div>"
    );
    assert!(matches!(
        extract_html_sections(&accounting_heading, &filter6_terms, 4096),
        Err(screener::error::Error::NotFound(_))
    ));

    let salutation = format!(
        "<div><span style=\"font-weight:700\">To our stockholders, customers, employees, and partners,</span></div><div><span>{body}</span></div>"
    );
    assert!(matches!(
        extract_html_sections(&salutation, &filter6_terms, 4096),
        Err(screener::error::Error::NotFound(_))
    ));

    let employee_compensation = format!(
        "<p><span style=\"font-weight:700\">Employee Benefits and Director Compensation</span></p><p>{body}</p>"
    );
    assert!(matches!(
        extract_html_sections(&employee_compensation, &filter6_terms, 4096),
        Err(screener::error::Error::NotFound(_))
    ));

    let award_body = "The committee recognizes employees for exceptional service and provides awards to qualified participants. The program describes eligibility, grant size, vesting, payment timing, tax treatment, and administrative duties. Employees receive notice of awards after committee approval, and all costs are reviewed by the compensation committee.";
    let award_committee = format!(
        "<div style=\"font-weight:bold\">Employee Awards Committee</div><div><span>{award_body}</span></div>"
    );
    assert!(matches!(
        extract_html_sections(&award_committee, &filter6_terms, 4096),
        Err(screener::error::Error::NotFound(_))
    ));

    let filter5_terms = [
        "risk",
        "competition",
        "legal",
        "technology",
        "customer",
        "industry",
        "management",
    ];
    let talent_management = format!(
        "<div style=\"font-weight:bold\">Talent Management and Learning</div><div><span>{body}</span></div>"
    );
    assert!(matches!(
        extract_html_sections(&talent_management, &filter5_terms, 4096),
        Err(screener::error::Error::NotFound(_))
    ));
}

#[test]
fn fabricated_quote_cannot_support_a_filter_failure() {
    let registry = QuestionRegistry::load(std::path::Path::new("questions.toml"));
    assert!(registry.is_ok());
    let Some(registry) = registry.ok() else {
        return;
    };
    let section = EvidenceSection {
        title: "Risk Factors".into(),
        start_line: 1,
        end_line: 2,
        source: "annual_report".into(),
        source_reference: "10-k-1".into(),
        text: "# Risk Factors\nCustomer demand remains stable.\n".into(),
    };
    let pack = EvidencePack::build(
        &registry,
        "light",
        PackIdentity {
            subject_id: "issuer-1".into(),
            filing_id: "10-k-1".into(),
            filing_hash: "a".repeat(64),
        },
        PackContent {
            sections: vec![section],
            computed_facts: BTreeMap::new(),
            raised_flags: vec!["synthetic flagged ratio".into()],
        },
    );
    assert!(pack.is_ok(), "{pack:?}");
    let Some(pack) = pack.ok() else {
        return;
    };
    let answers = pack
        .questions
        .iter()
        .map(|q| Answer {
            question_id: q.id.clone(),
            answer: if q.filter == 1 {
                "Synthetic flagged ratio is noted; filing detail is insufficient.".into()
            } else {
                "The pack supports this assessment.".into()
            },
            assessment: if q.filter == 1 && q.owner == false {
                Assessment::Unfavorable
            } else {
                Assessment::Unknown
            },
            quote: if q.filter == 1 && q.owner == false {
                "fabricated passage".into()
            } else {
                String::new()
            },
            location: if q.filter == 1 && q.owner == false {
                "section:0:2".into()
            } else {
                String::new()
            },
            confidence: Confidence::High,
        })
        .collect();
    let filters = [1_u8, 2, 3]
        .into_iter()
        .map(|filter| FilterAnswer {
            filter,
            verdict: if filter == 1 {
                Verdict::Fail
            } else {
                Verdict::Unknown
            },
            fail_basis: if filter == 1 {
                pack.questions
                    .iter()
                    .find(|q| q.filter == 1 && q.owner == false)
                    .map(|q| vec![q.id.clone()])
                    .unwrap_or_default()
            } else {
                vec![]
            },
        })
        .collect();
    let input = AnswerFile {
        schema_version: 1,
        pack_hash: pack.hash.clone(),
        registry_version: pack.registry_version.clone(),
        prompt_version: "test-1".into(),
        model_name: "test".into(),
        answered_at: "2026-12-03".into(),
        answers,
        filters,
        certainty_tier: Some(CertaintyTier::B),
        owner_notes: BTreeMap::new(),
        run_note: None,
        session_input_tokens: None,
        session_output_tokens: None,
        flag_answers: pack
            .questions
            .iter()
            .find(|q| q.filter == 1)
            .map(|q| BTreeMap::from([("synthetic flagged ratio".into(), q.id.clone())]))
            .unwrap_or_default(),
    };
    let result = verify_answers(&pack, &registry, input);
    assert!(result.is_ok());
    if let Ok(verified) = result {
        assert_eq!(
            verified
                .filters
                .iter()
                .find(|f| f.filter == 1)
                .map(|f| &f.verdict),
            Some(&Verdict::Unknown)
        );
        assert!(!verified.issues.is_empty());
    }
}

#[test]
fn owner_input_overrides_model_and_never_supports_failure() {
    let registry = QuestionRegistry::load(std::path::Path::new("questions.toml"));
    assert!(registry.is_ok());
    let Some(registry) = registry.ok() else {
        return;
    };
    let owner_q = registry.questions.iter().find(|q| q.framework_line == 90);
    assert!(owner_q.is_some());
    let Some(owner_q) = owner_q else {
        return;
    };
    let owner_text = "Owner memo: mispricing reflects temporary disruption.".to_string();
    let mut owner_inputs = BTreeMap::new();
    owner_inputs.insert(owner_q.id.clone(), owner_text.clone());
    let pack = EvidencePack::assemble(
        &registry,
        PackAssemblyInput {
            subject_id: "issuer-1".into(),
            stage: "deep".into(),
            group_filters: vec![4],
            filing_id: "10-k".into(),
            filing_hash: "b".repeat(64),
            proxy_id: None,
            annual_report_html: None,
            proxy_html: None,
            web_evidence: vec![],
            computed_facts: BTreeMap::new(),
            owner_inputs,
            raised_flags: vec![],
            max_excerpt_bytes: 4096,
            current_extraction: false,
        },
    );
    assert!(pack.is_ok(), "{pack:?}");
    let Some(pack) = pack.ok() else {
        return;
    };
    let answers = pack
        .questions
        .iter()
        .map(|q| Answer {
            question_id: q.id.clone(),
            answer: "model text must be discarded".into(),
            assessment: if q.id == owner_q.id {
                Assessment::Unfavorable
            } else {
                Assessment::Unknown
            },
            quote: "fabricated".into(),
            location: "computed:fake".into(),
            confidence: Confidence::High,
        })
        .collect();
    let input = AnswerFile {
        schema_version: 1,
        pack_hash: pack.hash.clone(),
        registry_version: pack.registry_version.clone(),
        prompt_version: "test-1".into(),
        model_name: "test".into(),
        answered_at: "2026-12-03".into(),
        answers,
        filters: vec![FilterAnswer {
            filter: 4,
            verdict: Verdict::Fail,
            fail_basis: vec![owner_q.id.clone()],
        }],
        certainty_tier: None,
        owner_notes: BTreeMap::new(),
        run_note: None,
        session_input_tokens: None,
        session_output_tokens: None,
        flag_answers: BTreeMap::new(),
    };
    let verified = verify_answers(&pack, &registry, input);
    assert!(verified.is_ok());
    if let Ok(result) = verified {
        let echo = result.answers.iter().find(|a| a.question_id == owner_q.id);
        assert!(echo.is_some_and(|a| a.assessment == Assessment::Neutral
            && a.answer == owner_text
            && a.quote == owner_text
            && a.location == format!("computed:owner:{}", owner_q.id)));
        assert_eq!(
            result.filters.first().map(|f| &f.verdict),
            Some(&Verdict::Unknown)
        );
    }
}

#[test]
fn owner_replacement_cannot_bypass_the_60_word_answer_limit() {
    let registry = QuestionRegistry::load(std::path::Path::new("questions.toml"));
    assert!(registry.is_ok());
    let Some(registry) = registry.ok() else {
        return;
    };
    let owner_q = registry.questions.iter().find(|q| q.framework_line == 90);
    assert!(owner_q.is_some());
    let Some(owner_q) = owner_q else {
        return;
    };
    let long_owner_text = std::iter::repeat_n("evidence", 61)
        .collect::<Vec<_>>()
        .join(" ");
    let pack = EvidencePack::assemble(
        &registry,
        PackAssemblyInput {
            subject_id: "issuer-1".into(),
            stage: "deep".into(),
            group_filters: vec![4],
            filing_id: "10-k".into(),
            filing_hash: "b".repeat(64),
            proxy_id: None,
            annual_report_html: None,
            proxy_html: None,
            web_evidence: vec![],
            computed_facts: BTreeMap::new(),
            owner_inputs: BTreeMap::from([(owner_q.id.clone(), "short owner note".into())]),
            raised_flags: vec![],
            max_excerpt_bytes: 4096,
            current_extraction: false,
        },
    );
    assert!(pack.is_ok(), "{pack:?}");
    let Some(mut pack) = pack.ok() else {
        return;
    };
    // Simulate an older registered pack that predates the owner word cap.
    pack.owner_inputs
        .insert(owner_q.id.clone(), long_owner_text);
    pack.hash.clear();
    let serialized = serde_json::to_vec(&pack);
    assert!(
        serialized.is_ok(),
        "pack serialization must succeed: {serialized:?}"
    );
    let Ok(bytes) = serialized else {
        return;
    };
    pack.hash = format!("{:x}", Sha256::digest(bytes));
    let answers = pack
        .questions
        .iter()
        .map(|question| Answer {
            question_id: question.id.clone(),
            answer: "short model response".into(),
            assessment: Assessment::Unknown,
            quote: String::new(),
            location: String::new(),
            confidence: Confidence::Low,
        })
        .collect();
    let result = verify_answers(
        &pack,
        &registry,
        AnswerFile {
            schema_version: 1,
            pack_hash: pack.hash.clone(),
            registry_version: pack.registry_version.clone(),
            prompt_version: "test-1".into(),
            model_name: "test".into(),
            answered_at: "2026-12-04".into(),
            answers,
            filters: vec![FilterAnswer {
                filter: 4,
                verdict: Verdict::Unknown,
                fail_basis: vec![],
            }],
            certainty_tier: None,
            owner_notes: BTreeMap::new(),
            run_note: None,
            session_input_tokens: None,
            session_output_tokens: None,
            flag_answers: BTreeMap::new(),
        },
    );
    assert!(result.is_err());
}

const LONG_BUSINESS_DESCRIPTION: &str = "The company designs and manufactures specialized equipment for industrial and healthcare customers. Its products are sold through direct sales teams and distribution partners across North America, Europe, and Asia. Recurring maintenance, replacement parts, and service contracts support customer retention. Management describes the principal markets, product families, customer needs, manufacturing footprint, and competitive alternatives in this section.";
const LONG_RISK_DISCLOSURE: &str = "Competition in the company's markets includes established suppliers and new entrants with access to capital, talent, and changing technology. Customers may defer purchases during recessions, and execution failures could delay product launches or increase manufacturing costs. The company relies on key suppliers and must continue investing in research, quality, and service. These business risks could reduce demand, compress margins, and weaken the franchise if management does not respond effectively.";

fn light_pack_result(annual: &[u8], proxy: &[u8]) -> screener::error::Result<EvidencePack> {
    let registry = QuestionRegistry::load(std::path::Path::new("questions.toml"))?;
    let mut digest = Sha256::new();
    digest.update(annual);
    let hash = format!("{:x}", digest.finalize());
    EvidencePack::assemble(
        &registry,
        PackAssemblyInput {
            subject_id: "issuer-light-source-test".into(),
            stage: "light".into(),
            group_filters: vec![1, 2, 3],
            filing_id: "annual-accession/annual.htm".into(),
            filing_hash: hash,
            proxy_id: Some("proxy-accession/proxy.htm".into()),
            annual_report_html: Some(annual.to_vec()),
            proxy_html: Some(proxy.to_vec()),
            web_evidence: Vec::new(),
            computed_facts: BTreeMap::new(),
            owner_inputs: BTreeMap::new(),
            raised_flags: Vec::new(),
            max_excerpt_bytes: 16_000,
            current_extraction: true,
        },
    )
}

#[test]
fn light_pack_needs_a_business_description_from_the_annual_report() {
    let annual = format!("<h2>Business</h2><p>{LONG_BUSINESS_DESCRIPTION}</p>");
    let proxy =
        "<h2>Executive Compensation</h2><p>".to_owned() + &LONG_BUSINESS_DESCRIPTION + "</p>";
    let assembled = light_pack_result(annual.as_bytes(), proxy.as_bytes());
    assert!(assembled.is_ok(), "{assembled:?}");
    let Some(pack) = assembled.ok() else {
        return;
    };
    assert!(pack.sections.iter().any(|section| {
        section.source == "annual_report"
            && section.title.to_ascii_lowercase().contains("business")
            && section.text.contains("specialized equipment")
    }));

    for (heading, description) in [
        (
            "Item 1. Business",
            "Datadog, Inc. is a monitoring and security platform for cloud applications.",
        ),
        (
            "Item 1. Business",
            "Boeing is one of the world's major aerospace firms and supports airlines, defense customers, and commercial operators.",
        ),
        (
            "Lines of Business",
            "State Street provides investment servicing and investment management to institutional customers.",
        ),
        (
            "Through its Pharmaceutical Distribution businesses",
            "Cardinal Health distributes pharmaceutical products and services to pharmacies, hospitals, and other customers.",
        ),
        (
            "Products",
            "NIKE designs and sells footwear, apparel, and equipment for athletes and customers around the world.",
        ),
        (
            "Item 1. Business",
            "The company's operating segments serve distinct markets and offer services through regional business units.",
        ),
        (
            "Business Segments",
            "The company reports its operations in several segments that serve customers across the United States.",
        ),
        (
            "Our Customers",
            "Retailers, contractors, and homeowners use the company's products and services for building projects.",
        ),
        (
            "Services",
            "The company provides locomotive maintenance, repair, modernization, and fleet support services.",
        ),
        (
            "Overview",
            "The company supplies equipment and services to industrial and commercial customers.",
        ),
        (
            "Item 1. Business",
            "Our mission is to improve customer access to semiconductor components. We design and sell integrated circuits used in power management and communications. For purposes of this report, product names are trademarks of their owners. See Item 7 for financial results.",
        ),
        (
            "Item 1. Business",
            "Unless the context otherwise requires, Company refers to the issuer and its subsidiaries.\n\nDescription of Business\n\nWe deliver home improvement products through stores, online ordering, and in-home installation services for retail and professional customers.",
        ),
        (
            "Item 1. Business",
            "In this report, Company means the issuer and its subsidiaries.\n\nGeneral\n\nOur beverages are sold around the world under our trademarks, with products organized across several beverage categories.",
        ),
    ] {
        let annual = format!("<h2>{heading}</h2><p>{description}</p>");
        let accepted = light_pack_result(annual.as_bytes(), proxy.as_bytes());
        assert!(accepted.is_ok(), "{heading}: {accepted:?}");
    }

    for (heading, body) in [
        (
            "Business Unit Audit and Divestiture",
            "The company completed an audit, recorded a divestiture, and disclosed transaction costs for the acquired business unit.",
        ),
        (
            "BDS Business Acquisition",
            "The company acquired manufacturing assets and assumed obligations under the transaction agreement, with purchase accounting adjustments recorded during integration.",
        ),
        (
            "Company Definition",
            "In this report, Company means the corporation and its consolidated subsidiaries as defined under applicable accounting rules.",
        ),
        (
            "Item 1. Business",
            "The glossary in this report defines selected terms; see Products and Services on pages 10 through 22 for descriptions of products and customers.",
        ),
        (
            "Item 1. Business",
            "This report contains forward-looking statements about future financial results, economic conditions, funding needs, and risks that may affect operations. Actual outcomes may differ materially from these projections.",
        ),
        (
            "Item 1. Business",
            "Definitions of Abbreviations\nABC means a defined term used in this filing.",
        ),
        ("Overview", "General"),
        ("Item 1. Business", "\u{200b}\u{feff}"),
        (
            "Our Business",
            "Our mission is to increase economic freedom and empower people around the world through an open financial system.",
        ),
        (
            "Coinbase Overview",
            "Coinbase's mission is to increase economic freedom through an open financial system.",
        ),
        (
            "Item 1. Business",
            "The company completed a court-approved plan of reorganization, transferred vested liabilities to a debtor entity, and resolved creditor claims through a settlement agreement.",
        ),
    ] {
        let annual = format!("<h2>{heading}</h2><p>{body}</p>");
        let rejected = light_pack_result(annual.as_bytes(), proxy.as_bytes());
        assert!(rejected.is_err(), "{heading}: {rejected:?}");
    }

    let unrelated_annual = format!("<h2>Risk Factors</h2><p>{LONG_RISK_DISCLOSURE}</p>");
    let proxy_business = format!("<h2>Business</h2><p>{LONG_BUSINESS_DESCRIPTION}</p>");
    assert!(matches!(
        light_pack_result(unrelated_annual.as_bytes(), proxy_business.as_bytes()),
        Err(screener::error::Error::NotFound(_))
    ));
}

fn deep5_pack_result(annual: &[u8]) -> screener::error::Result<EvidencePack> {
    let registry = QuestionRegistry::load(std::path::Path::new("questions.toml"))?;
    let mut digest = Sha256::new();
    digest.update(annual);
    let hash = format!("{:x}", digest.finalize());
    EvidencePack::assemble(
        &registry,
        PackAssemblyInput {
            subject_id: "issuer-deep5-source-test".into(),
            stage: "deep".into(),
            group_filters: vec![5],
            filing_id: "annual-accession/annual.htm".into(),
            filing_hash: hash,
            proxy_id: None,
            annual_report_html: Some(annual.to_vec()),
            proxy_html: None,
            web_evidence: Vec::new(),
            computed_facts: BTreeMap::new(),
            owner_inputs: BTreeMap::new(),
            raised_flags: Vec::new(),
            max_excerpt_bytes: 24_000,
            current_extraction: true,
        },
    )
}

#[test]
fn deep5_rejects_reference_only_text_and_recovers_the_authoritative_body() {
    let references = "<h2>Risk Factors</h2><p>See Item 1A, Risk Factors, on pages 12 through 18 for discussion of competition, technology, customers, recession exposure, supplier concentration, product liability, and changing industry conditions.</p><p>Refer to Item 7, Management's Discussion and Analysis, on pages 33 through 48 for additional discussion of market risks, operating trends, pricing pressure, strategic plans, and financial exposure.</p>";
    assert!(matches!(
        deep5_pack_result(references.as_bytes()),
        Err(screener::error::Error::NotFound(_))
    ));

    for (heading, body) in [
        ("Risk Factors", "Pages -"),
        (
            "Risk Factors",
            "This information is incorporated by reference from another filing; see Item 7 on page 45 for the discussion.",
        ),
        (
            "Significant Customer",
            "North America 62%, Europe 24%, Asia 14%; consolidated customer billing by geography for the period.",
        ),
        (
            "Net Revenue by Region and Customer Billing Location",
            "North America 1,200 35%\nEurope 900 27%\nAsia 700 21%\nOther regions 600 17%\nNoncontrolling interest loss (12) 3%",
        ),
        (
            "Item 3. Legal Proceedings",
            "Certain ordinary-course legal matters are described in Note 22. That discussion is incorporated by reference into this report.",
        ),
        (
            "Item 12. Security Ownership of Beneficial Owners and Management",
            "Beneficial owners and management\nCommon stock 1,250,000\nOptions 75,000\nRestricted units 14,000\nEquity compensation plans 3,000,000",
        ),
    ] {
        let annual = format!("<h2>{heading}</h2><p>{body}</p>");
        let rejected = deep5_pack_result(annual.as_bytes());
        assert!(rejected.is_err(), "{heading}: {rejected:?}");
    }

    for (heading, body) in [
        (
            "Industry and Market Risks",
            "Oil and gas price volatility can hurt demand for the issuer's products and services.",
        ),
        (
            "Item 1A. Risk Factors",
            "Pricing and loss-estimation uncertainty may adversely affect underwriting results and earnings.",
        ),
        (
            "Significant Customer",
            "No customer accounted for 10% or more of NIKE revenue in fiscal 2026.",
        ),
    ] {
        let annual = format!("<h2>{heading}</h2><p>{body}</p>");
        let accepted = deep5_pack_result(annual.as_bytes());
        assert!(accepted.is_ok(), "{heading}: {accepted:?}; {body}");
    }

    let html = format!(
        "<h2>Table of Contents</h2><p>Item 1A. Risk Factors ........ 12</p><h2>Part I</h2><h2>Item 1A. Risk Factors</h2><p>{LONG_RISK_DISCLOSURE}</p>"
    );
    let assembled = deep5_pack_result(html.as_bytes());
    assert!(assembled.is_ok(), "{assembled:?}");
    let Some(pack) = assembled.ok() else {
        return;
    };
    assert!(pack.sections.iter().any(|section| {
        section.source == "annual_report"
            && section.title.to_ascii_lowercase().contains("risk")
            && section
                .text
                .contains("Competition in the company's markets")
    }));
    assert!(
        pack.sections
            .iter()
            .all(|section| !section.text.contains("........ 12"))
    );
}
