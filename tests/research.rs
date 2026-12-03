use std::collections::BTreeMap;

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
