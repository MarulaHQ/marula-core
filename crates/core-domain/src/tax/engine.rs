//! Deterministic table tax engine and provider seam (issue #426).
//!
//! The engine is pure: it receives a complete [`TaxRequest`] and a frozen
//! [`TaxTableSnapshot`], performs exact integer arithmetic in minor units,
//! and returns a [`TaxAssessment`] with provenance. No rates are fetched and
//! no guess is made: a missing fact or ambiguous rule yields `needs_review`.

use super::types::*;
use crate::money::Money;
use chrono::NaiveDate;
use std::collections::BTreeMap;
use std::future::Future;
use uuid::Uuid;

const RATE_SCALE: i128 = 100_000_000;

/// The public tax-provider contract. External providers plug in behind this
/// trait in #531; the built-in [`TableTaxProvider`] is the standalone
/// implementation.
pub trait TaxProvider: Send + Sync {
    fn name(&self) -> &str;

    fn assess(
        &self,
        request: &TaxRequest,
    ) -> impl Future<Output = Result<TaxAssessment, TaxError>> + Send;
}

#[derive(Debug, Clone)]
pub struct TableTaxProvider {
    snapshot: TaxTableSnapshot,
}

impl TableTaxProvider {
    pub fn new(snapshot: TaxTableSnapshot) -> Self {
        Self { snapshot }
    }

    pub fn snapshot(&self) -> &TaxTableSnapshot {
        &self.snapshot
    }

    pub fn calculate(&self, request: &TaxRequest) -> Result<TaxAssessment, TaxError> {
        if request.document_kind == TaxDocumentKind::CreditNote {
            return self.credit_note(request);
        }
        if request.lines.is_empty() {
            return Err(TaxError::InvalidRequest(
                "at least one line is required".into(),
            ));
        }
        self.assess_request(request)
    }

    fn credit_note(&self, request: &TaxRequest) -> Result<TaxAssessment, TaxError> {
        let Some(source) = &request.source_assessment else {
            return Err(TaxError::InvalidRequest(
                "credit note assessment requires the source assessment".into(),
            ));
        };
        if source.currency != request.currency {
            return Err(TaxError::InvalidRequest(
                "credit note currency must match the source assessment".into(),
            ));
        }
        let neg = |m: &Money| -> Result<Money, TaxError> {
            m.minor
                .checked_neg()
                .map(|v| Money::new(v, m.currency.clone()))
                .ok_or_else(|| TaxError::Calculation("source amount cannot be negated".into()))
        };
        let mut lines = Vec::with_capacity(source.lines.len());
        for line in &source.lines {
            let mut components = Vec::with_capacity(line.components.len());
            for c in &line.components {
                components.push(TaxLineComponent {
                    authority: c.authority.clone(),
                    level: c.level,
                    treatment: c.treatment,
                    base_kind: c.base_kind,
                    rate_e8: c.rate_e8,
                    base: neg(&c.base)?,
                    tax: neg(&c.tax)?,
                });
            }
            lines.push(TaxLineAssessment {
                line_id: line.line_id.clone(),
                description: line.description.clone(),
                treatment: line.treatment,
                pricing_behavior: line.pricing_behavior,
                included_in_price: line.included_in_price,
                base: neg(&line.base)?,
                tax: neg(&line.tax)?,
                gross: neg(&line.gross)?,
                rounding_adjustment: neg(&line.rounding_adjustment)?,
                rate_e8: line.rate_e8,
                exemption_id: line.exemption_id,
                legal_mention: line.legal_mention.clone(),
                components,
            });
        }
        let mut jurisdictions = Vec::with_capacity(source.jurisdictions.len());
        for j in &source.jurisdictions {
            jurisdictions.push(TaxJurisdictionTotal {
                authority: j.authority.clone(),
                level: j.level,
                treatment: j.treatment,
                base: neg(&j.base)?,
                tax: neg(&j.tax)?,
            });
        }
        Ok(TaxAssessment {
            status: source.status,
            currency: source.currency.clone(),
            lines,
            jurisdictions,
            missing_facts: source.missing_facts.clone(),
            legal_mentions: source.legal_mentions.clone(),
            subtotal_net: neg(&source.subtotal_net)?,
            tax_total: neg(&source.tax_total)?,
            gross_total: neg(&source.gross_total)?,
            rounding_adjustment: neg(&source.rounding_adjustment)?,
            rounding_policy: source.rounding_policy,
            provider: source.provider.clone(),
            release_id: source.release_id,
            release_hash: source.release_hash.clone(),
            is_credit: true,
        })
    }

    fn assess_request(&self, request: &TaxRequest) -> Result<TaxAssessment, TaxError> {
        if request.rounding_policy == Some(TaxRoundingPolicy::PerDocument) {
            return Err(TaxError::InvalidRequest(
                "per_document rounding is not supported; use per_line or per_group".into(),
            ));
        }
        let currency = request.currency.clone();
        let zero = Money::zero(currency.clone());
        let customer = request.customer.as_ref();
        let place_country = request
            .ship_to
            .as_ref()
            .map(|l| l.country.trim().to_ascii_uppercase())
            .or_else(|| {
                customer
                    .and_then(|c| c.country.as_ref())
                    .map(|c| c.trim().to_ascii_uppercase())
            });
        // The region comes from the same location as the country: a ship_to
        // without a region must not borrow the customer's billing region.
        // Blank regions are missing, not a distinct unmatched region.
        let place_region = if let Some(ship_to) = request.ship_to.as_ref() {
            ship_to
                .region
                .as_deref()
                .map(str::trim)
                .filter(|r| !r.is_empty())
                .map(str::to_string)
        } else {
            customer
                .and_then(|c| c.region.as_deref())
                .map(str::trim)
                .filter(|r| !r.is_empty())
                .map(str::to_string)
        };
        let customer_type = if customer.is_some_and(|c| c.is_business) {
            CustomerType::B2b
        } else {
            CustomerType::B2c
        };
        let mut missing_facts: Vec<TaxMissingFact> = Vec::new();
        if place_country.is_none() {
            missing_facts.push(TaxMissingFact {
                code: "place_of_supply_missing".into(),
                line_id: None,
                detail: "customer/ship-to country is required".into(),
            });
        }
        if request
            .seller
            .country
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .is_empty()
        {
            missing_facts.push(TaxMissingFact {
                code: "seller_country_missing".into(),
                line_id: None,
                detail: "seller country is required to determine domestic and cross-border rules"
                    .into(),
            });
        }
        if let Some(country) = place_country.as_deref() {
            let region_rules_match = |rule: &TaxRule| {
                rule.jurisdiction.country.eq_ignore_ascii_case(country)
                    && rule.jurisdiction.region.is_some()
                    && effective_date(request.tax_point, rule.effective_from, rule.effective_to)
            };
            if self.snapshot.rules.iter().any(region_rules_match) {
                match place_region.as_deref() {
                    None => missing_facts.push(TaxMissingFact {
                        code: "place_of_supply_region_missing".into(),
                        line_id: None,
                        detail: "place of supply has no region but region-specific rules exist"
                            .into(),
                    }),
                    Some(region) => {
                        let known = self.snapshot.rules.iter().any(|rule| {
                            rule.jurisdiction.country.eq_ignore_ascii_case(country)
                                && effective_date(
                                    request.tax_point,
                                    rule.effective_from,
                                    rule.effective_to,
                                )
                                && rule
                                    .jurisdiction
                                    .region
                                    .as_deref()
                                    .is_some_and(|r| r.eq_ignore_ascii_case(region))
                        });
                        if !known {
                            missing_facts.push(TaxMissingFact {
                                code: "place_of_supply_region_unknown".into(),
                                line_id: None,
                                detail: "place of supply region does not match a regional rule"
                                    .into(),
                            });
                        }
                    }
                }
            }
        }
        let cross_border = match (
            place_country.as_deref(),
            request
                .seller
                .country
                .as_deref()
                .map(|c| c.trim().to_ascii_uppercase()),
        ) {
            (Some(place), Some(seller)) => place != seller,
            _ => false,
        };

        let mut working: Vec<WorkingLine<'_>> = Vec::with_capacity(request.lines.len());
        let mut implied_rounding_policy: Option<TaxRoundingPolicy> = None;
        for line in &request.lines {
            let mut pricing = line.pricing_behavior;
            if pricing == TaxPricingBehavior::Inherit {
                pricing = line.tax_code.default_pricing_behavior;
            }
            if pricing == TaxPricingBehavior::Inherit {
                pricing = TaxPricingBehavior::Exclusive;
            }
            if line.quantity_milli <= 0 {
                return Err(TaxError::InvalidRequest(format!(
                    "line {} quantity must be positive",
                    line.id
                )));
            }
            if line.discount_minor < 0 {
                return Err(TaxError::InvalidRequest(format!(
                    "line {} discount must not be negative",
                    line.id
                )));
            }
            let gross_raw = mul_div_half_even(line.quantity_milli, line.unit_amount_minor, 1000)?;
            if gross_raw < 0 {
                return Err(TaxError::InvalidRequest(format!(
                    "line {} amount must not be negative",
                    line.id
                )));
            }
            if line.discount_minor > gross_raw {
                return Err(TaxError::InvalidRequest(format!(
                    "line {} discount exceeds the line amount",
                    line.id
                )));
            }
            let gross = gross_raw - line.discount_minor;
            let inclusive = pricing == TaxPricingBehavior::Inclusive;
            let mut components: Vec<ComponentWorking> = Vec::new();
            let mut base = gross;
            let mut tax = 0_i64;
            let mut treatment = line.tax_code.default_treatment;
            let mut legal_mention = None;
            let mut exemption_id = None;
            let mut line_rate_e8 = 0_i64;

            let mut locality_missing = false;
            let resolved_rule = match place_country.as_deref() {
                Some(place) => match self.match_rule(
                    request,
                    line,
                    &place.to_ascii_uppercase(),
                    place_region.as_deref(),
                    customer_type,
                    cross_border,
                ) {
                    RuleMatch::Matched(rule) => Some(rule),
                    RuleMatch::LocalityUnsupported => {
                        missing_facts.push(TaxMissingFact {
                            code: "locality_unsupported".into(),
                            line_id: Some(line.id.clone()),
                            detail:
                                "rule requires a county, city or district the request cannot supply"
                                    .into(),
                        });
                        locality_missing = true;
                        None
                    }
                    RuleMatch::None => None,
                },
                None => None,
            };
            if let Some(rule) = resolved_rule.as_ref() {
                treatment = rule.treatment;
                legal_mention = rule.legal_mention.clone();
                let active_rates: Vec<TaxRateComponent> = rule
                    .rates
                    .iter()
                    .filter(|r| effective_date(request.tax_point, r.effective_from, r.effective_to))
                    .cloned()
                    .collect();
                let mut rule_missing = false;
                match treatment {
                    TaxTreatment::ReverseCharge => {
                        let valid_customer = customer.is_some_and(|c| {
                            c.is_business
                                && c.tax_id.as_deref().is_some_and(|v| !v.trim().is_empty())
                                && c.tax_id_valid
                        });
                        if !valid_customer {
                            missing_facts.push(TaxMissingFact {
                                code: "customer_tax_id_invalid".into(),
                                line_id: Some(line.id.clone()),
                                detail: "reverse charge requires a valid customer tax id".into(),
                            });
                            rule_missing = true;
                        }
                        if legal_mention.is_none() {
                            legal_mention = Some("Reverse charge".into());
                        }
                        base = gross;
                        tax = 0;
                    }
                    TaxTreatment::Exempt => {
                        let exemption = find_valid_exemption(
                            customer,
                            place_country.as_deref().unwrap_or(""),
                            place_region.as_deref(),
                            request.tax_point,
                        );
                        match exemption {
                            Some(e) => {
                                exemption_id = Some(e.id);
                                if legal_mention.is_none() {
                                    legal_mention = Some("Exempt supply".into());
                                }
                            }
                            None => {
                                missing_facts.push(TaxMissingFact {
                                    code: "exemption_certificate_missing".into(),
                                    line_id: Some(line.id.clone()),
                                    detail: "exempt treatment requires a verified certificate covering the tax point".into(),
                                });
                                rule_missing = true;
                            }
                        }
                        base = gross;
                        tax = 0;
                    }
                    TaxTreatment::Zero | TaxTreatment::OutsideScope => {
                        base = gross;
                        tax = 0;
                        if treatment == TaxTreatment::OutsideScope && legal_mention.is_none() {
                            legal_mention = Some("Outside scope of tax".into());
                        }
                    }
                    TaxTreatment::Standard | TaxTreatment::Reduced => {
                        let registered = seller_registered(
                            &request.seller,
                            place_country.as_deref().unwrap_or(""),
                            place_region.as_deref(),
                            request.tax_point,
                        );
                        if !registered {
                            missing_facts.push(TaxMissingFact {
                                code: "seller_not_registered".into(),
                                line_id: Some(line.id.clone()),
                                detail: "seller has no active registration or nexus in this jurisdiction".into(),
                            });
                            rule_missing = true;
                        }
                        if active_rates.is_empty() {
                            missing_facts.push(TaxMissingFact {
                                code: "no_tax_rate".into(),
                                line_id: Some(line.id.clone()),
                                detail: "matched rule has no effective rate on the tax point"
                                    .into(),
                            });
                            rule_missing = true;
                        }
                        if !rule_missing {
                            for rate in &active_rates {
                                if rate.rounding_policy == TaxRoundingPolicy::PerDocument {
                                    return Err(TaxError::InvalidRequest(
                                        "component per_document rounding is not supported".into(),
                                    ));
                                }
                                if request.rounding_policy.is_none() {
                                    match implied_rounding_policy {
                                        None => {
                                            implied_rounding_policy = Some(rate.rounding_policy)
                                        }
                                        Some(existing) if existing != rate.rounding_policy => {
                                            return Err(TaxError::InvalidRequest(
                                                "active tax components use conflicting rounding policies; specify rounding_policy explicitly"
                                                    .into(),
                                            ));
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            let calc = calculate_line(gross, inclusive, &active_rates)?;
                            base = calc.base;
                            tax = calc.tax;
                            components = calc.components;
                            line_rate_e8 = active_rates
                                .iter()
                                .filter(|r| r.base_kind == TaxBaseKind::Net)
                                .map(|r| r.rate_e8)
                                .sum();
                        }
                    }
                }
                if rule_missing {
                    base = gross;
                    tax = 0;
                    components.clear();
                    line_rate_e8 = 0;
                }
            } else if place_country.is_some() && !locality_missing {
                missing_facts.push(TaxMissingFact {
                    code: "no_tax_rule".into(),
                    line_id: Some(line.id.clone()),
                    detail: format!(
                        "no rule for {} in {} on {}",
                        line.tax_code.code, line.tax_code.category, request.tax_point
                    ),
                });
            }
            working.push(WorkingLine {
                request_line: line,
                rule: resolved_rule.map(|rule| *rule),
                pricing,
                inclusive,
                gross,
                base,
                tax,
                components,
                treatment,
                exemption_id,
                legal_mention,
                line_rate_e8,
                rounding_adjustment: 0,
            });
        }

        let rounding_policy = match request.rounding_policy {
            Some(policy) => policy,
            None => implied_rounding_policy.unwrap_or(TaxRoundingPolicy::PerLine),
        };
        if rounding_policy != TaxRoundingPolicy::PerLine {
            apply_group_rounding(&mut working, rounding_policy)?;
        }

        let mut lines = Vec::with_capacity(working.len());
        let mut subtotal_net = zero.clone();
        let mut tax_total = zero.clone();
        let mut gross_total = zero.clone();
        let mut rounding_total = zero.clone();
        let mut legal_mentions: Vec<String> = Vec::new();
        let mut jurisdiction_map: BTreeMap<(String, String, String), (Money, Money)> =
            BTreeMap::new();
        for w in &working {
            if let Some(m) = &w.legal_mention {
                if !legal_mentions.iter().any(|x| x == m) {
                    legal_mentions.push(m.clone());
                }
            }
            let base_m = Money::new(w.base, currency.clone());
            let tax_m = Money::new(w.tax, currency.clone());
            let gross_minor = if w.inclusive {
                w.gross
            } else {
                w.base
                    .checked_add(w.tax)
                    .ok_or_else(|| TaxError::Calculation("gross amount out of range".into()))?
            };
            let gross_m = Money::new(gross_minor, currency.clone());
            subtotal_net = add_money(&subtotal_net, &base_m)?;
            tax_total = add_money(&tax_total, &tax_m)?;
            gross_total = add_money(&gross_total, &gross_m)?;
            rounding_total = add_money(
                &rounding_total,
                &Money::new(w.rounding_adjustment, currency.clone()),
            )?;
            if w.components.is_empty() {
                let key = (
                    w.rule
                        .as_ref()
                        .map(|r| r.jurisdiction.country.clone())
                        .unwrap_or_else(|| "Unresolved".into()),
                    "country".to_string(),
                    w.treatment.as_str().to_string(),
                );
                let entry = jurisdiction_map
                    .entry(key)
                    .or_insert_with(|| (zero.clone(), zero.clone()));
                entry.0 = add_money(&entry.0, &base_m)?;
                entry.1 = add_money(&entry.1, &tax_m)?;
            } else {
                for c in &w.components {
                    let key = (
                        c.authority.clone(),
                        c.level.as_str().to_string(),
                        w.treatment.as_str().to_string(),
                    );
                    let entry = jurisdiction_map
                        .entry(key)
                        .or_insert_with(|| (zero.clone(), zero.clone()));
                    entry.0 = add_money(&entry.0, &Money::new(c.base, currency.clone()))?;
                    entry.1 = add_money(&entry.1, &Money::new(c.tax, currency.clone()))?;
                }
            }
            lines.push(TaxLineAssessment {
                line_id: w.request_line.id.clone(),
                description: w.request_line.description.clone(),
                treatment: w.treatment,
                pricing_behavior: w.pricing,
                included_in_price: w.inclusive,
                base: base_m,
                tax: tax_m,
                gross: gross_m,
                rounding_adjustment: Money::new(w.rounding_adjustment, currency.clone()),
                rate_e8: w.line_rate_e8,
                exemption_id: w.exemption_id,
                legal_mention: w.legal_mention.clone(),
                components: w
                    .components
                    .iter()
                    .map(|c| TaxLineComponent {
                        authority: c.authority.clone(),
                        level: c.level,
                        treatment: w.treatment,
                        base_kind: c.base_kind,
                        rate_e8: c.rate_e8,
                        base: Money::new(c.base, currency.clone()),
                        tax: Money::new(c.tax, currency.clone()),
                    })
                    .collect(),
            });
        }
        let jurisdictions = jurisdiction_map
            .into_iter()
            .map(
                |((authority, level, treatment), (base, tax))| TaxJurisdictionTotal {
                    authority,
                    level: level.parse().unwrap_or(TaxJurisdictionLevel::Country),
                    treatment: treatment.parse().unwrap_or(TaxTreatment::Standard),
                    base,
                    tax,
                },
            )
            .collect();
        let status = if !missing_facts.is_empty() {
            TaxStatus::NeedsReview
        } else if self.snapshot.content_hash.is_empty() {
            TaxStatus::Estimated
        } else {
            TaxStatus::Final
        };
        Ok(TaxAssessment {
            status,
            currency,
            lines,
            jurisdictions,
            missing_facts,
            legal_mentions,
            subtotal_net,
            tax_total,
            gross_total,
            rounding_adjustment: rounding_total,
            rounding_policy,
            provider: "table".into(),
            release_id: self.snapshot.release_id,
            release_hash: Some(self.snapshot.content_hash.clone()),
            is_credit: false,
        })
    }

    fn match_rule(
        &self,
        request: &TaxRequest,
        line: &TaxRequestLine,
        place_country: &str,
        place_region: Option<&str>,
        customer_type: CustomerType,
        cross_border: bool,
    ) -> RuleMatch {
        let mut matches: Vec<&TaxRule> = self
            .snapshot
            .rules
            .iter()
            .filter(|rule| {
                if !effective_date(request.tax_point, rule.effective_from, rule.effective_to) {
                    return false;
                }
                if rule.jurisdiction.country != place_country {
                    return false;
                }
                if let Some(region) = &rule.jurisdiction.region {
                    if place_region.map(|r| r.to_ascii_uppercase()).as_deref()
                        != Some(region.to_ascii_uppercase().as_str())
                    {
                        return false;
                    }
                }
                if rule.customer_type != CustomerType::Any && rule.customer_type != customer_type {
                    return false;
                }
                if rule.requires_cross_border && !cross_border {
                    return false;
                }
                if let Some(requested) = rule.requested_treatment {
                    if requested != line.tax_code.default_treatment {
                        return false;
                    }
                }
                if let Some(category) = &rule.code_category {
                    if category != &line.tax_code.category {
                        return false;
                    }
                }
                true
            })
            .collect();
        matches.sort_by_key(|r| std::cmp::Reverse(r.priority));
        let Some(first) = matches.first() else {
            return RuleMatch::None;
        };
        if matches.len() > 1 && matches[1].priority == first.priority {
            return RuleMatch::None;
        }
        let jurisdiction = &first.jurisdiction;
        if jurisdiction.county.is_some()
            || jurisdiction.city.is_some()
            || jurisdiction.district.is_some()
        {
            return RuleMatch::LocalityUnsupported;
        }
        RuleMatch::Matched(Box::new((*first).clone()))
    }
}

impl TaxProvider for TableTaxProvider {
    fn name(&self) -> &str {
        "table"
    }

    fn assess(
        &self,
        request: &TaxRequest,
    ) -> impl Future<Output = Result<TaxAssessment, TaxError>> + Send {
        let result = self.calculate(request);
        std::future::ready(result)
    }
}

enum RuleMatch {
    Matched(Box<TaxRule>),
    LocalityUnsupported,
    None,
}

#[derive(Clone)]
struct ComponentWorking {
    authority: String,
    level: TaxJurisdictionLevel,
    base_kind: TaxBaseKind,
    rate_e8: i64,
    base: i64,
    tax: i64,
}

struct WorkingLine<'a> {
    request_line: &'a TaxRequestLine,
    rule: Option<TaxRule>,
    pricing: TaxPricingBehavior,
    inclusive: bool,
    gross: i64,
    base: i64,
    tax: i64,
    components: Vec<ComponentWorking>,
    treatment: TaxTreatment,
    exemption_id: Option<Uuid>,
    legal_mention: Option<String>,
    line_rate_e8: i64,
    rounding_adjustment: i64,
}

fn apply_group_rounding(
    lines: &mut [WorkingLine<'_>],
    policy: TaxRoundingPolicy,
) -> Result<(), TaxError> {
    debug_assert!(policy == TaxRoundingPolicy::PerGroup);
    let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (idx, line) in lines.iter().enumerate() {
        let Some(rule) = line.rule.as_ref() else {
            continue;
        };
        if line.components.is_empty() {
            continue;
        }
        if line
            .components
            .iter()
            .any(|c| c.base_kind == TaxBaseKind::NetPlusPrior)
        {
            return Err(TaxError::InvalidRequest(
                "per_group rounding does not support net_plus_prior components".into(),
            ));
        }
        let key = format!("{}:{:?}:{}", rule.id, line.treatment, line.inclusive);
        groups.entry(key).or_default().push(idx);
    }
    for indices in groups.values() {
        if indices.len() < 2 {
            continue;
        }
        let first = &lines[indices[0]];
        if first.components.is_empty() || first.rule.is_none() {
            continue;
        }
        let inclusive = first.inclusive;
        let rate_count = first.components.len();
        let rates: Vec<i64> = first.components.iter().map(|c| c.rate_e8).collect();
        let total_rate: i64 = rates.iter().sum();
        if inclusive {
            let total_gross: i128 = indices.iter().map(|i| lines[*i].gross as i128).sum();
            let total_tax_i128 = div_half_even(
                total_gross * total_rate as i128,
                RATE_SCALE + total_rate as i128,
            );
            let total_net = i64::try_from(total_gross - total_tax_i128)
                .map_err(|_| TaxError::Calculation("amount out of range".into()))?;
            let net_numerators: Vec<i128> = indices
                .iter()
                .map(|i| lines[*i].gross as i128 * RATE_SCALE)
                .collect();
            // Split a gross group into net shares by largest remainder over
            // each line's exact net quota (gross * scale / (scale + rate));
            // each line's net is the floor or ceiling of its exact net, and
            // the line tax is the gross remainder. Equal remainders break to
            // the lowest index.
            let allocated_net =
                allocate_exact(total_net, &net_numerators, RATE_SCALE + total_rate as i128);
            for (pos, &idx) in indices.iter().enumerate() {
                let old_tax = lines[idx].tax;
                let gross = lines[idx].gross;
                let net = allocated_net[pos];
                let line_tax = gross - net;
                lines[idx].base = net;
                lines[idx].tax = line_tax;
                let comp_weights: Vec<i128> = rates.iter().map(|r| *r as i128).collect();
                let comp_taxes = allocate_proportional(line_tax, &comp_weights);
                for (ci, c) in lines[idx].components.iter_mut().enumerate() {
                    c.base = net;
                    c.tax = comp_taxes.get(ci).copied().unwrap_or(0);
                }
                lines[idx].rounding_adjustment = line_tax.saturating_sub(old_tax);
            }
        } else {
            let mut comp_totals: Vec<Vec<i64>> = Vec::with_capacity(rate_count);
            for rate in &rates {
                let nums: Vec<i128> = indices
                    .iter()
                    .map(|i| lines[*i].base as i128 * *rate as i128)
                    .collect();
                let sum: i128 = nums.iter().sum();
                let rounded = div_half_even(sum, RATE_SCALE) as i64;
                comp_totals.push(allocate_exact(rounded, &nums, RATE_SCALE));
            }
            for (pos, &idx) in indices.iter().enumerate() {
                let old_tax = lines[idx].tax;
                let net = lines[idx].base;
                let mut line_tax = 0_i64;
                for (ci, totals) in comp_totals.iter().enumerate() {
                    let t = totals.get(pos).copied().unwrap_or(0);
                    line_tax = line_tax.saturating_add(t);
                    if let Some(c) = lines[idx].components.get_mut(ci) {
                        c.base = net;
                        c.tax = t;
                    }
                }
                lines[idx].tax = line_tax;
                lines[idx].rounding_adjustment = line_tax.saturating_sub(old_tax);
            }
        }
    }
    Ok(())
}

#[derive(Clone)]
struct LineCalc {
    base: i64,
    tax: i64,
    components: Vec<ComponentWorking>,
}

fn calculate_line(
    gross: i64,
    inclusive: bool,
    rates: &[TaxRateComponent],
) -> Result<LineCalc, TaxError> {
    let mut sorted = rates.to_vec();
    sorted.sort_by_key(|r| r.component_order);
    let mut components: Vec<ComponentWorking> = Vec::with_capacity(sorted.len());
    if inclusive {
        let all_parallel = sorted.iter().all(|r| r.base_kind == TaxBaseKind::Net);
        let total_rate: i128 = sorted.iter().map(|r| r.rate_e8 as i128).sum();
        if all_parallel && total_rate >= 0 {
            let net = div_half_even(gross as i128 * RATE_SCALE, RATE_SCALE + total_rate) as i64;
            let tax = gross - net;
            let weights: Vec<i128> = sorted.iter().map(|r| r.rate_e8 as i128).collect();
            let comp_taxes = allocate_proportional(tax, &weights);
            for (idx, r) in sorted.iter().enumerate() {
                components.push(ComponentWorking {
                    authority: r.authority.clone(),
                    level: r.level,
                    base_kind: r.base_kind,
                    rate_e8: r.rate_e8,
                    base: net,
                    tax: comp_taxes.get(idx).copied().unwrap_or(0),
                });
            }
            return Ok(LineCalc {
                base: net,
                tax,
                components,
            });
        }
        // Compound components: each rate applies to net (or net plus the prior
        // components' tax), so the total factor is ordered, not a sum of rates.
        // D = 1 + total factor evolves exactly:
        //   Net: D += r/S;  NetPlusPrior: D *= 1 + r/S;  net = gross / D.
        // Use arbitrary-width unsigned integers for the ordered factor so long
        // component lists do not overflow a fixed-width rational.
        let scale = RATE_SCALE as u64;
        let mut d_num = BigUint::from_u64(1);
        let mut d_den = BigUint::from_u64(1);
        for r in &sorted {
            let rate = u64::try_from(r.rate_e8).map_err(|_| {
                TaxError::Calculation(
                    "negative rate is not supported in compound assessment".into(),
                )
            })?;
            match r.base_kind {
                TaxBaseKind::Net => {
                    let scaled = d_num.mul_u64(scale);
                    let extra = d_den.mul_u64(rate);
                    d_num = scaled.add(&extra);
                    d_den = d_den.mul_u64(scale);
                }
                TaxBaseKind::NetPlusPrior => {
                    let factor = scale
                        .checked_add(rate)
                        .ok_or_else(|| TaxError::Calculation("arithmetic overflow".into()))?;
                    d_num = d_num.mul_u64(factor);
                    d_den = d_den.mul_u64(scale);
                }
            }
        }
        let gross_u64 = u64::try_from(gross)
            .map_err(|_| TaxError::Calculation("negative gross amount".into()))?;
        let numer = d_den.mul_u64(gross_u64);
        let net = i64::try_from(div_half_even_big(&numer, &d_num, gross_u64)?)
            .map_err(|_| TaxError::Calculation("amount out of range".into()))?;
        let mut prior_tax = 0_i64;
        for r in &sorted {
            let base = match r.base_kind {
                TaxBaseKind::Net => net,
                TaxBaseKind::NetPlusPrior => net
                    .checked_add(prior_tax)
                    .ok_or_else(|| TaxError::Calculation("arithmetic overflow".into()))?,
            };
            let t = mul_div_half_even(base, r.rate_e8, RATE_SCALE as i64)?;
            prior_tax = prior_tax
                .checked_add(t)
                .ok_or_else(|| TaxError::Calculation("arithmetic overflow".into()))?;
            components.push(ComponentWorking {
                authority: r.authority.clone(),
                level: r.level,
                base_kind: r.base_kind,
                rate_e8: r.rate_e8,
                base,
                tax: t,
            });
        }
        let target_tax = gross
            .checked_sub(net)
            .ok_or_else(|| TaxError::Calculation("inclusive tax amount out of range".into()))?;
        reconcile_component_taxes(net, &mut components, target_tax)?;
        return Ok(LineCalc {
            base: net,
            tax: target_tax,
            components,
        });
    }
    let mut tax = 0_i64;
    let mut prior_tax = 0_i64;
    for r in &sorted {
        let base = match r.base_kind {
            TaxBaseKind::Net => gross,
            TaxBaseKind::NetPlusPrior => gross.saturating_add(prior_tax),
        };
        let t = mul_div_half_even(base, r.rate_e8, RATE_SCALE as i64)?;
        prior_tax = prior_tax.saturating_add(t);
        tax = tax.saturating_add(t);
        components.push(ComponentWorking {
            authority: r.authority.clone(),
            level: r.level,
            base_kind: r.base_kind,
            rate_e8: r.rate_e8,
            base,
            tax: t,
        });
    }
    Ok(LineCalc {
        base: gross,
        tax,
        components,
    })
}

/// Reconcile independently rounded compound component taxes with the exact
/// inclusive tax total. Positive residuals go to the last component; negative
/// residuals spill backward only as far as each component's nonnegative tax
/// allows, then bases are recomputed from the final component taxes.
fn reconcile_component_taxes(
    net: i64,
    components: &mut [ComponentWorking],
    target_tax: i64,
) -> Result<(), TaxError> {
    if target_tax < 0 {
        return Err(TaxError::Calculation(
            "inclusive tax total cannot be negative".into(),
        ));
    }
    let mut rounded_total = 0_i64;
    for c in components.iter() {
        if c.tax < 0 {
            return Err(TaxError::Calculation(
                "negative component tax cannot be reconciled".into(),
            ));
        }
        rounded_total = rounded_total
            .checked_add(c.tax)
            .ok_or_else(|| TaxError::Calculation("arithmetic overflow".into()))?;
    }
    let residual = target_tax
        .checked_sub(rounded_total)
        .ok_or_else(|| TaxError::Calculation("arithmetic overflow".into()))?;
    if residual > 0 {
        let Some(last) = components.last_mut() else {
            return Err(TaxError::Calculation(
                "component taxes cannot be reconciled".into(),
            ));
        };
        last.tax = last
            .tax
            .checked_add(residual)
            .ok_or_else(|| TaxError::Calculation("arithmetic overflow".into()))?;
    } else if residual < 0 {
        let mut remaining = residual
            .checked_abs()
            .ok_or_else(|| TaxError::Calculation("arithmetic overflow".into()))?;
        for c in components.iter_mut().rev() {
            if remaining == 0 {
                break;
            }
            let take = c.tax.min(remaining);
            c.tax -= take;
            remaining -= take;
        }
        if remaining != 0 {
            return Err(TaxError::Calculation(
                "component taxes cannot be reconciled without a negative component".into(),
            ));
        }
    }
    let mut prior_tax = 0_i64;
    for c in components.iter_mut() {
        c.base = match c.base_kind {
            TaxBaseKind::Net => net,
            TaxBaseKind::NetPlusPrior => net
                .checked_add(prior_tax)
                .ok_or_else(|| TaxError::Calculation("arithmetic overflow".into()))?,
        };
        prior_tax = prior_tax
            .checked_add(c.tax)
            .ok_or_else(|| TaxError::Calculation("arithmetic overflow".into()))?;
    }
    Ok(())
}

fn effective_date(date: NaiveDate, from: Option<NaiveDate>, to: Option<NaiveDate>) -> bool {
    from.map(|f| date >= f).unwrap_or(true) && to.map(|t| date <= t).unwrap_or(true)
}

fn seller_registered(
    seller: &TaxSellerProfile,
    country: &str,
    region: Option<&str>,
    date: NaiveDate,
) -> bool {
    let reg = seller.registrations.iter().any(|r| {
        r.active
            && r.country.eq_ignore_ascii_case(country)
            && (r.region.is_none()
                || region.is_some_and(|reg| {
                    r.region
                        .as_deref()
                        .is_some_and(|rr| rr.eq_ignore_ascii_case(reg))
                }))
            && effective_date(date, r.effective_from, r.effective_to)
    });
    if reg {
        return true;
    }
    seller.nexus.iter().any(|n| {
        n.active
            && n.country.eq_ignore_ascii_case(country)
            && (n.region.is_none()
                || region.is_some_and(|reg| {
                    n.region
                        .as_deref()
                        .is_some_and(|nr| nr.eq_ignore_ascii_case(reg))
                }))
    })
}

fn find_valid_exemption<'a>(
    customer: Option<&'a TaxCustomerProfile>,
    country: &str,
    region: Option<&str>,
    tax_point: NaiveDate,
) -> Option<&'a TaxExemption> {
    customer?.exemptions.iter().find(|e| {
        !e.voided
            && e.status.eq_ignore_ascii_case("verified")
            && e.jurisdiction_country.eq_ignore_ascii_case(country)
            && (e.jurisdiction_region.is_none()
                || region.is_some_and(|reg| {
                    e.jurisdiction_region
                        .as_deref()
                        .is_some_and(|er| er.eq_ignore_ascii_case(reg))
                }))
            && e.issued_on.map(|d| d <= tax_point).unwrap_or(true)
            && e.expires_on.map(|d| tax_point <= d).unwrap_or(true)
    })
}

fn add_money(a: &Money, b: &Money) -> Result<Money, TaxError> {
    a.checked_add(b)
        .map_err(|e| TaxError::Calculation(e.to_string()))
}

fn mul_div_half_even(a: i64, b: i64, denom: i64) -> Result<i64, TaxError> {
    if denom == 0 {
        return Err(TaxError::Calculation("division by zero".into()));
    }
    let num = (a as i128)
        .checked_mul(b as i128)
        .ok_or_else(|| TaxError::Calculation("arithmetic overflow".into()))?;
    let q = div_half_even(num, denom as i128);
    i64::try_from(q).map_err(|_| TaxError::Calculation("amount out of range".into()))
}

/// Minimal little-endian unsigned big integer for exact compound factors.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct BigUint {
    limbs: Vec<u64>,
}

impl BigUint {
    fn from_u64(value: u64) -> Self {
        if value == 0 {
            Self { limbs: Vec::new() }
        } else {
            Self { limbs: vec![value] }
        }
    }

    fn is_zero(&self) -> bool {
        self.limbs.is_empty()
    }

    fn normalize(&mut self) {
        while self.limbs.last() == Some(&0) {
            self.limbs.pop();
        }
    }

    fn mul_u64(&self, factor: u64) -> Self {
        if factor == 0 || self.is_zero() {
            return Self::default();
        }
        let mut out = Vec::with_capacity(self.limbs.len() + 1);
        let mut carry = 0_u128;
        for &limb in &self.limbs {
            let product = limb as u128 * factor as u128 + carry;
            out.push(product as u64);
            carry = product >> 64;
        }
        if carry > 0 {
            out.push(carry as u64);
        }
        Self { limbs: out }
    }

    fn add(&self, other: &Self) -> Self {
        let len = self.limbs.len().max(other.limbs.len());
        let mut out = Vec::with_capacity(len + 1);
        let mut carry = 0_u128;
        for idx in 0..len {
            let left = *self.limbs.get(idx).unwrap_or(&0) as u128;
            let right = *other.limbs.get(idx).unwrap_or(&0) as u128;
            let sum = left + right + carry;
            out.push(sum as u64);
            carry = sum >> 64;
        }
        if carry > 0 {
            out.push(carry as u64);
        }
        Self { limbs: out }
    }

    fn cmp_big(&self, other: &Self) -> std::cmp::Ordering {
        if self.limbs.len() != other.limbs.len() {
            return self.limbs.len().cmp(&other.limbs.len());
        }
        for idx in (0..self.limbs.len()).rev() {
            match self.limbs[idx].cmp(&other.limbs[idx]) {
                std::cmp::Ordering::Equal => continue,
                ordering => return ordering,
            }
        }
        std::cmp::Ordering::Equal
    }

    /// Requires `self >= other`.
    fn sub(&self, other: &Self) -> Self {
        let mut out = Vec::with_capacity(self.limbs.len());
        let mut borrow = 0_i128;
        for (idx, &limb) in self.limbs.iter().enumerate() {
            let left = limb as i128;
            let right = *other.limbs.get(idx).unwrap_or(&0) as i128;
            let diff = left - right - borrow;
            if diff < 0 {
                out.push((diff + (1_i128 << 64)) as u64);
                borrow = 1;
            } else {
                out.push(diff as u64);
                borrow = 0;
            }
        }
        let mut result = Self { limbs: out };
        result.normalize();
        result
    }
}

fn div_half_even_big(numer: &BigUint, denom: &BigUint, max_quotient: u64) -> Result<u64, TaxError> {
    if denom.is_zero() {
        return Err(TaxError::Calculation("division by zero".into()));
    }
    if numer.is_zero() {
        return Ok(0);
    }
    let mut low = 0_u64;
    let mut high = max_quotient;
    while low < high {
        let mid = low + (high - low).div_ceil(2);
        if denom.mul_u64(mid).cmp_big(numer) != std::cmp::Ordering::Greater {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    let remainder = numer.sub(&denom.mul_u64(low));
    let twice = remainder.mul_u64(2);
    let ordering = twice.cmp_big(denom);
    let round_up = ordering == std::cmp::Ordering::Greater
        || (ordering == std::cmp::Ordering::Equal && low % 2 == 1);
    if round_up {
        low.checked_add(1)
            .ok_or_else(|| TaxError::Calculation("amount out of range".into()))
    } else {
        Ok(low)
    }
}

fn div_half_even(numer: i128, denom: i128) -> i128 {
    if denom == 0 {
        return 0;
    }
    let negative = (numer < 0) ^ (denom < 0);
    let n = numer.unsigned_abs();
    let d = denom.unsigned_abs();
    let mut q = n / d;
    let r = n % d;
    let twice = r.saturating_mul(2);
    if twice > d || (twice == d && q % 2 == 1) {
        q = q.saturating_add(1);
    }
    if negative {
        -(q as i128)
    } else {
        q as i128
    }
}

/// Distribute `total` over non-negative weights proportionally, using the
/// same floor/remainder ordering as [`allocate_exact`].
fn allocate_proportional(total: i64, weights: &[i128]) -> Vec<i64> {
    if weights.is_empty() {
        return Vec::new();
    }
    let sum: i128 = weights.iter().map(|w| w.abs()).sum();
    if sum == 0 {
        return vec![0; weights.len()];
    }
    let factor = total.unsigned_abs() as i128;
    let scaled: Vec<i128> = weights
        .iter()
        .map(|w| w.abs().saturating_mul(factor))
        .collect();
    allocate_exact(total, &scaled, sum)
}

fn allocate_exact(total: i64, numerators: &[i128], denom: i128) -> Vec<i64> {
    let n = numerators.len();
    if n == 0 {
        return Vec::new();
    }
    let sign = if total < 0 { -1_i64 } else { 1_i64 };
    let abs_total = total.unsigned_abs() as i128;
    let mut floors = vec![0_i128; n];
    let mut rems = vec![0_i128; n];
    let mut sum_floors = 0_i128;
    let d = if denom == 0 { 1 } else { denom.abs() };
    for (i, num) in numerators.iter().enumerate() {
        let abs_num = num.abs();
        let q = abs_num / d;
        let r = abs_num % d;
        floors[i] = q;
        rems[i] = r;
        sum_floors += q;
    }
    let mut remaining = abs_total - sum_floors;
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&a, &b| rems[b].cmp(&rems[a]).then(a.cmp(&b)));
    let mut out: Vec<i64> = floors.iter().map(|v| *v as i64).collect();
    for idx in order {
        if remaining <= 0 {
            break;
        }
        out[idx] = out[idx].saturating_add(1);
        remaining -= 1;
    }
    for v in &mut out {
        *v *= sign;
    }
    out
}

#[allow(dead_code)]
fn _rate_scale_is_used() -> i128 {
    RATE_SCALE
}
