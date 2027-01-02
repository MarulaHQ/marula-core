//! Tax foundation (issue #426): pure domain model, deterministic table
//! engine, offline tax-ID validators and starter release data.

pub mod engine;
pub mod ids;
pub mod starter;
pub mod types;

#[cfg(test)]
mod conformance;

pub use engine::{TableTaxProvider, TaxProvider};
pub use ids::{validate_tax_id, TaxIdType};
pub use starter::{release_content_hash, starter_codes, starter_releases, StarterRelease};
pub use types::*;

use uuid::Uuid;

/// Result of the documented sale tax-code precedence:
/// explicit line override → product default → client default → needs_review.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SaleTaxCodeResolution {
    Resolved { tax_code_id: Uuid, source: String },
    NeedsReview { reason: String },
}

pub fn resolve_sale_tax_code(
    line_override: Option<Uuid>,
    product_default: Option<Uuid>,
    client_default: Option<Uuid>,
) -> SaleTaxCodeResolution {
    if let Some(id) = line_override {
        return SaleTaxCodeResolution::Resolved {
            tax_code_id: id,
            source: "line_override".into(),
        };
    }
    if let Some(id) = product_default {
        return SaleTaxCodeResolution::Resolved {
            tax_code_id: id,
            source: "product_default".into(),
        };
    }
    if let Some(id) = client_default {
        return SaleTaxCodeResolution::Resolved {
            tax_code_id: id,
            source: "client_default".into(),
        };
    }
    SaleTaxCodeResolution::NeedsReview {
        reason: "no sale tax code on the line, product or client".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::money::{CurrencyCode, Money};
    use chrono::NaiveDate;

    fn usd() -> CurrencyCode {
        CurrencyCode::new("USD").unwrap()
    }

    fn snapshot(rules: Vec<TaxRule>) -> TaxTableSnapshot {
        let hash = release_content_hash(&rules);
        TaxTableSnapshot {
            release_id: Some(Uuid::from_u128(1)),
            label: "test".into(),
            content_hash: hash,
            rules,
            operator_verify_required: false,
            source_notes: None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn rule(
        id: u128,
        country: &str,
        treatment: TaxTreatment,
        requested: Option<TaxTreatment>,
        customer_type: CustomerType,
        priority: i32,
        cross_border: bool,
        rates: Vec<TaxRateComponent>,
    ) -> TaxRule {
        TaxRule {
            id: Uuid::from_u128(id),
            jurisdiction: TaxJurisdiction::country(country),
            customer_type,
            requested_treatment: requested,
            treatment,
            priority,
            effective_from: Some(NaiveDate::from_ymd_opt(2020, 1, 1).unwrap()),
            effective_to: None,
            requires_cross_border: cross_border,
            code_category: None,
            legal_mention: None,
            rates,
        }
    }

    fn comp(order: i32, base_kind: TaxBaseKind, rate_e8: i64) -> TaxRateComponent {
        TaxRateComponent {
            authority: format!("auth{order}"),
            level: TaxJurisdictionLevel::Country,
            component_order: order,
            base_kind,
            rate_e8,
            effective_from: Some(NaiveDate::from_ymd_opt(2020, 1, 1).unwrap()),
            effective_to: None,
            rounding_policy: TaxRoundingPolicy::PerLine,
        }
    }

    fn seller(country: &str) -> TaxSellerProfile {
        TaxSellerProfile {
            legal_name: Some("Seller".into()),
            country: Some(country.into()),
            region: None,
            registrations: vec![TaxRegistration {
                kind: "vat".into(),
                country: country.into(),
                region: None,
                scheme: None,
                active: true,
                effective_from: Some(NaiveDate::from_ymd_opt(2020, 1, 1).unwrap()),
                effective_to: None,
            }],
            nexus: Vec::new(),
        }
    }

    fn line(code: &str, treatment: TaxTreatment, pricing: TaxPricingBehavior) -> TaxRequestLine {
        TaxRequestLine {
            id: "l1".into(),
            description: "Line".into(),
            quantity_milli: 1000,
            unit_amount_minor: 10_000,
            tax_code: TaxCodeRef {
                id: Some(Uuid::from_u128(50)),
                code: code.into(),
                category: "services".into(),
                default_treatment: treatment,
                default_pricing_behavior: pricing,
            },
            pricing_behavior: pricing,
            discount_minor: 0,
        }
    }

    fn request(
        seller: TaxSellerProfile,
        customer: Option<TaxCustomerProfile>,
        lines: Vec<TaxRequestLine>,
    ) -> TaxRequest {
        TaxRequest {
            document_kind: TaxDocumentKind::Invoice,
            document_id: Some(Uuid::from_u128(2)),
            currency: usd(),
            tax_point: NaiveDate::from_ymd_opt(2026, 12, 31).unwrap(),
            seller,
            customer,
            ship_to: None,
            lines,
            source_assessment: None,
            rounding_policy: None,
        }
    }

    #[test]
    fn exclusive_and_inclusive_standard() {
        let rules = vec![
            rule(
                10,
                "DE",
                TaxTreatment::Standard,
                Some(TaxTreatment::Standard),
                CustomerType::Any,
                10,
                false,
                vec![comp(1, TaxBaseKind::Net, 20_000_000)],
            ),
            rule(
                11,
                "DE",
                TaxTreatment::Zero,
                Some(TaxTreatment::Zero),
                CustomerType::Any,
                10,
                false,
                vec![],
            ),
        ];
        let provider = TableTaxProvider::new(snapshot(rules));
        let customer = Some(TaxCustomerProfile {
            country: Some("DE".into()),
            is_business: false,
            ..Default::default()
        });

        let excl = provider
            .calculate(&request(
                seller("DE"),
                customer.clone(),
                vec![line(
                    "standard",
                    TaxTreatment::Standard,
                    TaxPricingBehavior::Exclusive,
                )],
            ))
            .unwrap();
        assert_eq!(excl.status, TaxStatus::Final);
        assert_eq!(excl.subtotal_net.minor, 10_000);
        assert_eq!(excl.tax_total.minor, 2_000);
        assert_eq!(excl.gross_total.minor, 12_000);
        assert_eq!(excl.lines[0].base, Money::new(10_000, usd()));

        let mut incl_line = line(
            "standard",
            TaxTreatment::Standard,
            TaxPricingBehavior::Inclusive,
        );
        incl_line.unit_amount_minor = 12_000;
        let incl = provider
            .calculate(&request(seller("DE"), customer, vec![incl_line]))
            .unwrap();
        assert_eq!(incl.subtotal_net.minor, 10_000);
        assert_eq!(incl.tax_total.minor, 2_000);
        assert_eq!(incl.gross_total.minor, 12_000);
    }

    #[test]
    fn parallel_and_compound_components() {
        let parallel = vec![rule(
            20,
            "CA",
            TaxTreatment::Standard,
            Some(TaxTreatment::Standard),
            CustomerType::Any,
            10,
            false,
            vec![
                comp(1, TaxBaseKind::Net, 5_000_000),
                comp(2, TaxBaseKind::Net, 7_000_000),
            ],
        )];
        let provider = TableTaxProvider::new(snapshot(parallel));
        let customer = Some(TaxCustomerProfile {
            country: Some("CA".into()),
            ..Default::default()
        });
        let assessment = provider
            .calculate(&request(
                seller("CA"),
                customer.clone(),
                vec![line(
                    "standard",
                    TaxTreatment::Standard,
                    TaxPricingBehavior::Exclusive,
                )],
            ))
            .unwrap();
        assert_eq!(assessment.tax_total.minor, 1_200);
        assert_eq!(assessment.lines[0].components.len(), 2);
        assert_eq!(assessment.lines[0].components[0].tax.minor, 500);
        assert_eq!(assessment.lines[0].components[1].tax.minor, 700);

        let compound = vec![rule(
            21,
            "CA",
            TaxTreatment::Standard,
            Some(TaxTreatment::Standard),
            CustomerType::Any,
            10,
            false,
            vec![
                comp(1, TaxBaseKind::Net, 10_000_000),
                comp(2, TaxBaseKind::NetPlusPrior, 5_000_000),
            ],
        )];
        let provider = TableTaxProvider::new(snapshot(compound));
        let assessment = provider
            .calculate(&request(
                seller("CA"),
                customer,
                vec![line(
                    "standard",
                    TaxTreatment::Standard,
                    TaxPricingBehavior::Exclusive,
                )],
            ))
            .unwrap();
        // 10% of 10000 = 1000; 5% of 11000 = 550 => 1550.
        assert_eq!(assessment.tax_total.minor, 1_550);
        assert_eq!(assessment.lines[0].components[1].base.minor, 11_000);
    }

    #[test]
    fn group_rounding_allocates_odd_cents() {
        let rules = vec![rule(
            30,
            "DE",
            TaxTreatment::Standard,
            Some(TaxTreatment::Standard),
            CustomerType::Any,
            10,
            false,
            vec![comp(1, TaxBaseKind::Net, 20_000_000)],
        )];
        let provider = TableTaxProvider::new(snapshot(rules));
        let customer = Some(TaxCustomerProfile {
            country: Some("DE".into()),
            ..Default::default()
        });
        let mk = |id: &str| TaxRequestLine {
            id: id.into(),
            description: id.into(),
            quantity_milli: 1000,
            unit_amount_minor: 1,
            tax_code: TaxCodeRef {
                id: None,
                code: "standard".into(),
                category: "services".into(),
                default_treatment: TaxTreatment::Standard,
                default_pricing_behavior: TaxPricingBehavior::Exclusive,
            },
            pricing_behavior: TaxPricingBehavior::Exclusive,
            discount_minor: 0,
        };
        let mut req = request(seller("DE"), customer, vec![mk("a"), mk("b"), mk("c")]);
        req.rounding_policy = Some(TaxRoundingPolicy::PerGroup);
        let assessment = provider.calculate(&req).unwrap();
        assert_eq!(assessment.subtotal_net.minor, 3);
        assert_eq!(
            assessment.tax_total.minor, 1,
            "0.6 rounded across the group"
        );
        assert_eq!(assessment.lines.iter().map(|l| l.tax.minor).sum::<i64>(), 1);
    }

    #[test]
    fn reverse_charge_and_needs_review() {
        let rules = vec![
            rule(
                40,
                "FR",
                TaxTreatment::Standard,
                Some(TaxTreatment::Standard),
                CustomerType::Any,
                10,
                false,
                vec![comp(1, TaxBaseKind::Net, 20_000_000)],
            ),
            rule(
                41,
                "FR",
                TaxTreatment::ReverseCharge,
                None,
                CustomerType::B2b,
                100,
                true,
                vec![],
            ),
        ];
        let provider = TableTaxProvider::new(snapshot(rules));
        let customer = Some(TaxCustomerProfile {
            country: Some("FR".into()),
            is_business: true,
            tax_id: Some("FR12345678901".into()),
            tax_id_valid: true,
            ..Default::default()
        });
        let assessment = provider
            .calculate(&request(
                seller("DE"),
                customer.clone(),
                vec![line(
                    "standard",
                    TaxTreatment::Standard,
                    TaxPricingBehavior::Exclusive,
                )],
            ))
            .unwrap();
        assert_eq!(assessment.lines[0].treatment, TaxTreatment::ReverseCharge);
        assert_eq!(assessment.tax_total.minor, 0);
        assert!(assessment
            .legal_mentions
            .contains(&"Reverse charge".to_string()));

        let no_rule = provider
            .calculate(&request(
                seller("DE"),
                Some(TaxCustomerProfile {
                    country: Some("US".into()),
                    ..Default::default()
                }),
                vec![line(
                    "standard",
                    TaxTreatment::Standard,
                    TaxPricingBehavior::Exclusive,
                )],
            ))
            .unwrap();
        assert_eq!(no_rule.status, TaxStatus::NeedsReview);
        assert!(no_rule
            .missing_facts
            .iter()
            .any(|f| f.code == "no_tax_rule"));
    }

    #[test]
    fn exempt_requires_verified_certificate_and_credit_negates_source() {
        let rules = vec![
            rule(
                50,
                "US",
                TaxTreatment::Standard,
                Some(TaxTreatment::Standard),
                CustomerType::Any,
                10,
                false,
                vec![comp(1, TaxBaseKind::Net, 8_000_000)],
            ),
            rule(
                51,
                "US",
                TaxTreatment::Exempt,
                Some(TaxTreatment::Exempt),
                CustomerType::Any,
                10,
                false,
                vec![],
            ),
        ];
        let provider = TableTaxProvider::new(snapshot(rules));
        let customer = Some(TaxCustomerProfile {
            country: Some("US".into()),
            exemptions: vec![TaxExemption {
                id: Uuid::from_u128(77),
                jurisdiction_country: "US".into(),
                jurisdiction_region: None,
                scope: None,
                exemption_type: "resale".into(),
                status: "verified".into(),
                issued_on: Some(NaiveDate::from_ymd_opt(2026, 1, 1).unwrap()),
                expires_on: Some(NaiveDate::from_ymd_opt(2027, 1, 1).unwrap()),
                voided: false,
            }],
            ..Default::default()
        });
        let exempt = provider
            .calculate(&request(
                seller("US"),
                customer.clone(),
                vec![line(
                    "exempt",
                    TaxTreatment::Exempt,
                    TaxPricingBehavior::Exclusive,
                )],
            ))
            .unwrap();
        assert_eq!(exempt.lines[0].treatment, TaxTreatment::Exempt);
        assert_eq!(exempt.lines[0].exemption_id, Some(Uuid::from_u128(77)));
        assert_eq!(exempt.tax_total.minor, 0);

        let mut source_req = request(
            seller("US"),
            customer,
            vec![line(
                "standard",
                TaxTreatment::Standard,
                TaxPricingBehavior::Exclusive,
            )],
        );
        source_req.document_kind = TaxDocumentKind::Invoice;
        let source = provider.calculate(&source_req).unwrap();
        let credit_req = TaxRequest {
            document_kind: TaxDocumentKind::CreditNote,
            source_assessment: Some(Box::new(source.clone())),
            lines: vec![],
            ..source_req
        };
        let credit = provider.calculate(&credit_req).unwrap();
        assert!(credit.is_credit);
        assert_eq!(credit.tax_total.minor, -source.tax_total.minor);
        assert_eq!(credit.gross_total.minor, -source.gross_total.minor);
    }

    #[test]
    fn resolver_follows_documented_precedence() {
        let a = Uuid::from_u128(1);
        let b = Uuid::from_u128(2);
        let c = Uuid::from_u128(3);
        assert_eq!(
            resolve_sale_tax_code(Some(a), Some(b), Some(c)),
            SaleTaxCodeResolution::Resolved {
                tax_code_id: a,
                source: "line_override".into()
            }
        );
        assert_eq!(
            resolve_sale_tax_code(None, Some(b), Some(c)),
            SaleTaxCodeResolution::Resolved {
                tax_code_id: b,
                source: "product_default".into()
            }
        );
        assert_eq!(
            resolve_sale_tax_code(None, None, Some(c)),
            SaleTaxCodeResolution::Resolved {
                tax_code_id: c,
                source: "client_default".into()
            }
        );
        assert!(matches!(
            resolve_sale_tax_code(None, None, None),
            SaleTaxCodeResolution::NeedsReview { .. }
        ));
    }

    #[test]
    fn release_hash_is_canonical_and_content_sensitive() {
        let a = rule(
            1,
            "ZA",
            TaxTreatment::Standard,
            Some(TaxTreatment::Standard),
            CustomerType::Any,
            10,
            false,
            vec![comp(1, TaxBaseKind::Net, 15_000_000)],
        );
        let b = rule(
            2,
            "GB",
            TaxTreatment::Standard,
            Some(TaxTreatment::Standard),
            CustomerType::Any,
            10,
            false,
            vec![comp(1, TaxBaseKind::Net, 20_000_000)],
        );
        let mut a_new_id = a.clone();
        a_new_id.id = Uuid::from_u128(99);
        assert_eq!(
            release_content_hash(&[a.clone(), b.clone()]),
            release_content_hash(&[b.clone(), a_new_id])
        );
        let mut changed_rate = a.clone();
        changed_rate.rates[0].rate_e8 = 14_000_000;
        assert_ne!(
            release_content_hash(std::slice::from_ref(&a)),
            release_content_hash(&[changed_rate])
        );
        let mut changed_date = a.clone();
        changed_date.rates[0].effective_to = Some(NaiveDate::from_ymd_opt(2030, 1, 1).unwrap());
        assert_ne!(
            release_content_hash(&[a]),
            release_content_hash(&[changed_date])
        );
    }

    #[test]
    fn inclusive_compound_recovers_net_from_ordered_factors() {
        let rules = vec![rule(
            60,
            "CA",
            TaxTreatment::Standard,
            Some(TaxTreatment::Standard),
            CustomerType::Any,
            10,
            false,
            vec![
                comp(1, TaxBaseKind::Net, 10_000_000),
                comp(2, TaxBaseKind::NetPlusPrior, 5_000_000),
            ],
        )];
        let provider = TableTaxProvider::new(snapshot(rules));
        let customer = Some(TaxCustomerProfile {
            country: Some("CA".into()),
            ..Default::default()
        });
        let mut incl = line(
            "standard",
            TaxTreatment::Standard,
            TaxPricingBehavior::Inclusive,
        );
        incl.unit_amount_minor = 11_550;
        let assessment = provider
            .calculate(&request(seller("CA"), customer, vec![incl]))
            .unwrap();
        assert_eq!(assessment.subtotal_net.minor, 10_000);
        assert_eq!(assessment.tax_total.minor, 1_550);
        assert_eq!(assessment.lines[0].components[0].tax.minor, 1_000);
        assert_eq!(assessment.lines[0].components[1].tax.minor, 550);
    }

    #[test]
    fn inclusive_component_totals_are_proportional() {
        let rules = vec![rule(
            61,
            "CA",
            TaxTreatment::Standard,
            Some(TaxTreatment::Standard),
            CustomerType::Any,
            10,
            false,
            vec![
                comp(1, TaxBaseKind::Net, 5_000_000),
                comp(2, TaxBaseKind::Net, 7_000_000),
            ],
        )];
        let provider = TableTaxProvider::new(snapshot(rules));
        let customer = Some(TaxCustomerProfile {
            country: Some("CA".into()),
            ..Default::default()
        });
        let mut incl = line(
            "standard",
            TaxTreatment::Standard,
            TaxPricingBehavior::Inclusive,
        );
        incl.unit_amount_minor = 11_200;
        let assessment = provider
            .calculate(&request(seller("CA"), customer, vec![incl]))
            .unwrap();
        assert_eq!(assessment.subtotal_net.minor, 10_000);
        assert_eq!(assessment.tax_total.minor, 1_200);
        let comp_sum: i64 = assessment.lines[0]
            .components
            .iter()
            .map(|c| c.tax.minor)
            .sum();
        assert_eq!(comp_sum, 1_200);
    }

    #[test]
    fn group_rounding_records_adjustment_and_separates_pricing_modes() {
        let rules = vec![rule(
            62,
            "DE",
            TaxTreatment::Standard,
            Some(TaxTreatment::Standard),
            CustomerType::Any,
            10,
            false,
            vec![comp(1, TaxBaseKind::Net, 20_000_000)],
        )];
        let provider = TableTaxProvider::new(snapshot(rules));
        let customer = Some(TaxCustomerProfile {
            country: Some("DE".into()),
            ..Default::default()
        });
        let mk = |id: &str, pricing: TaxPricingBehavior, amount: i64| TaxRequestLine {
            id: id.into(),
            description: id.into(),
            quantity_milli: 1000,
            unit_amount_minor: amount,
            tax_code: TaxCodeRef {
                id: None,
                code: "standard".into(),
                category: "services".into(),
                default_treatment: TaxTreatment::Standard,
                default_pricing_behavior: pricing,
            },
            pricing_behavior: pricing,
            discount_minor: 0,
        };
        let mut req = request(
            seller("DE"),
            customer.clone(),
            vec![
                mk("a", TaxPricingBehavior::Exclusive, 1),
                mk("b", TaxPricingBehavior::Exclusive, 1),
                mk("c", TaxPricingBehavior::Exclusive, 1),
            ],
        );
        req.rounding_policy = Some(TaxRoundingPolicy::PerGroup);
        let grouped = provider.calculate(&req).unwrap();
        assert_eq!(grouped.tax_total.minor, 1);
        assert_eq!(grouped.rounding_adjustment.minor, 1);
        assert_eq!(
            grouped
                .lines
                .iter()
                .map(|l| l.rounding_adjustment.minor)
                .sum::<i64>(),
            1
        );

        let mut mixed = request(
            seller("DE"),
            customer,
            vec![
                mk("excl", TaxPricingBehavior::Exclusive, 10_000),
                mk("incl", TaxPricingBehavior::Inclusive, 12_000),
            ],
        );
        mixed.rounding_policy = Some(TaxRoundingPolicy::PerGroup);
        let mixed_assessment = provider.calculate(&mixed).unwrap();
        assert_eq!(mixed_assessment.subtotal_net.minor, 20_000);
        assert_eq!(mixed_assessment.tax_total.minor, 4_000);

        let mut per_doc = req.clone();
        per_doc.rounding_policy = Some(TaxRoundingPolicy::PerDocument);
        assert!(provider.calculate(&per_doc).is_err());
    }

    #[test]
    fn place_of_supply_never_guesses_from_seller_or_customer_region() {
        let rules = vec![
            rule(
                63,
                "CA",
                TaxTreatment::Standard,
                Some(TaxTreatment::Standard),
                CustomerType::Any,
                10,
                false,
                vec![comp(1, TaxBaseKind::Net, 5_000_000)],
            ),
            TaxRule {
                id: Uuid::from_u128(64),
                jurisdiction: TaxJurisdiction {
                    country: "CA".into(),
                    region: Some("ON".into()),
                    county: None,
                    city: None,
                    district: None,
                },
                customer_type: CustomerType::Any,
                requested_treatment: Some(TaxTreatment::Standard),
                treatment: TaxTreatment::Standard,
                priority: 20,
                effective_from: Some(NaiveDate::from_ymd_opt(2020, 1, 1).unwrap()),
                effective_to: None,
                requires_cross_border: false,
                code_category: None,
                legal_mention: None,
                rates: vec![comp(1, TaxBaseKind::Net, 13_000_000)],
            },
        ];
        let provider = TableTaxProvider::new(snapshot(rules));
        let customer = Some(TaxCustomerProfile {
            country: Some("CA".into()),
            region: Some("ON".into()),
            ..Default::default()
        });
        // No customer country and no ship_to: seller country must not be used.
        let seller_only = request(
            seller("CA"),
            None,
            vec![line(
                "standard",
                TaxTreatment::Standard,
                TaxPricingBehavior::Exclusive,
            )],
        );
        let missing = provider.calculate(&seller_only).unwrap();
        assert_eq!(missing.status, TaxStatus::NeedsReview);
        assert!(missing
            .missing_facts
            .iter()
            .any(|f| f.code == "place_of_supply_missing"));

        // ship_to with CA but no region must not borrow the customer's ON region.
        let mut ship_req = request(
            seller("CA"),
            customer,
            vec![line(
                "standard",
                TaxTreatment::Standard,
                TaxPricingBehavior::Exclusive,
            )],
        );
        ship_req.ship_to = Some(TaxLocation {
            country: "CA".into(),
            region: None,
            postal_code: None,
        });
        let shipped = provider.calculate(&ship_req).unwrap();
        assert_eq!(shipped.tax_total.minor, 500);
        assert_eq!(shipped.status, TaxStatus::NeedsReview);
        assert!(shipped
            .missing_facts
            .iter()
            .any(|f| f.code == "place_of_supply_region_missing"));
    }

    #[test]
    fn locality_rules_are_not_applied_from_country_or_region_alone() {
        let rules = vec![TaxRule {
            id: Uuid::from_u128(65),
            jurisdiction: TaxJurisdiction {
                country: "DE".into(),
                region: None,
                county: None,
                city: Some("Berlin".into()),
                district: None,
            },
            customer_type: CustomerType::Any,
            requested_treatment: Some(TaxTreatment::Standard),
            treatment: TaxTreatment::Standard,
            priority: 10,
            effective_from: Some(NaiveDate::from_ymd_opt(2020, 1, 1).unwrap()),
            effective_to: None,
            requires_cross_border: false,
            code_category: None,
            legal_mention: None,
            rates: vec![comp(1, TaxBaseKind::Net, 19_000_000)],
        }];
        let provider = TableTaxProvider::new(snapshot(rules));
        let customer = Some(TaxCustomerProfile {
            country: Some("DE".into()),
            ..Default::default()
        });
        let assessment = provider
            .calculate(&request(
                seller("DE"),
                customer,
                vec![line(
                    "standard",
                    TaxTreatment::Standard,
                    TaxPricingBehavior::Exclusive,
                )],
            ))
            .unwrap();
        assert_eq!(assessment.status, TaxStatus::NeedsReview);
        assert_eq!(assessment.tax_total.minor, 0);
        assert!(assessment
            .missing_facts
            .iter()
            .any(|f| f.code == "locality_unsupported"));
    }

    #[test]
    fn starter_release_carries_dated_ca_hst_and_eu_rates() {
        let release = starter_releases()
            .into_iter()
            .next()
            .expect("starter release");
        let find = |country: &str, region: Option<&str>, treatment: TaxTreatment| {
            release.snapshot.rules.iter().find(|rule| {
                rule.jurisdiction.country == country
                    && rule.jurisdiction.region.as_deref() == region
                    && rule.treatment == treatment
                    && rule.requested_treatment == Some(treatment)
            })
        };
        for region in ["NB", "NL", "PE"] {
            let rule = find("CA", Some(region), TaxTreatment::Standard).expect("HST province rule");
            assert_eq!(rule.rates[0].rate_e8, 15_000_000, "{region} HST");
        }
        let ns = find("CA", Some("NS"), TaxTreatment::Standard).expect("Nova Scotia rule");
        let ns_rates: Vec<(i64, Option<NaiveDate>, Option<NaiveDate>)> = ns
            .rates
            .iter()
            .map(|r| (r.rate_e8, r.effective_from, r.effective_to))
            .collect();
        assert!(ns_rates.contains(&(
            15_000_000,
            Some(NaiveDate::from_ymd_opt(2020, 1, 1).unwrap()),
            Some(NaiveDate::from_ymd_opt(2025, 3, 31).unwrap())
        )));
        assert!(ns_rates.contains(&(
            14_000_000,
            Some(NaiveDate::from_ymd_opt(2025, 4, 1).unwrap()),
            None
        )));

        let ee = find("EE", None, TaxTreatment::Standard).expect("Estonia standard");
        assert_eq!(ee.rates[0].rate_e8, 24_000_000);
        assert_eq!(
            ee.rates[0].effective_from,
            Some(NaiveDate::from_ymd_opt(2025, 7, 1).unwrap())
        );
        let fi = find("FI", None, TaxTreatment::Reduced).expect("Finland reduced");
        assert!(fi.rates.iter().any(|r| r.rate_e8 == 13_500_000
            && r.effective_from == Some(NaiveDate::from_ymd_opt(2026, 1, 1).unwrap())));
        let fi_std = find("FI", None, TaxTreatment::Standard).expect("Finland standard");
        assert!(fi_std.rates.iter().any(|r| r.rate_e8 == 24_000_000
            && r.effective_from == Some(NaiveDate::from_ymd_opt(2020, 1, 1).unwrap())
            && r.effective_to == Some(NaiveDate::from_ymd_opt(2024, 8, 31).unwrap())));
        assert!(fi_std.rates.iter().any(|r| r.rate_e8 == 25_500_000
            && r.effective_from == Some(NaiveDate::from_ymd_opt(2024, 9, 1).unwrap())
            && r.effective_to.is_none()));
        let ro = find("RO", None, TaxTreatment::Standard).expect("Romania standard");
        assert_eq!(
            ro.rates[0].effective_from,
            Some(NaiveDate::from_ymd_opt(2025, 8, 1).unwrap())
        );
        let ro_red = find("RO", None, TaxTreatment::Reduced).expect("Romania reduced");
        assert_eq!(
            ro_red.rates[0].effective_from,
            Some(NaiveDate::from_ymd_opt(2025, 8, 1).unwrap())
        );
        for (region, pst) in [("MB", 7_000_000), ("SK", 6_000_000)] {
            let rule = find("CA", Some(region), TaxTreatment::Standard).expect("Prairie PST rule");
            assert_eq!(rule.rates[0].rate_e8, 5_000_000, "{region} GST");
            assert_eq!(rule.rates[1].rate_e8, pst, "{region} PST");
        }
        assert!(find("SK", None, TaxTreatment::Reduced).is_none());
        assert!(find("LT", None, TaxTreatment::Reduced).is_none());
    }

    #[test]
    fn blank_and_unknown_regions_cannot_fall_back_to_final_country_tax() {
        let rules = vec![
            rule(
                70,
                "CA",
                TaxTreatment::Standard,
                Some(TaxTreatment::Standard),
                CustomerType::Any,
                10,
                false,
                vec![comp(1, TaxBaseKind::Net, 5_000_000)],
            ),
            TaxRule {
                id: Uuid::from_u128(71),
                jurisdiction: TaxJurisdiction {
                    country: "CA".into(),
                    region: Some("ON".into()),
                    county: None,
                    city: None,
                    district: None,
                },
                customer_type: CustomerType::Any,
                requested_treatment: Some(TaxTreatment::Standard),
                treatment: TaxTreatment::Standard,
                priority: 20,
                effective_from: Some(NaiveDate::from_ymd_opt(2020, 1, 1).unwrap()),
                effective_to: None,
                requires_cross_border: false,
                code_category: None,
                legal_mention: None,
                rates: vec![comp(1, TaxBaseKind::Net, 13_000_000)],
            },
        ];
        let provider = TableTaxProvider::new(snapshot(rules));
        for (region, code, expected_tax) in [
            ("   ", "place_of_supply_region_missing", 500),
            ("Ontario", "place_of_supply_region_unknown", 500),
            ("ON", "none", 1_300),
        ] {
            let customer = Some(TaxCustomerProfile {
                country: Some("CA".into()),
                region: Some(region.into()),
                ..Default::default()
            });
            let assessment = provider
                .calculate(&request(
                    seller("CA"),
                    customer,
                    vec![line(
                        "standard",
                        TaxTreatment::Standard,
                        TaxPricingBehavior::Exclusive,
                    )],
                ))
                .unwrap();
            assert_eq!(assessment.tax_total.minor, expected_tax, "{region:?}");
            if code == "none" {
                assert_eq!(assessment.status, TaxStatus::Final);
            } else {
                assert_eq!(assessment.status, TaxStatus::NeedsReview);
                assert!(assessment.missing_facts.iter().any(|f| f.code == code));
            }
        }
    }

    #[test]
    fn exact_compound_inclusive_round_trip_and_rejections() {
        let rules = vec![rule(
            72,
            "CA",
            TaxTreatment::Standard,
            Some(TaxTreatment::Standard),
            CustomerType::Any,
            10,
            false,
            vec![
                comp(1, TaxBaseKind::Net, 9_975_000),
                comp(2, TaxBaseKind::NetPlusPrior, 9_975_000),
            ],
        )];
        let provider = TableTaxProvider::new(snapshot(rules));
        let customer = Some(TaxCustomerProfile {
            country: Some("CA".into()),
            ..Default::default()
        });
        let mut excl = line(
            "standard",
            TaxTreatment::Standard,
            TaxPricingBehavior::Exclusive,
        );
        excl.unit_amount_minor = 400_000_000;
        let excl = provider
            .calculate(&request(seller("CA"), customer.clone(), vec![excl]))
            .unwrap();
        assert_eq!(excl.tax_total.minor, 83_780_025);
        assert_eq!(excl.gross_total.minor, 483_780_025);
        let mut incl = line(
            "standard",
            TaxTreatment::Standard,
            TaxPricingBehavior::Inclusive,
        );
        incl.unit_amount_minor = 483_780_025;
        let incl = provider
            .calculate(&request(seller("CA"), customer.clone(), vec![incl]))
            .unwrap();
        assert_eq!(incl.subtotal_net.minor, 400_000_000);
        assert_eq!(incl.tax_total.minor, 83_780_025);

        let mut grouped = request(
            seller("CA"),
            customer,
            vec![line(
                "standard",
                TaxTreatment::Standard,
                TaxPricingBehavior::Exclusive,
            )],
        );
        grouped.rounding_policy = Some(TaxRoundingPolicy::PerGroup);
        assert!(provider.calculate(&grouped).is_err());

        let mut empty = request(seller("CA"), None, vec![]);
        empty.source_assessment = Some(Box::new(excl));
        assert!(provider.calculate(&empty).is_err());

        // Five compound components must not overflow the ordered factor.
        let long_rule = vec![rule(
            73,
            "CA",
            TaxTreatment::Standard,
            Some(TaxTreatment::Standard),
            CustomerType::Any,
            10,
            false,
            vec![
                comp(1, TaxBaseKind::Net, 19_000_001),
                comp(2, TaxBaseKind::NetPlusPrior, 19_000_001),
                comp(3, TaxBaseKind::NetPlusPrior, 19_000_001),
                comp(4, TaxBaseKind::NetPlusPrior, 19_000_001),
                comp(5, TaxBaseKind::NetPlusPrior, 19_000_001),
            ],
        )];
        let long_provider = TableTaxProvider::new(snapshot(long_rule));
        let customer = Some(TaxCustomerProfile {
            country: Some("CA".into()),
            ..Default::default()
        });
        let mut long_excl = line(
            "standard",
            TaxTreatment::Standard,
            TaxPricingBehavior::Exclusive,
        );
        long_excl.unit_amount_minor = 10_000;
        let long_excl = long_provider
            .calculate(&request(seller("CA"), customer.clone(), vec![long_excl]))
            .unwrap();
        assert_eq!(long_excl.gross_total.minor, 23_864);
        let mut long_incl = line(
            "standard",
            TaxTreatment::Standard,
            TaxPricingBehavior::Inclusive,
        );
        long_incl.unit_amount_minor = 23_864;
        let long_incl = long_provider
            .calculate(&request(seller("CA"), customer, vec![long_incl]))
            .unwrap();
        assert_eq!(long_incl.subtotal_net.minor, 10_000);
        assert_eq!(long_incl.tax_total.minor, 13_864);

        // An inactive future compound component does not fail per_group.
        let mut mixed_rule = rule(
            74,
            "CA",
            TaxTreatment::Standard,
            Some(TaxTreatment::Standard),
            CustomerType::Any,
            10,
            false,
            vec![
                comp(1, TaxBaseKind::Net, 20_000_000),
                TaxRateComponent {
                    authority: "future".into(),
                    level: TaxJurisdictionLevel::Country,
                    component_order: 2,
                    base_kind: TaxBaseKind::NetPlusPrior,
                    rate_e8: 5_000_000,
                    effective_from: Some(NaiveDate::from_ymd_opt(2030, 1, 1).unwrap()),
                    effective_to: None,
                    rounding_policy: TaxRoundingPolicy::PerLine,
                },
            ],
        );
        mixed_rule.effective_to = None;
        let mixed_provider = TableTaxProvider::new(snapshot(vec![mixed_rule]));
        let future_customer = Some(TaxCustomerProfile {
            country: Some("CA".into()),
            ..Default::default()
        });
        let mut future_req = request(
            seller("CA"),
            future_customer,
            vec![line(
                "standard",
                TaxTreatment::Standard,
                TaxPricingBehavior::Exclusive,
            )],
        );
        future_req.rounding_policy = Some(TaxRoundingPolicy::PerGroup);
        let future_assessment = mixed_provider.calculate(&future_req).unwrap();
        assert_eq!(future_assessment.tax_total.minor, 2_000);
    }

    #[test]
    fn inclusive_compound_reconciliation_keeps_component_taxes_nonnegative() {
        let five_components = vec![rule(
            75,
            "CA",
            TaxTreatment::Standard,
            Some(TaxTreatment::Standard),
            CustomerType::Any,
            10,
            false,
            vec![
                comp(1, TaxBaseKind::Net, 19_000_001),
                comp(2, TaxBaseKind::NetPlusPrior, 19_000_001),
                comp(3, TaxBaseKind::NetPlusPrior, 19_000_001),
                comp(4, TaxBaseKind::NetPlusPrior, 19_000_001),
                comp(5, TaxBaseKind::NetPlusPrior, 19_000_001),
            ],
        )];
        let provider = TableTaxProvider::new(snapshot(five_components));
        let customer = Some(TaxCustomerProfile {
            country: Some("CA".into()),
            ..Default::default()
        });
        for (gross, expected_tax) in [(6_i64, 3_i64), (7, 4)] {
            let mut incl = line(
                "standard",
                TaxTreatment::Standard,
                TaxPricingBehavior::Inclusive,
            );
            incl.unit_amount_minor = gross;
            let assessment = provider
                .calculate(&request(seller("CA"), customer.clone(), vec![incl]))
                .unwrap();
            assert_eq!(assessment.subtotal_net.minor, 3, "gross {gross}");
            assert_eq!(assessment.tax_total.minor, expected_tax, "gross {gross}");
            let comps = &assessment.lines[0].components;
            assert_eq!(comps.len(), 5);
            let sum: i64 = comps.iter().map(|c| c.tax.minor).sum();
            assert_eq!(sum, expected_tax, "gross {gross}");
            assert!(
                comps.iter().all(|c| c.tax.minor >= 0),
                "gross {gross}: {comps:?}"
            );
            let mut prior = 0_i64;
            for c in comps {
                let expected_base = match c.base_kind {
                    TaxBaseKind::Net => assessment.subtotal_net.minor,
                    TaxBaseKind::NetPlusPrior => assessment.subtotal_net.minor + prior,
                };
                assert_eq!(c.base.minor, expected_base, "gross {gross}");
                prior += c.tax.minor;
            }
        }
    }

    fn one_cent_lines(ids: &[&str]) -> Vec<TaxRequestLine> {
        ids.iter()
            .map(|id| TaxRequestLine {
                id: (*id).into(),
                description: (*id).into(),
                quantity_milli: 1000,
                unit_amount_minor: 1,
                tax_code: TaxCodeRef {
                    id: None,
                    code: "standard".into(),
                    category: "services".into(),
                    default_treatment: TaxTreatment::Standard,
                    default_pricing_behavior: TaxPricingBehavior::Exclusive,
                },
                pricing_behavior: TaxPricingBehavior::Exclusive,
                discount_minor: 0,
            })
            .collect()
    }

    #[test]
    fn component_rounding_policy_is_default_and_request_policy_overrides() {
        let mut grouped = comp(1, TaxBaseKind::Net, 20_000_000);
        grouped.rounding_policy = TaxRoundingPolicy::PerGroup;
        let rules = vec![rule(
            76,
            "DE",
            TaxTreatment::Standard,
            Some(TaxTreatment::Standard),
            CustomerType::Any,
            10,
            false,
            vec![grouped],
        )];
        let provider = TableTaxProvider::new(snapshot(rules));
        let customer = Some(TaxCustomerProfile {
            country: Some("DE".into()),
            ..Default::default()
        });
        let req = request(seller("DE"), customer, one_cent_lines(&["a", "b", "c"]));
        assert_eq!(req.rounding_policy, None);
        let derived = provider.calculate(&req).unwrap();
        assert_eq!(derived.rounding_policy, TaxRoundingPolicy::PerGroup);
        assert_eq!(derived.tax_total.minor, 1);
        assert_eq!(derived.rounding_adjustment.minor, 1);
        assert_eq!(derived.lines.iter().map(|l| l.tax.minor).sum::<i64>(), 1);

        let mut explicit = req;
        explicit.rounding_policy = Some(TaxRoundingPolicy::PerLine);
        let per_line = provider.calculate(&explicit).unwrap();
        assert_eq!(per_line.rounding_policy, TaxRoundingPolicy::PerLine);
        assert_eq!(per_line.tax_total.minor, 0);
        assert_eq!(per_line.rounding_adjustment.minor, 0);
    }

    #[test]
    fn conflicting_component_rounding_policies_require_explicit_request_policy() {
        let mut grouped = comp(2, TaxBaseKind::Net, 20_000_000);
        grouped.rounding_policy = TaxRoundingPolicy::PerGroup;
        let rules = vec![rule(
            77,
            "DE",
            TaxTreatment::Standard,
            Some(TaxTreatment::Standard),
            CustomerType::Any,
            10,
            false,
            vec![comp(1, TaxBaseKind::Net, 20_000_000), grouped],
        )];
        let provider = TableTaxProvider::new(snapshot(rules));
        let customer = Some(TaxCustomerProfile {
            country: Some("DE".into()),
            ..Default::default()
        });
        let req = request(
            seller("DE"),
            customer.clone(),
            one_cent_lines(&["a", "b", "c"]),
        );
        let err = provider.calculate(&req).unwrap_err();
        assert!(
            err.to_string().contains("conflicting rounding policies"),
            "{err}"
        );

        let mut explicit = req;
        explicit.rounding_policy = Some(TaxRoundingPolicy::PerGroup);
        let grouped_assessment = provider.calculate(&explicit).unwrap();
        assert_eq!(
            grouped_assessment.rounding_policy,
            TaxRoundingPolicy::PerGroup
        );
        assert_eq!(grouped_assessment.tax_total.minor, 2);

        let mut invalid = comp(1, TaxBaseKind::Net, 20_000_000);
        invalid.rounding_policy = TaxRoundingPolicy::PerDocument;
        let invalid_rules = vec![rule(
            78,
            "DE",
            TaxTreatment::Standard,
            Some(TaxTreatment::Standard),
            CustomerType::Any,
            10,
            false,
            vec![invalid],
        )];
        let invalid_provider = TableTaxProvider::new(snapshot(invalid_rules));
        let mut invalid_req = request(seller("DE"), customer, one_cent_lines(&["a"]));
        invalid_req.rounding_policy = Some(TaxRoundingPolicy::PerLine);
        assert!(invalid_provider.calculate(&invalid_req).is_err());
    }

    #[test]
    fn starter_reverse_charge_does_not_override_zero_or_exempt() {
        let release = starter_releases()
            .into_iter()
            .next()
            .expect("starter release");
        let provider = TableTaxProvider::new(release.snapshot);
        let customer = Some(TaxCustomerProfile {
            country: Some("FR".into()),
            is_business: true,
            tax_id: Some("FR12345678901".into()),
            tax_id_valid: true,
            ..Default::default()
        });
        let zero = provider
            .calculate(&request(
                seller("DE"),
                customer.clone(),
                vec![line(
                    "zero",
                    TaxTreatment::Zero,
                    TaxPricingBehavior::Exclusive,
                )],
            ))
            .unwrap();
        assert_eq!(zero.lines[0].treatment, TaxTreatment::Zero);
        let exempt = provider
            .calculate(&request(
                seller("DE"),
                customer,
                vec![line(
                    "exempt",
                    TaxTreatment::Exempt,
                    TaxPricingBehavior::Exclusive,
                )],
            ))
            .unwrap();
        assert_eq!(exempt.lines[0].treatment, TaxTreatment::Exempt);
        assert!(exempt
            .missing_facts
            .iter()
            .any(|f| f.code == "exemption_certificate_missing"));
    }

    #[test]
    fn credit_preserves_source_provenance_and_status() {
        let rules = vec![rule(
            66,
            "DE",
            TaxTreatment::Standard,
            Some(TaxTreatment::Standard),
            CustomerType::Any,
            10,
            false,
            vec![comp(1, TaxBaseKind::Net, 20_000_000)],
        )];
        let provider = TableTaxProvider::new(snapshot(rules));
        let customer = Some(TaxCustomerProfile {
            country: Some("DE".into()),
            ..Default::default()
        });
        let source = provider
            .calculate(&request(
                seller("DE"),
                customer,
                vec![line(
                    "standard",
                    TaxTreatment::Standard,
                    TaxPricingBehavior::Exclusive,
                )],
            ))
            .unwrap();
        let mut estimated = source.clone();
        estimated.status = TaxStatus::Estimated;
        estimated.release_id = Some(Uuid::from_u128(999));
        estimated.release_hash = Some("source-hash".into());
        estimated.rounding_policy = TaxRoundingPolicy::PerGroup;
        let mut credit_req = request(
            seller("DE"),
            Some(TaxCustomerProfile {
                country: Some("DE".into()),
                ..Default::default()
            }),
            vec![],
        );
        credit_req.document_kind = TaxDocumentKind::CreditNote;
        credit_req.source_assessment = Some(Box::new(estimated));
        let credit = provider.calculate(&credit_req).unwrap();
        assert_eq!(credit.status, TaxStatus::Estimated);
        assert_eq!(credit.release_id, Some(Uuid::from_u128(999)));
        assert_eq!(credit.release_hash.as_deref(), Some("source-hash"));
        assert_eq!(credit.rounding_policy, TaxRoundingPolicy::PerGroup);
    }
}
