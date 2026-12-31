//! Business-analytics report endpoints over the #423 curated marts.
//!
//! Purpose: the four specialized analytics surfaces whose shapes do not fit
//! the generic report-spec builder — utilization trends (#419),
//! forecast-vs-actual MRR (#420), profitability by client/contract/service
//! type (#421), and churn cohorts (#422).
//!
//! Every row source is a versioned `ops.v1_*` view; the active-entries
//! drill-down also joins `users`/`pg_timezone_names` to resolve the same
//! effective timezone the activity mart uses. Identifiers are static
//! catalog/constant strings; caller values bind through SQL parameters.
//! Financial surfaces enforce the same financial gate as report definitions,
//! cohort/client surfaces enforce the clients view gate, and restricted
//! clients are excluded from every row.

use crate::auth::middleware::{authed, require_permission};
use crate::error::{ApiError, ApiResult};
use crate::routes::analytics_common::{
    first_of_month, months_between, pct, require_visible_client_filter, resolve_month_range,
    restricted_client_ids, shift_month,
};
use crate::routes::report_defs::require_view_gate;
use crate::routes::ApiGeneration;
use crate::state::AppState;
use axum::{
    extract::{Query, State},
    http::Extensions,
    routing::get,
    Json, Router,
};
use chrono::{DateTime, Datelike, NaiveDate, Utc};
use core_domain::policy::{Action, Module, Permission};
use core_reports::ViewId;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Row, Transaction};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

/// Hard cap on rows returned by a grouped analytics report.
pub const ANALYTICS_ROW_LIMIT: i64 = 500;
/// Hard cap on drill-down rows.
pub const ANALYTICS_FACT_LIMIT: i64 = 500;

fn require_reporting_view(principal: &core_domain::entities::Principal) -> ApiResult<()> {
    require_permission(
        principal,
        Permission::Matrix {
            module: Module::Reporting,
            action: Action::View,
        },
    )
}

async fn begin_reporting(state: &AppState, org_id: Uuid) -> ApiResult<Transaction<'_, Postgres>> {
    let mut tx = state.reporting.begin().await.map_err(ApiError::from)?;
    core_db::set_org(&mut tx, org_id)
        .await
        .map_err(ApiError::from)?;
    Ok(tx)
}

// ---------------------------------------------------------------------------
// #419 — Utilization trends
// ---------------------------------------------------------------------------

/// Query for `GET /api/analytics/utilization`.
#[derive(Debug, Deserialize, IntoParams, ToSchema)]
pub struct UtilizationQuery {
    /// Inclusive local-day start (YYYY-MM-DD). Default: trailing 30 days.
    pub from: Option<NaiveDate>,
    /// Inclusive local-day end (YYYY-MM-DD).
    pub to: Option<NaiveDate>,
    /// Bucket granularity: `day` (default), `week` (ISO Monday) or `month`.
    pub bucket: Option<String>,
    /// Grouping dimension: `user` (default), `team` or `client`.
    pub group_by: Option<String>,
    /// Manager-only narrowing to one user; non-managers are always self-scoped.
    pub user_id: Option<Uuid>,
    /// Narrow to one scheduling-group (team).
    pub team_id: Option<Uuid>,
    /// Narrow to one client (including the unnamed no-client bucket via `unassigned`).
    pub client_id: Option<Uuid>,
    /// Narrow to one service-type bucket (time-category slug or raw work type).
    pub service_type: Option<String>,
    /// Billable flag filter on logged time: true = billable minutes, false = non-billable minutes.
    pub billable: Option<bool>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct UtilizationRow {
    /// Bucket start date (ISO date).
    pub period: NaiveDate,
    /// Group identifier (user, team or client); null for the unassigned bucket.
    pub group_id: Option<Uuid>,
    pub label: String,
    /// Available expected minutes; null for client grouping because capacity is per user, not per client.
    pub expected_minutes: Option<i64>,
    pub logged_minutes: i64,
    pub billable_minutes: i64,
    pub non_billable_minutes: i64,
    /// Billable minutes / expected minutes * 100, rounded to two decimals.
    pub utilization_pct: Option<f64>,
    pub entry_count: i64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct UtilizationSummary {
    pub expected_minutes: i64,
    pub logged_minutes: i64,
    pub billable_minutes: i64,
    pub non_billable_minutes: i64,
    pub utilization_pct: Option<f64>,
    pub entry_count: i64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AvailabilityWarning {
    pub user_id: Uuid,
    pub label: String,
    pub status: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct UtilizationReport {
    pub kind: String,
    pub view: String,
    pub from: NaiveDate,
    pub to: NaiveDate,
    pub bucket: String,
    pub group_by: String,
    pub rows: Vec<UtilizationRow>,
    pub summary: UtilizationSummary,
    pub warnings: Vec<AvailabilityWarning>,
    pub coverage: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Bucket {
    Day,
    Week,
    Month,
}

impl Bucket {
    fn parse(raw: Option<&str>) -> ApiResult<Self> {
        match raw.unwrap_or("day") {
            "day" => Ok(Bucket::Day),
            "week" => Ok(Bucket::Week),
            "month" => Ok(Bucket::Month),
            other => Err(ApiError::Validation(format!(
                "unknown bucket {other:?}; expected day, week or month"
            ))),
        }
    }
    fn slug(self) -> &'static str {
        match self {
            Bucket::Day => "day",
            Bucket::Week => "week",
            Bucket::Month => "month",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UtilizationGroup {
    User,
    Team,
    Client,
}

impl UtilizationGroup {
    fn parse(raw: Option<&str>) -> ApiResult<Self> {
        match raw.unwrap_or("user") {
            "user" => Ok(UtilizationGroup::User),
            "team" => Ok(UtilizationGroup::Team),
            "client" => Ok(UtilizationGroup::Client),
            other => Err(ApiError::Validation(format!(
                "unknown group_by {other:?}; expected user, team or client"
            ))),
        }
    }
    fn slug(self) -> &'static str {
        match self {
            UtilizationGroup::User => "user",
            UtilizationGroup::Team => "team",
            UtilizationGroup::Client => "client",
        }
    }
}

/// GET /api/analytics/utilization — utilization trends over the capacity and
/// activity marts. Non-managers are forced onto their own rows.
#[utoipa::path(
    operation_id = "analytics_utilization",
    get,
    path = "/api/analytics/utilization",
    tag = "reports",
    security(("bearer" = [])),
    params(UtilizationQuery),
    responses((status = 200, body = UtilizationReport), (status = 403, description = "missing reporting:view"))
)]
pub async fn utilization(
    State(state): State<AppState>,
    extensions: Extensions,
    Query(q): Query<UtilizationQuery>,
) -> ApiResult<Json<UtilizationReport>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_reporting_view(&authed.principal)?;
    let org_id = authed.principal.user.org_id;
    let now = Utc::now();
    let window = core_reports::resolve_window(q.from, q.to, now)
        .map_err(|e| ApiError::Validation(e.to_string()))?;
    let from = window.start.date_naive();
    let to = (window.end - chrono::Duration::days(1)).date_naive();
    let bucket = Bucket::parse(q.bucket.as_deref())?;
    let group = UtilizationGroup::parse(q.group_by.as_deref())?;
    let excluded = restricted_client_ids(&state, org_id, &authed.principal).await?;
    require_visible_client_filter(&excluded, q.client_id)?;

    let manager = authed.principal.is_owner_or_admin();
    let user_filter = if manager {
        q.user_id
    } else {
        Some(authed.principal.user.id)
    };
    let service_type = q
        .service_type
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let mut tx = begin_reporting(&state, org_id).await?;
    let bucket_expr = match bucket {
        Bucket::Day => "v.day".to_string(),
        Bucket::Week => "date_trunc('week', v.day)::date".to_string(),
        Bucket::Month => "date_trunc('month', v.day)::date".to_string(),
    };

    let rows: Vec<UtilizationRow> = match group {
        UtilizationGroup::User => {
            let sql = format!(
                r#"WITH cap AS (
                     SELECT {bucket_expr} AS period,
                            v.user_id,
                            max(v.user_display_name) AS label,
                            COALESCE(sum(v.expected_minutes), 0)::bigint AS expected_minutes
                     FROM ops.v1_utilisation_capacity_daily v
                     WHERE v.day >= $1 AND v.day <= $2
                       AND ($3::uuid IS NULL OR v.user_id = $3)
                       AND ($4::uuid IS NULL OR EXISTS (
                         SELECT 1 FROM ops.v1_team_membership tm
                         WHERE tm.org_id = v.org_id AND tm.user_id = v.user_id AND tm.group_id = $4))
                     GROUP BY 1, 2
                   ),
                   act AS (
                     SELECT {bucket_expr} AS period,
                            v.user_id,
                            max(v.user_display_name) AS label,
                            COALESCE(sum(CASE WHEN $5::boolean IS TRUE THEN v.billable_minutes
                                              WHEN $5::boolean IS FALSE THEN v.non_billable_minutes
                                              ELSE v.logged_minutes END), 0)::bigint AS logged_minutes,
                            COALESCE(sum(CASE WHEN $5::boolean IS NOT FALSE THEN v.billable_minutes ELSE 0 END), 0)::bigint AS billable_minutes,
                            COALESCE(sum(CASE WHEN $5::boolean IS NOT TRUE THEN v.non_billable_minutes ELSE 0 END), 0)::bigint AS non_billable_minutes,
                            COALESCE(sum(v.entry_count), 0)::bigint AS entry_count
                     FROM ops.v1_utilisation_activity_daily v
                     WHERE v.day >= $1 AND v.day <= $2
                       AND ($3::uuid IS NULL OR v.user_id = $3)
                       AND ($4::uuid IS NULL OR EXISTS (
                         SELECT 1 FROM ops.v1_team_membership tm
                         WHERE tm.org_id = v.org_id AND tm.user_id = v.user_id AND tm.group_id = $4))
                       AND (cardinality($6::uuid[]) = 0 OR v.client_id IS NULL OR NOT (v.client_id = ANY($6::uuid[])))
                       AND ($7::uuid IS NULL OR v.client_id = $7)
                       AND ($8::text IS NULL OR v.service_type = $8)
                     GROUP BY 1, 2
                   )
                   SELECT COALESCE(c.period, a.period) AS period,
                          COALESCE(c.user_id, a.user_id) AS group_id,
                          COALESCE(c.label, a.label, 'Unknown') AS label,
                          c.expected_minutes,
                          COALESCE(a.logged_minutes, 0)::bigint AS logged_minutes,
                          COALESCE(a.billable_minutes, 0)::bigint AS billable_minutes,
                          COALESCE(a.non_billable_minutes, 0)::bigint AS non_billable_minutes,
                          COALESCE(a.entry_count, 0)::bigint AS entry_count
                   FROM cap c
                   FULL OUTER JOIN act a ON a.period = c.period AND a.user_id = c.user_id
                   ORDER BY period, label"#
            );
            let db_rows = sqlx::query(&sql)
                .bind(from)
                .bind(to)
                .bind(user_filter)
                .bind(q.team_id)
                .bind(q.billable)
                .bind(&excluded)
                .bind(q.client_id)
                .bind(service_type.as_deref())
                .fetch_all(&mut *tx)
                .await?;
            db_rows
                .into_iter()
                .map(|r| {
                    let expected = r.try_get::<Option<i64>, _>("expected_minutes")?;
                    let billable = r.try_get::<i64, _>("billable_minutes")?;
                    Ok(UtilizationRow {
                        period: r.try_get("period")?,
                        group_id: r.try_get("group_id")?,
                        label: r.try_get("label")?,
                        expected_minutes: expected,
                        logged_minutes: r.try_get("logged_minutes")?,
                        billable_minutes: billable,
                        non_billable_minutes: r.try_get("non_billable_minutes")?,
                        utilization_pct: expected.and_then(|e| pct(billable, e)),
                        entry_count: r.try_get("entry_count")?,
                    })
                })
                .collect::<Result<Vec<_>, sqlx::Error>>()?
        }
        UtilizationGroup::Team => {
            let sql = format!(
                r#"WITH team_for AS (
                     SELECT DISTINCT ON (tm.user_id)
                            tm.user_id, tm.group_id, tm.group_name
                     FROM ops.v1_team_membership tm
                     WHERE ($4::uuid IS NULL OR tm.group_id = $4)
                     ORDER BY tm.user_id, tm.added_at, tm.group_id
                   ),
                   cap_raw AS (
                     SELECT {bucket_expr} AS period,
                            v.user_id,
                            COALESCE(sum(v.expected_minutes), 0)::bigint AS expected_minutes
                     FROM ops.v1_utilisation_capacity_daily v
                     WHERE v.day >= $1 AND v.day <= $2
                       AND ($3::uuid IS NULL OR v.user_id = $3)
                     GROUP BY 1, 2
                   ),
                   cap AS (
                     SELECT c.period, tf.group_id,
                            COALESCE(tf.group_name, 'Unassigned') AS label,
                            COALESCE(sum(c.expected_minutes), 0)::bigint AS expected_minutes
                     FROM cap_raw c
                     LEFT JOIN team_for tf ON tf.user_id = c.user_id
                     WHERE ($4::uuid IS NULL OR tf.group_id = $4)
                     GROUP BY 1, 2, 3
                   ),
                   act_raw AS (
                     SELECT {bucket_expr} AS period,
                            v.user_id,
                            COALESCE(sum(CASE WHEN $5::boolean IS TRUE THEN v.billable_minutes
                                              WHEN $5::boolean IS FALSE THEN v.non_billable_minutes
                                              ELSE v.logged_minutes END), 0)::bigint AS logged_minutes,
                            COALESCE(sum(CASE WHEN $5::boolean IS NOT FALSE THEN v.billable_minutes ELSE 0 END), 0)::bigint AS billable_minutes,
                            COALESCE(sum(CASE WHEN $5::boolean IS NOT TRUE THEN v.non_billable_minutes ELSE 0 END), 0)::bigint AS non_billable_minutes,
                            COALESCE(sum(v.entry_count), 0)::bigint AS entry_count
                     FROM ops.v1_utilisation_activity_daily v
                     WHERE v.day >= $1 AND v.day <= $2
                       AND ($3::uuid IS NULL OR v.user_id = $3)
                       AND (cardinality($6::uuid[]) = 0 OR v.client_id IS NULL OR NOT (v.client_id = ANY($6::uuid[])))
                       AND ($7::uuid IS NULL OR v.client_id = $7)
                       AND ($8::text IS NULL OR v.service_type = $8)
                     GROUP BY 1, 2
                   ),
                   act AS (
                     SELECT a.period, tf.group_id,
                            COALESCE(tf.group_name, 'Unassigned') AS label,
                            sum(a.logged_minutes)::bigint AS logged_minutes,
                            sum(a.billable_minutes)::bigint AS billable_minutes,
                            sum(a.non_billable_minutes)::bigint AS non_billable_minutes,
                            sum(a.entry_count)::bigint AS entry_count
                     FROM act_raw a
                     LEFT JOIN team_for tf ON tf.user_id = a.user_id
                     WHERE ($4::uuid IS NULL OR tf.group_id = $4)
                     GROUP BY 1, 2, 3
                   )
                   SELECT COALESCE(c.period, a.period) AS period,
                          COALESCE(c.group_id, a.group_id) AS group_id,
                          COALESCE(c.label, a.label, 'Unassigned') AS label,
                          c.expected_minutes,
                          COALESCE(a.logged_minutes, 0)::bigint AS logged_minutes,
                          COALESCE(a.billable_minutes, 0)::bigint AS billable_minutes,
                          COALESCE(a.non_billable_minutes, 0)::bigint AS non_billable_minutes,
                          COALESCE(a.entry_count, 0)::bigint AS entry_count
                   FROM cap c
                   FULL OUTER JOIN act a
                     ON a.period = c.period AND a.group_id IS NOT DISTINCT FROM c.group_id
                   ORDER BY period, label"#
            );
            let db_rows = sqlx::query(&sql)
                .bind(from)
                .bind(to)
                .bind(user_filter)
                .bind(q.team_id)
                .bind(q.billable)
                .bind(&excluded)
                .bind(q.client_id)
                .bind(service_type.as_deref())
                .fetch_all(&mut *tx)
                .await?;
            db_rows
                .into_iter()
                .map(|r| {
                    let expected = r.try_get::<Option<i64>, _>("expected_minutes")?;
                    let billable = r.try_get::<i64, _>("billable_minutes")?;
                    Ok(UtilizationRow {
                        period: r.try_get("period")?,
                        group_id: r.try_get("group_id")?,
                        label: r.try_get("label")?,
                        expected_minutes: expected,
                        logged_minutes: r.try_get("logged_minutes")?,
                        billable_minutes: billable,
                        non_billable_minutes: r.try_get("non_billable_minutes")?,
                        utilization_pct: expected.and_then(|e| pct(billable, e)),
                        entry_count: r.try_get("entry_count")?,
                    })
                })
                .collect::<Result<Vec<_>, sqlx::Error>>()?
        }
        UtilizationGroup::Client => {
            let sql = format!(
                r#"SELECT {bucket_expr} AS period,
                          v.client_id AS group_id,
                          COALESCE(max(v.client_name), 'Unassigned / no client') AS label,
                          NULL::bigint AS expected_minutes,
                          COALESCE(sum(CASE WHEN $5::boolean IS TRUE THEN v.billable_minutes
                                            WHEN $5::boolean IS FALSE THEN v.non_billable_minutes
                                            ELSE v.logged_minutes END), 0)::bigint AS logged_minutes,
                          COALESCE(sum(CASE WHEN $5::boolean IS NOT FALSE THEN v.billable_minutes ELSE 0 END), 0)::bigint AS billable_minutes,
                          COALESCE(sum(CASE WHEN $5::boolean IS NOT TRUE THEN v.non_billable_minutes ELSE 0 END), 0)::bigint AS non_billable_minutes,
                          COALESCE(sum(v.entry_count), 0)::bigint AS entry_count
                   FROM ops.v1_utilisation_activity_daily v
                   WHERE v.day >= $1 AND v.day <= $2
                     AND ($3::uuid IS NULL OR v.user_id = $3)
                     AND ($4::uuid IS NULL OR EXISTS (
                       SELECT 1 FROM ops.v1_team_membership tm
                       WHERE tm.org_id = v.org_id AND tm.user_id = v.user_id AND tm.group_id = $4))
                     AND (cardinality($6::uuid[]) = 0 OR v.client_id IS NULL OR NOT (v.client_id = ANY($6::uuid[])))
                     AND ($7::uuid IS NULL OR v.client_id = $7)
                     AND ($8::text IS NULL OR v.service_type = $8)
                   GROUP BY 1, 2
                   ORDER BY period, label"#
            );
            let db_rows = sqlx::query(&sql)
                .bind(from)
                .bind(to)
                .bind(user_filter)
                .bind(q.team_id)
                .bind(q.billable)
                .bind(&excluded)
                .bind(q.client_id)
                .bind(service_type.as_deref())
                .fetch_all(&mut *tx)
                .await?;
            db_rows
                .into_iter()
                .map(|r| {
                    let billable = r.try_get::<i64, _>("billable_minutes")?;
                    Ok(UtilizationRow {
                        period: r.try_get("period")?,
                        group_id: r.try_get("group_id")?,
                        label: r.try_get("label")?,
                        expected_minutes: None,
                        logged_minutes: r.try_get("logged_minutes")?,
                        billable_minutes: billable,
                        non_billable_minutes: r.try_get("non_billable_minutes")?,
                        utilization_pct: None,
                        entry_count: r.try_get("entry_count")?,
                    })
                })
                .collect::<Result<Vec<_>, sqlx::Error>>()?
        }
    };

    let expected_total: i64 = if group == UtilizationGroup::Client {
        let row = sqlx::query(
            r#"SELECT COALESCE(sum(v.expected_minutes), 0)::bigint AS expected_minutes
               FROM ops.v1_utilisation_capacity_daily v
               WHERE v.day >= $1 AND v.day <= $2
                 AND ($3::uuid IS NULL OR v.user_id = $3)
                 AND ($4::uuid IS NULL OR EXISTS (
                   SELECT 1 FROM ops.v1_team_membership tm
                   WHERE tm.org_id = v.org_id AND tm.user_id = v.user_id AND tm.group_id = $4))"#,
        )
        .bind(from)
        .bind(to)
        .bind(user_filter)
        .bind(q.team_id)
        .fetch_one(&mut *tx)
        .await?;
        row.try_get("expected_minutes")?
    } else {
        rows.iter().filter_map(|r| r.expected_minutes).sum::<i64>()
    };

    let warnings_rows = sqlx::query(
        r#"SELECT DISTINCT ON (v.user_id)
                  v.user_id, v.user_display_name, v.availability_status
           FROM ops.v1_utilisation_capacity_daily v
           WHERE v.day >= $1 AND v.day <= $2
             AND v.availability_status <> 'available'
             AND ($3::uuid IS NULL OR v.user_id = $3)
             AND ($4::uuid IS NULL OR EXISTS (
               SELECT 1 FROM ops.v1_team_membership tm
               WHERE tm.org_id = v.org_id AND tm.user_id = v.user_id AND tm.group_id = $4))
           ORDER BY v.user_id, v.availability_status"#,
    )
    .bind(from)
    .bind(to)
    .bind(user_filter)
    .bind(q.team_id)
    .fetch_all(&mut *tx)
    .await?;
    let warnings: Vec<AvailabilityWarning> = warnings_rows
        .into_iter()
        .map(|r| {
            Ok::<_, sqlx::Error>(AvailabilityWarning {
                user_id: r.try_get("user_id")?,
                label: r.try_get("user_display_name")?,
                status: r.try_get("availability_status")?,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;

    tx.rollback().await.map_err(ApiError::from)?;

    let logged_total: i64 = rows.iter().map(|r| r.logged_minutes).sum();
    let billable_total: i64 = rows.iter().map(|r| r.billable_minutes).sum();
    let non_billable_total: i64 = rows.iter().map(|r| r.non_billable_minutes).sum();
    let entry_total: i64 = rows.iter().map(|r| r.entry_count).sum();
    let summary = UtilizationSummary {
        expected_minutes: expected_total,
        logged_minutes: logged_total,
        billable_minutes: billable_total,
        non_billable_minutes: non_billable_total,
        utilization_pct: pct(billable_total, expected_total),
        entry_count: entry_total,
    };
    Ok(Json(UtilizationReport {
        kind: "utilization".into(),
        view: ViewId::UtilisationActivityDaily.qualified_name().into(),
        from,
        to,
        bucket: bucket.slug().into(),
        group_by: group.slug().into(),
        rows,
        summary,
        warnings,
        coverage: ViewId::UtilisationCapacityDaily.coverage().into(),
    }))
}

// ---------------------------------------------------------------------------
// #420 — Forecast-vs-actual MRR
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, IntoParams, ToSchema)]
pub struct MrrVarianceQuery {
    pub from: Option<NaiveDate>,
    pub to: Option<NaiveDate>,
    pub client_id: Option<Uuid>,
    pub contract_type: Option<String>,
    pub currency: Option<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct MrrMovementBreakdown {
    pub movement: String,
    pub base_minor: i64,
    pub unconverted_count: i64,
    pub count: i64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MrrVarianceMonth {
    pub month: NaiveDate,
    pub expected_base_minor: i64,
    pub expected_unconverted_count: i64,
    pub expected_complete: bool,
    pub actual_base_minor: i64,
    pub actual_unconverted_count: i64,
    pub actual_complete: bool,
    pub collected_base_minor: i64,
    pub collected_unconverted_count: i64,
    pub variance_base_minor: Option<i64>,
    pub pre_coverage: bool,
    pub partial_coverage: bool,
    pub movements: Vec<MrrMovementBreakdown>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MrrVarianceSummary {
    pub expected_base_minor: i64,
    pub actual_base_minor: i64,
    pub collected_base_minor: i64,
    pub variance_base_minor: Option<i64>,
    pub expected_unconverted_count: i64,
    pub actual_unconverted_count: i64,
    pub collected_unconverted_count: i64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MrrVarianceReport {
    pub kind: String,
    pub view: String,
    pub from: NaiveDate,
    pub to: NaiveDate,
    pub coverage_starts_on: Option<NaiveDate>,
    pub rows: Vec<MrrVarianceMonth>,
    pub summary: MrrVarianceSummary,
    pub warnings: Vec<String>,
}

/// GET /api/analytics/mrr-variance — expected (effective-dated contract
/// versions) vs actual invoiced recurring revenue and collected payments.
#[utoipa::path(
    operation_id = "analytics_mrr_variance",
    get,
    path = "/api/analytics/mrr-variance",
    tag = "reports",
    security(("bearer" = [])),
    params(MrrVarianceQuery),
    responses((status = 200, body = MrrVarianceReport), (status = 403, description = "missing financial gate"))
)]
pub async fn mrr_variance(
    State(state): State<AppState>,
    extensions: Extensions,
    Query(q): Query<MrrVarianceQuery>,
) -> ApiResult<Json<MrrVarianceReport>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_reporting_view(&authed.principal)?;
    require_view_gate(&authed.principal, ViewId::ContractRevenueVersions)?;
    let org_id = authed.principal.user.org_id;
    let (from, to) = resolve_month_range(q.from, q.to, Utc::now())?;
    let excluded = restricted_client_ids(&state, org_id, &authed.principal).await?;
    require_visible_client_filter(&excluded, q.client_id)?;
    let contract_type = q
        .contract_type
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let currency = q
        .currency
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut tx = begin_reporting(&state, org_id).await?;
    let coverage: Option<NaiveDate> = sqlx::query_scalar(
        "SELECT coverage_starts_on FROM ops.v1_contract_revenue_coverage LIMIT 1",
    )
    .fetch_optional(&mut *tx)
    .await?;

    // Expected MRR per month: latest version per contract effective on or
    // before month end. Snapshot filters (client, contract type, currency)
    // apply AFTER that selection so a superseded version of another type or
    // currency can never be picked; the term check runs after selection too.
    let expected_rows = sqlx::query(
        r#"WITH months AS (
             SELECT generate_series($1::date, $2::date, interval '1 month')::date AS month
           ),
           latest AS (
             SELECT DISTINCT ON (m.month, cv.contract_id)
                    m.month, cv.contract_id, cv.client_id, cv.contract_type, cv.currency,
                    cv.included, cv.fx_status, cv.base_mrr_amount_minor,
                    cv.contract_effective_from, cv.contract_effective_until
             FROM months m
             JOIN ops.v1_contract_revenue_versions cv
               ON cv.version_effective_on <= (m.month + interval '1 month' - interval '1 day')::date
             ORDER BY m.month, cv.contract_id, cv.version_no DESC
           )
           SELECT month,
                  COALESCE(sum(CASE
                    WHEN included
                     AND contract_effective_from <= (month + interval '1 month' - interval '1 day')::date
                     AND (contract_effective_until IS NULL OR contract_effective_until >= (month + interval '1 month' - interval '1 day')::date)
                     AND fx_status <> 'unconverted'
                    THEN COALESCE(base_mrr_amount_minor, 0) ELSE 0 END), 0)::bigint AS base_minor,
                  count(*) FILTER (
                    WHERE included
                      AND contract_effective_from <= (month + interval '1 month' - interval '1 day')::date
                      AND (contract_effective_until IS NULL OR contract_effective_until >= (month + interval '1 month' - interval '1 day')::date)
                      AND fx_status = 'unconverted'
                  )::bigint AS unconverted_count
           FROM latest
           WHERE ($3::uuid IS NULL OR client_id = $3)
             AND ($4::text IS NULL OR contract_type = $4)
             AND ($5::text IS NULL OR currency = $5)
             AND (cardinality($6::uuid[]) = 0 OR client_id IS NULL OR NOT (client_id = ANY($6::uuid[])))
           GROUP BY month
           ORDER BY month"#,
    )
    .bind(from)
    .bind(to)
    .bind(q.client_id)
    .bind(contract_type)
    .bind(currency)
    .bind(&excluded)
    .fetch_all(&mut *tx)
    .await?;

    let actual_rows = sqlx::query(
        r#"SELECT date_trunc('month', rf.occurred_on)::date AS month,
                  COALESCE(sum(CASE WHEN rf.fx_status <> 'unconverted' THEN COALESCE(rf.base_amount_minor, 0) ELSE 0 END), 0)::bigint AS base_minor,
                  count(*) FILTER (WHERE rf.fx_status = 'unconverted')::bigint AS unconverted_count
           FROM ops.v1_profitability_revenue_facts rf
           JOIN LATERAL (
             SELECT cv.included, cv.contract_type
             FROM ops.v1_contract_revenue_versions cv
             WHERE cv.contract_id = rf.contract_id
               AND cv.client_id = rf.client_id
               AND cv.version_effective_on <= rf.occurred_on
             ORDER BY cv.version_no DESC
             LIMIT 1
           ) cv ON TRUE
           WHERE rf.occurred_on >= $1
             AND rf.occurred_on < ($2::date + interval '1 month')
             AND rf.contract_id IS NOT NULL
             AND cv.included
             AND cv.contract_type IN ('recurring', 'retainer', 'per_unit')
             AND ($4::text IS NULL OR cv.contract_type = $4)
             AND ($3::uuid IS NULL OR rf.client_id = $3)
             AND ($5::text IS NULL OR rf.currency = $5)
             AND (cardinality($6::uuid[]) = 0 OR rf.client_id IS NULL OR NOT (rf.client_id = ANY($6::uuid[])))
           GROUP BY 1
           ORDER BY 1"#,
    )
    .bind(from)
    .bind(to)
    .bind(q.client_id)
    .bind(contract_type)
    .bind(currency)
    .bind(&excluded)
    .fetch_all(&mut *tx)
    .await?;

    let collected_rows = sqlx::query(
        r#"SELECT date_trunc('month', f.occurred_on)::date AS month,
                  COALESCE(sum(CASE WHEN f.fx_status <> 'unconverted' THEN COALESCE(f.base_amount_minor, 0) ELSE 0 END), 0)::bigint AS base_minor,
                  count(*) FILTER (WHERE f.fx_status = 'unconverted')::bigint AS unconverted_count
           FROM ops.v1_invoice_payment_facts f
           JOIN LATERAL (
             SELECT cv.included, cv.contract_type
             FROM ops.v1_contract_revenue_versions cv
             WHERE cv.contract_id = f.contract_id
               AND cv.client_id = f.client_id
               AND cv.version_effective_on <= f.occurred_on
             ORDER BY cv.version_no DESC
             LIMIT 1
           ) cv ON TRUE
           WHERE f.fact_kind = 'payment'
             AND f.occurred_on >= $1
             AND f.occurred_on < ($2::date + interval '1 month')
             AND f.contract_id IS NOT NULL
             AND cv.included
             AND cv.contract_type IN ('recurring', 'retainer', 'per_unit')
             AND ($4::text IS NULL OR cv.contract_type = $4)
             AND ($3::uuid IS NULL OR f.client_id = $3)
             AND ($5::text IS NULL OR f.currency = $5)
             AND (cardinality($6::uuid[]) = 0 OR f.client_id IS NULL OR NOT (f.client_id = ANY($6::uuid[])))
           GROUP BY 1
           ORDER BY 1"#,
    )
    .bind(from)
    .bind(to)
    .bind(q.client_id)
    .bind(contract_type)
    .bind(currency)
    .bind(&excluded)
    .fetch_all(&mut *tx)
    .await?;

    let movement_rows = sqlx::query(
        r#"SELECT date_trunc('month', mv.version_effective_on)::date AS month,
                  mv.movement,
                  COALESCE(sum(CASE WHEN mv.delta_base_mrr_amount_minor IS NOT NULL
                                    THEN mv.delta_base_mrr_amount_minor ELSE 0 END), 0)::bigint AS base_minor,
                  count(*) FILTER (WHERE mv.delta_base_mrr_amount_minor IS NULL)::bigint AS unconverted_count,
                  count(*)::bigint AS movement_count
           FROM ops.v1_contract_revenue_movements mv
           WHERE mv.version_effective_on >= $1
             AND mv.version_effective_on < ($2::date + interval '1 month')
             AND NOT mv.is_opening
             AND ($3::uuid IS NULL OR mv.client_id = $3)
             AND ($4::text IS NULL OR mv.contract_type = $4)
             AND ($5::text IS NULL OR mv.currency = $5)
             AND (cardinality($6::uuid[]) = 0 OR mv.client_id IS NULL OR NOT (mv.client_id = ANY($6::uuid[])))
           GROUP BY 1, 2
           ORDER BY 1, 2"#,
    )
    .bind(from)
    .bind(to)
    .bind(q.client_id)
    .bind(contract_type)
    .bind(currency)
    .bind(&excluded)
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await.map_err(ApiError::from)?;

    let mut expected: HashMap<NaiveDate, (i64, i64)> = HashMap::new();
    for r in expected_rows {
        expected.insert(
            r.try_get("month")?,
            (r.try_get("base_minor")?, r.try_get("unconverted_count")?),
        );
    }
    let mut actual: HashMap<NaiveDate, (i64, i64)> = HashMap::new();
    for r in actual_rows {
        actual.insert(
            r.try_get("month")?,
            (r.try_get("base_minor")?, r.try_get("unconverted_count")?),
        );
    }
    let mut collected: HashMap<NaiveDate, (i64, i64)> = HashMap::new();
    for r in collected_rows {
        collected.insert(
            r.try_get("month")?,
            (r.try_get("base_minor")?, r.try_get("unconverted_count")?),
        );
    }
    let mut movements: BTreeMap<NaiveDate, Vec<MrrMovementBreakdown>> = BTreeMap::new();
    for r in movement_rows {
        let month: NaiveDate = r.try_get("month")?;
        movements
            .entry(month)
            .or_default()
            .push(MrrMovementBreakdown {
                movement: r.try_get("movement")?,
                base_minor: r.try_get("base_minor")?,
                unconverted_count: r.try_get("unconverted_count")?,
                count: r.try_get("movement_count")?,
            });
    }

    let coverage_month = coverage.map(first_of_month);
    let mut rows = Vec::new();
    let mut month = from;
    while month <= to {
        let (exp, exp_unconv) = expected.get(&month).copied().unwrap_or((0, 0));
        let (act, act_unconv) = actual.get(&month).copied().unwrap_or((0, 0));
        let (col, col_unconv) = collected.get(&month).copied().unwrap_or((0, 0));
        let pre_coverage = coverage_month.is_none_or(|c| month < c);
        let partial_coverage = coverage.is_some_and(|c| first_of_month(c) == month && c > month);
        let expected_complete = !pre_coverage && !partial_coverage && exp_unconv == 0;
        let actual_complete = !partial_coverage && act_unconv == 0;
        let variance = if expected_complete && actual_complete {
            Some(act - exp)
        } else {
            None
        };
        rows.push(MrrVarianceMonth {
            month,
            expected_base_minor: exp,
            expected_unconverted_count: exp_unconv,
            expected_complete,
            actual_base_minor: act,
            actual_unconverted_count: act_unconv,
            actual_complete,
            collected_base_minor: col,
            collected_unconverted_count: col_unconv,
            variance_base_minor: variance,
            pre_coverage,
            partial_coverage,
            movements: movements.remove(&month).unwrap_or_default(),
        });
        month = shift_month(month, 1);
    }

    let exp_total: i64 = rows.iter().map(|r| r.expected_base_minor).sum();
    let act_total: i64 = rows.iter().map(|r| r.actual_base_minor).sum();
    let col_total: i64 = rows.iter().map(|r| r.collected_base_minor).sum();
    let exp_unconv: i64 = rows.iter().map(|r| r.expected_unconverted_count).sum();
    let act_unconv: i64 = rows.iter().map(|r| r.actual_unconverted_count).sum();
    let col_unconv: i64 = rows.iter().map(|r| r.collected_unconverted_count).sum();
    let all_complete = exp_unconv == 0
        && act_unconv == 0
        && rows.iter().all(|r| !r.pre_coverage && !r.partial_coverage);
    let mut warnings = Vec::new();
    if rows.iter().any(|r| r.pre_coverage) || (coverage.is_none() && !rows.is_empty()) {
        warnings.push(match coverage {
            Some(c) => format!("Recurring-revenue history starts {c}; earlier months show no expected MRR."),
            None => "No recurring-revenue history coverage has been recorded yet; expected MRR is unavailable.".into(),
        });
    }
    if let Some(c) = coverage {
        if rows.iter().any(|r| r.partial_coverage) {
            warnings.push(format!(
                "Recurring-revenue history starts {c}; the cutover month is partial, so its variance is withheld."
            ));
        }
    }
    if exp_unconv > 0 || act_unconv > 0 || col_unconv > 0 {
        warnings.push("Some foreign-currency rows have no locked FX snapshot and are surfaced as unconverted, not converted on read.".into());
    }
    Ok(Json(MrrVarianceReport {
        kind: "mrr_variance".into(),
        view: ViewId::ContractRevenueVersions.qualified_name().into(),
        from,
        to,
        coverage_starts_on: coverage,
        rows,
        summary: MrrVarianceSummary {
            expected_base_minor: exp_total,
            actual_base_minor: act_total,
            collected_base_minor: col_total,
            variance_base_minor: all_complete.then_some(act_total - exp_total),
            expected_unconverted_count: exp_unconv,
            actual_unconverted_count: act_unconv,
            collected_unconverted_count: col_unconv,
        },
        warnings,
    }))
}

// ---------------------------------------------------------------------------
// #421 — Profitability
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, IntoParams, ToSchema)]
pub struct ProfitabilityQuery {
    pub from: Option<NaiveDate>,
    pub to: Option<NaiveDate>,
    /// `client` (default), `contract` or `service_type`.
    pub group_by: Option<String>,
    pub client_id: Option<Uuid>,
    pub contract_id: Option<Uuid>,
    pub service_type: Option<String>,
    /// Sort column: `label`, `revenue_base_minor`, `cost_base_minor`, `margin_base_minor`,
    /// `costed_minutes` or `uncosted_minutes`.
    pub sort: Option<String>,
    /// `asc` (default) or `desc`.
    pub direction: Option<String>,
    pub limit: Option<i64>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ProfitabilityRow {
    pub group_key: String,
    pub group_id: Option<Uuid>,
    pub label: String,
    pub revenue_base_minor: i64,
    pub cost_base_minor: i64,
    pub margin_base_minor: Option<i64>,
    pub margin_pct: Option<f64>,
    pub unconverted_revenue_count: i64,
    pub unknown_cost_count: i64,
    pub costed_minutes: i64,
    pub uncosted_minutes: i64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ProfitabilitySummary {
    pub revenue_base_minor: i64,
    pub cost_base_minor: i64,
    pub margin_base_minor: Option<i64>,
    pub margin_pct: Option<f64>,
    pub unconverted_revenue_count: i64,
    pub unknown_cost_count: i64,
    pub costed_minutes: i64,
    pub uncosted_minutes: i64,
    pub groups: i64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ProfitabilityReport {
    pub kind: String,
    pub view: String,
    pub from: NaiveDate,
    pub to: NaiveDate,
    pub group_by: String,
    pub rows: Vec<ProfitabilityRow>,
    pub summary: ProfitabilitySummary,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProfitGroup {
    Client,
    Contract,
    ServiceType,
}

impl ProfitGroup {
    fn parse(raw: Option<&str>) -> ApiResult<Self> {
        match raw.unwrap_or("client") {
            "client" => Ok(ProfitGroup::Client),
            "contract" => Ok(ProfitGroup::Contract),
            "service_type" => Ok(ProfitGroup::ServiceType),
            other => Err(ApiError::Validation(format!(
                "unknown group_by {other:?}; expected client, contract or service_type"
            ))),
        }
    }
    fn slug(self) -> &'static str {
        match self {
            ProfitGroup::Client => "client",
            ProfitGroup::Contract => "contract",
            ProfitGroup::ServiceType => "service_type",
        }
    }
}

fn profit_group_sql(group: ProfitGroup) -> (&'static str, &'static str, &'static str) {
    // (group_id expr, group_key expr, label expr)
    match group {
        ProfitGroup::Client => (
            "pd.client_id",
            "COALESCE(pd.client_id::text, 'unassigned')",
            "COALESCE(max(pd.client_name), 'Unassigned / internal')",
        ),
        ProfitGroup::Contract => (
            "pd.contract_id",
            "COALESCE(pd.contract_id::text, 'non_contract')",
            "COALESCE(max((SELECT rf.contract_name FROM ops.v1_profitability_revenue_facts rf \
              WHERE rf.org_id = pd.org_id AND rf.contract_id = pd.contract_id LIMIT 1)), \
              CASE WHEN pd.contract_id IS NULL THEN 'Non-contract' ELSE 'Contract ' || pd.contract_id::text END)",
        ),
        ProfitGroup::ServiceType => (
            "NULL::uuid",
            "pd.service_type",
            "pd.service_type",
        ),
    }
}

fn profit_sort_expr(sort: Option<&str>) -> ApiResult<&'static str> {
    let expr = match sort.unwrap_or("label") {
        "label" => "label",
        "revenue_base_minor" => "revenue_base_minor",
        "cost_base_minor" => "cost_base_minor",
        "margin_base_minor" => "margin_base_minor",
        "costed_minutes" => "costed_minutes",
        "uncosted_minutes" => "uncosted_minutes",
        other => {
            return Err(ApiError::Validation(format!(
                "unknown sort {other:?}; expected label, revenue_base_minor, cost_base_minor, margin_base_minor, costed_minutes or uncosted_minutes"
            )))
        }
    };
    Ok(expr)
}

/// GET /api/analytics/profitability — revenue, cost, margin and minutes by
/// client, contract or service type.
#[utoipa::path(
    operation_id = "analytics_profitability",
    get,
    path = "/api/analytics/profitability",
    tag = "reports",
    security(("bearer" = [])),
    params(ProfitabilityQuery),
    responses((status = 200, body = ProfitabilityReport), (status = 403, description = "missing financial gate"))
)]
pub async fn profitability(
    State(state): State<AppState>,
    extensions: Extensions,
    Query(q): Query<ProfitabilityQuery>,
) -> ApiResult<Json<ProfitabilityReport>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_reporting_view(&authed.principal)?;
    require_view_gate(&authed.principal, ViewId::ProfitabilityDaily)?;
    let org_id = authed.principal.user.org_id;
    let window = core_reports::resolve_window(q.from, q.to, Utc::now())
        .map_err(|e| ApiError::Validation(e.to_string()))?;
    let from = window.start.date_naive();
    let to = (window.end - chrono::Duration::days(1)).date_naive();
    let group = ProfitGroup::parse(q.group_by.as_deref())?;
    let sort_expr = profit_sort_expr(q.sort.as_deref())?;
    let direction = match q.direction.as_deref().unwrap_or("asc") {
        "asc" => "ASC",
        "desc" => "DESC",
        other => {
            return Err(ApiError::Validation(format!(
                "unknown direction {other:?}; expected asc or desc"
            )))
        }
    };
    let raw_limit = q.limit.unwrap_or(200);
    core_reports::validate_limit_raw(raw_limit).map_err(|e| ApiError::Validation(e.to_string()))?;
    let limit = core_reports::clamp_limit(Some(raw_limit));
    let excluded = restricted_client_ids(&state, org_id, &authed.principal).await?;
    require_visible_client_filter(&excluded, q.client_id)?;
    let service_type = q
        .service_type
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let (id_expr, key_expr, label_expr) = profit_group_sql(group);
    let filter = r#"pd.day >= $1 AND pd.day <= $2
        AND ($3::uuid IS NULL OR pd.client_id = $3)
        AND ($4::uuid IS NULL OR pd.contract_id = $4)
        AND ($5::text IS NULL OR pd.service_type = $5)
        AND (cardinality($6::uuid[]) = 0 OR pd.client_id IS NULL OR NOT (pd.client_id = ANY($6::uuid[])))"#;

    let mut tx = begin_reporting(&state, org_id).await?;
    let sql = format!(
        r#"SELECT {id_expr} AS group_id,
                  {key_expr} AS group_key,
                  {label_expr} AS label,
                  COALESCE(sum(pd.revenue_base_minor), 0)::bigint AS revenue_base_minor,
                  COALESCE(sum(pd.cost_base_minor), 0)::bigint AS cost_base_minor,
                  CASE WHEN sum(pd.unconverted_revenue_count) > 0 OR sum(pd.unknown_cost_count) > 0
                       THEN NULL
                       ELSE (sum(pd.revenue_base_minor) - sum(pd.cost_base_minor))::bigint END AS margin_base_minor,
                  COALESCE(sum(pd.unconverted_revenue_count), 0)::bigint AS unconverted_revenue_count,
                  COALESCE(sum(pd.unknown_cost_count), 0)::bigint AS unknown_cost_count,
                  COALESCE(sum(pd.costed_minutes), 0)::bigint AS costed_minutes,
                  COALESCE(sum(pd.uncosted_minutes), 0)::bigint AS uncosted_minutes
           FROM ops.v1_profitability_daily pd
           WHERE {filter}
           GROUP BY 1, 2
           ORDER BY {sort_expr} {direction} NULLS LAST, group_key
           LIMIT $7"#
    );
    let rows = sqlx::query(&sql)
        .bind(from)
        .bind(to)
        .bind(q.client_id)
        .bind(q.contract_id)
        .bind(service_type)
        .bind(&excluded)
        .bind(limit)
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .map(|r| {
            let revenue: i64 = r.try_get("revenue_base_minor")?;
            let margin: Option<i64> = r.try_get("margin_base_minor")?;
            Ok::<_, sqlx::Error>(ProfitabilityRow {
                group_key: r.try_get("group_key")?,
                group_id: r.try_get("group_id")?,
                label: r.try_get("label")?,
                revenue_base_minor: revenue,
                cost_base_minor: r.try_get("cost_base_minor")?,
                margin_base_minor: margin,
                margin_pct: margin.and_then(|m| pct(m, revenue)),
                unconverted_revenue_count: r.try_get("unconverted_revenue_count")?,
                unknown_cost_count: r.try_get("unknown_cost_count")?,
                costed_minutes: r.try_get("costed_minutes")?,
                uncosted_minutes: r.try_get("uncosted_minutes")?,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;

    let summary_sql = format!(
        r#"SELECT COALESCE(sum(pd.revenue_base_minor), 0)::bigint AS revenue_base_minor,
                  COALESCE(sum(pd.cost_base_minor), 0)::bigint AS cost_base_minor,
                  CASE WHEN sum(pd.unconverted_revenue_count) > 0 OR sum(pd.unknown_cost_count) > 0
                       THEN NULL
                       ELSE (sum(pd.revenue_base_minor) - sum(pd.cost_base_minor))::bigint END AS margin_base_minor,
                  COALESCE(sum(pd.unconverted_revenue_count), 0)::bigint AS unconverted_revenue_count,
                  COALESCE(sum(pd.unknown_cost_count), 0)::bigint AS unknown_cost_count,
                  COALESCE(sum(pd.costed_minutes), 0)::bigint AS costed_minutes,
                  COALESCE(sum(pd.uncosted_minutes), 0)::bigint AS uncosted_minutes,
                  count(DISTINCT {key_expr})::bigint AS groups
           FROM ops.v1_profitability_daily pd
           WHERE {filter}"#
    );
    let summary_row = sqlx::query(&summary_sql)
        .bind(from)
        .bind(to)
        .bind(q.client_id)
        .bind(q.contract_id)
        .bind(service_type)
        .bind(&excluded)
        .fetch_one(&mut *tx)
        .await?;
    tx.rollback().await.map_err(ApiError::from)?;
    let revenue_total: i64 = summary_row.try_get("revenue_base_minor")?;
    let margin_total: Option<i64> = summary_row.try_get("margin_base_minor")?;
    let unconverted = summary_row.try_get::<i64, _>("unconverted_revenue_count")?;
    let unknown_cost = summary_row.try_get::<i64, _>("unknown_cost_count")?;
    let uncosted = summary_row.try_get::<i64, _>("uncosted_minutes")?;
    let mut warnings = Vec::new();
    if unconverted > 0 {
        warnings.push(format!("{unconverted} foreign-currency revenue rows have no locked FX snapshot and are unconverted."));
    }
    if unknown_cost > 0 {
        warnings.push(format!("{unknown_cost} cost rows have unknown cost/unconverted FX; margin is withheld for affected groups."));
    }
    if uncosted > 0 {
        warnings.push(format!(
            "{uncosted} labour minutes have no resolvable cost rate and are never priced at zero."
        ));
    }
    Ok(Json(ProfitabilityReport {
        kind: "profitability".into(),
        view: ViewId::ProfitabilityDaily.qualified_name().into(),
        from,
        to,
        group_by: group.slug().into(),
        rows,
        summary: ProfitabilitySummary {
            revenue_base_minor: revenue_total,
            cost_base_minor: summary_row.try_get("cost_base_minor")?,
            margin_base_minor: margin_total,
            margin_pct: margin_total.and_then(|m| pct(m, revenue_total)),
            unconverted_revenue_count: unconverted,
            unknown_cost_count: unknown_cost,
            costed_minutes: summary_row.try_get("costed_minutes")?,
            uncosted_minutes: uncosted,
            groups: summary_row.try_get("groups")?,
        },
        warnings,
    }))
}

#[derive(Debug, Deserialize, IntoParams, ToSchema)]
pub struct ProfitabilityFactsQuery {
    pub from: Option<NaiveDate>,
    pub to: Option<NaiveDate>,
    pub client_id: Option<Uuid>,
    pub contract_id: Option<Uuid>,
    pub service_type: Option<String>,
    /// `revenue` or `cost`; absent returns both.
    pub kind: Option<String>,
    pub limit: Option<i64>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ProfitabilityFactRow {
    pub fact_type: String,
    pub fact_kind: String,
    pub fact_id: Uuid,
    pub document_id: Option<Uuid>,
    pub document_number: Option<String>,
    pub client_id: Option<Uuid>,
    pub client_name: Option<String>,
    pub contract_id: Option<Uuid>,
    pub contract_name: Option<String>,
    pub service_type: Option<String>,
    pub occurred_on: NaiveDate,
    pub currency: String,
    /// Original-currency amount in minor units; null when the source amount is
    /// unknown (uncosted labour with no resolvable cost rate).
    pub original_amount_minor: Option<i64>,
    pub base_amount_minor: Option<i64>,
    pub fx_status: String,
    pub cost_status: Option<String>,
    pub is_credit: bool,
    pub description: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ProfitabilityFactsReport {
    pub kind: String,
    pub from: NaiveDate,
    pub to: NaiveDate,
    pub rows: Vec<ProfitabilityFactRow>,
    pub truncated: bool,
}

/// GET /api/analytics/profitability/facts — drill-down to the underlying
/// revenue and cost facts for a profitability group.
#[utoipa::path(
    operation_id = "analytics_profitability_facts",
    get,
    path = "/api/analytics/profitability/facts",
    tag = "reports",
    security(("bearer" = [])),
    params(ProfitabilityFactsQuery),
    responses((status = 200, body = ProfitabilityFactsReport), (status = 403, description = "missing financial gate"))
)]
pub async fn profitability_facts(
    State(state): State<AppState>,
    extensions: Extensions,
    Query(q): Query<ProfitabilityFactsQuery>,
) -> ApiResult<Json<ProfitabilityFactsReport>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_reporting_view(&authed.principal)?;
    require_view_gate(&authed.principal, ViewId::ProfitabilityDaily)?;
    let org_id = authed.principal.user.org_id;
    let window = core_reports::resolve_window(q.from, q.to, Utc::now())
        .map_err(|e| ApiError::Validation(e.to_string()))?;
    let from = window.start.date_naive();
    let to = (window.end - chrono::Duration::days(1)).date_naive();
    let excluded = restricted_client_ids(&state, org_id, &authed.principal).await?;
    require_visible_client_filter(&excluded, q.client_id)?;
    let service_type = q
        .service_type
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let kind = match q.kind.as_deref() {
        None => None,
        Some("revenue") => Some("revenue"),
        Some("cost") => Some("cost"),
        Some(other) => {
            return Err(ApiError::Validation(format!(
                "unknown kind {other:?}; expected revenue or cost"
            )))
        }
    };
    let raw_limit = q.limit.unwrap_or(200);
    core_reports::validate_limit_raw(raw_limit).map_err(|e| ApiError::Validation(e.to_string()))?;
    let limit = core_reports::clamp_limit(Some(raw_limit));

    let mut tx = begin_reporting(&state, org_id).await?;
    let sql = r#"SELECT * FROM (
        SELECT 'revenue'::text AS fact_type,
               rf.fact_kind,
               rf.fact_id,
               rf.document_id,
               rf.document_number,
               rf.client_id,
               rf.client_name,
               rf.contract_id,
               rf.contract_name,
               rf.service_type,
               rf.occurred_on,
               rf.currency,
               rf.original_amount_minor,
               rf.base_amount_minor,
               rf.fx_status,
               NULL::text AS cost_status,
               rf.is_credit,
               NULL::text AS description
        FROM ops.v1_profitability_revenue_facts rf
        WHERE rf.occurred_on >= $1 AND rf.occurred_on <= $2
          AND ($3::uuid IS NULL OR rf.client_id = $3)
          AND ($4::uuid IS NULL OR rf.contract_id = $4)
          AND ($5::text IS NULL OR rf.service_type = $5)
          AND (cardinality($6::uuid[]) = 0 OR rf.client_id IS NULL OR NOT (rf.client_id = ANY($6::uuid[])))
          AND ($7::text IS NULL OR $7 = 'revenue')
        UNION ALL
        SELECT 'cost'::text AS fact_type,
               cf.fact_kind,
               cf.fact_id,
               NULL::uuid AS document_id,
               NULL::text AS document_number,
               cf.client_id,
               cf.client_name,
               cf.contract_id,
               NULL::text AS contract_name,
               cf.service_type,
               cf.occurred_on,
               cf.currency,
               cf.original_amount_minor,
               cf.base_amount_minor,
               cf.fx_status,
               cf.cost_status,
               false AS is_credit,
               cf.description
        FROM ops.v1_profitability_cost_facts cf
        WHERE cf.occurred_on >= $1 AND cf.occurred_on <= $2
          AND ($3::uuid IS NULL OR cf.client_id = $3)
          AND ($4::uuid IS NULL OR cf.contract_id = $4)
          AND ($5::text IS NULL OR cf.service_type = $5)
          AND (cardinality($6::uuid[]) = 0 OR cf.client_id IS NULL OR NOT (cf.client_id = ANY($6::uuid[])))
          AND ($7::text IS NULL OR $7 = 'cost')
      ) facts
      ORDER BY occurred_on DESC, fact_type, fact_id
      LIMIT $8"#;
    let db_rows = sqlx::query(sql)
        .bind(from)
        .bind(to)
        .bind(q.client_id)
        .bind(q.contract_id)
        .bind(service_type)
        .bind(&excluded)
        .bind(kind)
        .bind(limit + 1)
        .fetch_all(&mut *tx)
        .await?;
    tx.rollback().await.map_err(ApiError::from)?;
    let truncated = db_rows.len() as i64 > limit;
    let rows = db_rows
        .into_iter()
        .take(limit as usize)
        .map(|r| {
            Ok::<_, sqlx::Error>(ProfitabilityFactRow {
                fact_type: r.try_get("fact_type")?,
                fact_kind: r.try_get("fact_kind")?,
                fact_id: r.try_get("fact_id")?,
                document_id: r.try_get("document_id")?,
                document_number: r.try_get("document_number")?,
                client_id: r.try_get("client_id")?,
                client_name: r.try_get("client_name")?,
                contract_id: r.try_get("contract_id")?,
                contract_name: r.try_get("contract_name")?,
                service_type: r.try_get("service_type")?,
                occurred_on: r.try_get("occurred_on")?,
                currency: r.try_get("currency")?,
                original_amount_minor: r.try_get("original_amount_minor")?,
                base_amount_minor: r.try_get("base_amount_minor")?,
                fx_status: r.try_get("fx_status")?,
                cost_status: r.try_get("cost_status")?,
                is_credit: r.try_get("is_credit")?,
                description: r.try_get("description")?,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Json(ProfitabilityFactsReport {
        kind: "profitability_facts".into(),
        from,
        to,
        rows,
        truncated,
    }))
}

// ---------------------------------------------------------------------------
// #422 — Churn cohorts
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, IntoParams, ToSchema)]
pub struct ChurnCohortQuery {
    /// Inclusive cell-month start (YYYY-MM-DD). Default: trailing 12 months.
    pub from: Option<NaiveDate>,
    /// Inclusive cell-month end (YYYY-MM-DD). Default: current UTC month.
    pub to: Option<NaiveDate>,
    /// Optional cohort-start lower bound (YYYY-MM-DD).
    pub cohort_from: Option<NaiveDate>,
    /// Optional cohort-start upper bound (YYYY-MM-DD).
    pub cohort_to: Option<NaiveDate>,
    /// `month` (default) or `quarter`.
    pub cohort_grain: Option<String>,
    /// Maximum column index + 1 (default 12, max 24).
    pub max_periods: Option<i32>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct CohortCell {
    pub period_index: i32,
    pub period: NaiveDate,
    pub retained_clients: i64,
    pub churned_clients: i64,
    pub retention_pct: Option<f64>,
    pub revenue_retained_base_minor: i64,
    pub revenue_churned_base_minor: i64,
    pub unconverted_revenue_count: i64,
    pub inactive_unconverted_revenue_count: i64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct CohortRow {
    pub cohort: NaiveDate,
    pub cohort_size: i64,
    pub cells: Vec<CohortCell>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct CohortPeriodSummary {
    pub period: NaiveDate,
    pub new_clients: i64,
    pub churned_clients: i64,
    pub active_clients: i64,
    pub revenue_base_minor: i64,
    pub unconverted_revenue_count: i64,
    pub inactive_unconverted_revenue_count: i64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct CohortSummary {
    pub clients: i64,
    pub new_clients: i64,
    pub churned_clients: i64,
    pub active_clients: i64,
    pub revenue_base_minor: i64,
    pub unconverted_revenue_count: i64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ChurnCohortReport {
    pub kind: String,
    pub view: String,
    pub from: NaiveDate,
    pub to: NaiveDate,
    pub cohort_grain: String,
    pub revenue_coverage_starts_on: Option<NaiveDate>,
    pub cohorts: Vec<CohortRow>,
    pub periods: Vec<CohortPeriodSummary>,
    pub summary: CohortSummary,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CohortGrain {
    Month,
    Quarter,
}

impl CohortGrain {
    fn parse(raw: Option<&str>) -> ApiResult<Self> {
        match raw.unwrap_or("month") {
            "month" => Ok(CohortGrain::Month),
            "quarter" => Ok(CohortGrain::Quarter),
            other => Err(ApiError::Validation(format!(
                "unknown cohort_grain {other:?}; expected month or quarter"
            ))),
        }
    }
    fn slug(self) -> &'static str {
        match self {
            CohortGrain::Month => "month",
            CohortGrain::Quarter => "quarter",
        }
    }
    fn cell_start(self, month: NaiveDate) -> NaiveDate {
        match self {
            CohortGrain::Month => first_of_month(month),
            CohortGrain::Quarter => {
                let m = first_of_month(month);
                let q_month = ((m.month() - 1) / 3) * 3 + 1;
                NaiveDate::from_ymd_opt(m.year(), q_month, 1).unwrap_or(m)
            }
        }
    }
    fn index_between(self, cohort: NaiveDate, cell: NaiveDate) -> i32 {
        match self {
            CohortGrain::Month => months_between(cohort, cell),
            CohortGrain::Quarter => months_between(cohort, cell) / 3,
        }
    }
}

#[derive(Debug, Clone)]
struct ClientCellState {
    last_month: NaiveDate,
    active: bool,
    base_mrr: i64,
    unconverted: i64,
    churned_in_cell: bool,
    churn_lost: i64,
}

struct RawCohortRow {
    client_id: Uuid,
    month: NaiveDate,
    cohort_month: NaiveDate,
    is_new_in_month: bool,
    churned_in_month: bool,
    is_active_in_month: bool,
    coverage_starts_on: Option<NaiveDate>,
    base_mrr: i64,
    unconverted_count: i64,
    churn_lost: i64,
}

/// GET /api/analytics/churn-cohorts — retention/churn cohort matrix and
/// per-period lifecycle/revenue summary.
#[utoipa::path(
    operation_id = "analytics_churn_cohorts",
    get,
    path = "/api/analytics/churn-cohorts",
    tag = "reports",
    security(("bearer" = [])),
    params(ChurnCohortQuery),
    responses((status = 200, body = ChurnCohortReport), (status = 403, description = "missing clients/financial gate"))
)]
pub async fn churn_cohorts(
    State(state): State<AppState>,
    extensions: Extensions,
    Query(q): Query<ChurnCohortQuery>,
) -> ApiResult<Json<ChurnCohortReport>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_reporting_view(&authed.principal)?;
    require_view_gate(&authed.principal, ViewId::ClientCohortFacts)?;
    require_view_gate(&authed.principal, ViewId::ContractRevenueVersions)?;
    let org_id = authed.principal.user.org_id;
    let (from, to) = resolve_month_range(q.from, q.to, Utc::now())?;
    let cohort_from = q.cohort_from.map(first_of_month);
    let cohort_to = q.cohort_to.map(first_of_month);
    if let (Some(a), Some(b)) = (cohort_from, cohort_to) {
        if b < a {
            return Err(ApiError::Validation(
                "cohort_to must not precede cohort_from".into(),
            ));
        }
    }
    let grain = CohortGrain::parse(q.cohort_grain.as_deref())?;
    let max_periods = q.max_periods.unwrap_or(12);
    if !(1..=24).contains(&max_periods) {
        return Err(ApiError::Validation(
            "max_periods must be between 1 and 24".into(),
        ));
    }
    let excluded = restricted_client_ids(&state, org_id, &authed.principal).await?;

    let mut tx = begin_reporting(&state, org_id).await?;
    let db_rows = sqlx::query(
        r#"SELECT cf.client_id,
                  cf.month,
                  cf.cohort_month,
                  cf.is_new_in_month,
                  cf.churned_in_month,
                  cf.is_active_in_month,
                  cf.revenue_coverage_starts_on,
                  COALESCE(mrr.base_mrr, 0)::bigint AS base_mrr,
                  COALESCE(mrr.unconverted_count, 0)::bigint AS unconverted_count,
                  COALESCE(churn.churn_lost, 0)::bigint AS churn_lost
           FROM ops.v1_client_cohort_facts cf
           LEFT JOIN LATERAL (
             SELECT COALESCE(sum(CASE WHEN spec.fx_status <> 'unconverted' THEN COALESCE(spec.base_mrr_amount_minor, 0) ELSE 0 END), 0)::bigint AS base_mrr,
                    count(*) FILTER (WHERE spec.included AND spec.fx_status = 'unconverted')::bigint AS unconverted_count
             FROM (
               SELECT DISTINCT ON (cv.contract_id)
                      cv.included, cv.fx_status, cv.base_mrr_amount_minor,
                      cv.contract_effective_from, cv.contract_effective_until
               FROM ops.v1_contract_revenue_versions cv
               WHERE cv.client_id = cf.client_id
                 AND cv.version_effective_on <= cf.month_end
               ORDER BY cv.contract_id, cv.version_no DESC
             ) spec
             WHERE spec.contract_effective_from <= cf.month_end
               AND (spec.contract_effective_until IS NULL OR spec.contract_effective_until >= cf.month_end)
           ) mrr ON TRUE
           LEFT JOIN LATERAL (
             SELECT COALESCE(sum(-mv.delta_base_mrr_amount_minor) FILTER (
                      WHERE mv.movement IN ('churned', 'contraction', 'paused')
                        AND mv.delta_base_mrr_amount_minor < 0), 0)::bigint AS churn_lost
             FROM ops.v1_contract_revenue_movements mv
             WHERE mv.client_id = cf.client_id
               AND NOT mv.is_opening
               AND mv.version_effective_on >= cf.month
               AND mv.version_effective_on <= cf.month_end
           ) churn ON TRUE
           WHERE cf.month >= $1 AND cf.month <= $2
             AND ($3::date IS NULL OR cf.cohort_month >= $3)
             AND ($4::date IS NULL OR cf.cohort_month <= $4)
             AND (cardinality($5::uuid[]) = 0 OR NOT (cf.client_id = ANY($5::uuid[])))
           ORDER BY cf.cohort_month, cf.client_id, cf.month"#,
    )
    .bind(from)
    .bind(to)
    .bind(cohort_from)
    .bind(cohort_to)
    .bind(&excluded)
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await.map_err(ApiError::from)?;

    let raw: Vec<RawCohortRow> = db_rows
        .into_iter()
        .map(|r| {
            Ok::<_, sqlx::Error>(RawCohortRow {
                client_id: r.try_get("client_id")?,
                month: r.try_get("month")?,
                cohort_month: r.try_get("cohort_month")?,
                is_new_in_month: r.try_get("is_new_in_month")?,
                churned_in_month: r.try_get("churned_in_month")?,
                is_active_in_month: r.try_get("is_active_in_month")?,
                coverage_starts_on: r.try_get("revenue_coverage_starts_on")?,
                base_mrr: r.try_get("base_mrr")?,
                unconverted_count: r.try_get("unconverted_count")?,
                churn_lost: r.try_get("churn_lost")?,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;

    let mut coverage: Option<NaiveDate> = None;
    let mut cohorts: BTreeMap<NaiveDate, BTreeMap<NaiveDate, HashMap<Uuid, ClientCellState>>> =
        BTreeMap::new();
    let mut periods: BTreeMap<NaiveDate, BTreeMap<Uuid, ClientCellState>> = BTreeMap::new();
    let mut period_new: BTreeMap<NaiveDate, i64> = BTreeMap::new();
    let mut period_churned: BTreeMap<NaiveDate, BTreeSet<Uuid>> = BTreeMap::new();
    let mut clients: BTreeSet<Uuid> = BTreeSet::new();
    let mut new_total = 0_i64;
    for row in raw {
        if let Some(cov) = row.coverage_starts_on {
            coverage = Some(coverage.map_or(cov, |existing| existing.min(cov)));
        }
        clients.insert(row.client_id);
        let cohort_key = grain.cell_start(row.cohort_month);
        let cell = grain.cell_start(row.month);
        if row.is_new_in_month {
            new_total += 1;
        }
        let state = |base_mrr: i64, unconverted: i64| ClientCellState {
            last_month: row.month,
            active: row.is_active_in_month,
            base_mrr,
            unconverted,
            churned_in_cell: row.churned_in_month,
            churn_lost: row.churn_lost,
        };
        let cell_map = cohorts
            .entry(cohort_key)
            .or_default()
            .entry(cell)
            .or_default();
        match cell_map.get_mut(&row.client_id) {
            Some(existing) if row.month > existing.last_month => {
                existing.last_month = row.month;
                existing.active = row.is_active_in_month;
                existing.base_mrr = row.base_mrr;
                existing.unconverted = row.unconverted_count;
                existing.churned_in_cell |= row.churned_in_month;
                existing.churn_lost += row.churn_lost;
            }
            Some(existing) => {
                existing.churned_in_cell |= row.churned_in_month;
                existing.churn_lost += row.churn_lost;
            }
            None => {
                cell_map.insert(row.client_id, state(row.base_mrr, row.unconverted_count));
            }
        }
        let period_map = periods.entry(cell).or_default();
        match period_map.get_mut(&row.client_id) {
            Some(existing) if row.month > existing.last_month => {
                existing.last_month = row.month;
                existing.active = row.is_active_in_month;
                existing.base_mrr = row.base_mrr;
                existing.unconverted = row.unconverted_count;
            }
            Some(_) => {}
            None => {
                period_map.insert(row.client_id, state(row.base_mrr, row.unconverted_count));
            }
        }
        *period_new.entry(cell).or_insert(0) += i64::from(row.is_new_in_month);
        if row.churned_in_month {
            period_churned
                .entry(cell)
                .or_default()
                .insert(row.client_id);
        }
    }

    let mut cohort_rows: Vec<CohortRow> = Vec::new();
    for (cohort_key, cells_map) in &cohorts {
        let mut cells: Vec<CohortCell> = Vec::new();
        let mut cohort_size = 0_i64;
        for (cell, states) in cells_map {
            let index = grain.index_between(*cohort_key, *cell);
            if index < 0 || index >= max_periods {
                continue;
            }
            let size = states.len() as i64;
            cohort_size = cohort_size.max(size);
            let retained = states.values().filter(|s| s.active).count() as i64;
            let churned = states.values().filter(|s| s.churned_in_cell).count() as i64;
            let revenue_retained: i64 = states
                .values()
                .filter(|s| s.active)
                .map(|s| s.base_mrr)
                .sum();
            // Lifecycle churn does not end contracts, so a client inactive at
            // cell end can still carry MRR. Count contract-movement losses plus
            // that still-billed MRR as churned rather than retained.
            let revenue_churned: i64 = states.values().map(|s| s.churn_lost).sum::<i64>()
                + states
                    .values()
                    .filter(|s| !s.active)
                    .map(|s| s.base_mrr)
                    .sum::<i64>();
            let unconverted: i64 = states
                .values()
                .filter(|s| s.active)
                .map(|s| s.unconverted)
                .sum();
            let inactive_unconverted: i64 = states
                .values()
                .filter(|s| !s.active)
                .map(|s| s.unconverted)
                .sum();
            cells.push(CohortCell {
                period_index: index,
                period: *cell,
                retained_clients: retained,
                churned_clients: churned,
                retention_pct: pct(retained, size),
                revenue_retained_base_minor: revenue_retained,
                revenue_churned_base_minor: revenue_churned,
                unconverted_revenue_count: unconverted,
                inactive_unconverted_revenue_count: inactive_unconverted,
            });
        }
        cells.sort_by_key(|c| c.period_index);
        if !cells.is_empty() {
            cohort_rows.push(CohortRow {
                cohort: *cohort_key,
                cohort_size,
                cells,
            });
        }
    }

    let period_rows: Vec<CohortPeriodSummary> = periods
        .into_iter()
        .map(|(cell, states)| {
            let active = states.values().filter(|s| s.active).count() as i64;
            let revenue: i64 = states
                .values()
                .filter(|s| s.active)
                .map(|s| s.base_mrr)
                .sum();
            let unconverted: i64 = states
                .values()
                .filter(|s| s.active)
                .map(|s| s.unconverted)
                .sum();
            let inactive_unconverted: i64 = states
                .values()
                .filter(|s| !s.active)
                .map(|s| s.unconverted)
                .sum();
            CohortPeriodSummary {
                period: cell,
                new_clients: period_new.get(&cell).copied().unwrap_or(0),
                churned_clients: period_churned.get(&cell).map_or(0, |s| s.len() as i64),
                active_clients: active,
                revenue_base_minor: revenue,
                unconverted_revenue_count: unconverted,
                inactive_unconverted_revenue_count: inactive_unconverted,
            }
        })
        .collect();

    let latest = period_rows.last();
    let summary = CohortSummary {
        clients: clients.len() as i64,
        new_clients: new_total,
        churned_clients: period_churned.values().map(|s| s.len() as i64).sum(),
        active_clients: latest.map_or(0, |p| p.active_clients),
        revenue_base_minor: latest.map_or(0, |p| p.revenue_base_minor),
        unconverted_revenue_count: latest.map_or(0, |p| p.unconverted_revenue_count),
    };
    let mut warnings = Vec::new();
    if let Some(cov) = coverage {
        if from < first_of_month(cov) {
            warnings.push(format!(
                "Revenue history starts {cov}; earlier cohort cells carry no invented MRR."
            ));
        }
    } else {
        warnings.push("No recurring-revenue history coverage has been recorded yet.".into());
    }
    if period_rows
        .iter()
        .any(|p| p.unconverted_revenue_count > 0 || p.inactive_unconverted_revenue_count > 0)
        || cohort_rows.iter().any(|c| {
            c.cells.iter().any(|x| {
                x.unconverted_revenue_count > 0 || x.inactive_unconverted_revenue_count > 0
            })
        })
    {
        warnings.push(
            "Some foreign-currency recurring revenue (active or churned clients) has no locked FX snapshot and is unconverted."
                .into(),
        );
    }
    Ok(Json(ChurnCohortReport {
        kind: "churn_cohorts".into(),
        view: ViewId::ClientCohortFacts.qualified_name().into(),
        from,
        to,
        cohort_grain: grain.slug().into(),
        revenue_coverage_starts_on: coverage,
        cohorts: cohort_rows,
        periods: period_rows,
        summary,
        warnings,
    }))
}

// ---------------------------------------------------------------------------
// #419 drill-down — underlying time entries
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, IntoParams, ToSchema)]
pub struct UtilizationEntriesQuery {
    pub from: Option<NaiveDate>,
    pub to: Option<NaiveDate>,
    pub user_id: Option<Uuid>,
    pub client_id: Option<Uuid>,
    pub service_type: Option<String>,
    pub billable: Option<bool>,
    pub limit: Option<i64>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct UtilizationEntryRow {
    pub id: Uuid,
    #[schema(value_type = String)]
    pub started_at: DateTime<Utc>,
    pub day_utc: NaiveDate,
    pub user_id: Uuid,
    pub user_display_name: String,
    pub client_id: Option<Uuid>,
    pub client_name: Option<String>,
    pub ticket_id: Option<Uuid>,
    pub ticket_number: Option<String>,
    pub minutes: i32,
    pub billable: bool,
    pub work_type: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct UtilizationEntriesReport {
    pub kind: String,
    pub from: NaiveDate,
    pub to: NaiveDate,
    pub rows: Vec<UtilizationEntryRow>,
    pub truncated: bool,
}

/// GET /api/analytics/utilization/entries — drill-down list of time entries
/// behind the utilization trend, same scope filters.
#[utoipa::path(
    operation_id = "analytics_utilization_entries",
    get,
    path = "/api/analytics/utilization/entries",
    tag = "reports",
    security(("bearer" = [])),
    params(UtilizationEntriesQuery),
    responses((status = 200, body = UtilizationEntriesReport), (status = 403, description = "missing reporting:view"))
)]
pub async fn utilization_entries(
    State(state): State<AppState>,
    extensions: Extensions,
    Query(q): Query<UtilizationEntriesQuery>,
) -> ApiResult<Json<UtilizationEntriesReport>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_reporting_view(&authed.principal)?;
    let org_id = authed.principal.user.org_id;
    let window = core_reports::resolve_window(q.from, q.to, Utc::now())
        .map_err(|e| ApiError::Validation(e.to_string()))?;
    let from = window.start.date_naive();
    let to = (window.end - chrono::Duration::days(1)).date_naive();
    let manager = authed.principal.is_owner_or_admin();
    let user_filter = if manager {
        q.user_id
    } else {
        Some(authed.principal.user.id)
    };
    let excluded = restricted_client_ids(&state, org_id, &authed.principal).await?;
    require_visible_client_filter(&excluded, q.client_id)?;
    let service_type = q
        .service_type
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let raw_limit = q.limit.unwrap_or(200);
    core_reports::validate_limit_raw(raw_limit).map_err(|e| ApiError::Validation(e.to_string()))?;
    let limit = core_reports::clamp_limit(Some(raw_limit));
    let mut tx = begin_reporting(&state, org_id).await?;
    let db_rows = sqlx::query(
        r#"SELECT te.id, te.started_at, te.day_utc, te.user_id, te.user_display_name,
                  te.client_id, te.client_name, te.ticket_id, te.ticket_number,
                  te.minutes, te.billable, te.work_type
           FROM ops.v1_time_entries te
           JOIN users u ON u.id = te.user_id AND u.org_id = te.org_id
           LEFT JOIN pg_timezone_names tz ON tz.name = u.timezone
           LEFT JOIN ops.v1_profitability_cost_facts cf
             ON cf.org_id = te.org_id
            AND cf.fact_kind = 'labour'
            AND cf.fact_id = te.id
           WHERE (te.started_at AT TIME ZONE COALESCE(tz.name, 'UTC'))::date >= $1
             AND (te.started_at AT TIME ZONE COALESCE(tz.name, 'UTC'))::date <= $2
             AND ($3::uuid IS NULL OR te.user_id = $3)
             AND ($4::uuid IS NULL OR COALESCE(cf.client_id, te.client_id) = $4)
             AND ($5::bool IS NULL OR te.billable = $5)
             AND ($6::text IS NULL OR COALESCE(NULLIF(btrim(te.work_type), ''), 'uncategorized') = $6)
             AND (cardinality($7::uuid[]) = 0 OR COALESCE(cf.client_id, te.client_id) IS NULL OR NOT (COALESCE(cf.client_id, te.client_id) = ANY($7::uuid[])))
           ORDER BY te.started_at DESC, te.id DESC
           LIMIT $8"#,
    )
    .bind(from)
    .bind(to)
    .bind(user_filter)
    .bind(q.client_id)
    .bind(q.billable)
    .bind(service_type)
    .bind(&excluded)
    .bind(limit + 1)
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await.map_err(ApiError::from)?;
    let truncated = db_rows.len() as i64 > limit;
    let rows = db_rows
        .into_iter()
        .take(limit as usize)
        .map(|r| {
            Ok::<_, sqlx::Error>(UtilizationEntryRow {
                id: r.try_get("id")?,
                started_at: r.try_get("started_at")?,
                day_utc: r.try_get("day_utc")?,
                user_id: r.try_get("user_id")?,
                user_display_name: r.try_get("user_display_name")?,
                client_id: r.try_get("client_id")?,
                client_name: r.try_get("client_name")?,
                ticket_id: r.try_get("ticket_id")?,
                ticket_number: r.try_get("ticket_number")?,
                minutes: r.try_get("minutes")?,
                billable: r.try_get("billable")?,
                work_type: r.try_get("work_type")?,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Json(UtilizationEntriesReport {
        kind: "utilization_entries".into(),
        from,
        to,
        rows,
        truncated,
    }))
}

// ---------------------------------------------------------------------------
// Router
// ---------------------------------------------------------------------------

/// The analytics reports slice of `/api` (`/api/v1` canonical and legacy
/// alias through the shared per-generation router).
pub fn routes(gen: ApiGeneration) -> Router<AppState> {
    let base = gen.base();
    Router::new()
        .route(&format!("{base}/analytics/utilization"), get(utilization))
        .route(
            &format!("{base}/analytics/utilization/entries"),
            get(utilization_entries),
        )
        .route(&format!("{base}/analytics/mrr-variance"), get(mrr_variance))
        .route(
            &format!("{base}/analytics/profitability"),
            get(profitability),
        )
        .route(
            &format!("{base}/analytics/profitability/facts"),
            get(profitability_facts),
        )
        .route(
            &format!("{base}/analytics/churn-cohorts"),
            get(churn_cohorts),
        )
}
