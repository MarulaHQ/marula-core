//! Issue #527 migration/backfill proof on a pre-upgrade-shaped database.
//!
//! The test builds the old shape inside one transaction (drops the new
//! columns/tables/views, seeds clients and contracts as they existed before
//! the migration), replays both new migrations verbatim, checks the backfill,
//! append-only guards and read views, then rolls the whole transaction back so
//! the shared schema is untouched. No pre-upgrade history is invented and the
//! old-shaped rows are real inserts, not mocks.

mod common;

use common::test_db;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

const MIGRATION_CLIENT: &str = include_str!("../migrations/0278_client_lifecycle.sql");
const MIGRATION_REVENUE: &str = include_str!("../migrations/0279_recurring_revenue_history.sql");

fn cid(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

async fn reset_to_old_shape(tx: &mut Transaction<'_, Postgres>) {
    sqlx::raw_sql(
        r#"
        DROP VIEW IF EXISTS ops.v1_client_cohort_facts;
        DROP VIEW IF EXISTS ops.v1_client_lifecycle;
        DROP VIEW IF EXISTS ops.v1_client_lifecycle_events;
        DROP VIEW IF EXISTS ops.v1_contract_revenue_versions;
        DROP VIEW IF EXISTS ops.v1_contract_revenue_movements;
        DROP VIEW IF EXISTS ops.v1_contract_revenue_coverage;
        DROP TABLE IF EXISTS contract_revenue_versions;
        DROP TABLE IF EXISTS contract_revenue_coverage;
        DROP TABLE IF EXISTS client_lifecycle_events;
        ALTER TABLE clients
          DROP COLUMN IF EXISTS lifecycle_state,
          DROP COLUMN IF EXISTS lifecycle_started_on,
          DROP COLUMN IF EXISTS lifecycle_ended_on,
          DROP COLUMN IF EXISTS lifecycle_end_reason;
        "#,
    )
    .execute(&mut **tx)
    .await
    .expect("reset schema to pre-0278 shape");
}

async fn seed_old_shape(tx: &mut Transaction<'_, Postgres>) -> (Uuid, Uuid) {
    let org = cid(0x5270_0000_0000_0000_0000_0000_0000_0001);
    let client = cid(0x5270_0000_0000_0000_0000_0000_0000_0002);
    sqlx::raw_sql(&format!(
        r#"
        INSERT INTO orgs (id, name, slug)
        VALUES ('{org}', 'Backfill Org', 'backfill-org-527');

        INSERT INTO clients (id, org_id, name, created_at, updated_at)
        VALUES ('{client}', '{org}', 'Existing Client',
                '2024-03-10 23:30:00+00', '2024-03-10 23:30:00+00');

        -- Per-unit billing counts active devices only.
        INSERT INTO device_assets (id, org_id, client_id, tag, name, status)
        VALUES
          ('{d1}', '{org}', '{client}', 'D-1', 'Laptop 1', 'active'),
          ('{d2}', '{org}', '{client}', 'D-2', 'Laptop 2', 'active'),
          ('{d3}', '{org}', '{client}', 'D-3', 'Laptop 3', 'active'),
          ('{d4}', '{org}', '{client}', 'D-4', 'Retired laptop', 'retired');

        INSERT INTO contracts
          (id, org_id, client_id, number, name, contract_type, status, currency,
           effective_from, billing_frequency, billing_anchor, amount_minor,
           unit_price_minor, unit_basis)
        VALUES
          ('{c1}', '{org}', '{client}', 'C-001', 'Recurring monthly', 'recurring', 'active',
           'USD', '2024-03-10', 'monthly', '2024-03-10', 100000, NULL, NULL),
          ('{c2}', '{org}', '{client}', 'C-002', 'Retainer quarterly', 'retainer', 'active',
           'USD', '2024-03-10', 'quarterly', '2024-03-10', 30000, NULL, NULL),
          ('{c3}', '{org}', '{client}', 'C-003', 'Per-unit monthly', 'per_unit', 'active',
           'USD', '2024-03-10', 'monthly', '2024-03-10', NULL, 5000, 'devices'),
          ('{c4}', '{org}', '{client}', 'C-004', 'Draft recurring', 'recurring', 'draft',
           'USD', '2024-03-10', 'monthly', '2024-03-10', 50000, NULL, NULL),
          ('{c5}', '{org}', '{client}', 'C-005', 'Foreign recurring', 'recurring', 'active',
           'EUR', '2024-03-10', 'monthly', '2024-03-10', 120000, NULL, NULL),
          ('{c6}', '{org}', '{client}', 'C-006', 'T and M', 'time_and_materials', 'active',
           'USD', '2024-03-10', 'monthly', '2024-03-10', NULL, NULL, NULL),
          ('{c7}', '{org}', '{client}', 'C-007', 'Cancelled annual', 'recurring', 'cancelled',
           'USD', '2024-03-10', 'annual', '2024-03-10', 120000, NULL, NULL)
        "#,
        d1 = cid(0x5270_0000_0000_0000_0000_0000_0000_0011),
        d2 = cid(0x5270_0000_0000_0000_0000_0000_0000_0012),
        d3 = cid(0x5270_0000_0000_0000_0000_0000_0000_0013),
        d4 = cid(0x5270_0000_0000_0000_0000_0000_0000_0014),
        c1 = cid(0x5270_0000_0000_0000_0000_0000_0000_0021),
        c2 = cid(0x5270_0000_0000_0000_0000_0000_0000_0022),
        c3 = cid(0x5270_0000_0000_0000_0000_0000_0000_0023),
        c4 = cid(0x5270_0000_0000_0000_0000_0000_0000_0024),
        c5 = cid(0x5270_0000_0000_0000_0000_0000_0000_0025),
        c6 = cid(0x5270_0000_0000_0000_0000_0000_0000_0026),
        c7 = cid(0x5270_0000_0000_0000_0000_0000_0000_0027),
        client = client,
        org = org,
    ))
    .execute(&mut **tx)
    .await
    .expect("seed old-shaped rows");
    // The idempotency sequence table is touched by routes, not by this SQL.
    (org, client)
}

#[tokio::test]
async fn migrations_backfill_existing_shape_and_expose_honest_facts() {
    let db = test_db().await;
    let mut tx = db.admin.begin().await.expect("begin backfill transaction");
    reset_to_old_shape(&mut tx).await;
    let (org, client) = seed_old_shape(&mut tx).await;

    sqlx::raw_sql(MIGRATION_CLIENT)
        .execute(&mut *tx)
        .await
        .expect("0278 applies on the old shape");
    sqlx::raw_sql(MIGRATION_REVENUE)
        .execute(&mut *tx)
        .await
        .expect("0279 applies on the old shape");

    // --- client lifecycle backfill: active, UTC start date, no invented end --
    let row = sqlx::query!(
        "SELECT lifecycle_state, lifecycle_started_on, lifecycle_ended_on, lifecycle_end_reason \
         FROM clients WHERE id = $1",
        client
    )
    .fetch_one(&mut *tx)
    .await
    .expect("client lifecycle row");
    assert_eq!(row.lifecycle_state, "active");
    assert_eq!(
        row.lifecycle_started_on,
        chrono::NaiveDate::from_ymd_opt(2024, 3, 10).unwrap(),
        "start date is the UTC date of created_at (23:30 UTC stays on the 10th)"
    );
    assert_eq!(
        row.lifecycle_ended_on, None,
        "no pre-upgrade client gets an invented end date"
    );
    assert_eq!(row.lifecycle_end_reason, None);
    let updated_unchanged = sqlx::query_scalar!(
        "SELECT updated_at = '2024-03-10 23:30:00+00'::timestamptz FROM clients WHERE id = $1",
        client
    )
    .fetch_one(&mut *tx)
    .await
    .expect("client updated_at preserved");
    assert_eq!(
        updated_unchanged,
        Some(true),
        "backfill does not rewrite updated_at"
    );

    let event = sqlx::query!(
        "SELECT state, effective_on, origin, actor_user_id \
         FROM client_lifecycle_events WHERE client_id = $1",
        client
    )
    .fetch_one(&mut *tx)
    .await
    .expect("one opening lifecycle event");
    assert_eq!(event.state, "active");
    assert_eq!(event.effective_on, row.lifecycle_started_on);
    assert_eq!(event.origin, "backfill");
    assert_eq!(
        event.actor_user_id, None,
        "the old schema had no actor to attribute"
    );

    // --- revenue versions: one opening row per recurring/retainer/per-unit ---
    let versions_n: i64 =
        sqlx::query_scalar!("SELECT count(*) AS \"n!\" FROM contract_revenue_versions")
            .fetch_one(&mut *tx)
            .await
            .expect("count versions");
    assert_eq!(versions_n, 6, "6 MRR contracts; T&M gets no row");
    let cutover: chrono::NaiveDate = sqlx::query_scalar!("SELECT (now() AT TIME ZONE 'UTC')::date")
        .fetch_one(&mut *tx)
        .await
        .expect("cutover date")
        .expect("cutover date is non-null");
    let opening_n: i64 = sqlx::query_scalar!(
        "SELECT count(*) AS \"n!\" FROM contract_revenue_versions WHERE origin = 'backfill' \
         AND movement = 'other' AND version_no = 1"
    )
    .fetch_one(&mut *tx)
    .await
    .expect("count opening versions");
    assert_eq!(opening_n, 6);
    let wrong_date_n: i64 = sqlx::query_scalar!(
        "SELECT count(*) AS \"n!\" FROM contract_revenue_versions \
         WHERE version_effective_on <> (SELECT coverage_starts_on FROM contract_revenue_coverage WHERE org_id = \
           (SELECT org_id FROM contract_revenue_versions LIMIT 1))"
    )
    .fetch_one(&mut *tx)
    .await
    .expect("count mismatched opening dates");
    assert_eq!(
        wrong_date_n, 0,
        "every opening fact uses the documented cutover date"
    );
    let c1 = sqlx::query!(
        r#"SELECT period_amount_minor, monthly_amount_minor, included,
                  base_monthly_amount_minor,
                  fx_rate_used IS NOT NULL AS "has_rate!",
                  fx_rate_used::bigint AS "rate_used_bigint",
                  currency
           FROM contract_revenue_versions WHERE contract_id = $1"#,
        cid(0x5270_0000_0000_0000_0000_0000_0000_0021)
    )
    .fetch_one(&mut *tx)
    .await
    .expect("monthly recurring fact");
    assert_eq!(
        (
            c1.period_amount_minor,
            c1.monthly_amount_minor,
            c1.included,
            c1.base_monthly_amount_minor,
            c1.has_rate
        ),
        (100_000, 100_000, true, Some(100_000), false)
    );

    let c2 = sqlx::query!(
        "SELECT period_amount_minor, monthly_amount_minor FROM contract_revenue_versions \
         WHERE contract_id = $1",
        cid(0x5270_0000_0000_0000_0000_0000_0000_0022)
    )
    .fetch_one(&mut *tx)
    .await
    .expect("quarterly retainer fact");
    assert_eq!(
        (c2.period_amount_minor, c2.monthly_amount_minor),
        (30_000, 10_000)
    );

    let c3 = sqlx::query!(
        "SELECT period_amount_minor, monthly_amount_minor, unit_price_minor, unit_quantity \
         FROM contract_revenue_versions WHERE contract_id = $1",
        cid(0x5270_0000_0000_0000_0000_0000_0000_0023)
    )
    .fetch_one(&mut *tx)
    .await
    .expect("per-unit fact");
    assert_eq!(
        (
            c3.period_amount_minor,
            c3.monthly_amount_minor,
            c3.unit_price_minor,
            c3.unit_quantity
        ),
        (15_000, 15_000, Some(5_000), Some(3))
    );

    let c4_included = sqlx::query_scalar!(
        "SELECT included FROM contract_revenue_versions WHERE contract_id = $1",
        cid(0x5270_0000_0000_0000_0000_0000_0000_0024)
    )
    .fetch_one(&mut *tx)
    .await
    .expect("draft fact");
    assert!(
        !c4_included,
        "a draft contract is a fact but not included in MRR"
    );

    let c5 = sqlx::query!(
        r#"SELECT base_monthly_amount_minor,
                  fx_rate_used IS NOT NULL AS "has_rate!",
                  fx_rate_date IS NOT NULL AS "has_rate_date!"
           FROM contract_revenue_versions WHERE contract_id = $1"#,
        cid(0x5270_0000_0000_0000_0000_0000_0000_0025)
    )
    .fetch_one(&mut *tx)
    .await
    .expect("foreign fact is unconverted, not guessed");
    assert_eq!(
        (c5.base_monthly_amount_minor, c5.has_rate, c5.has_rate_date),
        (None, false, false)
    );

    let c6_rows: i64 = sqlx::query_scalar!(
        "SELECT count(*) AS \"n!\" FROM contract_revenue_versions WHERE contract_id = $1",
        cid(0x5270_0000_0000_0000_0000_0000_0000_0026)
    )
    .fetch_one(&mut *tx)
    .await
    .expect("count T&M versions");
    assert_eq!(c6_rows, 0, "T&M is not MRR");

    let c7 = sqlx::query!(
        "SELECT monthly_amount_minor, included FROM contract_revenue_versions \
         WHERE contract_id = $1",
        cid(0x5270_0000_0000_0000_0000_0000_0000_0027)
    )
    .fetch_one(&mut *tx)
    .await
    .expect("annual cancelled fact");
    assert_eq!((c7.monthly_amount_minor, c7.included), (10_000, false));

    // --- coverage + ops read shapes -------------------------------------------
    let coverage = sqlx::query!(
        "SELECT coverage_starts_on, origin FROM contract_revenue_coverage WHERE org_id = $1",
        org
    )
    .fetch_one(&mut *tx)
    .await
    .expect("org coverage row");
    assert_eq!(
        (coverage.coverage_starts_on, coverage.origin.as_str()),
        (cutover, "backfill")
    );

    let lifecycle_rows: i64 = sqlx::query_scalar!(
        "SELECT count(*) AS \"n!\" FROM ops.v1_client_lifecycle WHERE client_id = $1",
        cid(0x5270_0000_0000_0000_0000_0000_0000_0002)
    )
    .fetch_one(&mut *tx)
    .await
    .expect("count lifecycle view");
    assert_eq!(lifecycle_rows, 1);
    let event_rows: i64 =
        sqlx::query_scalar!("SELECT count(*) AS \"n!\" FROM ops.v1_client_lifecycle_events")
            .fetch_one(&mut *tx)
            .await
            .expect("count lifecycle events view");
    assert_eq!(event_rows, 1);
    let version_rows: i64 =
        sqlx::query_scalar!("SELECT count(*) AS \"n!\" FROM ops.v1_contract_revenue_versions")
            .fetch_one(&mut *tx)
            .await
            .expect("count revenue versions view");
    assert_eq!(version_rows, 6);
    let opening_movements: i64 = sqlx::query_scalar!(
        "SELECT count(*) AS \"n!\" FROM ops.v1_contract_revenue_movements \
         WHERE is_opening AND delta_mrr_amount_minor IS NULL \
           AND delta_base_mrr_amount_minor IS NULL"
    )
    .fetch_one(&mut *tx)
    .await
    .expect("count opening movements");
    assert_eq!(opening_movements, 6, "opening baseline is not a movement");
    let unconverted_rows: i64 = sqlx::query_scalar!(
        "SELECT count(*) AS \"n!\" FROM ops.v1_contract_revenue_versions WHERE fx_status = 'unconverted'"
    )
    .fetch_one(&mut *tx)
    .await
    .expect("count unconverted rows");
    assert_eq!(unconverted_rows, 1);

    // --- append-only guards (savepoints keep the transaction usable) ----------
    sqlx::raw_sql("SAVEPOINT lifecycle_guard")
        .execute(&mut *tx)
        .await
        .unwrap();
    let update_event = sqlx::raw_sql("UPDATE client_lifecycle_events SET reason = 'changed'")
        .execute(&mut *tx)
        .await;
    let event_err = update_event.expect_err("lifecycle history refuses UPDATE");
    assert!(
        event_err.to_string().contains("append-only"),
        "the refusal must come from the append-only guard: {event_err}"
    );
    sqlx::raw_sql("ROLLBACK TO SAVEPOINT lifecycle_guard")
        .execute(&mut *tx)
        .await
        .unwrap();

    sqlx::raw_sql("SAVEPOINT revenue_guard")
        .execute(&mut *tx)
        .await
        .unwrap();
    let update_version = sqlx::raw_sql("UPDATE contract_revenue_versions SET movement = 'new'")
        .execute(&mut *tx)
        .await;
    let version_err = update_version.expect_err("revenue facts refuse UPDATE");
    assert!(
        version_err.to_string().contains("append-only"),
        "the refusal must come from the append-only guard: {version_err}"
    );
    sqlx::raw_sql("ROLLBACK TO SAVEPOINT revenue_guard")
        .execute(&mut *tx)
        .await
        .unwrap();

    // Everything above was DDL + seeded rows inside one transaction; roll it
    // back so the shared schema stays at the migrated shape for other tests.
    tx.rollback().await.expect("rollback backfill probe");

    // --- RLS: both new fact tables and every new view scope by org -----------
    let org_a = cid(0x5270_0000_0000_0000_0000_0000_0000_1001);
    let org_b = cid(0x5270_0000_0000_0000_0000_0000_0000_1002);
    let client_a = cid(0x5270_0000_0000_0000_0000_0000_0000_1011);
    let client_b = cid(0x5270_0000_0000_0000_0000_0000_0000_1012);
    let contract_a = cid(0x5270_0000_0000_0000_0000_0000_0000_1021);
    let contract_b = cid(0x5270_0000_0000_0000_0000_0000_0000_1022);
    sqlx::raw_sql(&format!(
        r#"
        INSERT INTO orgs (id, name, slug) VALUES
          ('{org_a}', 'RLS A', 'rls-a-527'),
          ('{org_b}', 'RLS B', 'rls-b-527');
        INSERT INTO clients (id, org_id, name) VALUES
          ('{client_a}', '{org_a}', 'Client A'),
          ('{client_b}', '{org_b}', 'Client B');
        INSERT INTO contracts
          (id, org_id, client_id, number, name, contract_type, status, currency,
           effective_from, billing_frequency, billing_anchor, amount_minor)
        VALUES
          ('{contract_a}', '{org_a}', '{client_a}', 'A-1', 'A recurring', 'recurring',
           'active', 'USD', '2024-01-01', 'monthly', '2024-01-01', 1000),
          ('{contract_b}', '{org_b}', '{client_b}', 'B-1', 'B recurring', 'recurring',
           'active', 'USD', '2024-01-01', 'monthly', '2024-01-01', 2000);
        INSERT INTO client_lifecycle_events
          (id, org_id, client_id, state, effective_on, actor_user_id, origin)
        VALUES
          ('{ev_a}', '{org_a}', '{client_a}', 'active', '2024-01-01', NULL, 'backfill'),
          ('{ev_b}', '{org_b}', '{client_b}', 'active', '2024-01-01', NULL, 'backfill');
        INSERT INTO contract_revenue_versions
          (id, org_id, contract_id, client_id, version_no, origin, movement,
           contract_type, contract_status, included, currency, billing_frequency,
           period_amount_minor, monthly_amount_minor, contract_effective_from,
           version_effective_on, base_currency, base_monthly_amount_minor,
           fx_rate_used, fx_rate_date, fx_source)
        VALUES
          ('{ver_a}', '{org_a}', '{contract_a}', '{client_a}', 1, 'backfill', 'other',
           'recurring', 'active', true, 'USD', 'monthly', 1000, 1000,
           '2024-01-01', '2024-01-01', 'USD', 1000, NULL, NULL, NULL),
          ('{ver_b}', '{org_b}', '{contract_b}', '{client_b}', 1, 'backfill', 'other',
           'recurring', 'active', true, 'USD', 'monthly', 2000, 2000,
           '2024-01-01', '2024-01-01', 'USD', 2000, NULL, NULL, NULL),
          ('{ver_a2}', '{org_a}', '{contract_a}', '{client_a}', 2, 'live', 'other',
           'recurring', 'active', true, 'USD', 'monthly', 1000, 1000,
           '2024-01-01', '2024-01-02', 'EUR', 900, 0.9, '2024-01-02', 'manual');
        INSERT INTO contract_revenue_coverage (org_id, coverage_starts_on, origin) VALUES
          ('{org_a}', '2024-01-01', 'backfill'),
          ('{org_b}', '2024-01-01', 'backfill');
        "#,
        org_a = org_a,
        org_b = org_b,
        client_a = client_a,
        client_b = client_b,
        contract_a = contract_a,
        contract_b = contract_b,
        ev_a = cid(0x5270_0000_0000_0000_0000_0000_0000_1031),
        ev_b = cid(0x5270_0000_0000_0000_0000_0000_0000_1032),
        ver_a = cid(0x5270_0000_0000_0000_0000_0000_0000_1041),
        ver_b = cid(0x5270_0000_0000_0000_0000_0000_0000_1042),
        ver_a2 = cid(0x5270_0000_0000_0000_0000_0000_0000_1043),
    ))
    .execute(&db.admin)
    .await
    .expect("seed RLS orgs");

    let mut app_tx = db.app.begin().await.expect("app tx");
    core_db::set_org(&mut app_tx, org_a)
        .await
        .expect("scope org A");
    for table in [
        "client_lifecycle_events",
        "contract_revenue_versions",
        "contract_revenue_coverage",
    ] {
        // Runtime SQL: closed set of three known table-name fragments.
        let count: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {table}"))
            .fetch_one(&mut *app_tx)
            .await
            .expect("scoped count");
        assert!(count >= 1, "org A sees its {table} rows");
        // Runtime SQL: closed set of three known table-name fragments.
        let foreign: i64 =
            sqlx::query_scalar(&format!("SELECT count(*) FROM {table} WHERE org_id = $1"))
                .bind(org_b)
                .fetch_one(&mut *app_tx)
                .await
                .expect("foreign count");
        assert_eq!(foreign, 0, "{table} hides org B under RLS");
    }
    for view in [
        "v1_client_lifecycle",
        "v1_client_lifecycle_events",
        "v1_contract_revenue_versions",
        "v1_contract_revenue_movements",
        "v1_contract_revenue_coverage",
    ] {
        // Runtime SQL: closed set of five known ops view-name fragments.
        let foreign: i64 = sqlx::query_scalar(&format!(
            "SELECT count(*) AS \"n!\" FROM ops.{view} WHERE org_id = $1"
        ))
        .bind(org_b)
        .fetch_one(&mut *app_tx)
        .await
        .expect("foreign view count");
        assert_eq!(foreign, 0, "ops.{view} hides org B under RLS");
    }
    // A version recorded against a second base currency has no comparable base
    // delta: subtracting EUR from USD would be a silent mixed-currency total.
    let base_change = sqlx::query!(
        r#"SELECT previous_base_currency,
                  base_currency AS "base_currency!",
                  delta_base_mrr_amount_minor
           FROM ops.v1_contract_revenue_movements
           WHERE org_id = $1 AND contract_id = $2 AND version_no = 2"#,
        org_a,
        contract_a
    )
    .fetch_one(&mut *app_tx)
    .await
    .expect("rebased movement row");
    assert_eq!(base_change.previous_base_currency.as_deref(), Some("USD"));
    assert_eq!(base_change.base_currency, "EUR");
    assert_eq!(
        base_change.delta_base_mrr_amount_minor, None,
        "base delta must not mix bases"
    );

    // A write claiming another org is refused by the WITH CHECK policy. The
    // deliberate failure aborts this transaction; roll back after checking.
    let cross = sqlx::query!(
        "INSERT INTO contract_revenue_coverage (org_id, coverage_starts_on, origin) \
         VALUES ($1, '2024-01-01', 'live')",
        org_b
    )
    .execute(&mut *app_tx)
    .await;
    let rls_err = cross.expect_err("cross-org insert must be refused by RLS");
    assert_eq!(
        rls_err
            .as_database_error()
            .and_then(|e| e.code())
            .as_deref(),
        Some("42501"),
        "the refusal must be the RLS policy check: {rls_err}"
    );
    app_tx.rollback().await.expect("rollback app tx");

    // Unscoped app connections default-deny every new table and view.
    let fresh = db.fresh_app_pool().await;
    let mut fresh_tx = fresh.begin().await.expect("fresh app tx");
    for relation in [
        "client_lifecycle_events",
        "contract_revenue_versions",
        "contract_revenue_coverage",
        "ops.v1_client_lifecycle",
        "ops.v1_client_lifecycle_events",
        "ops.v1_contract_revenue_versions",
        "ops.v1_contract_revenue_movements",
        "ops.v1_contract_revenue_coverage",
    ] {
        // Runtime SQL: closed set of eight known table/view-name fragments.
        let count: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {relation}"))
            .fetch_one(&mut *fresh_tx)
            .await
            .expect("default-deny count");
        assert_eq!(count, 0, "{relation} must default-deny without app.org_id");
    }
    fresh_tx.rollback().await.expect("rollback fresh tx");

    // The base currency is locked while revenue versions freeze base amounts.
    let mut admin_conn = db.admin.acquire().await.expect("admin connection");
    let err = core_db::orgs::change_base_currency(&mut admin_conn, org_a, "EUR")
        .await
        .expect_err("base change must be refused while revenue history exists");
    assert!(
        err.to_string().contains("recurring-revenue"),
        "refusal names the revenue history lock: {err}"
    );
}
