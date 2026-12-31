//! Tax foundation (issue #426): pure domain model, deterministic table
//! engine, offline tax-ID validators and starter release data.

pub mod engine;
pub mod ids;
pub mod starter;
pub mod types;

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
            rounding_policy: TaxRoundingPolicy::PerLine,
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
        req.rounding_policy = TaxRoundingPolicy::PerGroup;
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
            release_content_hash(&[a.clone()]),
            release_content_hash(&[changed_rate])
        );
        let mut changed_date = a.clone();
        changed_date.rates[0].effective_to = Some(NaiveDate::from_ymd_opt(2030, 1, 1).unwrap());
        assert_ne!(
            release_content_hash(&[a]),
            release_content_hash(&[changed_date])
        );
    }
}
