//! Code-owned starter tax releases and tax-code templates.
//!
//! These are reference data with explicit source notes and an operator-verify
//! posture, not legal advice. Nothing here is mutated in place: an org copies a
//! starter release into its own draft release and edits that copy.

use super::types::*;
use chrono::NaiveDate;
use sha2::{Digest, Sha256};

#[derive(Debug, Clone)]
pub struct StarterRelease {
    pub key: &'static str,
    pub label: &'static str,
    pub source_notes: &'static str,
    pub snapshot: TaxTableSnapshot,
}

fn date(y: i32, m: u32, d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, d).unwrap_or(NaiveDate::MIN)
}

fn pct(percent: i64) -> i64 {
    percent * 1_000_000
}

fn pct_tenths(tenths: i64) -> i64 {
    tenths * 100_000
}

fn rate_dated(
    authority: &str,
    level: TaxJurisdictionLevel,
    order: i32,
    base_kind: TaxBaseKind,
    rate_e8: i64,
    effective_from: NaiveDate,
    effective_to: Option<NaiveDate>,
) -> TaxRateComponent {
    TaxRateComponent {
        authority: authority.to_string(),
        level,
        component_order: order,
        base_kind,
        rate_e8,
        effective_from: Some(effective_from),
        effective_to,
        rounding_policy: TaxRoundingPolicy::PerLine,
    }
}

fn rate(
    authority: &str,
    level: TaxJurisdictionLevel,
    order: i32,
    base_kind: TaxBaseKind,
    rate_e8: i64,
) -> TaxRateComponent {
    rate_dated(
        authority,
        level,
        order,
        base_kind,
        rate_e8,
        date(2020, 1, 1),
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn rule(
    id: u128,
    country: &str,
    region: Option<&str>,
    customer_type: CustomerType,
    requested: Option<TaxTreatment>,
    treatment: TaxTreatment,
    priority: i32,
    cross_border: bool,
    legal_mention: Option<&str>,
    rates: Vec<TaxRateComponent>,
) -> TaxRule {
    TaxRule {
        id: uuid::Uuid::from_u128(id),
        jurisdiction: TaxJurisdiction {
            country: country.to_string(),
            region: region.map(str::to_string),
            county: None,
            city: None,
            district: None,
        },
        customer_type,
        requested_treatment: requested,
        treatment,
        priority,
        effective_from: Some(date(2020, 1, 1)),
        effective_to: None,
        requires_cross_border: cross_border,
        code_category: None,
        legal_mention: legal_mention.map(str::to_string),
        rates,
    }
}

#[allow(clippy::too_many_arguments)]
fn standard_rules(
    seq: &mut u128,
    country: &str,
    authority: &str,
    standard: i64,
    reduced: Option<i64>,
    region: Option<&str>,
    extra_pst: Option<(&str, i64)>,
    cross_border: bool,
) -> Vec<TaxRule> {
    let level = if region.is_some() {
        TaxJurisdictionLevel::Region
    } else {
        TaxJurisdictionLevel::Country
    };
    let standard_rates = vec![rate(authority, level, 1, TaxBaseKind::Net, standard)];
    let reduced_rates = reduced.map(|red| vec![rate(authority, level, 1, TaxBaseKind::Net, red)]);
    standard_rules_with_rates(
        seq,
        country,
        authority,
        standard_rates,
        reduced_rates,
        region,
        extra_pst,
        cross_border,
    )
}

#[allow(clippy::too_many_arguments)]
fn standard_rules_with_rates(
    seq: &mut u128,
    country: &str,
    _authority: &str,
    mut rates: Vec<TaxRateComponent>,
    reduced_rates: Option<Vec<TaxRateComponent>>,
    region: Option<&str>,
    extra_pst: Option<(&str, i64)>,
    cross_border: bool,
) -> Vec<TaxRule> {
    let mut out = Vec::new();
    let base_priority = if region.is_some() { 20 } else { 10 };
    let mut next = || {
        *seq += 1;
        0x9000_0000_0000_0000_0000_0000_0000_0000_u128 + *seq
    };
    if let Some((pst_authority, pst)) = extra_pst {
        rates.push(rate(
            pst_authority,
            TaxJurisdictionLevel::Region,
            2,
            TaxBaseKind::Net,
            pst,
        ));
    }
    out.push(rule(
        next(),
        country,
        region,
        CustomerType::Any,
        Some(TaxTreatment::Standard),
        TaxTreatment::Standard,
        base_priority,
        false,
        None,
        rates,
    ));
    if let Some(reduced_rates) = reduced_rates {
        out.push(rule(
            next(),
            country,
            region,
            CustomerType::Any,
            Some(TaxTreatment::Reduced),
            TaxTreatment::Reduced,
            base_priority,
            false,
            None,
            reduced_rates,
        ));
    }
    out.push(rule(
        next(),
        country,
        region,
        CustomerType::Any,
        Some(TaxTreatment::Zero),
        TaxTreatment::Zero,
        base_priority,
        false,
        None,
        Vec::new(),
    ));
    out.push(rule(
        next(),
        country,
        region,
        CustomerType::Any,
        Some(TaxTreatment::Exempt),
        TaxTreatment::Exempt,
        base_priority,
        false,
        Some("Exempt supply"),
        Vec::new(),
    ));
    out.push(rule(
        next(),
        country,
        region,
        CustomerType::Any,
        Some(TaxTreatment::OutsideScope),
        TaxTreatment::OutsideScope,
        base_priority,
        false,
        Some("Outside scope of tax"),
        Vec::new(),
    ));
    if cross_border {
        for requested in [
            TaxTreatment::Standard,
            TaxTreatment::Reduced,
            TaxTreatment::ReverseCharge,
        ] {
            out.push(rule(
                next(),
                country,
                region,
                CustomerType::B2b,
                Some(requested),
                TaxTreatment::ReverseCharge,
                100,
                true,
                Some("Reverse charge"),
                Vec::new(),
            ));
        }
    }
    out
}

fn build_release(key: &'static str, label: &'static str, notes: &'static str) -> StarterRelease {
    let mut seq = 0_u128;
    let mut rules: Vec<TaxRule> = Vec::new();
    // EU member states (ISO country + VAT prefix; Greece uses EL on invoices).
    // (ISO country, standard percent x10, reduced percent x10)
    let eu: &[(&str, i64, Option<i64>)] = &[
        ("AT", 200, Some(100)),
        ("BE", 210, Some(120)),
        ("BG", 200, Some(90)),
        ("HR", 250, Some(130)),
        ("CY", 190, Some(90)),
        ("CZ", 210, Some(120)),
        ("DK", 250, None),
        ("EE", 220, Some(90)),
        ("FI", 255, Some(140)),
        ("FR", 200, Some(100)),
        ("DE", 190, Some(70)),
        ("GR", 240, Some(130)),
        ("HU", 270, Some(180)),
        ("IE", 230, Some(135)),
        ("IT", 220, Some(100)),
        ("LV", 210, Some(120)),
        ("LT", 210, Some(90)),
        ("LU", 170, Some(80)),
        ("MT", 180, Some(70)),
        ("NL", 210, Some(90)),
        ("PL", 230, Some(80)),
        ("PT", 230, Some(130)),
        ("RO", 210, Some(110)),
        ("SK", 200, Some(100)),
        ("SI", 220, Some(95)),
        ("ES", 210, Some(100)),
        ("SE", 250, Some(120)),
    ];
    for (country, standard, reduced) in eu {
        let (std_e8, std_from, reduced_rates) = match *country {
            "EE" => (
                pct_tenths(240),
                date(2025, 7, 1),
                reduced.map(|r| {
                    vec![rate(
                        "Tax authority",
                        TaxJurisdictionLevel::Country,
                        1,
                        TaxBaseKind::Net,
                        pct_tenths(r),
                    )]
                }),
            ),
            "SK" => (
                pct_tenths(230),
                date(2025, 1, 1),
                // 19% and 5% reduced rates coexist and cannot be selected
                // without a line-level selector; omit Reduced so it needs review.
                None,
            ),
            "FI" => (
                pct_tenths(*standard),
                date(2024, 9, 1),
                Some(vec![
                    rate_dated(
                        "Tax authority",
                        TaxJurisdictionLevel::Country,
                        1,
                        TaxBaseKind::Net,
                        pct_tenths(140),
                        date(2020, 1, 1),
                        Some(date(2025, 12, 31)),
                    ),
                    rate_dated(
                        "Tax authority",
                        TaxJurisdictionLevel::Country,
                        1,
                        TaxBaseKind::Net,
                        pct_tenths(135),
                        date(2026, 1, 1),
                        None,
                    ),
                ]),
            ),
            "LT" => (
                pct_tenths(*standard),
                date(2020, 1, 1),
                // 12% and 5% reduced rates coexist from 2026; omit Reduced so
                // it needs review rather than guessing.
                None,
            ),
            "RO" => (
                pct_tenths(*standard),
                date(2025, 8, 1),
                reduced.map(|r| {
                    vec![rate_dated(
                        "Tax authority",
                        TaxJurisdictionLevel::Country,
                        1,
                        TaxBaseKind::Net,
                        pct_tenths(r),
                        date(2025, 8, 1),
                        None,
                    )]
                }),
            ),
            _ => (
                pct_tenths(*standard),
                date(2020, 1, 1),
                reduced.map(|r| {
                    vec![rate(
                        "Tax authority",
                        TaxJurisdictionLevel::Country,
                        1,
                        TaxBaseKind::Net,
                        pct_tenths(r),
                    )]
                }),
            ),
        };
        let standard_rates = if *country == "FI" {
            vec![
                rate_dated(
                    "Tax authority",
                    TaxJurisdictionLevel::Country,
                    1,
                    TaxBaseKind::Net,
                    pct_tenths(240),
                    date(2020, 1, 1),
                    Some(date(2024, 8, 31)),
                ),
                rate_dated(
                    "Tax authority",
                    TaxJurisdictionLevel::Country,
                    1,
                    TaxBaseKind::Net,
                    std_e8,
                    date(2024, 9, 1),
                    None,
                ),
            ]
        } else {
            vec![rate_dated(
                "Tax authority",
                TaxJurisdictionLevel::Country,
                1,
                TaxBaseKind::Net,
                std_e8,
                std_from,
                None,
            )]
        };
        rules.extend(standard_rules_with_rates(
            &mut seq,
            country,
            "Tax authority",
            standard_rates,
            reduced_rates,
            None,
            None,
            true,
        ));
    }
    rules.extend(standard_rules(
        &mut seq,
        "GB",
        "HMRC",
        pct(20),
        Some(pct(5)),
        None,
        None,
        true,
    ));
    rules.extend(standard_rules(
        &mut seq,
        "AU",
        "Australian Taxation Office",
        pct(10),
        None,
        None,
        None,
        false,
    ));
    rules.extend(standard_rules(
        &mut seq,
        "NZ",
        "Inland Revenue",
        pct(15),
        None,
        None,
        None,
        false,
    ));
    rules.extend(standard_rules(
        &mut seq,
        "CA",
        "Canada Revenue Agency",
        pct(5),
        None,
        None,
        None,
        false,
    ));
    // Provincial components: HST provinces replace GST with one combined rate
    // where modelled here, while BC/QC/SK/MB add parallel PST/QST components.
    rules.extend(standard_rules(
        &mut seq,
        "CA",
        "Ontario Ministry of Finance",
        pct(13),
        None,
        Some("ON"),
        None,
        false,
    ));
    rules.extend(standard_rules(
        &mut seq,
        "CA",
        "Revenu Quebec",
        pct(5),
        None,
        Some("QC"),
        Some(("Quebec Sales Tax", 9_975_000)),
        false,
    ));
    rules.extend(standard_rules(
        &mut seq,
        "CA",
        "British Columbia Ministry of Finance",
        pct(5),
        None,
        Some("BC"),
        Some(("BC Provincial Sales Tax", pct(7))),
        false,
    ));
    for (region, authority) in [
        ("NB", "New Brunswick Department of Finance"),
        ("NL", "Newfoundland and Labrador Department of Finance"),
        ("PE", "Prince Edward Island Department of Finance"),
    ] {
        rules.extend(standard_rules(
            &mut seq,
            "CA",
            authority,
            pct(15),
            None,
            Some(region),
            None,
            false,
        ));
    }
    rules.extend(standard_rules(
        &mut seq,
        "CA",
        "Manitoba Department of Finance",
        pct(5),
        None,
        Some("MB"),
        Some(("Manitoba Provincial Sales Tax", pct(7))),
        false,
    ));
    rules.extend(standard_rules(
        &mut seq,
        "CA",
        "Saskatchewan Ministry of Finance",
        pct(5),
        None,
        Some("SK"),
        Some(("Saskatchewan Provincial Sales Tax", pct(6))),
        false,
    ));
    // Nova Scotia: 15% HST until 2025-03-31, 14% from 2025-04-01.
    rules.extend(standard_rules_with_rates(
        &mut seq,
        "CA",
        "Nova Scotia Department of Finance",
        vec![
            rate_dated(
                "Nova Scotia Department of Finance",
                TaxJurisdictionLevel::Region,
                1,
                TaxBaseKind::Net,
                pct(15),
                date(2020, 1, 1),
                Some(date(2025, 3, 31)),
            ),
            rate_dated(
                "Nova Scotia Department of Finance",
                TaxJurisdictionLevel::Region,
                1,
                TaxBaseKind::Net,
                pct(14),
                date(2025, 4, 1),
                None,
            ),
        ],
        None,
        Some("NS"),
        None,
        false,
    ));
    rules.extend(standard_rules(
        &mut seq,
        "ZA",
        "South African Revenue Service",
        pct(15),
        None,
        None,
        None,
        false,
    ));
    let hash = release_content_hash(&rules);
    StarterRelease {
        key,
        label,
        source_notes: notes,
        snapshot: TaxTableSnapshot {
            release_id: None,
            label: label.to_string(),
            content_hash: hash,
            rules,
            operator_verify_required: true,
            source_notes: Some(notes.to_string()),
        },
    }
}

/// The starter release shipped with this build.
pub fn starter_releases() -> Vec<StarterRelease> {
    vec![build_release(
        "starter-2026-01",
        "Starter tax rules 2026-01",
        "Operator-verify starter data: standard/reduced/zero/exempt/reverse-charge examples for EU, UK, AU, NZ, CA and ZA. Verify rates and effective dates against official sources before use; this is not tax advice.",
    )]
}

/// Starter tax-code vocabulary that an org can copy explicitly.
pub fn starter_codes() -> Vec<StarterTaxCode> {
    vec![
        StarterTaxCode {
            code: "standard".into(),
            label: "Standard-rated".into(),
            category: "services".into(),
            default_treatment: TaxTreatment::Standard,
            default_pricing_behavior: TaxPricingBehavior::Exclusive,
        },
        StarterTaxCode {
            code: "reduced".into(),
            label: "Reduced-rated".into(),
            category: "services".into(),
            default_treatment: TaxTreatment::Reduced,
            default_pricing_behavior: TaxPricingBehavior::Exclusive,
        },
        StarterTaxCode {
            code: "zero".into(),
            label: "Zero-rated / exempt".into(),
            category: "goods".into(),
            default_treatment: TaxTreatment::Zero,
            default_pricing_behavior: TaxPricingBehavior::Exclusive,
        },
        StarterTaxCode {
            code: "exempt".into(),
            label: "Exempt".into(),
            category: "services".into(),
            default_treatment: TaxTreatment::Exempt,
            default_pricing_behavior: TaxPricingBehavior::Exclusive,
        },
        StarterTaxCode {
            code: "digital".into(),
            label: "Digital services".into(),
            category: "digital".into(),
            default_treatment: TaxTreatment::Standard,
            default_pricing_behavior: TaxPricingBehavior::Exclusive,
        },
    ]
}

/// Deterministic canonical hash over sorted rules and rates. Rule row ids and
/// release labels are excluded so copying a starter release preserves content
/// identity, while any rule or rate edit changes the hash.
pub fn release_content_hash(rules: &[TaxRule]) -> String {
    let mut canonical: Vec<String> = rules
        .iter()
        .map(|r| {
            let mut rates: Vec<String> = r
                .rates
                .iter()
                .map(|c| {
                    format!(
                        "{:?}|{}|{}|{}|{}|{:?}|{:?}|{}",
                        c.authority,
                        c.level,
                        c.component_order,
                        c.base_kind,
                        c.rate_e8,
                        c.effective_from,
                        c.effective_to,
                        c.rounding_policy
                    )
                })
                .collect();
            rates.sort();
            format!(
                "{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}",
                r.jurisdiction.country,
                r.jurisdiction.region,
                r.jurisdiction.county,
                r.jurisdiction.city,
                r.jurisdiction.district,
                r.customer_type,
                r.requested_treatment,
                r.treatment,
                r.priority,
                r.effective_from,
                r.effective_to,
                r.requires_cross_border,
                r.code_category,
                r.legal_mention,
                rates.join(",")
            )
        })
        .collect();
    canonical.sort();
    hex::encode(Sha256::digest(canonical.join("\n").as_bytes()))
}
