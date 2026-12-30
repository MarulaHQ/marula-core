//! Recurring-revenue definitions and movement classification (issue #527).
//!
//! The pure rules a contract revenue fact is built from live here so the API,
//! the migration backfill, and the read model cannot disagree:
//!
//! - which contract types count as recurring revenue (`recurring`, `retainer`,
//!   and the per-unit recurring type);
//! - how a per-period amount becomes a monthly amount using one integer
//!   half-even rule (no floats);
//! - when an edit changes an MRR fact (and therefore appends a version);
//! - how a new version is classified against the previous effective version.
//!
//! Non-recurring contracts (`time_and_materials`, `fixed_fee`, `per_incident`)
//! produce no versions. Their money shows up as actual invoiced revenue
//! through invoice lines, never as MRR.

use crate::entities::{BillingFrequency, Contract, ContractStatus, ContractType, UnitBasis};
use crate::error::DomainError;
use crate::fx::div_half_even;

/// Contract types that count as recurring revenue.
pub const MRR_CONTRACT_TYPES: [ContractType; 3] = [
    ContractType::Recurring,
    ContractType::Retainer,
    ContractType::PerUnit,
];

/// Whether this contract type contributes to recurring revenue.
#[must_use]
pub fn is_mrr_contract_type(contract_type: ContractType) -> bool {
    matches!(
        contract_type,
        ContractType::Recurring | ContractType::Retainer | ContractType::PerUnit
    )
}

/// Periods per year for monthly normalisation. Weekly uses the documented
/// 52-week year; the others are calendar-consistent periods.
#[must_use]
pub const fn periods_per_year(frequency: BillingFrequency) -> i64 {
    match frequency {
        BillingFrequency::Weekly => 52,
        BillingFrequency::Monthly => 12,
        BillingFrequency::Quarterly => 4,
        BillingFrequency::Semiannual => 2,
        BillingFrequency::Annual => 1,
    }
}

/// Converts a per-period minor-unit amount into a monthly amount in the same
/// currency using one half-even integer division:
/// `round_half_even(period_amount * periods_per_year / 12)`.
pub fn monthly_recurring_minor(
    period_amount_minor: i64,
    frequency: BillingFrequency,
) -> Result<i64, DomainError> {
    let numerator = i128::from(period_amount_minor) * i128::from(periods_per_year(frequency));
    let monthly = div_half_even(numerator, 12);
    i64::try_from(monthly).map_err(|_| {
        DomainError::Validation("monthly recurring amount overflows minor units".into())
    })
}

/// The quantity a per-unit contract bills this period: active client devices
/// or org users, chosen by `unit_basis` (defaults to devices, matching the
/// billing engine).
#[must_use]
pub fn unit_quantity(contract: &Contract, devices: i64, users: i64) -> i64 {
    match contract.unit_basis.unwrap_or(UnitBasis::Devices) {
        UnitBasis::Devices => devices.max(0),
        UnitBasis::Users => users.max(0),
    }
}

/// The per-period amount in the contract's original currency. `None` for a
/// non-MRR contract type.
pub fn period_amount_minor(
    contract: &Contract,
    per_unit_quantity: Option<i64>,
) -> Result<Option<i64>, DomainError> {
    match contract.contract_type {
        ContractType::Recurring | ContractType::Retainer => {
            let amount = contract.amount_minor.ok_or_else(|| {
                DomainError::Validation(format!(
                    "{} contract has no recurring amount",
                    contract.contract_type.as_str()
                ))
            })?;
            Ok(Some(amount))
        }
        ContractType::PerUnit => {
            let unit_price = contract.unit_price_minor.ok_or_else(|| {
                DomainError::Validation("per_unit contract has no unit price".into())
            })?;
            let quantity = per_unit_quantity.unwrap_or(0).max(0);
            let amount = i128::from(unit_price) * i128::from(quantity);
            let amount = i64::try_from(amount).map_err(|_| {
                DomainError::Validation("per-unit recurring amount overflows minor units".into())
            })?;
            Ok(Some(amount))
        }
        _ => Ok(None),
    }
}

/// The monthly recurring amount in the contract's original currency. `None`
/// for a non-MRR contract type.
pub fn contract_monthly_minor(
    contract: &Contract,
    per_unit_quantity: Option<i64>,
) -> Result<Option<i64>, DomainError> {
    let Some(period) = period_amount_minor(contract, per_unit_quantity)? else {
        return Ok(None);
    };
    let frequency = contract.billing_frequency.ok_or_else(|| {
        DomainError::Validation(format!(
            "{} contract has no billing frequency",
            contract.contract_type.as_str()
        ))
    })?;
    monthly_recurring_minor(period, frequency).map(Some)
}

/// One effective-dated snapshot of a contract's recurring-revenue facts.
/// Equality of the MRR-relevant fields decides whether an edit appends a new
/// version; the full snapshot feeds the movement classifier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevenueSnapshot {
    /// Client attribution is part of the fact: moving a contract to another
    /// client appends a version so historical revenue stays with the right
    /// client.
    pub client_id: crate::ids::ClientId,
    pub contract_type: ContractType,
    pub status: ContractStatus,
    pub currency: String,
    pub billing_frequency: Option<BillingFrequency>,
    pub effective_from: chrono::NaiveDate,
    pub effective_until: Option<chrono::NaiveDate>,
    pub period_amount_minor: i64,
    pub monthly_amount_minor: i64,
    /// The per-unit rate and observed quantity for `per_unit` contracts. A
    /// change to either appends a version even when the computed monthly
    /// amount stays zero (for example a price edit with no active units).
    pub unit_price_minor: Option<i64>,
    pub unit_quantity: Option<i64>,
    /// True when the type is recurring revenue and the contract is active.
    /// Draft, ended, cancelled and non-MRR contracts are excluded from MRR.
    pub included: bool,
}

impl RevenueSnapshot {
    /// Builds the snapshot for a contract. `per_unit_quantity` is the observed
    /// unit count for a `per_unit` contract (ignored for the other types).
    pub fn from_contract(
        contract: &Contract,
        per_unit_quantity: Option<i64>,
    ) -> Result<Self, DomainError> {
        let mrr_eligible = is_mrr_contract_type(contract.contract_type);
        let (period_amount_minor, monthly_amount_minor) =
            match contract_monthly_minor(contract, per_unit_quantity)? {
                Some(monthly) => {
                    let period =
                        period_amount_minor(contract, per_unit_quantity)?.unwrap_or_default();
                    (period, monthly)
                }
                None => (0, 0),
            };
        Ok(Self {
            client_id: contract.client_id,
            contract_type: contract.contract_type,
            status: contract.status,
            currency: contract.currency.clone(),
            billing_frequency: contract.billing_frequency,
            effective_from: contract.effective_from,
            effective_until: contract.effective_until,
            period_amount_minor,
            monthly_amount_minor,
            unit_price_minor: if contract.contract_type == ContractType::PerUnit {
                contract.unit_price_minor
            } else {
                None
            },
            unit_quantity: if contract.contract_type == ContractType::PerUnit {
                per_unit_quantity
            } else {
                None
            },
            included: mrr_eligible && contract.status == ContractStatus::Active,
        })
    }

    /// The MRR carried by this snapshot: zero unless the contract is an
    /// active recurring-revenue contract.
    #[must_use]
    pub fn mrr_amount_minor(&self) -> i64 {
        if self.included {
            self.monthly_amount_minor
        } else {
            0
        }
    }

    /// True when the two snapshots carry the same MRR facts. Name, notes, PO
    /// number, rate cards and other non-recurring fields are deliberately
    /// absent, so edits to them never append a version.
    #[must_use]
    pub fn same_mrr_facts(&self, other: &Self) -> bool {
        self.client_id == other.client_id
            && self.contract_type == other.contract_type
            && self.status == other.status
            && self.currency == other.currency
            && self.billing_frequency == other.billing_frequency
            && self.effective_from == other.effective_from
            && self.effective_until == other.effective_until
            && self.period_amount_minor == other.period_amount_minor
            && self.monthly_amount_minor == other.monthly_amount_minor
            && self.unit_price_minor == other.unit_price_minor
            && self.unit_quantity == other.unit_quantity
    }
}

/// How a revenue version changes MRR relative to the previous effective
/// version. Stored on each appended version; `other` covers baseline/opening
/// versions, MRR-neutral fact changes (frequency/window) and any transition
/// that is not one of the named movements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum MovementKind {
    New,
    Expansion,
    Contraction,
    Paused,
    Resumed,
    Churned,
    Other,
}

impl MovementKind {
    pub const ALL: [MovementKind; 7] = [
        Self::New,
        Self::Expansion,
        Self::Contraction,
        Self::Paused,
        Self::Resumed,
        Self::Churned,
        Self::Other,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::New => "new",
            Self::Expansion => "expansion",
            Self::Contraction => "contraction",
            Self::Paused => "paused",
            Self::Resumed => "resumed",
            Self::Churned => "churned",
            Self::Other => "other",
        }
    }
}

impl std::fmt::Display for MovementKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for MovementKind {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "new" => Ok(Self::New),
            "expansion" => Ok(Self::Expansion),
            "contraction" => Ok(Self::Contraction),
            "paused" => Ok(Self::Paused),
            "resumed" => Ok(Self::Resumed),
            "churned" => Ok(Self::Churned),
            "other" => Ok(Self::Other),
            other => Err(DomainError::Validation(format!(
                "invalid revenue movement: {other}"
            ))),
        }
    }
}

/// Classifies `current` against the previous effective version.
///
/// `had_included_before` records whether any earlier version of this contract
/// was included in MRR. It distinguishes a draft that was activated for the
/// first time (`new`) from a draft that paused an active contract and was
/// resumed (`resumed`). A backfilled opening version is not classified here:
/// the migration stores it as `other` with `origin = backfill`, so it forms
/// the baseline instead of a fabricated new-revenue movement.
#[must_use]
pub fn classify_movement(
    previous: Option<&RevenueSnapshot>,
    current: &RevenueSnapshot,
    had_included_before: bool,
) -> MovementKind {
    let Some(previous) = previous else {
        return if current.included {
            MovementKind::New
        } else {
            MovementKind::Other
        };
    };

    match (previous.included, current.included) {
        (true, true) => {
            if previous.currency != current.currency {
                return MovementKind::Other;
            }
            if current.monthly_amount_minor > previous.monthly_amount_minor {
                MovementKind::Expansion
            } else if current.monthly_amount_minor < previous.monthly_amount_minor {
                MovementKind::Contraction
            } else {
                MovementKind::Other
            }
        }
        (true, false) => {
            if current.status == ContractStatus::Draft
                && is_mrr_contract_type(current.contract_type)
            {
                MovementKind::Paused
            } else {
                MovementKind::Churned
            }
        }
        (false, true) => {
            if had_included_before {
                MovementKind::Resumed
            } else {
                MovementKind::New
            }
        }
        (false, false) => MovementKind::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn date(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).expect("valid date")
    }

    fn contract(kind: ContractType, status: ContractStatus) -> Contract {
        Contract {
            id: uuid::Uuid::from_u128(1),
            org_id: uuid::Uuid::from_u128(2),
            client_id: uuid::Uuid::from_u128(3),
            number: "C-001".into(),
            name: "Managed services".into(),
            contract_type: kind,
            status,
            currency: "USD".into(),
            effective_from: date(2026, 1, 1),
            effective_until: None,
            billing_frequency: Some(BillingFrequency::Monthly),
            billing_anchor: Some(date(2026, 1, 1)),
            amount_minor: Some(100_000),
            hourly_rate_minor: None,
            included_minutes: None,
            overage_rate_minor: None,
            unit_price_minor: None,
            unit_basis: None,
            incident_price_minor: None,
            incident_priority: None,
            notes: None,
            po_number: None,
            created_at: chrono::DateTime::UNIX_EPOCH,
            updated_at: chrono::DateTime::UNIX_EPOCH,
        }
    }

    fn snapshot(kind: ContractType, status: ContractStatus, monthly: i64) -> RevenueSnapshot {
        let mut c = contract(kind, status);
        if kind == ContractType::Recurring {
            c.amount_minor = Some(monthly);
        }
        RevenueSnapshot::from_contract(&c, None).expect("snapshot")
    }

    #[test]
    fn mrr_types_are_recurring_retainer_and_per_unit_only() {
        assert!(is_mrr_contract_type(ContractType::Recurring));
        assert!(is_mrr_contract_type(ContractType::Retainer));
        assert!(is_mrr_contract_type(ContractType::PerUnit));
        assert!(!is_mrr_contract_type(ContractType::TimeAndMaterials));
        assert!(!is_mrr_contract_type(ContractType::FixedFee));
        assert!(!is_mrr_contract_type(ContractType::PerIncident));
        for kind in ContractType::ALL {
            assert_eq!(
                is_mrr_contract_type(kind),
                MRR_CONTRACT_TYPES.contains(&kind),
                "{kind:?}"
            );
        }
    }

    #[test]
    fn frequency_normalisation_uses_half_even_integer_math() {
        assert_eq!(
            monthly_recurring_minor(1_000_000, BillingFrequency::Annual).unwrap(),
            83_333
        );
        // 100.00 monthly -> 30.00 quarterly? no: 100/3 = 33.333... -> 33.33
        assert_eq!(
            monthly_recurring_minor(10_000, BillingFrequency::Quarterly).unwrap(),
            3_333
        );
        // Tie cases: 1 minor / 12 = 0.0833 -> 0; 6/12 = 0.5 -> 0 (even);
        // 18/12 = 1.5 -> 2 (even); 30/12 = 2.5 -> 2 (even).
        assert_eq!(
            monthly_recurring_minor(6, BillingFrequency::Annual).unwrap(),
            0
        );
        assert_eq!(
            monthly_recurring_minor(18, BillingFrequency::Annual).unwrap(),
            2
        );
        assert_eq!(
            monthly_recurring_minor(30, BillingFrequency::Annual).unwrap(),
            2
        );
        // 1 weekly period = 52/12 = 4.333... -> 4; 3 weekly = 13.
        assert_eq!(
            monthly_recurring_minor(1, BillingFrequency::Weekly).unwrap(),
            4
        );
        assert_eq!(
            monthly_recurring_minor(3, BillingFrequency::Weekly).unwrap(),
            13
        );
        // Semiannual: 100 / 6 = 16.666... -> 17; 300 / 6 = 50.
        assert_eq!(
            monthly_recurring_minor(10_000, BillingFrequency::Semiannual).unwrap(),
            1_667
        );
        assert_eq!(
            monthly_recurring_minor(1_000, BillingFrequency::Monthly).unwrap(),
            1_000
        );
        // Negative symmetry is part of the shared rule.
        assert_eq!(
            monthly_recurring_minor(-18, BillingFrequency::Annual).unwrap(),
            -2
        );
    }

    #[test]
    fn per_unit_quantity_follows_unit_basis_and_multiplies_price() {
        let mut c = contract(ContractType::PerUnit, ContractStatus::Active);
        c.amount_minor = None;
        c.unit_price_minor = Some(5_000);
        c.billing_frequency = Some(BillingFrequency::Monthly);
        assert_eq!(unit_quantity(&c, 25, 40), 25);
        c.unit_basis = Some(UnitBasis::Users);
        assert_eq!(unit_quantity(&c, 25, 40), 40);
        assert_eq!(period_amount_minor(&c, Some(40)).unwrap(), Some(200_000));
        assert_eq!(contract_monthly_minor(&c, Some(40)).unwrap(), Some(200_000));
        // Negative or missing counts contribute zero, never negative revenue.
        assert_eq!(period_amount_minor(&c, Some(-5)).unwrap(), Some(0));
        assert_eq!(period_amount_minor(&c, None).unwrap(), Some(0));
    }

    #[test]
    fn non_mrr_contracts_produce_no_monthly_amount() {
        for kind in [
            ContractType::TimeAndMaterials,
            ContractType::FixedFee,
            ContractType::PerIncident,
        ] {
            let c = contract(kind, ContractStatus::Active);
            assert_eq!(contract_monthly_minor(&c, None).unwrap(), None);
            let snap = RevenueSnapshot::from_contract(&c, None).unwrap();
            assert!(!snap.included);
            assert_eq!(snap.mrr_amount_minor(), 0);
        }
    }

    #[test]
    fn status_mapping_draft_ended_cancelled_are_outside_mrr() {
        for status in [
            ContractStatus::Draft,
            ContractStatus::Ended,
            ContractStatus::Cancelled,
        ] {
            let snap = snapshot(ContractType::Recurring, status, 100_000);
            assert!(!snap.included);
            assert_eq!(snap.mrr_amount_minor(), 0);
            // The normalized amount is still recorded for transparency.
            assert_eq!(snap.monthly_amount_minor, 100_000);
        }
        let active = snapshot(ContractType::Recurring, ContractStatus::Active, 100_000);
        assert!(active.included);
        assert_eq!(active.mrr_amount_minor(), 100_000);
    }

    #[test]
    fn same_mrr_facts_ignores_non_mrr_edits_and_detects_fact_edits() {
        let base = snapshot(ContractType::Recurring, ContractStatus::Active, 100_000);
        let same = snapshot(ContractType::Recurring, ContractStatus::Active, 100_000);
        assert!(base.same_mrr_facts(&same));
        let expanded = snapshot(ContractType::Recurring, ContractStatus::Active, 120_000);
        assert!(!base.same_mrr_facts(&expanded));
        let mut moved_window = base.clone();
        moved_window.effective_until = Some(date(2026, 12, 31));
        assert!(!base.same_mrr_facts(&moved_window));
        let mut other_currency = base.clone();
        other_currency.currency = "EUR".into();
        assert!(!base.same_mrr_facts(&other_currency));
        let mut other_freq = base.clone();
        other_freq.billing_frequency = Some(BillingFrequency::Quarterly);
        assert!(!base.same_mrr_facts(&other_freq));
        let mut other_client = base.clone();
        other_client.client_id = uuid::Uuid::from_u128(99);
        assert!(!base.same_mrr_facts(&other_client));
        let mut retainer_type = base.clone();
        retainer_type.contract_type = ContractType::Retainer;
        assert!(!base.same_mrr_facts(&retainer_type));

        // A per-unit contract whose computed amount is zero still appends when
        // its unit price or observed quantity changes.
        let mut per_unit = contract(ContractType::PerUnit, ContractStatus::Active);
        per_unit.amount_minor = None;
        per_unit.unit_price_minor = Some(5_000);
        per_unit.billing_frequency = Some(BillingFrequency::Monthly);
        let zero_devices = RevenueSnapshot::from_contract(&per_unit, Some(0)).unwrap();
        assert_eq!(zero_devices.monthly_amount_minor, 0);
        let mut repriced = per_unit.clone();
        repriced.unit_price_minor = Some(6_000);
        let repriced_snapshot = RevenueSnapshot::from_contract(&repriced, Some(0)).unwrap();
        assert!(!zero_devices.same_mrr_facts(&repriced_snapshot));
        let one_device = RevenueSnapshot::from_contract(&per_unit, Some(1)).unwrap();
        assert!(!zero_devices.same_mrr_facts(&one_device));
        assert_eq!(one_device.unit_quantity, Some(1));
        assert_eq!(one_device.unit_price_minor, Some(5_000));
    }

    #[test]
    fn movement_classifier_covers_every_class() {
        let active = snapshot(ContractType::Recurring, ContractStatus::Active, 100_000);
        let draft = snapshot(ContractType::Recurring, ContractStatus::Draft, 100_000);
        let ended = snapshot(ContractType::Recurring, ContractStatus::Ended, 100_000);
        let bigger = snapshot(ContractType::Recurring, ContractStatus::Active, 150_000);
        let smaller = snapshot(ContractType::Recurring, ContractStatus::Active, 75_000);

        assert_eq!(classify_movement(None, &active, false), MovementKind::New);
        assert_eq!(classify_movement(None, &draft, false), MovementKind::Other);
        assert_eq!(
            classify_movement(Some(&active), &bigger, true),
            MovementKind::Expansion
        );
        assert_eq!(
            classify_movement(Some(&active), &smaller, true),
            MovementKind::Contraction
        );
        assert_eq!(
            classify_movement(Some(&active), &active, true),
            MovementKind::Other
        );
        // active -> draft is a pause; draft -> active after it is a resume.
        assert_eq!(
            classify_movement(Some(&active), &draft, true),
            MovementKind::Paused
        );
        assert_eq!(
            classify_movement(Some(&draft), &active, true),
            MovementKind::Resumed
        );
        // A first-time draft -> active is new, not a resume.
        assert_eq!(
            classify_movement(Some(&draft), &active, false),
            MovementKind::New
        );
        assert_eq!(
            classify_movement(Some(&active), &ended, true),
            MovementKind::Churned
        );
        assert_eq!(
            classify_movement(Some(&ended), &active, true),
            MovementKind::Resumed
        );
        // An ended contract that was never included (for example cancelled
        // while still a draft) activates as new, not as a resume.
        assert_eq!(
            classify_movement(Some(&ended), &active, false),
            MovementKind::New
        );
        // A draft cancelled before ever going live also activates as new.
        let cancelled = snapshot(ContractType::Recurring, ContractStatus::Cancelled, 100_000);
        assert_eq!(
            classify_movement(Some(&cancelled), &active, false),
            MovementKind::New
        );
        // Currency switches are not compared as expansion/contraction.
        let mut eur = bigger.clone();
        eur.currency = "EUR".into();
        assert_eq!(
            classify_movement(Some(&active), &eur, true),
            MovementKind::Other
        );
    }

    #[test]
    fn leaving_or_entering_mrr_by_type_is_churn_or_new() {
        let mut recurring = contract(ContractType::Recurring, ContractStatus::Active);
        recurring.amount_minor = Some(100_000);
        let active = RevenueSnapshot::from_contract(&recurring, None).unwrap();
        let mut fixed = recurring.clone();
        fixed.contract_type = ContractType::FixedFee;
        fixed.amount_minor = None;
        let non_mrr = RevenueSnapshot::from_contract(&fixed, None).unwrap();
        assert_eq!(
            classify_movement(Some(&active), &non_mrr, true),
            MovementKind::Churned
        );
        assert_eq!(
            classify_movement(Some(&non_mrr), &active, false),
            MovementKind::New
        );
    }

    #[test]
    fn monthly_overflow_is_rejected_not_wrapped() {
        let err = monthly_recurring_minor(i64::MAX, BillingFrequency::Weekly);
        assert!(err.is_err());
    }
}
