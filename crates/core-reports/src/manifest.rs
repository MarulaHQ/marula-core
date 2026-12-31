//! Machine-readable dataset manifest for curated analytics marts (#423/#424).
//!
//! The manifest is generated from the SAME static `ViewId` catalog the
//! compiler validates against, so a dataset cannot be advertised with a
//! column or filter the query layer would refuse. It carries the view
//! description, grain, primary-key columns, columns/types, measures, metric
//! definitions, coverage notes, access gates and an example SQL query.

use serde::{Deserialize, Serialize};

use crate::catalog::{lookup_column, AccessGate, ValueType, ViewId};

/// Manifest schema version. Bump only for a breaking manifest shape change.
pub const MANIFEST_VERSION: &str = "1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct DatasetManifest {
    pub manifest_version: String,
    pub datasets: Vec<Dataset>,
    pub metric_definitions: Vec<MetricDefinition>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Dataset {
    pub view: ViewId,
    pub slug: String,
    pub qualified_name: String,
    pub description: String,
    pub grain: String,
    pub primary_key: Vec<String>,
    pub time_anchor: Option<DatasetTimeAnchor>,
    pub columns: Vec<DatasetColumn>,
    pub filterable: Vec<String>,
    pub measures: Vec<DatasetMeasure>,
    pub metric_refs: Vec<String>,
    pub coverage: String,
    pub gate: AccessGate,
    pub permissions: Vec<String>,
    pub authorable: bool,
    pub example_sql: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct DatasetTimeAnchor {
    pub column: String,
    pub value_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct DatasetColumn {
    pub name: String,
    pub value_type: String,
    pub filterable: bool,
    /// Whether `sum`/`avg` is valid on the column (false for row-grain margins).
    pub additive: bool,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct DatasetMeasure {
    pub name: String,
    pub label: String,
    pub aggregate: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<String>,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct MetricDefinition {
    pub key: String,
    pub title: String,
    pub definition: String,
    pub formula: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_bucket: Option<String>,
    pub source_views: Vec<String>,
}

/// Value class slug shared by the catalog, manifest and authoring surfaces.
pub const fn value_type_slug(ty: ValueType) -> &'static str {
    match ty {
        ValueType::Uuid => "uuid",
        ValueType::Text => "text",
        ValueType::Timestamp => "timestamp",
        ValueType::Date => "date",
        ValueType::Int | ValueType::BigInt => "bigint",
        ValueType::Numeric => "numeric",
        ValueType::Bool => "bool",
    }
}

fn col_description(name: &str) -> String {
    match name {
        "org_id" => "Owning organization (RLS tenancy seam).".to_string(),
        "id" | "fact_id" | "document_id" | "invoice_id" | "version_id" | "client_id"
        | "contract_id" | "group_id" | "user_id" => {
            format!("Identifier `{name}` (join key where applicable).")
        }
        "day" | "day_utc" => "Calendar date bucket.".to_string(),
        "month" => "First day of the calendar month bucket.".to_string(),
        "occurred_on" => "UTC date the money/cost event occurred.".to_string(),
        "expected_minutes" => "Available working minutes minus recorded time off.".to_string(),
        "logged_minutes" => "Logged minutes in the bucket.".to_string(),
        "billable_minutes" => "Logged minutes marked billable.".to_string(),
        "non_billable_minutes" => "Logged minutes marked non-billable.".to_string(),
        "costed_minutes" => "Minutes priced at a resolved cost rate.".to_string(),
        "uncosted_minutes" => {
            "Minutes with no resolvable cost rate; never priced at zero.".to_string()
        }
        "base_amount_minor" => {
            "Signed base-currency amount in integer minor units; NULL when unconverted.".to_string()
        }
        "original_amount_minor" => {
            "Signed original-currency amount in integer minor units.".to_string()
        }
        "fx_status" => {
            "`base`, `converted` or `unconverted`; never a live re-conversion.".to_string()
        }
        "cost_status" => {
            "`costed`, `uncosted` (missing labour rate) or `unconverted` (missing FX snapshot)."
                .to_string()
        }
        "availability_status" => "`available`, `no_calendar` or `timezone_missing`.".to_string(),
        "service_type" => {
            "Service-type bucket from the time-category taxonomy or billing/service label."
                .to_string()
        }
        "cohort_month" => {
            "First day of the month containing the client's recorded lifecycle start.".to_string()
        }
        "state_at_month_end" => {
            "Latest lifecycle state effective by the end of the month.".to_string()
        }
        "revenue_base_minor" => {
            "Base-currency revenue for the bucket (converted/base rows only).".to_string()
        }
        "cost_base_minor" => "Base-currency cost for the bucket (costed rows only).".to_string(),
        "margin_base_minor" => {
            "Revenue minus cost in base-currency minor units; NULL when facts are incomplete."
                .to_string()
        }
        "unconverted_credit_minor" => {
            "Original-currency credit-note amount that has no locked FX snapshot; keep currencies separate."
                .to_string()
        }
        "unconverted_invoice_minor" => {
            "Original-currency invoice amount that has no locked FX snapshot; keep currencies separate."
                .to_string()
        }
        "unconverted_currency" => {
            "Currency of the unconverted amount on this row (NULL when none).".to_string()
        }
        "unconverted_invoice_count" => {
            "1 when this row is an invoice with no locked FX snapshot, else 0.".to_string()
        }
        "unconverted_credit_count" => {
            "1 when this row is a credit note with no locked FX snapshot, else 0.".to_string()
        }
        "mrr_amount_minor" => {
            "Included monthly recurring revenue in the original currency; excluded rows are 0."
                .to_string()
        }
        "base_mrr_amount_minor" => {
            "Included monthly recurring revenue in base currency; NULL when unconverted."
                .to_string()
        }
        _ => name.replace('_', " "),
    }
}

pub fn measure_catalogue(view: ViewId) -> Vec<DatasetMeasure> {
    let m = |name: &str,
             label: &str,
             aggregate: &str,
             column: Option<&str>,
             description: &str,
             unit: Option<&str>| DatasetMeasure {
        name: name.to_string(),
        label: label.to_string(),
        aggregate: aggregate.to_string(),
        column: column.map(str::to_string),
        description: description.to_string(),
        unit: unit.map(str::to_string),
    };
    match view {
        ViewId::Tickets => vec![m(
            "ticket_count",
            "Tickets",
            "count",
            None,
            "Count of ticket rows.",
            Some("rows"),
        )],
        ViewId::TimeEntries => vec![
            m(
                "logged_minutes",
                "Logged minutes",
                "sum",
                Some("minutes"),
                "Sum of time-entry minutes.",
                Some("minutes"),
            ),
            m(
                "average_entry_minutes",
                "Average entry minutes",
                "avg",
                Some("minutes"),
                "Average minutes per time entry.",
                Some("minutes"),
            ),
            m(
                "entry_count",
                "Time entries",
                "count",
                None,
                "Count of time entries.",
                Some("rows"),
            ),
        ],
        ViewId::SlaOutcomes => vec![
            m(
                "outcome_count",
                "SLA outcomes",
                "count",
                None,
                "Count of SLA outcome rows.",
                Some("rows"),
            ),
            m(
                "avg_paused_business_secs",
                "Average paused business seconds",
                "avg",
                Some("paused_business_secs"),
                "Average paused business time.",
                Some("seconds"),
            ),
        ],
        ViewId::GapDays => vec![
            m(
                "gap_day_count",
                "Gap days",
                "count",
                None,
                "Count of audited gap-day rows.",
                Some("rows"),
            ),
            m(
                "total_logged_minutes",
                "Logged minutes",
                "sum",
                Some("logged_minutes"),
                "Sum of logged minutes on audited days.",
                Some("minutes"),
            ),
            m(
                "total_expected_minutes",
                "Expected minutes",
                "sum",
                Some("expected_minutes"),
                "Sum of expected minutes on audited days.",
                Some("minutes"),
            ),
        ],
        ViewId::FirstResponse => vec![
            m(
                "response_count",
                "First responses",
                "count",
                None,
                "Count of first-response rows.",
                Some("rows"),
            ),
            m(
                "avg_first_response_secs",
                "Average first response",
                "avg",
                Some("first_response_secs"),
                "Average seconds to first staff response.",
                Some("seconds"),
            ),
        ],
        ViewId::ClientMargin => vec![
            m(
                "revenue_minor",
                "Revenue",
                "sum",
                Some("revenue_minor"),
                "Base-currency invoiced revenue minus credits.",
                Some("minor units"),
            ),
            m(
                "cost_minor",
                "Cost",
                "sum",
                Some("cost_minor"),
                "Base-currency costed labour (NULL cost is excluded).",
                Some("minor units"),
            ),
            m(
                "costed_minutes",
                "Costed minutes",
                "sum",
                Some("costed_minutes"),
                "Minutes priced at a resolved cost rate.",
                Some("minutes"),
            ),
            m(
                "uncosted_minutes",
                "Uncosted minutes",
                "sum",
                Some("uncosted_minutes"),
                "Minutes with no resolvable cost rate; non-zero makes an aggregated margin unknown.",
                Some("minutes"),
            ),
            m(
                "unconverted_credits",
                "Unconverted credits",
                "sum",
                Some("unconverted_credit_count"),
                "Count of credit notes that could not be converted; non-zero makes an aggregated margin unknown. Never sum original credit amounts across currencies.",
                Some("rows"),
            ),
            m(
                "unconverted_invoices",
                "Unconverted invoices",
                "sum",
                Some("unconverted_invoice_count"),
                "Count of issued or paid invoices that could not be converted; non-zero makes an aggregated margin unknown. Never sum original invoice amounts across currencies.",
                Some("rows"),
            ),
        ],
        ViewId::UtilisationCapacityDaily => vec![
            m(
                "expected_minutes",
                "Expected minutes",
                "sum",
                Some("expected_minutes"),
                "Sum of available working minutes across person-days.",
                Some("minutes"),
            ),
            m(
                "average_expected_minutes",
                "Average expected minutes",
                "avg",
                Some("expected_minutes"),
                "Average expected minutes per person-day.",
                Some("minutes"),
            ),
            m(
                "person_day_count",
                "Person-days",
                "count",
                None,
                "Count of person-day rows.",
                Some("rows"),
            ),
        ],
        ViewId::UtilisationActivityDaily => vec![
            m(
                "logged_minutes",
                "Logged minutes",
                "sum",
                Some("logged_minutes"),
                "Sum of logged minutes.",
                Some("minutes"),
            ),
            m(
                "billable_minutes",
                "Billable minutes",
                "sum",
                Some("billable_minutes"),
                "Sum of billable minutes.",
                Some("minutes"),
            ),
            m(
                "non_billable_minutes",
                "Non-billable minutes",
                "sum",
                Some("non_billable_minutes"),
                "Sum of non-billable minutes.",
                Some("minutes"),
            ),
            m(
                "entry_count",
                "Entries",
                "sum",
                Some("entry_count"),
                "Count of underlying time entries.",
                Some("rows"),
            ),
        ],
        ViewId::TeamMembership => vec![m(
            "member_count",
            "Members",
            "count",
            None,
            "Count of group-membership rows.",
            Some("rows"),
        )],
        ViewId::ProfitabilityRevenueFacts => vec![
            m(
                "revenue_base_minor",
                "Revenue (base)",
                "sum",
                Some("base_amount_minor"),
                "Signed base-currency revenue (converted/base rows only).",
                Some("minor units"),
            ),
            m(
                "revenue_document_count",
                "Revenue documents",
                "count",
                None,
                "Count of invoice/credit facts.",
                Some("rows"),
            ),
        ],
        ViewId::ProfitabilityCostFacts => vec![
            m(
                "cost_base_minor",
                "Cost (base)",
                "sum",
                Some("base_amount_minor"),
                "Base-currency cost across labour, expenses and cost lines.",
                Some("minor units"),
            ),
            m(
                "costed_minutes",
                "Costed minutes",
                "sum",
                Some("costed_minutes"),
                "Minutes priced at a resolved cost rate.",
                Some("minutes"),
            ),
            m(
                "uncosted_minutes",
                "Uncosted minutes",
                "sum",
                Some("uncosted_minutes"),
                "Minutes with no resolvable cost rate.",
                Some("minutes"),
            ),
        ],
        ViewId::ProfitabilityDaily => vec![
            m(
                "revenue_base_minor",
                "Revenue (base)",
                "sum",
                Some("revenue_base_minor"),
                "Base-currency revenue for the bucket.",
                Some("minor units"),
            ),
            m(
                "cost_base_minor",
                "Cost (base)",
                "sum",
                Some("cost_base_minor"),
                "Base-currency cost for the bucket.",
                Some("minor units"),
            ),
            m(
                "unconverted_revenue_count",
                "Unconverted revenue facts",
                "sum",
                Some("unconverted_revenue_count"),
                "Count of unconverted revenue facts; a non-zero total makes a coarser margin unknown.",
                Some("rows"),
            ),
            m(
                "unknown_cost_count",
                "Unknown cost facts",
                "sum",
                Some("unknown_cost_count"),
                "Count of uncosted or unconverted cost facts; a non-zero total makes a coarser margin unknown.",
                Some("rows"),
            ),
            m(
                "costed_minutes",
                "Costed minutes",
                "sum",
                Some("costed_minutes"),
                "Costed labour minutes.",
                Some("minutes"),
            ),
            m(
                "uncosted_minutes",
                "Uncosted minutes",
                "sum",
                Some("uncosted_minutes"),
                "Uncosted labour minutes.",
                Some("minutes"),
            ),
        ],
        ViewId::InvoicePaymentFacts => vec![
            m(
                "base_amount_minor",
                "Base amount",
                "sum",
                Some("base_amount_minor"),
                "Signed base-currency amount for invoice, credit-note or payment facts. Filter or group by fact_kind: invoices/credits are revenue and payments are cash, so an unfiltered sum mixes both.",
                Some("minor units"),
            ),
            m(
                "money_event_count",
                "Money events",
                "count",
                None,
                "Count of invoice, credit-note and payment facts.",
                Some("rows"),
            ),
        ],
        ViewId::ClientCohortFacts => vec![m(
            "client_month_count",
            "Client-months",
            "count",
            None,
            "Count of client-month rows.",
            Some("rows"),
        )],
        ViewId::ClientLifecycle => vec![m(
            "client_count",
            "Clients",
            "count",
            None,
            "Count of clients.",
            Some("rows"),
        )],
        ViewId::ClientLifecycleEvents => vec![m(
            "event_count",
            "Lifecycle events",
            "count",
            None,
            "Count of append-only lifecycle events.",
            Some("rows"),
        )],
        ViewId::ContractRevenueVersions => vec![
            m(
                "version_count",
                "Versions",
                "count",
                None,
                "Count of recurring-revenue versions. MRR is not a plain sum over versions: select the latest version per contract as of a date first (see example SQL).",
                Some("rows"),
            ),
        ],
        ViewId::ContractRevenueMovements => vec![
            m(
                "delta_mrr_amount_minor",
                "MRR movement (original)",
                "sum",
                Some("delta_mrr_amount_minor"),
                "Original-currency MRR delta; NULL for opening/currency switches.",
                Some("minor units"),
            ),
            m(
                "delta_base_mrr_amount_minor",
                "MRR movement (base)",
                "sum",
                Some("delta_base_mrr_amount_minor"),
                "Base-currency MRR delta; NULL when unconverted or rebased.",
                Some("minor units"),
            ),
            m(
                "movement_count",
                "Movements",
                "count",
                None,
                "Count of movement rows.",
                Some("rows"),
            ),
        ],
        ViewId::ContractRevenueCoverage => vec![m(
            "coverage_rows",
            "Coverage rows",
            "count",
            None,
            "One row per organization with revenue history.",
            Some("rows"),
        )],
    }
}

fn metric(
    key: &str,
    title: &str,
    definition: &str,
    formula: &str,
    currency: Option<&str>,
    time_bucket: Option<&str>,
    sources: &[&str],
) -> MetricDefinition {
    MetricDefinition {
        key: key.to_string(),
        title: title.to_string(),
        definition: definition.to_string(),
        formula: formula.to_string(),
        currency: currency.map(str::to_string),
        time_bucket: time_bucket.map(str::to_string),
        source_views: sources.iter().map(|s| s.to_string()).collect(),
    }
}

pub fn metric_definitions() -> Vec<MetricDefinition> {
    let mut metrics = vec![
        metric("operational_read_model", "Operational read model", "Existing operational views shipped before the analytics marts; defined by their own per-view reference pages.", "row counts and aggregates over ops.v1_*", None, None, &["ops.v1_tickets", "ops.v1_time_entries", "ops.v1_sla_outcomes", "ops.v1_gap_days", "ops.v1_first_response"]),
        metric("expected_minutes", "Expected minutes", "Available working minutes for a user's local calendar day: union of matching availability windows minus time-off exclusions, sliced by the day's local boundaries. Users without a calendar or a valid timezone are flagged and carry zero expected minutes.", "sum(available interval seconds - exclusion interval seconds) / 60", None, Some("user-local calendar day"), &["ops.v1_utilisation_capacity_daily"]),
        metric("availability_status", "Availability status", "Explicit reason code for a capacity row: available, no_calendar, or timezone_missing. Never treated as fully available.", "case availability_status", None, Some("user-local calendar day"), &["ops.v1_utilisation_capacity_daily"]),
        metric("logged_minutes", "Logged minutes", "All minutes on time entries in the bucket, billable or not, approved or not. Cost and utilisation do not filter on approval.", "sum(minutes)", None, Some("user-local calendar day"), &["ops.v1_utilisation_activity_daily"]),
        metric("billable_minutes", "Billable minutes", "Logged minutes whose time entry has billable = true.", "sum(minutes) filter (where billable)", None, Some("user-local calendar day"), &["ops.v1_utilisation_activity_daily"]),
        metric("non_billable_minutes", "Non-billable minutes", "Logged minutes whose time entry has billable = false.", "sum(minutes) filter (where not billable)", None, Some("user-local calendar day"), &["ops.v1_utilisation_activity_daily"]),
        metric("service_type", "Service type", "Organisation time-category slug when work_type matches a category; otherwise the raw legacy work_type; blank/absent becomes the named 'uncategorized' bucket. Revenue facts also use the invoice-line kind bucket.", "coalesce(category.slug, nullif(work_type), 'uncategorized')", None, None, &["ops.v1_utilisation_activity_daily", "ops.v1_profitability_revenue_facts", "ops.v1_profitability_cost_facts"]),
        metric("team_membership", "Team membership", "Current scheduling-group membership; a member of several groups appears once per group, so aggregating across groups can double count.", "join group_id + user_id", None, None, &["ops.v1_team_membership"]),
        metric("local_calendar_day", "Local calendar day", "A calendar date in the user's IANA timezone (UTC when blank/invalid). Availability intervals are resolved to absolute time before clipping, so DST transitions shorten or lengthen the day correctly.", "(occurred_at at time zone user_timezone)::date", None, Some("user-local calendar day"), &["ops.v1_utilisation_capacity_daily", "ops.v1_utilisation_activity_daily"]),
        metric("utc_day", "UTC day", "Money and profitability buckets use the UTC date of the source event (invoice issued_at, credit created_at, payment received_at, or time-entry UTC day).", "date at time zone 'UTC'", None, Some("UTC calendar day"), &["ops.v1_profitability_revenue_facts", "ops.v1_profitability_cost_facts", "ops.v1_profitability_daily", "ops.v1_invoice_payment_facts"]),
        metric("revenue_base", "Revenue (base currency)", "Issued or paid invoices (positive) minus issued credit notes (negative), converted only through a locked FX snapshot or expressed in the org base currency. Draft/void documents are excluded. Payments are separate cash events and are not revenue; on ops.v1_invoice_payment_facts restrict to fact_kind in ('invoice','credit_note').", "sum(base_amount_minor) where fx_status in ('base','converted') and fact_kind in ('invoice','credit_note')", Some("org base currency"), Some("UTC calendar day"), &["ops.v1_profitability_revenue_facts", "ops.v1_profitability_daily"]),
        metric("credit_notes", "Credit notes", "Issued credit notes are negative revenue dated by created_at UTC date. A foreign credit converts through its own locked snapshot (base_total_minor, else fx_rate_used); a foreign credit with no snapshot is unconverted.", "-total_minor or -base_total_minor (or -fx_half_even_div(total_minor * fx_rate_used, 1) when only a rate is stored)", Some("document currency; base via FX snapshot"), Some("UTC calendar day"), &["ops.v1_profitability_revenue_facts", "ops.v1_invoice_payment_facts"]),
        metric("payments", "Payments received", "Positive payment amounts recorded against invoices, dated by received_at UTC date and converted via the payment's locked FX snapshot.", "amount_minor or base_amount_minor", Some("payment currency; base via FX snapshot"), Some("UTC calendar day"), &["ops.v1_invoice_payment_facts"]),
        metric("fx_snapshot", "FX snapshot rule", "Use the immutable snapshot stored at the lock moment (fx_rate_used, fx_rate_date, fx_source, base amount). Never re-convert a historical fact on read; base-currency rows need no snapshot.", "stored base amount or half-even snapshot conversion", Some("org base currency"), None, &["ops.v1_profitability_revenue_facts", "ops.v1_profitability_cost_facts", "ops.v1_invoice_payment_facts", "ops.v1_contract_revenue_versions"]),
        metric("fx_unconverted", "Unconverted foreign amount", "A foreign-currency fact with no locked snapshot keeps its original amount but has NULL base amount and fx_status = 'unconverted'. It is surfaced by count and never silently summed into a base total.", "base_amount_minor is null and fx_status = 'unconverted'", Some("original currency only; no base total"), None, &["ops.v1_profitability_revenue_facts", "ops.v1_profitability_cost_facts", "ops.v1_profitability_daily", "ops.v1_invoice_payment_facts", "ops.v1_contract_revenue_versions"]),
        metric("labour_cost", "Labour cost", "Minutes times the resolved hourly cost rate (user rate, else org default) in org base currency, rounded once per entry half-up to the cent: (minutes * rate + 30) / 60. An unresolved rate is uncosted, never zero.", "(minutes * rate_minor + 30) / 60", Some("org base currency"), Some("UTC calendar day"), &["ops.v1_profitability_cost_facts", "ops.v1_client_margin"]),
        metric("costed_minutes", "Costed minutes", "Minutes whose labour cost was resolved from a user or org default rate.", "sum(minutes where rate is not null)", Some("n/a"), Some("UTC calendar day"), &["ops.v1_profitability_cost_facts", "ops.v1_profitability_daily", "ops.v1_client_margin"]),
        metric("uncosted_minutes", "Uncosted minutes", "Minutes with no resolvable labour cost rate; reported explicitly and never priced at zero.", "sum(minutes where rate is null)", Some("n/a"), Some("UTC calendar day"), &["ops.v1_profitability_cost_facts", "ops.v1_profitability_daily", "ops.v1_client_margin"]),
        metric("expense_cost", "Expense cost", "Ticket expenses dated by incurred_at UTC date, with original amount and locked FX snapshot; foreign rows without a snapshot are unconverted.", "amount_minor or stored snapshot base", Some("expense currency; base via FX snapshot"), Some("UTC calendar day"), &["ops.v1_profitability_cost_facts"]),
        metric("cost_line_cost", "Cost-line cost", "Ticket cost lines dated by created_at UTC date; quantity times unit cost rounded half-even to integer minor units using the existing FX helper, then converted via the locked snapshot when foreign.", "half_even(quantity * 1000000 * unit_cost_minor / 1000000)", Some("cost-line currency; base via FX snapshot"), Some("UTC calendar day"), &["ops.v1_profitability_cost_facts"]),
        metric("cost_base", "Cost (base currency)", "Costed labour plus expenses plus cost lines in org base currency. Uncosted/unconverted facts are counted as unknown rather than rolled into zero.", "sum(base_amount_minor where cost_status = 'costed')", Some("org base currency"), Some("UTC calendar day"), &["ops.v1_profitability_daily"]),
        metric("margin_base", "Margin (base currency)", "Revenue minus cost in base currency. At the v1_profitability_daily row grain a row with unconverted revenue or unknown cost has NULL margin_base_minor; for any coarser group compute CASE WHEN sum(unconverted_revenue_count) = 0 AND sum(unknown_cost_count) = 0 THEN sum(revenue_base_minor) - sum(cost_base_minor) END, never a plain sum of row margins, because SQL sum skips NULLs. On ops.v1_client_margin the aggregate guard is sum(uncosted_minutes) = 0 AND sum(unconverted_credit_count) = 0 AND sum(unconverted_invoice_count) = 0 with revenue_minor - COALESCE(cost_minor, 0).", "row: revenue_base_minor - cost_base_minor; aggregate: CASE WHEN sum(unconverted_revenue_count) = 0 AND sum(unknown_cost_count) = 0 THEN sum(revenue_base_minor) - sum(cost_base_minor) END", Some("org base currency"), Some("UTC calendar day"), &["ops.v1_profitability_daily", "ops.v1_client_margin"]),
        metric("unknown_cost", "Unknown cost", "Count of cost facts in a group whose cost_status is uncosted or unconverted; forces margin_base_minor NULL on a row and makes an aggregated margin unknown while non-zero.", "count where cost_status <> 'costed'", None, Some("UTC calendar day"), &["ops.v1_profitability_daily"]),
        metric("client_lifecycle_state", "Client lifecycle state", "Explicit active/churned state from the latest lifecycle event; ending a contract does not churn a client.", "latest event.state by effective_on, created_at, id", None, Some("effective date"), &["ops.v1_client_lifecycle", "ops.v1_client_lifecycle_events", "ops.v1_client_cohort_facts"]),
        metric("cohort_month", "Cohort month", "First day of the month containing the client's recorded lifecycle start date. Backfilled clients use their UTC creation date.", "date_trunc('month', lifecycle_started_on)::date", None, Some("calendar month"), &["ops.v1_client_cohort_facts"]),
        metric("churn_event", "Churn event", "A recorded churned lifecycle event in the month; reactivation later does not erase the historical churn month.", "exists event state='churned' effective_on in month", None, Some("calendar month"), &["ops.v1_client_cohort_facts", "ops.v1_client_lifecycle_events"]),
        metric("reactivation_event", "Reactivation event", "An active lifecycle event in the month that has an earlier event for the same organization and client ordered by (effective_on, created_at, id).", "exists active event e in month with an earlier event p for same org/client where (p.effective_on, p.created_at, p.id) < (e.effective_on, e.created_at, e.id)", None, Some("calendar month"), &["ops.v1_client_cohort_facts", "ops.v1_client_lifecycle_events"]),
        metric("mrr_monthly_normalized", "Monthly-normalised MRR (original currency)", "Recurring, retainer and per-unit contract versions normalised to a monthly amount with half-even integer math: period_amount_minor * periods_per_year / 12. Contract status active is included; draft/ended/cancelled are excluded. MRR as of a date selects the latest version per contract on or before that date, then applies the contract term (contract_effective_from <= date and contract_effective_until is null or >= date), before summing; never sum all version rows.", "half_even(period_amount_minor * periods_per_year / 12)", Some("contract currency"), Some("version effective date"), &["ops.v1_contract_revenue_versions"]),
        metric("mrr_base", "MRR (base currency)", "Monthly-normalised MRR converted via the version's locked FX snapshot; NULL when included but unconverted. Never sum original currencies. Select the latest version per contract as of the date, then apply the contract effective term, before summing.", "base_monthly_amount_minor or 0 when excluded", Some("org base currency"), Some("version effective date"), &["ops.v1_contract_revenue_versions", "ops.v1_contract_revenue_movements"]),
        metric("mrr_movement", "MRR movement", "Version delta against the previous version on the same contract. Opening backfill rows have NULL deltas; original-currency delta is NULL on currency switches; base delta is NULL when either side is unconverted or rebased.", "current_mrr - previous_mrr", Some("original and base currency"), Some("version sequence"), &["ops.v1_contract_revenue_movements"]),
        metric("revenue_coverage", "Revenue history coverage", "First date recurring-revenue history is covered from (backfill cutover or first live version). Pre-cutover months are not fabricated.", "coverage_starts_on", None, Some("date"), &["ops.v1_contract_revenue_coverage", "ops.v1_client_cohort_facts"]),
    ];
    // The dataset-to-metric relation has ONE definition: ViewId::metric_refs.
    // Derive every metric's source_views from it so both lookup directions
    // (view -> metric and metric -> view) can never disagree.
    for metric in &mut metrics {
        metric.source_views = ViewId::ALL
            .iter()
            .filter(|view| view.metric_refs().contains(&metric.key.as_str()))
            .map(|view| view.qualified_name().to_string())
            .collect();
    }
    metrics
}

fn example_sql(view: ViewId) -> String {
    match view {
        ViewId::UtilisationCapacityDaily => "SELECT day, availability_status, sum(expected_minutes) AS expected_minutes\nFROM ops.v1_utilisation_capacity_daily\nWHERE day >= $1 AND day < $2\nGROUP BY day, availability_status\nORDER BY day;".to_string(),
        ViewId::UtilisationActivityDaily => "SELECT day, user_id, client_id, service_type,\n       sum(logged_minutes) AS logged_minutes,\n       sum(billable_minutes) AS billable_minutes\nFROM ops.v1_utilisation_activity_daily\nWHERE day >= $1 AND day < $2\nGROUP BY day, user_id, client_id, service_type\nORDER BY day, logged_minutes DESC;".to_string(),
        ViewId::TeamMembership => "SELECT group_id, group_name, count(*) AS members\nFROM ops.v1_team_membership\nGROUP BY group_id, group_name\nORDER BY group_name;".to_string(),
        ViewId::ProfitabilityRevenueFacts => "SELECT occurred_on, client_id, service_type, fx_status,\n       sum(base_amount_minor) AS revenue_base_minor\nFROM ops.v1_profitability_revenue_facts\nWHERE occurred_on >= $1 AND occurred_on < $2\nGROUP BY occurred_on, client_id, service_type, fx_status\nORDER BY occurred_on;".to_string(),
        ViewId::ProfitabilityCostFacts => "SELECT occurred_on, fact_kind, cost_status,\n       sum(base_amount_minor) AS cost_base_minor,\n       sum(costed_minutes) AS costed_minutes,\n       sum(uncosted_minutes) AS uncosted_minutes\nFROM ops.v1_profitability_cost_facts\nWHERE occurred_on >= $1 AND occurred_on < $2\nGROUP BY occurred_on, fact_kind, cost_status\nORDER BY occurred_on;".to_string(),
        ViewId::ProfitabilityDaily => "SELECT day, client_id,\n       sum(revenue_base_minor) AS revenue_base_minor,\n       sum(cost_base_minor) AS cost_base_minor,\n       CASE WHEN sum(unconverted_revenue_count) = 0\n              AND sum(unknown_cost_count) = 0\n            THEN (sum(revenue_base_minor) - sum(cost_base_minor))::bigint\n       END AS margin_base_minor,\n       sum(unconverted_revenue_count) AS unconverted_revenue_count,\n       sum(unknown_cost_count) AS unknown_cost_count\nFROM ops.v1_profitability_daily\nWHERE day >= $1 AND day < $2\nGROUP BY day, client_id\nORDER BY day, client_id;".to_string(),
        ViewId::InvoicePaymentFacts => "SELECT occurred_on, fact_kind, currency, fx_status,\n       sum(original_amount_minor) AS original_minor,\n       sum(base_amount_minor) AS base_minor\nFROM ops.v1_invoice_payment_facts\nWHERE occurred_on >= $1 AND occurred_on < $2\nGROUP BY occurred_on, fact_kind, currency, fx_status\nORDER BY occurred_on;".to_string(),
        ViewId::ClientCohortFacts => "SELECT cohort_month, month, count(*) AS clients,\n       count(*) FILTER (WHERE is_active_in_month) AS active_clients,\n       count(*) FILTER (WHERE churned_in_month) AS churned_clients\nFROM ops.v1_client_cohort_facts\nWHERE month >= $1 AND month < $2\nGROUP BY cohort_month, month\nORDER BY cohort_month, month;".to_string(),
        ViewId::ClientLifecycle => "SELECT state, count(*) AS clients\nFROM ops.v1_client_lifecycle\nGROUP BY state\nORDER BY state;".to_string(),
        ViewId::ClientLifecycleEvents => "SELECT effective_on, state, origin, count(*) AS events\nFROM ops.v1_client_lifecycle_events\nWHERE effective_on >= $1 AND effective_on < $2\nGROUP BY effective_on, state, origin\nORDER BY effective_on;".to_string(),
        ViewId::ContractRevenueVersions => "SELECT currency, fx_status,\n       sum(mrr_amount_minor) AS mrr_amount_minor,\n       sum(base_mrr_amount_minor) AS base_mrr_amount_minor\nFROM (\n  SELECT DISTINCT ON (contract_id) *\n  FROM ops.v1_contract_revenue_versions\n  WHERE version_effective_on <= $1\n  ORDER BY contract_id, version_effective_on DESC, version_no DESC\n) latest\nWHERE included\n  AND contract_effective_from <= $1\n  AND (contract_effective_until IS NULL OR contract_effective_until >= $1)\nGROUP BY currency, fx_status;".to_string(),
        ViewId::ContractRevenueMovements => "SELECT movement, count(*) AS versions,\n       sum(delta_base_mrr_amount_minor) AS base_delta\nFROM ops.v1_contract_revenue_movements\nWHERE NOT is_opening AND version_effective_on >= $1 AND version_effective_on < $2\nGROUP BY movement\nORDER BY movement;".to_string(),
        ViewId::ContractRevenueCoverage => "SELECT org_id, coverage_starts_on, origin\nFROM ops.v1_contract_revenue_coverage;".to_string(),
        ViewId::ClientMargin => "SELECT client_id, sum(revenue_minor) AS revenue_minor,\n       sum(cost_minor) AS cost_minor,\n       CASE WHEN sum(uncosted_minutes) = 0\n              AND sum(unconverted_credit_count) = 0\n              AND sum(unconverted_invoice_count) = 0\n            THEN (sum(revenue_minor) - COALESCE(sum(cost_minor), 0))::bigint\n       END AS margin_minor,\n       sum(uncosted_minutes) AS uncosted_minutes,\n       sum(unconverted_credit_count) AS unconverted_credit_count,\n       sum(unconverted_invoice_count) AS unconverted_invoice_count\nFROM ops.v1_client_margin\nWHERE period_day >= $1 AND period_day < $2\nGROUP BY client_id\nORDER BY margin_minor DESC NULLS LAST;".to_string(),
        _ => format!(
            "SELECT *\nFROM {}\nLIMIT 100;",
            view.qualified_name()
        ),
    }
}

/// Build the complete manifest in deterministic `ViewId::ALL` order.
pub fn dataset_manifest() -> DatasetManifest {
    let datasets = ViewId::ALL
        .into_iter()
        .map(|view| {
            let columns = view
                .columns()
                .iter()
                .map(|c| DatasetColumn {
                    name: c.name.to_string(),
                    value_type: value_type_slug(c.value_type).to_string(),
                    filterable: view.filterable().contains(&c.name),
                    additive: c.additive,
                    description: col_description(c.name),
                })
                .collect();
            let time_anchor = view.time_anchor().map(|(name, ty)| DatasetTimeAnchor {
                column: name.to_string(),
                value_type: value_type_slug(ty).to_string(),
            });
            let gate = view.gate();
            Dataset {
                view,
                slug: view.slug().to_string(),
                qualified_name: view.qualified_name().to_string(),
                description: view.blurb().to_string(),
                grain: view.grain().to_string(),
                primary_key: view.primary_key().iter().map(|s| s.to_string()).collect(),
                time_anchor,
                columns,
                filterable: view.filterable().iter().map(|s| s.to_string()).collect(),
                measures: measure_catalogue(view),
                metric_refs: view.metric_refs().iter().map(|s| s.to_string()).collect(),
                coverage: view.coverage().to_string(),
                gate,
                permissions: gate.permissions().iter().map(|s| s.to_string()).collect(),
                authorable: view.authorable(),
                example_sql: example_sql(view),
            }
        })
        .collect();
    DatasetManifest {
        manifest_version: MANIFEST_VERSION.to_string(),
        datasets,
        metric_definitions: metric_definitions(),
    }
}

/// Every catalog reference resolves to a manifest column and metric.
pub fn manifest_is_consistent() -> Result<(), String> {
    let manifest = dataset_manifest();
    let metric_keys: Vec<&str> = manifest
        .metric_definitions
        .iter()
        .map(|m| m.key.as_str())
        .collect();
    for dataset in &manifest.datasets {
        if dataset.columns.is_empty() {
            return Err(format!("{} has no columns", dataset.qualified_name));
        }
        for key in &dataset.metric_refs {
            if !metric_keys.contains(&key.as_str()) {
                return Err(format!(
                    "{} references unknown metric {key}",
                    dataset.qualified_name
                ));
            }
            if let Some(metric) = manifest.metric_definitions.iter().find(|m| m.key == *key) {
                if !metric
                    .source_views
                    .iter()
                    .any(|view| view == &dataset.qualified_name)
                {
                    return Err(format!(
                        "{} references metric {key} but its source_views omit the view",
                        dataset.qualified_name
                    ));
                }
            }
        }
        for metric in &manifest.metric_definitions {
            if metric.source_views.is_empty() {
                return Err(format!("metric {} has no source views", metric.key));
            }
            for view in &metric.source_views {
                let Some(dataset) = manifest.datasets.iter().find(|d| d.qualified_name == *view)
                else {
                    return Err(format!(
                        "metric {} names unknown source view {view}",
                        metric.key
                    ));
                };
                if !dataset.metric_refs.contains(&metric.key) {
                    return Err(format!(
                        "metric {} lists {view} but the view does not reference it",
                        metric.key
                    ));
                }
            }
        }
        for pk in &dataset.primary_key {
            if lookup_column(dataset.view, pk).is_none() {
                return Err(format!(
                    "{} primary key {pk} is not a column",
                    dataset.qualified_name
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_covers_every_view_and_is_consistent() {
        manifest_is_consistent().expect("manifest consistency");
        let manifest = dataset_manifest();
        assert_eq!(manifest.datasets.len(), ViewId::ALL.len());
        for (idx, dataset) in manifest.datasets.iter().enumerate() {
            assert_eq!(dataset.view, ViewId::ALL[idx], "deterministic order");
            assert!(!dataset.description.is_empty());
            assert!(!dataset.coverage.is_empty());
            assert!(!dataset.measures.is_empty());
            assert!(!dataset.example_sql.is_empty());
            assert!(!dataset.permissions.is_empty());
            assert!(dataset.columns.iter().all(|c| !c.description.is_empty()));
            // Every manifest column maps back to a catalog column.
            for column in &dataset.columns {
                assert!(
                    lookup_column(dataset.view, &column.name).is_some(),
                    "{:?}: manifest column {} missing from catalog",
                    dataset.view,
                    column.name
                );
            }
        }
        // Every metric definition key is unique.
        let mut keys: Vec<&str> = manifest
            .metric_definitions
            .iter()
            .map(|m| m.key.as_str())
            .collect();
        keys.sort_unstable();
        let before = keys.len();
        keys.dedup();
        assert_eq!(before, keys.len(), "duplicate metric key");
    }

    #[test]
    fn client_margin_measures_do_not_sum_original_credit_amounts() {
        let manifest = dataset_manifest();
        let client = manifest
            .datasets
            .iter()
            .find(|d| d.view == ViewId::ClientMargin)
            .expect("client margin dataset");
        assert!(!client.example_sql.contains("unconverted_credit_minor"));
        assert!(client.example_sql.contains("sum(unconverted_credit_count)"));
        assert!(client.measures.iter().any(|m| {
            m.column.as_deref() == Some("unconverted_credit_count") && m.aggregate == "sum"
        }));
        assert!(!client.measures.iter().any(|m| {
            m.column.as_deref() == Some("unconverted_credit_minor") && m.aggregate == "sum"
        }));
    }

    #[test]
    fn financial_and_client_gates_are_advertised() {
        let manifest = dataset_manifest();
        let financial: Vec<_> = manifest
            .datasets
            .iter()
            .filter(|d| d.gate == AccessGate::Financial)
            .map(|d| d.view)
            .collect();
        for view in [
            ViewId::ProfitabilityDaily,
            ViewId::InvoicePaymentFacts,
            ViewId::ContractRevenueVersions,
        ] {
            assert!(financial.contains(&view), "{view:?} must be financial");
        }
        for dataset in manifest
            .datasets
            .iter()
            .filter(|d| d.gate == AccessGate::Financial)
        {
            assert!(dataset.permissions.contains(&"financial:read".to_string()));
            assert!(dataset.permissions.contains(&"invoicing:view".to_string()));
            assert!(!dataset.authorable == (dataset.view == ViewId::ClientMargin));
        }
    }

    #[test]
    fn contract_revenue_snapshots_are_non_additive_and_deltas_are_additive() {
        let manifest = dataset_manifest();
        let additive = |view: ViewId, name: &str| {
            manifest
                .datasets
                .iter()
                .find(|d| d.view == view)
                .and_then(|d| d.columns.iter().find(|c| c.name == name))
                .unwrap_or_else(|| panic!("{view:?} misses column {name}"))
                .additive
        };
        for view in [
            ViewId::ContractRevenueVersions,
            ViewId::ContractRevenueMovements,
        ] {
            for col in [
                "mrr_amount_minor",
                "base_mrr_amount_minor",
                "monthly_amount_minor",
                "base_monthly_amount_minor",
                "period_amount_minor",
                "unit_price_minor",
                "unit_quantity",
            ] {
                assert!(!additive(view, col), "{view:?} {col} must be non-additive");
            }
        }
        for col in [
            "previous_mrr_amount_minor",
            "previous_base_mrr_amount_minor",
        ] {
            assert!(
                !additive(ViewId::ContractRevenueMovements, col),
                "previous snapshot {col} must be non-additive"
            );
        }
        for col in ["delta_mrr_amount_minor", "delta_base_mrr_amount_minor"] {
            assert!(
                additive(ViewId::ContractRevenueMovements, col),
                "movement delta {col} must stay additive"
            );
        }
    }
}
