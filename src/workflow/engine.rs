use super::*;
use rust_decimal::Decimal;
use screener::{
    decision::{self, Reconciliation, ResearchRecord, VerifiedFilter},
    numeric::{self, Metrics},
    research::{self, Assessment, CertaintyTier, Verdict},
    sources::{self, ReconciliationStatus},
};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn compute(
    store: &Store,
    archive: &Archive,
    snap: &Snapshot,
    frozen: &Frozen,
) -> Result<RunResult> {
    compute_with_semantics(store, archive, snap, frozen, false, false, true)
}

pub(super) fn compute_legacy(
    store: &Store,
    archive: &Archive,
    snap: &Snapshot,
    frozen: &Frozen,
) -> Result<RunResult> {
    compute_with_semantics(store, archive, snap, frozen, true, true, false)
}

pub(super) fn compute_previous(
    store: &Store,
    archive: &Archive,
    snap: &Snapshot,
    frozen: &Frozen,
) -> Result<RunResult> {
    compute_with_semantics(store, archive, snap, frozen, false, true, false)
}

pub(super) fn compute_0_2_2(
    store: &Store,
    archive: &Archive,
    snap: &Snapshot,
    frozen: &Frozen,
) -> Result<RunResult> {
    compute_with_semantics(store, archive, snap, frozen, false, false, false)
}

pub(super) fn compute_0_2_3(
    store: &Store,
    archive: &Archive,
    snap: &Snapshot,
    frozen: &Frozen,
) -> Result<RunResult> {
    // 0.2.3 had current answer/context semantics but the generic filing parser.
    compute_with_semantics(store, archive, snap, frozen, false, false, true)
}

fn compute_with_semantics(
    store: &Store,
    archive: &Archive,
    snap: &Snapshot,
    frozen: &Frozen,
    legacy: bool,
    legacy_numeric: bool,
    current_evidence: bool,
) -> Result<RunResult> {
    let policy: Policy = toml::from_str(&frozen.policy)?;
    policy.validate()?;
    let policy_hash = model::sha256(frozen.policy.as_bytes());
    let registry = QuestionRegistry::from_frozen_toml(&frozen.registry)?;
    let registry_hash = registry.canonical_hash()?;
    let cycle_complete = registry
        .questions
        .iter()
        .filter(|q| q.run_level && q.answer_required)
        .all(|q| frozen.cycle_answers.contains_key(&q.id));
    let index = SnapshotIndex::new(snap);
    let metrics = if legacy_numeric {
        numeric::screen_legacy(snap, &policy)?
    } else if current_evidence {
        numeric::screen_with_policy_hash(snap, &policy, &policy_hash)?
    } else {
        numeric::screen_0_2_2(snap, &policy)?
    };
    let mut cards = BTreeMap::new();
    let mut audits = BTreeMap::new();
    let mut stamps: BTreeMap<&str, String> = BTreeMap::new();
    let accepted = load_answers(archive, &frozen.answers)?;
    let owner_data = owners(archive, &frozen.owners)?;
    for item in &metrics {
        let iss = index.issuer(&item.ticker)?;
        if !stamps.contains_key(iss.id.as_str()) {
            stamps.insert(iss.id.as_str(), index.filing(snap, iss)?);
        }
        let Some(stamp) = stamps.get(iss.id.as_str()).map(String::as_str) else {
            return Err(Error::Integrity("filing stamp unavailable".into()));
        };
        let context = CardContext {
            stamp,
            snapshot_id: &frozen.snapshot,
            policy_hash: &policy_hash,
            registry_hash: &registry_hash,
            current_evidence,
            populate_owner_filters: current_evidence && frozen.engine == screener::ENGINE_VERSION,
            filing_history_complete: iss.filing_history_complete,
            registry: &registry,
            metrics: item,
            policy: &policy,
            owners: &owner_data,
            light_answer_hash: None,
            note: frozen.cycle_note.is_some(),
            check_proxy: !legacy,
            proxy: if legacy {
                None
            } else {
                cards::captured_proxy_with_index(&index, iss)
            },
            cycle_complete,
        };
        let mut context = context;
        let regular = aggregate(accepted.get(&(iss.id.clone(), false)), &mut context, false)?;
        let audit = aggregate(accepted.get(&(iss.id.clone(), true)), &mut context, true)?;
        cards.insert(item.ticker.clone(), regular);
        if audit.deep_complete {
            audits.insert(item.ticker.clone(), audit.filters);
        }
    }
    let preview = if legacy {
        decision::build_run_legacy(
            &frozen.snapshot,
            snap,
            &policy,
            &metrics,
            &cards,
            &BTreeMap::new(),
            frozen.cycle_note.clone(),
        )?
    } else if legacy_numeric {
        decision::build_run_previous(
            &frozen.snapshot,
            snap,
            &policy,
            &metrics,
            &cards,
            &BTreeMap::new(),
            frozen.cycle_note.clone(),
        )?
    } else if current_evidence {
        decision::build_run(
            &frozen.snapshot,
            snap,
            &policy,
            &metrics,
            &cards,
            &BTreeMap::new(),
            frozen.cycle_note.clone(),
        )?
    } else {
        decision::build_run_0_2_2(
            &frozen.snapshot,
            snap,
            &policy,
            &metrics,
            &cards,
            &BTreeMap::new(),
            frozen.cycle_note.clone(),
        )?
    };
    let mut reconciliations = BTreeMap::new();
    let mut by_issuer = BTreeMap::new();
    for c in &preview.companies {
        let inside = c.choices.iter().any(|x| {
            c.price
                .amount()
                .is_some_and(|price| price <= x.research_price)
        });
        if !inside
            || !cards.get(&c.ticker).is_some_and(|r| r.light_pass)
            || !c.metrics.complete
            || matches!(
                c.status,
                decision::Status::Rejected | decision::Status::Excluded
            )
        {
            continue;
        }
        if !by_issuer.contains_key(&c.issuer_id) {
            let iss = index.issuer(&c.ticker)?;
            by_issuer.insert(
                c.issuer_id.clone(),
                reconcile(store, snap, &index, iss, &policy, current_evidence)?,
            );
        }
        if let Some(check) = by_issuer.get(&c.issuer_id) {
            reconciliations.insert(c.ticker.clone(), check.clone());
        }
    }
    let mut run = if legacy {
        decision::build_run_legacy(
            &frozen.snapshot,
            snap,
            &policy,
            &metrics,
            &cards,
            &reconciliations,
            frozen.cycle_note.clone(),
        )?
    } else if legacy_numeric {
        decision::build_run_previous(
            &frozen.snapshot,
            snap,
            &policy,
            &metrics,
            &cards,
            &reconciliations,
            frozen.cycle_note.clone(),
        )?
    } else if current_evidence {
        decision::build_run(
            &frozen.snapshot,
            snap,
            &policy,
            &metrics,
            &cards,
            &reconciliations,
            frozen.cycle_note.clone(),
        )?
    } else {
        decision::build_run_0_2_2(
            &frozen.snapshot,
            snap,
            &policy,
            &metrics,
            &cards,
            &reconciliations,
            frozen.cycle_note.clone(),
        )?
    };
    run.policy_hash = policy_hash;
    if let Some(f4) = &frozen.filter4 {
        let prior = f4
            .prior
            .as_ref()
            .map(|reference| -> Result<screener::filter4::F4Run> {
                Ok(serde_json::from_slice(&archive.read(reference)?)?)
            })
            .transpose()?;
        let price_screen = screener::filter4::evaluate_weekly(
            snap,
            &frozen.snapshot,
            &policy,
            &run.policy_hash,
            &screener::filter4::OwnerInputs::default(),
            f4.context.as_ref(),
            prior.as_ref(),
        )?;
        decision::require_revised_filter4(&mut run, &price_screen, &policy)?;
    }
    for (ticker, filters) in audits {
        if run.audit.iter().any(|x| x.ticker == ticker) {
            decision::record_audit_disagreement(&mut run, &ticker, &filters)?;
        }
    }
    for entry in &frozen.extraction {
        let (issuer, part, reason): (String, Part, Option<String>) =
            serde_json::from_slice(&archive.read(entry)?)?;
        if let Some(detail) = reason {
            for c in run.companies.iter_mut().filter(|c| c.issuer_id == issuer) {
                c.reasons
                    .push(format!("{} filing extraction: {detail}", part.key()));
            }
        }
    }
    Ok(run)
}

fn reconcile(
    store: &Store,
    snap: &Snapshot,
    index: &SnapshotIndex<'_>,
    issuer: &Issuer,
    policy: &Policy,
    current_evidence: bool,
) -> Result<Reconciliation> {
    let payload = index.attachment(&Dataset::SecCompanyFacts, &issuer.id);
    let Some(payload) = payload else {
        return Ok(Reconciliation {
            passed: false,
            reasons: vec!["SEC companyfacts unavailable".into()],
        });
    };
    let bytes = store.payload_bytes(&payload.hash)?;
    let report = match if current_evidence {
        sources::reconcile_companyfacts(
            issuer,
            &bytes,
            &snap.as_of,
            policy.data.reconciliation_tolerance,
        )
    } else {
        sources::reconcile_companyfacts_legacy(
            issuer,
            &bytes,
            &snap.as_of,
            policy.data.reconciliation_tolerance,
        )
    } {
        Ok(report) => report,
        Err(e) => {
            return Ok(Reconciliation {
                passed: false,
                reasons: vec![e.to_string()],
            });
        }
    };
    let mut reasons = Vec::new();
    for finding in &report.findings {
        match &finding.status {
            ReconciliationStatus::Checked { .. } => {}
            ReconciliationStatus::Mismatch { feed, filing, .. } => reasons.push(format!(
                "SEC reconciliation {} mismatch: feed {feed}, SEC {filing}",
                finding.field
            )),
            ReconciliationStatus::Missing { reason } => {
                reasons.push(format!("SEC reconciliation {}: {reason}", finding.field))
            }
        }
    }
    if report.findings.len() != 6 {
        reasons.push("six SEC reconciliation fields required".into());
    }
    Ok(Reconciliation {
        passed: reasons.is_empty(),
        reasons,
    })
}

pub(super) fn owners(
    archive: &Archive,
    refs: &[ArtifactRef],
) -> Result<BTreeMap<(String, String), String>> {
    let mut map = BTreeMap::new();
    for r in refs {
        let val: OwnerEntry = serde_json::from_slice(&archive.read(r)?)?;
        map.insert((val.issuer, val.question), val.answer);
    }
    Ok(map)
}

struct Resolved {
    registered: RegisteredPack,
    answer: AnswerFile,
    hash: String,
}
type ByIssuer = BTreeMap<(String, bool), Vec<Resolved>>;
fn load_answers(archive: &Archive, refs: &[ArtifactRef]) -> Result<ByIssuer> {
    let mut map = ByIssuer::new();
    for r in refs {
        let saved: Accepted = serde_json::from_slice(&archive.read(r)?)?;
        let registered: RegisteredPack = serde_json::from_slice(&archive.read(&saved.registered)?)?;
        map.entry((registered.pack.subject_id.clone(), registered.audit))
            .or_default()
            .push(Resolved {
                registered,
                answer: saved.answer,
                hash: r.hash.clone(),
            });
    }
    Ok(map)
}

struct CardContext<'a> {
    stamp: &'a str,
    snapshot_id: &'a str,
    policy_hash: &'a str,
    registry_hash: &'a str,
    current_evidence: bool,
    populate_owner_filters: bool,
    filing_history_complete: Option<bool>,
    registry: &'a QuestionRegistry,
    metrics: &'a Metrics,
    policy: &'a Policy,
    owners: &'a BTreeMap<(String, String), String>,
    light_answer_hash: Option<String>,
    note: bool,
    cycle_complete: bool,
    check_proxy: bool,
    proxy: Option<(&'a model::PayloadRef, String)>,
}
fn aggregate(
    group: Option<&Vec<Resolved>>,
    ctx: &mut CardContext<'_>,
    audit_group: bool,
) -> Result<ResearchRecord> {
    let mut parts = BTreeSet::new();
    let mut verdicts = BTreeMap::new();
    let mut hashes = Vec::new();
    let mut answers_log = BTreeMap::new();
    let mut tier = None;
    let mut light_pass = false;
    let mut verified_rows = Vec::new();
    for row in group.into_iter().flatten() {
        let p = &row.registered.pack;
        if row.registered.stamp != ctx.stamp || p.registry_hash != ctx.registry_hash {
            continue;
        }
        if !can_reuse_pack(
            &row.registered.snapshot,
            ctx.snapshot_id,
            ctx.filing_history_complete,
        ) {
            continue;
        }
        // Filter 4 uses security-specific price and valuation facts. Other
        // deep groups remain issuer-level when filing, owner, proxy, and flag
        // inputs still match. Archived replay keeps the historical contract.
        if row.registered.part == Part::Deep4
            && !deep4_pack_is_current(
                &row.registered.snapshot,
                ctx.snapshot_id,
                p.computed_facts
                    .get("screening_policy_hash")
                    .map(String::as_str),
                ctx.policy_hash,
                p.computed_facts.get("security_ticker").map(String::as_str),
                &ctx.metrics.ticker,
                ctx.current_evidence,
            )
        {
            continue;
        }
        if ctx.check_proxy && !cards::proxy_sources_match(&p.source_refs, ctx.proxy.as_ref()) {
            continue;
        }
        if research::carries_flags(&p.stage, &p.scope_filters) {
            let current_flags: BTreeSet<&str> =
                ctx.metrics.flags.iter().map(String::as_str).collect();
            let pack_flags: BTreeSet<&str> = p.raised_flags.iter().map(String::as_str).collect();
            let flags_match = if ctx.current_evidence {
                current_flags == pack_flags
            } else {
                current_flags.is_subset(&pack_flags)
            };
            if !flags_match {
                continue;
            }
        }
        let changed_owner = p.questions.iter().filter(|q| q.source == "owner").any(|q| {
            let key = (p.subject_id.clone(), q.id.clone());
            p.computed_facts.get(&format!("owner:{}", q.id)) != ctx.owners.get(&key)
        });
        if changed_owner {
            continue;
        }
        let verified = if ctx.current_evidence {
            match research::verify_answers(p, ctx.registry, row.answer.clone()) {
                Ok(verified) => verified,
                // Current validation can invalidate previously accepted
                // artifacts. Withhold them and requeue research instead of
                // failing the entire current run.
                Err(_) => continue,
            }
        } else {
            research::verify_answers_legacy(p, ctx.registry, row.answer.clone())?
        };
        verified_rows.push((row, verified));
    }
    // Frozen .2.3 answer lists can contain both old flat pointers and the
    // new context-scoped pointers. Prefer a verified current-context artifact
    // per part, falling back to flat artifacts only when no current one exists.
    let verified_rows = prefer_current_context(
        verified_rows
            .into_iter()
            .map(|(row, verified)| {
                let part = row.registered.part;
                let is_current = is_current_answer_context(&row.registered.pack);
                (part, is_current, (row, verified))
            })
            .collect(),
        ctx.current_evidence,
    );
    if let Some(hash) = verified_rows
        .iter()
        .find(|(row, _)| row.registered.part == Part::Light)
        .map(|(row, _)| row.hash.clone())
    {
        ctx.light_answer_hash = Some(hash);
    }
    let verified_rows: Vec<_> = verified_rows
        .into_iter()
        .filter(|(row, _)| {
            row.registered.part != Part::Deep4
                || deep4_light_context_matches(
                    row.registered
                        .pack
                        .computed_facts
                        .get("light_answer_hash")
                        .map(String::as_str),
                    ctx.light_answer_hash.as_deref(),
                    audit_group,
                    !ctx.current_evidence,
                )
        })
        .collect();
    for (row, verified) in verified_rows {
        for a in &verified.answers {
            answers_log.insert((row.registered.part, a.question_id.clone()), a.clone());
        }
        let part = row.registered.part;
        parts.insert(part);
        hashes.push(&row.hash);
        let mut all_pass = true;
        for v in &verified.filters {
            let ids: BTreeSet<_> = ctx
                .registry
                .questions
                .iter()
                .filter(|q| q.filter == v.filter)
                .map(|q| q.id.as_str())
                .collect();
            let answers: Vec<_> = verified
                .answers
                .iter()
                .filter(|a| ids.contains(a.question_id.as_str()))
                .collect();
            let num_unknown = answers
                .iter()
                .filter(|a| a.assessment == Assessment::Unknown)
                .count();
            let allowed = Decimal::from(answers.len())
                .checked_mul(ctx.policy.research.unknown_share)
                .ok_or_else(|| Error::Limit("unknown ratio arithmetic".into()))?;
            let verdict = if v.verdict == Verdict::Pass && Decimal::from(num_unknown) > allowed {
                Verdict::Unknown
            } else {
                v.verdict.clone()
            };
            all_pass &= verdict == Verdict::Pass;
            let existing = verdicts.entry(v.filter).or_insert(Verdict::Pass);
            if verdict == Verdict::Fail
                || (*existing == Verdict::Pass && verdict == Verdict::Unknown)
            {
                *existing = verdict;
            }
        }
        if part == Part::Light {
            tier = verified.certainty_tier.map(|t| {
                match t {
                    CertaintyTier::A => "A",
                    CertaintyTier::B => "B",
                    CertaintyTier::C => "C",
                }
                .to_owned()
            });
            light_pass = all_pass && tier.is_some();
        }
    }
    let owner_filters = if ctx.populate_owner_filters {
        verdicts
            .get(&7)
            .map(|base_verdict| {
                let missing_or_unknown = ctx
                    .registry
                    .questions
                    .iter()
                    .filter(|q| {
                        q.filter == 7 && q.answer_required && q.source == "owner" && !q.run_level
                    })
                    .any(|q| {
                        let owner_absent = ctx
                            .owners
                            .get(&(ctx.metrics.issuer_id.clone(), q.id.clone()))
                            .is_none_or(|val| val.trim().is_empty());
                        let answer_unknown = answers_log
                            .iter()
                            .filter(|((_, qid), _)| qid == &q.id)
                            .any(|(_, ans)| ans.assessment == Assessment::Unknown);
                        owner_absent || answer_unknown
                    });
                let verdict = if *base_verdict == Verdict::Pass && missing_or_unknown {
                    Verdict::Unknown
                } else {
                    base_verdict.clone()
                };
                VerifiedFilter {
                    filter: 7,
                    verified_fail: verdict == Verdict::Fail,
                    verdict,
                }
            })
            .into_iter()
            .collect()
    } else {
        Vec::new()
    };
    let filters = verdicts
        .into_iter()
        .map(|(filter, verdict)| VerifiedFilter {
            filter,
            verified_fail: verdict == Verdict::Fail,
            verdict,
        })
        .collect();
    let deep_complete = [
        Part::Deep12,
        Part::Deep3,
        Part::Deep4,
        Part::Deep5,
        Part::Deep7,
    ]
    .iter()
    .all(|p| parts.contains(p));
    Ok(ResearchRecord {
        filing_hash: ctx.stamp.into(),
        light_complete: parts.contains(&Part::Light),
        light_fresh: parts.contains(&Part::Light),
        light_pass,
        certainty_tier: tier,
        filters,
        deep_complete,
        deep_fresh: parts.iter().any(|p| *p != Part::Light),
        answers: answers_log.into_values().collect(),
        run_level_complete: ctx.cycle_complete,
        owner_filters,
        run_note_present: ctx.note,
        answer_fingerprint: model::sha256(&serde_json::to_vec(&hashes)?),
    })
}

fn is_current_answer_context(pack: &research::EvidencePack) -> bool {
    pack.computed_facts
        .get("answer_context_version")
        .is_some_and(|version| version == screener::ENGINE_VERSION || version == "0.2.4")
}

fn prefer_current_context<T>(rows: Vec<(Part, bool, T)>, current_evidence: bool) -> Vec<T> {
    let current_parts: BTreeSet<Part> = if current_evidence {
        rows.iter()
            .filter(|(_, is_current, _)| *is_current)
            .map(|(part, _, _)| *part)
            .collect()
    } else {
        BTreeSet::new()
    };
    rows.into_iter()
        .filter(|(part, is_current, _)| {
            !current_evidence || !current_parts.contains(part) || *is_current
        })
        .map(|(_, _, value)| value)
        .collect()
}

fn can_reuse_pack(
    pack_snapshot: &str,
    current_snapshot: &str,
    history_complete: Option<bool>,
) -> bool {
    pack_snapshot == current_snapshot || history_complete == Some(true)
}

fn deep4_pack_is_current(
    pack_snapshot: &str,
    current_snapshot: &str,
    pack_policy_hash: Option<&str>,
    current_policy_hash: &str,
    pack_security_ticker: Option<&str>,
    current_security_ticker: &str,
    current_evidence: bool,
) -> bool {
    !current_evidence
        || (pack_snapshot == current_snapshot
            && pack_policy_hash == Some(current_policy_hash)
            && pack_security_ticker == Some(current_security_ticker))
}

fn deep4_light_context_matches(
    pack_light_answer_hash: Option<&str>,
    current_light_answer_hash: Option<&str>,
    audit_group: bool,
    legacy_evidence: bool,
) -> bool {
    legacy_evidence
        || (pack_light_answer_hash == current_light_answer_hash
            && (audit_group || current_light_answer_hash.is_some()))
}

#[cfg(test)]
mod freshness_tests {
    use super::{
        can_reuse_pack, deep4_light_context_matches, deep4_pack_is_current, prefer_current_context,
    };
    use crate::Part;

    #[test]
    fn current_context_answer_supersedes_flat_answer_with_fallback() {
        let rows = vec![
            (Part::Light, false, "old fail"),
            (Part::Light, true, "current pass"),
            (Part::Deep12, false, "old deep"),
        ];
        assert_eq!(
            prefer_current_context(rows, true),
            vec!["current pass", "old deep"]
        );
        assert_eq!(
            prefer_current_context(vec![(Part::Light, false, "legacy")], true),
            vec!["legacy"]
        );
        assert_eq!(
            prefer_current_context(vec![(Part::Light, true, "current")], false),
            vec!["current"]
        );
    }

    #[test]
    fn incomplete_filing_history_allows_only_current_snapshot_answers() {
        assert!(can_reuse_pack("snap-a", "snap-a", None));
        assert!(!can_reuse_pack("snap-a", "snap-b", None));
        assert!(!can_reuse_pack("snap-a", "snap-b", Some(false)));
        assert!(can_reuse_pack("snap-a", "snap-b", Some(true)));
    }

    #[test]
    fn current_deep_answers_require_same_snapshot_and_policy() {
        assert!(deep4_pack_is_current(
            "snap-a",
            "snap-a",
            Some("p1"),
            "p1",
            Some("AAA"),
            "AAA",
            true
        ));
        assert!(!deep4_pack_is_current(
            "snap-a",
            "snap-b",
            Some("p1"),
            "p1",
            Some("AAA"),
            "AAA",
            true
        ));
        assert!(!deep4_pack_is_current(
            "snap-a",
            "snap-a",
            Some("p1"),
            "p2",
            Some("AAA"),
            "AAA",
            true
        ));
        assert!(!deep4_pack_is_current(
            "snap-a",
            "snap-a",
            Some("p1"),
            "p1",
            Some("AAA"),
            "BBB",
            true
        ));
        assert!(!deep4_pack_is_current(
            "snap-a",
            "snap-a",
            None,
            "p1",
            Some("AAA"),
            "AAA",
            true
        ));
        // Archived 0.2.0–0.2.2 runs keep their original reuse contract.
        assert!(deep4_pack_is_current(
            "snap-a", "snap-b", None, "p2", None, "BBB", false
        ));
        assert!(!deep4_light_context_matches(
            Some("light-a"),
            Some("light-b"),
            false,
            false
        ));
        assert!(deep4_light_context_matches(
            Some("light-a"),
            Some("light-a"),
            false,
            false
        ));
        assert!(!deep4_light_context_matches(None, None, false, false));
        assert!(deep4_light_context_matches(None, None, true, false));
    }
}
