//! Tax arithmetic conformance vectors adapted from the `billing` crate's
//! EN 16931 implementation.
//!
//! Source: <https://github.com/hupe1980/billing> version 0.21.0 (crate
//! `billing` 0.21.0), licensed MIT OR Apache-2.0.
//! Copyright (c) 2026 Frank Hübner.
//!
//! Vectors are adapted from the crate README and from `tests/vat_lines.rs`,
//! `tests/rules.rs`, `tests/credits.rs` and `tests/split.rs` to Marula's
//! integer-minor request/assessment shapes. The gross-group net split follows
//! the crate's documented rule; it is not prescribed by the standard itself.
//! No dependency on the source crate is added, and `Money` remains the only
//! money type.

use super::*;
use crate::money::CurrencyCode;
use chrono::NaiveDate;
use uuid::Uuid;

fn date(y: i32, m: u32, d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, d).expect("valid date")
}

fn currency(code: &str) -> CurrencyCode {
    CurrencyCode::new(code).expect("valid currency")
}

fn rate(order: i32, percent: i64) -> TaxRateComponent {
    TaxRateComponent {
        authority: format!("auth{order}"),
        level: TaxJurisdictionLevel::Country,
        component_order: order,
        base_kind: TaxBaseKind::Net,
        rate_e8: percent * 1_000_000,
        effective_from: Some(date(2020, 1, 1)),
        effective_to: None,
        rounding_policy: TaxRoundingPolicy::PerGroup,
    }
}

fn rule(
    id: u128,
    country: &str,
    requested: TaxTreatment,
    treatment: TaxTreatment,
    priority: i32,
    rates: Vec<TaxRateComponent>,
) -> TaxRule {
    TaxRule {
        id: Uuid::from_u128(id),
        jurisdiction: TaxJurisdiction::country(country),
        customer_type: CustomerType::Any,
        requested_treatment: Some(requested),
        treatment,
        priority,
        effective_from: Some(date(2020, 1, 1)),
        effective_to: None,
        requires_cross_border: false,
        code_category: None,
        legal_mention: None,
        rates,
    }
}

fn seller() -> TaxSellerProfile {
    TaxSellerProfile {
        legal_name: Some("Seller".into()),
        country: Some("DE".into()),
        region: None,
        registrations: vec![TaxRegistration {
            kind: "vat".into(),
            country: "DE".into(),
            region: None,
            scheme: None,
            active: true,
            effective_from: Some(date(2020, 1, 1)),
            effective_to: None,
        }],
        nexus: Vec::new(),
    }
}

fn customer() -> TaxCustomerProfile {
    TaxCustomerProfile {
        country: Some("DE".into()),
        ..Default::default()
    }
}

fn line(
    id: &str,
    amount_minor: i64,
    treatment: TaxTreatment,
    pricing: TaxPricingBehavior,
    discount_minor: i64,
) -> TaxRequestLine {
    TaxRequestLine {
        id: id.into(),
        description: id.into(),
        quantity_milli: 1000,
        unit_amount_minor: amount_minor,
        tax_code: TaxCodeRef {
            id: None,
            code: treatment.as_str().into(),
            category: "services".into(),
            default_treatment: treatment,
            default_pricing_behavior: pricing,
        },
        pricing_behavior: pricing,
        discount_minor,
    }
}

fn request(currency: CurrencyCode, lines: Vec<TaxRequestLine>) -> TaxRequest {
    TaxRequest {
        document_kind: TaxDocumentKind::Invoice,
        document_id: Some(Uuid::from_u128(2)),
        currency,
        tax_point: date(2026, 12, 31),
        seller: seller(),
        customer: Some(customer()),
        ship_to: None,
        lines,
        source_assessment: None,
        rounding_policy: None,
    }
}

fn provider() -> TableTaxProvider {
    let rules = vec![
        rule(
            1,
            "DE",
            TaxTreatment::Standard,
            TaxTreatment::Standard,
            10,
            vec![rate(1, 19)],
        ),
        rule(
            2,
            "DE",
            TaxTreatment::Reduced,
            TaxTreatment::Reduced,
            10,
            vec![rate(1, 7)],
        ),
    ];
    let hash = starter::release_content_hash(&rules);
    TableTaxProvider::new(TaxTableSnapshot {
        release_id: Some(Uuid::from_u128(1)),
        label: "en16931-conformance".into(),
        content_hash: hash,
        rules,
        operator_verify_required: false,
        source_notes: None,
    })
}

/// BR-CO-17: VAT category tax is the taxable base times the rate, rounded
/// once. 38.25 at 19% = 7.2675, half-even to 7.27 (crate README example).
#[test]
fn vat_tax_br_co_17_rounds_half_even() {
    let req = request(
        currency("EUR"),
        vec![line(
            "l1",
            3_825,
            TaxTreatment::Standard,
            TaxPricingBehavior::Exclusive,
            0,
        )],
    );
    let assessment = provider().calculate(&req).unwrap();
    assert_eq!(assessment.subtotal_net.minor, 3_825);
    assert_eq!(assessment.tax_total.minor, 727);
    assert_eq!(assessment.gross_total.minor, 4_552);
}

/// Mixed rates with a discount: VAT is derived per rule group.
/// 400.00 at 19% and 100.00 at 7%, 10% off each: 360.00 x 19% + 90.00 x 7%
/// = 74.70 (crate README and `tests/credits.rs` two-rate document).
#[test]
fn mixed_rate_discount_is_taxed_per_group() {
    let req = request(
        currency("EUR"),
        vec![
            line(
                "full",
                40_000,
                TaxTreatment::Standard,
                TaxPricingBehavior::Exclusive,
                4_000,
            ),
            line(
                "reduced",
                10_000,
                TaxTreatment::Reduced,
                TaxPricingBehavior::Exclusive,
                1_000,
            ),
        ],
    );
    let assessment = provider().calculate(&req).unwrap();
    assert_eq!(assessment.subtotal_net.minor, 45_000);
    assert_eq!(assessment.tax_total.minor, 7_470);
    assert_eq!(assessment.gross_total.minor, 52_470);
    assert_eq!(assessment.lines[0].tax.minor, 6_840);
    assert_eq!(assessment.lines[1].tax.minor, 630);
}

/// `tests/vat_lines.rs::zero_rate_whole_quota_and_empty`: a line whose exact
/// net is a whole amount keeps it; its neighbour takes the residual.
/// 11.90 gross at 19% is 10.00 net, 0.05 gross is 0.04 net; tax 1.91.
#[test]
fn inclusive_group_keeps_whole_quota() {
    let mut req = request(
        currency("EUR"),
        vec![
            line(
                "whole",
                1_190,
                TaxTreatment::Standard,
                TaxPricingBehavior::Inclusive,
                0,
            ),
            line(
                "neighbour",
                5,
                TaxTreatment::Standard,
                TaxPricingBehavior::Inclusive,
                0,
            ),
        ],
    );
    req.rounding_policy = Some(TaxRoundingPolicy::PerGroup);
    let assessment = provider().calculate(&req).unwrap();
    assert_eq!(assessment.lines[0].base.minor, 1_000);
    assert_eq!(assessment.lines[1].base.minor, 4);
    assert_eq!(assessment.subtotal_net.minor, 1_004);
    assert_eq!(assessment.tax_total.minor, 191);
    assert_eq!(assessment.gross_total.minor, 1_195);
}

/// `tests/vat_lines.rs::residual_to_the_largest_line_breaks_the_bound`:
/// ten lines of 0.05 gross at 19% split by net shares with the largest
/// remainder; equal remainders break to the lowest index. Nets are
/// 0.05, 0.05 then eight 0.04; total tax 0.08 with a -0.02 rounding
/// adjustment against the per-line assessment.
#[test]
fn inclusive_group_remainders_follow_net_shares() {
    let lines = (0..10)
        .map(|i| {
            line(
                &format!("l{i}"),
                5,
                TaxTreatment::Standard,
                TaxPricingBehavior::Inclusive,
                0,
            )
        })
        .collect();
    let mut req = request(currency("EUR"), lines);
    req.rounding_policy = Some(TaxRoundingPolicy::PerGroup);
    let assessment = provider().calculate(&req).unwrap();
    let nets: Vec<i64> = assessment.lines.iter().map(|l| l.base.minor).collect();
    assert_eq!(nets, vec![5, 5, 4, 4, 4, 4, 4, 4, 4, 4]);
    assert_eq!(assessment.subtotal_net.minor, 42);
    assert_eq!(assessment.tax_total.minor, 8);
    assert_eq!(assessment.gross_total.minor, 50);
    assert_eq!(assessment.rounding_adjustment.minor, -2);
}

/// `tests/vat_lines.rs` remainder ordering and `tests/split.rs`: residuals
/// follow exact line-net remainders, not rounded net weights. Four gross
/// lines 1.40, 0.46, 0.01, 0.01 at 19% inclusive have exact net remainders
/// 77/119, 78/119, 100/119, 100/119 and split to nets 1.17, 0.39, 0.01, 0.01.
#[test]
fn inclusive_group_residuals_follow_exact_net_remainders() {
    let lines = [140, 46, 1, 1]
        .iter()
        .enumerate()
        .map(|(i, amount)| {
            line(
                &format!("l{i}"),
                *amount,
                TaxTreatment::Standard,
                TaxPricingBehavior::Inclusive,
                0,
            )
        })
        .collect();
    let mut req = request(currency("EUR"), lines);
    req.rounding_policy = Some(TaxRoundingPolicy::PerGroup);
    let assessment = provider().calculate(&req).unwrap();
    let nets: Vec<i64> = assessment.lines.iter().map(|l| l.base.minor).collect();
    assert_eq!(nets, vec![117, 39, 1, 1]);
    assert_eq!(assessment.subtotal_net.minor, 158);
    assert_eq!(assessment.tax_total.minor, 30);
    assert_eq!(assessment.gross_total.minor, 188);
    assert_eq!(assessment.rounding_adjustment.minor, 1);
}

/// Signed lines never reach grouping: a negative line amount is rejected
/// before `apply_group_rounding` runs.
#[test]
fn signed_inclusive_lines_are_rejected_before_grouping() {
    let lines = [119, -119]
        .iter()
        .enumerate()
        .map(|(i, amount)| {
            line(
                &format!("l{i}"),
                *amount,
                TaxTreatment::Standard,
                TaxPricingBehavior::Inclusive,
                0,
            )
        })
        .collect();
    let mut req = request(currency("EUR"), lines);
    req.rounding_policy = Some(TaxRoundingPolicy::PerGroup);
    let err = provider().calculate(&req).unwrap_err();
    assert!(err.to_string().contains("must not be negative"), "{err}");
}

/// `tests/split.rs::ties_go_to_the_lowest_index`: equal remainders allocate
/// in index order. Three 0.03 lines at 20% exclusive give 0.02 tax to the
/// first two lines, none to the third.
#[test]
fn exclusive_group_ties_go_to_the_lowest_index() {
    let lines = (0..3)
        .map(|i| {
            line(
                &format!("l{i}"),
                3,
                TaxTreatment::Standard,
                TaxPricingBehavior::Exclusive,
                0,
            )
        })
        .collect();
    let mut req = request(currency("EUR"), lines);
    req.rounding_policy = Some(TaxRoundingPolicy::PerGroup);
    let rules = vec![rule(
        3,
        "DE",
        TaxTreatment::Standard,
        TaxTreatment::Standard,
        10,
        vec![rate(1, 20)],
    )];
    let provider = TableTaxProvider::new(TaxTableSnapshot {
        release_id: Some(Uuid::from_u128(1)),
        label: "ties".into(),
        content_hash: starter::release_content_hash(&rules),
        rules,
        operator_verify_required: false,
        source_notes: None,
    });
    let assessment = provider.calculate(&req).unwrap();
    let taxes: Vec<i64> = assessment.lines.iter().map(|l| l.tax.minor).collect();
    assert_eq!(taxes, vec![1, 1, 0]);
    assert_eq!(assessment.tax_total.minor, 2);
    assert_eq!(assessment.rounding_adjustment.minor, -1);
}

/// README: a credit note is the exact negative of the source document.
#[test]
fn credit_note_negates_the_source_assessment() {
    let invoice = request(
        currency("EUR"),
        vec![
            line(
                "full",
                40_000,
                TaxTreatment::Standard,
                TaxPricingBehavior::Exclusive,
                4_000,
            ),
            line(
                "reduced",
                10_000,
                TaxTreatment::Reduced,
                TaxPricingBehavior::Exclusive,
                1_000,
            ),
        ],
    );
    let source = provider().calculate(&invoice).unwrap();
    let mut credit = request(currency("EUR"), Vec::new());
    credit.document_kind = TaxDocumentKind::CreditNote;
    credit.source_assessment = Some(Box::new(source.clone()));
    let assessment = provider().calculate(&credit).unwrap();
    assert!(assessment.is_credit);
    assert_eq!(assessment.subtotal_net.minor, -source.subtotal_net.minor);
    assert_eq!(assessment.tax_total.minor, -source.tax_total.minor);
    assert_eq!(assessment.gross_total.minor, -source.gross_total.minor);
    assert_eq!(assessment.lines.len(), source.lines.len());
    for (credit_line, invoice_line) in assessment.lines.iter().zip(&source.lines) {
        assert_eq!(credit_line.base.minor, -invoice_line.base.minor);
        assert_eq!(credit_line.tax.minor, -invoice_line.tax.minor);
        assert_eq!(credit_line.gross.minor, -invoice_line.gross.minor);
    }
}

/// The currency exponent comes from the ISO currency table: JPY has zero
/// decimal places, so amounts are whole yen and the arithmetic is unchanged.
#[test]
fn zero_decimal_currency_keeps_minor_units() {
    let jpy = currency("JPY");
    assert_eq!(jpy.exponent(), 0);
    let req = request(
        jpy,
        vec![line(
            "l1",
            1_000,
            TaxTreatment::Standard,
            TaxPricingBehavior::Exclusive,
            0,
        )],
    );
    let assessment = provider().calculate(&req).unwrap();
    assert_eq!(assessment.subtotal_net.minor, 1_000);
    assert_eq!(assessment.tax_total.minor, 190);
    assert_eq!(assessment.gross_total.minor, 1_190);
}
