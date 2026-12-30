//! RLS isolation for the payroll export tables (issue #526, migration 0281).
//!
//! Seeds two orgs with connections, mappings, a run and an artifact under
//! the admin pool, then proves the app role sees only its own org's rows on
//! every new table, refuses a cross-org insert with SQLSTATE 42501, and
//! default-denies every table on a fresh unscoped app connection.

mod common;

use common::test_db;
use uuid::Uuid;

fn id(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

#[tokio::test]
async fn payroll_tables_are_org_scoped_under_rls() {
    let db = test_db().await;
    let org_a = id(0x5260_0000_0000_0000_0000_0000_0000_0001);
    let org_b = id(0x5260_0000_0000_0000_0000_0000_0000_0002);
    let user_a = id(0x5260_0000_0000_0000_0000_0000_0000_0011);
    let user_b = id(0x5260_0000_0000_0000_0000_0000_0000_0012);
    let conn_a = id(0x5260_0000_0000_0000_0000_0000_0000_0021);
    let conn_b = id(0x5260_0000_0000_0000_0000_0000_0000_0022);
    let run_a = id(0x5260_0000_0000_0000_0000_0000_0000_0031);
    let run_b = id(0x5260_0000_0000_0000_0000_0000_0000_0032);
    let hash = "a".repeat(64);

    sqlx::query!(
        "INSERT INTO orgs (id, name, slug) VALUES ($1, 'Payroll A', 'payroll-rls-a'), ($2, 'Payroll B', 'payroll-rls-b')",
        org_a,
        org_b,
    )
    .execute(&db.admin)
    .await
    .expect("seed orgs");
    for (org, user) in [(org_a, user_a), (org_b, user_b)] {
        let email = format!("worker-{user}@payroll.test");
        sqlx::query!(
            "INSERT INTO users (id, org_id, email, display_name, password_hash) VALUES ($1, $2, $3, 'Worker', 'hash')",
            user,
            org,
            email,
        )
        .execute(&db.admin)
        .await
        .expect("seed user");
    }
    for (org, conn, user) in [(org_a, conn_a, user_a), (org_b, conn_b, user_b)] {
        sqlx::query!(
            "INSERT INTO payroll_provider_connections (id, org_id, provider_key, label, created_by) VALUES ($1, $2, 'generic_csv', 'CSV', $3)",
            conn,
            org,
            user,
        )
        .execute(&db.admin)
        .await
        .expect("seed connection");
        sqlx::query!(
            "INSERT INTO payroll_worker_mappings (id, org_id, connection_id, user_id, provider_worker_id, mapping_version) VALUES ($1, $2, $3, $4, 'EMP-1', 0)",
            Uuid::now_v7(),
            org,
            conn,
            user,
        )
        .execute(&db.admin)
        .await
        .expect("seed worker mapping");
        sqlx::query!(
            "INSERT INTO payroll_pay_code_mappings (id, org_id, connection_id, source_key, provider_pay_code, mapping_version) VALUES ($1, $2, $3, 'remote', 'PAY-1', 0)",
            Uuid::now_v7(),
            org,
            conn,
        )
        .execute(&db.admin)
        .await
        .expect("seed pay-code mapping");
    }
    for (org, conn, run, user) in [
        (org_a, conn_a, run_a, user_a),
        (org_b, conn_b, run_b, user_b),
    ] {
        sqlx::query!(
            "INSERT INTO payroll_export_runs
               (id, org_id, connection_id, provider_key, period_from, period_to, timezone,
                status, dataset_snapshot, mapping_snapshot, mapping_version, total_minutes,
                total_entries, total_workers, created_by)
             VALUES ($1, $2, $3, 'generic_csv', '2026-03-01', '2026-03-07', 'UTC',
                     'ready', '{}'::jsonb, '{}'::jsonb, 0, 60, 1, 1, $4)",
            run,
            org,
            conn,
            user,
        )
        .execute(&db.admin)
        .await
        .expect("seed run");
        sqlx::query!(
            "INSERT INTO payroll_export_artifacts (id, org_id, run_id, filename, content_type, bytes, sha256)
             VALUES ($1, $2, $3, 'payroll.csv', 'text/csv', $4, $5)",
            Uuid::now_v7(),
            org,
            run,
            &b"worker_id\n"[..],
            hash.as_str(),
        )
        .execute(&db.admin)
        .await
        .expect("seed artifact");
        let request_key = format!("payroll-rls-attempt-{run}");
        sqlx::query!(
            "INSERT INTO payroll_export_submission_attempts
               (id, org_id, run_id, request_key, request_hash, reserved_seq, state)
             VALUES ($1, $2, $3, $4, 'hash', 1, 'pending')",
            Uuid::now_v7(),
            org,
            run,
            request_key,
        )
        .execute(&db.admin)
        .await
        .expect("seed submission attempt");
    }

    // App role bound to org A sees ONLY org A rows on every new table.
    let mut app_tx = db.app.begin().await.expect("app tx");
    core_db::set_org(&mut app_tx, org_a)
        .await
        .expect("set org scope");
    let tables = [
        "payroll_provider_connections",
        "payroll_worker_mappings",
        "payroll_pay_code_mappings",
        "payroll_export_runs",
        "payroll_export_artifacts",
        "payroll_export_submission_attempts",
    ];
    for table in tables {
        // Runtime SQL: closed set of six known payroll table names.
        let own: i64 =
            sqlx::query_scalar(&format!("SELECT count(*) FROM {table} WHERE org_id = $1"))
                .bind(org_a)
                .fetch_one(&mut *app_tx)
                .await
                .expect("own count");
        assert_eq!(own, 1, "org A sees its {table} row");
        let foreign: i64 =
            sqlx::query_scalar(&format!("SELECT count(*) FROM {table} WHERE org_id = $1"))
                .bind(org_b)
                .fetch_one(&mut *app_tx)
                .await
                .expect("foreign count");
        assert_eq!(foreign, 0, "{table} hides org B under RLS");
    }
    // A write claiming another org is refused by WITH CHECK.
    let cross = sqlx::query!(
        "INSERT INTO payroll_provider_connections (id, org_id, provider_key, label)
         VALUES ($1, $2, 'stub_api', 'Hijack')",
        Uuid::now_v7(),
        org_b,
    )
    .execute(&mut *app_tx)
    .await;
    let err = cross.expect_err("cross-org insert refused");
    assert_eq!(
        err.as_database_error().and_then(|e| e.code()).as_deref(),
        Some("42501"),
        "refusal must be the RLS policy check: {err}"
    );
    app_tx.rollback().await.expect("rollback app tx");

    // A fresh unscoped app connection default-denies every new table.
    let fresh = db.fresh_app_pool().await;
    let mut fresh_tx = fresh.begin().await.expect("fresh app tx");
    for table in tables {
        // Runtime SQL: closed set of six known payroll table names.
        let count: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {table}"))
            .fetch_one(&mut *fresh_tx)
            .await
            .expect("default-deny count");
        assert_eq!(count, 0, "{table} must default-deny without app.org_id");
    }
    fresh_tx.rollback().await.expect("rollback fresh tx");
}
