//! RLS isolation and append-only guarantees for the e-signature tables
//! (issue #406, migration 0343).
//!
//! Seeds two orgs with a connection, temp upload, request, recipient, file,
//! timeline event and webhook event under the admin pool, then proves the app
//! role sees only its own org's rows on every new table, refuses a cross-org
//! insert with SQLSTATE 42501, default-denies every table on a fresh unscoped
//! app connection, and that the timeline trigger refuses UPDATE and standalone
//! DELETE while allowing an org cascade.

mod common;

use common::test_db;
use uuid::Uuid;

fn id(n: u128) -> Uuid {
    Uuid::from_u128(0x4060_0000_0000_0000_0000_0000_0000_0000 + n)
}

#[tokio::test]
async fn esign_tables_are_org_scoped_and_events_are_append_only() {
    let db = test_db().await;
    let org_a = id(1);
    let org_b = id(2);
    let user_a = id(0x11);
    let user_b = id(0x12);
    let conn_a = id(0x21);
    let conn_b = id(0x22);
    let req_a = id(0x31);
    let req_b = id(0x32);
    let sha = "a".repeat(64);
    let token_hash_a = "b".repeat(64);
    let token_hash_b = "c".repeat(64);

    for (org, name, slug) in [
        (org_a, "Esign A", "esign-rls-a"),
        (org_b, "Esign B", "esign-rls-b"),
    ] {
        sqlx::query("INSERT INTO orgs (id, name, slug) VALUES ($1, $2, $3)")
            .bind(org)
            .bind(name)
            .bind(slug)
            .execute(&db.admin)
            .await
            .expect("seed org");
    }
    for (org, user) in [(org_a, user_a), (org_b, user_b)] {
        sqlx::query(
            "INSERT INTO users (id, org_id, email, display_name, password_hash)
             VALUES ($1, $2, $3, 'Signer Staff', 'hash')",
        )
        .bind(user)
        .bind(org)
        .bind(format!("staff-{user}@esign.test"))
        .execute(&db.admin)
        .await
        .expect("seed user");
    }
    for (org, conn, user, token_hash) in [
        (org_a, conn_a, user_a, &token_hash_a),
        (org_b, conn_b, user_b, &token_hash_b),
    ] {
        sqlx::query(
            "INSERT INTO esign_provider_connections
               (id, org_id, provider_key, provider_entry_key, display_label, enabled,
                webhook_token_hash, created_by)
             VALUES ($1, $2, 'dropbox_sign', 'plugin.dropbox-sign.dropbox_sign',
                     'Dropbox Sign', true, $3, $4)",
        )
        .bind(conn)
        .bind(org)
        .bind(token_hash)
        .bind(user)
        .execute(&db.admin)
        .await
        .expect("seed connection");
    }
    for (org, conn, req, user) in [
        (org_a, conn_a, req_a, user_a),
        (org_b, conn_b, req_b, user_b),
    ] {
        let temp_id = if org == org_a { id(0x41) } else { id(0x42) };
        sqlx::query(
            "INSERT INTO esign_temp_uploads
               (id, org_id, uploaded_by, filename, content_type, size_bytes, sha256,
                storage_key, scan_status, expires_at)
             VALUES ($1, $2, $3, 'draft.pdf', 'application/pdf', 1024, $4, $5, 'clean',
                     now() + interval '1 hour')",
        )
        .bind(temp_id)
        .bind(org)
        .bind(user)
        .bind(&sha)
        .bind(format!("org/{org}/attachments/{sha}"))
        .execute(&db.admin)
        .await
        .expect("seed temp upload");
        sqlx::query(
            "INSERT INTO esign_requests
               (id, org_id, connection_id, provider_key, provider_entry_key,
                idempotency_key, snapshot_filename, snapshot_sha256, snapshot_size_bytes,
                snapshot_storage_key, source_kind, source_temp_upload_id, subject, message,
                created_by)
             VALUES ($1, $2, $3, 'dropbox_sign', 'plugin.dropbox-sign.dropbox_sign',
                     $4, 'snapshot.pdf', $5, 1024, $6, 'temp_upload', $7, 'Please sign',
                     'Sign the quote', $8)",
        )
        .bind(req)
        .bind(org)
        .bind(conn)
        .bind(format!("idem-{req}"))
        .bind(&sha)
        .bind(format!("org/{org}/attachments/{sha}"))
        .bind(temp_id)
        .bind(user)
        .execute(&db.admin)
        .await
        .expect("seed request");
        sqlx::query(
            "INSERT INTO esign_request_recipients
               (id, org_id, request_id, name, email, role, routing_order)
             VALUES ($1, $2, $3, 'Client Signer', 'signer@example.com', 'signer', 1)",
        )
        .bind(Uuid::now_v7())
        .bind(org)
        .bind(req)
        .execute(&db.admin)
        .await
        .expect("seed recipient");
        sqlx::query(
            "INSERT INTO esign_request_files
               (id, org_id, request_id, kind, filename, content_type, size_bytes, sha256,
                storage_key, uploaded_by)
             VALUES ($1, $2, $3, 'snapshot', 'snapshot.pdf', 'application/pdf', 1024, $4,
                     $5, $6)",
        )
        .bind(Uuid::now_v7())
        .bind(org)
        .bind(req)
        .bind(&sha)
        .bind(format!("org/{org}/attachments/{sha}"))
        .bind(user)
        .execute(&db.admin)
        .await
        .expect("seed request file");
        sqlx::query(
            "INSERT INTO esign_request_events
               (id, org_id, request_id, event_type, source, status, detail, actor_user_id)
             VALUES ($1, $2, $3, 'created', 'staff', 'created', '{}'::jsonb, $4)",
        )
        .bind(Uuid::now_v7())
        .bind(org)
        .bind(req)
        .bind(user)
        .execute(&db.admin)
        .await
        .expect("seed request event");
        sqlx::query(
            "INSERT INTO esign_webhook_events
               (id, org_id, connection_id, provider_event_id, envelope_id, request_id,
                payload_sha256, outcome)
             VALUES ($1, $2, $3, $4, 'envelope-1', $5, $6, 'applied')",
        )
        .bind(Uuid::now_v7())
        .bind(org)
        .bind(conn)
        .bind(format!("event-{req}"))
        .bind(req)
        .bind(&sha)
        .execute(&db.admin)
        .await
        .expect("seed webhook event");
    }

    let tables = [
        "esign_provider_connections",
        "esign_temp_uploads",
        "esign_requests",
        "esign_request_recipients",
        "esign_request_files",
        "esign_request_events",
        "esign_webhook_events",
    ];

    // App role bound to org A sees ONLY org A rows on every new table.
    let mut app_tx = db.app.begin().await.expect("app tx");
    core_db::set_org(&mut app_tx, org_a)
        .await
        .expect("set org scope");
    for table in tables {
        // Runtime SQL: closed set of seven known esign table names.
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
    let cross = sqlx::query(
        "INSERT INTO esign_provider_connections
           (id, org_id, provider_key, provider_entry_key, display_label)
         VALUES ($1, $2, 'second_provider', 'plugin.other.second_provider', 'Hijack')",
    )
    .bind(Uuid::now_v7())
    .bind(org_b)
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
        let count: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {table}"))
            .fetch_one(&mut *fresh_tx)
            .await
            .expect("default-deny count");
        assert_eq!(count, 0, "{table} must default-deny without app.org_id");
    }
    fresh_tx.rollback().await.expect("rollback fresh tx");

    // Append-only trigger: UPDATE and standalone DELETE are refused.
    let update = sqlx::query(
        "UPDATE esign_request_events SET detail = '{\"tampered\":true}'::jsonb
          WHERE org_id = $1 AND request_id = $2",
    )
    .bind(org_a)
    .bind(req_a)
    .execute(&db.admin)
    .await;
    assert!(
        update.is_err(),
        "esign_request_events must refuse UPDATE: {update:?}"
    );
    let delete =
        sqlx::query("DELETE FROM esign_request_events WHERE org_id = $1 AND request_id = $2")
            .bind(org_a)
            .bind(req_a)
            .execute(&db.admin)
            .await;
    assert!(
        delete.is_err(),
        "esign_request_events must refuse standalone DELETE: {delete:?}"
    );

    // Public webhook lookup is narrow and works pre-auth by token hash.
    let lookup: Option<(Uuid, Uuid, String)> = sqlx::query_as(
        "SELECT r_id, r_org_id, r_provider_key FROM esign_connection_by_webhook_token_hash($1)",
    )
    .bind(&token_hash_a)
    .fetch_optional(&db.admin)
    .await
    .expect("lookup by webhook token hash");
    let (found_conn, found_org, found_key) = lookup.expect("lookup returns the connection");
    assert_eq!(found_conn, conn_a);
    assert_eq!(found_org, org_a);
    assert_eq!(found_key, "dropbox_sign");
    let unknown: Option<(Uuid,)> =
        sqlx::query_as("SELECT r_id FROM esign_connection_by_webhook_token_hash($1)")
            .bind("d".repeat(64))
            .fetch_optional(&db.admin)
            .await
            .expect("unknown hash");
    assert!(unknown.is_none(), "an unknown token hash returns nothing");

    // A connection with signature history cannot be deleted while the org
    // survives, but deleting the org cascades both tables in one statement.
    let standalone = sqlx::query("DELETE FROM esign_provider_connections WHERE id = $1")
        .bind(conn_a)
        .execute(&db.admin)
        .await;
    assert!(
        standalone.is_err(),
        "deleting a connection that still has requests must be refused: {standalone:?}"
    );
    sqlx::query("DELETE FROM orgs WHERE id = $1")
        .bind(org_a)
        .execute(&db.admin)
        .await
        .expect("org cascade erases esign rows despite the connection foreign key");
    for table in tables {
        let left: i64 =
            sqlx::query_scalar(&format!("SELECT count(*) FROM {table} WHERE org_id = $1"))
                .bind(org_a)
                .fetch_one(&db.admin)
                .await
                .expect("cascade count");
        assert_eq!(left, 0, "{table} rows must cascade with the org");
    }
}
