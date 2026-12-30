//! Curated analytics marts (#423, migration 0281) — reconciliation, RLS,
//! DST/local-day capacity, currency states, cohort lifecycle and catalog
//! column alignment.

mod common;

use chrono::{Duration, NaiveDate, Utc};
use common::{fixed_uuid, org_tx, test_db};
use core_reports::ViewId;
use sqlx::{PgPool, Row};
use uuid::Uuid;

fn d(y: i32, m: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, day).expect("valid date")
}

async fn seed_org(admin: &PgPool, n: u64) -> Uuid {
    let org = fixed_uuid(n);
    sqlx::query("INSERT INTO orgs (id, name, slug, base_currency) VALUES ($1, $2, $3, 'USD')")
        .bind(org)
        .bind(format!("Analytics Org {n}"))
        .bind(format!("analytics-org-{n}"))
        .execute(admin)
        .await
        .expect("seed org");
    org
}

async fn seed_user(
    admin: &PgPool,
    org: Uuid,
    id: Uuid,
    email: &str,
    timezone: &str,
    cost_rate: Option<i32>,
) {
    sqlx::query(
        "INSERT INTO users (id, org_id, email, display_name, password_hash, timezone, \
                            cost_rate_minor, created_at) \
         VALUES ($1, $2, $3, $4, 'x', $5, $6, '2026-03-01T00:00:00Z')",
    )
    .bind(id)
    .bind(org)
    .bind(email)
    .bind(format!("User {email}"))
    .bind(timezone)
    .bind(cost_rate)
    .execute(admin)
    .await
    .expect("seed user");
}

async fn seed_client(admin: &PgPool, org: Uuid, id: Uuid, name: &str) {
    sqlx::query("INSERT INTO clients (id, org_id, name) VALUES ($1, $2, $3)")
        .bind(id)
        .bind(org)
        .bind(name)
        .execute(admin)
        .await
        .expect("seed client");
}

async fn seed_ticket_context(admin: &PgPool, org: Uuid, client: Uuid, n: u64) -> (Uuid, Uuid) {
    let board = fixed_uuid(900_000 + n);
    let status = fixed_uuid(910_000 + n);
    let ticket = fixed_uuid(920_000 + n);
    let contract = fixed_uuid(930_000 + n);
    sqlx::query("INSERT INTO boards (id, org_id, name, is_default) VALUES ($1, $2, $3, true)")
        .bind(board)
        .bind(org)
        .bind(format!("Board {n}"))
        .execute(admin)
        .await
        .expect("seed board");
    sqlx::query(
        "INSERT INTO board_statuses (id, board_id, org_id, name, category, sort_order, is_entry) \
         VALUES ($1, $2, $3, 'Open', 'open', 0, true)",
    )
    .bind(status)
    .bind(board)
    .bind(org)
    .execute(admin)
    .await
    .expect("seed status");
    sqlx::query(
        "INSERT INTO tickets (id, org_id, number, board_id, status_id, title, category, client_id) \
         VALUES ($1, $2, $3, $4, $5, 'Analytics ticket', 'open', $6)",
    )
    .bind(ticket)
    .bind(org)
    .bind(format!("AN-{n}"))
    .bind(board)
    .bind(status)
    .bind(client)
    .execute(admin)
    .await
    .expect("seed ticket");
    sqlx::query(
        "INSERT INTO contracts (id, org_id, client_id, number, name, contract_type, status, \
                                currency, effective_from) \
         VALUES ($1, $2, $3, $4, 'Analytics contract', 'time_and_materials', 'active', 'USD', $5)",
    )
    .bind(contract)
    .bind(org)
    .bind(client)
    .bind(format!("AC-{n}"))
    .bind(d(2026, 1, 1))
    .execute(admin)
    .await
    .expect("seed contract");
    (ticket, contract)
}

#[allow(clippy::too_many_arguments)]
async fn add_time(
    admin: &PgPool,
    org: Uuid,
    ticket: Uuid,
    user: Uuid,
    id: Uuid,
    started: chrono::DateTime<Utc>,
    minutes: i32,
    billable: bool,
) {
    sqlx::query(
        "INSERT INTO time_entries (id, org_id, ticket_id, user_id, started_at, ended_at, minutes, \
                                   billable) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(id)
    .bind(org)
    .bind(ticket)
    .bind(user)
    .bind(started)
    .bind(started + Duration::minutes(i64::from(minutes)))
    .bind(minutes)
    .bind(billable)
    .execute(admin)
    .await
    .expect("seed time entry");
}

#[tokio::test]
async fn utilisation_capacity_handles_dst_missing_calendar_timezone_and_activity() {
    let db = test_db().await;
    let org = seed_org(&db.admin, 423_100).await;
    let other = seed_org(&db.admin, 423_101).await;

    let ny_user = fixed_uuid(423_110);
    let bad_tz_user = fixed_uuid(423_111);
    let no_cal_user = fixed_uuid(423_112);
    let other_user = fixed_uuid(423_113);
    seed_user(
        &db.admin,
        org,
        ny_user,
        "ny@analytics.test",
        "America/New_York",
        None,
    )
    .await;
    seed_user(
        &db.admin,
        org,
        bad_tz_user,
        "bad@analytics.test",
        "Not/AZone",
        None,
    )
    .await;
    seed_user(
        &db.admin,
        org,
        no_cal_user,
        "nocal@analytics.test",
        "UTC",
        None,
    )
    .await;
    seed_user(
        &db.admin,
        other,
        other_user,
        "other@analytics.test",
        "UTC",
        None,
    )
    .await;

    // Sundays 01:00–05:00 local during March 2026; 2026-03-08 is the US
    // spring-forward day (180 real minutes), 2026-03-15 is 240 before exclusion.
    sqlx::query(
        "INSERT INTO availability_windows \
           (id, org_id, user_id, weekday, start_local, end_local, timezone, \
            effective_from, effective_until) \
         VALUES ($1, $2, $3, 6, '01:00', '05:00', 'America/New_York', $4, $5)",
    )
    .bind(fixed_uuid(423_120))
    .bind(org)
    .bind(ny_user)
    .bind(d(2026, 3, 1))
    .bind(d(2026, 3, 31))
    .execute(&db.admin)
    .await
    .expect("seed availability");
    sqlx::query(
        "INSERT INTO calendar_exclusions (id, org_id, user_id, starts_at, ends_at, reason) \
         VALUES ($1, $2, $3, '2026-03-15T05:00:00Z', '2026-03-15T06:00:00Z', 'time off')",
    )
    .bind(fixed_uuid(423_121))
    .bind(org)
    .bind(ny_user)
    .execute(&db.admin)
    .await
    .expect("seed exclusion");
    // Another org's window must never appear in org A.
    sqlx::query(
        "INSERT INTO availability_windows \
           (id, org_id, user_id, weekday, start_local, end_local, timezone, \
            effective_from, effective_until) \
         VALUES ($1, $2, $3, 6, '01:00', '05:00', 'UTC', '2026-03-01', '2026-03-31')",
    )
    .bind(fixed_uuid(423_122))
    .bind(other)
    .bind(other_user)
    .execute(&db.admin)
    .await
    .expect("seed other availability");

    // Activity: 60 billable minutes at 01:30 local on the DST day, plus one
    // non-billable entry and one internal (null-client) entry.
    let client = fixed_uuid(423_130);
    seed_client(&db.admin, org, client, "Analytics Client").await;
    let (ticket, _) = seed_ticket_context(&db.admin, org, client, 423).await;
    let dst_instant = chrono::DateTime::parse_from_rfc3339("2026-03-08T06:30:00Z")
        .unwrap()
        .with_timezone(&Utc);
    add_time(
        &db.admin,
        org,
        ticket,
        ny_user,
        fixed_uuid(423_131),
        dst_instant,
        60,
        true,
    )
    .await;
    add_time(
        &db.admin,
        org,
        ticket,
        ny_user,
        fixed_uuid(423_132),
        dst_instant + Duration::hours(2),
        30,
        false,
    )
    .await;

    let mut tx = org_tx(&db.app, org).await;
    let cap = sqlx::query(
        "SELECT availability_status, has_calendar, timezone_valid, expected_minutes \
         FROM ops.v1_utilisation_capacity_daily \
         WHERE org_id = $1 AND user_id = $2 AND day = $3",
    )
    .bind(org)
    .bind(ny_user)
    .bind(d(2026, 3, 8))
    .fetch_one(&mut *tx)
    .await
    .expect("dst capacity row");
    assert_eq!(cap.get::<String, _>("availability_status"), "available");
    assert!(cap.get::<bool, _>("has_calendar"));
    assert!(cap.get::<bool, _>("timezone_valid"));
    assert_eq!(
        cap.get::<i32, _>("expected_minutes"),
        180,
        "spring-forward shortens the 01:00-05:00 local window to 3 hours"
    );

    let with_exclusion = sqlx::query_scalar::<_, i32>(
        "SELECT expected_minutes FROM ops.v1_utilisation_capacity_daily \
         WHERE org_id = $1 AND user_id = $2 AND day = $3",
    )
    .bind(org)
    .bind(ny_user)
    .bind(d(2026, 3, 15))
    .fetch_one(&mut *tx)
    .await
    .expect("exclusion capacity row");
    assert_eq!(with_exclusion, 180, "4 hours minus 1 hour exclusion");

    let bad = sqlx::query(
        "SELECT availability_status, expected_minutes FROM ops.v1_utilisation_capacity_daily \
         WHERE org_id = $1 AND user_id = $2 AND day = $3",
    )
    .bind(org)
    .bind(bad_tz_user)
    .bind(d(2026, 3, 8))
    .fetch_one(&mut *tx)
    .await
    .expect("missing timezone row");
    assert_eq!(
        bad.get::<String, _>("availability_status"),
        "timezone_missing"
    );
    assert_eq!(bad.get::<i32, _>("expected_minutes"), 0);

    let no_cal = sqlx::query(
        "SELECT availability_status, expected_minutes FROM ops.v1_utilisation_capacity_daily \
         WHERE org_id = $1 AND user_id = $2 AND day = $3",
    )
    .bind(org)
    .bind(no_cal_user)
    .bind(d(2026, 3, 8))
    .fetch_one(&mut *tx)
    .await
    .expect("no calendar row");
    assert_eq!(
        no_cal.get::<String, _>("availability_status"),
        "no_calendar"
    );
    assert_eq!(no_cal.get::<i32, _>("expected_minutes"), 0);

    // The sparkline on the DST day buckets by the local date (not UTC next day).
    let days: Vec<NaiveDate> = sqlx::query_scalar(
        "SELECT DISTINCT day FROM ops.v1_utilisation_activity_daily \
         WHERE org_id = $1 AND user_id = $2 AND day IN ($3, $4)",
    )
    .bind(org)
    .bind(ny_user)
    .bind(d(2026, 3, 8))
    .bind(d(2026, 3, 9))
    .fetch_all(&mut *tx)
    .await
    .expect("activity days");
    assert_eq!(days, vec![d(2026, 3, 8)], "local day, not UTC day");

    let act = sqlx::query(
        "SELECT client_id, service_type, logged_minutes, billable_minutes, \
                non_billable_minutes, entry_count \
         FROM ops.v1_utilisation_activity_daily \
         WHERE org_id = $1 AND user_id = $2 AND day = $3",
    )
    .bind(org)
    .bind(ny_user)
    .bind(d(2026, 3, 8))
    .fetch_one(&mut *tx)
    .await
    .expect("activity bucket");
    assert_eq!(act.get::<Option<Uuid>, _>("client_id"), Some(client));
    assert_eq!(act.get::<String, _>("service_type"), "uncategorized");
    assert_eq!(act.get::<i64, _>("logged_minutes"), 90);
    assert_eq!(act.get::<i64, _>("billable_minutes"), 60);
    assert_eq!(act.get::<i64, _>("non_billable_minutes"), 30);
    assert_eq!(act.get::<i64, _>("entry_count"), 2);

    // RLS: org A cannot see the other org's capacity/activity rows.
    let foreign_capacity: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM ops.v1_utilisation_capacity_daily WHERE org_id = $1",
    )
    .bind(other)
    .fetch_one(&mut *tx)
    .await
    .expect("foreign capacity");
    assert_eq!(foreign_capacity, 0);
    let foreign_activity: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM ops.v1_utilisation_activity_daily WHERE org_id = $1",
    )
    .bind(other)
    .fetch_one(&mut *tx)
    .await
    .expect("foreign activity");
    assert_eq!(foreign_activity, 0);
}

#[tokio::test]
async fn profitability_reconciles_revenue_cost_credits_and_unconverted_currency() {
    let db = test_db().await;
    let org = seed_org(&db.admin, 423_200).await;
    let user = fixed_uuid(423_210);
    let uncosted_user = fixed_uuid(423_211);
    seed_user(
        &db.admin,
        org,
        user,
        "costed@analytics.test",
        "UTC",
        Some(6_000),
    )
    .await;
    seed_user(
        &db.admin,
        org,
        uncosted_user,
        "uncosted@analytics.test",
        "UTC",
        None,
    )
    .await;
    let client = fixed_uuid(423_220);
    seed_client(&db.admin, org, client, "Profit Client").await;
    let (ticket, contract) = seed_ticket_context(&db.admin, org, client, 4232).await;

    let at = |day: NaiveDate| day.and_hms_opt(9, 0, 0).unwrap().and_utc();
    // Labour: 60 costed minutes -> 6000; 30 uncosted minutes -> NULL cost.
    add_time(
        &db.admin,
        org,
        ticket,
        user,
        fixed_uuid(423_230),
        at(d(2026, 4, 2)),
        60,
        true,
    )
    .await;
    add_time(
        &db.admin,
        org,
        ticket,
        uncosted_user,
        fixed_uuid(423_231),
        at(d(2026, 4, 3)),
        30,
        false,
    )
    .await;
    // Expense 1500 USD, cost line 2 x 500 = 1000 USD.
    sqlx::query(
        "INSERT INTO ticket_expenses \
           (id, org_id, ticket_id, description, amount_minor, currency, incurred_by, incurred_at) \
         VALUES ($1, $2, $3, 'Travel', 1500, 'USD', $4, $5)",
    )
    .bind(fixed_uuid(423_240))
    .bind(org)
    .bind(ticket)
    .bind(user)
    .bind(at(d(2026, 4, 2)))
    .execute(&db.admin)
    .await
    .expect("expense");
    sqlx::query(
        "INSERT INTO ticket_cost_lines \
           (id, org_id, ticket_id, kind, description, quantity, unit_cost_minor, currency, created_at) \
         VALUES ($1, $2, $3, 'parts', 'Cable', 2, 500, 'USD', $4)",
    )
    .bind(fixed_uuid(423_241))
    .bind(org)
    .bind(ticket)
    .bind(at(d(2026, 4, 2)))
    .execute(&db.admin)
    .await
    .expect("cost line");

    // Invoices: USD 20000 issued with one line, EUR 10000 with a 1.1 snapshot,
    // EUR 5000 with no snapshot (unconverted). Credits: USD -3000 and EUR
    // -2000 against the snapped EUR invoice (converted at the same rate).
    let usd_invoice = fixed_uuid(423_250);
    let eur_invoice = fixed_uuid(423_251);
    let unconverted_invoice = fixed_uuid(423_252);
    for (id, number, currency, total, base, rate, source) in [
        (usd_invoice, "INV-US", "USD", 20_000_i64, None, None, None),
        (
            eur_invoice,
            "INV-EU",
            "EUR",
            10_000_i64,
            Some(11_000_i64),
            Some(1.10_f64),
            Some("test"),
        ),
        (
            unconverted_invoice,
            "INV-EU2",
            "EUR",
            5_000_i64,
            None,
            None,
            None,
        ),
    ] {
        sqlx::query(
            "INSERT INTO invoices \
               (id, org_id, client_id, contract_id, number, status, currency, issued_at, \
                due_on, total_minor, base_total_minor, fx_rate_used, fx_rate_date, fx_source) \
             VALUES ($1, $2, $3, $4, $5, 'issued', $6, $7, $8, $9, $10, $11, $12, $13)",
        )
        .bind(id)
        .bind(org)
        .bind(client)
        .bind(contract)
        .bind(number)
        .bind(currency)
        .bind(d(2026, 4, 5))
        .bind(d(2026, 5, 5))
        .bind(total)
        .bind(base)
        .bind(rate)
        .bind(rate.map(|_| d(2026, 4, 5)))
        .bind(source)
        .execute(&db.admin)
        .await
        .expect("invoice");
    }
    sqlx::query(
        "INSERT INTO invoice_lines \
           (id, org_id, invoice_id, contract_id, kind, description, period_start, period_end, \
            quantity_minutes, unit_amount_minor, amount_minor, position, source_kind, source_id) \
         VALUES ($1, $2, $3, $4, 'time_materials', 'Work', '2026-04-01', '2026-04-30', \
                 60, 20000, 20000, 0, 'contract_line', $4)",
    )
    .bind(fixed_uuid(423_260))
    .bind(org)
    .bind(usd_invoice)
    .bind(contract)
    .execute(&db.admin)
    .await
    .expect("invoice line");
    sqlx::query(
        "INSERT INTO credit_notes \
           (id, org_id, number, client_id, issued_against_invoice_id, currency, total_minor, \
            status, created_at) \
         VALUES ($1, $2, 'CN-US', $3, $4, 'USD', 3000, 'issued', $5), \
                ($6, $2, 'CN-EU', $3, $7, 'EUR', 2000, 'issued', $5)",
    )
    .bind(fixed_uuid(423_270))
    .bind(org)
    .bind(client)
    .bind(usd_invoice)
    .bind(at(d(2026, 4, 6)))
    .bind(fixed_uuid(423_271))
    .bind(eur_invoice)
    .execute(&db.admin)
    .await
    .expect("credit notes");
    sqlx::query(
        "INSERT INTO invoice_payments \
           (id, org_id, invoice_id, amount_minor, currency, provider, provider_ref, received_at) \
         VALUES ($1, $2, $3, 5000, 'USD', 'manual', 'WIRE-1', $4)",
    )
    .bind(fixed_uuid(423_280))
    .bind(org)
    .bind(usd_invoice)
    .bind(
        chrono::DateTime::parse_from_rfc3339("2026-04-07T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc),
    )
    .execute(&db.admin)
    .await
    .expect("payment");

    let mut tx = org_tx(&db.app, org).await;
    // Revenue: converted/base rows total 20000 - 3000 + 11000 - 2200; the
    // unconverted invoice is surfaced as a row with NULL base, not guessed.
    let revenue = sqlx::query(
        "SELECT count(*) AS rows, \
                sum(original_amount_minor)::bigint AS original_sum, \
                sum(base_amount_minor)::bigint AS base_sum, \
                count(*) FILTER (WHERE fx_status = 'unconverted') AS unconverted, \
                count(*) FILTER (WHERE fact_kind = 'credit') AS credits \
         FROM ops.v1_profitability_revenue_facts WHERE org_id = $1",
    )
    .bind(org)
    .fetch_one(&mut *tx)
    .await
    .expect("revenue facts");
    assert_eq!(revenue.get::<i64, _>("rows"), 5);
    assert_eq!(revenue.get::<i64, _>("base_sum"), 25_800);
    assert_eq!(revenue.get::<i64, _>("unconverted"), 1);
    assert_eq!(revenue.get::<i64, _>("credits"), 2);
    let unconverted_original: i64 = sqlx::query_scalar(
        "SELECT original_amount_minor FROM ops.v1_profitability_revenue_facts \
         WHERE org_id = $1 AND fx_status = 'unconverted'",
    )
    .bind(org)
    .fetch_one(&mut *tx)
    .await
    .expect("unconverted row");
    assert_eq!(unconverted_original, 5_000);

    let costs = sqlx::query(
        "SELECT sum(base_amount_minor)::bigint AS base_sum, \
                sum(costed_minutes)::bigint AS costed, \
                sum(uncosted_minutes)::bigint AS uncosted, \
                count(*) FILTER (WHERE cost_status = 'uncosted') AS uncosted_rows \
         FROM ops.v1_profitability_cost_facts WHERE org_id = $1",
    )
    .bind(org)
    .fetch_one(&mut *tx)
    .await
    .expect("cost facts");
    assert_eq!(costs.get::<i64, _>("base_sum"), 8_500);
    assert_eq!(costs.get::<i64, _>("costed"), 60);
    assert_eq!(costs.get::<i64, _>("uncosted"), 30);
    assert_eq!(costs.get::<i64, _>("uncosted_rows"), 1);

    let daily = sqlx::query(
        "SELECT sum(revenue_base_minor)::bigint AS revenue, \
                sum(cost_base_minor)::bigint AS cost, \
                sum(unconverted_revenue_count)::bigint AS unconverted_revenue, \
                sum(unknown_cost_count)::bigint AS unknown_cost \
         FROM ops.v1_profitability_daily WHERE org_id = $1",
    )
    .bind(org)
    .fetch_one(&mut *tx)
    .await
    .expect("daily rollup");
    assert_eq!(daily.get::<i64, _>("revenue"), 25_800);
    assert_eq!(daily.get::<i64, _>("cost"), 8_500);
    assert_eq!(daily.get::<i64, _>("unconverted_revenue"), 1);
    assert_eq!(daily.get::<i64, _>("unknown_cost"), 1);

    // A group with unknown cost gets NULL margin, never a confident number.
    let unknown_margin: Option<i64> = sqlx::query_scalar(
        "SELECT margin_base_minor FROM ops.v1_profitability_daily \
         WHERE org_id = $1 AND unknown_cost_count > 0",
    )
    .bind(org)
    .fetch_one(&mut *tx)
    .await
    .expect("unknown-cost group");
    assert_eq!(unknown_margin, None);

    let payment_base: i64 = sqlx::query_scalar(
        "SELECT sum(base_amount_minor)::bigint FROM ops.v1_invoice_payment_facts \
         WHERE org_id = $1 AND fact_kind = 'payment'",
    )
    .bind(org)
    .fetch_one(&mut *tx)
    .await
    .expect("payment facts");
    assert_eq!(payment_base, 5_000);
}

#[tokio::test]
async fn client_cohorts_follow_lifecycle_events_and_revenue_coverage() {
    let db = test_db().await;
    let org = seed_org(&db.admin, 423_300).await;
    let a = fixed_uuid(423_310);
    let b = fixed_uuid(423_311);
    seed_client(&db.admin, org, a, "Cohort A").await;
    seed_client(&db.admin, org, b, "Cohort B").await;
    sqlx::query("UPDATE clients SET lifecycle_started_on = $2 WHERE id = $1")
        .bind(a)
        .bind(d(2026, 1, 15))
        .execute(&db.admin)
        .await
        .expect("client A start");
    sqlx::query("UPDATE clients SET lifecycle_started_on = $2 WHERE id = $1")
        .bind(b)
        .bind(d(2026, 2, 20))
        .execute(&db.admin)
        .await
        .expect("client B start");
    // Lifecycle history: A starts Jan, churns Mar, reactivates Jun; B starts Feb.
    for (id, state, on, seq) in [
        (a, "active", d(2026, 1, 15), 1),
        (a, "churned", d(2026, 3, 10), 2),
        (a, "active", d(2026, 6, 5), 3),
        (b, "active", d(2026, 2, 20), 1),
    ] {
        sqlx::query(
            "INSERT INTO client_lifecycle_events \
               (id, org_id, client_id, state, effective_on, reason, actor_user_id, origin) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, 'live')",
        )
        .bind(fixed_uuid(423_400 + seq + if id == b { 10 } else { 0 }))
        .bind(org)
        .bind(id)
        .bind(state)
        .bind(on)
        .bind((state == "churned").then_some("Moved in-house"))
        .bind(fixed_uuid(423_500))
        .execute(&db.admin)
        .await
        .expect("lifecycle event");
    }
    sqlx::query(
        "INSERT INTO contract_revenue_coverage (org_id, coverage_starts_on, origin) \
         VALUES ($1, $2, 'backfill')",
    )
    .bind(org)
    .bind(d(2026, 7, 1))
    .execute(&db.admin)
    .await
    .expect("coverage");

    let mut tx = org_tx(&db.app, org).await;
    type CohortFactRow = (
        Uuid,
        NaiveDate,
        NaiveDate,
        String,
        bool,
        bool,
        bool,
        bool,
        Option<NaiveDate>,
    );
    let rows: Vec<CohortFactRow> = sqlx::query_as(
        "SELECT client_id, month, cohort_month, state_at_month_end, \
                    is_new_in_month, churned_in_month, reactivated_in_month, \
                    is_active_in_month, revenue_coverage_starts_on \
             FROM ops.v1_client_cohort_facts \
             WHERE org_id = $1 AND month BETWEEN $2 AND $3 \
             ORDER BY client_id, month",
    )
    .bind(org)
    .bind(d(2026, 1, 1))
    .bind(d(2026, 6, 1))
    .fetch_all(&mut *tx)
    .await
    .expect("cohort rows");
    let find = |client: Uuid, month: NaiveDate| {
        rows.iter()
            .find(|r| r.0 == client && r.1 == month)
            .unwrap_or_else(|| panic!("missing cohort row {client} {month}"))
    };
    let jan = find(a, d(2026, 1, 1));
    assert_eq!(jan.2, d(2026, 1, 1));
    assert!(jan.4 && jan.7 && !jan.5 && !jan.6);
    assert_eq!(jan.3, "active");
    let mar = find(a, d(2026, 3, 1));
    assert_eq!(mar.3, "churned");
    assert!(mar.5, "churn flag in March");
    assert!(!mar.7);
    let may = find(a, d(2026, 5, 1));
    assert_eq!(may.3, "churned");
    assert!(!may.5 && !may.7);
    let jun = find(a, d(2026, 6, 1));
    assert_eq!(jun.3, "active");
    assert!(jun.6, "reactivation flag in June");
    assert!(jun.7);
    let feb = find(b, d(2026, 2, 1));
    assert_eq!(feb.2, d(2026, 2, 1));
    assert!(feb.4 && feb.7);
    assert_eq!(feb.8, Some(d(2026, 7, 1)));
    assert_eq!(
        rows.iter().filter(|r| r.0 == b).count(),
        5,
        "B has Feb..Jun rows"
    );

    // RLS isolation on cohort and lifecycle views.
    let foreign: i64 =
        sqlx::query_scalar("SELECT count(*) FROM ops.v1_client_cohort_facts WHERE org_id <> $1")
            .bind(org)
            .fetch_one(&mut *tx)
            .await
            .expect("foreign cohort");
    assert_eq!(foreign, 0);
}

#[tokio::test]
async fn catalog_columns_match_sql_views_for_every_mart() {
    let db = test_db().await;
    let mut tx = db.admin.begin().await.expect("begin");
    for view in ViewId::ALL {
        let rel = view
            .qualified_name()
            .strip_prefix("ops.")
            .expect("ops prefix");
        let actual: Vec<String> = sqlx::query_scalar(
            "SELECT column_name FROM information_schema.columns \
             WHERE table_schema = 'ops' AND table_name = $1 ORDER BY ordinal_position",
        )
        .bind(rel)
        .fetch_all(&mut *tx)
        .await
        .expect("view columns");
        for col in view.columns() {
            assert!(
                actual.iter().any(|a| a == col.name),
                "{view:?}: catalog column {} is not in {rel} ({actual:?})",
                col.name
            );
        }
        for filter in view.filterable() {
            assert!(
                view.columns().iter().any(|c| c.name == *filter),
                "{view:?}: filterable {filter} missing from catalog"
            );
        }
    }
}
