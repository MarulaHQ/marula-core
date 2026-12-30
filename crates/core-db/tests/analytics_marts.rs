//! Curated analytics marts (#423, migration 0281) — reconciliation, RLS,
//! DST/local-day capacity, currency states, cohort lifecycle and catalog
//! column alignment.
//!
//! Fixture setup and assertions stay on runtime `sqlx::query*` on purpose:
//! these are test-only statements over migration-owned views and both the
//! admin and RLS app pools, matching the other core-db integration suites.
//! Moving them into checked macros would add no production coverage and only
//! copy the fixture SQL into the `.sqlx` offline cache.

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
    let tokyo_split_user = fixed_uuid(423_114);
    let tokyo_gap_user = fixed_uuid(423_115);
    let dst_gap_user = fixed_uuid(423_116);
    let inactive_user = fixed_uuid(423_117);
    for (id, email, tz) in [
        (ny_user, "ny@analytics.test", "America/New_York"),
        (bad_tz_user, "bad@analytics.test", "Not/AZone"),
        (no_cal_user, "nocal@analytics.test", "UTC"),
        (tokyo_split_user, "tokyo-split@analytics.test", "Asia/Tokyo"),
        (tokyo_gap_user, "tokyo-gap@analytics.test", "Asia/Tokyo"),
        (dst_gap_user, "dst-gap@analytics.test", "America/New_York"),
        (inactive_user, "inactive@analytics.test", "America/New_York"),
    ] {
        seed_user(&db.admin, org, id, email, tz, None).await;
    }
    sqlx::query("UPDATE users SET is_active = false WHERE id = $1")
        .bind(inactive_user)
        .execute(&db.admin)
        .await
        .expect("deactivate user");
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
    for (id, user_id, weekday, start, end, tz, from, until) in [
        (
            fixed_uuid(423_120),
            ny_user,
            6,
            "01:00",
            "05:00",
            "America/New_York",
            d(2026, 3, 1),
            d(2026, 3, 31),
        ),
        (
            fixed_uuid(423_123),
            inactive_user,
            6,
            "01:00",
            "05:00",
            "America/New_York",
            d(2026, 3, 1),
            d(2026, 3, 31),
        ),
        // Monday 09:00-17:00 New York in July: overlaps Tokyo Monday 2h
        // (22:00-24:00) and Tokyo Tuesday 6h (00:00-06:00).
        (
            fixed_uuid(423_124),
            tokyo_split_user,
            0,
            "09:00",
            "17:00",
            "America/New_York",
            d(2026, 7, 1),
            d(2026, 7, 31),
        ),
        // Monday 13:00-17:00 New York in July is 17:00-21:00 UTC: after
        // Tokyo Monday has ended, but still inside Tokyo Tuesday.
        (
            fixed_uuid(423_125),
            tokyo_gap_user,
            0,
            "13:00",
            "17:00",
            "America/New_York",
            d(2026, 7, 1),
            d(2026, 7, 31),
        ),
        // A 02:30-03:00 window in New York on spring-forward Sunday is a
        // nonexistent local interval: it must contribute zero, never error.
        (
            fixed_uuid(423_126),
            dst_gap_user,
            6,
            "02:30",
            "03:00",
            "America/New_York",
            d(2026, 3, 1),
            d(2026, 3, 31),
        ),
        // A future window must not extend an inactive user's spine to today.
        (
            fixed_uuid(423_127),
            inactive_user,
            6,
            "01:00",
            "05:00",
            "America/New_York",
            d(2099, 1, 1),
            d(2099, 12, 31),
        ),
        (
            fixed_uuid(423_122),
            other_user,
            6,
            "01:00",
            "05:00",
            "UTC",
            d(2026, 3, 1),
            d(2026, 3, 31),
        ),
    ] {
        sqlx::query(
            "INSERT INTO availability_windows \
               (id, org_id, user_id, weekday, start_local, end_local, timezone, \
                effective_from, effective_until) \
             VALUES ($1, $2, $3, $4, $5::time, $6::time, $7, $8, $9)",
        )
        .bind(id)
        .bind(if id == fixed_uuid(423_122) {
            other
        } else {
            org
        })
        .bind(user_id)
        .bind(weekday)
        .bind(start)
        .bind(end)
        .bind(tz)
        .bind(from)
        .bind(until)
        .execute(&db.admin)
        .await
        .expect("seed availability");
    }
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

    // Activity: 60 billable minutes at 01:30 local on the DST day, 30
    // non-billable at 04:30, 15 billable at 22:00 local (02:00 UTC next day),
    // plus a 20-minute internal (null-client) entry.
    let client = fixed_uuid(423_130);
    seed_client(&db.admin, org, client, "Analytics Client").await;
    let (ticket, _) = seed_ticket_context(&db.admin, org, client, 423).await;
    let internal_ticket = fixed_uuid(920_424);
    sqlx::query(
        "INSERT INTO tickets (id, org_id, number, board_id, status_id, title, category, client_id) \
         VALUES ($1, $2, 'AN-424', $3, $4, 'Internal ticket', 'open', NULL)",
    )
    .bind(internal_ticket)
    .bind(org)
    .bind(fixed_uuid(900_423))
    .bind(fixed_uuid(910_423))
    .execute(&db.admin)
    .await
    .expect("internal ticket");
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
    let late_utc = chrono::DateTime::parse_from_rfc3339("2026-03-09T02:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    add_time(
        &db.admin,
        org,
        ticket,
        ny_user,
        fixed_uuid(423_133),
        late_utc,
        15,
        true,
    )
    .await;
    let internal_instant = chrono::DateTime::parse_from_rfc3339("2026-03-08T15:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    add_time(
        &db.admin,
        org,
        internal_ticket,
        ny_user,
        fixed_uuid(423_134),
        internal_instant,
        20,
        false,
    )
    .await;
    // Inactive user's last local activity is 2026-03-31 (22:00 New York).
    let inactive_last = chrono::DateTime::parse_from_rfc3339("2026-04-01T02:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    add_time(
        &db.admin,
        org,
        ticket,
        inactive_user,
        fixed_uuid(423_135),
        inactive_last,
        15,
        true,
    )
    .await;

    // Foreign org activity, seeded so the RLS assertions below can fail if
    // isolation breaks (both admin visibility and app denial are asserted).
    let other_client = fixed_uuid(423_150);
    seed_client(&db.admin, other, other_client, "Other Client").await;
    let (other_ticket, _) = seed_ticket_context(&db.admin, other, other_client, 425).await;
    let other_instant = chrono::DateTime::parse_from_rfc3339("2026-03-08T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    add_time(
        &db.admin,
        other,
        other_ticket,
        other_user,
        fixed_uuid(423_151),
        other_instant,
        30,
        true,
    )
    .await;

    let admin_foreign_activity: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM ops.v1_utilisation_activity_daily WHERE org_id = $1",
    )
    .bind(other)
    .fetch_one(&db.admin)
    .await
    .expect("admin foreign activity");
    assert!(
        admin_foreign_activity > 0,
        "foreign activity fixture exists"
    );
    let admin_foreign_capacity: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM ops.v1_utilisation_capacity_daily WHERE org_id = $1",
    )
    .bind(other)
    .fetch_one(&db.admin)
    .await
    .expect("admin foreign capacity");
    assert!(
        admin_foreign_capacity > 0,
        "foreign capacity fixture exists"
    );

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

    // The spine starts on the user's LOCAL creation date (Mar 1 00:00 UTC is
    // Feb 28 19:00 in New York), not the UTC date.
    let local_start: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM ops.v1_utilisation_capacity_daily \
         WHERE org_id = $1 AND user_id = $2 AND day = $3",
    )
    .bind(org)
    .bind(ny_user)
    .bind(d(2026, 2, 28))
    .fetch_one(&mut *tx)
    .await
    .expect("local start row");
    assert_eq!(local_start, 1, "spine starts on the local date");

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

    // A non-existent spring-forward interval contributes zero and never errors.
    let dst_gap: i32 = sqlx::query_scalar(
        "SELECT expected_minutes FROM ops.v1_utilisation_capacity_daily \
         WHERE org_id = $1 AND user_id = $2 AND day = $3",
    )
    .bind(org)
    .bind(dst_gap_user)
    .bind(d(2026, 3, 8))
    .fetch_one(&mut *tx)
    .await
    .expect("dst gap row");
    assert_eq!(dst_gap, 0);

    // Cross-timezone windows match by the window's local date and clip into
    // both adjacent user days (Monday 22:00-24:00 = 120, Tuesday 00:00-06:00
    // = 360). The 13:00-17:00 window misses Monday entirely (reversed clip)
    // and lands only on Tuesday (240).
    let split_minutes: Vec<(NaiveDate, i32)> = sqlx::query_as(
        "SELECT day, expected_minutes FROM ops.v1_utilisation_capacity_daily \
         WHERE org_id = $1 AND user_id = $2 AND day IN ($3, $4) ORDER BY day",
    )
    .bind(org)
    .bind(tokyo_split_user)
    .bind(d(2026, 7, 6))
    .bind(d(2026, 7, 7))
    .fetch_all(&mut *tx)
    .await
    .expect("tokyo split rows");
    assert_eq!(
        split_minutes,
        vec![(d(2026, 7, 6), 120), (d(2026, 7, 7), 360)]
    );

    let gap_minutes: Vec<(NaiveDate, i32)> = sqlx::query_as(
        "SELECT day, expected_minutes FROM ops.v1_utilisation_capacity_daily \
         WHERE org_id = $1 AND user_id = $2 AND day IN ($3, $4) ORDER BY day",
    )
    .bind(org)
    .bind(tokyo_gap_user)
    .bind(d(2026, 7, 6))
    .bind(d(2026, 7, 7))
    .fetch_all(&mut *tx)
    .await
    .expect("tokyo gap rows");
    assert_eq!(gap_minutes, vec![(d(2026, 7, 6), 0), (d(2026, 7, 7), 240)]);

    // Inactive users stop at their latest recorded local boundary (the
    // 2026-04-01T02:00Z entry is 2026-03-31 in New York); they never extend
    // the spine to today.
    let inactive_max: Option<NaiveDate> = sqlx::query_scalar(
        "SELECT max(day) FROM ops.v1_utilisation_capacity_daily \
         WHERE org_id = $1 AND user_id = $2",
    )
    .bind(org)
    .bind(inactive_user)
    .fetch_one(&mut *tx)
    .await
    .expect("inactive max day");
    assert_eq!(inactive_max, Some(d(2026, 3, 31)));

    // The sparkline on the DST day buckets by the local date (not UTC next day):
    // the 2026-03-09T02:00Z entry belongs to local 2026-03-08, so no 03-09 row.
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
         WHERE org_id = $1 AND user_id = $2 AND day = $3 AND client_id = $4",
    )
    .bind(org)
    .bind(ny_user)
    .bind(d(2026, 3, 8))
    .bind(client)
    .fetch_one(&mut *tx)
    .await
    .expect("activity bucket");
    assert_eq!(act.get::<Option<Uuid>, _>("client_id"), Some(client));
    assert_eq!(act.get::<String, _>("service_type"), "uncategorized");
    assert_eq!(act.get::<i64, _>("logged_minutes"), 105);
    assert_eq!(act.get::<i64, _>("billable_minutes"), 75);
    assert_eq!(act.get::<i64, _>("non_billable_minutes"), 30);
    assert_eq!(act.get::<i64, _>("entry_count"), 3);

    let internal = sqlx::query(
        "SELECT logged_minutes, billable_minutes, non_billable_minutes, entry_count \
         FROM ops.v1_utilisation_activity_daily \
         WHERE org_id = $1 AND user_id = $2 AND day = $3 AND client_id IS NULL",
    )
    .bind(org)
    .bind(ny_user)
    .bind(d(2026, 3, 8))
    .fetch_one(&mut *tx)
    .await
    .expect("internal bucket");
    assert_eq!(internal.get::<i64, _>("logged_minutes"), 20);
    assert_eq!(internal.get::<i64, _>("billable_minutes"), 0);
    assert_eq!(internal.get::<i64, _>("non_billable_minutes"), 20);
    assert_eq!(internal.get::<i64, _>("entry_count"), 1);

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
    // EUR 5000 with no snapshot (unconverted). Credits: USD -3000, EUR -2000
    // against the snapped EUR invoice using its own stored snapshot, and a
    // free-standing EUR -1000 credit with its own explicit snapshot.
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
            status, created_at, fx_rate_used, fx_rate_date, fx_source, base_total_minor) \
         VALUES ($1, $2, 'CN-US', $3, $4, 'USD', 3000, 'issued', $5, NULL, NULL, NULL, NULL), \
                ($6, $2, 'CN-EU', $3, $7, 'EUR', 2000, 'issued', $5, 1.10, $8, 'test', 2200), \
                ($9, $2, 'CN-SA', $3, NULL, 'EUR', 1000, 'issued', $5, 0.90, $8, 'manual', 900)",
    )
    .bind(fixed_uuid(423_270))
    .bind(org)
    .bind(client)
    .bind(usd_invoice)
    .bind(at(d(2026, 4, 6)))
    .bind(fixed_uuid(423_271))
    .bind(eur_invoice)
    .bind(d(2026, 4, 6))
    .bind(fixed_uuid(423_272))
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
    // Revenue: converted/base rows total 20000 - 3000 + 11000 - 2200 - 900;
    // the unconverted invoice is surfaced as a row with NULL base, not guessed.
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
    assert_eq!(revenue.get::<i64, _>("rows"), 6);
    assert_eq!(revenue.get::<i64, _>("base_sum"), 24_900);
    assert_eq!(revenue.get::<i64, _>("unconverted"), 1);
    assert_eq!(revenue.get::<i64, _>("credits"), 3);
    let standalone = sqlx::query(
        "SELECT base_amount_minor, fx_status, fx_source, fx_rate_used::text AS rate \
         FROM ops.v1_profitability_revenue_facts \
         WHERE org_id = $1 AND fact_id = $2",
    )
    .bind(org)
    .bind(fixed_uuid(423_272))
    .fetch_one(&mut *tx)
    .await
    .expect("standalone credit fact");
    assert_eq!(
        standalone.get::<Option<i64>, _>("base_amount_minor"),
        Some(-900)
    );
    assert_eq!(standalone.get::<String, _>("fx_status"), "converted");
    assert_eq!(
        standalone.get::<Option<String>, _>("fx_source").as_deref(),
        Some("manual")
    );
    assert_eq!(
        standalone.get::<Option<String>, _>("rate").as_deref(),
        Some("0.900000000000")
    );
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
    assert_eq!(daily.get::<i64, _>("revenue"), 24_900);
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

    // Summing row margins would silently drop the NULL-incomplete groups and
    // report a confident, wrong client margin. The aggregate expression uses
    // the summed unknown counters and returns NULL when any fact is missing.
    let client_margin = sqlx::query(
        "SELECT CASE WHEN sum(unconverted_revenue_count) = 0 \
                       AND sum(unknown_cost_count) = 0 \
                     THEN (sum(revenue_base_minor) - sum(cost_base_minor))::bigint \
                END AS margin, \
                sum(unconverted_revenue_count)::bigint AS unconverted, \
                sum(unknown_cost_count)::bigint AS unknown \
         FROM ops.v1_profitability_daily WHERE org_id = $1",
    )
    .bind(org)
    .fetch_one(&mut *tx)
    .await
    .expect("client margin aggregate");
    assert_eq!(client_margin.get::<Option<i64>, _>("margin"), None);
    assert_eq!(client_margin.get::<i64, _>("unconverted"), 1);
    assert_eq!(client_margin.get::<i64, _>("unknown"), 1);

    // A complete service-type group still yields a known margin.
    let known_margin: Option<i64> = sqlx::query_scalar(
        "SELECT CASE WHEN sum(unconverted_revenue_count) = 0 \
                       AND sum(unknown_cost_count) = 0 \
                     THEN (sum(revenue_base_minor) - sum(cost_base_minor))::bigint \
                END \
         FROM ops.v1_profitability_daily \
         WHERE org_id = $1 AND service_type = 'time_materials'",
    )
    .bind(org)
    .fetch_one(&mut *tx)
    .await
    .expect("known group margin");
    assert_eq!(known_margin, Some(20_000));

    let payment_base: i64 = sqlx::query_scalar(
        "SELECT sum(base_amount_minor)::bigint FROM ops.v1_invoice_payment_facts \
         WHERE org_id = $1 AND fact_kind = 'payment'",
    )
    .bind(org)
    .fetch_one(&mut *tx)
    .await
    .expect("payment facts");
    assert_eq!(payment_base, 5_000);
    let standalone_payment_fact = sqlx::query(
        "SELECT base_amount_minor, fx_status FROM ops.v1_invoice_payment_facts \
         WHERE org_id = $1 AND fact_kind = 'credit_note' AND fact_id = $2",
    )
    .bind(org)
    .bind(fixed_uuid(423_272))
    .fetch_one(&mut *tx)
    .await
    .expect("standalone credit payment fact");
    assert_eq!(
        standalone_payment_fact.get::<Option<i64>, _>("base_amount_minor"),
        Some(-900)
    );
    assert_eq!(
        standalone_payment_fact.get::<String, _>("fx_status"),
        "converted"
    );
    let daily_revenue: i64 = sqlx::query_scalar(
        "SELECT COALESCE(sum(revenue_base_minor), 0)::bigint \
         FROM ops.v1_profitability_daily WHERE org_id = $1",
    )
    .bind(org)
    .fetch_one(&mut *tx)
    .await
    .expect("daily revenue");
    assert_eq!(daily_revenue, 24_900);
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

    // RLS isolation on cohort and lifecycle views: seed a row in another org
    // so the admin-visible count is non-zero and the app count can actually fail.
    let other = seed_org(&db.admin, 423_301).await;
    let foreign_client = fixed_uuid(423_312);
    seed_client(&db.admin, other, foreign_client, "Foreign Cohort").await;
    sqlx::query(
        "INSERT INTO client_lifecycle_events \
           (id, org_id, client_id, state, effective_on, reason, actor_user_id, origin) \
         VALUES ($1, $2, $3, 'active', $4, NULL, $5, 'live')",
    )
    .bind(fixed_uuid(423_499))
    .bind(other)
    .bind(foreign_client)
    .bind(d(2026, 5, 1))
    .bind(fixed_uuid(423_500))
    .execute(&db.admin)
    .await
    .expect("foreign lifecycle event");
    let admin_foreign: i64 =
        sqlx::query_scalar("SELECT count(*) FROM ops.v1_client_cohort_facts WHERE org_id = $1")
            .bind(other)
            .fetch_one(&db.admin)
            .await
            .expect("admin foreign cohort");
    assert!(admin_foreign > 0, "foreign cohort fixture exists");
    let foreign: i64 =
        sqlx::query_scalar("SELECT count(*) FROM ops.v1_client_cohort_facts WHERE org_id = $1")
            .bind(other)
            .fetch_one(&mut *tx)
            .await
            .expect("foreign cohort");
    assert_eq!(foreign, 0);
}

#[tokio::test]
async fn utilisation_capacity_handles_extreme_timezone_offset_windows() {
    let db = test_db().await;
    let org = seed_org(&db.admin, 423_600).await;
    let kiritimati_user = fixed_uuid(423_610);
    let pago_user = fixed_uuid(423_611);
    seed_user(
        &db.admin,
        org,
        kiritimati_user,
        "kiritimati@analytics.test",
        "Pacific/Kiritimati",
        None,
    )
    .await;
    seed_user(
        &db.admin,
        org,
        pago_user,
        "pago@analytics.test",
        "Pacific/Pago_Pago",
        None,
    )
    .await;
    for (id, user_id, weekday, start, end, tz) in [
        // Monday 23:00-23:30 Pago Pago (UTC-11) is Wednesday 00:00-00:30
        // in Kiritimati (UTC+14): the window date is two days behind the day.
        (
            fixed_uuid(423_620),
            kiritimati_user,
            0,
            "23:00",
            "23:30",
            "Pacific/Pago_Pago",
        ),
        // Friday 00:00-00:30 Kiritimati (UTC+14) is Wednesday 23:00-23:30
        // in Pago Pago (UTC-11): the window date is two days ahead of the day.
        (
            fixed_uuid(423_621),
            pago_user,
            4,
            "00:00",
            "00:30",
            "Pacific/Kiritimati",
        ),
    ] {
        sqlx::query(
            "INSERT INTO availability_windows \
               (id, org_id, user_id, weekday, start_local, end_local, timezone, \
                effective_from, effective_until) \
             VALUES ($1, $2, $3, $4, $5::time, $6::time, $7, $8, $9)",
        )
        .bind(id)
        .bind(org)
        .bind(user_id)
        .bind(weekday)
        .bind(start)
        .bind(end)
        .bind(tz)
        .bind(d(2026, 7, 1))
        .bind(d(2026, 7, 31))
        .execute(&db.admin)
        .await
        .expect("seed extreme timezone window");
    }

    let mut tx = org_tx(&db.app, org).await;
    for (user_id, label) in [
        (kiritimati_user, "window date two days behind"),
        (pago_user, "window date two days ahead"),
    ] {
        let expected: i32 = sqlx::query_scalar(
            "SELECT expected_minutes FROM ops.v1_utilisation_capacity_daily \
             WHERE org_id = $1 AND user_id = $2 AND day = $3",
        )
        .bind(org)
        .bind(user_id)
        .bind(d(2026, 7, 8))
        .fetch_one(&mut *tx)
        .await
        .unwrap_or_else(|e| panic!("capacity row ({label}): {e}"));
        assert_eq!(expected, 30, "{label} still contributes to the user day");
    }
}

#[tokio::test]
async fn project_time_attributes_to_the_project_client_in_new_marts() {
    let db = test_db().await;
    let org = seed_org(&db.admin, 423_700).await;
    let user = fixed_uuid(423_710);
    seed_user(
        &db.admin,
        org,
        user,
        "project@analytics.test",
        "UTC",
        Some(6_000),
    )
    .await;
    let client = fixed_uuid(423_720);
    seed_client(&db.admin, org, client, "Project Client").await;
    let project = fixed_uuid(423_730);
    let phase = fixed_uuid(423_731);
    sqlx::query(
        "INSERT INTO projects (id, org_id, client_id, name) VALUES ($1, $2, $3, 'Client project')",
    )
    .bind(project)
    .bind(org)
    .bind(client)
    .execute(&db.admin)
    .await
    .expect("seed project");
    sqlx::query(
        "INSERT INTO project_phases (id, org_id, project_id, name) VALUES ($1, $2, $3, 'Delivery')",
    )
    .bind(phase)
    .bind(org)
    .bind(project)
    .execute(&db.admin)
    .await
    .expect("seed phase");
    let entry = fixed_uuid(423_740);
    let started = chrono::DateTime::parse_from_rfc3339("2026-04-02T09:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    sqlx::query(
        "INSERT INTO time_entries \
           (id, org_id, ticket_id, phase_id, user_id, started_at, ended_at, minutes, billable) \
         VALUES ($1, $2, NULL, $3, $4, $5, $6, 60, true)",
    )
    .bind(entry)
    .bind(org)
    .bind(phase)
    .bind(user)
    .bind(started)
    .bind(started + Duration::minutes(60))
    .execute(&db.admin)
    .await
    .expect("seed project time entry");

    let mut tx = org_tx(&db.app, org).await;
    let activity = sqlx::query(
        "SELECT client_id, client_name, logged_minutes FROM ops.v1_utilisation_activity_daily \
         WHERE org_id = $1 AND user_id = $2 AND day = $3",
    )
    .bind(org)
    .bind(user)
    .bind(d(2026, 4, 2))
    .fetch_one(&mut *tx)
    .await
    .expect("activity row");
    assert_eq!(activity.get::<Option<Uuid>, _>("client_id"), Some(client));
    assert_eq!(
        activity.get::<Option<String>, _>("client_name").as_deref(),
        Some("Project Client")
    );
    assert_eq!(activity.get::<i64, _>("logged_minutes"), 60);

    let labour = sqlx::query(
        "SELECT client_id, client_name, base_amount_minor, costed_minutes \
         FROM ops.v1_profitability_cost_facts \
         WHERE org_id = $1 AND fact_kind = 'labour' AND fact_id = $2",
    )
    .bind(org)
    .bind(entry)
    .fetch_one(&mut *tx)
    .await
    .expect("labour cost fact");
    assert_eq!(labour.get::<Option<Uuid>, _>("client_id"), Some(client));
    assert_eq!(
        labour.get::<Option<String>, _>("client_name").as_deref(),
        Some("Project Client")
    );
    assert_eq!(
        labour.get::<Option<i64>, _>("base_amount_minor"),
        Some(6_000)
    );
    assert_eq!(labour.get::<i32, _>("costed_minutes"), 60);

    let daily = sqlx::query(
        "SELECT client_id, client_name, cost_base_minor \
         FROM ops.v1_profitability_daily \
         WHERE org_id = $1 AND day = $2 AND client_id = $3 AND service_type = 'uncategorized'",
    )
    .bind(org)
    .bind(d(2026, 4, 2))
    .bind(client)
    .fetch_one(&mut *tx)
    .await
    .expect("daily project cost row");
    assert_eq!(daily.get::<Option<Uuid>, _>("client_id"), Some(client));
    assert_eq!(
        daily.get::<Option<String>, _>("client_name").as_deref(),
        Some("Project Client")
    );
    assert_eq!(daily.get::<i64, _>("cost_base_minor"), 6_000);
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
