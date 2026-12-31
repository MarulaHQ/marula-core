//! Field catalog for the versioned read-model views (`ops.v1_*`, migrations
//! 0026/0059/0188/0278/0279/0281) — the FIXED identifier allowlist ADR 0001
//! mandates.
//!
//! Purpose: every column/filter/aggregate reference downstream flows
//! originates HERE as a Rust constant. The lookup functions are the single
//! funnel report builders go through; they fail closed (`None`/`Err`) on
//! anything that is not an enumerated identifier, which is what makes
//! identifier-interpolation injection structurally impossible: there is no
//! code path that turns attacker-controlled text into SQL text.
//!
//! The curated analytics marts (#423, ADR 0040) are appended to the SAME
//! enum and carry their own metadata: grain, primary key, time anchor,
//! coverage notes, metric references, access gate and authoring blurb. The
//! pre-existing views are unchanged.
//!
//! Non-purpose: no SQL emission (query.rs builds statements FROM these
//! identifiers), no execution, no HTTP concerns.

/// Versioned read-model views. Variant ↔ physical view name is frozen
/// alongside the schema-version suffix; adding a view is additive.
///
/// The serde encoding is the view SLUG (`snake_case`) — the same string the
/// stored-spec `kind` column carries (R3 registry backing) — so a definition
/// round-trips through JSON without a parallel name table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ViewId {
    Tickets,
    TimeEntries,
    SlaOutcomes,
    GapDays,
    FirstResponse,
    /// Financial read model (migration 0188): invoiced revenue and costed
    /// time per client per event. Backs `ReportKind::ClientMargin`; not
    /// offered to the spec builder — see [`ViewId::authorable`].
    ClientMargin,
    /// Curated analytics marts (#423, migration 0281).
    UtilisationCapacityDaily,
    UtilisationActivityDaily,
    TeamMembership,
    ProfitabilityRevenueFacts,
    ProfitabilityCostFacts,
    ProfitabilityDaily,
    InvoicePaymentFacts,
    ClientCohortFacts,
    ClientLifecycle,
    ClientLifecycleEvents,
    ContractRevenueVersions,
    ContractRevenueMovements,
    ContractRevenueCoverage,
}

/// Extra permission gate a mart requires on top of `reporting:view`.
///
/// Financial marts carry the two existing money gates (`invoicing:view` and
/// `financial:read`); client lifecycle/cohort marts carry `clients:view`
/// because they expose client-level records without a staff personal
/// dimension. Utilisation/team marts have no extra gate: their personal
/// dimension (`user_id`) still self-scopes non-managers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum AccessGate {
    None,
    ClientsView,
    Financial,
}

impl AccessGate {
    pub const fn slug(self) -> &'static str {
        match self {
            AccessGate::None => "none",
            AccessGate::ClientsView => "clients_view",
            AccessGate::Financial => "financial",
        }
    }

    /// Permission keys required for this dataset (always includes the
    /// reporting view permission the report surface already checks).
    pub const fn permissions(self) -> &'static [&'static str] {
        match self {
            AccessGate::None => &["reporting:view"],
            AccessGate::ClientsView => &["reporting:view", "clients:view"],
            AccessGate::Financial => &["reporting:view", "invoicing:view", "financial:read"],
        }
    }

    /// Extra permission keys beyond the report route's `reporting:view`:
    /// the dataset gate. Scheduled delivery checks these for every recipient
    /// at save time and again before each send.
    pub const fn extra_permissions(self) -> &'static [&'static str] {
        match self {
            AccessGate::None => &[],
            AccessGate::ClientsView => &["clients:view"],
            AccessGate::Financial => &["invoicing:view", "financial:read"],
        }
    }
}

impl ViewId {
    /// Fully-qualified view name as it appears in generated SQL. Literal
    /// constants only — never composed from runtime strings.
    pub const fn qualified_name(self) -> &'static str {
        match self {
            ViewId::Tickets => "ops.v1_tickets",
            ViewId::TimeEntries => "ops.v1_time_entries",
            ViewId::SlaOutcomes => "ops.v1_sla_outcomes",
            ViewId::GapDays => "ops.v1_gap_days",
            ViewId::FirstResponse => "ops.v1_first_response",
            ViewId::ClientMargin => "ops.v1_client_margin",
            ViewId::UtilisationCapacityDaily => "ops.v1_utilisation_capacity_daily",
            ViewId::UtilisationActivityDaily => "ops.v1_utilisation_activity_daily",
            ViewId::TeamMembership => "ops.v1_team_membership",
            ViewId::ProfitabilityRevenueFacts => "ops.v1_profitability_revenue_facts",
            ViewId::ProfitabilityCostFacts => "ops.v1_profitability_cost_facts",
            ViewId::ProfitabilityDaily => "ops.v1_profitability_daily",
            ViewId::InvoicePaymentFacts => "ops.v1_invoice_payment_facts",
            ViewId::ClientCohortFacts => "ops.v1_client_cohort_facts",
            ViewId::ClientLifecycle => "ops.v1_client_lifecycle",
            ViewId::ClientLifecycleEvents => "ops.v1_client_lifecycle_events",
            ViewId::ContractRevenueVersions => "ops.v1_contract_revenue_versions",
            ViewId::ContractRevenueMovements => "ops.v1_contract_revenue_movements",
            ViewId::ContractRevenueCoverage => "ops.v1_contract_revenue_coverage",
        }
    }

    /// All views exposed in v1 (R6 picker surface / external BI docs).
    pub const ALL: [ViewId; 19] = [
        ViewId::Tickets,
        ViewId::TimeEntries,
        ViewId::SlaOutcomes,
        ViewId::GapDays,
        ViewId::FirstResponse,
        ViewId::ClientMargin,
        ViewId::UtilisationCapacityDaily,
        ViewId::UtilisationActivityDaily,
        ViewId::TeamMembership,
        ViewId::ProfitabilityRevenueFacts,
        ViewId::ProfitabilityCostFacts,
        ViewId::ProfitabilityDaily,
        ViewId::InvoicePaymentFacts,
        ViewId::ClientCohortFacts,
        ViewId::ClientLifecycle,
        ViewId::ClientLifecycleEvents,
        ViewId::ContractRevenueVersions,
        ViewId::ContractRevenueMovements,
        ViewId::ContractRevenueCoverage,
    ];

    /// Whether stored-spec authoring may target this view.
    ///
    /// `false` for the prebuilt client-margin read model: `ops.v1_client_margin`
    /// has no personal dimension (margin is a client fact, not a staff
    /// member's row), so a stored spec on it could be run by any holder of
    /// `reporting:view` and would expose every client's revenue. It is
    /// reachable only through the prebuilt `client_margin` kind, whose route
    /// requires `invoicing:view`. New analytics marts stay authorable and
    /// carry an explicit [`ViewId::gate`] enforced on save/run/authoring.
    pub const fn authorable(self) -> bool {
        !matches!(self, ViewId::ClientMargin)
    }

    /// Extra access gate required to read this view through report surfaces.
    pub const fn gate(self) -> AccessGate {
        match self {
            ViewId::ClientMargin
            | ViewId::ProfitabilityRevenueFacts
            | ViewId::ProfitabilityCostFacts
            | ViewId::ProfitabilityDaily
            | ViewId::InvoicePaymentFacts
            | ViewId::ContractRevenueVersions
            | ViewId::ContractRevenueMovements
            | ViewId::ContractRevenueCoverage => AccessGate::Financial,
            ViewId::ClientCohortFacts | ViewId::ClientLifecycle | ViewId::ClientLifecycleEvents => {
                AccessGate::ClientsView
            }
            _ => AccessGate::None,
        }
    }

    /// Strict slug parser (the inverse of the serde encoding). Used when
    /// reassembling stored specs; anything unknown fails closed.
    pub fn parse(slug: &str) -> Option<ViewId> {
        Self::ALL.into_iter().find(|v| v.slug() == slug)
    }

    /// Stable URL/API/JSON slug. Constants only.
    pub const fn slug(self) -> &'static str {
        match self {
            ViewId::Tickets => "tickets",
            ViewId::TimeEntries => "time_entries",
            ViewId::SlaOutcomes => "sla_outcomes",
            ViewId::GapDays => "gap_days",
            ViewId::FirstResponse => "first_response",
            ViewId::ClientMargin => "client_margin",
            ViewId::UtilisationCapacityDaily => "utilisation_capacity_daily",
            ViewId::UtilisationActivityDaily => "utilisation_activity_daily",
            ViewId::TeamMembership => "team_membership",
            ViewId::ProfitabilityRevenueFacts => "profitability_revenue_facts",
            ViewId::ProfitabilityCostFacts => "profitability_cost_facts",
            ViewId::ProfitabilityDaily => "profitability_daily",
            ViewId::InvoicePaymentFacts => "invoice_payment_facts",
            ViewId::ClientCohortFacts => "client_cohort_facts",
            ViewId::ClientLifecycle => "client_lifecycle",
            ViewId::ClientLifecycleEvents => "client_lifecycle_events",
            ViewId::ContractRevenueVersions => "contract_revenue_versions",
            ViewId::ContractRevenueMovements => "contract_revenue_movements",
            ViewId::ContractRevenueCoverage => "contract_revenue_coverage",
        }
    }

    /// The personal-dimension column RBAC self-scoping narrows on (R1
    /// convention: non-managers are structurally forced onto their own
    /// rows). `None` means the view has no personal dimension; those views
    /// carry an access gate (`clients:view` or the financial gates) instead
    /// of pretending a row filter exists.
    pub const fn personal_dim(self) -> Option<&'static str> {
        match self {
            ViewId::Tickets => Some("assignee_id"),
            ViewId::TimeEntries => Some("user_id"),
            ViewId::SlaOutcomes => Some("assignee_id"),
            ViewId::GapDays => Some("user_id"),
            ViewId::FirstResponse => Some("assignee_id"),
            ViewId::UtilisationCapacityDaily
            | ViewId::UtilisationActivityDaily
            | ViewId::TeamMembership => Some("user_id"),
            ViewId::ClientMargin
            | ViewId::ProfitabilityRevenueFacts
            | ViewId::ProfitabilityCostFacts
            | ViewId::ProfitabilityDaily
            | ViewId::InvoicePaymentFacts
            | ViewId::ClientCohortFacts
            | ViewId::ClientLifecycle
            | ViewId::ClientLifecycleEvents
            | ViewId::ContractRevenueVersions
            | ViewId::ContractRevenueMovements
            | ViewId::ContractRevenueCoverage => None,
        }
    }

    /// The primary time anchor used to apply a run-time window when a spec
    /// is executed with one (R4/R6 execution lanes). Typed so the bind is
    /// Date vs Timestamp without re-probing the catalog.
    pub const fn time_anchor(self) -> Option<(&'static str, ValueType)> {
        match self {
            ViewId::Tickets => Some(("created_at", ValueType::Timestamp)),
            ViewId::TimeEntries => Some(("started_at", ValueType::Timestamp)),
            ViewId::SlaOutcomes => Some(("ticket_created_at", ValueType::Timestamp)),
            ViewId::GapDays => Some(("day", ValueType::Date)),
            ViewId::FirstResponse => Some(("created_at", ValueType::Timestamp)),
            ViewId::ClientMargin => Some(("period_day", ValueType::Date)),
            ViewId::UtilisationCapacityDaily => Some(("day", ValueType::Date)),
            ViewId::UtilisationActivityDaily => Some(("day", ValueType::Date)),
            ViewId::TeamMembership => Some(("added_at", ValueType::Timestamp)),
            ViewId::ProfitabilityRevenueFacts => Some(("occurred_on", ValueType::Date)),
            ViewId::ProfitabilityCostFacts => Some(("occurred_on", ValueType::Date)),
            ViewId::ProfitabilityDaily => Some(("day", ValueType::Date)),
            ViewId::InvoicePaymentFacts => Some(("occurred_on", ValueType::Date)),
            ViewId::ClientCohortFacts => Some(("month", ValueType::Date)),
            ViewId::ClientLifecycle => Some(("started_on", ValueType::Date)),
            ViewId::ClientLifecycleEvents => Some(("effective_on", ValueType::Date)),
            ViewId::ContractRevenueVersions => Some(("version_effective_on", ValueType::Date)),
            ViewId::ContractRevenueMovements => Some(("version_effective_on", ValueType::Date)),
            ViewId::ContractRevenueCoverage => Some(("coverage_starts_on", ValueType::Date)),
        }
    }

    /// Whether the execution-lane window narrows this view on its time
    /// anchor. Current-state snapshots (membership, lifecycle state, coverage)
    /// carry a record date rather than a period; applying a trailing window to
    /// them would silently drop records that still apply today.
    pub const fn applies_run_window(self) -> bool {
        !matches!(
            self,
            ViewId::TeamMembership | ViewId::ClientLifecycle | ViewId::ContractRevenueCoverage
        )
    }

    /// One line of authoring prose: what the view holds, in the words an
    /// author reads. Served by the catalog and the authoring prompt alike.
    pub const fn blurb(self) -> &'static str {
        match self {
            ViewId::Tickets => {
                "one row per ticket, with its board, client, site, priority, \
                 category, assignee, status and the timestamps a service desk \
                 reports on"
            }
            ViewId::TimeEntries => {
                "one row per time entry, with the user, ticket, billable flag \
                 and minutes — the view behind utilisation and effort reports"
            }
            ViewId::SlaOutcomes => {
                "one row per SLA outcome, with the policy that applied and \
                 whether the target was met — the view behind breach counts and \
                 compliance rates"
            }
            ViewId::GapDays => {
                "one row per user per day that has a coverage gap, so a report over \
                 it counts where cover was missing rather than how much work happened"
            }
            ViewId::FirstResponse => {
                "one row per first response, with the ticket, the assignee and \
                 the minutes it took — the view behind response-time medians and \
                 slowest-first lists"
            }
            ViewId::ClientMargin => {
                "one row per client per money event, with invoiced revenue, costed \
                 labour and the margin between them — read-only here: it backs the \
                 built-in client_margin report, and authoring a spec on it is refused"
            }
            ViewId::UtilisationCapacityDaily => {
                "one row per user per local calendar day: expected available \
                 minutes from availability windows minus time off, plus the \
                 named no_calendar and timezone_missing states"
            }
            ViewId::UtilisationActivityDaily => {
                "one row per user, local day, client and work type with logged, \
                 billable and non-billable minutes — internal work stays in a \
                 null-client bucket and uncategorised time stays explicit"
            }
            ViewId::TeamMembership => {
                "one row per scheduling group and member — join it to pick team \
                 names or filter utilisation to a team without guessing membership"
            }
            ViewId::ProfitabilityRevenueFacts => {
                "one row per issued/paid invoice or issued credit note with signed \
                 original and base amounts, FX status and a service-type bucket"
            }
            ViewId::ProfitabilityCostFacts => {
                "one row per cost fact — labour time entry, ticket expense or \
                 ticket cost line — with explicit costed, uncosted and unconverted \
                 states"
            }
            ViewId::ProfitabilityDaily => {
                "one row per org, UTC day, client, contract and service type with \
                 converted revenue, costed cost, margin and unknown-cost flags"
            }
            ViewId::InvoicePaymentFacts => {
                "one row per invoice, credit note or payment with original and base \
                 amounts, FX snapshot fields and received/issued dates for BI exports"
            }
            ViewId::ClientCohortFacts => {
                "one row per client per calendar month from lifecycle start through \
                 the current month, with cohort month, state at month end and \
                 churn/reactivation flags"
            }
            ViewId::ClientLifecycle => {
                "one row per client with its current lifecycle state, start date, \
                 explicit end date and reason"
            }
            ViewId::ClientLifecycleEvents => {
                "one row per append-only client lifecycle event, carrying the \
                 effective date, actor and origin"
            }
            ViewId::ContractRevenueVersions => {
                "one row per recurring-revenue contract version with original and \
                 base monthly amounts, FX status and the contract term it carried"
            }
            ViewId::ContractRevenueMovements => {
                "one row per recurring-revenue version with its previous version and \
                 original-currency/base-currency movement deltas"
            }
            ViewId::ContractRevenueCoverage => {
                "one row per organization recording the first date recurring-revenue \
                 history is covered from"
            }
        }
    }

    /// Human grain statement for the manifest and docs.
    pub const fn grain(self) -> &'static str {
        match self {
            ViewId::Tickets => "one row per ticket",
            ViewId::TimeEntries => "one row per time entry",
            ViewId::SlaOutcomes => "one row per ticket SLA outcome",
            ViewId::GapDays => "one row per user per audited local day",
            ViewId::FirstResponse => "one row per ticket first response",
            ViewId::ClientMargin => "one row per client per money event",
            ViewId::UtilisationCapacityDaily => "one row per org, user and local calendar day",
            ViewId::UtilisationActivityDaily => {
                "one row per org, local day, user, client and work type"
            }
            ViewId::TeamMembership => "one row per scheduling group and member",
            ViewId::ProfitabilityRevenueFacts => {
                "one row per invoice or credit-note revenue document fact"
            }
            ViewId::ProfitabilityCostFacts => "one row per labour, expense or cost-line cost fact",
            ViewId::ProfitabilityDaily => {
                "one row per org, UTC day, client, contract and service type"
            }
            ViewId::InvoicePaymentFacts => {
                "one row per invoice, credit note or payment money event"
            }
            ViewId::ClientCohortFacts => "one row per org, client and calendar month",
            ViewId::ClientLifecycle => "one row per client",
            ViewId::ClientLifecycleEvents => "one row per client lifecycle event",
            ViewId::ContractRevenueVersions => "one row per recurring-revenue contract version",
            ViewId::ContractRevenueMovements => {
                "one row per recurring-revenue version with movement deltas"
            }
            ViewId::ContractRevenueCoverage => {
                "one row per organization revenue-history coverage start"
            }
        }
    }

    /// The columns that identify one row at this view's documented grain.
    pub const fn primary_key(self) -> &'static [&'static str] {
        match self {
            ViewId::Tickets => &["id"],
            ViewId::TimeEntries => &["id"],
            ViewId::SlaOutcomes => &["ticket_id"],
            ViewId::GapDays => &["id"],
            ViewId::FirstResponse => &["ticket_id"],
            // Event rows carry no exposed event id: two money events on one
            // day legitimately share (org_id, client_id, period_day), so no
            // column set is a unique key.
            ViewId::ClientMargin => &[],
            ViewId::UtilisationCapacityDaily => &["org_id", "day", "user_id"],
            ViewId::UtilisationActivityDaily => {
                &["org_id", "day", "user_id", "client_id", "work_type"]
            }
            ViewId::TeamMembership => &["group_id", "user_id"],
            ViewId::ProfitabilityRevenueFacts => &["fact_kind", "fact_id"],
            ViewId::ProfitabilityCostFacts => &["fact_kind", "fact_id"],
            ViewId::ProfitabilityDaily => {
                &["org_id", "day", "client_id", "contract_id", "service_type"]
            }
            ViewId::InvoicePaymentFacts => &["fact_kind", "fact_id"],
            ViewId::ClientCohortFacts => &["org_id", "client_id", "month"],
            ViewId::ClientLifecycle => &["client_id"],
            ViewId::ClientLifecycleEvents => &["id"],
            ViewId::ContractRevenueVersions => &["id"],
            ViewId::ContractRevenueMovements => &["version_id"],
            ViewId::ContractRevenueCoverage => &["org_id"],
        }
    }

    /// Coverage / backfill caveat a consumer must read before comparing
    /// periods or cohorts.
    pub const fn coverage(self) -> &'static str {
        match self {
            ViewId::ClientLifecycle | ViewId::ClientLifecycleEvents | ViewId::ClientCohortFacts => {
                "Existing clients were backfilled active at their UTC creation \
                 date; no pre-upgrade end date is invented. Lifecycle coverage \
                 starts at the 0278 migration for existing installs."
            }
            ViewId::ContractRevenueVersions
            | ViewId::ContractRevenueMovements
            | ViewId::ContractRevenueCoverage => {
                "Recurring-revenue history starts at the 0279 cutover date exposed \
                 by ops.v1_contract_revenue_coverage; opening versions are \
                 backfill baselines with NULL deltas, and pre-cutover months are \
                 never fabricated."
            }
            ViewId::ClientMargin
            | ViewId::ProfitabilityRevenueFacts
            | ViewId::ProfitabilityCostFacts
            | ViewId::ProfitabilityDaily
            | ViewId::InvoicePaymentFacts => {
                "Source documents are included from the database's existing \
                 records; foreign amounts without a locked FX snapshot are \
                 surfaced as unconverted, never converted on read."
            }
            ViewId::UtilisationCapacityDaily | ViewId::UtilisationActivityDaily => {
                "Plain-view calculation over recorded availability, exclusions and \
                 time entries; days with no calendar or a missing timezone are \
                 flagged explicitly instead of assumed fully available."
            }
            ViewId::TeamMembership => {
                "Current scheduling-group membership only; membership history is \
                 not retained by the source tables."
            }
            ViewId::Tickets
            | ViewId::TimeEntries
            | ViewId::SlaOutcomes
            | ViewId::GapDays
            | ViewId::FirstResponse => {
                "Operational source rows; no analytics backfill caveat applies."
            }
        }
    }

    /// Metric-definition keys (from `analytics_metric_definitions`) that this
    /// view implements.
    pub const fn metric_refs(self) -> &'static [&'static str] {
        match self {
            ViewId::UtilisationCapacityDaily => &[
                "expected_minutes",
                "availability_status",
                "local_calendar_day",
            ],
            ViewId::UtilisationActivityDaily => &[
                "logged_minutes",
                "billable_minutes",
                "non_billable_minutes",
                "service_type",
                "local_calendar_day",
            ],
            ViewId::TeamMembership => &["team_membership"],
            ViewId::ProfitabilityRevenueFacts => &[
                "revenue_base",
                "credit_notes",
                "fx_snapshot",
                "fx_unconverted",
                "service_type",
                "utc_day",
            ],
            ViewId::ProfitabilityCostFacts => &[
                "labour_cost",
                "costed_minutes",
                "uncosted_minutes",
                "expense_cost",
                "cost_line_cost",
                "fx_snapshot",
                "fx_unconverted",
                "utc_day",
            ],
            ViewId::ProfitabilityDaily => &[
                "revenue_base",
                "cost_base",
                "margin_base",
                "unknown_cost",
                "costed_minutes",
                "uncosted_minutes",
                "fx_unconverted",
                "utc_day",
            ],
            ViewId::InvoicePaymentFacts => &[
                "payments",
                "credit_notes",
                "fx_snapshot",
                "fx_unconverted",
                "utc_day",
            ],
            ViewId::ClientCohortFacts => &[
                "client_lifecycle_state",
                "cohort_month",
                "churn_event",
                "reactivation_event",
            ],
            ViewId::ClientLifecycle | ViewId::ClientLifecycleEvents => &[
                "client_lifecycle_state",
                "churn_event",
                "reactivation_event",
            ],
            ViewId::ContractRevenueVersions => &[
                "mrr_monthly_normalized",
                "mrr_base",
                "fx_snapshot",
                "fx_unconverted",
                "revenue_coverage",
            ],
            ViewId::ContractRevenueMovements => &[
                "mrr_monthly_normalized",
                "mrr_base",
                "mrr_movement",
                "fx_snapshot",
                "revenue_coverage",
            ],
            ViewId::ContractRevenueCoverage => &["revenue_coverage"],
            ViewId::ClientMargin => &[
                "revenue_base",
                "labour_cost",
                "margin_base",
                "costed_minutes",
                "uncosted_minutes",
                "fx_unconverted",
            ],
            ViewId::Tickets
            | ViewId::TimeEntries
            | ViewId::SlaOutcomes
            | ViewId::GapDays
            | ViewId::FirstResponse => &["operational_read_model"],
        }
    }

    /// Column inventory of this view, mirroring the migration headers
    /// (the binding documentation contract).
    pub const fn columns(self) -> &'static [ColumnDef] {
        const TICKETS: &[ColumnDef] = &[
            ColumnDef::new("id", ValueType::Uuid),
            ColumnDef::new("org_id", ValueType::Uuid),
            ColumnDef::new("number", ValueType::Text),
            ColumnDef::new("board_id", ValueType::Uuid),
            ColumnDef::new("board_name", ValueType::Text),
            ColumnDef::new("status_id", ValueType::Uuid),
            ColumnDef::new("status_name", ValueType::Text),
            ColumnDef::new("category", ValueType::Text),
            ColumnDef::new("priority", ValueType::Text),
            ColumnDef::new("title", ValueType::Text),
            ColumnDef::new("client_id", ValueType::Uuid),
            ColumnDef::new("client_name", ValueType::Text),
            ColumnDef::new("site_id", ValueType::Uuid),
            ColumnDef::new("assignee_id", ValueType::Uuid),
            ColumnDef::new("assignee_name", ValueType::Text),
            ColumnDef::new("requester_id", ValueType::Uuid),
            ColumnDef::new("due_at", ValueType::Timestamp),
            ColumnDef::new("resolved_at", ValueType::Timestamp),
            ColumnDef::new("created_at", ValueType::Timestamp),
            ColumnDef::new("updated_at", ValueType::Timestamp),
            ColumnDef::new("first_response_due", ValueType::Timestamp),
            ColumnDef::new("resolution_due", ValueType::Timestamp),
            ColumnDef::new("breached", ValueType::Bool),
        ];
        const TIME_ENTRIES: &[ColumnDef] = &[
            ColumnDef::new("id", ValueType::Uuid),
            ColumnDef::new("org_id", ValueType::Uuid),
            ColumnDef::new("ticket_id", ValueType::Uuid),
            ColumnDef::new("ticket_number", ValueType::Text),
            ColumnDef::new("client_id", ValueType::Uuid),
            ColumnDef::new("client_name", ValueType::Text),
            ColumnDef::new("user_id", ValueType::Uuid),
            ColumnDef::new("user_display_name", ValueType::Text),
            ColumnDef::new("started_at", ValueType::Timestamp),
            ColumnDef::new("ended_at", ValueType::Timestamp),
            ColumnDef::new("minutes", ValueType::Int),
            ColumnDef::new("billable", ValueType::Bool),
            ColumnDef::new("work_type", ValueType::Text),
            ColumnDef::new("day_utc", ValueType::Date),
            ColumnDef::new("timer_session_id", ValueType::Uuid),
            ColumnDef::new("created_at", ValueType::Timestamp),
        ];
        const SLA_OUTCOMES: &[ColumnDef] = &[
            ColumnDef::new("ticket_id", ValueType::Uuid),
            ColumnDef::new("org_id", ValueType::Uuid),
            ColumnDef::new("ticket_number", ValueType::Text),
            ColumnDef::new("priority", ValueType::Text),
            ColumnDef::new("assignee_id", ValueType::Uuid),
            ColumnDef::new("ticket_created_at", ValueType::Timestamp),
            ColumnDef::new("policy_id", ValueType::Uuid),
            ColumnDef::new("policy_name", ValueType::Text),
            ColumnDef::new("calendar_name", ValueType::Text),
            ColumnDef::new("calendar_timezone", ValueType::Text),
            ColumnDef::new("first_response_due", ValueType::Timestamp),
            ColumnDef::new("first_responded_at", ValueType::Timestamp),
            ColumnDef::new("response_met", ValueType::Bool),
            ColumnDef::new("resolution_due", ValueType::Timestamp),
            ColumnDef::new("resolved_at", ValueType::Timestamp),
            ColumnDef::new("resolution_met", ValueType::Bool),
            ColumnDef::new("breached", ValueType::Bool),
            ColumnDef::new("paused_business_secs", ValueType::BigInt),
        ];
        const GAP_DAYS: &[ColumnDef] = &[
            ColumnDef::new("id", ValueType::Uuid),
            ColumnDef::new("org_id", ValueType::Uuid),
            ColumnDef::new("user_id", ValueType::Uuid),
            ColumnDef::new("user_display_name", ValueType::Text),
            ColumnDef::new("user_timezone", ValueType::Text),
            ColumnDef::new("day", ValueType::Date),
            ColumnDef::new("activity", ValueType::Bool),
            ColumnDef::new("logged_minutes", ValueType::Int),
            ColumnDef::new("expected_minutes", ValueType::Int),
            ColumnDef::new("has_gap", ValueType::Bool),
            ColumnDef::new("nudge_sent_at", ValueType::Timestamp),
            ColumnDef::new("updated_at", ValueType::Timestamp),
        ];
        const FIRST_RESPONSE: &[ColumnDef] = &[
            ColumnDef::new("ticket_id", ValueType::Uuid),
            ColumnDef::new("org_id", ValueType::Uuid),
            ColumnDef::new("ticket_number", ValueType::Text),
            ColumnDef::new("client_id", ValueType::Uuid),
            ColumnDef::new("assignee_id", ValueType::Uuid),
            ColumnDef::new("created_at", ValueType::Timestamp),
            ColumnDef::new("first_staff_comment_at", ValueType::Timestamp),
            ColumnDef::new("first_response_secs", ValueType::BigInt),
            ColumnDef::new("first_response_due", ValueType::Timestamp),
        ];
        const CLIENT_MARGIN: &[ColumnDef] = &[
            ColumnDef::new("org_id", ValueType::Uuid),
            ColumnDef::new("client_id", ValueType::Uuid),
            ColumnDef::new("client_name", ValueType::Text),
            ColumnDef::new("period_day", ValueType::Date),
            ColumnDef::new("revenue_minor", ValueType::BigInt),
            ColumnDef::new("cost_minor", ValueType::BigInt),
            ColumnDef::new("costed_minutes", ValueType::Int),
            ColumnDef::new("uncosted_minutes", ValueType::Int),
            ColumnDef::non_additive("margin_minor", ValueType::BigInt),
            ColumnDef::non_additive("unconverted_credit_minor", ValueType::BigInt),
            ColumnDef::non_additive("unconverted_invoice_minor", ValueType::BigInt),
            ColumnDef::new("unconverted_currency", ValueType::Text),
            ColumnDef::new("unconverted_invoice_count", ValueType::Int),
            ColumnDef::new("unconverted_credit_count", ValueType::Int),
        ];
        const UTILISATION_CAPACITY_DAILY: &[ColumnDef] = &[
            ColumnDef::new("org_id", ValueType::Uuid),
            ColumnDef::new("day", ValueType::Date),
            ColumnDef::new("user_id", ValueType::Uuid),
            ColumnDef::new("user_display_name", ValueType::Text),
            ColumnDef::new("user_timezone", ValueType::Text),
            ColumnDef::new("availability_status", ValueType::Text),
            ColumnDef::new("has_calendar", ValueType::Bool),
            ColumnDef::new("timezone_valid", ValueType::Bool),
            ColumnDef::new("expected_minutes", ValueType::Int),
        ];
        const UTILISATION_ACTIVITY_DAILY: &[ColumnDef] = &[
            ColumnDef::new("org_id", ValueType::Uuid),
            ColumnDef::new("day", ValueType::Date),
            ColumnDef::new("user_id", ValueType::Uuid),
            ColumnDef::new("user_display_name", ValueType::Text),
            ColumnDef::new("user_timezone", ValueType::Text),
            ColumnDef::new("client_id", ValueType::Uuid),
            ColumnDef::new("client_name", ValueType::Text),
            ColumnDef::new("work_type", ValueType::Text),
            ColumnDef::new("service_type", ValueType::Text),
            ColumnDef::new("service_label", ValueType::Text),
            ColumnDef::new("logged_minutes", ValueType::BigInt),
            ColumnDef::new("billable_minutes", ValueType::BigInt),
            ColumnDef::new("non_billable_minutes", ValueType::BigInt),
            ColumnDef::new("entry_count", ValueType::BigInt),
        ];
        const TEAM_MEMBERSHIP: &[ColumnDef] = &[
            ColumnDef::new("org_id", ValueType::Uuid),
            ColumnDef::new("group_id", ValueType::Uuid),
            ColumnDef::new("group_name", ValueType::Text),
            ColumnDef::new("user_id", ValueType::Uuid),
            ColumnDef::new("user_display_name", ValueType::Text),
            ColumnDef::new("added_at", ValueType::Timestamp),
        ];
        const PROFITABILITY_REVENUE_FACTS: &[ColumnDef] = &[
            ColumnDef::new("org_id", ValueType::Uuid),
            ColumnDef::new("fact_id", ValueType::Uuid),
            ColumnDef::new("fact_kind", ValueType::Text),
            ColumnDef::new("document_id", ValueType::Uuid),
            ColumnDef::new("document_number", ValueType::Text),
            ColumnDef::new("document_status", ValueType::Text),
            ColumnDef::new("client_id", ValueType::Uuid),
            ColumnDef::new("client_name", ValueType::Text),
            ColumnDef::new("contract_id", ValueType::Uuid),
            ColumnDef::new("contract_name", ValueType::Text),
            ColumnDef::new("service_type", ValueType::Text),
            ColumnDef::new("occurred_on", ValueType::Date),
            ColumnDef::new("currency", ValueType::Text),
            ColumnDef::new("original_amount_minor", ValueType::BigInt),
            ColumnDef::new("base_currency", ValueType::Text),
            ColumnDef::new("base_amount_minor", ValueType::BigInt),
            ColumnDef::new("fx_rate_used", ValueType::Numeric),
            ColumnDef::new("fx_rate_date", ValueType::Date),
            ColumnDef::new("fx_source", ValueType::Text),
            ColumnDef::new("fx_status", ValueType::Text),
            ColumnDef::new("is_credit", ValueType::Bool),
        ];
        const PROFITABILITY_COST_FACTS: &[ColumnDef] = &[
            ColumnDef::new("org_id", ValueType::Uuid),
            ColumnDef::new("fact_id", ValueType::Uuid),
            ColumnDef::new("fact_kind", ValueType::Text),
            ColumnDef::new("occurred_on", ValueType::Date),
            ColumnDef::new("client_id", ValueType::Uuid),
            ColumnDef::new("client_name", ValueType::Text),
            ColumnDef::new("contract_id", ValueType::Uuid),
            ColumnDef::new("user_id", ValueType::Uuid),
            ColumnDef::new("user_display_name", ValueType::Text),
            ColumnDef::new("service_type", ValueType::Text),
            ColumnDef::new("description", ValueType::Text),
            ColumnDef::new("currency", ValueType::Text),
            ColumnDef::new("original_amount_minor", ValueType::BigInt),
            ColumnDef::new("base_currency", ValueType::Text),
            ColumnDef::new("base_amount_minor", ValueType::BigInt),
            ColumnDef::new("fx_rate_used", ValueType::Numeric),
            ColumnDef::new("fx_rate_date", ValueType::Date),
            ColumnDef::new("fx_source", ValueType::Text),
            ColumnDef::new("fx_status", ValueType::Text),
            ColumnDef::new("cost_status", ValueType::Text),
            ColumnDef::new("billable", ValueType::Bool),
            ColumnDef::new("costed_minutes", ValueType::Int),
            ColumnDef::new("uncosted_minutes", ValueType::Int),
        ];
        const PROFITABILITY_DAILY: &[ColumnDef] = &[
            ColumnDef::new("org_id", ValueType::Uuid),
            ColumnDef::new("day", ValueType::Date),
            ColumnDef::new("client_id", ValueType::Uuid),
            ColumnDef::new("client_name", ValueType::Text),
            ColumnDef::new("contract_id", ValueType::Uuid),
            ColumnDef::new("service_type", ValueType::Text),
            ColumnDef::new("revenue_base_minor", ValueType::BigInt),
            ColumnDef::new("cost_base_minor", ValueType::BigInt),
            ColumnDef::non_additive("margin_base_minor", ValueType::BigInt),
            ColumnDef::new("unconverted_revenue_count", ValueType::BigInt),
            ColumnDef::new("unknown_cost_count", ValueType::BigInt),
            ColumnDef::new("costed_minutes", ValueType::Int),
            ColumnDef::new("uncosted_minutes", ValueType::Int),
        ];
        const INVOICE_PAYMENT_FACTS: &[ColumnDef] = &[
            ColumnDef::new("org_id", ValueType::Uuid),
            ColumnDef::new("fact_id", ValueType::Uuid),
            ColumnDef::new("fact_kind", ValueType::Text),
            ColumnDef::new("invoice_id", ValueType::Uuid),
            ColumnDef::new("invoice_number", ValueType::Text),
            ColumnDef::new("client_id", ValueType::Uuid),
            ColumnDef::new("client_name", ValueType::Text),
            ColumnDef::new("contract_id", ValueType::Uuid),
            ColumnDef::new("currency", ValueType::Text),
            ColumnDef::new("base_currency", ValueType::Text),
            ColumnDef::new("original_amount_minor", ValueType::BigInt),
            ColumnDef::new("base_amount_minor", ValueType::BigInt),
            ColumnDef::new("fx_rate_used", ValueType::Numeric),
            ColumnDef::new("fx_rate_date", ValueType::Date),
            ColumnDef::new("fx_source", ValueType::Text),
            ColumnDef::new("fx_status", ValueType::Text),
            ColumnDef::new("occurred_on", ValueType::Date),
            ColumnDef::new("document_status", ValueType::Text),
            ColumnDef::new("reference", ValueType::Text),
        ];
        const CLIENT_COHORT_FACTS: &[ColumnDef] = &[
            ColumnDef::new("org_id", ValueType::Uuid),
            ColumnDef::new("client_id", ValueType::Uuid),
            ColumnDef::new("client_name", ValueType::Text),
            ColumnDef::new("month", ValueType::Date),
            ColumnDef::new("month_end", ValueType::Date),
            ColumnDef::new("cohort_month", ValueType::Date),
            ColumnDef::new("started_on", ValueType::Date),
            ColumnDef::new("ended_on", ValueType::Date),
            ColumnDef::new("state_at_month_end", ValueType::Text),
            ColumnDef::new("is_new_in_month", ValueType::Bool),
            ColumnDef::new("churned_in_month", ValueType::Bool),
            ColumnDef::new("reactivated_in_month", ValueType::Bool),
            ColumnDef::new("is_active_in_month", ValueType::Bool),
            ColumnDef::new("revenue_coverage_starts_on", ValueType::Date),
        ];
        const CLIENT_LIFECYCLE: &[ColumnDef] = &[
            ColumnDef::new("client_id", ValueType::Uuid),
            ColumnDef::new("org_id", ValueType::Uuid),
            ColumnDef::new("client_name", ValueType::Text),
            ColumnDef::new("state", ValueType::Text),
            ColumnDef::new("started_on", ValueType::Date),
            ColumnDef::new("ended_on", ValueType::Date),
            ColumnDef::new("end_reason", ValueType::Text),
            ColumnDef::new("created_at", ValueType::Timestamp),
            ColumnDef::new("updated_at", ValueType::Timestamp),
        ];
        const CLIENT_LIFECYCLE_EVENTS: &[ColumnDef] = &[
            ColumnDef::new("id", ValueType::Uuid),
            ColumnDef::new("org_id", ValueType::Uuid),
            ColumnDef::new("client_id", ValueType::Uuid),
            ColumnDef::new("state", ValueType::Text),
            ColumnDef::new("effective_on", ValueType::Date),
            ColumnDef::new("reason", ValueType::Text),
            ColumnDef::new("actor_user_id", ValueType::Uuid),
            ColumnDef::new("origin", ValueType::Text),
            ColumnDef::new("created_at", ValueType::Timestamp),
        ];
        // Per-version snapshot amounts are not additive: summing across the
        // append-only version history double-counts superseded rows. Only
        // the movement delta columns below are additive.
        const CONTRACT_REVENUE_VERSIONS: &[ColumnDef] = &[
            ColumnDef::new("id", ValueType::Uuid),
            ColumnDef::new("org_id", ValueType::Uuid),
            ColumnDef::new("contract_id", ValueType::Uuid),
            ColumnDef::new("client_id", ValueType::Uuid),
            ColumnDef::new("version_no", ValueType::Int),
            ColumnDef::new("origin", ValueType::Text),
            ColumnDef::new("is_opening", ValueType::Bool),
            ColumnDef::new("movement", ValueType::Text),
            ColumnDef::new("contract_type", ValueType::Text),
            ColumnDef::new("contract_status", ValueType::Text),
            ColumnDef::new("included", ValueType::Bool),
            ColumnDef::new("currency", ValueType::Text),
            ColumnDef::new("billing_frequency", ValueType::Text),
            ColumnDef::non_additive("period_amount_minor", ValueType::BigInt),
            ColumnDef::non_additive("monthly_amount_minor", ValueType::BigInt),
            ColumnDef::non_additive("unit_price_minor", ValueType::BigInt),
            ColumnDef::non_additive("unit_quantity", ValueType::BigInt),
            ColumnDef::new("contract_effective_from", ValueType::Date),
            ColumnDef::new("contract_effective_until", ValueType::Date),
            ColumnDef::new("version_effective_on", ValueType::Date),
            ColumnDef::new("base_currency", ValueType::Text),
            ColumnDef::non_additive("base_monthly_amount_minor", ValueType::BigInt),
            ColumnDef::new("fx_rate_used", ValueType::Numeric),
            ColumnDef::new("fx_rate_date", ValueType::Date),
            ColumnDef::new("fx_source", ValueType::Text),
            ColumnDef::new("recorded_at", ValueType::Timestamp),
            ColumnDef::new("recorded_by", ValueType::Uuid),
            ColumnDef::non_additive("mrr_amount_minor", ValueType::BigInt),
            ColumnDef::non_additive("base_mrr_amount_minor", ValueType::BigInt),
            ColumnDef::new("fx_status", ValueType::Text),
        ];
        const CONTRACT_REVENUE_MOVEMENTS: &[ColumnDef] = &[
            ColumnDef::new("version_id", ValueType::Uuid),
            ColumnDef::new("org_id", ValueType::Uuid),
            ColumnDef::new("contract_id", ValueType::Uuid),
            ColumnDef::new("client_id", ValueType::Uuid),
            ColumnDef::new("version_no", ValueType::Int),
            ColumnDef::new("origin", ValueType::Text),
            ColumnDef::new("is_opening", ValueType::Bool),
            ColumnDef::new("movement", ValueType::Text),
            ColumnDef::new("version_effective_on", ValueType::Date),
            ColumnDef::new("contract_type", ValueType::Text),
            ColumnDef::new("contract_status", ValueType::Text),
            ColumnDef::new("included", ValueType::Bool),
            ColumnDef::new("currency", ValueType::Text),
            ColumnDef::new("billing_frequency", ValueType::Text),
            ColumnDef::non_additive("period_amount_minor", ValueType::BigInt),
            ColumnDef::non_additive("monthly_amount_minor", ValueType::BigInt),
            ColumnDef::non_additive("unit_price_minor", ValueType::BigInt),
            ColumnDef::non_additive("unit_quantity", ValueType::BigInt),
            ColumnDef::non_additive("mrr_amount_minor", ValueType::BigInt),
            ColumnDef::new("base_currency", ValueType::Text),
            ColumnDef::non_additive("base_monthly_amount_minor", ValueType::BigInt),
            ColumnDef::non_additive("base_mrr_amount_minor", ValueType::BigInt),
            ColumnDef::new("fx_status", ValueType::Text),
            ColumnDef::new("previous_version_id", ValueType::Uuid),
            ColumnDef::new("previous_included", ValueType::Bool),
            ColumnDef::new("previous_currency", ValueType::Text),
            ColumnDef::new("previous_base_currency", ValueType::Text),
            ColumnDef::non_additive("previous_mrr_amount_minor", ValueType::BigInt),
            ColumnDef::non_additive("previous_base_mrr_amount_minor", ValueType::BigInt),
            ColumnDef::new("delta_mrr_amount_minor", ValueType::BigInt),
            ColumnDef::new("delta_base_mrr_amount_minor", ValueType::BigInt),
        ];
        const CONTRACT_REVENUE_COVERAGE: &[ColumnDef] = &[
            ColumnDef::new("org_id", ValueType::Uuid),
            ColumnDef::new("coverage_starts_on", ValueType::Date),
            ColumnDef::new("origin", ValueType::Text),
            ColumnDef::new("recorded_at", ValueType::Timestamp),
        ];
        match self {
            ViewId::Tickets => TICKETS,
            ViewId::TimeEntries => TIME_ENTRIES,
            ViewId::SlaOutcomes => SLA_OUTCOMES,
            ViewId::GapDays => GAP_DAYS,
            ViewId::FirstResponse => FIRST_RESPONSE,
            ViewId::ClientMargin => CLIENT_MARGIN,
            ViewId::UtilisationCapacityDaily => UTILISATION_CAPACITY_DAILY,
            ViewId::UtilisationActivityDaily => UTILISATION_ACTIVITY_DAILY,
            ViewId::TeamMembership => TEAM_MEMBERSHIP,
            ViewId::ProfitabilityRevenueFacts => PROFITABILITY_REVENUE_FACTS,
            ViewId::ProfitabilityCostFacts => PROFITABILITY_COST_FACTS,
            ViewId::ProfitabilityDaily => PROFITABILITY_DAILY,
            ViewId::InvoicePaymentFacts => INVOICE_PAYMENT_FACTS,
            ViewId::ClientCohortFacts => CLIENT_COHORT_FACTS,
            ViewId::ClientLifecycle => CLIENT_LIFECYCLE,
            ViewId::ClientLifecycleEvents => CLIENT_LIFECYCLE_EVENTS,
            ViewId::ContractRevenueVersions => CONTRACT_REVENUE_VERSIONS,
            ViewId::ContractRevenueMovements => CONTRACT_REVENUE_MOVEMENTS,
            ViewId::ContractRevenueCoverage => CONTRACT_REVENUE_COVERAGE,
        }
    }

    /// Columns this view allows v1 REPORT filters on (the writable part of
    /// the catalog boundary; narrower than the full projection on purpose —
    /// filtered-but-unselected columns surprise report consumers).
    pub const fn filterable(self) -> &'static [&'static str] {
        const TICKETS: &[&str] = &["board_id", "client_id", "site_id", "priority", "category"];
        const TIME_ENTRIES: &[&str] = &[
            "ticket_id",
            "user_id",
            "client_id",
            "billable",
            "work_type",
            "day_utc",
        ];
        const SLA_OUTCOMES: &[&str] = &[
            "policy_id",
            "assignee_id",
            "priority",
            "breached",
            "response_met",
            "resolution_met",
        ];
        const GAP_DAYS: &[&str] = &["user_id", "has_gap"];
        const FIRST_RESPONSE: &[&str] = &["client_id", "assignee_id"];
        const CLIENT_MARGIN: &[&str] = &["client_id"];
        const UTILISATION_CAPACITY_DAILY: &[&str] =
            &["user_id", "availability_status", "has_calendar", "day"];
        const UTILISATION_ACTIVITY_DAILY: &[&str] =
            &["user_id", "client_id", "work_type", "service_type", "day"];
        const TEAM_MEMBERSHIP: &[&str] = &["group_id", "user_id"];
        const PROFITABILITY_REVENUE_FACTS: &[&str] = &[
            "client_id",
            "contract_id",
            "fact_kind",
            "service_type",
            "fx_status",
            "currency",
            "occurred_on",
        ];
        const PROFITABILITY_COST_FACTS: &[&str] = &[
            "client_id",
            "user_id",
            "fact_kind",
            "service_type",
            "cost_status",
            "currency",
            "occurred_on",
        ];
        const PROFITABILITY_DAILY: &[&str] = &["client_id", "contract_id", "service_type", "day"];
        const INVOICE_PAYMENT_FACTS: &[&str] = &[
            "client_id",
            "contract_id",
            "fact_kind",
            "fx_status",
            "currency",
            "occurred_on",
            "invoice_id",
        ];
        const CLIENT_COHORT_FACTS: &[&str] = &[
            "client_id",
            "state_at_month_end",
            "cohort_month",
            "month",
            "is_active_in_month",
            "churned_in_month",
        ];
        const CLIENT_LIFECYCLE: &[&str] = &["client_id", "state"];
        const CLIENT_LIFECYCLE_EVENTS: &[&str] = &["client_id", "state", "origin"];
        const CONTRACT_REVENUE_VERSIONS: &[&str] = &[
            "client_id",
            "contract_id",
            "contract_type",
            "contract_status",
            "included",
            "currency",
            "fx_status",
            "origin",
            "movement",
            "version_effective_on",
        ];
        const CONTRACT_REVENUE_MOVEMENTS: &[&str] = &[
            "client_id",
            "contract_id",
            "contract_type",
            "contract_status",
            "included",
            "currency",
            "fx_status",
            "origin",
            "movement",
            "version_effective_on",
        ];
        const CONTRACT_REVENUE_COVERAGE: &[&str] = &["origin"];
        match self {
            ViewId::Tickets => TICKETS,
            ViewId::TimeEntries => TIME_ENTRIES,
            ViewId::SlaOutcomes => SLA_OUTCOMES,
            ViewId::GapDays => GAP_DAYS,
            ViewId::FirstResponse => FIRST_RESPONSE,
            ViewId::ClientMargin => CLIENT_MARGIN,
            ViewId::UtilisationCapacityDaily => UTILISATION_CAPACITY_DAILY,
            ViewId::UtilisationActivityDaily => UTILISATION_ACTIVITY_DAILY,
            ViewId::TeamMembership => TEAM_MEMBERSHIP,
            ViewId::ProfitabilityRevenueFacts => PROFITABILITY_REVENUE_FACTS,
            ViewId::ProfitabilityCostFacts => PROFITABILITY_COST_FACTS,
            ViewId::ProfitabilityDaily => PROFITABILITY_DAILY,
            ViewId::InvoicePaymentFacts => INVOICE_PAYMENT_FACTS,
            ViewId::ClientCohortFacts => CLIENT_COHORT_FACTS,
            ViewId::ClientLifecycle => CLIENT_LIFECYCLE,
            ViewId::ClientLifecycleEvents => CLIENT_LIFECYCLE_EVENTS,
            ViewId::ContractRevenueVersions => CONTRACT_REVENUE_VERSIONS,
            ViewId::ContractRevenueMovements => CONTRACT_REVENUE_MOVEMENTS,
            ViewId::ContractRevenueCoverage => CONTRACT_REVENUE_COVERAGE,
        }
    }
}

/// The client list as a read-model relation. `ops.v1_clients` (0059) is not
/// a [`ViewId`] — it is not a report source anyone may select columns from —
/// but the margin report needs it as the row SPINE, so the prebuilt-kind
/// compiler joins it. Kept here beside the other static identifiers so no
/// view name is ever spelled outside this module.
pub const CLIENTS_VIEW: &str = "ops.v1_clients";

/// Static column descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColumnDef {
    pub name: &'static str,
    pub value_type: ValueType,
    /// Whether `sum`/`avg` over this column is meaningful on its own.
    /// `false` for row-grain margin columns whose NULLs mark incomplete facts.
    pub additive: bool,
}

impl ColumnDef {
    pub const fn new(name: &'static str, value_type: ValueType) -> Self {
        Self {
            name,
            value_type,
            additive: true,
        }
    }

    pub const fn non_additive(name: &'static str, value_type: ValueType) -> Self {
        Self {
            name,
            value_type,
            additive: false,
        }
    }
}

/// Value classes shared between catalog types, bind parameters and output
/// decoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueType {
    Uuid,
    Text,
    Timestamp,
    Date,
    Int,
    BigInt,
    Bool,
    /// Exact numeric (`numeric(24,12)` FX snapshots). Not filterable or
    /// summable through the builder; grouping casts it to float8 for JSON.
    Numeric,
}

/// Filter operators supported by the v1 compiled reports. Operand typing is
/// enforced through [`ValueType`] matches in the builder, so e.g. a bool
/// operand can never reach a timestamp column. The serde encoding is the
/// `snake_case` slug (`lt_eq`, `is_null`, …) stored specs carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum FilterOp {
    Eq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    IsNull,
    IsNotNull,
}

impl FilterOp {
    /// SQL fragment for this operator against a `$N` placeholder. Constants
    /// only.
    pub const fn fragment(self) -> &'static str {
        match self {
            FilterOp::Eq => "=",
            FilterOp::NotEq => "<>",
            FilterOp::Lt => "<",
            FilterOp::LtEq => "<=",
            FilterOp::Gt => ">",
            FilterOp::GtEq => ">=",
            FilterOp::IsNull | FilterOp::IsNotNull => "IS",
        }
    }

    pub const fn takes_value(self) -> bool {
        !matches!(self, FilterOp::IsNull | FilterOp::IsNotNull)
    }
}

/// The single public entry point for turning a (view, column name) pair
/// into a validated identifier handle. Returns `None` for ANYTHING else —
/// this is the deliberate fail-closed seam.
#[must_use]
pub fn lookup_column(view: ViewId, name: &str) -> Option<&'static ColumnDef> {
    view.columns().iter().find(|c| c.name == name)
}

/// Funnels a filter-column name through BOTH the existence check and the
/// v1 filter allowlist. Fail closed on every miss.
///
/// # Errors
/// Unknown column names — the entire string space outside the static
/// catalogs, including any injection attempt — produce
/// [`ReportsError::UnknownColumn`].
pub fn resolve_filter_column(
    view: ViewId,
    name: &str,
) -> Result<&'static ColumnDef, crate::error::ReportsError> {
    if !view.filterable().contains(&name) {
        return Err(crate::error::ReportsError::UnknownColumn {
            view: view.qualified_name().to_string(),
            name: name.to_string(),
        });
    }
    lookup_column(view, name).ok_or_else(|| crate::error::ReportsError::UnknownColumn {
        view: view.qualified_name().to_string(),
        name: name.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_catalog_column_is_unique_per_view() {
        for view in ViewId::ALL {
            let mut seen: Vec<&str> = Vec::new();
            for col in view.columns() {
                assert!(
                    !seen.contains(&col.name),
                    "{view:?}: duplicate column {}",
                    col.name
                );
                seen.push(col.name);
            }
        }
    }

    #[test]
    fn filterable_columns_are_a_subset_of_the_projection() {
        for view in ViewId::ALL {
            for name in view.filterable() {
                assert!(
                    lookup_column(view, name).is_some(),
                    "{view:?}: filterable '{name}' missing from projection"
                );
            }
        }
    }

    #[test]
    fn qualified_names_carry_the_version_prefix() {
        for view in ViewId::ALL {
            let name = view.qualified_name();
            assert!(name.starts_with("ops.v1_"), "{name} lost its version");
            assert!(name[name.len() - name.len()..]
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.'));
        }
    }

    #[test]
    fn view_slugs_round_trip_strictly() {
        for view in ViewId::ALL {
            assert_eq!(ViewId::parse(view.slug()), Some(view));
            // The serde encoding must be exactly the slug.
            let json = serde_json::to_string(&view).unwrap();
            assert_eq!(json, format!("\"{}\"", view.slug()));
            assert_eq!(serde_json::from_str::<ViewId>(&json).unwrap(), view);
        }
        for bad in ["", "ops.v1_tickets", "TICKETS", "ticket", "' OR 1=1 --"] {
            assert_eq!(ViewId::parse(bad), None, "slug {bad:?} must not parse");
            assert!(serde_json::from_str::<ViewId>(&format!("\"{bad}\"")).is_err());
        }
    }

    #[test]
    fn personal_dimensions_are_real_columns() {
        // Views with no personal dimension are an explicit, closed set: a new
        // one has to be added here deliberately, so a view cannot become
        // org-wide-readable by forgetting to declare its dimension.
        const NO_PERSONAL_DIM: &[ViewId] = &[
            ViewId::ClientMargin,
            ViewId::ProfitabilityRevenueFacts,
            ViewId::ProfitabilityCostFacts,
            ViewId::ProfitabilityDaily,
            ViewId::InvoicePaymentFacts,
            ViewId::ClientCohortFacts,
            ViewId::ClientLifecycle,
            ViewId::ClientLifecycleEvents,
            ViewId::ContractRevenueVersions,
            ViewId::ContractRevenueMovements,
            ViewId::ContractRevenueCoverage,
        ];
        for view in ViewId::ALL {
            let Some(dim) = view.personal_dim() else {
                assert!(
                    NO_PERSONAL_DIM.contains(&view),
                    "{view:?}: undeclared personal dimension"
                );
                assert_ne!(
                    view.gate(),
                    AccessGate::None,
                    "{view:?}: a view without a personal dimension must carry an access gate"
                );
                continue;
            };
            assert!(
                lookup_column(view, dim).is_some(),
                "{view:?}: personal dim {dim} missing from projection"
            );
            assert_ne!(dim, "org_id", "tenancy column is never a report dimension");
        }
    }

    #[test]
    fn only_the_prebuilt_financial_view_is_unavailable_to_spec_authoring() {
        for view in ViewId::ALL {
            assert_eq!(
                view.authorable(),
                view != ViewId::ClientMargin,
                "{view:?}: authoring availability drifted"
            );
        }
    }

    #[test]
    fn time_anchors_are_typed_columns() {
        for view in ViewId::ALL {
            let (name, ty) = view.time_anchor().expect("every v1 view has one");
            let def = lookup_column(view, name).expect("anchor exists");
            assert_eq!(def.value_type, ty, "{view:?}: anchor type drift");
        }
    }

    #[test]
    fn every_view_has_metadata() {
        for view in ViewId::ALL {
            assert!(!view.blurb().is_empty(), "{view:?}: blurb");
            assert!(!view.grain().is_empty(), "{view:?}: grain");
            assert!(!view.coverage().is_empty(), "{view:?}: coverage");
            if view == ViewId::ClientMargin {
                assert!(
                    view.primary_key().is_empty(),
                    "client_margin has no exposed unique key"
                );
            } else {
                assert!(!view.primary_key().is_empty(), "{view:?}: primary key");
            }
            assert!(!view.metric_refs().is_empty(), "{view:?}: metric refs");
            assert!(!view.gate().permissions().is_empty(), "{view:?}: gates");
            for key in view.primary_key() {
                assert!(
                    lookup_column(view, key).is_some(),
                    "{view:?}: primary-key column {key} missing"
                );
            }
        }
    }
}
