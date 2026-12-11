use super::*;
use screener::{
    research::{
        self, AnnualReportAmendmentEvidence, Assessment, PackAssemblyInput, PackSource, WebEvidence,
    },
    sources::proxy_filing_for_source,
};
use std::collections::BTreeSet;

fn source(store: &Store, data: &Snapshot, dataset: Dataset, id: &str) -> Result<Option<Vec<u8>>> {
    let Some(raw) = attachment(data, &dataset, id) else {
        return Ok(None);
    };
    let bytes = store.payload_bytes(&raw.hash)?;
    Ok(Some(bytes))
}

fn annual_amendment_evidence(
    store: &Store,
    data: &Snapshot,
    issuer: &model::Issuer,
) -> Result<Vec<AnnualReportAmendmentEvidence>> {
    if data.gaps.iter().any(|gap| {
        gap.subject.as_deref() == Some(&issuer.id)
            && gap.dataset == Dataset::SecSubmissions
            && gap.code == "annual_filing_period_unresolved"
    }) {
        return Err(Error::NotFound(
            "latest indexed annual period is unresolved; no annual source can be packed".into(),
        ));
    }
    let amendment_index_present = data.attempts.iter().any(|attempt| {
        attempt.dataset == Dataset::AnnualReportAmendment
            && attempt.subject.as_deref() == Some(&issuer.id)
    });
    if !amendment_index_present {
        return Ok(Vec::new());
    }
    let Some(annual_payload) = attachment(data, &Dataset::AnnualReport, &issuer.id) else {
        return Err(Error::NotFound(
            "managed annual amendment context has no captured original annual body".into(),
        ));
    };
    let Some(original) = annual_filing_for_source(&annual_payload.source, &issuer.filings) else {
        return Err(Error::Integrity(
            "captured annual payload is not bound to an indexed filing accession".into(),
        ));
    };
    if original.amended_annual {
        return Err(Error::Integrity(
            "managed annual acquisition selected an amendment as its original".into(),
        ));
    }
    let Some(cik) = issuer.cik.as_deref() else {
        return Err(Error::Integrity(
            "captured annual amendment has no verified issuer CIK".into(),
        ));
    };
    if !archive_source_matches(&annual_payload.source, cik, original) {
        return Err(Error::Integrity(
            "captured annual source does not match the indexed CIK, accession, and document".into(),
        ));
    }
    let Some(report_date) = original.report_date.as_deref() else {
        return Err(Error::NotFound(
            "annual amendment period cannot be paired without the original report date".into(),
        ));
    };
    let Some(base_form) = annual_form_base(&original.form) else {
        return Err(Error::Integrity(
            "captured annual source is not an indexed annual form".into(),
        ));
    };
    let mut applicable: Vec<&model::FilingEvidence> = issuer
        .filings
        .iter()
        .filter(|filing| {
            filing.amended_annual
                && filing.filing_date <= data.as_of
                && annual_form_base(&filing.form) == Some(base_form)
                && filing.report_date.as_deref() == Some(report_date)
        })
        .collect();
    applicable.sort_by(|left, right| {
        (&left.filing_date, &left.accession).cmp(&(&right.filing_date, &right.accession))
    });
    if applicable.len() > 4 {
        return Err(Error::Limit(
            "annual amendments exceed the bounded pack limit".into(),
        ));
    }
    if applicable.is_empty() {
        return Err(Error::Integrity(
            "annual amendment attempt has no exact-period filing index row".into(),
        ));
    }
    let chronology_ambiguous = applicable.windows(2).any(|pair| {
        pair.first()
            .zip(pair.get(1))
            .is_some_and(|(left, right)| left.filing_date == right.filing_date)
    });
    let captured = successful_attachments(data, &Dataset::AnnualReportAmendment, &issuer.id);
    let mut evidence = Vec::new();
    for filing in applicable {
        let matches: Vec<_> = captured
            .iter()
            .copied()
            .filter(|payload| amendment_source_matches(&payload.source, cik, filing))
            .collect();
        if matches.len() != 1 {
            return Err(Error::NotFound(format!(
                "indexed annual amendment {} body is absent or not uniquely accession-bound",
                filing.accession
            )));
        }
        let Some(payload) = matches.first().copied() else {
            return Err(Error::Integrity(
                "annual amendment payload binding disappeared".into(),
            ));
        };
        evidence.push(AnnualReportAmendmentEvidence {
            reference: format!(
                "{}/{} ({} filed {}; report period {})",
                filing.accession,
                filing.primary_document,
                filing.form,
                filing.filing_date,
                report_date
            ),
            filing_date: filing.filing_date.clone(),
            hash: payload.hash.clone(),
            html: store.payload_bytes(&payload.hash)?,
            chronology_ambiguous,
        });
    }
    Ok(evidence)
}

fn annual_form_base(form: &str) -> Option<&str> {
    match form {
        "10-K" | "10-K/A" => Some("10-K"),
        "20-F" | "20-F/A" => Some("20-F"),
        "40-F" | "40-F/A" => Some("40-F"),
        _ => None,
    }
}

fn amendment_source_matches(source: &str, cik: &str, filing: &model::FilingEvidence) -> bool {
    archive_source_matches(source, cik, filing)
}

fn archive_source_matches(source: &str, cik: &str, filing: &model::FilingEvidence) -> bool {
    let cik_path = cik.trim_start_matches('0');
    let accession = filing.accession.replace('-', "");
    if cik_path.is_empty() {
        return false;
    }
    let parts: Vec<&str> = source.split('/').collect();
    parts.windows(4).any(|window| {
        window.first() == Some(&"data")
            && window.get(1) == Some(&cik_path)
            && window.get(2) == Some(&accession.as_str())
            && window.get(3) == Some(&filing.primary_document.as_str())
    })
}

pub(super) struct PackRequest<'a> {
    pub id: &'a str,
    pub ticker: &'a str,
    pub part: Part,
    pub audit: bool,
    pub output: &'a Path,
    pub web: Option<&'a Path>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WebInput {
    url: String,
    text: String,
}
pub(super) fn pack(root: &Path, store: &Store, options: PackRequest<'_>) -> Result<()> {
    let PackRequest {
        id,
        ticker,
        part,
        audit,
        output,
        web,
    } = options;
    let mut a = Archive::open(root)?;
    let saved = get_run(&a, id)?;
    let data = store.verify(&saved.inputs.snapshot)?;
    let iss = issuer(&data, ticker)?;
    let company = saved
        .result
        .companies
        .iter()
        .find(|c| c.ticker == ticker)
        .ok_or_else(|| Error::NotFound(ticker.into()))?;
    if audit && (part == Part::Light || !saved.result.audit.iter().any(|c| c.ticker == ticker)) {
        return Err(Error::Invalid(
            "blind deep packs require a member of this run's audit sample".into(),
        ));
    }
    if part != Part::Light
        && !audit
        && !(company.evidence.as_ref().is_some_and(|e| e.light_pass)
            && company.reconciliation.as_ref().is_some_and(|r| r.passed)
            && company.choices.iter().any(|l| {
                company
                    .price
                    .amount()
                    .is_some_and(|price| price <= l.research_price)
            }))
    {
        return Err(Error::Invalid(
            "deep research requires a qualifying light card, price in band and reconciled facts"
                .into(),
        ));
    }
    let reg = QuestionRegistry::from_frozen_toml(&saved.inputs.registry)?;
    let pol: Policy = toml::from_str(&saved.inputs.policy)?;
    let stamp = filing(&data, iss)?;
    let doc_id = |forms: &[&str]| {
        iss.filings
            .iter()
            .filter(|f| forms.contains(&f.form.as_str()) && f.filing_date <= data.as_of)
            .max_by_key(|f| (&f.filing_date, &f.accession))
            .map(|f| format!("{}/{}", f.accession, f.primary_document))
    };
    let annual_doc_id = captured_annual_doc_id(&data, iss)
        .or_else(|| doc_id(&["10-K", "10-K/A", "20-F", "20-F/A", "40-F", "40-F/A"]));
    let scope = format!(
        "{} [{} {}]",
        annual_doc_id.unwrap_or_else(|| stamp.clone()),
        if audit { "blind audit" } else { "research" },
        part.key()
    );
    let scope_filters = if part == Part::Light {
        vec![1, 2, 3]
    } else {
        part.filters().to_vec()
    };
    let owners = engine::owners(&a, &saved.inputs.owners)?;
    let mut facts = BTreeMap::new();
    let current_answer_engine = is_current_answer_engine(&saved.inputs.engine);
    if let Some(version) = answer_context_marker(&saved.inputs.engine) {
        facts.insert("answer_context_version".into(), version.into());
    }
    if !current_answer_engine {
        // Preserve the pre-0.2.3 pack schema exactly. Archived runs include
        // these issuer metrics in every research pack's hashed computed facts.
        let metrics = serde_json::to_value(&company.metrics)?;
        if let Some(object) = metrics.as_object() {
            for (key, value) in object {
                if key != "derivations" {
                    facts.insert(key.clone(), serde_json::to_string(value)?);
                }
            }
        }
        facts.insert("price".into(), serde_json::to_string(&company.price)?);
        facts.insert(
            "valuation_lenses".into(),
            serde_json::to_string(&company.choices)?,
        );
        facts.insert("ig_yield".into(), historical_ig_yield(&data)?);
    } else if part == Part::Deep4 {
        // Current Filter 4 packs are tied to this share class, price, policy,
        // and light answer. Other current packs remain issuer-level.
        facts.insert("security_ticker".into(), ticker.to_owned());
        let m = serde_json::to_value(&company.metrics)?;
        if let Some(obj) = m.as_object() {
            for (k, v) in obj {
                if k != "derivations" {
                    facts.insert(k.clone(), serde_json::to_string(v)?);
                }
            }
        }
        facts.insert(
            "ncav_per_share".into(),
            serde_json::to_string(&company.metrics.anchors.net_current_asset_value_per_share)?,
        );
        facts.insert("price".into(), serde_json::to_string(&company.price)?);
        facts.insert(
            "screening_policy_hash".into(),
            model::sha256(saved.inputs.policy.as_bytes()),
        );
        facts.insert(
            "valuation_lenses".into(),
            serde_json::to_string(&company.choices)?,
        );
        facts.insert("ig_yield".into(), historical_ig_yield(&data)?);
        if let Some(answer_hash) = captured_light_answer_hash(
            &a,
            &saved,
            &iss.id,
            iss.filing_history_complete,
            captured_proxy(&data, iss).as_ref(),
            &stamp,
            &company.metrics.flags,
            &owners,
            &reg,
        )? {
            facts.insert("light_answer_hash".into(), answer_hash);
        }
    }
    let owner_inputs: BTreeMap<_, _> = owners
        .into_iter()
        .filter(|((subject, q), _)| {
            subject == &iss.id
                && reg
                    .questions
                    .iter()
                    .any(|e| e.answer_required && e.id == *q && scope_filters.contains(&e.filter))
        })
        .map(|((_, q), v)| (q, v))
        .collect();
    for (id, v) in &owner_inputs {
        facts.insert(format!("owner:{id}"), v.clone());
    }
    let mut web_evidence = Vec::new();
    if let Some(path) = web {
        let inputs: Vec<WebInput> = serde_json::from_str(&text_file(path, 1024 * 1024)?)?;
        if inputs.len() > 32 {
            return Err(Error::Limit("at most 32 web sources per pack".into()));
        }
        for item in inputs {
            if !item.url.starts_with("https://")
                || item.url.chars().any(char::is_control)
                || item.text.trim().is_empty()
            {
                return Err(Error::Invalid(
                    "web evidence requires an HTTPS URL and nonempty text".into(),
                ));
            }
            web_evidence.push(WebEvidence {
                reference: item.url,
                text: item.text.into_bytes(),
            });
        }
    }
    let needs_annual = reg
        .stage_questions(if part == Part::Light { "light" } else { "deep" })
        .into_iter()
        .any(|question| {
            question.source == "annual_report" && scope_filters.contains(&question.filter)
        });
    let amendments = if needs_annual {
        annual_amendment_evidence(store, &data, iss)?
    } else {
        Vec::new()
    };
    if !amendments.is_empty() {
        facts.insert(
            "annual_report_amendment_guidance".into(),
            "The pack includes the original annual filing and every indexed same-period amendment as separately attributed sources. Use the latest amendment excerpt for current text that it covers; if a requested topic is not present in all applicable amendment excerpts, or their effect cannot be established, answer Unknown.".into(),
        );
    }
    let (proxy_id, proxy_html) = match captured_proxy(&data, iss) {
        Some((payload, reference)) => (Some(reference), Some(store.payload_bytes(&payload.hash)?)),
        None => (None, None),
    };
    let assembled = EvidencePack::assemble_with_amendments(
        &reg,
        PackAssemblyInput {
            subject_id: iss.id.clone(),
            stage: if part == Part::Light { "light" } else { "deep" }.into(),
            group_filters: scope_filters.clone(),
            filing_id: scope,
            proxy_id,
            filing_hash: attachment(&data, &Dataset::AnnualReport, &iss.id)
                .map_or_else(|| stamp.clone(), |r| r.hash.clone()),
            annual_report_html: source(store, &data, Dataset::AnnualReport, &iss.id)?,
            proxy_html,
            web_evidence,
            owner_inputs,
            computed_facts: facts,
            raised_flags: if !current_answer_engine
                || research::carries_flags(
                    if part == Part::Light { "light" } else { "deep" },
                    &scope_filters,
                ) {
                company.metrics.flags.clone()
            } else {
                Vec::new()
            },
            max_excerpt_bytes: if part == Part::Light {
                pol.research.light_pack_token_cap / 3
            } else {
                24000
            },
            current_extraction: matches!(saved.inputs.engine.as_str(), "0.2.4")
                || saved.inputs.engine == ENGINE_VERSION,
        },
        amendments,
    );
    let extraction_key = format!(
        "extraction/{}/{}/{}/{}",
        saved.inputs.snapshot,
        reg.canonical_hash()?,
        iss.id,
        part.key()
    );
    let pack = match assembled {
        Ok(pack) => pack,
        Err(error) => {
            if !audit {
                let entry = serde_json::to_vec(&(iss.id.as_str(), part, Some(error.to_string())))?;
                a.put_and_select(ArtifactKind::Note, &extraction_key, Some(&stamp), &entry)?;
            }
            return Err(error);
        }
    };
    let file = serde_json::to_vec_pretty(&pack)?;
    if part == Part::Light && file.len() > pol.research.light_pack_token_cap {
        return Err(Error::Limit(
            "light pack exceeds conservative UTF-8 byte ceiling for policy token cap".into(),
        ));
    }
    let key = format!("{}/{}", saved.inputs.snapshot, pack.hash);
    let hash = pack.hash.clone();
    let registered = RegisteredPack {
        snapshot: saved.inputs.snapshot.clone(),
        stamp: stamp.clone(),
        part,
        audit,
        pack,
    };
    a.put_and_select(
        ArtifactKind::Pack,
        &key,
        Some(&stamp),
        &serde_json::to_vec(&registered)?,
    )?;
    if !audit && a.current(ArtifactKind::Note, &extraction_key)?.is_some() {
        a.put_and_select(
            ArtifactKind::Note,
            &extraction_key,
            Some(&stamp),
            &serde_json::to_vec(&(iss.id.as_str(), part, None::<String>))?,
        )?;
    }
    write_export(output, &file)?;
    emit(&format!(
        "Pack {hash} | {} | {} bytes\n",
        part.key(),
        file.len()
    ))
}

fn historical_ig_yield(data: &Snapshot) -> Result<String> {
    serde_json::to_string(
        &data
            .macro_series
            .iter()
            .find(|series| series.series_id == "BAMLC0A0CMEY")
            .and_then(|series| series.observations.last())
            .and_then(|point| point.value.amount()),
    )
    .map_err(Into::into)
}

pub(super) fn captured_proxy<'a>(
    data: &'a Snapshot,
    issuer: &model::Issuer,
) -> Option<(&'a model::PayloadRef, String)> {
    let payload = attachment(data, &Dataset::Proxy, &issuer.id)?;
    let filing = proxy_filing_for_source(&payload.source, issuer.cik.as_deref(), &issuer.filings)?;
    Some((
        payload,
        format!("{}/{}", filing.accession, filing.primary_document),
    ))
}

pub(super) fn captured_proxy_with_index<'a>(
    index: &SnapshotIndex<'a>,
    issuer: &model::Issuer,
) -> Option<(&'a model::PayloadRef, String)> {
    let payload = index.attachment(&Dataset::Proxy, &issuer.id)?;
    let filing = proxy_filing_for_source(&payload.source, issuer.cik.as_deref(), &issuer.filings)?;
    Some((
        payload,
        format!("{}/{}", filing.accession, filing.primary_document),
    ))
}

pub(super) fn proxy_sources_match(
    sources: &[PackSource],
    proxy: Option<&(&model::PayloadRef, String)>,
) -> bool {
    sources
        .iter()
        .filter(|source| source.kind == "proxy")
        .all(|source| {
            proxy.is_some_and(|(payload, reference)| {
                source.reference == *reference && source.hash == payload.hash
            })
        })
}

fn captured_annual_doc_id(data: &Snapshot, issuer: &model::Issuer) -> Option<String> {
    let payload = attachment(data, &Dataset::AnnualReport, &issuer.id)?;
    annual_doc_for_source(&payload.source, &issuer.filings)
}

fn annual_doc_for_source(source: &str, filings: &[model::FilingEvidence]) -> Option<String> {
    annual_filing_for_source(source, filings)
        .map(|filing| format!("{}/{}", filing.accession, filing.primary_document))
}

fn annual_filing_for_source<'a>(
    source: &str,
    filings: &'a [model::FilingEvidence],
) -> Option<&'a model::FilingEvidence> {
    let path_components: Vec<&str> = source.split('/').collect();
    filings
        .iter()
        .filter(|filing| {
            matches!(
                filing.form.as_str(),
                "10-K" | "10-K/A" | "20-F" | "20-F/A" | "40-F" | "40-F/A"
            )
        })
        .find(|filing| {
            let accession = filing.accession.replace('-', "");
            path_components
                .iter()
                .any(|component| *component == accession)
        })
}

#[cfg(test)]
mod tests {
    use super::super::RegisteredPack;
    use super::{
        annual_doc_for_source, answer_artifact_key, deep4_light_hash_matches,
        deep4_policy_matches_run, proxy_sources_match,
    };
    use crate::Part;
    use screener::ENGINE_VERSION;
    use screener::{
        model::{Dataset, FilingEvidence, PayloadRef},
        research::{EvidencePack, PackSource},
    };
    use std::collections::BTreeMap;

    #[test]
    fn answer_context_marker_matches_run_version() {
        assert_eq!(
            super::answer_context_marker(ENGINE_VERSION),
            Some(ENGINE_VERSION)
        );
        assert_eq!(super::answer_context_marker("0.2.2"), None);
        assert_eq!(super::answer_context_marker("0.2.3"), Some("0.2.3"));
        assert_eq!(super::answer_context_marker("0.2.4"), Some("0.2.4"));
    }

    #[test]
    fn current_light_answer_precedes_legacy_fallback() {
        assert_eq!(
            super::prefer_current_light_hash(vec![
                (false, "legacy-fail".into()),
                (true, "current-pass".into()),
            ]),
            Some("current-pass".into())
        );
        assert_eq!(
            super::prefer_current_light_hash(vec![(false, "legacy-fail".into())]),
            Some("legacy-fail".into())
        );
    }

    #[test]
    fn proxy_answers_require_the_captured_reference_and_hash() {
        let payload = PayloadRef {
            hash: "fixture-hash".into(),
            source: "synthetic:sec/Archives/edgar/data/1/000000000126000010/proxy.htm".into(),
            dataset: Dataset::Proxy,
            subject: Some("cik:0000000001".into()),
            retrieved_at: "2026-03-01T00:00:00Z".into(),
            bytes: 1,
        };
        let capture = (&payload, "0000000001-26-000010/proxy.htm".into());
        let mut source = PackSource {
            kind: "proxy".into(),
            reference: "0000000001-26-000020/other-proxy.htm".into(),
            hash: payload.hash.clone(),
        };
        assert!(!proxy_sources_match(&[source.clone()], Some(&capture)));
        source.reference = capture.1.clone();
        assert!(proxy_sources_match(&[source.clone()], Some(&capture)));
        source.hash = "other-hash".into();
        assert!(!proxy_sources_match(&[source], Some(&capture)));
    }

    #[test]
    fn current_deep_answer_keys_keep_dual_class_results_separate() {
        let pack_for = |ticker: &str, snapshot: &str, policy: &str, light: Option<&str>| {
            let mut computed_facts = BTreeMap::from([
                ("security_ticker".into(), ticker.into()),
                ("screening_policy_hash".into(), policy.into()),
            ]);
            if let Some(hash) = light {
                computed_facts.insert("light_answer_hash".into(), hash.into());
            }
            RegisteredPack {
                snapshot: snapshot.into(),
                stamp: "filing-1".into(),
                part: Part::Deep4,
                audit: false,
                pack: EvidencePack {
                    schema_version: 1,
                    registry_version: "registry-1".into(),
                    registry_hash: "0".repeat(64),
                    stage: "deep".into(),
                    subject_id: "issuer-1".into(),
                    filing_id: "filing-1".into(),
                    filing_hash: "0".repeat(64),
                    source_refs: Vec::new(),
                    owner_inputs: BTreeMap::new(),
                    scope_filters: vec![3],
                    sections: Vec::new(),
                    computed_facts,
                    raised_flags: Vec::new(),
                    extraction_gaps: Vec::new(),
                    questions: Vec::new(),
                    hash: "0".repeat(64),
                },
            }
        };
        let class_a = pack_for("DUAL.A", "snapshot-1", "policy-1", Some("light-a"));
        let class_b = pack_for("DUAL.B", "snapshot-1", "policy-1", Some("light-a"));
        let current_a = answer_artifact_key(&class_a, true);
        let current_b = answer_artifact_key(&class_b, true);
        assert!(current_a.is_ok());
        assert!(current_b.is_ok());
        assert_ne!(current_a.ok(), current_b.ok());
        let old_policy = pack_for("DUAL.A", "snapshot-1", "policy-1", Some("light-a"));
        let new_policy = pack_for("DUAL.A", "snapshot-1", "policy-2", Some("light-a"));
        assert_ne!(
            answer_artifact_key(&old_policy, true).ok(),
            answer_artifact_key(&new_policy, true).ok()
        );
        let old_snapshot = pack_for("DUAL.A", "snapshot-1", "policy-1", Some("light-a"));
        let new_snapshot = pack_for("DUAL.A", "snapshot-2", "policy-1", Some("light-a"));
        assert_ne!(
            answer_artifact_key(&old_snapshot, true).ok(),
            answer_artifact_key(&new_snapshot, true).ok()
        );
        let legacy_a = answer_artifact_key(&class_a, false);
        let legacy_b = answer_artifact_key(&class_b, false);
        assert_eq!(legacy_a.ok(), legacy_b.ok());
        assert!(!deep4_policy_matches_run(
            Part::Deep4,
            true,
            Some("policy-1"),
            "policy-2"
        ));
        assert!(deep4_policy_matches_run(
            Part::Deep4,
            true,
            Some("policy-2"),
            "policy-2"
        ));
        assert!(deep4_policy_matches_run(
            Part::Deep4,
            false,
            None,
            "policy-2"
        ));
        assert_ne!(
            answer_artifact_key(
                &pack_for("DUAL.A", "snapshot-1", "policy-1", Some("light-a")),
                true
            )
            .ok(),
            answer_artifact_key(
                &pack_for("DUAL.A", "snapshot-1", "policy-1", Some("light-b")),
                true
            )
            .ok()
        );
        let mut owner_changed = class_a;
        owner_changed
            .pack
            .owner_inputs
            .insert("owner_question".into(), "new owner answer".into());
        assert_ne!(
            answer_artifact_key(&owner_changed, true).ok(),
            answer_artifact_key(
                &pack_for("DUAL.A", "snapshot-1", "policy-1", Some("light-a")),
                true
            )
            .ok()
        );
        let mut risk_a = pack_for("DUAL.A", "snapshot-1", "policy-1", Some("light-a"));
        let mut risk_b = pack_for("DUAL.B", "snapshot-1", "policy-1", Some("light-a"));
        risk_a.part = Part::Deep5;
        risk_b.part = Part::Deep5;
        risk_a.pack.raised_flags = vec!["current flag".into()];
        risk_b.pack.raised_flags = vec!["different current flag".into()];
        assert_ne!(
            answer_artifact_key(&risk_a, true).ok(),
            answer_artifact_key(&risk_b, true).ok()
        );
        let mut light_a = pack_for("DUAL.A", "snapshot-1", "policy-1", Some("light-a"));
        let mut light_b = pack_for("DUAL.B", "snapshot-1", "policy-1", Some("light-a"));
        light_a.part = Part::Light;
        light_b.part = Part::Light;
        light_a.pack.stage = "light".into();
        light_b.pack.stage = "light".into();
        light_a.pack.raised_flags = vec!["class A price flag".into()];
        light_b.pack.raised_flags = vec!["class B price flag".into()];
        assert_ne!(
            answer_artifact_key(&light_a, true).ok(),
            answer_artifact_key(&light_b, true).ok()
        );
        assert!(!deep4_light_hash_matches(
            Some("light-a"),
            Some("light-b"),
            false
        ));
        assert!(deep4_light_hash_matches(
            Some("light-a"),
            Some("light-a"),
            false
        ));
        assert!(!deep4_light_hash_matches(None, None, false));
        assert!(deep4_light_hash_matches(None, None, true));
    }

    #[test]
    fn captured_amendment_controls_annual_pack_label() {
        let filings = vec![
            FilingEvidence {
                form: "10-K".into(),
                accession: "0000000001-26-000010".into(),
                filing_date: "2026-02-01".into(),
                report_date: None,
                primary_document: "annual.htm".into(),
                items: None,
                amended_annual: false,
                non_reliance: false,
            },
            FilingEvidence {
                form: "10-K/A".into(),
                accession: "0000000001-26-000020".into(),
                filing_date: "2026-02-01".into(),
                report_date: None,
                primary_document: "amended.htm".into(),
                items: None,
                amended_annual: true,
                non_reliance: false,
            },
        ];
        assert_eq!(
            annual_doc_for_source(
                "https://www.sec.gov/Archives/edgar/data/1/000000000126000020/amended.htm",
                &filings
            ),
            Some("0000000001-26-000020/amended.htm".into())
        );
    }
}

pub(super) fn ingest(root: &Path, store: &Store, id: &str, path: &Path) -> Result<()> {
    let mut a = Archive::open(root)?;
    let saved = get_run(&a, id)?;
    let reg = QuestionRegistry::from_frozen_toml(&saved.inputs.registry)?;
    let answer: AnswerFile = serde_json::from_str(&text_file(path, 2 * 1024 * 1024)?)?;
    model::validate_hash(&answer.pack_hash)?;
    let lookup = format!("{}/{}", saved.inputs.snapshot, answer.pack_hash);
    let reference = a
        .current(ArtifactKind::Pack, &lookup)?
        .ok_or_else(|| Error::NotFound("pack not registered for this snapshot".into()))?;
    let r: RegisteredPack = serde_json::from_slice(&a.read(&reference)?)?;
    if r.pack.registry_hash != reg.canonical_hash()? || r.snapshot != saved.inputs.snapshot {
        return Err(Error::Integrity(
            "pack belongs to a different registry or snapshot".into(),
        ));
    }
    if !deep4_policy_matches_run(
        r.part,
        is_current_answer_engine(&saved.inputs.engine),
        r.pack
            .computed_facts
            .get("screening_policy_hash")
            .map(String::as_str),
        &model::sha256(saved.inputs.policy.as_bytes()),
    ) {
        return Err(Error::Invalid(
            "Filter 4 pack was created under a different policy; regenerate it for this run".into(),
        ));
    }
    if is_current_answer_engine(&saved.inputs.engine) && r.part == Part::Deep4 {
        let ticker = r
            .pack
            .computed_facts
            .get("security_ticker")
            .ok_or_else(|| {
                Error::Integrity("Filter 4 pack is missing its security identity".into())
            })?;
        let company = saved
            .result
            .companies
            .iter()
            .find(|company| company.ticker == *ticker)
            .ok_or_else(|| {
                Error::Integrity("Filter 4 pack security is absent from this run".into())
            })?;
        let current_owners = engine::owners(&a, &saved.inputs.owners)?;
        let snap = store.verify_manifest(&saved.inputs.snapshot)?;
        let iss = snap
            .issuers
            .iter()
            .find(|issuer| issuer.id == r.pack.subject_id);
        let current_proxy = iss.and_then(|issuer| captured_proxy(&snap, issuer));
        let current_light_hash = captured_light_answer_hash(
            &a,
            &saved,
            &r.pack.subject_id,
            iss.and_then(|issuer| issuer.filing_history_complete),
            current_proxy.as_ref(),
            &r.stamp,
            &company.metrics.flags,
            &current_owners,
            &reg,
        )?;
        let pack_light_hash = r
            .pack
            .computed_facts
            .get("light_answer_hash")
            .map(String::as_str);
        if !deep4_light_hash_matches(pack_light_hash, current_light_hash.as_deref(), r.audit) {
            return Err(Error::Invalid(
                "Filter 4 pack was created from a different light answer; regenerate it for this run".into(),
            ));
        }
    }
    if r.pack
        .source_refs
        .iter()
        .any(|source| source.kind == "proxy")
    {
        let snapshot = store.verify_manifest(&saved.inputs.snapshot)?;
        let proxy = snapshot
            .issuers
            .iter()
            .find(|issuer| issuer.id == r.pack.subject_id)
            .and_then(|issuer| captured_proxy(&snapshot, issuer));
        if !proxy_sources_match(&r.pack.source_refs, proxy.as_ref()) {
            return Err(Error::Invalid(
                "proxy source no longer matches the captured filing; regenerate the pack".into(),
            ));
        }
    }
    let verified = if is_current_answer_engine(&saved.inputs.engine) {
        research::verify_answers(&r.pack, &reg, answer.clone())?
    } else {
        research::verify_answers_legacy(&r.pack, &reg, answer.clone())?
    };
    if r.part == Part::Light && verified.certainty_tier.is_none() {
        return Err(Error::Invalid(
            "light card requires a certainty tier".into(),
        ));
    }
    if !answer.owner_notes.is_empty() || answer.run_note.is_some() {
        return Err(Error::Invalid(
            "enter human evidence via owner or run --cycle-note".into(),
        ));
    }
    for q in r.pack.questions.iter().filter(|q| q.source == "owner") {
        if let Some(ans) = verified.answers.iter().find(|ans| ans.question_id == q.id)
            && ans.assessment != Assessment::Unknown
        {
            let key = format!("owner:{}", q.id);
            if r.pack
                .computed_facts
                .get(&key)
                .is_none_or(|v| ans.quote != *v || ans.location != format!("computed:{key}"))
            {
                return Err(Error::Invalid(format!(
                    "{} requires the owner's recorded answer",
                    q.id
                )));
            }
        }
    }
    let key = answer_artifact_key(&r, is_current_answer_engine(&saved.inputs.engine))?;
    let saved_answer = Accepted {
        registered: reference,
        answer,
    };
    let receipt = a.put_and_select(
        ArtifactKind::Answer,
        &key,
        Some(&r.stamp),
        &serde_json::to_vec(&saved_answer)?,
    )?;
    emit(&format!(
        "Accepted {} version {} | {} validation notes\n",
        receipt.hash,
        receipt.version,
        verified.issues.len()
    ))?;
    for message in verified.issues.iter().take(12) {
        emit(&format!("  {message}\n"))?;
    }
    Ok(())
}

fn answer_context_marker(run_engine: &str) -> Option<&'static str> {
    if run_engine == ENGINE_VERSION {
        Some(ENGINE_VERSION)
    } else if run_engine == "0.2.4" {
        Some("0.2.4")
    } else if run_engine == "0.2.3" {
        Some("0.2.3")
    } else {
        None
    }
}

fn is_current_answer_engine(run_engine: &str) -> bool {
    answer_context_marker(run_engine).is_some()
}

fn answer_artifact_key(r: &RegisteredPack, current_engine: bool) -> Result<String> {
    let owner_hash = model::sha256(&serde_json::to_vec(&r.pack.owner_inputs)?);
    let part_key = if current_engine && r.part == Part::Deep4 {
        // Filter 4 is tied to one security's price, policy, and light answer.
        let ticker = r
            .pack
            .computed_facts
            .get("security_ticker")
            .ok_or_else(|| Error::Integrity("deep pack is missing its security identity".into()))?;
        let policy_hash = r
            .pack
            .computed_facts
            .get("screening_policy_hash")
            .ok_or_else(|| {
                Error::Integrity("Filter 4 pack is missing its policy binding".into())
            })?;
        let light_hash = r
            .pack
            .computed_facts
            .get("light_answer_hash")
            .map(String::as_str)
            .unwrap_or("no-light-answer");
        format!(
            "{}/{}/{}/{}/{ticker}/owners-{owner_hash}",
            r.part.key(),
            r.snapshot,
            policy_hash,
            light_hash
        )
    } else if current_engine && matches!(r.part, Part::Light | Part::Deep5) {
        let flag_hash = model::sha256(&serde_json::to_vec(&r.pack.raised_flags)?);
        format!("{}/flags-{flag_hash}/owners-{owner_hash}", r.part.key())
    } else if current_engine {
        format!("{}/owners-{owner_hash}", r.part.key())
    } else {
        r.part.key().to_owned()
    };
    Ok(format!(
        "{}/{}/{}/{}",
        r.pack.registry_hash,
        r.stamp,
        if r.audit { "audit" } else { "research" },
        part_key
    ))
}

#[allow(clippy::too_many_arguments)]
fn captured_light_answer_hash(
    archive: &Archive,
    saved: &Saved,
    subject_id: &str,
    filing_history_complete: Option<bool>,
    current_proxy: Option<&(&model::PayloadRef, String)>,
    current_stamp: &str,
    current_flags: &[String],
    current_owners: &BTreeMap<(String, String), String>,
    registry: &QuestionRegistry,
) -> Result<Option<String>> {
    let registry_hash = registry.canonical_hash()?;
    let current_flags: BTreeSet<&str> = current_flags.iter().map(String::as_str).collect();
    let mut compatible = Vec::new();
    for reference in &saved.inputs.answers {
        let accepted: Accepted = serde_json::from_slice(&archive.read(reference)?)?;
        let registered: RegisteredPack =
            serde_json::from_slice(&archive.read(&accepted.registered)?)?;
        let expected_owner_inputs: BTreeMap<String, String> = registered
            .pack
            .questions
            .iter()
            .filter(|question| question.source == "owner")
            .filter_map(|question| {
                current_owners
                    .get(&(subject_id.to_owned(), question.id.clone()))
                    .map(|value| (question.id.clone(), value.clone()))
            })
            .collect();
        let snapshot_reusable =
            registered.snapshot == saved.inputs.snapshot || filing_history_complete == Some(true);
        let proxy_matches = !registered
            .pack
            .source_refs
            .iter()
            .any(|source| source.kind == "proxy")
            || current_proxy.is_some_and(|(proxy_ref, _)| {
                registered
                    .pack
                    .source_refs
                    .iter()
                    .filter(|source| source.kind == "proxy")
                    .all(|source| source.hash == proxy_ref.hash)
            });
        if registered.part != Part::Light
            || registered.audit
            || registered.pack.subject_id != subject_id
            || !snapshot_reusable
            || !proxy_matches
            || registered.stamp != current_stamp
            || registered.pack.registry_hash != registry_hash
            || registered
                .pack
                .raised_flags
                .iter()
                .map(String::as_str)
                .collect::<BTreeSet<_>>()
                != current_flags
            || registered.pack.owner_inputs != expected_owner_inputs
        {
            continue;
        }
        let is_current = registered
            .pack
            .computed_facts
            .get("answer_context_version")
            .is_some_and(|version| version == ENGINE_VERSION || version == "0.2.4");
        // The verifier follows the frozen run's engine semantics. Pointer
        // format determines precedence only; an old flat pointer on a current
        // run still has to pass current validation before it can bind Deep4.
        let verified = if is_current_answer_engine(&saved.inputs.engine) {
            research::verify_answers(&registered.pack, registry, accepted.answer)
        } else {
            research::verify_answers_legacy(&registered.pack, registry, accepted.answer)
        };
        if verified.is_ok_and(|verified| verified.certainty_tier.is_some()) {
            compatible.push((is_current, reference.hash.clone()));
        }
    }
    Ok(prefer_current_light_hash(compatible))
}

fn prefer_current_light_hash(candidates: Vec<(bool, String)>) -> Option<String> {
    candidates
        .iter()
        .find(|(is_current, _)| *is_current)
        .or_else(|| candidates.first())
        .map(|(_, hash)| hash.clone())
}

fn deep4_policy_matches_run(
    part: Part,
    current_engine: bool,
    pack_policy_hash: Option<&str>,
    run_policy_hash: &str,
) -> bool {
    !current_engine || part != Part::Deep4 || pack_policy_hash == Some(run_policy_hash)
}

fn deep4_light_hash_matches(
    pack_light_hash: Option<&str>,
    run_light_hash: Option<&str>,
    audit: bool,
) -> bool {
    pack_light_hash == run_light_hash && (audit || run_light_hash.is_some())
}

pub(super) fn explain(a: &Archive, id: &str, ticker: &str, full: Option<&Path>) -> Result<()> {
    let saved = get_run(a, id)?;
    let c = saved
        .result
        .companies
        .iter()
        .find(|x| x.ticker == ticker)
        .ok_or_else(|| Error::NotFound(ticker.into()))?;
    let registry = QuestionRegistry::from_frozen_toml(&saved.inputs.registry)?;
    let mut research = Vec::new();
    for reference in &saved.inputs.answers {
        let accepted: Accepted = serde_json::from_slice(&a.read(reference)?)?;
        let r: RegisteredPack = serde_json::from_slice(&a.read(&accepted.registered)?)?;
        if r.pack.subject_id != c.issuer_id {
            continue;
        }
        if is_current_answer_engine(&saved.inputs.engine)
            && r.part == Part::Deep4
            && r.pack
                .computed_facts
                .get("security_ticker")
                .map(String::as_str)
                != Some(ticker)
        {
            continue;
        }
        let verification = if is_current_answer_engine(&saved.inputs.engine) {
            research::verify_answers(&r.pack, &registry, accepted.answer)?
        } else {
            research::verify_answers_legacy(&r.pack, &registry, accepted.answer)?
        };
        research.push(serde_json::json!({"part":r.part,"audit":r.audit,"version":reference,"pack":r.pack.hash,"verified":verification}));
    }
    let decision = a
        .current(ArtifactKind::Decision, &format!("{id}/{ticker}"))?
        .map(|r| a.read(&r))
        .transpose()?
        .map(|b| serde_json::from_slice::<serde_json::Value>(&b))
        .transpose()?;
    if let Some(path) = full {
        write_export(
            path,
            &serde_json::to_vec_pretty(
                &serde_json::json!({"company":c,"research":research,"owner_decision":decision,"run":id,"snapshot":saved.inputs.snapshot,"policy_hash":saved.result.policy_hash}),
            )?,
        )?;
    }
    let brief = decision::explain(&saved.result, ticker)?;
    emit(&format!(
        "{}\nResearch answer files: {}\nOwner decision: {}\n",
        brief.lines().take(77).collect::<Vec<_>>().join("\n"),
        research.len(),
        decision
            .as_ref()
            .and_then(|v| v.get("action"))
            .and_then(|v| v.as_str())
            .unwrap_or("pending")
    ))
}

pub(super) fn coverage(a: &Archive, id: &str) -> Result<()> {
    let saved = get_run(a, id)?;
    let mut counters = serde_json::to_value(&saved.result.coverage)?;
    let mut observed = 0_u64;
    let mut input_tokens = 0_u64;
    let mut output_tokens = 0_u64;
    for reference in &saved.inputs.answers {
        let rec: Accepted = serde_json::from_slice(&a.read(reference)?)?;
        let registered: RegisteredPack = serde_json::from_slice(&a.read(&rec.registered)?)?;
        if registered.part != Part::Light || registered.audit {
            continue;
        }
        if let (Some(input), Some(output)) = (
            rec.answer.session_input_tokens,
            rec.answer.session_output_tokens,
        ) {
            observed = observed.saturating_add(1);
            input_tokens = input_tokens
                .checked_add(input)
                .ok_or_else(|| Error::Limit("session input token total".into()))?;
            output_tokens = output_tokens
                .checked_add(output)
                .ok_or_else(|| Error::Limit("session output token total".into()))?;
        }
    }
    if let Some(obj) = counters.as_object_mut() {
        obj.insert("light_session_usage".into(),serde_json::json!({"cards_with_recorded_usage":observed,"input_tokens":input_tokens,"output_tokens":output_tokens}));
    }
    emit(&format!("{}\n", serde_json::to_string(&counters)?))
}
