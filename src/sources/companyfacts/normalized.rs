//! Source-backed accounting bridges for exact SEC filing contexts.
use std::cell::OnceCell;
use std::collections::BTreeMap;

use rust_decimal::Decimal;
use serde_json::{Map, Value};

use super::{
    Combine, FactValue, FieldFailure, FieldSpec, FieldValue, FilingChoice, PeriodKind, UnitKind,
};

use super::documents::{Statement, StatementFact};

#[path = "payout.rs"]
mod payout;

type Amount = Result<FieldValue, FieldFailure>;

pub(super) struct Scope<'a> {
    pub(super) gaap: &'a Map<String, Value>,
    pub(super) filing: &'a FilingChoice,
    pub(super) end: &'a str,
    pub(super) currency: Option<&'a str>,
    pub(super) as_of: &'a str,
    pub(super) documents: Option<&'a BTreeMap<String, super::documents::FilingDocument<'a>>>,
    debt_cache: OnceCell<Amount>,
    net_income_cache: OnceCell<Amount>,
    eps_cache: OnceCell<Amount>,
    consolidated_cash_cache: OnceCell<Amount>,
}

impl<'a> Scope<'a> {
    pub(super) fn new(
        gaap: &'a Map<String, Value>,
        filing: &'a FilingChoice,
        end: &'a str,
        currency: Option<&'a str>,
        as_of: &'a str,
        documents: Option<&'a BTreeMap<String, super::documents::FilingDocument<'a>>>,
    ) -> Self {
        Self {
            gaap,
            filing,
            end,
            currency,
            as_of,
            documents,
            debt_cache: OnceCell::new(),
            net_income_cache: OnceCell::new(),
            eps_cache: OnceCell::new(),
            consolidated_cash_cache: OnceCell::new(),
        }
    }

    fn with_filing(
        &self,
        filing: &'a FilingChoice,
        documents: Option<&'a BTreeMap<String, super::documents::FilingDocument<'a>>>,
    ) -> Self {
        Self::new(
            self.gaap,
            filing,
            self.end,
            self.currency,
            self.as_of,
            documents,
        )
    }

    fn with_filing_and_end(&self, filing: &'a FilingChoice, end: &'a str) -> Self {
        Self::new(
            self.gaap,
            filing,
            end,
            self.currency,
            self.as_of,
            self.documents,
        )
    }

    pub(super) fn map(&self, spec: &FieldSpec) -> Amount {
        match spec.name {
            "revenue" => self.revenue(),
            "depreciationAndAmortization" => self.depreciation(spec),
            "capitalExpenditure" => self.capex(),
            "dividendPayments" => payout::dividends(self, spec),
            "shareRepurchasePayments" => payout::buybacks(self),
            "shareIssuanceProceeds" => payout::issuance(self),
            "continuingCapitalExpenditure" => self.continuing_capex(),
            "totalDebt" => self.debt(),
            "capitalLeaseObligations" => self.capital_leases(spec),
            "financeLeasesOutsideDebt" => self.outside_debt_leases(),
            "preferredStock" => self.preferred(spec),
            "netIncome" => self.net_income(spec),
            "operatingCashFlow" => self.consolidated_cash(),
            "continuingOperatingCashFlow" => self.continuing_cash(),
            "continuingNetIncome" => self.continuing_net_income(),
            "earningsPerShareDiluted" => self.eps(),
            "weightedAverageShsOutDil" => self.diluted_shares(spec),
            _ => self.exact(spec),
        }
    }

    fn exact(&self, spec: &FieldSpec) -> Amount {
        super::map_field(
            self.gaap,
            spec,
            self.filing,
            self.end,
            self.currency,
            self.as_of,
        )
    }

    fn currency_tags(&self, concepts: &[&str], period: PeriodKind) -> Amount {
        self.exact(&FieldSpec {
            name: "sourceComponents",
            concepts,
            unit: UnitKind::Currency,
            period,
            combine: Combine::AgreeingAliases,
            unsupported: None,
        })
    }

    fn depreciation(&self, spec: &FieldSpec) -> Amount {
        self.exact(spec).or_else(|error| {
            if !matches!(error, FieldFailure::Missing) {
                return Err(error);
            }
            let amount = self.currency_tags(&["DepreciationAndAmortization"], PeriodKind::Duration)?;
            let (hash, row) = self.cash_statement_row(
                &amount,
                &["depreciation and amortization ", "total depreciation and amortization "],
                Statement::Operating,
            ).ok_or(FieldFailure::Missing)?;
            Ok(annotate_owned(amount, format!(
                "consolidated operating cash flow identifies the exact annual depreciation and amortization amount; filing payload {hash} inline fact {}", row.element_id
            )))
        })
    }

    fn revenue(&self) -> Amount {
        let net_sales = self.currency_tags(&["SalesRevenueNet"], PeriodKind::Duration);
        let revenues = self.currency_tags(&["Revenues", "Revenue"], PeriodKind::Duration);
        let contracts = self.currency_tags(
            &["RevenueFromContractWithCustomerExcludingAssessedTax"],
            PeriodKind::Duration,
        );
        match (net_sales, revenues, contracts) {
            (Ok(sales), Err(FieldFailure::Missing), Err(FieldFailure::Missing)) => Ok(sales),
            (Ok(sales), Err(FieldFailure::Missing), Ok(contract))
                if sales.amount == contract.amount && same_start(&sales, &contract) =>
            {
                Ok(evidence(
                    sales,
                    contract,
                    "reported net sales agree exactly with recognized customer-contract revenue",
                ))
            }
            (_, Ok(total), Err(FieldFailure::Missing)) => Ok(total),
            (Err(FieldFailure::Missing), Err(FieldFailure::Missing), Ok(contract)) => Ok(annotate(
                contract,
                "recognized customer-contract revenue for the exact consolidated filing context; no broader revenue tag present",
            )),
            (_, Ok(total), Ok(contract))
                if total.amount >= contract.amount && same_start(&total, &contract) =>
            {
                Ok(evidence(
                    total,
                    contract,
                    "reported Revenues cover at least the recognized customer-contract revenue; retained the broader scope",
                ))
            }
            (Ok(sales), Ok(generic), Ok(contract))
                if sales.amount == contract.amount && generic.amount < sales.amount =>
            {
                Ok(evidence(
                    evidence(
                        sales,
                        contract,
                        "net sales independently agree with recognized customer-contract revenue",
                    ),
                    generic,
                    "narrower Revenues fact does not represent total net sales",
                ))
            }
            (Err(FieldFailure::Missing), Ok(generic), Ok(contract)) => {
                let generic_proof = self.statement_revenue(&generic);
                let contract_proof = self.statement_revenue(&contract);
                match (generic_proof, contract_proof) {
                    (Some(proof), None) => Ok(evidence(
                        annotate_owned(generic, proof),
                        contract,
                        "the filed consolidated income statement identifies total operating revenues; recognized contract revenue is a distinct disclosure",
                    )),
                    (None, Some(proof)) => Ok(evidence(
                        annotate_owned(contract, proof),
                        generic,
                        "the filed consolidated income statement identifies net sales; the narrower Revenues value does not represent total net sales",
                    )),
                    _ => Err(conflict(
                        "Revenues is smaller than recognized customer-contract revenue; consolidated total needs filing-context verification",
                        &[generic, contract],
                    )),
                }
            }
            (_, Err(FieldFailure::Missing), Err(FieldFailure::Missing)) => {
                Err(FieldFailure::Missing)
            }
            _ => Err(FieldFailure::Ambiguous(
                "revenue concepts do not establish one consolidated amount",
                Vec::new(),
            )),
        }
    }

    fn statement_revenue(&self, value: &FieldValue) -> Option<String> {
        let row = value.values.first()?;
        let start = row.start.as_deref()?;
        let labels = [
            "net sales ",
            "total net sales ",
            "operating revenues ",
            "total revenues ",
            "revenues ",
        ];
        self.documents?.values().find_map(|document| {
            let fact = document.statement_fact(&row.tag, start, self.end, &labels, Statement::Income)?;
            let multiplier = Decimal::from(10_u64.checked_pow(fact.inline_scale)?);
            (fact.raw.checked_mul(multiplier)? == value.amount).then(|| format!(
                "consolidated income statement verified exact economic period and amount; filing payload {} inline fact {}", document.hash, fact.element_id,
            ))
        })
    }

    fn capex(&self) -> Amount {
        let inclusive =
            self.currency_tags(&["PaymentsToAcquireProductiveAssets"], PeriodKind::Duration);
        let physical = self.currency_tags(
            &[
                "PaymentsToAcquirePropertyPlantAndEquipment",
                "PaymentsToAcquireOtherPropertyPlantAndEquipment",
                "PurchaseOfPropertyPlantAndEquipmentClassifiedAsInvestingActivities",
            ],
            PeriodKind::Duration,
        );
        let physical = self.capex_component_fallback(
            physical,
            &["PaymentsForCapitalImprovements"],
            "reported payments for capital improvements to operating property",
        );
        let software = self.capex_component_fallback(
            self.currency_tags(
                &["PaymentsForSoftware", "PaymentsToAcquireSoftware"],
                PeriodKind::Duration,
            ),
            &["PaymentsToDevelopSoftware"],
            "reported capitalized payments to develop software",
        );
        let intangible =
            self.currency_tags(&["PaymentsToAcquireIntangibleAssets"], PeriodKind::Duration);
        let components = match (software, intangible) {
            (Ok(software), Ok(intangible)) => self.disjoint_capex(software, intangible),
            (Err(FieldFailure::Missing), value) | (value, Err(FieldFailure::Missing)) => value,
            (Err(error), _) | (_, Err(error)) => Err(error),
        };
        let mut result = match inclusive {
            Ok(total) => {
                let known = physical
                    .as_ref()
                    .ok()
                    .into_iter()
                    .chain(components.as_ref().ok());
                if known
                    .into_iter()
                    .any(|component| component.amount > total.amount)
                {
                    return Err(FieldFailure::Ambiguous(
                        "productive-asset payments are smaller than an individually reported capex component",
                        Vec::new(),
                    ));
                }
                annotate(
                    total,
                    "inclusive productive-asset payment tag; separately reported components are not counted twice",
                )
            }
            Err(FieldFailure::Missing) => match (physical, components) {
                (Ok(physical), Ok(other)) => combine(
                    Ok(physical),
                    Ok(other),
                    false,
                    "cash payments for physical assets plus separately tagged software or intangible assets",
                )?,
                (Ok(physical), Err(FieldFailure::Missing)) => physical,
                (Err(FieldFailure::Missing), Ok(other)) => annotate(
                    other,
                    "capitalized software or intangible asset payments used as capital expenditure; no separate physical property payment tag present",
                ),
                (Err(error), _) | (_, Err(error)) => return Err(error),
            },
            Err(error) => return Err(error),
        };
        if result.amount < Decimal::ZERO {
            return Err(FieldFailure::Invalid(
                "capital-expenditure cash payment is negative before outflow normalization",
            ));
        }
        result.amount =
            result
                .amount
                .checked_mul(Decimal::NEGATIVE_ONE)
                .ok_or(FieldFailure::Invalid(
                    "capex sign conversion exceeds decimal range",
                ))?;
        Ok(result)
    }

    fn capex_component_fallback(
        &self,
        source: Amount,
        aliases: &[&str],
        description: &str,
    ) -> Amount {
        match source {
            Err(FieldFailure::Missing) => self
                .currency_tags(aliases, PeriodKind::Duration)
                .map(|amount| annotate_owned(amount, description.to_owned())),
            known => known,
        }
    }

    fn disjoint_capex(&self, first: FieldValue, second: FieldValue) -> Amount {
        let labels = [
            "purchases of ",
            "payments to acquire ",
            "capitalized software ",
            "additions to ",
            "capital expenditures ",
            "software development ",
        ];
        let disjoint = self
            .cash_statement_row(&first, &labels, Statement::Investing)
            .zip(self.cash_statement_row(&second, &labels, Statement::Investing))
            .is_some_and(|((a_hash, a), (b_hash, b))| {
                a_hash == b_hash && a.row_offset != b.row_offset
            });
        if !disjoint {
            return Err(conflict(
                "software and other intangibles may overlap; distinct investing statement cash rows are unavailable",
                &[first, second],
            ));
        }
        combine(
            Ok(first),
            Ok(second),
            false,
            "software and other intangibles are separate cash outflows on the same primary investing statement",
        )
    }

    /// Narrow a broad tag to the economic scope explicitly printed on a
    /// primary cash-flow statement line from the exact selected filing.
    fn cash_statement_row(
        &self,
        value: &FieldValue,
        labels: &[&str],
        section: Statement,
    ) -> Option<(&str, StatementFact)> {
        let [row] = value.values.as_slice() else {
            return None;
        };
        let document = self.documents?.get(&row.accession)?;
        let fact =
            document.statement_fact(&row.tag, row.start.as_deref()?, self.end, labels, section)?;
        let multiplier = Decimal::from(10_u64.checked_pow(fact.inline_scale)?);
        let matches = fact.raw.checked_mul(multiplier)? == value.amount;
        matches.then_some((document.hash.as_str(), fact))
    }

    /// Resolves every underlying `FactValue` in a (possibly composite) `FieldValue`
    /// to its primary cash-flow statement `(document_hash, row_offset)`.
    fn cash_statement_rows(
        &self,
        value: &FieldValue,
        labels: &[&str],
        section: Statement,
    ) -> Option<(&str, std::collections::BTreeSet<usize>)> {
        if value.values.is_empty() {
            return None;
        }
        let mut doc_hash: Option<&str> = None;
        let mut offsets = std::collections::BTreeSet::new();
        for row in &value.values {
            let document = self.documents?.get(&row.accession)?;
            let fact = document.statement_fact(
                &row.tag,
                row.start.as_deref()?,
                self.end,
                labels,
                section,
            )?;
            let multiplier = Decimal::from(10_u64.checked_pow(fact.inline_scale)?);
            if fact.raw.checked_mul(multiplier)? != row.amount {
                return None;
            }
            if let Some(existing) = doc_hash {
                if existing != document.hash.as_str() {
                    return None;
                }
            } else {
                doc_hash = Some(document.hash.as_str());
            }
            offsets.insert(fact.row_offset);
        }
        Some((doc_hash?, offsets))
    }

    fn continuing_capex(&self) -> Amount {
        if let Some((_, capex)) = self.fis_worldpay_cash_bridge() {
            return Ok(capex);
        }
        let documents = self.documents.ok_or(FieldFailure::Missing)?;
        let known = self.continuing_cash().ok();
        if let Some(original) = known.as_ref()
            && let Some(conflicting) = documents
                .values()
                .filter(|doc| {
                    super::is_annual_form(&doc.filing.form)
                        && doc.filing.filing_date > self.filing.filing_date
                })
                .find_map(|doc| {
                    let scope = self.with_filing(&doc.filing, None);
                    let restated = scope.continuing_cash().ok()?;
                    (restated.amount != original.amount && same_start(original, &restated))
                        .then_some(restated)
                })
        {
            return Err(conflict(
                "a later annual filing recast continuing operating cash flow for this period; matching capex requires the revised operating scope",
                &[original.clone(), conflicting],
            ));
        }
        let mut candidates = documents.values().filter_map(|document| {
            let scope = self.with_filing(&document.filing, self.documents);
            if self.filing != &document.filing {
                let original = known.as_ref()?;
                let comparable = scope.continuing_cash().ok()?;
                if comparable.amount != original.amount || !same_start(&comparable, original) {
                    return None;
                }
            }
            let mut capex = scope.capex().ok()?;
            let labels = ["additions to property and equipment", "additions to software", "purchases of property", "capital expenditures", "payments for property"];
            let proof = capex.values.iter().map(|row| {
                let fact = document.statement_fact(&row.tag, row.start.as_deref()?, self.end, &labels, Statement::ContinuingInvesting)?;
                let scale = Decimal::from(10_u64.checked_pow(fact.inline_scale)?);
                (fact.raw.checked_mul(scale)? == row.amount).then_some(fact.element_id)
            }).collect::<Option<Vec<_>>>()?;
            capex.transformations.push(format!("verified continuing-investing cash-flow section in filing payload {}; inline facts {}", document.hash, proof.join(", ")));
            Some(capex)
        });
        let first = candidates.next().ok_or(FieldFailure::Missing)?;
        if let Some(conflicting) =
            candidates.find(|other| other.amount != first.amount || !same_start(other, &first))
        {
            return Err(conflict(
                "archived continuing-scope annual capex sources disagree",
                &[first, conflicting],
            ));
        }
        Ok(first)
    }

    fn debt(&self) -> Amount {
        self.debt_cache.get_or_init(|| self.compute_debt()).clone()
    }

    fn compute_debt(&self) -> Amount {
        let direct = self.currency_tags(
            &[
                "DebtLongtermAndShorttermCombinedAmount",
                "DebtAndCapitalLeaseObligations",
            ],
            PeriodKind::Instant,
        );
        let combined = self.currency_tags(
            &["LongTermDebtAndCapitalLeaseObligationsIncludingCurrentMaturities"],
            PeriodKind::Instant,
        );
        let lease_parts = self.debt_parts(
            "LongTermDebtAndCapitalLeaseObligationsCurrent",
            "LongTermDebtAndCapitalLeaseObligations",
        );
        let with_leases = match (combined, lease_parts) {
            (Ok(total), Ok(parts)) if total.amount == parts.amount => Ok(evidence(
                total,
                parts,
                "combined long-term debt and finance leases agree with current and noncurrent components",
            )),
            (Ok(total), Ok(parts)) => Err(conflict(
                "reported total and component debt including leases disagree",
                &[total, parts],
            )),
            (Err(FieldFailure::Missing), result) | (result, Err(FieldFailure::Missing)) => result,
            (Err(error), _) | (_, Err(error)) => Err(error),
        };
        let long_debt = match with_leases {
            Err(FieldFailure::Missing) => {
                match self.debt_parts("LongTermDebtCurrent", "LongTermDebtNoncurrent") {
                    Err(FieldFailure::Missing) => {
                        self.currency_tags(&["LongTermDebt"], PeriodKind::Instant)
                    }
                    value => value,
                }
            }
            value => value,
        };
        let has_current_or_total_long = long_debt.as_ref().is_ok_and(|value| {
            value.values.iter().any(|row| {
                matches!(
                    row.tag.as_str(),
                    "LongTermDebtCurrent"
                        | "LongTermDebtAndCapitalLeaseObligationsCurrent"
                        | "LongTermDebtAndCapitalLeaseObligationsIncludingCurrentMaturities"
                        | "LongTermDebt"
                )
            })
        });
        let short = match self.currency_tags(&["ShortTermBorrowings"], PeriodKind::Instant) {
            Err(FieldFailure::Missing) => {
                match self.currency_tags(&["CommercialPaper"], PeriodKind::Instant) {
                    Err(FieldFailure::Missing) if !has_current_or_total_long => {
                        self.currency_tags(&["DebtCurrent"], PeriodKind::Instant)
                    }
                    value => value,
                }
            }
            value => value,
        };
        let summed = combine_present(
            long_debt,
            short,
            "long-term debt including current maturities plus explicitly reported short-term borrowings",
        );
        let result = match (direct, summed) {
            (Ok(total), Ok(parts)) if total.amount == parts.amount => Ok(evidence(
                total,
                parts,
                "reported combined debt agrees with the reconstructed debt bridge",
            )),
            (Ok(total), Ok(parts)) => Err(conflict(
                "reported combined debt disagrees with the reconstructed lease-inclusive bridge",
                &[total, parts],
            )),
            (Ok(total), Err(FieldFailure::Missing)) => Ok(total),
            (Err(FieldFailure::Missing), result) => result,
            (Err(error), _) | (_, Err(error)) => Err(error),
        }?;
        if result.amount < Decimal::ZERO {
            return Err(FieldFailure::Invalid("reported debt must be nonnegative"));
        }
        Ok(result)
    }

    fn debt_parts(&self, current: &str, noncurrent: &str) -> Amount {
        let current = self.currency_tags(&[current], PeriodKind::Instant);
        let noncurrent = self.currency_tags(&[noncurrent], PeriodKind::Instant);
        combine_present(
            current,
            noncurrent,
            "sum listed concepts once each; same accession, currency, report date, and period",
        )
    }

    fn capital_leases(&self, spec: &FieldSpec) -> Amount {
        match self.exact(spec) {
            Err(original @ (FieldFailure::Missing | FieldFailure::Unsupported(_))) => {
                let current =
                    self.currency_tags(&["FinanceLeaseLiabilityCurrent"], PeriodKind::Instant);
                let noncurrent =
                    self.currency_tags(&["FinanceLeaseLiabilityNoncurrent"], PeriodKind::Instant);
                match (current, noncurrent) {
                    (Ok(current), Ok(noncurrent)) => combine(
                        Ok(current),
                        Ok(noncurrent),
                        false,
                        "aggregate FinanceLeaseLiability absent: summed FinanceLeaseLiabilityCurrent and FinanceLeaseLiabilityNoncurrent",
                    ),
                    (Ok(value), Err(FieldFailure::Missing))
                    | (Err(FieldFailure::Missing), Ok(value)) => Ok(annotate(
                        value,
                        "aggregate FinanceLeaseLiability absent: used single reported finance lease liability component",
                    )),
                    (Err(FieldFailure::Missing), Err(FieldFailure::Missing)) => Err(original),
                    (Err(error), _) | (_, Err(error)) => Err(error),
                }
            }
            result => result,
        }
    }

    fn outside_debt_leases(&self) -> Amount {
        let leases = super::field_spec("capitalLeaseObligations")
            .ok_or(FieldFailure::Missing)
            .and_then(|spec| self.capital_leases(spec));
        if leases.as_ref().is_ok_and(|value| value.amount.is_zero()) {
            return leases;
        }
        let mut debt = self.debt()?;
        if debt.values.iter().any(|row| {
            row.tag == "LongTermDebtAndCapitalLeaseObligationsIncludingCurrentMaturities"
        }) || (debt
            .values
            .iter()
            .any(|row| row.tag == "LongTermDebtAndCapitalLeaseObligationsCurrent")
            && debt
                .values
                .iter()
                .any(|row| row.tag == "LongTermDebtAndCapitalLeaseObligations"))
        {
            debt.amount = Decimal::ZERO;
            return Ok(annotate(
                debt,
                "full current and noncurrent finance-lease liabilities already included in the mapped debt; incremental lease claim is zero",
            ));
        }
        Err(FieldFailure::Unsupported(
            "reported finance lease overlap with mapped debt is unresolved",
        ))
    }

    fn preferred(&self, spec: &FieldSpec) -> Amount {
        match self.exact(spec) {
            Err(FieldFailure::Missing) => {}
            result => return result,
        }
        let mut shares = self.exact(&FieldSpec {
            name: "preferredShareCount",
            concepts: &[
                "PreferredStockSharesOutstanding",
                "PreferredStockSharesIssued",
            ],
            unit: UnitKind::Shares,
            period: PeriodKind::Instant,
            combine: Combine::FirstPresent,
            unsupported: None,
        })?;
        if !shares.amount.is_zero() {
            return Err(FieldFailure::Unsupported(
                "preferred shares exist but no redemption or liquidation amount is established",
            ));
        }
        shares.unit = self.currency.ok_or(FieldFailure::Missing)?.into();
        Ok(annotate(
            shares,
            "explicit zero preferred shares outstanding or issued establishes no preferred equity claim",
        ))
    }

    fn net_income(&self, spec: &FieldSpec) -> Amount {
        self.net_income_cache
            .get_or_init(|| self.compute_net_income(spec))
            .clone()
    }

    fn compute_net_income(&self, spec: &FieldSpec) -> Amount {
        match self.exact(spec) {
            Err(FieldFailure::Missing | FieldFailure::Unsupported(_)) => {}
            result => return result,
        }
        let profit = self.currency_tags(&["ProfitLoss"], PeriodKind::Duration);
        let minority = self.currency_tags(
            &["NetIncomeLossAttributableToNoncontrollingInterest"],
            PeriodKind::Duration,
        );
        match (profit, minority) {
            (Ok(profit), Ok(minority)) => combine(
                Ok(profit),
                Ok(minority),
                true,
                "NetIncomeLoss not reported: derived as ProfitLoss minus NetIncomeLossAttributableToNoncontrollingInterest",
            ),
            (Ok(profit), Err(FieldFailure::Missing)) => {
                let common = self.currency_tags(
                    &["NetIncomeLossAvailableToCommonStockholdersBasic"],
                    PeriodKind::Duration,
                )?;
                if common.amount != profit.amount || !same_start(&common, &profit) {
                    return Err(conflict(
                        "consolidated ProfitLoss and income available to common shareholders disagree",
                        &[common, profit],
                    ));
                }
                Ok(evidence(
                    common,
                    profit,
                    "common-share net income agrees exactly with consolidated ProfitLoss for this accession and period",
                ))
            }
            (Err(error), _) | (_, Err(error)) => Err(error),
        }
    }

    fn consolidated_cash(&self) -> Amount {
        self.consolidated_cash_cache
            .get_or_init(|| self.compute_consolidated_cash())
            .clone()
    }

    fn compute_consolidated_cash(&self) -> Amount {
        match self.currency_tags(
            &[
                "NetCashProvidedByUsedInOperatingActivities",
                "CashFlowsFromUsedInOperatingActivities",
            ],
            PeriodKind::Duration,
        ) {
            Err(FieldFailure::Missing) => combine(
                self.continuing_cash_reported(),
                self.discontinued_cash(),
                false,
                "consolidated operating cash flow equals continuing plus disclosed discontinued operations",
            ),
            result => result,
        }
    }

    pub(super) fn continuing_cash(&self) -> Amount {
        let reported = match self.continuing_cash_reported() {
            Err(FieldFailure::Missing) => combine(
                self.consolidated_cash(),
                self.discontinued_cash(),
                true,
                "continuing operating cash flow equals consolidated less disclosed discontinued operations",
            ),
            result => result,
        };
        match reported {
            Err(FieldFailure::Missing) => self
                .fis_worldpay_cash_bridge()
                .map(|(cash, _)| cash)
                .ok_or(FieldFailure::Missing),
            known => known,
        }
    }

    /// FIS's FY2023 audited Note 3 provides the 2021 Worldpay carve-out.
    /// Bind the one prose amount to its exact verified filing and prove the
    /// continuing OCF series agrees in both overlapping years with the
    /// successor annual filing before using the older scope.
    fn fis_worldpay_cash_bridge(&self) -> Option<(FieldValue, FieldValue)> {
        if self.filing.accession != "0001136893-22-000038"
            || self.end != "2021-12-31"
            || self.currency != Some("USD")
        {
            return None;
        }
        let documents = self.documents?;
        let note = documents.get("0001136893-24-000015")?;
        let successor = documents.get("0001136893-25-000014")?;
        let comparative = self.with_filing(&note.filing, self.documents);
        if !["2022-12-31", "2023-12-31"].into_iter().all(|end| {
            let earlier = comparative.with_filing_and_end(comparative.filing, end);
            let later = comparative.with_filing_and_end(&successor.filing, end);
            let decomposed = combine(
                earlier.consolidated_cash(),
                earlier.discontinued_cash(),
                true,
                "same-period discontinued cash is removed from consolidated cash",
            )
            .ok();
            decomposed
                .zip(later.continuing_cash_reported().ok())
                .is_some_and(|(a, b)| a.amount == b.amount && same_start(&a, &b))
        }) {
            return None;
        }
        let latest = documents.get("0001136893-26-000013")?;
        if !["2023-12-31", "2024-12-31"].into_iter().all(|end| {
            let earlier = comparative.with_filing_and_end(&successor.filing, end);
            let later = comparative.with_filing_and_end(&latest.filing, end);
            earlier
                .continuing_cash_reported()
                .ok()
                .zip(later.continuing_cash_reported().ok())
                .is_some_and(|(a, b)| a.amount == b.amount && same_start(&a, &b))
        }) {
            return None;
        }
        let original = self.consolidated_cash().ok()?;
        let all_cash = comparative.consolidated_cash().ok()?;
        if all_cash.amount != original.amount || !same_start(&all_cash, &original) {
            return None;
        }
        let historical_cash = combine(Ok(all_cash), comparative.discontinued_cash(), true,
            "FY2023 audited Note 3 Worldpay carve-out reconciles with FY2024 and FY2025 continuing OCF in both overlapping pairs").ok()?;
        let historical_capex = comparative.fis_worldpay_cash_capex(note)?;
        Some((historical_cash, historical_capex))
    }

    fn fis_worldpay_cash_capex(
        &self,
        note: &super::documents::FilingDocument<'_>,
    ) -> Option<FieldValue> {
        let property = self
            .currency_tags(
                &["PaymentsToAcquirePropertyPlantAndEquipment"],
                PeriodKind::Duration,
            )
            .ok()?;
        let software = self
            .currency_tags(&["PaymentsForSoftware"], PeriodKind::Duration)
            .ok()?;
        let (property_hash, property_row) = self.cash_statement_row(
            &property,
            &["additions to property and equipment "],
            Statement::Investing,
        )?;
        let (software_hash, software_row) =
            self.cash_statement_row(&software, &["additions to software "], Statement::Investing)?;
        if property_hash != software_hash || property_row.row_offset == software_row.row_offset {
            return None;
        }
        let cash_total = combine(
            Ok(property),
            Ok(software),
            false,
            "cash-flow statement property and software payments exclude noncash financing",
        )
        .ok()?;
        let text = super::balance_html::rendered_text(note.html);
        let start = text.find("the following table presents cash flows from operating and investing activities for discontinued operations (in millions)")?;
        let period_note = text.get(start..)?.chars().take(1_400).collect::<String>();
        let sentence = "our capital expenditures from discontinued operations for the years ended december 31, 2023, 2022 and 2021, were $ 342 million, $ 395 million and $ 334 million, respectively";
        if !period_note.contains(sentence) {
            return None;
        }
        let amount = Decimal::from(334_000_000);
        let row = cash_total.values.first()?;
        let disclosed = FieldValue {
            amount,
            unit: row.unit.clone(),
            values: vec![FactValue {
                amount,
                tag: "FilingNote3WorldpayDiscontinuedCashCapex".into(),
                unit: row.unit.clone(),
                pointer: format!("/annual-filing/{}/note-3/discontinued-capex", note.hash),
                accession: note.filing.accession.clone(),
                filed: note.filing.filing_date.clone(),
                start: row.start.clone(),
                end: row.end.clone(),
            }],
            transformations: vec![format!(
                "audited Note 3 from filing payload {} reports fiscal 2021 discontinued-operation capex of $334 million",
                note.hash
            )],
        };
        let mut continuing = combine(Ok(cash_total), Ok(disclosed), true,
            "cash capital expenditures less explicitly disclosed discontinued operations in FY2023 Note 3").ok()?;
        if continuing.amount < Decimal::ZERO {
            return None;
        }
        continuing.amount = Decimal::ZERO.checked_sub(continuing.amount)?;
        Some(continuing)
    }

    fn continuing_cash_reported(&self) -> Amount {
        self.currency_tags(
            &["NetCashProvidedByUsedInOperatingActivitiesContinuingOperations"],
            PeriodKind::Duration,
        )
    }

    fn discontinued_cash(&self) -> Amount {
        self.currency_tags(
            &["CashProvidedByUsedInOperatingActivitiesDiscontinuedOperations"],
            PeriodKind::Duration,
        )
    }

    fn continuing_net_income(&self) -> Amount {
        let consolidated = super::field_spec("netIncome")
            .ok_or(FieldFailure::Missing)
            .and_then(|spec| self.net_income(spec));
        let discontinued = self.currency_tags(
            &["IncomeLossFromDiscontinuedOperationsNetOfTaxAttributableToReportingEntity"],
            PeriodKind::Duration,
        );
        let computed = combine(
            consolidated,
            discontinued,
            true,
            "parent-attributable continuing income equals consolidated parent income less disclosed parent-attributable discontinued income",
        );
        let reported = self.currency_tags(
            &["IncomeLossFromContinuingOperations"],
            PeriodKind::Duration,
        );
        match (reported, computed) {
            (Ok(value), Ok(cross_check))
                if value.amount == cross_check.amount && same_start(&value, &cross_check) =>
            {
                Ok(evidence(
                    value,
                    cross_check,
                    "reported parent-attributable continuing income agrees with consolidated less discontinued",
                ))
            }
            (Ok(value), Ok(cross_check)) => Err(conflict(
                "reported continuing income disagrees with the consolidated parent and discontinued income bridge",
                &[value, cross_check],
            )),
            (Err(FieldFailure::Missing), result) | (result, Err(FieldFailure::Missing)) => result,
            (Err(error), _) | (_, Err(error)) => Err(error),
        }
    }

    fn eps(&self) -> Amount {
        self.eps_cache.get_or_init(|| self.compute_eps()).clone()
    }

    fn compute_eps(&self) -> Amount {
        let currency = self.currency.ok_or(FieldFailure::Missing)?;
        let unit = format!("{currency}/shares");
        for (concept, note) in [
            ("EarningsPerShareDiluted", None),
            (
                "EarningsPerShareBasicAndDiluted",
                Some("combined basic-and-diluted EPS used when separate diluted EPS is absent"),
            ),
            ("DilutedEarningsLossPerShare", None),
            (
                "BasicAndDilutedEarningsLossPerShare",
                Some(
                    "combined basic-and-diluted IFRS EPS used when separate diluted EPS is absent",
                ),
            ),
        ] {
            if let Some(values) = super::concept_value(
                self.gaap,
                concept,
                &unit,
                PeriodKind::Duration,
                self.filing,
                self.end,
                self.as_of,
            )? {
                let amount = values.first().ok_or(FieldFailure::Missing)?.amount;
                let value = FieldValue {
                    amount,
                    unit,
                    values,
                    transformations: Vec::new(),
                };
                return Ok(match note {
                    Some(text) => annotate(value, text),
                    None => value,
                });
            }
        }
        Err(FieldFailure::Missing)
    }

    fn diluted_shares(&self, spec: &FieldSpec) -> Amount {
        let mut shares = match self.exact(spec) {
            Err(FieldFailure::Missing) => self
                .exact(&FieldSpec {
                    name: spec.name,
                    concepts: &["WeightedAverageNumberOfShareOutstandingBasicAndDiluted"],
                    unit: UnitKind::Shares,
                    period: PeriodKind::Duration,
                    combine: Combine::AgreeingAliases,
                    unsupported: None,
                })
                .map(|value| {
                    annotate(
                        value,
                        "combined basic-and-diluted weighted-average shares used when separate diluted count is absent",
                    )
                }),
            result => result,
        }?;
        if shares.amount <= Decimal::ZERO {
            return Err(conflict(
                "weighted-average diluted shares are not positive",
                &[shares],
            ));
        }
        let numerator = match self.currency_tags(
            &["NetIncomeLossAvailableToCommonStockholdersDiluted"],
            PeriodKind::Duration,
        ) {
            Err(FieldFailure::Missing) => super::field_spec("netIncome")
                .ok_or(FieldFailure::Missing)
                .and_then(|spec| self.net_income(spec)),
            result => result,
        };
        if let (Ok(eps), Ok(numerator)) = (self.eps(), numerator)
            && same_start(&shares, &eps)
            && same_start(&shares, &numerator)
            && !eps.amount.is_zero()
            && !numerator.amount.is_zero()
            && let Some(implied) = shares.amount.checked_mul(eps.amount)
        {
            let smaller = implied.abs().min(numerator.amount.abs());
            let larger = implied.abs().max(numerator.amount.abs());
            if smaller
                .checked_mul(Decimal::TEN)
                .is_some_and(|amount| amount < larger)
            {
                if let Some((corrected, proof)) =
                    self.share_presentation_scale(&shares, &eps, &numerator)
                {
                    shares.amount = corrected;
                    return Ok(annotate_owned(shares, proof));
                }
                return Err(conflict(
                    "diluted share count and same-period EPS imply a numerator more than tenfold different from reported earnings; share scale unresolved",
                    &[shares, eps, numerator],
                ));
            }
        }
        if shares.amount < Decimal::from(10_000) && !shares.amount.fract().is_zero() {
            return Err(conflict(
                "fractional diluted-share amount is anomalously small and its whole-share scale is unresolved",
                &[shares],
            ));
        }
        Ok(shares)
    }
    fn share_presentation_scale(
        &self,
        shares: &FieldValue,
        eps: &FieldValue,
        numerator: &FieldValue,
    ) -> Option<(Decimal, String)> {
        let row = shares.values.first()?;
        let start = row.start.as_deref()?;
        self.documents?.values().find_map(|document| {
            let fact = document.statement_fact(&row.tag, start, self.end, &["weighted-average shares outstanding", "weighted average diluted shares"], Statement::Income)?;
            if fact.raw != shares.amount || fact.inline_scale != 0 {
                return None;
            }
            let (units, multiplier) = if fact.header.contains("in millions, except per share") || fact.header.contains("shares in millions") {
                ("millions", Decimal::from(1_000_000))
            } else if fact.header.contains("in thousands, except per share") || fact.header.contains("shares in thousands") {
                ("thousands", Decimal::from(1_000))
            } else {
                return None;
            };
            let corrected = fact.raw.checked_mul(multiplier)?;
            let implied = corrected.checked_mul(eps.amount)?;
            let tolerance = numerator.amount.abs().checked_mul(Decimal::new(2, 2))?;
            if !corrected.fract().is_zero() || implied.checked_sub(numerator.amount)?.abs() > tolerance {
                return None;
            }
            Some((corrected, format!("inline fact {} in filing payload {} explicitly presented in {units}, despite inline scale zero; restored presentation units and reconciled to same-period EPS {} and earnings {}", fact.element_id, document.hash, eps.amount, numerator.amount)))
        })
    }
}

fn annotate(value: FieldValue, transformation: &str) -> FieldValue {
    annotate_owned(value, transformation.into())
}

fn annotate_owned(mut value: FieldValue, transformation: String) -> FieldValue {
    value.transformations.push(transformation);
    value
}

fn evidence(mut value: FieldValue, other: FieldValue, explanation: &str) -> FieldValue {
    value.values.extend(other.values);
    value.transformations.extend(other.transformations);
    annotate(value, explanation)
}

fn combine_present(left: Amount, right: Amount, explanation: &str) -> Amount {
    match (left, right) {
        (Ok(left), Ok(right)) => combine(Ok(left), Ok(right), false, explanation),
        (Ok(value), Err(FieldFailure::Missing)) | (Err(FieldFailure::Missing), Ok(value)) => {
            Ok(value)
        }
        (Err(FieldFailure::Missing), Err(FieldFailure::Missing)) => Err(FieldFailure::Missing),
        (Err(error), _) | (_, Err(error)) => Err(error),
    }
}

fn combine(left: Amount, right: Amount, subtract: bool, explanation: &str) -> Amount {
    let (mut left, right) = match (left, right) {
        (Ok(left), Ok(right)) => (left, right),
        (Err(FieldFailure::Missing), Err(error)) => return Err(error),
        (Err(error), _) | (_, Err(error)) => return Err(error),
    };
    if left.unit != right.unit || !same_start(&left, &right) {
        return Err(conflict(
            "components do not share the same filing context and period start",
            &[left, right],
        ));
    }
    left.amount = if subtract {
        left.amount.checked_sub(right.amount)
    } else {
        left.amount.checked_add(right.amount)
    }
    .ok_or(FieldFailure::Invalid(
        "statement component arithmetic exceeds exact decimal range",
    ))?;
    Ok(evidence(left, right, explanation))
}

fn same_start(left: &FieldValue, right: &FieldValue) -> bool {
    left.values.first().and_then(|value| value.start.as_ref())
        == right.values.first().and_then(|value| value.start.as_ref())
}

pub(super) fn conflict(reason: &'static str, values: &[FieldValue]) -> FieldFailure {
    FieldFailure::Ambiguous(
        reason,
        values
            .iter()
            .flat_map(|value| value.values.iter().map(|fact| fact.pointer.clone()))
            .collect(),
    )
}
