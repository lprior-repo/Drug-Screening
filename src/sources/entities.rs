use std::collections::BTreeMap;

use crate::error::{Error, Result};
use crate::model::{
    Dataset, Issuer, MAX_ISSUERS, MAX_SECURITIES, Observation, Provenance, Security,
};

use super::collect::Collector;
use super::fmp::{self, Member, Profile};
use super::fmp_request;
use super::parallel;
use super::parse::add_gap;
use super::sec;
use super::transport::{Provider, Request, Service};

pub(super) struct IssuerWork {
    pub issuer: Issuer,
    pub representative: String,
    classes: usize,
}

impl IssuerWork {
    /// Wraps an already-resolved issuer (e.g. from full-US discovery) so the
    /// free-mode SEC enrichment path can populate its filings and annuals.
    pub(super) fn new(issuer: Issuer, representative: String) -> Self {
        Self {
            issuer,
            representative,
            classes: 1,
        }
    }
}

pub(super) struct SecurityWork {
    pub security: Security,
    pub currency: Option<String>,
}

impl SecurityWork {
    pub(super) fn new(security: Security) -> Self {
        Self {
            security,
            currency: None,
        }
    }
}

pub(super) struct Entities {
    pub issuers: BTreeMap<String, IssuerWork>,
    pub securities: Vec<SecurityWork>,
}

pub(super) fn resolve_missing_ciks(
    members: &mut [Member],
    provider: &mut Provider,
    collector: &mut Collector,
) -> Result<()> {
    if !members.iter().any(|member| member.cik.is_none())
        || (provider.synthetic() && !provider.fixture_has(&Dataset::SecTickerMap))
    {
        return Ok(());
    }
    let request = Request {
        dataset: Dataset::SecTickerMap,
        subject: None,
        service: Service::Sec,
        endpoint: "files/company_tickers.json".into(),
        query: Vec::new(),
    };
    let Some(index) = collector.fetch(provider, &request)? else {
        return Ok(());
    };
    let (map, reference) = {
        let payload = collector.payload(index)?;
        match sec::ticker_map(payload) {
            Ok(map) => (map, payload.reference.clone()),
            Err(error) => {
                collector.parse_gap(&request, &error)?;
                return Ok(());
            }
        }
    };
    for member in members {
        match sec::resolve_ticker(&map, &member.ticker) {
            sec::TickerResolution::Found {
                cik,
                source_symbol,
                source_index,
            } => {
                if member.cik.as_ref().is_some_and(|known| known != &cik) {
                    member.cik = None;
                    member.cik_provenance = None;
                    member.cik_conflict = true;
                    continue;
                }
                member.cik = Some(cik);
                member.cik_provenance = Some(Provenance {
                    payload_hash: reference.hash.clone(),
                    source: reference.source.clone(),
                    location: format!("/{source_index}/cik_str"),
                    fiscal_period: None,
                    unit: "SEC CIK".into(),
                    retrieved_at: reference.retrieved_at.clone(),
                    transformations: if source_symbol == member.ticker {
                        vec!["exact SEC ticker match".into()]
                    } else {
                        vec![format!(
                            "SEC class punctuation match: {} to {source_symbol}",
                            member.ticker
                        )]
                    },
                });
            }
            sec::TickerResolution::Ambiguous => {
                if member.cik.is_some() {
                    member.cik = None;
                    member.cik_provenance = None;
                    member.cik_conflict = true;
                } else {
                    add_gap(
                        &mut collector.gaps,
                        Some(&member.ticker),
                        Dataset::SecTickerMap,
                        "sec_ticker_ambiguous",
                        "SEC ticker map contains multiple possible class or CIK matches; issuer identity remains unresolved",
                    )?;
                }
            }
            sec::TickerResolution::Missing => {}
        }
    }
    Ok(())
}

pub(super) fn collect(
    members: Vec<Member>,
    provider: &mut Provider,
    collector: &mut Collector,
) -> Result<Entities> {
    const WORKERS: usize = 8;
    const MAX_ATTEMPTS: u32 = 3;
    if members.len() > MAX_SECURITIES {
        return Err(Error::Limit("security member count".into()));
    }
    let fetched = parallel::collect(
        provider,
        collector,
        WORKERS,
        MAX_ATTEMPTS,
        members.into_iter(),
        |member, provider, collector| {
            let profile = collect_profile(&member.ticker, provider, collector)?;
            Ok((member, profile))
        },
    )?;
    let mut entities = Entities {
        issuers: BTreeMap::new(),
        securities: Vec::new(),
    };
    entities
        .securities
        .try_reserve(fetched.len())
        .map_err(|_| Error::Limit("security allocation".into()))?;
    for (member, profile) in fetched {
        let issuer = identify(&member, profile.as_ref(), collector)?;
        let issuer_id = issuer.id.clone();
        let currency = profile
            .as_ref()
            .and_then(|profile| profile.currency.clone());
        let exchange = profile
            .as_ref()
            .and_then(|profile| profile.exchange.clone());
        insert_issuer(&mut entities, issuer, &member.ticker, collector)?;
        if currency.is_none() {
            add_gap(
                &mut collector.gaps,
                Some(&member.ticker),
                Dataset::Prices,
                "price_currency_unavailable",
                "profile quote currency absent; no currency conversion or currency identity assumed",
            )?;
        }
        entities.securities.push(SecurityWork {
            security: Security {
                ticker: member.ticker, issuer_id, exchange,
                price: Observation::Missing { reason: "closing price not received".into() }, price_date: None, splits: Vec::new(),
                split_history_coverage: None,
                share_basis: Some("FMP non-split-adjusted endpoint adjClose; annual diluted shares as reported; no split adjustment or class allocation applied".into()),
                share_basis_override: None,
                price_history: None,
            }, currency,
        });
    }
    for work in entities.issuers.values() {
        if work.classes > 1 {
            add_gap(
                &mut collector.gaps,
                Some(&work.issuer.id),
                Dataset::Profile,
                "share_class_allocation_unverified",
                "multiple listed classes share issuer statements; economic rights and issuer equity-to-class allocation require later reconciliation",
            )?;
        }
    }
    Ok(entities)
}

/// Materialize securities from the dated sponsor roster without requesting a
/// profile feed. The SEC ticker map is the only route to an issuer CIK; sponsor
/// names are retained as labels, never used to join issuer records.
pub(super) fn collect_free(members: Vec<Member>, collector: &mut Collector) -> Result<Entities> {
    if members.len() > MAX_SECURITIES {
        return Err(Error::Limit("security member count".into()));
    }
    let mut entities = Entities {
        issuers: BTreeMap::new(),
        securities: Vec::new(),
    };
    entities
        .securities
        .try_reserve(members.len())
        .map_err(|_| Error::Limit("security allocation".into()))?;
    for member in members {
        let id = member.cik.as_ref().map_or_else(
            || format!("provisional:{}", member.ticker),
            |cik| format!("cik:{cik}"),
        );
        if member.cik.is_none() {
            add_gap(
                &mut collector.gaps,
                Some(&id),
                Dataset::Profile,
                "provisional_issuer_identity",
                "no unique SEC ticker-map CIK; roster name is not used to infer an issuer identity",
            )?;
        }
        let work = entities
            .issuers
            .entry(id.clone())
            .or_insert_with(|| IssuerWork {
                issuer: Issuer {
                    id: id.clone(),
                    cik: member.cik.clone(),
                    cik_provenance: member.cik_provenance.clone(),
                    name: member.name.clone(),
                    sector: None,
                    industry: None,
                    annuals: Vec::new(),
                    sec_annuals: Vec::new(),
                    filings: Vec::new(),
                    filing_history_complete: None,
                },
                representative: member.ticker.clone(),
                classes: 0,
            });
        work.classes = work.classes.saturating_add(1);
        if work.issuer.sector.is_none() || work.issuer.industry.is_none() {
            add_gap(
                &mut collector.gaps,
                Some(&id),
                Dataset::Profile,
                "sector_classification_unavailable",
                "free SEC acquisition does not infer sector or industry classification",
            )?;
        }
        let ticker = member.ticker;
        entities.securities.push(SecurityWork {
            security: Security {
                ticker,
                issuer_id: id,
                exchange: None,
                price: Observation::Missing {
                    reason: "free acquisition has no supported closing-price source".into(),
                },
                price_date: None,
                splits: Vec::new(),
                split_history_coverage: None,
                share_basis: Some(
                    "free SEC mode: split history and class-specific price basis unavailable"
                        .into(),
                ),
                share_basis_override: None,
                price_history: None,
            },
            currency: None,
        });
    }
    for work in entities.issuers.values() {
        if work.classes > 1 {
            add_gap(
                &mut collector.gaps,
                Some(&work.issuer.id),
                Dataset::Profile,
                "share_class_allocation_unverified",
                "SEC issuer facts are shared by multiple roster share classes; rights and class allocation remain unverified",
            )?;
        }
    }
    Ok(entities)
}

fn collect_profile(
    ticker: &str,
    provider: &mut Provider,
    collector: &mut Collector,
) -> Result<Option<Profile>> {
    let request = fmp_request(Dataset::Profile, ticker, "profile");
    match collector.fetch(provider, &request)? {
        Some(index) => match fmp::profile(collector.payload(index)?, ticker) {
            Ok(profile) => Ok(Some(profile)),
            Err(error) => {
                collector.parse_gap(&request, &error)?;
                Ok(None)
            }
        },
        None => Ok(None),
    }
}

fn identify(
    member: &Member,
    profile: Option<&Profile>,
    collector: &mut Collector,
) -> Result<Issuer> {
    let profile_cik = profile.and_then(|profile| profile.cik.clone());
    let cik = if member.cik_conflict {
        add_gap(
            &mut collector.gaps,
            Some(&member.ticker),
            Dataset::Profile,
            "issuer_identity_conflict",
            "constituent and official SEC ticker map CIKs disagree; issuer identity remains unresolved",
        )?;
        None
    } else {
        match (&member.cik, profile_cik) {
            (Some(member_cik), Some(profile_cik)) if member_cik != &profile_cik => {
                add_gap(
                    &mut collector.gaps,
                    Some(&member.ticker),
                    Dataset::Profile,
                    "issuer_identity_conflict",
                    "constituents and profile CIK disagree; security receives a provisional identity",
                )?;
                None
            }
            (Some(cik), _) => Some(cik.clone()),
            (None, profile_cik) => profile_cik,
        }
    };
    let cik_provenance = if cik.as_ref() == member.cik.as_ref() {
        member.cik_provenance.clone()
    } else {
        None
    };
    let id = cik.as_ref().map_or_else(
        || format!("provisional:{}", member.ticker),
        |cik| format!("cik:{cik}"),
    );
    if cik.is_none() {
        add_gap(
            &mut collector.gaps,
            Some(&id),
            Dataset::Profile,
            "provisional_issuer_identity",
            "CIK absent, invalid or conflicting; issuer identity is provisional and never grouped by company name",
        )?;
    }
    let sector = profile
        .and_then(|profile| profile.sector.clone())
        .or_else(|| member.sector.clone());
    let industry = profile.and_then(|profile| profile.industry.clone());
    if sector.is_none() || industry.is_none() {
        add_gap(
            &mut collector.gaps,
            Some(&id),
            Dataset::Profile,
            "missing_classification",
            "sector or provider industry absent; no inferred sector group",
        )?;
    }
    let name = profile.map_or_else(|| member.name.clone(), |profile| profile.name.clone());
    Ok(Issuer {
        id,
        cik,
        cik_provenance,
        name,
        sector,
        industry,
        annuals: Vec::new(),
        sec_annuals: Vec::new(),
        filings: Vec::new(),
        filing_history_complete: None,
    })
}

fn insert_issuer(
    entities: &mut Entities,
    issuer: Issuer,
    ticker: &str,
    collector: &mut Collector,
) -> Result<()> {
    if let Some(existing) = entities.issuers.get_mut(&issuer.id) {
        existing.classes = existing
            .classes
            .checked_add(1)
            .ok_or_else(|| Error::Limit("share class count".into()))?;
        if existing.issuer.sector != issuer.sector || existing.issuer.industry != issuer.industry {
            add_gap(
                &mut collector.gaps,
                Some(&issuer.id),
                Dataset::Profile,
                "issuer_profile_conflict",
                "share-class profiles disagree on sector or industry; first ticker's issuer classification retained with conflict",
            )?;
        }
        return Ok(());
    }
    if entities.issuers.len() >= MAX_ISSUERS {
        return Err(Error::Limit("issuer count".into()));
    }
    let key = issuer.id.clone();
    if entities
        .issuers
        .insert(
            key,
            IssuerWork {
                issuer,
                representative: ticker.into(),
                classes: 1,
            },
        )
        .is_some()
    {
        return Err(Error::Integrity("issuer insertion conflict".into()));
    }
    Ok(())
}
